//! What the engine learns from the reader: how far ahead of real time the
//! player has been served.

use std::time::Instant;

/// The most seconds of lead that are believed.
const LEAD_CAP_S: f64 = 30.0;

/// How much video the player holds beyond what it has played, as far as the
/// reads tell: each read adds what it delivered, and real time drains it at
/// playback speed. It is never negative and never over thirty seconds.
///
/// A player reads far ahead into its own buffer. Counted from the read
/// position alone, such a player always looks about to run dry; with its
/// lead it does not. A paused player's lead drains to nothing although its
/// buffer is full: the estimate errs toward urgency, never away from it. A
/// player running faster than normal speed has less than this says.
#[derive(Debug, Default)]
pub struct Lead {
    seconds: f64,
    at: Option<Instant>,
}
impl Lead {
    pub fn new() -> Self {
        Self::default()
    }
    /// At a seek or a new reader: nothing is known of the player's buffer.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    fn drained(&self, now: Instant) -> f64 {
        self.at.map_or(0.0, |at| {
            (self.seconds - now.saturating_duration_since(at).as_secs_f64()).max(0.0)
        })
    }
    /// `bytes` of a stream of `rate_bps` were handed to the player at `now`.
    pub fn delivered(&mut self, now: Instant, bytes: u64, rate_bps: u64) {
        let added = bytes as f64 * 8.0 / rate_bps.max(1) as f64;
        self.seconds = (self.drained(now) + added).min(LEAD_CAP_S);
        self.at = Some(now);
    }
    pub fn seconds(&self, now: Instant) -> f32 {
        self.drained(now) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn the_lead_is_what_the_player_took_beyond_real_time() {
        let t = Instant::now();
        let mut lead = Lead::new();
        lead.delivered(t, 20_000_000, 8_000_000); // 20 s of video at once
        lead.delivered(t + s(5), 10_000_000, 8_000_000); // 10 s more, five seconds on
        assert!((lead.seconds(t + s(5)) - 25.0).abs() < 0.01);
        // It plays on.
        assert!((lead.seconds(t + s(10)) - 20.0).abs() < 0.01);
    }
    #[test]
    fn the_lead_is_never_negative_never_over_thirty_and_restarts_at_a_seek() {
        let t = Instant::now();
        let mut lead = Lead::new();
        assert_eq!(lead.seconds(t), 0.0);
        lead.delivered(t, 1_000_000, 8_000_000);
        // A long pause: the player may hold more, but nothing says so.
        assert_eq!(lead.seconds(t + s(600)), 0.0);
        lead.delivered(t + s(600), 500_000_000, 8_000_000);
        assert_eq!(lead.seconds(t + s(600)), 30.0);
        assert!((lead.seconds(t + s(610)) - 20.0).abs() < 0.01);
        lead.reset();
        assert_eq!(lead.seconds(t + s(610)), 0.0);
    }
    #[test]
    fn a_reader_paced_at_the_bitrate_has_no_lead() {
        let t = Instant::now();
        let mut lead = Lead::new();
        for i in 0..60 {
            lead.delivered(t + s(i), 1_000_000, 8_000_000);
        }
        assert!(lead.seconds(t + s(60)) < 0.01);
    }
}
