//! Playback window arithmetic; indices are absolute torrent pieces.
use librqbit::Urgency;
use std::ops::Range;

pub const MIB: u64 = 1 << 20;
/// The pieces covering this much playback from the read position are the
/// scheduler's near zone.
const NEAR_S: f32 = 10.0;
/// What is kept behind the read position for rewinding, room permitting.
const REWIND_S: f32 = 30.0;
/// The read-ahead every stream starts with. Storage is low when the budget
/// cuts into this, not when it only stops the read-ahead from growing.
const BASE_READ_AHEAD_S: f32 = 30.0;

#[derive(Debug, Clone)]
pub struct Layout {
    pub file_offset: u64,
    pub file_len: u64,
    pub piece_len: u32,
    pub total_pieces: u32,
}
#[derive(Debug, Clone)]
pub struct Plan {
    /// Everything the engine may fetch: the pinned head and tail, and the
    /// read-ahead.
    pub window: Vec<Range<u32>>,
    /// The pinned stretches this plan holds: the file's head and tail,
    /// less what a short budget made give way.
    pub pins: Vec<Range<u32>>,
    /// The read-ahead from the read position, in playback order: what the
    /// block scheduler fetches first (see [`scheduled`]).
    pub urgent: Vec<u32>,
    /// How many leading pieces of `urgent` cover the next ten seconds.
    pub near: usize,
    pub keep_from_piece: u32,
    /// The budget cut the read-ahead short of the thirty seconds every
    /// stream starts with (or of its target, when that is less).
    pub low_storage: bool,
    pub read_ahead_s: f32,
    pub rewind_s: f32,
}
pub fn default_budget(free_bytes: u64) -> u64 {
    (256 * MIB).min(free_bytes / 5)
}
pub fn bitrate_bps(file_len: u64, runtime_s: Option<u32>, measured_bps: Option<u64>) -> u64 {
    runtime_s
        .filter(|s| *s > 0)
        .map(|s| ((file_len as u128 * 8) / s as u128).min(u64::MAX as u128) as u64)
        .or(measured_bps.filter(|bps| *bps > 0))
        .unwrap_or(8_000_000)
        .max(1)
}
pub fn buffered_seconds(contiguous_from_pos: u64, bitrate_bps: u64) -> f32 {
    if bitrate_bps == 0 {
        0.0
    } else {
        (contiguous_from_pos as f64 * 8.0 / bitrate_bps as f64) as f32
    }
}
/// How close the player is to running dry, from the seconds it has in hand.
pub fn urgency_for(buffer_s: f32) -> Urgency {
    if buffer_s < 4.0 {
        Urgency::Starving
    } else if buffer_s < 10.0 {
        Urgency::Short
    } else {
        Urgency::Calm
    }
}

