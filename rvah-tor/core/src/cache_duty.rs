//! Cache duty: what the companion does for the person's own cache.
//!
//! With a cache attached, every verified piece is handed to it before the TV
//! deletes it (hand-off), and the capacity playback leaves over fetches what
//! this session will not play (fill). Playback always comes first: fill runs
//! only while the stream is calm and its read-ahead is full, it takes a
//! bounded share of the cache budget, and a hand-off never keeps a piece
//! from being deleted when its room is needed.
//!
//! Nothing here opens a connection. A cache is whatever implements
//! [`CacheSink`]; where its bytes go is its own business.

use std::collections::HashSet;
use std::ops::Range;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::future::BoxFuture;

/// The most room pieces fetched for the cache may take while they wait to
/// be handed off.
pub const STAGING: u64 = 32 << 20;
/// How many pieces are being handed off at a time.
pub const HAND_OFFS: usize = 2;
/// How long cache duty rests after a hand-off failed.
const PAUSE: Duration = Duration::from_secs(5);

/// What a cache is told about the torrent a stream is playing.
#[derive(Debug, Clone)]
pub struct Torrent {
    pub info_hash: [u8; 20],
    /// The bencoded info dictionary. Its SHA-1 is the info hash, and it
    /// holds the piece hashes, so the cache can check every piece itself.
    pub info: Bytes,
    pub piece_len: u32,
    pub total_pieces: u32,
    pub files: Vec<TorrentFile>,
    /// The index in `files` of the file being played.
    pub playing: usize,
}
#[derive(Debug, Clone)]
pub struct TorrentFile {
    pub name: String,
    /// Where the file starts in the torrent, in bytes.
    pub offset: u64,
    pub len: u64,
}

/// The person's own cache, as the companion sees it. The first one writes
/// to a folder; one that sends over Veilid implements the same trait.
pub trait CacheSink: Send + Sync + 'static {
    /// A stream of this torrent has started.
    fn started(&self, _torrent: &Torrent) {}
    /// The pieces of this torrent the cache wants beyond what is being
    /// played, most wanted first. The companion fetches of them only what
    /// this session will not play.
    fn wanted(&self, info_hash: [u8; 20]) -> Vec<Range<u32>>;
    /// Whether the cache already holds this piece.
    fn has(&self, info_hash: [u8; 20], piece: u32) -> bool;
    /// Takes one verified piece. It is done when the cache has stored it.
    fn put(
        &self,
        info_hash: [u8; 20],
        piece: u32,
        data: Bytes,
    ) -> BoxFuture<'static, anyhow::Result<()>>;
}

/// What cache duty has done for one stream.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DutyStats {
    pub handed_off_pieces: u64,
    pub handed_off_bytes: u64,
    /// Pieces that were deleted before the cache got them.
    pub missed_pieces: u64,
    /// Of the pieces handed off, those fetched for the cache alone.
    pub fill_pieces: u64,
    pub fill_bytes: u64,
    /// Hand-offs the cache did not take.
    pub failed: u64,
}

/// What the fill plan is made from.
pub struct Fill<'a> {
    pub now: Instant,
    /// The stream is calm, its read-ahead is full, and a reader has opened.
    pub allowed: bool,
    /// What the cache wants, most wanted first.
    pub wanted: &'a [Range<u32>],
    /// The pieces held and verified.
    pub held: &'a HashSet<u32>,
    /// The playback window: the pinned head and tail and the read-ahead.
    pub playback: &'a [Range<u32>],
    /// The playing file from the read position to its end.
    pub will_play: Range<u32>,
    /// The piece the reader is on.
    pub reading: u32,
    /// Whether the cache already holds a piece.
    pub cache_has: &'a dyn Fn(u32) -> bool,
    pub piece_len: u32,
    /// The bytes of the cache budget that playback leaves free.
    pub room: u64,
    /// The most that may be fetched for the cache, in bits a second.
    pub rate_cap_bps: Option<u64>,
}

