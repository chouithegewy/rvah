//! What the engine learns from the reader and from how delivery goes: how
//! far ahead of real time the player has been served, how fast it really
//! reads, and how long a read-ahead this stream needs.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The read-ahead every stream starts with, and never goes below.
const READ_AHEAD_MIN_S: f32 = 30.0;
/// The most read-ahead a stream is given, the cache budget permitting.
const READ_AHEAD_MAX_S: f32 = 120.0;
/// A dip grows the read-ahead by this much.
const GROW: f32 = 1.5;
/// After this long without a dip it shrinks again, by this much.
const CALM: Duration = Duration::from_secs(180);
const SHRINK: f32 = 0.85;

/// How long a read-ahead the stream needs, learnt from how delivery goes.
///
/// When the read-ahead was full and then fell under a third, delivery was
/// bursty enough to nearly empty it: the target grows by half, up to two
/// minutes. After three minutes without such a dip it shrinks by 15 %, back
/// toward thirty seconds. A read-ahead that was never full (start-up, a
/// player filling its own buffer, the moments after a seek) has not dipped.
#[derive(Debug)]
pub struct ReadAhead {
    target_s: f32,
    was_full: bool,
    /// The last dip or shrink, or the first observation.
    since: Option<Instant>,
}
impl Default for ReadAhead {
    fn default() -> Self {
        Self {
            target_s: READ_AHEAD_MIN_S,
            was_full: false,
            since: None,
        }
    }
}
impl ReadAhead {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn target_s(&self) -> f32 {
        self.target_s
    }
    /// `ahead_s` seconds are ready behind the read position at `now`.
    pub fn observe(&mut self, now: Instant, ahead_s: f32) {
        let since = *self.since.get_or_insert(now);
        if ahead_s >= self.target_s * 0.9 {
            self.was_full = true;
        } else if self.was_full && ahead_s < self.target_s / 3.0 {
            self.target_s = (self.target_s * GROW).min(READ_AHEAD_MAX_S);
            self.was_full = false;
            self.since = Some(now);
            return;
        }
        if self.target_s > READ_AHEAD_MIN_S && now.saturating_duration_since(since) >= CALM {
            self.target_s = (self.target_s * SHRINK).max(READ_AHEAD_MIN_S);
            self.since = Some(now);
        }
    }
    /// At a seek: the read-ahead starts again from empty, which is no dip.
    pub fn reset(&mut self) {
        self.was_full = false;
    }
}

/// The seconds of reading that are remembered.
const MEMORY_S: u64 = 60;
/// The length of the spans the reading rate is taken over.
const SPAN_S: u64 = 10;
/// A span still counts as steady reading with this many seconds in which a
/// read had to wait.
const WAITS_TOLERATED: usize = 2;
/// A rate is taken from this many spans of steady reading at least: 24
/// seconds of it. A player that fills a buffer of its own reads far faster
/// than it plays for ten or fifteen seconds; alone, that is no measurement.
const SPANS_NEEDED: usize = 15;

