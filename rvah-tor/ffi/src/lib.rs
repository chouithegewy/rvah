//! Blocking, address-safe UniFFI boundary. Each instance owns one Tokio runtime.
use rvah_tor::{Engine, PrepareRequest, StreamId, Tor, TorTransport};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::runtime::Runtime;
uniffi::setup_scaffolding!();
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum TorError {
    #[error("The companion is stopped")]
    Stopped,
    #[error("The companion could not start")]
    Start,
    #[error("Unknown reader")]
    UnknownReader,
    #[error("The stream could not be read")]
    Read,
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn error(code: &str, message: &str) -> String {
    json!({"error":{"code":code,"message":message}}).to_string()
}
struct RuntimeOwner(Option<Runtime>);
impl Drop for RuntimeOwner {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}
struct Running {
    runtime: RuntimeOwner,
    tor: Arc<Tor>,
    engine: Arc<Engine>,
}
impl Running {
    fn rt(&self) -> &Runtime {
        self.runtime.0.as_ref().expect("owned until drop")
    }
}
struct Slot {
    stream: String,
    len: u64,
    reader: tokio::sync::Mutex<rvah_tor::Reader>,
    cancel: tokio::sync::watch::Sender<bool>,
}
#[derive(uniffi::Object)]
pub struct RvahTor {
    control: Mutex<()>,
    running: Mutex<Option<Arc<Running>>>,
    readers: Mutex<HashMap<u64, Arc<Slot>>>,
    next: AtomicU64,
}
#[uniffi::export]
impl RvahTor {
    #[uniffi::constructor]
    pub fn start(
        state_dir: String,
        cache_dir: String,
        budget_bytes: Option<u64>,
    ) -> Result<Arc<Self>, TorError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|_| TorError::Start)?;
        let (tor, engine) = runtime.block_on(async {
            let state = std::path::PathBuf::from(state_dir);
            let tor = Tor::start(&state.join("state"), &state.join("cache"))
                .await
                .map_err(|_| TorError::Start)?;
            let engine = Engine::new(
                TorTransport::new(tor.clone()),
                cache_dir.into(),
                budget_bytes,
            )
            .await
            .map_err(|_| TorError::Start)?;
            Ok::<_, TorError>((tor, engine))
        })?;
        Ok(Arc::new(Self {
            control: Mutex::new(()),
            running: Mutex::new(Some(Arc::new(Running {
                runtime: RuntimeOwner(Some(runtime)),
                tor,
                engine,
            }))),
            readers: Mutex::default(),
            next: AtomicU64::new(1),
        }))
    }
    pub fn tor_status_json(&self) -> String {
        let Some(run) = self.running() else {
            return json!({"ready":false,"progress":0,"blocked":"Stopped"}).to_string();
        };
        let s = run.tor.status();
        json!({"ready":s.ready,"progress":s.progress,"blocked":s.blocked.map(|_| "Tor is blocked")})
            .to_string()
    }
    pub fn prepare_json(&self, request_json: String) -> String {
        let Ok(request) = serde_json::from_str::<PrepareRequest>(&request_json) else {
            return error("bad_request", "Invalid prepare request");
        };
        let _control = lock(&self.control);
        let Some(run) = self.running() else {
            return error("stopped", "The companion is stopped");
        };
        match run.rt().block_on(run.engine.prepare(request)) {
            Ok(id) => json!({"stream_id":id.0}).to_string(),
            Err(e) => serde_json::to_string(&e)
                .unwrap_or_else(|_| error("bad_request", "Invalid prepare request")),
        }
    }
    pub fn status_json(&self, stream_id: String) -> String {
        self.running()
            .and_then(|r| r.engine.status(&StreamId(stream_id)))
            .map(|s| serde_json::to_string(&s).expect("status serializes"))
            .unwrap_or_else(|| error("unknown_stream", "Unknown stream"))
    }
    pub fn list_json(&self) -> String {
        json!({"streams":self.running().map(|r| r.engine.list()).unwrap_or_default()}).to_string()
    }
    pub fn stop(&self, stream_id: String) {
        let _control = lock(&self.control);
        self.close_stream(&stream_id);
        if let Some(run) = self.running() {
            run.engine.stop(&StreamId(stream_id));
        }
    }
    pub fn open(&self, stream_id: String, offset: u64) -> Result<u64, TorError> {
        let _control = lock(&self.control);
        let run = self.running().ok_or(TorError::Stopped)?;
        self.close_stream(&stream_id);
        let reader = run
            .rt()
            .block_on(run.engine.open(&StreamId(stream_id.clone()), offset))
            .map_err(|_| TorError::Read)?;
        let handle = self.next.fetch_add(1, Ordering::Relaxed);
        let (cancel, _) = tokio::sync::watch::channel(false);
        lock(&self.readers).insert(
            handle,
            Arc::new(Slot {
                stream: stream_id,
                len: reader.len(),
                reader: tokio::sync::Mutex::new(reader),
                cancel,
            }),
        );
        Ok(handle)
    }
    pub fn read(&self, handle: u64, max: u32) -> Result<Vec<u8>, TorError> {
        let slot = lock(&self.readers)
            .get(&handle)
            .cloned()
            .ok_or(TorError::UnknownReader)?;
        let run = self.running().ok_or(TorError::Stopped)?;
        let mut cancel = slot.cancel.subscribe();
        run.rt().block_on(async {
            if *cancel.borrow() {
                return Err(TorError::UnknownReader);
            }
            let read = async {
                let mut reader = slot.reader.lock().await;
                let mut buf = vec![0; (max as usize).min(1024 * 1024)];
                let count = reader.read(&mut buf).await.map_err(|_| TorError::Read)?;
                buf.truncate(count);
                Ok(buf)
            };
            cancellable_read(&mut cancel, read).await
        })
    }
    pub fn length(&self, handle: u64) -> Result<u64, TorError> {
        let slot = lock(&self.readers)
            .get(&handle)
            .cloned()
            .ok_or(TorError::UnknownReader)?;
        Ok(slot.len)
    }
    pub fn close(&self, handle: u64) {
        if let Some(slot) = lock(&self.readers).remove(&handle) {
            slot.cancel.send_replace(true);
        }
    }
    pub fn set_budget(&self, bytes: Option<u64>) {
        if let Some(run) = self.running() {
            run.engine.set_budget(bytes);
        }
    }
    pub fn set_pool(&self, start: Option<u32>) {
        if let Some(run) = self.running() {
            run.engine.set_pool(start);
        }
    }
    /// The most circuits a stream may grow to while its film is short;
    /// none for the default.
    pub fn set_pool_max(&self, max: Option<u32>) {
        if let Some(run) = self.running() {
            run.engine.set_pool_max(max);
        }
    }
    pub fn clear_cache(&self) {
        let _control = lock(&self.control);
        self.close_all();
        if let Some(run) = self.running() {
            run.rt().block_on(run.engine.clear_cache());
        }
    }
    pub fn shutdown(&self) {
        let _control = lock(&self.control);
        self.close_all();
        let run = lock(&self.running).take();
        if let Some(run) = run {
            // Await stream cleanup before shutting its runtime down; otherwise
            // aborted cleanup could leave unowned cache files after idle stop.
            run.rt().block_on(run.engine.clear_cache());
        }
    }
}

