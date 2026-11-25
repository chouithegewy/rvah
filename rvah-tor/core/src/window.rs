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
    /// The read-ahead from the read position, in playback order: what the
    /// block scheduler fetches.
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
pub fn plan(
    layout: &Layout,
    play_pos: u64,
    rate_bps: u64,
    target_s: f32,
    budget: u64,
) -> Option<Plan> {
    if budget < 32 * MIB || layout.piece_len == 0 {
        return None;
    }
    let pos = play_pos.min(layout.file_len);
    let rate = rate_bps.max(1);
    // NaN and negative seconds count as none; the cast saturates.
    let bytes_for = |seconds: f32| (rate as f64 / 8.0 * f64::from(seconds.max(0.0))) as u64;
    let left = layout.file_len.saturating_sub(pos);
    let wanted = bytes_for(target_s).max(8 * MIB).min(left);
    let base = bytes_for(target_s.min(BASE_READ_AHEAD_S))
        .max(8 * MIB)
        .min(left);
    let available = budget.saturating_sub(16 * MIB);
    let pins = layout.pins();
    let fits = |ahead: u64, rewind: u64| cost(layout, &pins, pos, ahead, rewind) <= available;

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
    let mut window = pins;
    window.push(layout.pieces(pos, pos.saturating_add(ahead)));
    let window = merge(window);
    let urgent: Vec<u32> = layout.pieces(pos, pos.saturating_add(ahead)).collect();
    let near = layout
        .pieces(pos, pos.saturating_add(bytes_for(NEAR_S).min(ahead)))
        .len();
    Some(Plan {
        window,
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
}