/// How fast the player really reads, for sizing the read-ahead when the
/// film's bitrate is not known or runs above its average.
///
/// The rate is the typical (median) ten seconds of the last minute, counting
/// only spans in which the player read in every second and hardly ever had
/// to wait for the engine. A reader that waits is being served as fast as
/// the engine can, which says nothing about what it needs; a second without
/// a read is a pause or a burst; a single gulp does not move a median. A
/// wait now and then is let pass: a player that is only just kept up with
/// would otherwise never be measured, and it is the one whose rate matters.
#[derive(Debug, Default)]
pub struct Consumption {
    origin: Option<Instant>,
    seconds: VecDeque<Second>,
}
#[derive(Debug)]
struct Second {
    index: u64,
    bytes: u64,
    waited: bool,
}
impl Consumption {
    pub fn new() -> Self {
        Self::default()
    }
    /// The player read `bytes` at `now`; `waited` when the read had to wait
    /// for the engine to fetch something.
    pub fn record(&mut self, now: Instant, bytes: u64, waited: bool) {
        let origin = *self.origin.get_or_insert(now);
        let index = now.saturating_duration_since(origin).as_secs();
        match self.seconds.back_mut() {
            Some(last) if last.index == index => {
                last.bytes += bytes;
                last.waited |= waited;
            }
            _ => self.seconds.push_back(Second {
                index,
                bytes,
                waited,
            }),
        }
        while self
            .seconds
            .front()
            .is_some_and(|s| s.index + MEMORY_S < index)
        {
            self.seconds.pop_front();
        }
    }
    /// The typical reading rate in bits per second, when the last minute
    /// holds at least one span of steady, unhindered reading.
    pub fn typical_bps(&self, now: Instant) -> Option<u64> {
        // The second in progress is not complete.
        let current = now.saturating_duration_since(self.origin?).as_secs();
        let first = current.saturating_sub(MEMORY_S);
        let mut spans = Vec::new();
        for start in first..=current.checked_sub(SPAN_S)? {
            let mut read = [None; SPAN_S as usize];
            for second in &self.seconds {
                if (start..start + SPAN_S).contains(&second.index) {
                    read[(second.index - start) as usize] = Some((second.bytes, second.waited));
                }
            }
            let every_second = read
                .iter()
                .all(|second| matches!(second, Some((bytes, _)) if *bytes > 0));
            let waits = read
                .iter()
                .filter(|second| matches!(second, Some((_, true))))
                .count();
            if every_second && waits <= WAITS_TOLERATED {
                spans.push(read.iter().flatten().map(|(bytes, _)| bytes).sum::<u64>());
            }
        }
        if spans.len() < SPANS_NEEDED {
            return None;
        }
        spans.sort_unstable();
        spans
            .get(spans.len() / 2)
            .map(|bytes| bytes.saturating_mul(8) / SPAN_S)
    }
}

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
    /// A rate of 0 says it is not known (no runtime, and the player's reading
    /// not yet measured): the bytes may be a second of video or a minute of
    /// it, so they are credited as nothing.
    pub fn delivered(&mut self, now: Instant, bytes: u64, rate_bps: u64) {
        let added = match rate_bps {
            0 => 0.0,
            rate => bytes as f64 * 8.0 / rate as f64,
        };
        self.seconds = (self.drained(now) + added).min(LEAD_CAP_S);
        self.at = Some(now);
    }
    pub fn seconds(&self, now: Instant) -> f32 {
        self.drained(now) as f32
    }
}

/// A stream is ready to play with this many seconds buffered.
pub const NEEDED_S: f32 = 10.0;
/// And with this many when it is filling fast: taking in `QUICK_INFLOW` times
/// what it plays, over the last `INFLOW_WINDOW`. The ten seconds are there to
/// carry a player through a dip; a stream that fills at twice its bitrate
/// has five more in hand five seconds later.
///
/// Measured on eighteen starts of a 6 Mbit/s film: five seconds were held a
/// median of one second before ten were (up to 4.2 s), and replayed from
/// there none of them ran dry.
pub const QUICK_NEEDED_S: f32 = 5.0;
const QUICK_INFLOW: f64 = 2.0;
const INFLOW_WINDOW: Duration = Duration::from_secs(2);

/// How many seconds must be buffered before a stream of `bitrate_bps`
/// whose read-ahead grows by `inflow` bytes a second is ready. `known`:
/// the bitrate is more than an assumption.
pub fn needed_s(inflow: Option<f64>, bitrate_bps: u64, known: bool) -> f32 {
    let plays = bitrate_bps as f64 / 8.0;
    match inflow {
        Some(inflow) if known && plays > 0.0 && inflow >= QUICK_INFLOW * plays => QUICK_NEEDED_S,
        _ => NEEDED_S,
    }
}