/// A close/shutdown must interrupt a reader waiting for the network. A proxy-FD
/// release callback shares its read thread, so a bounded read also lets Android
/// deliver release after a player disappears while the network is silent.
async fn cancellable_read<F, T>(
    cancel: &mut tokio::sync::watch::Receiver<bool>,
    read: F,
) -> Result<T, TorError>
where
    F: std::future::Future<Output = Result<T, TorError>>,
{
    if *cancel.borrow() {
        return Err(TorError::UnknownReader);
    }
    tokio::select! {
        biased;
        _ = cancel.changed() => Err(TorError::UnknownReader),
        result = tokio::time::timeout(std::time::Duration::from_secs(45), read) => result.map_err(|_| TorError::Read)?,
    }
}

impl RvahTor {
    fn running(&self) -> Option<Arc<Running>> {
        lock(&self.running).clone()
    }
    fn close_stream(&self, id: &str) {
        lock(&self.readers).retain(|_, slot| {
            if slot.stream == id {
                slot.cancel.send_replace(true);
                false
            } else {
                true
            }
        });
    }
    fn close_all(&self) {
        for (_, slot) in lock(&self.readers).drain() {
            slot.cancel.send_replace(true);
        }
    }
}
impl Drop for RvahTor {
    fn drop(&mut self) {
        self.shutdown();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn stopped() -> RvahTor {
        RvahTor {
            control: Mutex::new(()),
            running: Mutex::new(None),
            readers: Mutex::default(),
            next: AtomicU64::new(1),
        }
    }
    #[tokio::test]
    async fn close_interrupts_a_blocked_read() {
        let (cancel, mut receiver) = tokio::sync::watch::channel(false);
        let pending = cancellable_read(
            &mut receiver,
            std::future::pending::<Result<Vec<u8>, TorError>>(),
        );
        let task = async {
            tokio::task::yield_now().await;
            cancel.send_replace(true);
        };
        let (result, _) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::join!(pending, task)
        })
        .await
        .expect("close must wake the blocked read");
        assert!(matches!(result, Err(TorError::UnknownReader)));
    }
    #[tokio::test]
    async fn closing_before_read_cannot_be_missed() {
        let (cancel, mut receiver) = tokio::sync::watch::channel(false);
        cancel.send_replace(true);
        assert!(matches!(
            cancellable_read(&mut receiver, async { Ok(vec![1u8]) }).await,
            Err(TorError::UnknownReader)
        ));
    }
    #[test]
    fn malformed_prepare_is_bad_request() {
        assert!(stopped().prepare_json("{}".into()).contains("bad_request"));
    }
    #[test]
    fn missing_stream_is_unknown() {
        assert!(
            stopped()
                .status_json("nope".into())
                .contains("unknown_stream")
        );
    }
    #[test]
    fn unknown_reader_is_error() {
        assert!(matches!(
            stopped().read(42, 4096),
            Err(TorError::UnknownReader)
        ));
    }
    #[test]
    fn shutdown_and_close_are_idempotent() {
        let core = stopped();
        core.close(42);
        core.shutdown();
        core.shutdown();
        assert_eq!(core.list_json(), "{\"streams\":[]}");
    }
}
