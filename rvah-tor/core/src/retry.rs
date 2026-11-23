//! The single-tunnel retry rule: when nothing arrives, move the torrent to a
//! fresh Tor isolation group, at most three times, then give up.
//!
//! [`Retry`] is a pure state machine: it is handed the time and the progress,
//! and answers what to do. The engine ticks it once a second per stream.

use std::time::{Duration, Instant};

/// What the engine should do after a tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    SwapGroup,
    Dead,
}

/// How long nothing may arrive before each step: the 1st, 2nd and 3rd swap,
/// then death. Each wait counts from the last new bytes or the last swap.
const LADDER: [Duration; 4] = [
    Duration::from_secs(15),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// The most swaps between two arrivals of new bytes.
const MAX_SWAPS: usize = LADDER.len() - 1;

/// While playing with less than this many seconds buffered…
const SHORT_BUFFER_S: f32 = 10.0;

/// …a swap comes after this long without new bytes, whatever the rung.
const SHORT_BUFFER_WAIT: Duration = Duration::from_secs(7);

/// How often the engine ticks a stream's ladder.
const TICK: Duration = Duration::from_secs(1);

/// The ladder's state for one stream.
pub struct Retry {
    /// Every duration above is multiplied by this; 1 outside tests.
    scale: f64,
    /// When the current wait began: the last new bytes, swap or the start.
    since: Instant,
    /// The most verified bytes seen; only a rise above it is progress.
    high_water: u64,
    /// Swaps since the last new bytes: the rung of the ladder.
    rung: usize,
    /// Swaps since the start, for the status.
    swaps: u32,
    dead: bool,
}

impl Retry {
    /// A ladder starting now. The engine uses [`Retry::starting_at`].
    pub fn new() -> Self {
        Retry::starting_at(Instant::now())
    }

    /// A ladder whose first wait begins at `start`.
    pub fn starting_at(start: Instant) -> Self {
        Retry::scaled(start, 1.0)
    }

    /// A ladder whose every wait, and the tick period, is multiplied by
    /// `scale`: tests run the whole ladder in seconds.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_scale(scale: f64) -> Self {
        Retry::scaled(Instant::now(), scale)
    }

    pub(crate) fn scaled(start: Instant, scale: f64) -> Self {
        Retry {
            scale,
            since: start,
            high_water: 0,
            rung: 0,
            swaps: 0,
            dead: false,
        }
    }

    /// How often to call [`Retry::tick`].
    pub fn tick_period(&self) -> Duration {
        self.scaled_wait(TICK)
    }

    fn scaled_wait(&self, wait: Duration) -> Duration {
        wait.mul_f64(self.scale)
    }

    /// Called once a second. `bytes_total`: verified bytes so far.
    /// `buffered_s`: playable seconds ahead of the reader (None before the
    /// first read). `playing`: a reader is open.
    ///
    /// Before playback, no new bytes for 15 s gives the first `SwapGroup`;
    /// the 2nd and 3rd follow after 15 s and 30 s more without new bytes,
    /// and `Dead` after 60 s more. New bytes reset the ladder. While playing
    /// with under 10 s buffered, a swap comes after 7 s without new bytes;
    /// it counts toward the same three. Once `Dead`, always `Dead`.
    pub fn tick(
        &mut self,
        now: Instant,
        bytes_total: u64,
        buffered_s: Option<f32>,
        playing: bool,
    ) -> Action {
        if self.dead {
            return Action::Dead;
        }
        if bytes_total > self.high_water {
            self.high_water = bytes_total;
            self.since = now;
            self.rung = 0;
            return Action::None;
        }

        let mut wait = LADDER[self.rung];
        let short_buffer = playing && buffered_s.is_some_and(|s| s < SHORT_BUFFER_S);
        if short_buffer && self.rung < MAX_SWAPS {
            wait = wait.min(SHORT_BUFFER_WAIT);
        }
        let wait = self.scaled_wait(wait);
        if now.saturating_duration_since(self.since) < wait {
            return Action::None;
        }

        // The next wait counts from when this one ran out, not from this
        // tick: a late tick does not push the later rungs out.
        self.since += wait;
        if self.rung < MAX_SWAPS {
            self.rung += 1;
            self.swaps += 1;
            Action::SwapGroup
        } else {
            self.dead = true;
            Action::Dead
        }
    }

    /// Something other than file bytes arrived (the file list): the ladder
    /// starts afresh from `now`, as after new bytes. Swaps so far are kept.
    pub fn progress(&mut self, now: Instant) {
        self.since = now;
        self.rung = 0;
    }

    /// Swaps since the start.
    pub fn swaps(&self) -> u32 {
        self.swaps
    }
}

