//! The engine: one torrent session, and the streams it prepares.
//!
//! A stream is one video file of one torrent. [`Engine::prepare`] takes a bare
//! info hash and answers with a [`StreamId`] without waiting for the torrent;
//! the metadata is fetched by a spawned task, and [`Engine::status`] reports
//! the progress without ever waiting for the engine.
//!
//! Nothing here logs info hashes, peer addresses, tracker URLs or file names,
//! and errors handed to callers carry none of them.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ConnectionOptions, ManagedTorrent,
    PeerConnectionOptions, PeerConnector, Session, SessionOptions, TrackerFetch,
    generate_azereus_style,
};
use sha2::{Digest, Sha256};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{Interval, MissedTickBehavior};

use crate::api::{DeadReason, PrepareError, PrepareRequest, Stage, State, StreamId, StreamStatus};
use crate::peer_book::{InfoHash, PeerBook};
use crate::pick::pick_file;
use crate::retry::{Action, Retry};
use crate::trackers;

/// How the engine reaches the outside; tests supply a loopback implementation.
pub trait Transport: Send + Sync + 'static {
    /// Opens every outgoing peer connection.
    fn connector(&self) -> Arc<dyn PeerConnector>;
    /// Performs every tracker request.
    fn tracker_fetch(&self) -> TrackerFetch;
    /// A fresh isolation group for later connections.
    fn swap_group(&self);
    /// (ready for traffic, progress in percent)
    fn ready(&self) -> (bool, u8);
}

/// Seconds of playback that must be on disk, from the file's start, before a
/// stream is ready.
const NEEDED_S: f32 = 10.0;

/// The bitrate assumed when the runtime is not known: 8 Mbit/s.
const DEFAULT_BITRATE_BPS: u64 = 8_000_000;

/// How long `prepare` waits for a transport that has not started at all.
const TRANSPORT_WAIT: Duration = Duration::from_secs(5);

/// How often the transport's readiness is polled.
const TRANSPORT_POLL: Duration = Duration::from_millis(200);

/// What peers are told this client is; the engine's default names the library.
const CLIENT_NAME_AND_VERSION: &str = "qBittorrent/5.0.4";

/// The matching Azureus-style peer id prefix (`-qB5040-`).
const PEER_ID_CLIENT: [u8; 2] = *b"qB";
const PEER_ID_VERSION: (u8, u8, u8, u8) = (5, 0, 4, 0);

/// The most peers per torrent (and parallel metadata attempts).
const PEER_LIMIT: usize = 60;

const PEER_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const PEER_READ_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// Locks a mutex, ignoring poisoning: every value behind these locks stays
/// consistent between statements.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One engine session and its streams.
pub struct Engine {
    session: Arc<Session>,
    transport: Arc<dyn Transport>,
    cache_dir: PathBuf,
    budget: Option<u64>,
    /// Mixed into stream ids so that they do not reveal the info hash.
    salt: [u8; 16],
    streams: Mutex<HashMap<StreamId, Arc<Stream>>>,
    /// The deletion still running for a stopped stream, by id. A new stream
    /// with the same id waits for it, as it writes to the same folder.
    cleanups: Mutex<HashMap<StreamId, Cleanup>>,
    peers: PeerBook,
    runtime: tokio::runtime::Handle,
    /// Multiplies every wait of the retry ladder; 1 outside tests.
    ladder_scale: f64,
    /// A pause before the next cleanup removes anything; set by tests only.
    next_cleanup_delay: Mutex<Option<Duration>>,
}

/// A stopped stream's deletion. It runs in its own task; any number of
/// waiters can await it, and none of them can cancel it.
#[derive(Clone)]
struct Cleanup {
    done: AbortHandle,
    wait: Shared<BoxFuture<'static, ()>>,
}

impl Cleanup {
    fn spawn(
        runtime: &tokio::runtime::Handle,
        work: impl Future<Output = ()> + Send + 'static,
    ) -> Self {
        let task = runtime.spawn(work);
        Cleanup {
            done: task.abort_handle(),
            wait: async move {
                let _ = task.await;
            }
            .boxed()
            .shared(),
        }
    }
}

