//! Playback window arithmetic; indices are absolute torrent pieces.
use std::ops::Range;

pub const MIB: u64 = 1 << 20;
#[derive(Debug, Clone)]
pub struct Layout {
    pub file_offset: u64,
    pub file_len: u64,
    pub piece_len: u32,
    pub total_pieces: u32,
}
#[derive(Debug, Clone)]
pub struct Plan {
    pub window: Vec<Range<u32>>,
    pub urgent: Vec<u32>,
    pub keep_from_piece: u32,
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
pub fn copies_for(buffered_s: f32) -> u8 {
    if buffered_s < 4.0 {
        3
    } else if buffered_s < 10.0 {
        2
    } else {
        1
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
fn cost(layout: &Layout, pins: &[Range<u32>], pos: u64, ahead: u64, rewind: u64) -> u64 {
    let mut ranges = pins.to_vec();
    ranges.push(layout.pieces(pos.saturating_sub(rewind), pos.saturating_add(ahead)));
    merge(ranges)
        .iter()
        .map(|r| u64::from(r.end - r.start) * u64::from(layout.piece_len))
        .sum::<u64>()
}
/// Plans fetches, retaining rewind without fetching it. Whole pieces and the
/// union of overlapping pins are charged before permitting any window.
pub fn plan(layout: &Layout, play_pos: u64, bitrate_bps: u64, budget: u64) -> Option<Plan> {
    if budget < 32 * MIB || layout.piece_len == 0 {
        return None;
    }
    let pos = play_pos.min(layout.file_len);
    let rate = bitrate_bps.max(1);
    let thirty = ((rate as u128 * 30) / 8).min(u64::MAX as u128) as u64;
    let mut ahead = thirty.max(8 * MIB).min(layout.file_len.saturating_sub(pos));
    let mut rewind = thirty.min(pos);
    let available = budget.saturating_sub(16 * MIB);
    let pins = layout.pins();
    let mut low = false;
    if cost(layout, &pins, pos, ahead, rewind) > available {
        rewind = 0;
        low = true;
    }
    if cost(layout, &pins, pos, ahead, rewind) > available {
        let (mut lo, mut hi) = (0, ahead);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if cost(layout, &pins, pos, mid, rewind) <= available {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        ahead = lo;
    }
    if cost(layout, &pins, pos, ahead, rewind) > available {
        return None;
    }
    let mut window = pins;
    window.push(layout.pieces(pos, pos.saturating_add(ahead)));
    let window = merge(window);
    let ten = ((rate as u128 * 10) / 8).min(u64::MAX as u128) as u64;
    let urgent = layout
        .pieces(pos, pos.saturating_add(ten.min(ahead)))
        .collect();
    Some(Plan {
        window,
        urgent,
        keep_from_piece: layout.pieces(pos.saturating_sub(rewind), pos).start,
        low_storage: low,
        read_ahead_s: buffered_seconds(ahead, rate),
        rewind_s: buffered_seconds(rewind, rate),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn thirty_seconds_with_pins_and_urgency() {
        let p = plan(&layout(), 1024 * MIB, 9_000_000, 256 * MIB).unwrap();
        assert!(!p.low_storage);
        assert_eq!((p.read_ahead_s.round(), p.rewind_s.round()), (30.0, 30.0));
        assert_eq!(p.window, vec![0..1, 256..265, 1023..1024]);
        assert_eq!(p.urgent, vec![256, 257, 258]);
        assert_eq!(p.keep_from_piece, 247);
    }
    #[test]
    fn low_bitrate_has_eight_mib_ahead() {
        let p = plan(&layout(), 100 * MIB, 1_000_000, 256 * MIB).unwrap();
        assert!(p.window.contains(&(25..27)));
    }
    #[test]
    fn drops_rewind_before_ahead_and_refuses_under_floor() {
        let p = plan(&layout(), 1024 * MIB, 9_000_000, 48 * MIB).unwrap();
        assert!(p.low_storage);
        assert_eq!(p.rewind_s, 0.0);
        assert!(p.read_ahead_s >= 10.0 && p.read_ahead_s < 30.0);
        assert!(plan(&layout(), 0, 1, 31 * MIB).is_none());
    }
    #[test]
    fn clips_merges_and_handles_unaligned_file() {
        let l = Layout {
            file_offset: MIB / 2,
            file_len: 12 * MIB,
            piece_len: MIB as u32,
            total_pieces: 13,
        };
        let p = plan(&l, 11 * MIB, 8_000_000, 256 * MIB).unwrap();
        assert_eq!(p.window, vec![0..5, 8..13]);
        assert!(p.urgent.iter().all(|i| *i < 13));
    }
    #[test]
    fn rounded_ranges_fit_and_urgent_stays_inside() {
        for budget in 32..100 {
            for pos in [0, 123 * MIB + 1, 4096 * MIB - 1] {
                let p = plan(&layout(), pos, 99_000_000, budget * MIB).unwrap();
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
            }
        }
    }
    #[test]
    fn zero_and_overflow_inputs_are_safe() {
        assert!(
            plan(
                &Layout {
                    file_offset: 0,
                    file_len: 0,
                    piece_len: 1,
                    total_pieces: 0
                },
                0,
                0,
                32 * MIB
            )
            .is_some()
        );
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
                u64::MAX
            )
            .is_none()
        );
        assert!(bitrate_bps(u64::MAX, Some(1), None) > 0);
    }
    #[test]
    fn copies_and_seconds() {
        assert_eq!(
            (copies_for(12.0), copies_for(9.9), copies_for(3.9)),
            (1, 2, 3)
        );
        assert_eq!(buffered_seconds(10_000_000, 8_000_000), 10.0);
        assert_eq!(buffered_seconds(1, 0), 0.0);
    }
}