/// Decides what is handed off next and what is fetched for the cache. It
/// does no I/O: the engine tells it what is held and what happened.
#[derive(Debug)]
pub struct Duty {
    /// Pieces the cache holds: handed off here, or reported by the cache.
    done: HashSet<u32>,
    /// Pieces being handed off now.
    in_hand: HashSet<u32>,
    /// Pieces staged for the cache, in the order they were chosen: fetched
    /// or being fetched for it, and kept until it has them.
    staged: Vec<u32>,
    /// Pieces deleted before the cache got them.
    missed: HashSet<u32>,
    /// Pieces deleted while the cache was taking them: missed if it then
    /// does not take them after all.
    gone_in_hand: HashSet<u32>,
    /// Bytes fill may still stage under the rate cap.
    allowance: f64,
    refilled: Option<Instant>,
    paused_until: Option<Instant>,
    stats: DutyStats,
}
impl Default for Duty {
    fn default() -> Self {
        Self {
            done: HashSet::new(),
            in_hand: HashSet::new(),
            staged: Vec::new(),
            missed: HashSet::new(),
            gone_in_hand: HashSet::new(),
            // Earned with time from nothing: a start with the whole staging
            // room at once would not be held to the cap.
            allowance: 0.0,
            refilled: None,
            paused_until: None,
            stats: DutyStats::default(),
        }
    }
}
impl Duty {
    pub fn new() -> Self {
        Self::default()
    }
    /// After a failed hand-off the cache is left alone for a moment.
    pub fn paused(&self, now: Instant) -> bool {
        self.paused_until.is_some_and(|until| now < until)
    }
    pub fn staged(&self) -> &[u32] {
        &self.staged
    }
    pub fn stats(&self) -> DutyStats {
        DutyStats {
            missed_pieces: self.missed.len() as u64,
            ..self.stats
        }
    }

    /// The pieces to hand off next, marked as in hand. First what lies
    /// behind the piece the reader is on, lowest first: it was played and is
    /// the next to be deleted. Then what was fetched for the cache, which
    /// holds its room. Then what lies ahead of the reader. `held` is in
    /// ascending order.
    ///
    /// (What was fetched for the cache used to come first. A cache slower
    /// than the film then never got to what was being played; that was
    /// deleted, wanted, fetched again for the cache, and handed off first.)
    pub fn next_hand_offs(&mut self, held: &[u32], reading: u32, now: Instant) -> Vec<u32> {
        if self.paused(now) {
            return Vec::new();
        }
        let free = HAND_OFFS.saturating_sub(self.in_hand.len());
        let mut picked = Vec::new();
        let staged = &self.staged;
        let played = held
            .iter()
            .copied()
            .filter(|p| *p < reading && !staged.contains(p));
        let staged_and_held = staged
            .iter()
            .copied()
            .filter(|p| held.binary_search(p).is_ok());
        for piece in played.chain(staged_and_held).chain(held.iter().copied()) {
            if picked.len() >= free {
                break;
            }
            if !self.done.contains(&piece)
                && !self.in_hand.contains(&piece)
                && !picked.contains(&piece)
            {
                picked.push(piece);
            }
        }
        self.in_hand.extend(picked.iter().copied());
        picked
    }
    /// The cache says it holds this piece already.
    pub fn cache_has(&mut self, piece: u32) {
        self.in_hand.remove(&piece);
        self.done.insert(piece);
        self.missed.remove(&piece);
    }
    /// The cache has stored this piece.
    pub fn handed_off(&mut self, piece: u32, bytes: u64) {
        self.in_hand.remove(&piece);
        self.gone_in_hand.remove(&piece);
        self.done.insert(piece);
        self.missed.remove(&piece);
        self.stats.handed_off_pieces += 1;
        self.stats.handed_off_bytes += bytes;
        if self.staged.contains(&piece) {
            self.stats.fill_pieces += 1;
            self.stats.fill_bytes += bytes;
        }
    }
    /// The cache did not take this piece. It is tried again after a pause.
    pub fn hand_off_failed(&mut self, piece: u32, now: Instant) {
        self.in_hand.remove(&piece);
        // Deleted meanwhile: it cannot be read for the cache again.
        if self.gone_in_hand.remove(&piece) {
            self.missed.insert(piece);
        }
        self.stats.failed += 1;
        self.paused_until = Some(now + PAUSE);
    }
    /// The piece was deleted before it could be read for the cache.
    pub fn hand_off_dropped(&mut self, piece: u32) {
        self.in_hand.remove(&piece);
        self.missed.insert(piece);
    }
    /// These pieces were deleted. Those the cache never got are missed; one
    /// that is in hand has been read already and is on its way.
    pub fn forgotten(&mut self, pieces: &[u32]) {
        for piece in pieces {
            if self.done.contains(piece) {
                continue;
            }
            if self.in_hand.contains(piece) {
                self.gone_in_hand.insert(*piece);
            } else {
                self.missed.insert(*piece);
            }
        }
    }

