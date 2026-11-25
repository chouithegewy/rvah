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
            allowance: STAGING as f64,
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

    /// The pieces to hand off next, marked as in hand: those fetched for the
    /// cache first, since they hold its room, then the lowest held, which is
    /// the next to be deleted. `held` is in ascending order.
    pub fn next_hand_offs(&mut self, held: &[u32], now: Instant) -> Vec<u32> {
        if self.paused(now) {
            return Vec::new();
        }
        let free = HAND_OFFS.saturating_sub(self.in_hand.len());
        let mut picked = Vec::new();
        let staged_and_held = self
            .staged
            .iter()
            .copied()
            .filter(|p| held.binary_search(p).is_ok());
        for piece in staged_and_held.chain(held.iter().copied()) {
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
            if !self.done.contains(piece) && !self.in_hand.contains(piece) {
                self.missed.insert(*piece);
            }
        }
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
        let active = fill.allowed && !paused;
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
            piece_len: MIB,
            room: 64 << 20,
            rate_cap_bps: None,
        }
    }

    #[test]
    fn staged_pieces_are_handed_off_first_then_the_lowest_and_two_at_a_time() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let nothing = set(&[]);
        assert_eq!(
            duty.plan_fill(fill(t, true, &[90..91], &nothing, &[], 0..0)),
            vec![90]
        );
        // It arrives, beside pieces playback fetched.
        assert_eq!(duty.next_hand_offs(&[3, 4, 5, 90], t), vec![90, 3]);
        // Two are in hand: nothing more until one is done.
        assert!(duty.next_hand_offs(&[3, 4, 5, 90], t).is_empty());
        duty.handed_off(90, 1 << 20);
        assert_eq!(duty.next_hand_offs(&[3, 4, 5, 90], t), vec![4]);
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
        assert_eq!(duty.next_hand_offs(&[7], t), vec![7]);
        assert!(duty.next_hand_offs(&[7], t).is_empty());
        duty.handed_off(7, 100);
        assert!(duty.next_hand_offs(&[7], t).is_empty());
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
        assert_eq!(duty.next_hand_offs(&[7, 8], t), vec![8]);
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
        // The allowance starts full: 32 MiB at once.
        assert_eq!(plan(&mut duty, t).len(), 32);
        for piece in 0..32 {
            duty.handed_off(piece, 1 << 20);
        }
        assert!(plan(&mut duty, t).is_empty());
        assert!(plan(&mut duty, t + Duration::from_secs(1)).is_empty());
        assert_eq!(plan(&mut duty, t + Duration::from_secs(2)), vec![32]);
        assert_eq!(plan(&mut duty, t + Duration::from_secs(2)), vec![32]);
    }
    #[test]
    fn a_failed_hand_off_pauses_duty_for_five_seconds() {
        let t = Instant::now();
        let mut duty = Duty::new();
        let held = set(&[]);
        assert_eq!(duty.next_hand_offs(&[1, 2], t), vec![1, 2]);
        duty.hand_off_failed(1, t);
        assert!(duty.paused(t + Duration::from_secs(4)));
        assert!(
            duty.next_hand_offs(&[1, 2, 3], t + Duration::from_secs(1))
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
        assert_eq!(duty.next_hand_offs(&[1, 2, 3], later), vec![1]);
        assert_eq!(duty.stats().failed, 1);
    }
    #[test]
    fn what_is_deleted_before_the_cache_got_it_is_counted_as_missed() {
        let t = Instant::now();
        let mut duty = Duty::new();
        assert_eq!(duty.next_hand_offs(&[1, 2], t), vec![1, 2]);
        duty.handed_off(1, 100);
        // 1 is with the cache; 2 has been read and is on its way; 3 was
        // never offered.
        duty.forgotten(&[1, 2, 3]);
        assert_eq!(duty.stats().missed_pieces, 1);
        // Deleted twice, missed once.
        duty.forgotten(&[3]);
        assert_eq!(duty.stats().missed_pieces, 1);
        // A piece deleted between being picked and being read.
        assert_eq!(duty.next_hand_offs(&[4], t), vec![4]);
        duty.hand_off_dropped(4);
        assert_eq!(duty.stats().missed_pieces, 2);
        // Fetched again later and handed off: no longer missed.
        assert_eq!(duty.next_hand_offs(&[3], t), vec![3]);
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
}