impl Layout {
    /// Cover file-relative bytes with whole torrent pieces.
    pub(crate) fn pieces(&self, start: u64, end: u64) -> Range<u32> {
        let piece = u64::from(self.piece_len);
        let start = self.file_offset.saturating_add(start.min(self.file_len));
        let end = self.file_offset.saturating_add(end.min(self.file_len));
        let first = (start / piece).min(u64::from(self.total_pieces)) as u32;
        if start >= end {
            return first..first;
        }
        first..end.div_ceil(piece).min(u64::from(self.total_pieces)) as u32
    }
    pub(crate) fn pins(&self) -> Vec<Range<u32>> {
        merge(vec![
            self.pieces(0, (4 * MIB).min(self.file_len)),
            self.pieces(self.file_len.saturating_sub(4 * MIB), self.file_len),
        ])
    }
}
fn merge(mut ranges: Vec<Range<u32>>) -> Vec<Range<u32>> {
    ranges.retain(|r| !r.is_empty());
    ranges.sort_by_key(|r| r.start);
    let mut result: Vec<Range<u32>> = Vec::new();
    for r in ranges {
        if let Some(last) = result.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
            continue;
        }
        result.push(r);
    }
    result
}
/// What the block scheduler fetches for a plan, in the order it is fetched.
pub struct Scheduled {
    /// The next ten seconds; the pinned pieces that are not part of the
    /// read-ahead; the rest of the read-ahead; the pieces staged for a cache.
    pub pieces: Vec<u32>,
    /// How many of the first are the near zone.
    pub near: usize,
    /// How many after those are pinned pieces.
    pub pinned: usize,
    /// How many of the last are spare work.
    pub spare: usize,
}
/// The pinned head and tail hold what a player reads when it opens a file:
/// the index of the container is at one end or the other. They come right
/// after the next ten seconds, the tail from the end of the file backwards,
/// and the scheduler fetches them with what peers have to spare, also while
/// the stream is still starting. Fetched
/// last, a player's first read at the end of the file waited for it, and
/// what was being fetched for the read-ahead was cancelled to make way.
///
/// Left out of the schedule, they were fetched a whole piece at a time by
/// the engine, where one peer takes a piece over from another: megabytes of
/// answers to cancelled requests were thrown away at every other start.
///
/// `looked_at`: pinned pieces the reader is at while the read-ahead is
/// elsewhere (a player reading the index at the end of the file before
/// that has been fetched). They are what the player waits for: they come
/// first of all, as part of the near zone.
pub fn scheduled(plan: &Plan, pins: &[Range<u32>], staged: &[u32], looked_at: &[u32]) -> Scheduled {
    let near = plan.near.min(plan.urgent.len());
    let (first, rest) = plan.urgent.split_at(near);
    let looked_at: Vec<u32> = looked_at
        .iter()
        .copied()
        .filter(|piece| !plan.urgent.contains(piece) && !staged.contains(piece))
        .collect();
    // The tail from the end of the file backwards: the index a player reads
    // there ends where the file ends, so the last piece is the one it
    // cannot do without. (One stretch alone is a file so small that head
    // and tail meet: in file order.)
    let tail = pins.len().checked_sub(1).filter(|last| *last > 0);
    let pinned: Vec<u32> = pins
        .iter()
        .enumerate()
        .flat_map(|(i, range)| {
            let mut pieces: Vec<u32> = range.clone().collect();
            if Some(i) == tail {
                pieces.reverse();
            }
            pieces
        })
        .filter(|piece| {
            !plan.urgent.contains(piece) && !staged.contains(piece) && !looked_at.contains(piece)
        })
        .collect();
    Scheduled {
        near: looked_at.len() + near,
        pinned: pinned.len(),
        spare: staged.len(),
        pieces: [&looked_at, first, &pinned, rest, staged].concat(),
    }
}
/// Whether a plan made for the read position `pos` holds the piece at
/// `at`: in its window, or among what it keeps behind `pos`. A reader may
/// look at such a piece while the stream is planned from elsewhere.
pub fn holds(plan: &Plan, layout: &Layout, pos: u64, at: u64) -> bool {
    let there = layout.pieces(at, at.saturating_add(1));
    // The end of the file: no piece is there, and nothing needs holding.
    if there.is_empty() {
        return true;
    }
    let piece = there.start;
    let reading = layout.pieces(pos, pos.saturating_add(1)).start;
    plan.window.iter().any(|held| held.contains(&piece))
        || (plan.keep_from_piece..reading).contains(&piece)
}
/// The pinned tail of a file, when it has one of its own: the last of two
/// stretches. A container's index is there, and a player reads it when it
/// opens the file.
pub fn tail_pin(pins: &[Range<u32>]) -> Option<Range<u32>> {
    match pins {
        [_, .., tail] => Some(tail.clone()),
        _ => None,
    }
}
/// Whether the read-ahead is full enough for work that only takes what
/// playback leaves over: nine tenths of its pieces are held, wherever the
/// missing ones are.
///
/// Counted from the read position without a gap, one late piece far ahead
/// made a read-ahead that was all there but for it look half empty. A hole
/// past the near zone is asked again only when its request is far behind
/// its turn, so such holes last for seconds, and fetching for a cache
/// stopped for each: 35 and 64 MiB were fetched in two minutes where it had
/// been 174 to 266.
pub fn read_ahead_held(urgent: &[u32], held: &std::collections::HashSet<u32>) -> bool {
    let have = urgent.iter().filter(|piece| held.contains(piece)).count();
    have * 10 >= urgent.len() * 9
}
/// A window with single pieces added to it.
pub(crate) fn with_pieces(window: &[Range<u32>], pieces: &[u32]) -> Vec<Range<u32>> {
    let mut ranges = window.to_vec();
    ranges.extend(pieces.iter().map(|piece| *piece..piece.saturating_add(1)));
    merge(ranges)
}
fn cost(layout: &Layout, pins: &[Range<u32>], pos: u64, ahead: u64, rewind: u64) -> u64 {
    let mut ranges = pins.to_vec();
    ranges.push(layout.pieces(pos.saturating_sub(rewind), pos.saturating_add(ahead)));
    merge(ranges)
        .iter()
        .map(|r| u64::from(r.end - r.start) * u64::from(layout.piece_len))
        .sum::<u64>()
}
/// The largest value up to `most` that `fits`, or 0 when none does. `fits`
/// must hold for every value below one it holds for.
fn largest(most: u64, fits: impl Fn(u64) -> bool) -> u64 {
    let (mut lo, mut hi) = (0, most);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}