/// How fast a total grows: by how much over the last two seconds.
#[derive(Debug, Default)]
pub struct Inflow {
    /// The total at moments it was read, oldest first.
    samples: VecDeque<(Instant, u64)>,
}
impl Inflow {
    /// `total` bytes have arrived by `now`.
    pub fn observe(&mut self, now: Instant, total: u64) {
        // Readings closer together than this add nothing.
        if let Some(&(last, _)) = self.samples.back()
            && now.saturating_duration_since(last) < Duration::from_millis(50)
        {
            return;
        }
        self.samples.push_back((now, total));
        // The newest reading that is a window old stays; older ones go.
        while self.samples.len() > 2
            && now.saturating_duration_since(self.samples[1].0) >= INFLOW_WINDOW
        {
            self.samples.pop_front();
        }
    }
    /// Bytes a second over the last two seconds, as of the last reading;
    /// nothing until two seconds have been watched.
    pub fn bytes_per_s(&self) -> Option<f64> {
        let (&(from, before), &(to, total)) = (self.samples.front()?, self.samples.back()?);
        let span = to.saturating_duration_since(from);
        (span >= INFLOW_WINDOW).then(|| total.saturating_sub(before) as f64 / span.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn a_dip_after_full_grows_the_target_by_half_up_to_120() {
        let t = Instant::now();
        let mut ahead = ReadAhead::new();
        assert_eq!(ahead.target_s(), 30.0);
        let mut at = t;
        for expected in [45.0, 67.5, 101.25, 120.0, 120.0] {
            at += s(1);
            ahead.observe(at, ahead.target_s()); // full
            at += s(1);
            ahead.observe(at, ahead.target_s() / 3.0 - 0.1); // under a third
            assert_eq!(ahead.target_s(), expected);
        }
    }
    #[test]
    fn a_low_buffer_that_was_never_full_is_not_a_dip() {
        let t = Instant::now();
        let mut ahead = ReadAhead::new();
        // Start-up, or a player filling its own buffer: never full, never a dip.
        for i in 0..100 {
            ahead.observe(t + s(i), 2.0);
        }
        assert_eq!(ahead.target_s(), 30.0);
        // Full, then a seek empties it: not a dip either.
        ahead.observe(t + s(100), 30.0);
        ahead.reset();
        ahead.observe(t + s(101), 0.0);
        assert_eq!(ahead.target_s(), 30.0);
        // A fall to half is not a dip.
        ahead.observe(t + s(102), 30.0);
        ahead.observe(t + s(103), 15.0);
        assert_eq!(ahead.target_s(), 30.0);
    }
    #[test]
    fn three_calm_minutes_shrink_it_by_15_percent_not_below_30() {
        let t = Instant::now();
        let mut ahead = ReadAhead::new();
        ahead.observe(t, 30.0);
        ahead.observe(t + s(1), 5.0); // a dip: 45 s
        assert_eq!(ahead.target_s(), 45.0);
        ahead.observe(t + s(180), 45.0);
        assert_eq!(ahead.target_s(), 45.0); // 179 s since the dip
        ahead.observe(t + s(181), 45.0);
        assert_eq!(ahead.target_s(), 45.0 * 0.85);
        ahead.observe(t + s(361), 40.0);
        assert!((ahead.target_s() - 45.0 * 0.85 * 0.85).abs() < 0.001);
        ahead.observe(t + s(541), 40.0);
        assert_eq!(ahead.target_s(), 30.0);
        ahead.observe(t + s(1000), 40.0);
        assert_eq!(ahead.target_s(), 30.0);
    }
    #[test]
    fn the_reading_rate_is_the_typical_ten_seconds_without_waiting() {
        let t = Instant::now();
        let mut reads = Consumption::new();
        // A minute at 5 MB/s, in two reads a second.
        for i in 0..120 {
            reads.record(t + Duration::from_millis(500 * i), 2_500_000, false);
        }
        assert_eq!(reads.typical_bps(t + s(60)), Some(40_000_000));
    }
    #[test]
    fn a_gulp_does_not_set_the_reading_rate() {
        let t = Instant::now();
        let mut reads = Consumption::new();
        for i in 0..60 {
            // One second in which the player took a hundred times as much.
            let bytes = if i == 30 { 100_000_000 } else { 1_000_000 };
            reads.record(t + s(i), bytes, false);
        }
        assert_eq!(reads.typical_bps(t + s(60)), Some(8_000_000));
    }
    #[test]
    fn seconds_in_which_the_reader_waited_do_not_count() {
        let t = Instant::now();
        let mut reads = Consumption::new();
        // The reader is served as fast as the engine can: every second it waits.
        for i in 0..60 {
            reads.record(t + s(i), 3_000_000, true);
        }
        assert_eq!(reads.typical_bps(t + s(60)), None);
        // Then it is paced by the player for thirty seconds.
        for i in 60..90 {
            reads.record(t + s(i), 1_000_000, false);
        }
        assert_eq!(reads.typical_bps(t + s(90)), Some(8_000_000));
    }
    #[test]
    fn under_24_seconds_of_steady_reading_there_is_no_rate_and_old_reads_are_forgotten() {
        let t = Instant::now();
        let mut reads = Consumption::new();
        assert_eq!(reads.typical_bps(t), None);
        for i in 0..23 {
            reads.record(t + s(i), 1_000_000, false);
        }
        assert_eq!(reads.typical_bps(t + s(23)), None);
        reads.record(t + s(23), 1_000_000, false);
        assert_eq!(reads.typical_bps(t + s(24)), Some(8_000_000));
        // Two minutes without a read: nothing recent to go by.
        assert_eq!(reads.typical_bps(t + s(130)), None);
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
    #[test]
    fn nothing_is_credited_while_the_rate_is_not_known() {
        let t = Instant::now();
        let mut lead = Lead::new();
        // No runtime and no measurement yet: these bytes may be a second of
        // video or a minute of it.
        lead.delivered(t, 20_000_000, 0);
        assert_eq!(lead.seconds(t), 0.0);
        // What was credited before goes on draining.
        lead.delivered(t, 10_000_000, 8_000_000);
        lead.delivered(t + s(4), 10_000_000, 0);
        assert!((lead.seconds(t + s(4)) - 6.0).abs() < 0.01);
    }
    #[test]
    fn a_read_that_waited_now_and_then_does_not_stop_the_measurement() {
        let t = Instant::now();
        let mut reads = Consumption::new();
        // A minute at 5 MB/s; every ninth second the read had to wait.
        for i in 0..60 {
            reads.record(t + s(i), 5_000_000, i % 9 == 0);
        }
        assert_eq!(reads.typical_bps(t + s(60)), Some(40_000_000));
    }
    #[test]
    fn a_player_filling_its_buffer_is_not_a_measurement() {
        let t = Instant::now();
        let mut reads = Consumption::new();
        // Fourteen seconds at five times the film's megabyte a second, never
        // waiting: a player taking what is ready into a buffer of its own.
        for i in 0..14 {
            reads.record(t + s(i), 5_000_000, false);
        }
        assert_eq!(reads.typical_bps(t + s(14)), None);
        // Then it reads as it plays. Soon most of what is remembered is that.
        for i in 14..60 {
            reads.record(t + s(i), 1_000_000, false);
        }
        assert_eq!(reads.typical_bps(t + s(60)), Some(8_000_000));
    }

    #[test]
    fn inflow_is_what_arrived_over_the_last_two_seconds() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut inflow = Inflow::default();
        // Nothing is known until two seconds have been watched.
        inflow.observe(at(0), 0);
        inflow.observe(at(1000), 1 << 20);
        assert_eq!(inflow.bytes_per_s(), None);
        inflow.observe(at(2000), 3 << 20);
        assert_eq!(inflow.bytes_per_s(), Some(1.5 * 1048576.0));
        // Half a second on, the two seconds start at the sample one second
        // in: the newest that is two seconds old or more is the one at 0.
        inflow.observe(at(2500), 4 << 20);
        assert_eq!(inflow.bytes_per_s(), Some(4.0 * 1048576.0 / 2.5));
        // What arrived a while ago no longer counts.
        inflow.observe(at(3500), 4 << 20);
        inflow.observe(at(4500), 4 << 20);
        assert_eq!(inflow.bytes_per_s(), Some(0.0));
    }

    #[test]
    fn a_stream_that_takes_in_twice_its_bitrate_is_ready_with_five_seconds() {
        // 8 Mbit/s plays a million bytes a second.
        assert_eq!(needed_s(None, 8_000_000, true), 10.0);
        assert_eq!(needed_s(Some(1_900_000.0), 8_000_000, true), 10.0);
        assert_eq!(needed_s(Some(2_000_000.0), 8_000_000, true), 5.0);
        // A bitrate that is only assumed promises nothing: with no running
        // time the stream is sized for 8 Mbit/s, and the film may play
        // several times that.
        assert_eq!(needed_s(Some(2_000_000.0), 8_000_000, false), 10.0);
        assert_eq!(needed_s(Some(2_000_000.0), 0, true), 10.0);
    }
}
