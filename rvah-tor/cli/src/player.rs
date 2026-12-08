//! A player with its own buffer. It reads as fast as it can until it holds
//! `buffer_s` seconds of video beyond its playback clock, then only as fast
//! as it plays. Playback starts at the byte it is given and runs in real time
//! while anything is held; when the clock catches up with what was
//! delivered it stops, and a stop of over a second is a stall.
//!
//! The paced reader in `playback.rs` has no buffer of its own, so it shows
//! what the engine's read-ahead does; this one shows what a real player
//! would see.

use crate::playback::Shared;
use rvah_tor::{Engine, StreamId};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// A stop shorter than this is not counted, as with the paced reader.
const STALL_S: f64 = 1.0;

/// What the reader should do next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Read,
    Wait(Duration),
}

pub struct Model {
    buffer_s: f64,
    bytes_per_s: f64,
    /// Seconds of video handed to the player so far.
    delivered_s: f64,
    /// The playback clock.
    played_s: f64,
    /// The time the clock was last brought up to; `None` before the first byte.
    at: Option<Instant>,
    /// When the clock stopped for want of data, while it is stopped.
    dry_since: Option<Instant>,
    stalls: u64,
    stall_s: f64,
}

impl Model {
    pub fn new(buffer_s: f64, bitrate_bps: u64) -> Self {
        Self {
            buffer_s,
            bytes_per_s: (bitrate_bps as f64 / 8.0).max(1.0),
            delivered_s: 0.0,
            played_s: 0.0,
            at: None,
            dry_since: None,
            stalls: 0,
            stall_s: 0.0,
        }
    }

    /// Brings the playback clock up to `now`: it runs while anything is held.
    fn advance(&mut self, now: Instant) {
        let Some(at) = self.at else { return };
        let elapsed = now.saturating_duration_since(at).as_secs_f64();
        let held = (self.delivered_s - self.played_s).max(0.0);
        if elapsed <= held {
            self.played_s += elapsed;
        } else {
            self.played_s = self.delivered_s;
            self.dry_since
                .get_or_insert(at + Duration::from_secs_f64(held));
        }
        self.at = Some(now);
    }

    /// `bytes` were handed to the player at `now`.
    pub fn delivered(&mut self, now: Instant, bytes: u64) {
        self.advance(now);
        if let Some(since) = self.dry_since.take() {
            let spell = now.saturating_duration_since(since).as_secs_f64();
            if spell > STALL_S {
                self.stalls += 1;
                self.stall_s += spell;
            }
        }
        self.delivered_s += bytes as f64 / self.bytes_per_s;
        self.at.get_or_insert(now);
    }

    /// Read while less than the buffer is held, otherwise wait until there
    /// is room again.
    pub fn next(&mut self, now: Instant) -> Step {
        self.advance(now);
        let held = self.delivered_s - self.played_s;
        if held < self.buffer_s {
            Step::Read
        } else {
            Step::Wait(Duration::from_secs_f64((held - self.buffer_s).max(0.001)))
        }
    }

    /// Stalls so far (count, seconds), a stop still going on included.
    pub fn stalls(&self) -> (u64, f64) {
        if let (Some(since), Some(at)) = (self.dry_since, self.at) {
            let spell = at.saturating_duration_since(since).as_secs_f64();
            if spell > STALL_S {
                return (self.stalls + 1, self.stall_s + spell);
            }
        }
        (self.stalls, self.stall_s)
    }

    pub fn played_s(&self, now: Instant) -> f64 {
        let Some(at) = self.at else { return 0.0 };
        let elapsed = now.saturating_duration_since(at).as_secs_f64();
        self.played_s + elapsed.min((self.delivered_s - self.played_s).max(0.0))
    }

    pub fn delivered_s(&self) -> f64 {
        self.delivered_s
    }
}

/// The byte at which `from_s` seconds into a film of `bitrate_bps` fall:
/// where a player that starts there opens the stream. Never past the last
/// byte of a file of `file_bytes`.
pub fn start_offset(from_s: u64, bitrate_bps: u64, file_bytes: Option<u64>) -> u64 {
    let offset =
        (u128::from(from_s) * u128::from(bitrate_bps) / 8).min(u128::from(u64::MAX)) as u64;
    match file_bytes {
        Some(len) => offset.min(len.saturating_sub(1)),
        None => offset,
    }
}