/// Plans fetches for a read-ahead of `target_s` seconds at `rate_bps`,
/// retaining rewind without fetching it. Whole pieces and the union of
/// overlapping pins are charged before permitting any window. When the
/// budget is short, what is kept behind shrinks first, to nothing if need
/// be; only then is the read-ahead cut.
///
/// What is being read comes before the pinned ends. Room for the piece
/// being read and the one after it is set aside first: the engine holds
/// those two while a reader is there, wanted or not. The ends are pinned
/// as far as they fit beside them: the tail gives way first, then the
/// head. When the two pieces themselves do not fit there is no plan.
/// Pieces of 16 MiB are common in large releases, and a device short of
/// storage has a budget of a few of them.
pub fn plan(
    layout: &Layout,
    play_pos: u64,
    rate_bps: u64,
    target_s: f32,
    budget: u64,
) -> Option<Plan> {
    plan_keeping(layout, play_pos, rate_bps, target_s, budget, None)
}
/// The piece up to which a read-ahead is kept: the end of the one last
/// applied, as long as the reader is still inside it. After a seek out of
/// it there is nothing to keep.
pub fn keep_until(previous: Option<&Range<u32>>, reading: u32) -> Option<u32> {
    previous.filter(|r| r.contains(&reading)).map(|r| r.end)
}
/// Plans as [`plan`] does, without giving back what the read-ahead already
/// reaches: every piece before `keep_until` stays in it, the budget
/// permitting.
pub fn plan_keeping(
    layout: &Layout,
    play_pos: u64,
    rate_bps: u64,
    target_s: f32,
    budget: u64,
    keep_until: Option<u32>,
) -> Option<Plan> {
    if budget < 32 * MIB || layout.piece_len == 0 {
        return None;
    }
    let pos = play_pos.min(layout.file_len);
    let rate = rate_bps.max(1);
    // NaN and negative seconds count as none; the cast saturates.
    let bytes_for = |seconds: f32| (rate as f64 / 8.0 * f64::from(seconds.max(0.0))) as u64;
    let left = layout.file_len.saturating_sub(pos);
    // From the read position to the start of the piece the read-ahead is
    // kept up to.
    let kept = keep_until.map_or(0, |until| {
        (u64::from(until) * u64::from(layout.piece_len))
            .saturating_sub(layout.file_offset.saturating_add(pos))
    });
    let wanted = bytes_for(target_s).max(8 * MIB).max(kept).min(left);
    let base = bytes_for(target_s.min(BASE_READ_AHEAD_S))
        .max(8 * MIB)
        .min(left);
    let available = budget.saturating_sub(16 * MIB);
    // The piece being read and the one after it (none at the end of the
    // file). The engine does not let go of these two while a reader is
    // there, whatever the plan says: their room is set aside first.
    let reading = layout.pieces(pos, pos.saturating_add(1));
    let floor = if reading.is_empty() {
        reading
    } else {
        reading.start
            ..reading
                .start
                .saturating_add(2)
                .min(layout.pieces(0, layout.file_len).end)
    };
    // The ends of the file are pinned as far as they fit beside those two:
    // the tail gives way first, then the head. With both ends charged
    // first and big pieces, nothing was planned where the film was read
    // (or there was no plan at all), and a large release ended at once on a
    // device short of storage.
    let mut held = vec![floor];
    let mut pins = Vec::new();
    for pin in layout.pins() {
        let with = merge([held.clone(), vec![pin.clone()]].concat());
        if cost(layout, &with, pos, 0, 0) > available {
            break;
        }
        held = with;
        pins.push(pin);
    }
    let fits = |ahead: u64, rewind: u64| cost(layout, &held, pos, ahead, rewind) <= available;
    // Not even the two pieces fit: nothing can be played from this budget.
    if !fits(0, 0) {
        return None;
    }

    let mut ahead = wanted;
    let mut rewind = bytes_for(REWIND_S).min(pos);
    if !fits(ahead, rewind) {
        rewind = largest(rewind, |rewind| fits(ahead, rewind));
    }
    if !fits(ahead, rewind) {
        rewind = 0;
        ahead = largest(ahead, |ahead| fits(ahead, 0));
    }
    if !fits(ahead, rewind) {
        return None;
    }
    let mut window = pins.clone();
    window.push(layout.pieces(pos, pos.saturating_add(ahead)));
    let window = merge(window);
    let urgent: Vec<u32> = layout.pieces(pos, pos.saturating_add(ahead)).collect();
    let near = layout
        .pieces(pos, pos.saturating_add(bytes_for(NEAR_S).min(ahead)))
        .len();
    Some(Plan {
        window,
        pins,
        near: near.min(urgent.len()),
        urgent,
        keep_from_piece: layout.pieces(pos.saturating_sub(rewind), pos).start,
        low_storage: ahead < base,
        read_ahead_s: buffered_seconds(ahead, rate),
        rewind_s: buffered_seconds(rewind, rate),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use librqbit::Urgency::{Calm, Short, Starving};
    fn layout() -> Layout {
        Layout {
            file_offset: 0,
            file_len: 4096 * MIB,
            piece_len: (4 * MIB) as u32,
            total_pieces: 1024,
        }
    }
    #[test]
    fn budgets_and_bitrate() {
        assert_eq!(default_budget(100 * 1024 * MIB), 256 * MIB);
        assert_eq!(default_budget(500 * MIB), 100 * MIB);
        assert_eq!(
            bitrate_bps(900 * MIB, Some(3600), Some(1)),
            900 * MIB * 8 / 3600
        );
        assert_eq!(bitrate_bps(1, Some(0), Some(5_000_000)), 5_000_000);
        assert_eq!(bitrate_bps(1, None, None), 8_000_000);
    }
    #[test]
    fn the_whole_read_ahead_is_scheduled_and_ten_seconds_are_near() {
        let p = plan(&layout(), 1024 * MIB, 9_000_000, 30.0, 256 * MIB).unwrap();
        assert!(!p.low_storage);
        assert_eq!((p.read_ahead_s.round(), p.rewind_s.round()), (30.0, 30.0));
        assert_eq!(p.window, vec![0..1, 256..265, 1023..1024]);
        assert_eq!(p.urgent, (256..265).collect::<Vec<_>>());
        assert_eq!(p.near, 3);
        assert_eq!(p.keep_from_piece, 247);
    }
    #[test]
    fn low_bitrate_has_eight_mib_ahead() {
        let p = plan(&layout(), 100 * MIB, 1_000_000, 30.0, 256 * MIB).unwrap();
        assert!(p.window.contains(&(25..27)));
    }
    #[test]
    fn what_is_kept_behind_shrinks_to_fit_before_the_read_ahead_does() {
        // 40 Mbit/s: 30 s are 143 MiB, and twice that does not fit 256 MiB.
        let p = plan(&layout(), 2048 * MIB, 40_000_000, 30.0, 256 * MIB).unwrap();
        assert!(!p.low_storage);
        assert_eq!(p.read_ahead_s.round(), 30.0);
        assert!(p.rewind_s > 5.0 && p.rewind_s < 30.0, "{}", p.rewind_s);
    }
    #[test]
    fn low_storage_only_when_the_read_ahead_is_cut() {
        let p = plan(&layout(), 2048 * MIB, 80_000_000, 30.0, 256 * MIB).unwrap();
        assert!(p.low_storage);
        assert_eq!(p.rewind_s, 0.0);
        assert!(p.read_ahead_s > 10.0 && p.read_ahead_s < 30.0);
    }
    #[test]
    fn a_longer_target_asks_for_more_and_the_near_zone_stays_ten_seconds() {
        let p = plan(&layout(), 1024 * MIB, 9_000_000, 60.0, 256 * MIB).unwrap();
        assert_eq!(p.read_ahead_s.round(), 60.0);
        assert_eq!(p.urgent.len(), 17);
        assert_eq!(p.near, 3);
    }
    #[test]
    fn a_small_budget_drops_what_is_behind_first_and_refuses_under_the_floor() {
        let p = plan(&layout(), 1024 * MIB, 9_000_000, 30.0, 48 * MIB).unwrap();
        assert!(p.low_storage);
        assert_eq!(p.rewind_s, 0.0);
        assert!(p.read_ahead_s >= 10.0 && p.read_ahead_s < 30.0);
        assert!(plan(&layout(), 0, 1, 30.0, 31 * MIB).is_none());
    }
    /// A 20 GiB film of two hours in 16 MiB pieces: how a large release is cut.
    fn big() -> Layout {
        Layout {
            file_offset: 0,
            file_len: 20 * 1024 * MIB,
            piece_len: (16 * MIB) as u32,
            total_pieces: 1280,
        }
    }
    const BIG_RATE: u64 = 20 * 1024 * MIB * 8 / 7200;
    /// Somewhere in the sixth piece.
    const IN_PIECE_5: u64 = 5 * 16 * MIB + 1;

    #[test]
    fn a_small_cache_never_leaves_the_read_position_without_a_piece() {
        // 59 MiB is a fifth of the storage a TV short of it has free. With
        // the first and the last piece held, no third one fitted, and
        // nothing was fetched where the film was being read.
        let p = plan(&big(), IN_PIECE_5, BIG_RATE, 30.0, 59 * MIB).unwrap();
        assert_eq!(p.urgent, [5, 6], "the piece being read and the next");
        assert_eq!(p.window.as_slice(), std::slice::from_ref(&(5..7)));
        assert!(p.pins.is_empty(), "the first and the last piece gave way");
        assert!(p.low_storage);
        assert!(
            p.read_ahead_s > 5.0 && p.read_ahead_s < 30.0,
            "{}",
            p.read_ahead_s
        );
        assert_eq!(p.keep_from_piece, 5, "nothing is kept behind");
    }
    #[test]
    fn the_last_piece_gives_way_before_the_first() {
        // Room for three pieces: the two at the read position and one end.
        let p = plan(&big(), IN_PIECE_5, BIG_RATE, 30.0, 75 * MIB).unwrap();
        assert_eq!(p.urgent, [5, 6]);
        assert_eq!(
            p.pins.as_slice(),
            std::slice::from_ref(&(0..1)),
            "the head stays, the tail went"
        );
        assert_eq!(p.window, vec![0..1, 5..7]);
    }
    #[test]
    fn the_ends_are_held_where_they_fit_beside_the_two_pieces_that_are_read() {
        let both = big().pins();
        // At the start the head is one of the two. On 59 MiB the tail does
        // not fit beside them: the player's look at the index there will
        // move the stream.
        let start = plan(&big(), 0, BIG_RATE, 30.0, 59 * MIB).unwrap();
        assert_eq!(start.urgent, [0, 1]);
        assert_eq!(start.pins.as_slice(), std::slice::from_ref(&(0..1)));
        assert_eq!(start.window.as_slice(), std::slice::from_ref(&(0..2)));
        // On 64 it does.
        let start = plan(&big(), 0, BIG_RATE, 30.0, 64 * MIB).unwrap();
        assert_eq!(
            (start.pins.clone(), start.window.clone()),
            (both.clone(), vec![0..2, 1279..1280])
        );
        // In the last piece there is no next one, and the head fits beside
        // it: a player that came for the index finds the head still there.
        let tail = plan(&big(), big().file_len - 1, BIG_RATE, 30.0, 59 * MIB).unwrap();
        assert_eq!((tail.urgent.clone(), tail.pins.clone()), (vec![1279], both));
    }
    #[test]
    fn the_piece_after_the_one_being_read_is_paid_for_even_when_it_is_not_wanted() {
        // The engine does not let go of the piece a reader is on, nor of the
        // one after it. A reader that seeks one piece back finds that next
        // piece held: a plan that had spent its room on a pinned end could
        // not be applied, and the stream ended. At 3 Mbit/s thirty seconds
        // lie inside one piece of 16 MiB, so one piece is all that is wanted.
        let p = plan(&big(), IN_PIECE_5, 3_000_000, 30.0, 59 * MIB).unwrap();
        assert_eq!(p.urgent, [5]);
        assert!(p.pins.is_empty(), "no end is pinned on the room of piece 6");
        // And which ends are held does not change with where in a piece the
        // reader is: an end held for the first megabytes of every piece and
        // let go for the rest was fetched and thrown away once per piece.
        for budget in [59, 75] {
            let held: Vec<_> = (0..16)
                .map(|mib| {
                    plan(
                        &big(),
                        5 * 16 * MIB + mib * MIB + 1,
                        3_000_000,
                        30.0,
                        budget * MIB,
                    )
                    .unwrap()
                    .pins
                })
                .collect();
            assert!(
                held.iter().all(|pins| *pins == held[0]),
                "{budget}: {held:?}"
            );
        }
    }
    #[test]
    fn without_room_for_two_pieces_there_is_no_plan() {
        // One piece and the reserve fit in 32 MiB. But a reader that goes
        // back one piece leaves the engine holding two, and a stream that
        // dies at a short rewind is worse than one that does not start.
        assert!(plan(&big(), IN_PIECE_5, BIG_RATE, 30.0, 47 * MIB).is_none());
        assert!(plan(&big(), IN_PIECE_5, BIG_RATE, 30.0, 48 * MIB).is_some());
        // Pieces of 32 MiB need 80.
        let huge = Layout {
            piece_len: (32 * MIB) as u32,
            total_pieces: 640,
            ..big()
        };
        assert!(plan(&huge, IN_PIECE_5, BIG_RATE, 30.0, 79 * MIB).is_none());
        let p = plan(&huge, 0, BIG_RATE, 30.0, 80 * MIB).unwrap();
        assert_eq!(p.urgent, [0, 1]);
        // In the last piece of a file there is no next one to hold.
        assert!(plan(&big(), big().file_len - 1, BIG_RATE, 30.0, 32 * MIB).is_some());
    }
    #[test]
    fn a_plan_holds_its_window_and_what_it_keeps_behind_and_nothing_else() {
        // What a reader may look at while the stream is planned elsewhere.
        let pos = 100 * 16 * MIB + 1;
        let p = plan(&big(), pos, BIG_RATE, 30.0, 256 * MIB).unwrap();
        let at = |piece: u64| piece * 16 * MIB + 5;
        assert!(holds(&p, &big(), pos, at(100)) && holds(&p, &big(), pos, at(103)));
        assert!(
            holds(&p, &big(), pos, at(0)) && holds(&p, &big(), pos, at(1279)),
            "the ends"
        );
        assert!(holds(&p, &big(), pos, at(97)), "thirty seconds behind");
        assert!(!holds(&p, &big(), pos, at(80)) && !holds(&p, &big(), pos, at(140)));
        // At the end of the file there is no piece, and so nothing to hold:
        // a reader that has read to the end is not somewhere else.
        assert!(holds(&p, &big(), pos, big().file_len));
        assert!(holds(&p, &big(), pos, big().file_len + 5));
        // On a short budget the tail is not held from the middle of the film.
        let short = plan(&big(), pos, BIG_RATE, 30.0, 70 * MIB).unwrap();
        assert!(!holds(&short, &big(), pos, at(1279)));
        assert!(holds(&short, &big(), pos, at(0)));
        assert!(!holds(&short, &big(), pos, at(99)), "nor anything behind");
    }
    #[test]
    fn with_room_enough_both_ends_stay_pinned() {
        let p = plan(&big(), IN_PIECE_5, BIG_RATE, 30.0, 256 * MIB).unwrap();
        assert_eq!(p.pins, big().pins());
        assert!(p.window.contains(&(0..1)) && p.window.contains(&(1279..1280)));
        assert!(!p.low_storage);
    }
    #[test]
    fn a_read_ahead_that_is_short_by_itself_gives_nothing_up() {
        // A film of so low a bitrate that thirty seconds of it lie inside
        // one big piece: one piece is all it wants planned, and with room
        // for everything it keeps both ends and what lies behind.
        let p = plan(&big(), IN_PIECE_5, 1_200_000, 30.0, 256 * MIB).unwrap();
        assert_eq!(p.urgent, [5]);
        assert_eq!(p.pins, big().pins());
        assert_eq!(p.rewind_s.round(), 30.0);
        assert!(!p.low_storage);
    }
    #[test]
    fn whatever_the_pieces_and_the_budget_a_plan_fits_and_reads_on() {
        let pieces_of = |ranges: &[Range<u32>]| -> std::collections::BTreeSet<u32> {
            ranges.iter().flat_map(|r| r.clone()).collect()
        };
        for piece_mib in [1u64, 2, 4, 8, 16, 32] {
            let piece = piece_mib * MIB;
            for (file_offset, file_len) in [
                (0, 20 * 1024 * MIB),
                (3 * MIB / 2, 20 * 1024 * MIB + 12_345),
                (piece - 1, 3 * piece),
                (7, piece / 2),
            ] {
                let l = Layout {
                    file_offset,
                    file_len,
                    piece_len: piece as u32,
                    total_pieces: (file_offset + file_len).div_ceil(piece) as u32 + 3,
                };
                let end = l.pieces(0, l.file_len).end;
                for budget in (32..=160).step_by(3) {
                    for rate in [1_200_000, BIG_RATE, 99_000_000] {
                        for pos in [
                            0,
                            1,
                            piece + 1,
                            5 * piece,
                            file_len / 2 + 7,
                            file_len - 1,
                            file_len,
                            file_len + 9,
                        ] {
                            for keep in [None, Some(l.pieces(pos, pos + 1).start + 3)] {
                                let at = format!(
                                    "{piece_mib} MiB pieces, {file_len} bytes at {file_offset}, {budget} MiB, {rate} bit/s, at {pos}, keep {keep:?}"
                                );
                                let reading = l.pieces(pos, pos + 1);
                                // What the engine holds whatever is planned.
                                let floor: Vec<u32> = if reading.is_empty() {
                                    Vec::new()
                                } else {
                                    (reading.start..(reading.start + 2).min(end)).collect()
                                };
                                let Some(p) = plan_keeping(&l, pos, rate, 30.0, budget * MIB, keep)
                                else {
                                    // Refused only when those do not fit.
                                    assert!(
                                        floor.len() as u64 * piece + 16 * MIB > budget * MIB,
                                        "{at}"
                                    );
                                    continue;
                                };
                                let mut charged = pieces_of(&p.window);
                                charged.extend(&floor);
                                assert!(
                                    charged.len() as u64 * piece + 16 * MIB <= budget * MIB,
                                    "{at}"
                                );
                                assert_eq!(
                                    p.urgent.first().copied(),
                                    floor.first().copied(),
                                    "{at}"
                                );
                                assert!(
                                    p.urgent
                                        .iter()
                                        .all(|i| p.window.iter().any(|r| r.contains(i))),
                                    "{at}"
                                );
                                assert!(
                                    pieces_of(&p.pins).is_subset(&pieces_of(&p.window)),
                                    "{at}"
                                );
                                assert!(p.near <= p.urgent.len(), "{at}");
                                // A read-ahead that is wanted beyond the piece
                                // being read has the next one too.
                                let wanted_bytes = (rate as f64 / 8.0 * 30.0) as u64;
                                let wants_next = l
                                    .pieces(
                                        pos,
                                        pos + wanted_bytes
                                            .max(8 * MIB)
                                            .min(file_len.saturating_sub(pos)),
                                    )
                                    .len()
                                    > 1;
                                if wants_next {
                                    assert!(p.urgent.len() >= 2, "{at}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn clips_merges_and_handles_unaligned_file() {
        let l = Layout {
            file_offset: MIB / 2,
            file_len: 12 * MIB,
            piece_len: MIB as u32,
            total_pieces: 13,
        };
        let p = plan(&l, 11 * MIB, 8_000_000, 30.0, 256 * MIB).unwrap();
        assert_eq!(p.window, vec![0..5, 8..13]);
        assert!(p.urgent.iter().all(|i| *i < 13));
    }
    #[test]
    fn rounded_ranges_fit_and_the_scheduled_pieces_stay_inside() {
        for budget in 32..100 {
            for pos in [0, 123 * MIB + 1, 4096 * MIB - 1] {
                let p = plan(&layout(), pos, 99_000_000, 30.0, budget * MIB).unwrap();
                let fetched: u64 = p
                    .window
                    .iter()
                    .map(|r| u64::from(r.end - r.start) * 4 * MIB)
                    .sum();
                assert!(fetched + 16 * MIB <= budget * MIB);
                assert!(
                    p.urgent
                        .iter()
                        .all(|i| p.window.iter().any(|r| r.contains(i)))
                );
                assert!(p.near <= p.urgent.len());
            }
        }
    }
    #[test]
    fn zero_and_overflow_inputs_are_safe() {
        let empty = Layout {
            file_offset: 0,
            file_len: 0,
            piece_len: 1,
            total_pieces: 0,
        };
        assert!(plan(&empty, 0, 0, 30.0, 32 * MIB).is_some());
        assert!(plan(&empty, 0, 0, f32::NAN, 32 * MIB).is_some());
        assert!(plan(&layout(), 0, u64::MAX, f32::INFINITY, u64::MAX).is_some());
        assert!(
            plan(
                &Layout {
                    file_offset: u64::MAX,
                    file_len: 1,
                    piece_len: 0,
                    total_pieces: 1
                },
                0,
                u64::MAX,
                30.0,
                u64::MAX
            )
            .is_none()
        );
        assert!(bitrate_bps(u64::MAX, Some(1), None) > 0);
    }
    #[test]
    fn urgency_levels_and_seconds() {
        assert_eq!(
            (urgency_for(3.9), urgency_for(9.9), urgency_for(10.0)),
            (Starving, Short, Calm)
        );
        assert_eq!(buffered_seconds(10_000_000, 8_000_000), 10.0);
        assert_eq!(buffered_seconds(1, 0), 0.0);
    }
    #[test]
    fn a_budget_that_only_stops_the_read_ahead_from_growing_is_not_low_storage() {
        let layout = Layout {
            file_offset: 0,
            file_len: 4096 * MIB,
            piece_len: MIB as u32,
            total_pieces: 4096,
        };
        // 37 Mbit/s in 256 MiB. The read-ahead has grown to 67.5 s, which
        // does not fit; the thirty seconds every stream starts with do.
        let p = plan(&layout, 1024 * MIB, 37_000_000, 67.5, 256 * MIB).unwrap();
        assert!((30.0..67.5).contains(&p.read_ahead_s), "{}", p.read_ahead_s);
        assert!(!p.low_storage);
        // Cut below those thirty seconds, storage is low.
        let p = plan(&layout, 1024 * MIB, 37_000_000, 67.5, 128 * MIB).unwrap();
        assert!(p.read_ahead_s < 30.0, "{}", p.read_ahead_s);
        assert!(p.low_storage);
    }
    #[test]
    fn a_smaller_estimate_does_not_give_back_what_the_read_ahead_already_reaches() {
        let l = layout();
        // Sized for 40 Mbit/s, thirty seconds reach this far.
        let big = plan(&l, 1024 * MIB, 40_000_000, 30.0, 256 * MIB).unwrap();
        let reached = big.urgent.last().unwrap() + 1;
        // A moment later the estimate is 10 Mbit/s. Planned afresh, the
        // read-ahead would end much sooner, and everything asked for beyond
        // that would be cancelled and thrown away as it arrived.
        let afresh = plan(&l, 1024 * MIB, 10_000_000, 30.0, 256 * MIB).unwrap();
        assert!(afresh.urgent.len() < big.urgent.len());
        let kept =
            plan_keeping(&l, 1024 * MIB, 10_000_000, 30.0, 256 * MIB, Some(reached)).unwrap();
        assert_eq!(kept.urgent, big.urgent);
        assert!(!kept.low_storage);
        // As the reader moves on, the far end stays where it was until the
        // read-ahead is shorter than its target again.
        let later =
            plan_keeping(&l, 1040 * MIB, 10_000_000, 30.0, 256 * MIB, Some(reached)).unwrap();
        assert_eq!(later.urgent.last().unwrap() + 1, reached);
        // The budget still rules.
        let tight =
            plan_keeping(&l, 1024 * MIB, 10_000_000, 30.0, 64 * MIB, Some(reached)).unwrap();
        assert!(tight.urgent.len() < big.urgent.len());
    }
    #[test]
    fn the_read_ahead_is_kept_only_while_the_reader_is_inside_it() {
        assert_eq!(keep_until(None, 5), None);
        // Reading on inside it.
        assert_eq!(keep_until(Some(&(10..40)), 10), Some(40));
        assert_eq!(keep_until(Some(&(10..40)), 39), Some(40));
        // A seek out of it, forwards or back: nothing of it is kept.
        assert_eq!(keep_until(Some(&(10..40)), 40), None);
        assert_eq!(keep_until(Some(&(10..40)), 3), None);
    }
    fn read_ahead(urgent: Range<u32>, near: usize) -> Plan {
        Plan {
            window: Vec::new(),
            pins: Vec::new(),
            urgent: urgent.collect(),
            near,
            keep_from_piece: 0,
            low_storage: false,
            read_ahead_s: 30.0,
            rewind_s: 0.0,
        }
    }
    #[test]
    fn a_read_ahead_with_a_hole_in_it_still_counts_as_full() {
        // Thirty pieces. One late piece a third of the way in: counted from
        // the read position without a gap that is a read-ahead a third
        // full, and it is all there but one piece.
        let urgent: Vec<u32> = (100..130).collect();
        let all_but = |missing: &[u32]| -> std::collections::HashSet<u32> {
            urgent
                .iter()
                .copied()
                .filter(|p| !missing.contains(p))
                .collect()
        };
        assert!(read_ahead_held(&urgent, &all_but(&[])));
        assert!(read_ahead_held(&urgent, &all_but(&[110])));
        assert!(read_ahead_held(&urgent, &all_but(&[110, 111, 129])));
        // Under nine tenths it is not full, wherever the pieces are missing.
        assert!(!read_ahead_held(&urgent, &all_but(&[126, 127, 128, 129])));
        assert!(!read_ahead_held(&urgent, &all_but(&[100, 110, 120, 129])));
        // At the end of a film there is nothing left to hold.
        assert!(read_ahead_held(&[], &all_but(&[])));
    }
    #[test]
    fn only_the_tail_of_a_file_is_looked_at_before_it_is_held() {
        // Head and tail: the tail is the last stretch, where a container's
        // index is. A jump to the head is the start of playback.
        assert_eq!(tail_pin(&[0..8, 92..100]), Some(92..100));
        // A file so small that head and tail are one stretch has no tail
        // of its own, and neither has no file at all.
        let whole = 0..6;
        assert_eq!(tail_pin(std::slice::from_ref(&whole)), None);
        assert_eq!(tail_pin(&[]), None);
    }
    #[test]
    fn what_a_reader_is_looking_at_comes_first() {
        // The read-ahead is at the start of the film, and the reader is at
        // piece 97 in the pinned tail, which is not held yet: that piece
        // and what follows it are what the player waits for, ahead of the
        // next ten seconds and as much part of the near zone.
        let s = scheduled(&read_ahead(0..30, 5), &[0..8, 92..100], &[], &[97, 98, 99]);
        let expected: Vec<u32> = [97, 98, 99]
            .into_iter()
            .chain(0..5)
            .chain((92..97).rev())
            .chain(5..30)
            .collect();
        assert_eq!((s.pieces, s.near, s.pinned, s.spare), (expected, 8, 5, 0));
    }
    #[test]
    fn the_pinned_pieces_are_scheduled_after_the_near_zone() {
        // Playing from the middle: the next ten seconds, then the head and
        // the tail of the file, then the rest of the read-ahead, and last
        // what is fetched for a cache.
        let s = scheduled(&read_ahead(10..40, 5), &[0..8, 92..100], &[50, 51], &[]);
        let expected: Vec<u32> = (10..15)
            .chain(0..8)
            .chain((92..100).rev())
            .chain(15..40)
            .chain([50, 51])
            .collect();
        assert_eq!((s.pieces, s.near, s.pinned, s.spare), (expected, 5, 16, 2));
    }
    #[test]
    fn the_tail_is_scheduled_from_the_end_of_the_file_backwards() {
        // The index a player reads when it opens a file ends where the file
        // ends: the last piece is the one it cannot do without. The head is
        // read from the start of the file.
        let s = scheduled(&read_ahead(10..40, 5), &[0..8, 92..100], &[], &[]);
        assert_eq!(s.pieces[5..13], [0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(s.pieces[13..21], [99, 98, 97, 96, 95, 94, 93, 92]);
        // A file so small that head and tail are one stretch: in file order.
        let whole = 0..6;
        let s = scheduled(&read_ahead(0..2, 2), std::slice::from_ref(&whole), &[], &[]);
        assert_eq!(s.pieces, [0, 1, 2, 3, 4, 5]);
    }
    #[test]
    fn a_pinned_piece_inside_the_read_ahead_is_scheduled_once() {
        // From the start, the head is the beginning of the read-ahead.
        let s = scheduled(&read_ahead(0..30, 5), &[0..8, 92..100], &[], &[]);
        let expected: Vec<u32> = (0..5).chain((92..100).rev()).chain(5..30).collect();
        assert_eq!((s.pieces, s.near, s.pinned, s.spare), (expected, 5, 8, 0));
        // And near the end, the tail is its end.
        let s = scheduled(&read_ahead(90..100, 3), &[0..8, 92..100], &[], &[]);
        let expected: Vec<u32> = (90..93).chain(0..8).chain(93..100).collect();
        assert_eq!((s.pieces, s.pinned), (expected, 8));
    }
}