/// What a stream asked for, and where it is.
struct Stream {
    info_hash: InfoHash,
    season: Option<u32>,
    episode: Option<u32>,
    runtime_s: Option<u32>,
    phase: Mutex<Phase>,
    /// Moves to a fresh isolation group so far.
    swaps: AtomicU32,
    task: Mutex<Option<JoinHandle<()>>>,
    /// The cleanup of the stream this one replaced, which must end before
    /// this stream's files are touched. A stop of this stream waits for it
    /// too, so that a cleanup is never lost when its waiter is aborted.
    inherited_cleanup: Option<Cleanup>,
}

#[derive(Clone)]
enum Phase {
    /// Waiting for the transport, peers or the metadata.
    Starting,
    /// The file is chosen and selected in the engine.
    Chosen(Chosen),
    Dead(DeadReason),
}

#[derive(Clone)]
struct Chosen {
    handle: Arc<ManagedTorrent>,
    file_id: usize,
    file_name: String,
    file_bytes: u64,
    bitrate_bps: u64,
}

impl Stream {
    fn set(&self, phase: Phase) {
        *lock(&self.phase) = phase;
    }
}

impl Engine {
    /// Starts the engine session. `cache_dir` holds the streams' files;
    /// `budget` is the cache size the app allows, in bytes.
    pub async fn new(
        transport: Arc<dyn Transport>,
        cache_dir: PathBuf,
        budget: Option<u64>,
    ) -> anyhow::Result<Arc<Engine>> {
        Engine::build(transport, cache_dir, budget, 1.0).await
    }

