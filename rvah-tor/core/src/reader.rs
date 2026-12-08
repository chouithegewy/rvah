//! A single cancellable reader per stream. Replacement wakes pending reads.
use crate::{Engine, StreamId};
use librqbit::FileStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, Notify};

/// A read that takes at least this long had to wait for a piece.
const WAITED: std::time::Duration = std::time::Duration::from_millis(100);

pub(crate) struct Playback {
    pub io: Mutex<Option<FileStream>>,
    pub generation: AtomicU64,
    /// Where the reader is.
    pub position: AtomicU64,
    /// How often the window was recomputed for a read.
    pub window_refreshes: AtomicU64,
    /// Where the stream is planned from: the reader's position, except
    /// while the reader is only looking at something that is already held
    /// (see `Engine::settle`).
    pub planned: AtomicU64,
    /// Where such a look began.
    pub look: std::sync::Mutex<Option<u64>>,
    pub reading: AtomicBool,
    pub active: AtomicBool,
    pub last_read: std::sync::Mutex<Instant>,
    pub changed: Notify,
    /// How far ahead of real time the player has been served.
    pub lead: std::sync::Mutex<crate::adapt::Lead>,
    /// The bitrate the stream is sized for.
    pub rate_bps: AtomicU64,
    /// The bitrate for turning what the player took into seconds of video:
    /// 0 while it is only assumed (no runtime, nothing measured yet).
    pub lead_rate_bps: AtomicU64,
    /// How fast the player really reads.
    pub consumption: std::sync::Mutex<crate::adapt::Consumption>,
}
impl Default for Playback {
    fn default() -> Self {
        Self {
            io: Mutex::new(None),
            generation: AtomicU64::new(0),
            position: AtomicU64::new(0),
            window_refreshes: AtomicU64::new(0),
            planned: AtomicU64::new(0),
            look: std::sync::Mutex::new(None),
            reading: AtomicBool::new(false),
            active: AtomicBool::new(false),
            last_read: std::sync::Mutex::new(Instant::now()),
            changed: Notify::new(),
            lead: Default::default(),
            rate_bps: AtomicU64::new(0),
            lead_rate_bps: AtomicU64::new(0),
            consumption: Default::default(),
        }
    }
}
impl Playback {
    /// Counts as a read for the rule that stops a stream nobody has read
    /// for ten minutes: for a host whose player holds the stream open and
    /// takes nothing for a while, as a paused one with a full buffer does.
    pub fn keep_alive(&self) {
        *crate::engine::lock(&self.last_read) = Instant::now();
    }
    pub fn cancel(&self) -> u64 {
        let gen_id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.active.store(false, Ordering::SeqCst);
        self.changed.notify_waiters();
        gen_id
    }
}
/// While a reader is in its read-ahead, the stream's window is recomputed
/// for it at most this often. It was recomputed before every read: 8 to 11
/// ms a time on a TV, some hundred times a second for a player that reads
/// 64 KiB at a time, which alone held the reads under 6 MiB/s, and less
/// with more peers at the lock it takes. A window a tenth of a second old
/// is at most a tenth of a second of film behind. A reader anywhere else
/// (looking at the end of the file, or past what is planned) has its
/// window computed before every read, as before: such a read may wait for
/// a piece that only a new window asks for.
///
/// And it is recomputed whenever the reader has moved a second of film
/// since the last time, however quickly: the schedule puts the next ten
/// seconds from where the window was computed first, and a reader that
/// races through held film and then waits must find the piece it waits
/// for among them.
const REFRESH_EVERY: std::time::Duration = std::time::Duration::from_millis(100);
pub struct Reader {
    pub(crate) engine: Weak<Engine>,
    pub(crate) playback: Arc<Playback>,
    pub(crate) id: StreamId,
    pub(crate) generation: u64,
    pub(crate) len: u64,
    /// When the window was last computed for this reader, and where the
    /// reader was then.
    pub(crate) refreshed: Instant,
    pub(crate) refreshed_at: u64,
}
impl Reader {
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// See [`Playback::keep_alive`].
    pub fn keep_alive(&self) {
        self.playback.keep_alive();
    }
    pub async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let cancelled = || std::io::Error::new(std::io::ErrorKind::Interrupted, "reader closed");
        let engine = self.engine.upgrade().ok_or_else(cancelled)?;
        let at = self.playback.position.load(Ordering::SeqCst);
        // A second of film, at the rate the plan's next ten seconds are
        // sized with (assumed, for a film whose runtime is not known, until
        // its reading has been measured).
        let second = (self.playback.rate_bps.load(Ordering::Relaxed) / 8).max(64 << 10);
        if !engine.settled_inside(&self.id)
            || self.refreshed.elapsed() >= REFRESH_EVERY
            || at.abs_diff(self.refreshed_at) >= second
        {
            engine
                .refresh_reader(&self.id)
                .await
                .map_err(std::io::Error::other)?;
            self.refreshed = Instant::now();
            self.refreshed_at = at;
        }
        let mut guard = self.playback.io.lock().await;
        let notified = self.playback.changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.playback.generation.load(Ordering::SeqCst) != self.generation {
            return Err(cancelled());
        }
        let inner = guard.as_mut().ok_or_else(cancelled)?;
        self.playback.reading.store(true, Ordering::SeqCst);
        struct Reading<'a>(&'a AtomicBool);
        impl Drop for Reading<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let reading = Reading(&self.playback.reading);
        let began = Instant::now();
        let result = tokio::select! {biased; _=&mut notified=>Err(cancelled()), result=inner.read(buf)=>result};
        self.playback
            .position
            .store(inner.position(), Ordering::SeqCst);
        let now = Instant::now();
        *crate::engine::lock(&self.playback.last_read) = now;
        if let Ok(delivered) = &result
            && *delivered > 0
        {
            // What a player reads while it only looks at something (the
            // index at the end of the file) is not film in its hand.
            if crate::engine::lock(&self.playback.look).is_none() {
                crate::engine::lock(&self.playback.lead).delivered(
                    now,
                    *delivered as u64,
                    self.playback.lead_rate_bps.load(Ordering::Relaxed),
                );
            }
            // A read that took this long waited for the engine to fetch.
            let waited = now.duration_since(began) >= WAITED;
            crate::engine::lock(&self.playback.consumption).record(now, *delivered as u64, waited);
        }
        drop(reading);
        drop(guard);
        result
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        if self
            .playback
            .generation
            .compare_exchange(
                self.generation,
                self.generation + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
        {
            self.playback.active.store(false, Ordering::SeqCst);
            self.playback.changed.notify_waiters();
            if let Ok(mut guard) = self.playback.io.try_lock() {
                guard.take();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A player that holds a connection open and reads nothing (it is
    /// paused, with its own buffer full) still counts as reading.
    #[test]
    fn keeping_alive_counts_as_a_read() {
        let playback = Playback::default();
        *crate::engine::lock(&playback.last_read) = Instant::now() - Duration::from_secs(590);
        playback.keep_alive();
        assert!(crate::engine::lock(&playback.last_read).elapsed() < Duration::from_secs(1));
    }
}
