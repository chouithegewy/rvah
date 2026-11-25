//! Paces a reader at the video's average bitrate and measures time blocked
//! on actual reads. The player test in the APK separately verifies decoding.
use rvah_tor::{Engine, StreamId};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Default, Clone, Debug)]
pub struct PlaybackStats {
    pub bytes: u64,
    pub stalls: u64,
    pub stall_s: f64,
    pub elapsed_s: f64,
    pub first_read_s: Option<f64>,
    pub eof: bool,
    /// Seconds of video played by the player model (0 for the paced reader).
    pub played_s: f64,
    /// The player model's own buffer in seconds (0 for the paced reader).
    pub buffer_s: f64,
}
impl PlaybackStats {
    pub fn record_wait(&mut self, wait: Duration) {
        if wait > Duration::from_secs(1) {
            self.stalls += 1;
            self.stall_s += wait.as_secs_f64();
        }
    }
}
pub type Shared = Arc<Mutex<PlaybackStats>>;

pub async fn play(
    engine: Arc<Engine>,
    id: StreamId,
    seconds: u64,
    bitrate_bps: u64,
    from: u64,
    stats: Shared,
) -> Result<(), ()> {
    let began = Instant::now();
    let mut reader = engine.open(&id, from).await.map_err(|_| ())?;
    let left = (reader.len() as u128).saturating_sub(u128::from(from));
    let target = ((bitrate_bps as u128 * seconds as u128) / 8).min(left) as u64;
    let bytes_per_s = (bitrate_bps as f64 / 8.0).max(1.0);
    let mut consumed = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    while consumed < target {
        let wanted = (target - consumed).min(buffer.len() as u64) as usize;
        let before = Instant::now();
        let read =
            tokio::time::timeout(Duration::from_secs(30), reader.read(&mut buffer[..wanted])).await;
        let elapsed = before.elapsed();
        let n = match read {
            Ok(Ok(n)) => n,
            _ => {
                let mut s = stats.lock().unwrap();
                s.record_wait(elapsed);
                s.elapsed_s = began.elapsed().as_secs_f64();
                return Err(());
            }
        };
        {
            let mut s = stats.lock().unwrap();
            s.record_wait(elapsed);
            s.bytes += n as u64;
            s.elapsed_s = began.elapsed().as_secs_f64();
            if n > 0 {
                s.first_read_s.get_or_insert(began.elapsed().as_secs_f64());
            }
            if n == 0 {
                s.eof = true;
            }
        }
        if n == 0 {
            break;
        }
        consumed += n as u64;
        // A stall pauses media time; never consume a burst to catch up with
        // wall-clock time, which would exaggerate the moving read-ahead.
        tokio::time::sleep(Duration::from_secs_f64(n as f64 / bytes_per_s)).await;
    }
    stats.lock().unwrap().elapsed_s = began.elapsed().as_secs_f64();
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_reads_blocked_over_one_second_are_stalls() {
        let mut s = PlaybackStats::default();
        for ms in [0, 999, 1000] {
            s.record_wait(Duration::from_millis(ms));
        }
        assert_eq!(s.stalls, 0);
        s.record_wait(Duration::from_millis(1200));
        s.record_wait(Duration::from_millis(3500));
        assert_eq!(s.stalls, 2);
        assert!((s.stall_s - 4.7).abs() < 0.001);
    }
}