    /// [`Engine::new`] with every wait of the retry ladder multiplied by
    /// `scale`, for tests.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub async fn with_ladder_scale(
        transport: Arc<dyn Transport>,
        cache_dir: PathBuf,
        budget: Option<u64>,
        scale: f64,
    ) -> anyhow::Result<Arc<Engine>> {
        Engine::build(transport, cache_dir, budget, scale).await
    }

    /// Makes the next `stop`'s cleanup wait `delay` before it removes
    /// anything, for tests of a slow cleanup.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn delay_next_cleanup(&self, delay: Duration) {
        *lock(&self.next_cleanup_delay) = Some(delay);
    }

    async fn build(
        transport: Arc<dyn Transport>,
        cache_dir: PathBuf,
        budget: Option<u64>,
        ladder_scale: f64,
    ) -> anyhow::Result<Arc<Engine>> {
        std::fs::create_dir_all(&cache_dir)?;
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;

        let peers = PeerBook::default();
        let options = session_options(transport.as_ref(), &peers);
        let session = Session::new_with_opts(cache_dir.clone(), options).await?;

        Ok(Arc::new(Engine {
            session,
            transport,
            cache_dir,
            budget,
            salt,
            streams: Mutex::default(),
            cleanups: Mutex::default(),
            peers,
            runtime: tokio::runtime::Handle::current(),
            ladder_scale,
            next_cleanup_delay: Mutex::default(),
        }))
    }

    /// Starts preparing the stream of a torrent, and returns its id.
    ///
    /// It returns at once when the transport is ready or has made some
    /// progress. A transport at `(false, 0)` is given up to 5 seconds; if it
    /// has not moved by then, the answer is [`PrepareError::TorDown`] and
    /// nothing was sent. A second `prepare` of the same info hash returns the
    /// same id.
    pub async fn prepare(self: &Arc<Self>, req: PrepareRequest) -> Result<StreamId, PrepareError> {
        let info_hash = parse_info_hash(&req.info_hash).ok_or_else(|| {
            PrepareError::BadRequest("the info hash must be 40 hexadecimal characters".into())
        })?;
        let hex = to_hex(&info_hash);
        let id = self.stream_id(&hex);
        if lock(&self.streams).contains_key(&id) {
            return Ok(id);
        }

        self.wait_for_transport().await?;

        let planned = trackers::plan_trackers(&req.trackers, &trackers::builtin_trackers());
        let magnet = trackers::magnet(&hex, &planned)
            .map_err(|_| PrepareError::BadRequest("the info hash is not valid".into()))?;

        // Cleanups first, then streams, as in `stop`: a stop of this hash is
        // either wholly before (its cleanup is found here) or wholly after.
        let mut cleanups = lock(&self.cleanups);
        let mut streams = lock(&self.streams);
        if streams.contains_key(&id) {
            return Ok(id);
        }
        let previous_cleanup = cleanups.remove(&id);
        cleanups.retain(|_, cleanup| !cleanup.done.is_finished());
        let stream = Arc::new(Stream {
            info_hash,
            season: req.season,
            episode: req.episode,
            runtime_s: req.runtime_s,
            phase: Mutex::new(Phase::Starting),
            swaps: AtomicU32::new(0),
            task: Mutex::default(),
            inherited_cleanup: previous_cleanup.clone(),
        });
        streams.insert(id.clone(), stream.clone());
        self.peers.watch(info_hash);

        let task = StreamTask {
            session: self.session.clone(),
            transport: self.transport.clone(),
            peers: self.peers.clone(),
            stream: stream.clone(),
            magnet,
            sub_folder: id.0.clone(),
            folder: self.cache_dir.join(&id.0),
            ladder_scale: self.ladder_scale,
        };
        let task = self.runtime.spawn(task.run(previous_cleanup));
        *lock(&stream.task) = Some(task);
        Ok(id)
    }

    /// The stream's progress, or `None` for an unknown id. It never waits for
    /// the engine.
    pub fn status(&self, id: &StreamId) -> Option<StreamStatus> {
        let stream = lock(&self.streams).get(id).cloned()?;
        let phase = lock(&stream.phase).clone();
        let (transport_ready, tor_progress) = self.transport.ready();

        let mut status = StreamStatus {
            stream_id: id.0.clone(),
            state: State::Starting,
            stage: None,
            tor_progress,
            peers_found: self.peers.count(&stream.info_hash),
            peers_live: 0,
            buffered_s: 0.0,
            needed_s: NEEDED_S,
            file_name: None,
            file_bytes: None,
            bitrate_bps: None,
            // Placeholders: a later task owns the cache. Until then the cache
            // is the stream's verified bytes, the cap is the budget given to
            // `Engine::new`, and storage is never reported low.
            cache_bytes: 0,
            cache_cap_bytes: self.budget.unwrap_or(0),
            low_storage: false,
            warning: None,
            // One tunnel and no wasted bytes until later tasks.
            tunnels: 1,
            swaps: stream.swaps.load(Ordering::Relaxed),
            wasted_bytes: 0,
            dead_reason: None,
        };

        match phase {
            Phase::Dead(reason) => {
                status.state = State::Dead;
                status.dead_reason = Some(reason);
            }
            Phase::Starting => {
                status.stage = Some(if !transport_ready {
                    Stage::Tor
                } else if !self.peers.connected(&stream.info_hash) {
                    Stage::Peers
                } else {
                    Stage::Metadata
                });
            }
            Phase::Chosen(chosen) => {
                let held = chosen
                    .handle
                    .file_contiguous_have_bytes(chosen.file_id)
                    .unwrap_or(0);
                let bytes_per_s = chosen.bitrate_bps as f64 / 8.0;
                status.buffered_s = (held as f64 / bytes_per_s) as f32;
                status.file_name = Some(chosen.file_name);
                status.file_bytes = Some(chosen.file_bytes);
                status.bitrate_bps = Some(chosen.bitrate_bps);
                status.peers_live = chosen
                    .handle
                    .live()
                    .map(|live| live.stats_snapshot().peer_stats.live)
                    .unwrap_or(0);
                status.cache_bytes = chosen.handle.stats().progress_bytes;
                // A file shorter than the target is ready once it is all held.
                if status.buffered_s >= NEEDED_S || held >= chosen.file_bytes {
                    status.state = State::Ready;
                } else {
                    status.stage = Some(if transport_ready {
                        Stage::Buffering
                    } else {
                        Stage::Tor
                    });
                }
            }
        }
        Some(status)
    }

    /// Stops a stream: cancels its metadata fetch or removes its torrent, and
    /// deletes its files. The stream is gone from [`Engine::status`] at once;
    /// the files go shortly after. An unknown id is ignored.
    pub fn stop(&self, id: &StreamId) {
        // Cleanups first, then streams, as in `prepare`: the cleanup is
        // recorded before a `prepare` of the same hash can see the stream gone.
        let mut cleanups = lock(&self.cleanups);
        let Some(stream) = lock(&self.streams).remove(id) else {
            return;
        };
        self.peers.forget(&stream.info_hash);
        let task = lock(&stream.task).take();
        if let Some(task) = &task {
            task.abort();
        }

        let session = self.session.clone();
        let info_hash = stream.info_hash;
        let folder = self.cache_dir.join(&id.0);
        let delay = lock(&self.next_cleanup_delay).take();
        let inherited = stream.inherited_cleanup.clone();
        let cleanup = Cleanup::spawn(&self.runtime, async move {
            if let Some(task) = task {
                // Aborted; waiting makes sure it no longer touches the engine.
                let _ = task.await;
            }
            // The aborted task may not have finished waiting for the cleanup
            // it inherited: that one must end before this one does.
            if let Some(inherited) = inherited {
                inherited.wait.await;
            }
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            remove_torrent_and_files(&session, info_hash, folder).await;
        });
        cleanups.retain(|_, cleanup| !cleanup.done.is_finished());
        cleanups.insert(id.clone(), cleanup);
    }

    /// The first 16 hex characters of SHA-256(info hash + this engine's salt).
    fn stream_id(&self, hex: &str) -> StreamId {
        let mut hasher = Sha256::new();
        hasher.update(hex.as_bytes());
        hasher.update(self.salt);
        StreamId(to_hex(&hasher.finalize()[..8]))
    }

    async fn wait_for_transport(&self) -> Result<(), PrepareError> {
        let began = Instant::now();
        loop {
            let (ready, progress) = self.transport.ready();
            if ready || progress > 0 {
                return Ok(());
            }
            if began.elapsed() >= TRANSPORT_WAIT {
                return Err(PrepareError::TorDown);
            }
            tokio::time::sleep(TRANSPORT_POLL).await;
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        for stream in lock(&self.streams).values() {
            if let Some(task) = lock(&stream.task).take() {
                task.abort();
            }
        }
        self.session.cancellation_token().cancel();
    }
}