/// Plays `play_s` seconds through the model, reading from the engine from
/// the byte `from`.
pub async fn play(
    engine: Arc<Engine>,
    id: StreamId,
    play_s: u64,
    buffer_s: f64,
    bitrate_bps: u64,
    from: u64,
    stats: Shared,
) -> Result<(), ()> {
    let began = Instant::now();
    let mut reader = engine.open(&id, from).await.map_err(|_| ())?;
    let mut model = Model::new(buffer_s, bitrate_bps);
    let mut buffer = vec![0u8; 64 * 1024];
    let mut eof = false;
    let publish = |model: &Model, eof: bool| {
        let now = Instant::now();
        let mut s = stats.lock().unwrap();
        (s.stalls, s.stall_s) = model.stalls();
        s.played_s = model.played_s(now);
        s.buffer_s = buffer_s;
        s.elapsed_s = began.elapsed().as_secs_f64();
        s.eof = eof;
    };
    loop {
        let now = Instant::now();
        let step = model.next(now);
        let played = model.played_s(now);
        publish(&model, eof);
        if played >= play_s as f64 || (eof && played >= model.delivered_s()) {
            return Ok(());
        }
        match step {
            Step::Read if !eof => {
                let read =
                    tokio::time::timeout(Duration::from_secs(30), reader.read(&mut buffer)).await;
                match read {
                    Ok(Ok(0)) => eof = true,
                    Ok(Ok(n)) => {
                        model.delivered(Instant::now(), n as u64);
                        let mut s = stats.lock().unwrap();
                        s.bytes += n as u64;
                        s.first_read_s.get_or_insert(began.elapsed().as_secs_f64());
                    }
                    _ => {
                        // The clock ran on while the read hung.
                        model.next(Instant::now());
                        publish(&model, eof);
                        return Err(());
                    }
                }
            }
            // The whole file is in the player: let the clock run.
            Step::Read => tokio::time::sleep(Duration::from_millis(50)).await,
            Step::Wait(wait) => tokio::time::sleep(wait.min(Duration::from_millis(100))).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_until_the_buffer_is_full_then_waits() {
        let t = Instant::now();
        let mut m = Model::new(20.0, 8_000_000);
        assert!(matches!(m.next(t), Step::Read));
        m.delivered(t, 20_000_000); // 20 s of video
        assert!(matches!(m.next(t), Step::Wait(_)));
        // Five seconds later 15 s are held: room again.
        assert!(matches!(m.next(t + Duration::from_secs(5)), Step::Read));
    }

    #[test]
    fn a_gap_longer_than_the_buffer_is_one_stall() {
        let t = Instant::now();
        let mut m = Model::new(20.0, 8_000_000);
        m.delivered(t, 4_000_000); // 4 s held
        m.next(t + Duration::from_secs(10)); // ran dry at 4 s, stopped for 6 s
        m.delivered(t + Duration::from_secs(10), 8_000_000);
        m.next(t + Duration::from_secs(11));
        let (count, seconds) = m.stalls();
        assert_eq!(count, 1);
        assert!((seconds - 6.0).abs() < 0.01, "{seconds}");
        assert!((m.played_s(t + Duration::from_secs(11)) - 5.0).abs() < 0.01);
    }

    #[test]
    fn a_short_dry_spell_is_not_counted() {
        let t = Instant::now();
        let mut m = Model::new(20.0, 8_000_000);
        m.delivered(t, 1_000_000); // 1 s held
        m.delivered(t + Duration::from_millis(1500), 8_000_000); // dry for 0.5 s
        assert_eq!(m.stalls(), (0, 0.0));
    }

    #[test]
    fn a_dry_spell_still_going_on_is_counted() {
        let t = Instant::now();
        let mut m = Model::new(20.0, 8_000_000);
        m.delivered(t, 1_000_000); // 1 s held
        m.next(t + Duration::from_secs(4)); // dry for 3 s and still dry
        let (count, seconds) = m.stalls();
        assert_eq!(count, 1);
        assert!((seconds - 3.0).abs() < 0.01, "{seconds}");
    }

    #[test]
    fn nothing_plays_before_the_first_byte() {
        let t = Instant::now();
        let mut m = Model::new(20.0, 8_000_000);
        m.next(t + Duration::from_secs(30));
        assert_eq!(m.played_s(t + Duration::from_secs(30)), 0.0);
        assert_eq!(m.stalls(), (0, 0.0));
    }
    #[test]
    fn playback_starts_where_the_given_second_falls_at_the_films_bitrate() {
        // 8 Mbit/s is a megabyte a second.
        assert_eq!(start_offset(0, 8_000_000, Some(100_000_000)), 0);
        assert_eq!(start_offset(30, 8_000_000, Some(100_000_000)), 30_000_000);
        // Never past the end: the last byte at most.
        assert_eq!(start_offset(500, 8_000_000, Some(100_000_000)), 99_999_999);
        assert_eq!(start_offset(30, 8_000_000, None), 30_000_000);
        assert_eq!(start_offset(30, 8_000_000, Some(0)), 0);
    }
}