    /// Whether anything staged for the cache is still to be fetched: only
    /// then is there spare work for the tunnels.
    pub fn fetching(&self, held: &HashSet<u32>) -> bool {
        self.staged.iter().any(|piece| !held.contains(piece))
    }

    /// The pieces staged for the cache from now on. They are kept in the
    /// window; the ones not held yet are spare work for the scheduler.
    ///
    /// Staged pieces the cache has, or that playback now needs, leave. So do
    /// the last ones when the room has shrunk, and unfinished ones while the
    /// cache is not taking what it is given. While fill is allowed, wanted
    /// pieces that this session will not play are added, as far as the room,
    /// the staging limit and the rate cap go.
    ///
    /// A stream that stops being calm for a moment adds nothing, and gives
    /// nothing back: the scheduler asks for no spare work while a stream is
    /// short, and what is on its way arrives. Given back each time, it was
    /// cancelled, thrown away as it arrived, and fetched again.
    pub fn plan_fill(&mut self, fill: Fill<'_>) -> Vec<u32> {
        let piece = u64::from(fill.piece_len.max(1));
        if let Some(cap) = fill.rate_cap_bps {
            let since = self.refilled.unwrap_or(fill.now);
            let earned = cap as f64 / 8.0 * fill.now.saturating_duration_since(since).as_secs_f64();
            self.allowance = (self.allowance + earned).min(STAGING as f64);
        }
        self.refilled = Some(fill.now);

        let paused = self.paused(fill.now);
        // Played pieces behind the reader that the cache has neither taken
        // nor is taking: while there are any, it is not keeping up with the
        // film, and fetching more for it would only add to what it misses.
        let waiting = fill.held.iter().any(|p| {
            *p < fill.reading
                && !self.done.contains(p)
                && !self.in_hand.contains(p)
                && !self.staged.contains(p)
        });
        let active = fill.allowed && !paused && !waiting;
        let playback_needs =
            |p: u32| fill.will_play.contains(&p) || fill.playback.iter().any(|r| r.contains(&p));
        let done = &self.done;
        self.staged.retain(|p| {
            !done.contains(p) && !playback_needs(*p) && (!paused || fill.held.contains(p))
        });
        let fits = usize::try_from(fill.room.min(STAGING) / piece).unwrap_or(usize::MAX);
        self.staged.truncate(fits);
        if !active {
            return self.staged.clone();
        }
        'wanted: for range in fill.wanted {
            for candidate in range.clone() {
                if self.staged.len() >= fits {
                    break 'wanted;
                }
                if fill.held.contains(&candidate)
                    || self.done.contains(&candidate)
                    || self.in_hand.contains(&candidate)
                    || playback_needs(candidate)
                    || self.staged.contains(&candidate)
                {
                    continue;
                }
                // What a cache wants may be said in broad ranges: what it
                // already holds of them is not fetched for it.
                if (fill.cache_has)(candidate) {
                    self.done.insert(candidate);
                    continue;
                }
                if fill.rate_cap_bps.is_some() {
                    if self.allowance < piece as f64 {
                        break 'wanted;
                    }
                    self.allowance -= piece as f64;
                }
                self.staged.push(candidate);
            }
        }
        self.staged.clone()
    }
}