/// The session settings. Every field is set here on purpose: the engine's
/// defaults turn on DHT and local discovery, which would bypass the transport.
fn session_options(transport: &dyn Transport, peers: &PeerBook) -> SessionOptions {
    SessionOptions {
        dht: None,
        bind_device_name: None,
        disable_trackers: false,
        tracker_fetch: Some(peers.counting(transport.tracker_fetch())),
        fastresume: false,
        persistence: None,
        peer_id: Some(generate_azereus_style(PEER_ID_CLIENT, PEER_ID_VERSION)),
        listen: None,
        connect: Some(ConnectionOptions {
            proxy_url: None,
            enable_tcp: false,
            peer_opts: Some(PeerConnectionOptions {
                connect_timeout: Some(PEER_CONNECT_TIMEOUT),
                read_write_timeout: Some(PEER_READ_WRITE_TIMEOUT),
                ..Default::default()
            }),
            custom_connector: Some(peers.connecting(transport.connector())),
        }),
        default_storage_factory: None,
        cancellation_token: None,
        concurrent_init_limit: None,
        runtime_worker_threads: None,
        root_span: None,
        ratelimits: LimitsConfig::default(),
        blocklist_url: None,
        allowlist_url: None,
        trackers: HashSet::new(),
        peer_limit: Some(PEER_LIMIT),
        disable_upload: true,
        disable_local_service_discovery: true,
        ipv4_only: false,
        client_name_and_version: Some(CLIENT_NAME_AND_VERSION.to_owned()),
    }
}