impl Default for Retry {
    fn default() -> Self {
        Retry::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swaps_after_15s_of_nothing_then_15_30_60_then_dead() {
        let (mut r, t0) = (Retry::new(), Instant::now());
        let at = |s| t0 + Duration::from_secs(s);
        assert!(matches!(r.tick(at(14), 0, None, false), Action::None));
        assert!(matches!(r.tick(at(15), 0, None, false), Action::SwapGroup));
        assert!(matches!(r.tick(at(30), 0, None, false), Action::SwapGroup));
        assert!(matches!(r.tick(at(60), 0, None, false), Action::SwapGroup));
        assert!(matches!(r.tick(at(119), 0, None, false), Action::None));
        assert!(matches!(r.tick(at(120), 0, None, false), Action::Dead));
        assert_eq!(r.swaps(), 3);
    }

    #[test]
    fn new_bytes_reset_the_ladder() {
        let (mut r, t0) = (Retry::new(), Instant::now());
        let at = |s| t0 + Duration::from_secs(s);
        assert_eq!(r.tick(at(15), 0, None, false), Action::SwapGroup);
        assert_eq!(r.tick(at(20), 1 << 20, None, false), Action::None);
        // Back on the first rung: 15 s from the new bytes, not 15 s from the
        // swap (30) nor the second rung's wait.
        assert_eq!(r.tick(at(30), 1 << 20, None, false), Action::None);
        assert_eq!(r.tick(at(34), 1 << 20, None, false), Action::None);
        assert_eq!(r.tick(at(35), 1 << 20, None, false), Action::SwapGroup);
        assert_eq!(r.swaps(), 2);
    }

    #[test]
    fn playing_with_a_short_buffer_swaps_after_7s() {
        let (mut r, t0) = (Retry::new(), Instant::now());
        let at = |s| t0 + Duration::from_secs(s);
        // Bytes stop arriving at 5.
        assert_eq!(r.tick(at(5), 8 << 20, Some(4.0), true), Action::None);
        assert_eq!(r.tick(at(11), 8 << 20, Some(4.0), true), Action::None);
        assert_eq!(r.tick(at(12), 8 << 20, Some(4.0), true), Action::SwapGroup);
        assert_eq!(r.swaps(), 1);
    }

    #[test]
    fn playing_with_a_full_buffer_does_not_swap_at_7s() {
        let (mut r, t0) = (Retry::new(), Instant::now());
        let at = |s| t0 + Duration::from_secs(s);
        assert_eq!(r.tick(at(5), 8 << 20, Some(40.0), true), Action::None);
        assert_eq!(r.tick(at(12), 8 << 20, Some(40.0), true), Action::None);
        assert_eq!(r.tick(at(19), 8 << 20, Some(40.0), true), Action::None);
        assert_eq!(r.tick(at(20), 8 << 20, Some(40.0), true), Action::SwapGroup);
    }

    #[test]
    fn short_buffer_swaps_count_toward_the_same_three() {
        let (mut r, t0) = (Retry::new(), Instant::now());
        let at = |s| t0 + Duration::from_secs(s);
        assert_eq!(r.tick(at(1), 1, Some(2.0), true), Action::None);
        assert_eq!(r.tick(at(8), 1, Some(2.0), true), Action::SwapGroup);
        assert_eq!(r.tick(at(15), 1, Some(2.0), true), Action::SwapGroup);
        assert_eq!(r.tick(at(22), 1, Some(2.0), true), Action::SwapGroup);
        // No 4th swap: death keeps its own wait.
        assert_eq!(r.tick(at(81), 1, Some(2.0), true), Action::None);
        assert_eq!(r.tick(at(82), 1, Some(2.0), true), Action::Dead);
        assert_eq!(r.tick(at(83), 2, Some(2.0), true), Action::Dead);
        assert_eq!(r.swaps(), 3);
    }

    #[test]
    fn the_file_list_arriving_late_gives_a_fresh_15s() {
        let (mut r, t0) = (Retry::new(), Instant::now());
        let at = |s| t0 + Duration::from_secs(s);
        assert_eq!(r.tick(at(15), 0, None, false), Action::SwapGroup);
        // The file list arrives at 29, one second before the 2nd rung ran out.
        r.progress(at(29));
        assert_eq!(r.tick(at(30), 0, None, false), Action::None);
        assert_eq!(r.tick(at(43), 0, None, false), Action::None);
        assert_eq!(r.tick(at(44), 0, None, false), Action::SwapGroup);
        assert_eq!(r.swaps(), 2);
    }

    #[test]
    fn a_late_tick_does_not_push_the_next_rung_out() {
        let (mut r, t0) = (Retry::new(), Instant::now());
        let ms = |ms| t0 + Duration::from_millis(ms);
        // The first rung ran out at 15 s; the tick came 2 s late.
        assert_eq!(r.tick(ms(17_000), 0, None, false), Action::SwapGroup);
        // The 2nd rung counts from 15 s, so it runs out at 30 s, not 32 s.
        assert_eq!(r.tick(ms(29_999), 0, None, false), Action::None);
        assert_eq!(r.tick(ms(30_000), 0, None, false), Action::SwapGroup);
    }

    #[test]
    fn bytes_that_keep_arriving_never_swap() {
        // Received bytes rise by a trickle every second for 40 s while no
        // piece has been verified: the ladder only sees the bytes arriving.
        let (mut r, t0) = (Retry::new(), Instant::now());
        for s in 1..=40u64 {
            let at = t0 + Duration::from_secs(s);
            assert_eq!(
                r.tick(at, s * 16_384, None, false),
                Action::None,
                "at {s} s"
            );
        }
        assert_eq!(r.swaps(), 0);
    }

    #[test]
    fn a_scaled_ladder_runs_faster() {
        let t0 = Instant::now();
        let mut r = Retry::scaled(t0, 0.02);
        let at = |ms| t0 + Duration::from_millis(ms);
        assert_eq!(r.tick_period(), Duration::from_millis(20));
        assert_eq!(r.tick(at(299), 0, None, false), Action::None);
        assert_eq!(r.tick(at(300), 0, None, false), Action::SwapGroup);
        assert_eq!(r.tick(at(600), 0, None, false), Action::SwapGroup);
        assert_eq!(r.tick(at(1200), 0, None, false), Action::SwapGroup);
        assert_eq!(r.tick(at(2400), 0, None, false), Action::Dead);
    }
}