#[cfg(test)]
// What a cache wants is a list of ranges, often of one: spelled `&[a..b]`.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;
    use std::time::Duration;

    const MIB: u32 = 1 << 20;
    fn set(pieces: &[u32]) -> HashSet<u32> {
        pieces.iter().copied().collect()
    }
    /// A fill with 64 MiB of room, 1 MiB pieces and no rate cap.
    fn fill<'a>(
        now: Instant,
        allowed: bool,
        wanted: &'a [Range<u32>],
        held: &'a HashSet<u32>,
        playback: &'a [Range<u32>],
        will_play: Range<u32>,
    ) -> Fill<'a> {
        Fill {
            now,
            allowed,
            wanted,
            held,
            playback,
            will_play,
            reading: 0,
            cache_has: &|_| false,
            piece_len: MIB,
            room: 64 << 20,
            rate_cap_bps: None,
        }
    }

    #[test]
    fn with_nothing_behind_the_reader_staged_pieces_go_first_then_the_lowest_two_at_a_time() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let nothing = set(&[]);
        assert_eq!(
            duty.plan_fill(fill(t, true, &[90..91], &nothing, &[], 0..0)),
            vec![90]
        );
        // It arrives, beside pieces playback fetched.
        assert_eq!(duty.next_hand_offs(&[3, 4, 5, 90], 0, t), vec![90, 3]);
        // Two are in hand: nothing more until one is done.
        assert!(duty.next_hand_offs(&[3, 4, 5, 90], 0, t).is_empty());
        duty.handed_off(90, 1 << 20);
        assert_eq!(duty.next_hand_offs(&[3, 4, 5, 90], 0, t), vec![4]);
        let stats = duty.stats();
        assert_eq!((stats.handed_off_pieces, stats.fill_pieces), (1, 1));
        assert_eq!(
            (stats.handed_off_bytes, stats.fill_bytes),
            (1 << 20, 1 << 20)
        );
    }
    #[test]
    fn a_piece_is_handed_off_once() {
        let t = Instant::now();
        let mut duty = Duty::new();
        assert_eq!(duty.next_hand_offs(&[7], 0, t), vec![7]);
        assert!(duty.next_hand_offs(&[7], 0, t).is_empty());
        duty.handed_off(7, 100);
        assert!(duty.next_hand_offs(&[7], 0, t).is_empty());
        let stats = duty.stats();
        assert_eq!((stats.handed_off_pieces, stats.handed_off_bytes), (1, 100));
        // It was fetched for the player, not for the cache.
        assert_eq!(stats.fill_pieces, 0);
    }
    #[test]
    fn fill_takes_only_what_this_session_will_not_play() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[0, 50, 51]);
        // The pinned head and tail, and the read-ahead from piece 50.
        let playback = [0..1, 50..58, 99..100];
        let staged = duty.plan_fill(Fill {
            room: 5 << 20,
            ..fill(t, true, &[0..100], &held, &playback, 50..100)
        });
        // Not 0, which is held; nothing from 50 on: the player will get there.
        assert_eq!(staged, vec![1, 2, 3, 4, 5]);
        assert_eq!(duty.staged(), [1, 2, 3, 4, 5]);
    }
    #[test]
    fn fill_goes_on_into_other_files_once_this_one_is_covered() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[]);
        // The playing file is pieces 10..20 and is being read from 10: all
        // of it will be played. The cache also wants the next file, 20..30.
        let staged = duty.plan_fill(Fill {
            room: 3 << 20,
            ..fill(t, true, &[10..30], &held, &[10..14], 10..20)
        });
        assert_eq!(staged, vec![20, 21, 22]);
    }
    #[test]
    fn fill_fits_the_room_and_32_mib() {
        let t = Instant::now();
        let held = set(&[]);
        let mut small = Duty::new();
        let staged = small.plan_fill(Fill {
            room: 3 << 20,
            ..fill(t, true, &[0..100], &held, &[], 0..0)
        });
        assert_eq!(staged, vec![0, 1, 2]);
        let mut large = Duty::new();
        let staged = large.plan_fill(Fill {
            room: 1 << 40,
            ..fill(t, true, &[0..100], &held, &[], 0..0)
        });
        assert_eq!(staged.len(), (STAGING >> 20) as usize);
    }
    #[test]
    fn fill_waits_for_permission_and_keeps_what_it_has_begun() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let nothing = set(&[]);
        let room = 3 << 20;
        let plan = |duty: &mut Duty, allowed, held: &HashSet<u32>| {
            duty.plan_fill(Fill {
                room,
                ..fill(t, allowed, &[0..100], held, &[], 0..0)
            })
        };
        assert!(plan(&mut duty, false, &nothing).is_empty());
        assert_eq!(plan(&mut duty, true, &nothing), vec![0, 1, 2]);
        // Piece 1 has arrived when the stream stops being calm for a moment.
        // What is being fetched for the cache stays on the list: the
        // scheduler asks for none of it while the stream is short, and what
        // is already on its way arrives. Given back, it was cancelled, what
        // arrived was thrown away, and five seconds later it was all
        // fetched again. Nothing new is added meanwhile.
        let one = set(&[1]);
        assert_eq!(plan(&mut duty, false, &one), vec![0, 1, 2]);
        let more_room = |duty: &mut Duty, allowed| {
            duty.plan_fill(Fill {
                room: 5 << 20,
                ..fill(t, allowed, &[0..100], &one, &[], 0..0)
            })
        };
        assert_eq!(more_room(&mut duty, false), vec![0, 1, 2]);
        assert_eq!(more_room(&mut duty, true), vec![0, 1, 2, 3, 4]);
    }
    #[test]
    fn a_piece_playback_now_needs_is_no_longer_spare_work() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[]);
        let staged = duty.plan_fill(Fill {
            room: 3 << 20,
            ..fill(t, true, &[10..40], &held, &[50..58], 50..100)
        });
        assert_eq!(staged, vec![10, 11, 12]);
        // The reader seeks back to piece 11: from there on it is playback.
        let staged = duty.plan_fill(Fill {
            room: 3 << 20,
            ..fill(t, true, &[10..40], &held, &[11..19], 11..100)
        });
        assert_eq!(staged, vec![10]);
    }
    #[test]
    fn when_room_shrinks_the_last_staged_pieces_leave() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[]);
        let plan = |duty: &mut Duty, room| {
            duty.plan_fill(Fill {
                room,
                ..fill(t, true, &[1..100], &held, &[], 0..0)
            })
        };
        assert_eq!(plan(&mut duty, 4 << 20), vec![1, 2, 3, 4]);
        assert_eq!(plan(&mut duty, 2 << 20), vec![1, 2]);
        assert!(plan(&mut duty, 0).is_empty());
    }
    #[test]
    fn what_the_cache_holds_is_neither_sent_nor_fetched() {
        let t = Instant::now();
        let mut duty = Duty::new();
        duty.cache_has(1);
        duty.cache_has(7);
        let held = set(&[7, 8]);
        let staged = duty.plan_fill(Fill {
            room: 3 << 20,
            ..fill(t, true, &[0..4], &held, &[], 0..0)
        });
        assert_eq!(staged, vec![0, 2, 3]);
        assert_eq!(duty.next_hand_offs(&[7, 8], 0, t), vec![8]);
        assert_eq!(duty.stats().handed_off_pieces, 0);
    }
    #[test]
    fn the_rate_cap_spaces_fill_out() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[]);
        let plan = |duty: &mut Duty, now| {
            duty.plan_fill(Fill {
                // 8 Mbit/s: a megabyte a second, a little under a piece.
                rate_cap_bps: Some(8_000_000),
                ..fill(now, true, &[0..1000], &held, &[], 0..0)
            })
        };
        // The allowance is earned with time, from nothing: not a staging
        // room's worth at once at the start.
        assert!(plan(&mut duty, t).is_empty());
        assert!(plan(&mut duty, t + Duration::from_secs(1)).is_empty());
        assert_eq!(plan(&mut duty, t + Duration::from_secs(2)), vec![0]);
        assert_eq!(plan(&mut duty, t + Duration::from_secs(2)), vec![0]);
        // Ten seconds on, ten megabytes have been earned: nine pieces more.
        assert_eq!(plan(&mut duty, t + Duration::from_secs(10)).len(), 9);
        // Long idle, it saves up no more than the staging room.
        for piece in 0..9 {
            duty.handed_off(piece, 1 << 20);
        }
        assert_eq!(plan(&mut duty, t + Duration::from_secs(1000)).len(), 32);
    }
    #[test]
    fn a_failed_hand_off_pauses_duty_for_five_seconds() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[]);
        assert_eq!(duty.next_hand_offs(&[1, 2], 0, t), vec![1, 2]);
        duty.hand_off_failed(1, t);
        assert!(duty.paused(t + Duration::from_secs(4)));
        assert!(
            duty.next_hand_offs(&[1, 2, 3], 0, t + Duration::from_secs(1))
                .is_empty()
        );
        // Nothing is fetched for a cache that is not taking it.
        let staged = duty.plan_fill(fill(
            t + Duration::from_secs(1),
            true,
            &[50..60],
            &held,
            &[],
            0..0,
        ));
        assert!(staged.is_empty());
        // Then it is tried again; piece 2 is still in hand.
        let later = t + Duration::from_millis(5100);
        assert!(!duty.paused(later));
        assert_eq!(duty.next_hand_offs(&[1, 2, 3], 0, later), vec![1]);
        assert_eq!(duty.stats().failed, 1);
    }
    #[test]
    fn what_is_deleted_before_the_cache_got_it_is_counted_as_missed() {
        let t = Instant::now();
        let mut duty = Duty::new();
        assert_eq!(duty.next_hand_offs(&[1, 2], 0, t), vec![1, 2]);
        duty.handed_off(1, 100);
        // 1 is with the cache; 2 has been read and is on its way; 3 was
        // never offered.
        duty.forgotten(&[1, 2, 3]);
        assert_eq!(duty.stats().missed_pieces, 1);
        // Deleted twice, missed once.
        duty.forgotten(&[3]);
        assert_eq!(duty.stats().missed_pieces, 1);
        // A piece deleted between being picked and being read.
        assert_eq!(duty.next_hand_offs(&[4], 0, t), vec![4]);
        duty.hand_off_dropped(4);
        assert_eq!(duty.stats().missed_pieces, 2);
        // Fetched again later and handed off: no longer missed.
        assert_eq!(duty.next_hand_offs(&[3], 0, t), vec![3]);
        duty.handed_off(3, 100);
        assert_eq!(duty.stats().missed_pieces, 1);
    }
    #[test]
    fn a_cache_that_stops_taking_gets_nothing_more_fetched_for_it() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[51]);
        let staged = duty.plan_fill(fill(t, true, &[50..53], &held, &[], 0..0));
        assert_eq!(staged, vec![50, 52]);
        // A hand-off fails. What had been begun for the cache and has not
        // arrived is given back; what is held waits for the cache.
        duty.hand_off_failed(9, t);
        let held = set(&[50, 51]);
        let paused = duty.plan_fill(fill(
            t + Duration::from_secs(1),
            true,
            &[50..53],
            &held,
            &[],
            0..0,
        ));
        assert_eq!(paused, vec![50]);
    }
    #[test]
    fn what_was_played_is_handed_off_before_what_was_fetched_for_the_cache() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let nothing = set(&[]);
        assert_eq!(
            duty.plan_fill(fill(t, true, &[90..91], &nothing, &[], 0..0)),
            vec![90]
        );
        // The reader is on piece 5. Pieces 3 and 4 lie behind it and are the
        // next to be deleted: the cache gets those first. Handed off after
        // what was fetched for it, they were deleted before their turn came
        // whenever the cache was slower than the film.
        assert_eq!(duty.next_hand_offs(&[3, 4, 5, 6, 90], 5, t), vec![3, 4]);
        duty.handed_off(3, 1 << 20);
        duty.handed_off(4, 1 << 20);
        // Then what was fetched for it, which holds its room, and then what
        // lies ahead of the reader.
        assert_eq!(duty.next_hand_offs(&[3, 4, 5, 6, 90], 5, t), vec![90, 5]);
    }
    #[test]
    fn nothing_is_fetched_for_the_cache_while_what_was_played_waits_for_it() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[2, 3, 4, 5]);
        let plan = |duty: &mut Duty| {
            duty.plan_fill(Fill {
                reading: 5,
                ..fill(t, true, &[90..100], &held, &[], 0..0)
            })
        };
        // Two pieces are being taken by the cache and a third waits behind
        // the reader: the cache is not keeping up. Fetching more for it
        // would only add to what it has not taken.
        assert_eq!(duty.next_hand_offs(&[2, 3, 4, 5], 5, t), vec![2, 3]);
        assert!(plan(&mut duty).is_empty());
        // It catches up: nothing played is waiting.
        duty.handed_off(2, 1 << 20);
        duty.handed_off(3, 1 << 20);
        assert_eq!(duty.next_hand_offs(&[2, 3, 4, 5], 5, t), vec![4, 5]);
        assert!(!plan(&mut duty).is_empty());
    }
    #[test]
    fn what_the_cache_says_it_holds_is_not_fetched_for_it() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[]);
        // The cache asks for a whole range and holds part of it already.
        let staged = duty.plan_fill(Fill {
            cache_has: &|piece| piece % 2 == 0,
            ..fill(t, true, &[10..16], &held, &[], 0..0)
        });
        assert_eq!(staged, vec![11, 13, 15]);
    }
    #[test]
    fn only_what_is_still_to_be_fetched_is_spare_work() {
        let t = Instant::now();
        let mut duty = Duty::new();
        assert!(!duty.fetching(&set(&[])));
        duty.plan_fill(fill(t, true, &[90..92], &set(&[]), &[], 0..0));
        assert!(duty.fetching(&set(&[90])));
        // Both have arrived and wait to be handed off: the tunnels have
        // nothing to do for the cache.
        assert!(!duty.fetching(&set(&[90, 91])));
    }
    #[test]
    fn a_piece_deleted_while_the_cache_was_taking_it_is_missed_if_the_cache_fails() {
        let t = Instant::now();
        let mut duty = Duty::new();
        assert_eq!(duty.next_hand_offs(&[7], 0, t), vec![7]);
        // Deleted while in hand: it has been read and is on its way.
        duty.forgotten(&[7]);
        assert_eq!(duty.stats().missed_pieces, 0);
        // The cache does not take it after all, and it cannot be read again.
        duty.hand_off_failed(7, t);
        assert_eq!(duty.stats().missed_pieces, 1);
    }
    /// A film of 1 MiB pieces played at a piece a second, thirty pieces
    /// kept ahead and thirty behind. The cache stores a piece in `put_ms`,
    /// two at a time, and wants every piece of the film it does not hold.
    /// Returns (pieces handed off, pieces fetched a second time).
    fn play_with_a_cache(put_ms: u64, seconds: u64) -> (u64, u64) {
        use std::collections::{BTreeSet, HashMap};
        let t = Instant::now();
        let total = 2000u32;
        let mut duty = Duty::new();
        let mut held: BTreeSet<u32> = BTreeSet::new();
        let mut cache: HashSet<u32> = HashSet::new();
        let mut putting: Vec<(u64, u32)> = Vec::new();
        let mut arriving: HashMap<u32, u64> = HashMap::new();
        let mut played_and_deleted: HashSet<u32> = HashSet::new();
        let mut fetched_again = 0u64;
        for step in 0..=seconds * 10 {
            let now_ms = step * 100;
            let now = t + Duration::from_millis(now_ms);
            let pos = (now_ms / 1000) as u32;
            held.extend(pos..(pos + 30).min(total));
            let staged = duty.staged().to_vec();
            let deleted: Vec<u32> = held
                .iter()
                .copied()
                .filter(|p| *p < pos.saturating_sub(30) && !staged.contains(p))
                .collect();
            for p in &deleted {
                held.remove(p);
                if !cache.contains(p) {
                    played_and_deleted.insert(*p);
                }
            }
            duty.forgotten(&deleted);
            let (done, rest): (Vec<_>, Vec<_>) =
                putting.iter().copied().partition(|(at, _)| *at <= now_ms);
            putting = rest;
            for (_, p) in done {
                cache.insert(p);
                duty.handed_off(p, 1 << 20);
            }
            if step % 10 == 0 {
                let mut wanted: Vec<Range<u32>> = Vec::new();
                for p in (0..total).filter(|p| !cache.contains(p)) {
                    match wanted.last_mut() {
                        Some(last) if last.end == p => last.end = p + 1,
                        _ => wanted.push(p..p + 1),
                    }
                }
                let held_now: HashSet<u32> = held.iter().copied().collect();
                let playback = [pos..(pos + 30).min(total)];
                let staged = duty.plan_fill(Fill {
                    now,
                    allowed: true,
                    wanted: &wanted,
                    held: &held_now,
                    playback: &playback,
                    will_play: pos..total,
                    reading: pos,
                    cache_has: &|_| false,
                    piece_len: MIB,
                    room: 128 << 20,
                    rate_cap_bps: None,
                });
                for p in staged {
                    if !held.contains(&p) {
                        arriving.entry(p).or_insert(now_ms + 1000);
                    }
                }
            }
            let landed: Vec<u32> = arriving
                .iter()
                .filter(|(_, at)| **at <= now_ms)
                .map(|(p, _)| *p)
                .collect();
            for p in landed {
                arriving.remove(&p);
                if duty.staged().contains(&p) {
                    held.insert(p);
                    fetched_again += u64::from(played_and_deleted.contains(&p));
                }
            }
            let sorted: Vec<u32> = held.iter().copied().collect();
            for p in duty.next_hand_offs(&sorted, pos, now) {
                putting.push((now_ms + put_ms, p));
            }
        }
        (duty.stats().handed_off_pieces, fetched_again)
    }
    #[test]
    fn a_cache_slower_than_the_film_does_not_make_the_film_be_fetched_twice() {
        // The cache takes three pieces while four are played. What it could
        // not take lies behind the reader, and it wants it. Fetched again
        // for it and handed off first, it took the cache's time from what
        // was being played, which was then missed and fetched again in turn:
        // two thirds of the film came through Tor twice.
        let (handed_off, fetched_again) = play_with_a_cache(2667, 600);
        assert!(handed_off >= 430, "{handed_off} pieces reached the cache");
        assert!(
            fetched_again <= 12,
            "{fetched_again} pieces were fetched a second time"
        );
        // A cache that keeps up gets all that was played, and the
        // read-ahead as far as it has come.
        let (handed_off, fetched_again) = play_with_a_cache(500, 100);
        assert!(handed_off >= 125, "{handed_off} pieces reached the cache");
        assert_eq!(fetched_again, 0);
    }
}