/// Removes the torrent of this info hash from the session, if it is there,
/// and deletes the stream's folder.
async fn remove_torrent_and_files(session: &Session, info_hash: InfoHash, folder: PathBuf) {
    let torrent = session.with_torrents(|torrents| {
        for (torrent_id, handle) in torrents {
            if handle.info_hash().0 == info_hash {
                return Some(torrent_id);
            }
        }
        None
    });
    if let Some(torrent_id) = torrent {
        let _ = session.delete(TorrentIdOrHash::Id(torrent_id), true).await;
    }
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(folder)).await;
}

/// The bytes the torrent's current live state has received from peers,
/// counted as blocks arrive (before their piece is verified). `None` while
/// the torrent is not live.
fn fetched_bytes(handle: &ManagedTorrent) -> Option<u64> {
    handle
        .live()
        .map(|live| live.stats_snapshot().fetched_bytes)
}

/// The bytes a torrent has received, rising across pauses: the engine's
/// counter starts again at 0 with each live state, and that restart must
/// look neither like progress nor like a stall.
#[derive(Default)]
struct Received {
    /// Received by the live states before the current one.
    before: u64,
    /// The current live state's counter, as last seen.
    last: u64,
}

impl Received {
    /// Takes the current live state's counter (`None` while not live) and
    /// returns the total so far.
    fn observe(&mut self, live: Option<u64>) -> u64 {
        if let Some(now) = live {
            if now < self.last {
                // A new live state the engine started on its own.
                self.before += self.last;
            }
            self.last = now;
        }
        self.before + self.last
    }

    /// The live state is about to be replaced: what it received is kept,
    /// and the next one is counted from 0.
    fn restart(&mut self) {
        self.before += self.last;
        self.last = 0;
    }
}

/// What the reader tells the retry rule: the seconds buffered ahead of it
/// (`None` before its first read) and whether one is open.
///
/// The reader arrives in a later task. Until then no stream is ever playing,
/// and this is the one place it will supply these values.
fn reader_progress(_stream: &Stream) -> (Option<f32>, bool) {
    (None, false)
}

/// The life of one stream, in its own task: wait for the transport, fetch
/// the metadata (with nothing selected), pick the file, select it, and keep
/// the retry ladder ticking. A dead stream's torrent and folder are removed
/// before it is reported dead.
struct StreamTask {
    session: Arc<Session>,
    transport: Arc<dyn Transport>,
    peers: PeerBook,
    stream: Arc<Stream>,
    magnet: String,
    sub_folder: String,
    folder: PathBuf,
    ladder_scale: f64,
}

impl StreamTask {
    async fn run(self, previous_cleanup: Option<Cleanup>) {
        if let Some(cleanup) = previous_cleanup {
            cleanup.wait.await;
        }
        while !self.transport.ready().0 {
            tokio::time::sleep(TRANSPORT_POLL).await;
        }

        // The ladder starts once the transport is ready: time spent waiting
        // for Tor is not a stall.
        let mut retry = Retry::scaled(Instant::now(), self.ladder_scale);
        let mut ticker = tokio::time::interval(retry.tick_period());
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

        let Some(handle) = self.fetch_metadata(&mut retry, &mut ticker).await else {
            return;
        };
        // The file list arriving shows the group works: a fresh first rung.
        retry.progress(Instant::now());
        let Some(chosen) = self.choose(handle).await else {
            return;
        };
        self.stream.set(Phase::Chosen(chosen.clone()));
        self.watch(chosen, &mut retry, &mut ticker).await;
    }

    /// Adds the torrent; the engine returns it once the metadata has
    /// arrived. Before that there is no torrent whose peers could be
    /// dropped, so a swap abandons the attempt and starts another on the new
    /// group, which asks the trackers again too.
    async fn fetch_metadata(
        &self,
        retry: &mut Retry,
        ticker: &mut Interval,
    ) -> Option<Arc<ManagedTorrent>> {
        let mut attempt = Some(self.add_torrent());
        loop {
            tokio::select! {
                added = async { attempt.as_mut().expect("guarded").await }, if attempt.is_some() => {
                    attempt = None;
                    if let Some(handle) = added.ok().and_then(|added| added.into_handle()) {
                        return Some(handle);
                    }
                    // An engine error counts as nothing arriving: the ladder
                    // goes on, and the next swap tries again.
                }
                _ = ticker.tick() => match retry.tick(Instant::now(), 0, None, false) {
                    Action::None => {}
                    Action::SwapGroup => {
                        // The old attempt ends before the group changes.
                        drop(attempt.take());
                        self.transport.swap_group();
                        attempt = Some(self.add_torrent());
                        self.stream.swaps.fetch_add(1, Ordering::Relaxed);
                    }
                    Action::Dead => {
                        let info_hash = &self.stream.info_hash;
                        let reason = if self.peers.count(info_hash) == 0
                            && !self.peers.connected(info_hash)
                        {
                            DeadReason::NoPeers
                        } else {
                            DeadReason::NoMetadata
                        };
                        self.die(reason).await;
                        return None;
                    }
                },
            }
        }
    }

    fn add_torrent(&self) -> BoxFuture<'_, anyhow::Result<AddTorrentResponse>> {
        let options = AddTorrentOptions {
            paused: false,
            only_files: Some(Vec::new()),
            sub_folder: Some(self.sub_folder.clone()),
            overwrite: true,
            ..Default::default()
        };
        self.session
            .add_torrent(AddTorrent::from_url(self.magnet.clone()), Some(options))
    }

    /// Picks the file and selects it. Failures here come from local state
    /// (storage, the engine's own bookkeeping), which no new circuit can
    /// change, so they are not retried.
    async fn choose(&self, handle: Arc<ManagedTorrent>) -> Option<Chosen> {
        if handle.wait_until_initialized().await.is_err() {
            self.die(DeadReason::Stalled).await;
            return None;
        }

        let files: Vec<(String, u64)> = handle
            .with_metadata(|metadata| {
                metadata
                    .file_infos
                    .iter()
                    .map(|file| {
                        (
                            file.relative_filename.to_string_lossy().into_owned(),
                            file.len,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let Some(file_id) = pick_file(&files, self.stream.season, self.stream.episode) else {
            self.die(DeadReason::NoVideo).await;
            return None;
        };
        if self
            .session
            .update_only_files(&handle, &HashSet::from([file_id]))
            .await
            .is_err()
        {
            self.die(DeadReason::Stalled).await;
            return None;
        }

        let (path, file_bytes) = files[file_id].clone();
        let file_name = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_owned();
        Some(Chosen {
            handle,
            file_id,
            file_name,
            file_bytes,
            bitrate_bps: bitrate_bps(file_bytes, self.stream.runtime_s),
        })
    }

    /// Ticks the ladder on the file's verified bytes until the stream dies.
    /// A ready stream keeps its state while it waits; death makes it dead.
    ///
    /// The ladder is fed the bytes received, not the verified ones: a piece
    /// of several MiB over one circuit can take longer than a rung to
    /// complete while its blocks arrive steadily. Verified bytes still
    /// decide `buffered_s` and `Ready`.
    async fn watch(&self, chosen: Chosen, retry: &mut Retry, ticker: &mut Interval) {
        let mut received = Received::default();
        loop {
            ticker.tick().await;
            let stats = chosen.handle.stats();
            if stats.error.is_some() {
                // The engine stopped the torrent on a local error (storage):
                // not retried.
                self.die(DeadReason::Stalled).await;
                return;
            }
            let held = stats
                .file_progress
                .get(chosen.file_id)
                .copied()
                .unwrap_or(0);
            if held >= chosen.file_bytes {
                // Nothing is left to arrive: the ladder starts afresh.
                *retry = Retry::scaled(Instant::now(), self.ladder_scale);
                continue;
            }
            let total = received.observe(fetched_bytes(&chosen.handle));
            let (buffered_s, playing) = reader_progress(&self.stream);
            match retry.tick(Instant::now(), total, buffered_s, playing) {
                Action::None => {}
                Action::SwapGroup => {
                    // The resumed torrent counts from 0 again.
                    received.observe(fetched_bytes(&chosen.handle));
                    received.restart();
                    self.transport.swap_group();
                    // Pausing ends every peer connection and the tracker
                    // announces; resuming starts both again, on the new group.
                    let _ = self.session.pause(&chosen.handle).await;
                    let _ = self.session.unpause(&chosen.handle).await;
                    self.stream.swaps.fetch_add(1, Ordering::Relaxed);
                }
                Action::Dead => {
                    self.die(DeadReason::Stalled).await;
                    return;
                }
            }
        }
    }

    /// Reports the stream dead, then removes its torrent and files. Dead
    /// comes first so that the status never shows the torrent going away;
    /// it stays readable until `stop`.
    async fn die(&self, reason: DeadReason) {
        self.stream.set(Phase::Dead(reason));
        remove_torrent_and_files(&self.session, self.stream.info_hash, self.folder.clone()).await;
    }
}

/// The file's bitrate from its runtime, or 8 Mbit/s when that is unknown.
fn bitrate_bps(file_bytes: u64, runtime_s: Option<u32>) -> u64 {
    match runtime_s {
        Some(runtime) if runtime > 0 => (file_bytes * 8 / u64::from(runtime)).max(1),
        _ => DEFAULT_BITRATE_BPS,
    }
}

/// 40 hexadecimal characters (any case) as 20 bytes.
fn parse_info_hash(text: &str) -> Option<InfoHash> {
    let bytes = text.as_bytes();
    if bytes.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for (byte, pair) in out.iter_mut().zip(bytes.chunks(2)) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        *byte = (high * 16 + low) as u8;
    }
    Some(out)
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_hashes_are_40_hex_in_any_case() {
        let lower = "0123456789abcdef0123456789abcdef01234567";
        let parsed = parse_info_hash(lower).unwrap();
        assert_eq!(to_hex(&parsed), lower);
        assert_eq!(parse_info_hash(&lower.to_ascii_uppercase()), Some(parsed));
        assert_eq!(parse_info_hash(&lower[..39]), None);
        assert_eq!(parse_info_hash(&format!("{lower}0")), None);
        assert_eq!(parse_info_hash(&lower.replace('a', "g")), None);
        assert_eq!(
            parse_info_hash("é123456789abcdef0123456789abcdef0123456"),
            None
        );
    }

    #[test]
    fn received_bytes_keep_rising_across_a_new_live_state() {
        let mut received = Received::default();
        assert_eq!(received.observe(None), 0);
        assert_eq!(received.observe(Some(100)), 100);
        assert_eq!(received.observe(Some(250)), 250);
        // Paused: nothing new, nothing lost.
        assert_eq!(received.observe(None), 250);
        // A swap: the resumed state counts from 0.
        received.restart();
        assert_eq!(received.observe(Some(0)), 250);
        assert_eq!(received.observe(Some(40)), 290);
        // A restart the engine made on its own is seen as the counter falling.
        assert_eq!(received.observe(Some(10)), 300);
        assert_eq!(received.observe(Some(10)), 300);
    }

    #[test]
    fn bitrate_comes_from_the_runtime_or_defaults_to_8_mbit() {
        assert_eq!(bitrate_bps(1_000_000, Some(8)), 1_000_000);
        assert_eq!(bitrate_bps(1_000_000, None), 8_000_000);
        assert_eq!(bitrate_bps(1_000_000, Some(0)), 8_000_000);
    }
}
