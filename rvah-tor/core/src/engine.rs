//! The engine: one torrent session, and the streams it prepares.
//!
//! A stream is one video file of one torrent. [`Engine::prepare`] takes a bare
//! info hash and answers with a [`StreamId`] without waiting for the torrent;
//! the metadata is fetched by a spawned task, and [`Engine::status`] reports
//! the progress without ever waiting for the engine.
//!
//! Nothing here logs info hashes, peer addresses, tracker URLs or file names,
//! and errors handed to callers carry none of them.

use std::collections::{HashMap, HashSet, VecDeque};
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
use crate::cache::Cache;
use crate::cache_duty::{CacheSink, Duty, Fill};
use crate::peer_book::{InfoHash, PeerBook};
use crate::pick::pick_file;
use crate::reader::{Playback, Reader};
use crate::retry::{Action, Retry};
use crate::trackers;
use crate::window::{self, Layout, MIB};
use tokio::io::AsyncSeekExt;

/// `now` less `before`, count by count: what a stream's own dials came to,
/// of a transport that counts for as long as it lives. A count that did not
/// grow is left out.
fn since(
    now: &std::collections::BTreeMap<String, u64>,
    before: &std::collections::BTreeMap<String, u64>,
) -> std::collections::BTreeMap<String, u64> {
    now.iter()
        .filter_map(|(what, n)| {
            let own = n.saturating_sub(before.get(what).copied().unwrap_or(0));
            (own > 0).then(|| (what.clone(), own))
        })
        .collect()
}

/// How the engine reaches the outside; tests supply a loopback implementation.
pub trait Transport: Send + Sync + 'static {
    /// Opens every outgoing peer connection.
    fn connector(&self) -> Arc<dyn PeerConnector> {
        self.new_tunnel().connector
    }
    /// Performs every tracker request.
    fn tracker_fetch(&self) -> TrackerFetch {
        self.new_tunnel()
            .tracker_fetch
            .expect("transport must provide tracker fetch")
    }
    /// A fresh isolation group for later connections.
    fn swap_group(&self) {}
    /// A fresh peer identity and isolation group shared by peers and trackers.
    fn new_tunnel(&self) -> librqbit::TunnelSpec {
        librqbit::TunnelSpec {
            peer_id: generate_azereus_style(PEER_ID_CLIENT, PEER_ID_VERSION),
            connector: self.connector(),
            tracker_fetch: Some(self.tracker_fetch()),
        }
    }
    /// (ready for traffic, progress in percent)
    fn ready(&self) -> (bool, u8);
    /// What the transport made of the dials of peers so far: how many
    /// opened a stream, and its reason for each that did not. A transport
    /// that keeps no count says nothing.
    fn tor_dials(&self) -> std::collections::BTreeMap<String, u64> {
        std::collections::BTreeMap::new()
    }
}

/// Seconds of playback that must be on disk, from the file's start, before a
/// stream is ready.
use crate::adapt::NEEDED_S;

/// The read-ahead every stream starts with, in seconds of playback; it
/// grows when delivery proves bursty (see `adapt::ReadAhead`).
const READ_AHEAD_S: f32 = 30.0;

/// The most a device with four cores or fewer fetches for the cache alone.
const FILL_CAP_SMALL_BPS: u64 = 4_000_000;

/// How long a stream must have been calm, full and read from before
/// anything is fetched for the cache.
const SETTLE: Duration = Duration::from_secs(5);

/// A hand-off the cache has not answered in this long has failed.
const HAND_OFF_TIMEOUT: Duration = Duration::from_secs(60);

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

/// The most peers a tunnel holds until the stream is ready.
const PEERS_PER_TUNNEL: usize = 6;
/// A cache under this is called low storage, whatever the plan (which
/// says so itself when it has to cut the read-ahead). It was the full 256
/// MiB, which takes 1.28 GB free: a device a little under that was marked
/// on every film with a cache that cut nothing short.
const LOW_STORAGE_CAP: u64 = 128 * MIB;

/// How long after peers were moved off a shared tunnel nothing more is
/// moved: they wait ten seconds, are dialled again and need a moment to
/// answer, and are in no tunnel's count meanwhile.
const SPREAD_SETTLE: Duration = Duration::from_secs(30);

/// How many of a ready stream's `limit` peers one tunnel takes: its share
/// of them, and never more than two. Two peers to a tunnel delivered what
/// one did; about three did not.
fn peer_share(limit: usize, circuits: usize) -> usize {
    limit.div_ceil(circuits.max(1)).clamp(1, 2)
}

/// What a ready stream's limit of peers leaves the pool to do: whether the
/// stream is `full`, and whether its `circuits` already have a place for
/// every peer it may hold. At two peers a tunnel, sixteen tunnels have a
/// place for all 32; more would add none, whether or not every place is
/// taken at this moment.
fn peer_room(limit: Option<usize>, circuits: usize, full: bool) -> crate::pool::PeerRoom {
    match limit {
        Some(limit) => crate::pool::PeerRoom {
            full,
            placed: circuits * peer_share(limit, circuits) >= limit,
            follows: false,
        },
        // One peer for every tunnel: a new tunnel brings its own place.
        None => crate::pool::PeerRoom {
            full,
            placed: false,
            follows: true,
        },
    }
}
/// The most addresses a tunnel tries at a time. Most addresses a tracker
/// names never answer (through Tor only those that accept connections can
/// be reached at all), and an address that does not answer keeps its place
/// for ten seconds or more. Counted as peers, six to a tunnel, they left a
/// start with two or three peers for its first ten seconds.
const ATTEMPTS_PER_TUNNEL: usize = 32;
/// The most addresses tried or connected per torrent before its pool's
/// room is added (a peer for every tunnel it may grow to), and the most
/// asked at a time for a torrent's file list: what sixteen tunnels can
/// hold while they try addresses.
const PEER_LIMIT: usize = 16 * (PEERS_PER_TUNNEL + ATTEMPTS_PER_TUNNEL);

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
    cache: Arc<Cache>,
    clearing: std::sync::atomic::AtomicBool,
    pool_start: AtomicU32,
    /// The limit of live peers for streams prepared from now on; 0 for one
    /// peer to every tunnel the stream has.
    stream_peers: AtomicU32,
    /// The most tunnels a stream of the default pool grows to; 0 for the
    /// default.
    pool_max: AtomicU32,
    /// Peer addresses added to every stream prepared from now on; empty
    /// outside the leak audit.
    extra_peers: Mutex<Vec<std::net::SocketAddr>>,
    /// The person's own cache, for streams prepared from now on.
    cache_sink: Mutex<Option<Arc<dyn CacheSink>>>,
    /// The most that is fetched for the cache alone, in bits a second.
    fill_cap_bps: Mutex<Option<u64>>,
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
type Applied = (Vec<std::ops::Range<u32>>, u32, u64);

struct Stream {
    info_hash: InfoHash,
    season: Option<u32>,
    episode: Option<u32>,
    runtime_s: Option<u32>,
    phase: Mutex<Phase>,
    /// Moves to a fresh isolation group so far.
    swaps: AtomicU32,
    ejected: AtomicU32,
    task: Mutex<Option<JoinHandle<()>>>,
    /// The cleanup of the stream this one replaced, which must end before
    /// this stream's files are touched. A stop of this stream waits for it
    /// too, so that a cleanup is never lost when its waiter is aborted.
    inherited_cleanup: Option<Cleanup>,
    playback: Arc<Playback>,
    cache: Arc<Cache>,
    low_storage: std::sync::atomic::AtomicBool,
    applied: Mutex<Option<Applied>>,
    folder: PathBuf,
    pool_start: u32,
    /// The most tunnels the stream grows to.
    pool_max: u32,
    /// The most live peers this stream holds once it is ready.
    /// The limit of live peers once the start is over; none for one peer
    /// to every tunnel the stream has.
    stream_peers: Option<usize>,
    /// Peers to try beside those the trackers name; see `set_extra_peers`.
    extra_peers: Vec<std::net::SocketAddr>,
    /// The read-ahead of the plan last applied, in seconds (an `f32`'s bits).
    read_ahead_s: AtomicU32,
    /// How long a read-ahead this stream needs, learnt as it plays.
    read_ahead: Mutex<crate::adapt::ReadAhead>,
    /// The pieces of the read-ahead as it was last applied.
    reaches: Mutex<Option<std::ops::Range<u32>>>,
    /// The stream has been ready once. It stays ready: what happens to the
    /// buffer after playback starts is the player's business.
    was_ready: std::sync::atomic::AtomicBool,
    /// How fast the read-ahead fills, read whenever the stream's status is
    /// and once a second by its own task.
    inflow: Mutex<crate::adapt::Inflow>,
    /// The first buffer has been there: what makes a stream ready, held or
    /// taken by a player that opened early. That a reader has opened the
    /// stream does not say so, and the pool waits for this before it
    /// replaces the tunnels that have delivered nothing.
    first_buffer: std::sync::atomic::AtomicBool,
    /// The player's typical reading rate in bit/s, once one was measured.
    measured_bps: std::sync::atomic::AtomicU64,
    /// Live peers when the stream first became ready.
    peers_at_ready: AtomicU32,
    /// The transport's count of dials when the stream began: it counts for
    /// as long as it lives, and a stream reports its own.
    tor_dials_before: std::collections::BTreeMap<String, u64>,
    /// Cache duty for this stream, when a cache is attached.
    duty: Option<Arc<DutyShared>>,
}

/// One stream's cache duty: the cache, and what has been decided for it.
struct DutyShared {
    sink: Arc<dyn CacheSink>,
    state: Mutex<Duty>,
    rate_cap_bps: Option<u64>,
    /// Since when the stream has been calm, full and read from.
    settled_since: Mutex<Option<Instant>>,
}

/// A task that ends with its owner.
struct AbortOnDrop(JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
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
    layout: Layout,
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
            cache_dir: cache_dir.clone(),
            cache: Arc::new(Cache::new(cache_dir.clone(), budget)),
            clearing: std::sync::atomic::AtomicBool::new(false),
            pool_start: AtomicU32::new(0),
            stream_peers: AtomicU32::new(0),
            pool_max: AtomicU32::new(0),
            extra_peers: Mutex::default(),
            cache_sink: Mutex::default(),
            // Fetching for the cache costs a small device about one core per
            // 10 Mbit/s; it is held to under half a core there.
            fill_cap_bps: Mutex::new(
                (std::thread::available_parallelism().map_or(4, usize::from) <= 4)
                    .then_some(FILL_CAP_SMALL_BPS),
            ),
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

        self.cache.refresh(true);
        if self.cache.cap() < 32 * MIB {
            return Err(PrepareError::LowStorage);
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
        if streams
            .values()
            .any(|s| !matches!(*lock(&s.phase), Phase::Dead(_)))
        {
            return Err(PrepareError::Busy(
                "only one stream may be active; stop it before preparing another".into(),
            ));
        }
        if self.clearing.load(Ordering::SeqCst) {
            return Err(PrepareError::Busy("cache is being cleared".into()));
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
            ejected: AtomicU32::new(0),
            task: Mutex::default(),
            inherited_cleanup: previous_cleanup.clone(),
            playback: Arc::new(Playback::default()),
            cache: self.cache.clone(),
            low_storage: std::sync::atomic::AtomicBool::new(false),
            applied: Mutex::new(None),
            folder: self.cache_dir.join(&id.0),
            pool_start: match self.pool_start.load(Ordering::Relaxed) {
                0 => crate::pool::default_pool().start,
                n => n,
            },
            pool_max: {
                let start = self.pool_start.load(Ordering::Relaxed);
                match (self.pool_max.load(Ordering::Relaxed), start) {
                    // A size that was asked for stays what it is.
                    (0, start) if start != 0 => start,
                    (0, _) => crate::pool::default_pool().max,
                    (max, 0) => max.max(crate::pool::default_pool().start),
                    (max, start) => max.max(start),
                }
            },
            stream_peers: match self.stream_peers.load(Ordering::Relaxed) {
                0 => None,
                n => Some(n as usize),
            },
            extra_peers: lock(&self.extra_peers).clone(),
            read_ahead_s: AtomicU32::new(0),
            read_ahead: Mutex::default(),
            reaches: Mutex::default(),
            was_ready: std::sync::atomic::AtomicBool::new(false),
            inflow: Mutex::default(),
            first_buffer: std::sync::atomic::AtomicBool::new(false),
            measured_bps: std::sync::atomic::AtomicU64::new(0),
            peers_at_ready: AtomicU32::new(0),
            tor_dials_before: self.transport.tor_dials(),
            duty: lock(&self.cache_sink).clone().map(|sink| {
                Arc::new(DutyShared {
                    sink,
                    state: Mutex::new(Duty::new()),
                    rate_cap_bps: *lock(&self.fill_cap_bps),
                    settled_since: Mutex::new(None),
                })
            }),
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
            cache_bytes: 0,
            cache_cap_bytes: self.cache.cap(),
            low_storage: stream.low_storage.load(Ordering::Relaxed),
            warning: stream
                .low_storage
                .load(Ordering::Relaxed)
                .then(|| crate::api::LOW_STORAGE_WARNING.into()),
            tunnels: 1,
            swaps: stream.swaps.load(Ordering::Relaxed),
            tunnels_ejected: stream.ejected.load(Ordering::Relaxed),
            wasted_bytes: 0,
            wasted_race_bytes: 0,
            wasted_cancelled_bytes: 0,
            repeated_blocks: 0,
            timed_out_blocks: 0,
            unscheduled_requests: 0,
            whole_piece_searches: 0,
            window_refreshes: 0,
            read_ahead_s: 0.0,
            player_lead_s: 0.0,
            urgency: "calm".into(),
            cache_handed_off_bytes: 0,
            cache_missed_pieces: 0,
            cache_fill_bytes: 0,
            cache_staged_bytes: 0,
            peers_at_ready: stream.peers_at_ready.load(Ordering::Relaxed),
            peers_queued: 0,
            peers_connecting: 0,
            peers_failed: 0,
            peers_unchoked: 0,
            peers_seeding: 0,
            dials: 0,
            dial_streams: 0,
            dial_answers: 0,
            dial_encrypted: 0,
            tor_dials: since(&self.transport.tor_dials(), &stream.tor_dials_before),
            peers_let_go: 0,
            peers_moved: 0,
            answers_turned_away: 0,
            answers_dialled_again: 0,
            failed_checks: 0,
            peers_struck: 0,
            peers_banned: 0,
            circuits_replaced_for_bad_blocks: 0,
            piece_bytes: None,
            received_bytes: 0,
            circuits: Vec::new(),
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
                    .with_metadata(|_| {
                        contiguous(&chosen, stream.playback.planned.load(Ordering::SeqCst))
                    })
                    .unwrap_or(0);
                let rate = rate_bps(&stream, &chosen);
                let bytes_per_s = rate as f64 / 8.0;
                status.buffered_s = (held as f64 / bytes_per_s) as f32;
                // A stream that fills fast is ready with less.
                status.needed_s = needed_now(&stream, &chosen, rate);
                status.file_name = Some(chosen.file_name);
                status.file_bytes = Some(chosen.file_bytes);
                status.bitrate_bps = Some(rate);
                // Where every address stands. The engine drops an address
                // only when its tries are used up, a day on.
                let peers = chosen
                    .handle
                    .live()
                    .map(|live| live.stats_snapshot().peer_stats)
                    .unwrap_or_default();
                status.peers_live = peers.live;
                status.peers_queued = peers.queued;
                status.peers_connecting = peers.connecting;
                status.peers_failed = peers.dead;
                status.peers_unchoked = peers.live_unchoked;
                status.peers_seeding = peers.live_seeders;
                status.dials = peers.dials;
                status.dial_streams = peers.dial_streams;
                status.dial_answers = peers.dial_answers;
                status.dial_encrypted = peers.dial_encrypted;
                status.cache_bytes = self.cache.bytes();
                let circuits = chosen.handle.tunnel_stats();
                status.tunnels = circuits.len() as u32;
                status.circuits = circuits
                    .into_iter()
                    .map(|c| crate::api::CircuitStatus {
                        id: u64::from(c.id.0),
                        // Those that answered: a connection that only
                        // opened is no peer.
                        peers: c.answered_peers,
                        connecting: c.connecting_peers,
                        received_bytes: c.fetched_bytes,
                        age_s: c.age.as_secs().min(u64::from(u32::MAX)) as u32,
                        first_byte_s: c.first_byte_after.map(|d| d.as_secs_f32()),
                    })
                    .collect();
                status.piece_bytes = Some(chosen.layout.piece_len);
                let waste = chosen.handle.urgent_stats();
                // What was kept and what was thrown away: all that came in.
                status.received_bytes = chosen
                    .handle
                    .live()
                    .map_or(0, |live| live.stats_snapshot().fetched_bytes)
                    .saturating_add(waste.duplicate_bytes);
                status.wasted_bytes = waste.duplicate_bytes;
                status.wasted_race_bytes = waste.lost_race_bytes;
                status.wasted_cancelled_bytes = waste.cancelled_bytes;
                status.repeated_blocks = waste.raced_blocks;
                status.timed_out_blocks = waste.timed_out_blocks;
                status.unscheduled_requests = waste.unscheduled_requests;
                status.whole_piece_searches = waste.whole_piece_searches;
                let peers = chosen.handle.peer_policy_stats();
                status.peers_let_go = peers.peers_let_go;
                status.peers_moved = peers.peers_moved;
                status.answers_turned_away = peers.answers_turned_away;
                status.answers_dialled_again = peers.answers_dialled_again;
                status.failed_checks = peers.failed_checks;
                status.peers_struck = peers.peers_struck;
                status.peers_banned = peers.peers_banned;
                status.circuits_replaced_for_bad_blocks = peers.circuits_replaced;
                status.read_ahead_s = f32::from_bits(stream.read_ahead_s.load(Ordering::Relaxed));
                if let Some(duty) = &stream.duty {
                    let duty = lock(&duty.state);
                    let done = duty.stats();
                    status.cache_handed_off_bytes = done.handed_off_bytes;
                    status.cache_missed_pieces = done.missed_pieces;
                    status.cache_fill_bytes = done.fill_bytes;
                    status.cache_staged_bytes =
                        duty.staged().len() as u64 * u64::from(chosen.layout.piece_len);
                }
                status.player_lead_s = lock(&stream.playback.lead).seconds(Instant::now());
                status.window_refreshes = stream.playback.window_refreshes.load(Ordering::Relaxed);
                // Everything from the read position to the end is held:
                // nothing is left to run dry of.
                let held_to_the_end = held
                    >= chosen
                        .file_bytes
                        .saturating_sub(stream.playback.planned.load(Ordering::SeqCst));
                // What the scheduler works by, not a second reckoning of it.
                let urgency = if held_to_the_end {
                    librqbit::Urgency::Calm
                } else {
                    chosen.handle.urgency()
                };
                status.urgency = match urgency {
                    librqbit::Urgency::Calm => "calm",
                    librqbit::Urgency::Short => "short",
                    librqbit::Urgency::Starving => "starving",
                }
                .into();
                // A file shorter than the target is ready once it is all
                // held, and a stream that was ready stays ready.
                if status.buffered_s >= status.needed_s || held_to_the_end {
                    stream.first_buffer.store(true, Ordering::Relaxed);
                    stream.was_ready.store(true, Ordering::Relaxed);
                }
                if stream.was_ready.load(Ordering::Relaxed) {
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
        stream.playback.cancel();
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
            // A cancelled reader must leave its storage critical section first.
            stream.playback.io.lock().await.take();
            remove_torrent_and_files(&session, info_hash, folder).await;
        });
        cleanups.retain(|_, cleanup| !cleanup.done.is_finished());
        cleanups.insert(id.clone(), cleanup);
    }

    /// Opens the selected file, replacing and waking the previous reader.
    pub async fn open(self: &Arc<Self>, id: &StreamId, offset: u64) -> anyhow::Result<Reader> {
        let stream = lock(&self.streams)
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unknown stream"))?;
        let chosen = match lock(&stream.phase).clone() {
            Phase::Chosen(c) => c,
            _ => anyhow::bail!("stream has no selected file"),
        };
        anyhow::ensure!(offset <= chosen.file_bytes, "offset past end of file");
        let generation = stream.playback.cancel();
        let mut guard = stream.playback.io.lock().await;
        guard.take();
        let mut inner = chosen.handle.clone().stream(chosen.file_id).await?;
        inner.seek(std::io::SeekFrom::Start(offset)).await?;
        stream.playback.position.store(offset, Ordering::SeqCst);
        *lock(&stream.playback.last_read) = Instant::now();
        // Whoever reads has been told the stream is ready.
        stream.was_ready.store(true, Ordering::Relaxed);
        // A new reader, or a seek; not one that only looks at something.
        if settle(&stream, &chosen) != Reading::Looking {
            forget_the_player(&stream);
        }
        *guard = Some(inner);
        stream.playback.active.store(true, Ordering::SeqCst);
        drop(guard);
        refresh_window(&stream, &chosen).await?;
        Ok(Reader {
            engine: Arc::downgrade(self),
            playback: stream.playback.clone(),
            id: id.clone(),
            generation,
            len: chosen.file_bytes,
            refreshed: Instant::now(),
            refreshed_at: stream.playback.position.load(Ordering::SeqCst),
        })
    }
    pub fn list(&self) -> Vec<StreamStatus> {
        let ids: Vec<_> = lock(&self.streams).keys().cloned().collect();
        ids.iter().filter_map(|id| self.status(id)).collect()
    }
    /// Sets the power-of-two pool size for future streams. Invalid values use the device default.
    pub fn set_pool(&self, start: Option<u32>) {
        self.pool_start.store(
            start
                .filter(|n| *n >= 4 && n.is_power_of_two())
                .unwrap_or(0),
            Ordering::Relaxed,
        );
    }
    /// Sets the most tunnels a stream may grow to while its film is short,
    /// for streams prepared from now on; `None` for the default (256, or the
    /// size given to `set_pool`). From 4 to 1024.
    pub fn set_pool_max(&self, max: Option<u32>) {
        self.pool_max.store(
            max.filter(|n| (4..=1024).contains(n)).unwrap_or(0),
            Ordering::Relaxed,
        );
    }
    /// Sets the most live peers a stream holds once it is ready, for streams
    /// prepared from now on; `None` for one peer to every tunnel it has.
    pub fn set_stream_peers(&self, peers: Option<u32>) {
        self.stream_peers
            .store(peers.unwrap_or(0), Ordering::Relaxed);
    }
    pub fn set_budget(&self, bytes: Option<u64>) {
        self.cache.set(bytes);
    }
    /// Attaches the person's own cache, for streams prepared from now on,
    /// or detaches it. With a cache, every verified piece is handed to it
    /// before it is deleted, and capacity playback leaves over fetches what
    /// the session will not play. The app's requests cannot set it.
    pub fn set_cache_sink(&self, sink: Option<Arc<dyn CacheSink>>) {
        *lock(&self.cache_sink) = sink;
    }
    /// The most that is fetched for the cache alone, in bits a second, for
    /// streams prepared from now on; `None` for no cap. The default is
    /// 4 Mbit/s on a device with four cores or fewer and no cap elsewhere.
    pub fn set_cache_fill_limit(&self, bits_per_s: Option<u64>) {
        *lock(&self.fill_cap_bps) = bits_per_s;
    }
    /// Extra peer addresses for streams prepared from now on. They are
    /// dialled through the transport like any address a tracker names. The
    /// leak audit uses this to offer the engine addresses that only a direct
    /// connection could reach; the app's requests cannot set it.
    pub fn set_extra_peers(&self, peers: Vec<std::net::SocketAddr>) {
        *lock(&self.extra_peers) = peers;
    }
    /// Every peer address the transport has been asked to dial while a
    /// stream is held, for the audit that checks that none of them was
    /// reached in any other way. Empty once every stream is stopped.
    pub fn dialled_peers(&self) -> Vec<std::net::SocketAddr> {
        self.peers.dialled()
    }
    pub async fn clear_cache(&self) {
        self.clearing.store(true, Ordering::SeqCst);
        struct Reset<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _reset = Reset(&self.clearing);
        let ids: Vec<_> = lock(&self.streams).keys().cloned().collect();
        for id in ids {
            self.stop(&id);
        }
        let cleanups: Vec<_> = lock(&self.cleanups).values().cloned().collect();
        for cleanup in cleanups {
            cleanup.wait.await;
        }
        let root = self.cache_dir.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(entries) = std::fs::read_dir(root) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        let _ = std::fs::remove_dir_all(path);
                    } else {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
        })
        .await;
        self.cache.refresh(true);
    }
    /// Whether this stream's reader is in its read-ahead and not looking at
    /// anything: then the window computed for an earlier read covers its
    /// next one too. Anywhere else (a look, a seek, past the end of what is
    /// planned) the window has to be computed before the read, which may
    /// wait for a piece that only a new window asks for.
    ///
    /// A reader that is inside is noted where it is, as `settle` notes it:
    /// its next read may wait for a long time, and what is held and how
    /// short the player is are counted from there meanwhile.
    pub(crate) fn settled_inside(&self, id: &StreamId) -> bool {
        let Some(stream) = lock(&self.streams).get(id).cloned() else {
            return false;
        };
        let Phase::Chosen(chosen) = lock(&stream.phase).clone() else {
            return false;
        };
        // (Held to the end, as `settle` holds it: a reader that is being
        // replaced must not note its place after the new one has noted its
        // own.)
        let look = lock(&stream.playback.look);
        if look.is_some() {
            return false;
        }
        let pos = stream.playback.position.load(Ordering::SeqCst);
        let piece = chosen.layout.pieces(pos, pos.saturating_add(1)).start;
        let inside = lock(&stream.reaches)
            .as_ref()
            .is_some_and(|reach| reach.contains(&piece));
        if inside {
            stream.playback.planned.store(pos, Ordering::SeqCst);
        }
        drop(look);
        inside
    }

    pub(crate) async fn refresh_reader(&self, id: &StreamId) -> anyhow::Result<()> {
        let stream = lock(&self.streams)
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("reader closed"))?;
        let chosen = match lock(&stream.phase).clone() {
            Phase::Chosen(c) => c,
            _ => anyhow::bail!("reader closed"),
        };
        stream
            .playback
            .window_refreshes
            .fetch_add(1, Ordering::Relaxed);
        // A look that the reader did not come back from was a seek.
        if settle(&stream, &chosen) == Reading::Moved {
            forget_the_player(&stream);
        }
        refresh_window(&stream, &chosen).await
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

/// Set in the environment (to anything), the engine dials in plain text only,
/// as it did before it spoke the encrypted handshake: for measuring one
/// against the other on the same swarm, and to rule the handshake out.
const PLAIN_HANDSHAKE_ENV: &str = "RVAH_TOR_PLAIN_HANDSHAKE";

/// How peers are dialled: in plain text, and once more encrypted when a
/// peer hangs up on that, as one set to require encryption does.
fn handshake_setting(plain_asked: bool) -> librqbit::Encryption {
    if plain_asked {
        librqbit::Encryption::Allowed
    } else {
        librqbit::Encryption::WhenRefused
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
                encryption: handshake_setting(std::env::var_os(PLAIN_HANDSHAKE_ENV).is_some()),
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

    fn tunnel_spec(&self) -> librqbit::TunnelSpec {
        let mut spec = self.transport.new_tunnel();
        spec.connector = self.peers.connecting(spec.connector);
        spec.tracker_fetch = spec.tracker_fetch.map(|fetch| self.peers.counting(fetch));
        spec
    }
    fn add_torrent(&self) -> BoxFuture<'_, anyhow::Result<AddTorrentResponse>> {
        let options = AddTorrentOptions {
            paused: false,
            only_files: Some(Vec::new()),
            sub_folder: Some(self.sub_folder.clone()),
            overwrite: true,
            stream_read_ahead_bytes: Some(0),
            keep_peers_when_window_complete: true,
            tunnels: (0..self.stream.pool_start)
                .map(|_| self.tunnel_spec())
                .collect(),
            peers_per_tunnel: Some(PEERS_PER_TUNNEL),
            attempts_per_tunnel: Some(ATTEMPTS_PER_TUNNEL),
            // (Room for a peer on every tunnel the stream may grow to.)
            peer_limit: Some(PEER_LIMIT + self.stream.pool_max as usize),
            initial_peers: (!self.stream.extra_peers.is_empty())
                .then(|| self.stream.extra_peers.clone()),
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
        if handle.set_piece_window(&[]).is_err() {
            self.die(DeadReason::Stalled).await;
            return None;
        }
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
        let layout = handle
            .with_metadata(|m| {
                let f = &m.file_infos[file_id];
                Layout {
                    file_offset: f.offset_in_torrent,
                    file_len: f.len,
                    piece_len: m.lengths().default_piece_length(),
                    total_pieces: m.lengths().total_pieces(),
                }
            })
            .ok()?;
        let chosen = Chosen {
            handle,
            file_id,
            file_name,
            file_bytes,
            bitrate_bps: bitrate_bps(file_bytes, self.stream.runtime_s),
            layout,
        };
        if let Some(duty) = &self.stream.duty {
            let told = chosen
                .handle
                .with_metadata(|metadata| crate::cache_duty::Torrent {
                    info_hash: self.stream.info_hash,
                    info: metadata.info_bytes.clone(),
                    piece_len: chosen.layout.piece_len,
                    total_pieces: chosen.layout.total_pieces,
                    files: metadata
                        .file_infos
                        .iter()
                        .map(|file| crate::cache_duty::TorrentFile {
                            name: file.relative_filename.to_string_lossy().into_owned(),
                            offset: file.offset_in_torrent,
                            len: file.len,
                        })
                        .collect(),
                    playing: file_id,
                });
            if let Ok(torrent) = told {
                // The cache may read its folder or ask its server: off the
                // async threads.
                let sink = duty.sink.clone();
                let _ = tokio::task::spawn_blocking(move || sink.started(&torrent)).await;
            }
        }
        // Known from here on, so that the first reads are counted in seconds
        // of this film and not of a film of unknown bitrate.
        self.stream
            .playback
            .rate_bps
            .store(chosen.bitrate_bps, Ordering::Relaxed);
        self.stream.playback.lead_rate_bps.store(
            lead_rate(&self.stream, chosen.bitrate_bps),
            Ordering::Relaxed,
        );
        if refresh_window(&self.stream, &chosen).await.is_err() {
            self.die(DeadReason::Stalled).await;
            return None;
        }
        Some(chosen)
    }

    /// Rates live tunnels and replaces weak or silent paths while the reader
    /// drives the allowed piece window. The test clock scales decisions only.
    async fn watch(&self, chosen: Chosen, _retry: &mut Retry, ticker: &mut Interval) {
        use crate::pool::{Action as PoolAction, Pool, PoolConfig, Sample};
        let epoch = Instant::now();
        let mut pool = Pool::new(PoolConfig {
            start: self.stream.pool_start,
            min_active: 4,
            max: self.stream.pool_max,
        });
        // Metadata already opened the complete initial pool.
        let _ = pool.tick(
            epoch,
            &[],
            0.0,
            0.0,
            READ_AHEAD_S,
            0,
            false,
            false,
            crate::pool::PeerRoom::default(),
        );
        // The number of tunnels the peer limits were last set for; `None`
        // until the stream is ready, when they are first set.
        let mut limits_for: Option<usize> = None;
        let mut spread_after = epoch;
        let mut history: HashMap<u32, VecDeque<(Instant, u64)>> = HashMap::new();
        // Hands verified pieces to the cache for as long as the stream lives.
        let _hand_off = self.stream.duty.clone().map(|duty| {
            AbortOnDrop(tokio::spawn(hand_off(
                duty,
                chosen.handle.clone(),
                self.stream.info_hash,
                chosen.layout.clone(),
                self.stream.playback.clone(),
            )))
        });
        loop {
            ticker.tick().await;
            if !self.stream.playback.reading.load(Ordering::SeqCst)
                && lock(&self.stream.playback.last_read).elapsed() >= Duration::from_secs(600)
            {
                self.die(DeadReason::Stalled).await;
                return;
            }
            let window_failed = if let Ok(_reading) = self.stream.playback.io.try_lock() {
                refresh_window_locked(&self.stream, &chosen).is_err()
            } else {
                false
            };
            if window_failed || chosen.handle.stats().error.is_some() {
                self.die(DeadReason::Stalled).await;
                return;
            }
            // A tunnel a bad block came through was removed, since its exit
            // may have changed the block: a fresh one takes its place.
            for _ in 0..chosen.handle.take_replaced_circuits() {
                if chosen.handle.add_tunnel(self.tunnel_spec()).is_err() {
                    self.die(DeadReason::Stalled).await;
                    return;
                }
            }
            let now = epoch + epoch.elapsed().div_f64(self.ladder_scale.max(0.000001));
            let tunnels = chosen.handle.tunnel_stats();
            let ids: HashSet<_> = tunnels.iter().map(|t| t.id.0).collect();
            history.retain(|id, _| ids.contains(id));
            let mut arrival_bps = 0u64;
            let samples: Vec<_> = tunnels
                .iter()
                .map(|t| {
                    let age = t.age.div_f64(self.ladder_scale.max(0.000001));
                    let rows = history.entry(t.id.0).or_insert_with(|| {
                        VecDeque::from([(
                            now.checked_sub(age.min(Duration::from_secs(10)))
                                .unwrap_or(epoch),
                            0,
                        )])
                    });
                    rows.push_back((now, t.fetched_bytes));
                    while rows.len() > 2 && now.duration_since(rows[1].0) >= Duration::from_secs(10)
                    {
                        rows.pop_front();
                    }
                    let (at, before) = rows.front().copied().expect("one sample");
                    let bytes = t.fetched_bytes.saturating_sub(before);
                    let elapsed = now.duration_since(at).as_secs_f64().max(0.001);
                    arrival_bps = arrival_bps.saturating_add((bytes as f64 * 8.0 / elapsed) as u64);
                    Sample {
                        id: t.id.0,
                        age_s: age.as_secs_f32(),
                        bytes_10s: bytes,
                        // A tunnel carries a peer once one has answered
                        // through it.
                        live_peers: t.answered_peers,
                        known_peers: t.known_peers,
                        unanswered_peers: t.live_peers.saturating_sub(t.answered_peers),
                    }
                })
                .collect();
            pool.observe_totals(
                &tunnels
                    .iter()
                    .map(|t| (t.id.0, t.fetched_bytes))
                    .collect::<Vec<_>>(),
            );
            // What the player really reads resizes the stream, when it is
            // known; the last measurement stands while there is none.
            if let Some(measured) =
                lock(&self.stream.playback.consumption).typical_bps(Instant::now())
            {
                self.stream.measured_bps.store(measured, Ordering::Relaxed);
            }
            let rate = sizing_rate(&self.stream, &chosen);
            self.stream.playback.rate_bps.store(rate, Ordering::Relaxed);
            self.stream
                .playback
                .lead_rate_bps
                .store(lead_rate(&self.stream, rate), Ordering::Relaxed);
            let position = self.stream.playback.planned.load(Ordering::SeqCst);
            let buffered = window::buffered_seconds(contiguous(&chosen, position), rate);
            let remaining =
                window::buffered_seconds(chosen.file_bytes.saturating_sub(position), rate);
            // A dip after a full read-ahead asks for a longer one.
            let wanted = {
                let mut read_ahead = lock(&self.stream.read_ahead);
                read_ahead.observe(now, buffered);
                read_ahead.target_s()
            };
            let cap = self
                .stream
                .cache
                .cap()
                .saturating_sub(self.stream.cache.outside(&self.stream.folder));
            let target = window::plan(&chosen.layout, position, rate, wanted, cap)
                .map(|p| p.read_ahead_s.min(remaining))
                .unwrap_or(wanted);
            // What the player has in hand: what is ready behind its read
            // position, and what it already took beyond real time.
            let player = buffered + lock(&self.stream.playback.lead).seconds(Instant::now());
            // The scheduler hears of it on every tick, also while a read
            // holds the stream's storage lock waiting for a piece and the
            // window cannot be refreshed: that is when it matters most.
            chosen
                .handle
                .set_urgency(urgency_of(&self.stream, &chosen, player));
            // The first buffer is there: held, or already taken by a
            // player that opened the stream before it was ready.
            let needed = needed_now(&self.stream, &chosen, rate);
            if player >= needed || buffered >= remaining {
                self.stream.first_buffer.store(true, Ordering::Relaxed);
            }
            let ready = self.stream.first_buffer.load(Ordering::Relaxed);
            let spare_work = self.plan_cache_duty(&chosen, position, player, cap, rate);
            let actions = pool.tick(
                now,
                &samples,
                buffered,
                player,
                target,
                arrival_bps,
                ready,
                spare_work,
                match limits_for {
                    Some(_) => peer_room(
                        self.stream.stream_peers,
                        samples.len(),
                        chosen.handle.peers_full(),
                    ),
                    None => crate::pool::PeerRoom::default(),
                },
            );
            for action in actions {
                match action {
                    PoolAction::Open(count) => {
                        for _ in 0..count {
                            if chosen.handle.add_tunnel(self.tunnel_spec()).is_err() {
                                self.die(DeadReason::Stalled).await;
                                return;
                            }
                        }
                    }
                    PoolAction::Eject(ids) => {
                        for id in ids {
                            let _ = chosen.handle.remove_tunnel(librqbit::TunnelId(id));
                        }
                    }
                    PoolAction::ReplaceAll => {
                        self.transport.swap_group();
                        for tunnel in chosen.handle.tunnel_stats() {
                            let _ = chosen.handle.remove_tunnel(tunnel.id);
                        }
                        for _ in 0..self.stream.pool_start {
                            if chosen.handle.add_tunnel(self.tunnel_spec()).is_err() {
                                self.die(DeadReason::Stalled).await;
                                return;
                            }
                        }
                        self.stream.swaps.fetch_add(1, Ordering::Relaxed);
                    }
                    PoolAction::Dead => {
                        self.die(DeadReason::Stalled).await;
                        return;
                    }
                }
            }
            self.stream.ejected.store(pool.ejected(), Ordering::Relaxed);
            // Once the start-up is over the stream holds at most its limit
            // of live peers, each tunnel its share of them. The first time,
            // those beyond the limit are let go, each tunnel keeping its
            // fastest; afterwards the share follows the number of tunnels,
            // for new peers only.
            //
            // The start-up ends when the stream is ready, or fifteen seconds
            // after the tunnels were opened, whichever comes first: not at
            // ready alone. A player that opens the stream early and plays
            // what it gets keeps the first buffer from ever being full when
            // the film's bitrate is more than hundreds of peers deliver, and
            // those are slower than the limit's few: the stream would stay
            // slow for good. After fifteen seconds the peers that deliver
            // have a measured speed for the choice.
            if ready || pool.started() {
                let circuits = chosen.handle.tunnel_stats().len();
                if limits_for != Some(circuits) {
                    // One peer to every tunnel, unless a number was asked
                    // for: more tunnels are more peers.
                    let limit = self.stream.stream_peers.unwrap_or(circuits);
                    chosen
                        .handle
                        .set_peer_limits(Some(peer_share(limit, circuits)), Some(limit));
                    if limits_for.is_none() {
                        // Counted on the tunnels: a peer whose tunnel the
                        // pool has just removed is on its way out.
                        let live = chosen
                            .handle
                            .tunnel_stats()
                            .iter()
                            .map(|t| t.live_peers)
                            .sum();
                        self.stream.peers_at_ready.store(live, Ordering::Relaxed);
                        // Those let go now are live for a moment longer:
                        // counted again as sharing a tunnel, some would be
                        // moved that are already on their way out.
                        if chosen.handle.trim_peers() > 0 {
                            spread_after = now + SPREAD_SETTLE;
                        }
                    }
                    limits_for = Some(circuits);
                }
                // Peers that came during the start sit several to a tunnel,
                // and tunnels opened since carry none: a stream that holds
                // all the peers it may gives them nobody. A tunnel carries
                // about what one peer delivers, so those that share one are
                // moved to the empty ones.
                if now >= spread_after && chosen.handle.spread_peers() > 0 {
                    spread_after = now + SPREAD_SETTLE;
                }
            }
        }
    }

    /// Decides what is fetched for the cache from now on, and says whether
    /// there is such work. The window takes it up at its next refresh.
    fn plan_cache_duty(
        &self,
        chosen: &Chosen,
        position: u64,
        player: f32,
        cap: u64,
        rate: u64,
    ) -> bool {
        let Some(duty) = &self.stream.duty else {
            return false;
        };
        let now = Instant::now();
        let layout = &chosen.layout;
        let wanted_s = lock(&self.stream.read_ahead).target_s();
        // The plan the window is applied with: what the read-ahead already
        // reaches is kept, and that room is not the cache's to take.
        let reading = layout.pieces(position, position.saturating_add(1)).start;
        let keep = window::keep_until(lock(&self.stream.reaches).as_ref(), reading);
        let plan = window::plan_keeping(layout, position, rate, wanted_s, cap, keep);
        let held: HashSet<u32> = chosen
            .handle
            .have_pieces_in(0..layout.total_pieces)
            .unwrap_or_default()
            .into_iter()
            .collect();
        // Playback first: the stream is calm, its read-ahead is full (a
        // late piece somewhere in it aside), a reader is open, and it has
        // been so for a while.
        let settled = {
            let mut since = lock(&duty.settled_since);
            if window::urgency_for(player) == librqbit::Urgency::Calm
                && plan
                    .as_ref()
                    .is_some_and(|plan| window::read_ahead_held(&plan.urgent, &held))
                && self.stream.playback.active.load(Ordering::SeqCst)
            {
                now.duration_since(*since.get_or_insert(now)) >= SETTLE
            } else {
                *since = None;
                false
            }
        };
        let Some(plan) = plan else {
            return false;
        };
        // What playback itself holds or may fetch, and so what the budget
        // has left over.
        let staged: HashSet<u32> = lock(&duty.state).staged().iter().copied().collect();
        let mut playback: HashSet<u32> = held.difference(&staged).copied().collect();
        for range in &plan.window {
            playback.extend(range.clone());
        }
        let room = cap
            .saturating_sub(16 * MIB)
            .saturating_sub(playback.len() as u64 * u64::from(layout.piece_len));
        let wanted = duty.sink.wanted(self.stream.info_hash);
        let staged = lock(&duty.state).plan_fill(Fill {
            now,
            allowed: settled,
            wanted: &wanted,
            held: &held,
            playback: &plan.window,
            will_play: layout.pieces(position, layout.file_len),
            reading,
            cache_has: &|piece| duty.sink.has(self.stream.info_hash, piece),
            piece_len: layout.piece_len,
            room,
            rate_cap_bps: duty.rate_cap_bps,
        });
        // Spare work for the tunnels is what is still to be fetched: pieces
        // that only wait to be handed off give them nothing to do.
        staged.iter().any(|piece| !held.contains(piece))
    }

    /// Reports the stream dead, then removes its torrent and files. Dead
    /// comes first so that the status never shows the torrent going away;
    /// it stays readable until `stop`.
    async fn die(&self, reason: DeadReason) {
        self.stream.playback.cancel();
        self.stream.playback.io.lock().await.take();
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

/// The bitrate the stream is sized for, in bit/s. With a known runtime it
/// is the file's average, or what the player really reads when that is
/// more; without one it is what the player reads once that is known, and
/// 8 Mbit/s until then.
fn sizing_rate(stream: &Stream, chosen: &Chosen) -> u64 {
    let measured = stream.measured_bps.load(Ordering::Relaxed);
    let average = stream
        .runtime_s
        .is_some_and(|runtime| runtime > 0)
        .then_some(chosen.bitrate_bps);
    sized_for(average, measured)
}

/// The bitrate to size a stream for, from the film's average (when its
/// runtime is known) and what the player was measured to read (0 when it
/// was not).
fn sized_for(average: Option<u64>, measured: u64) -> u64 {
    match average {
        // More than three times the film's average is a player filling a
        // buffer of its own, not the film.
        Some(average) => average.max(measured.min(average.saturating_mul(3))),
        None if measured > 0 => measured,
        None => DEFAULT_BITRATE_BPS,
    }
}

/// Whether the stream's bitrate is more than an assumption: a running time
/// was given, or the player's reading has been measured.
fn rate_known(stream: &Stream) -> bool {
    stream.runtime_s.is_some_and(|runtime| runtime > 0)
        || stream.measured_bps.load(Ordering::Relaxed) > 0
}

/// The rate for turning what the player took into seconds of video: the
/// rate the stream is sized for, or 0 while that is only an assumption.
fn lead_rate(stream: &Stream, sizing: u64) -> u64 {
    if rate_known(stream) { sizing } else { 0 }
}

/// How many seconds this stream needs buffered to be ready, as of now:
/// five when its read-ahead fills fast, ten otherwise.
///
/// What is measured is the film itself: the pieces of the read-ahead that
/// are held, wherever they are in it. Not what arrives: the end of the
/// file is fetched in the same seconds, and megabytes that go there are
/// not seconds in the player's hand. And only against a bitrate that is
/// known: a film of unknown length is sized for an assumed 8 Mbit/s, and
/// two megabytes a second are less than a 20 Mbit/s film plays.
fn needed_now(stream: &Stream, chosen: &Chosen, rate: u64) -> f32 {
    let held = lock(&stream.reaches).clone().map_or(0, |reach| {
        let pieces = chosen
            .handle
            .have_pieces_in(reach)
            .map_or(0, |held| held.len());
        pieces as u64 * u64::from(chosen.layout.piece_len)
    });
    let mut inflow = lock(&stream.inflow);
    inflow.observe(Instant::now(), held);
    crate::adapt::needed_s(inflow.bytes_per_s(), rate, rate_known(stream))
}

/// The rate last set by the stream's watch task, or the file's own before
/// it has run.
fn rate_bps(stream: &Stream, chosen: &Chosen) -> u64 {
    match stream.playback.rate_bps.load(Ordering::Relaxed) {
        0 => chosen.bitrate_bps,
        rate => rate,
    }
}

/// Contiguous verified bytes from a file-relative playback position.
fn contiguous(chosen: &Chosen, pos: u64) -> u64 {
    let pos = pos.min(chosen.file_bytes);
    let start = chosen.layout.file_offset.saturating_add(pos);
    let end = chosen.layout.file_offset.saturating_add(chosen.file_bytes);
    let piece = u64::from(chosen.layout.piece_len);
    let first = (start / piece) as u32;
    let held = chosen
        .handle
        .have_pieces_in(first..chosen.layout.total_pieces)
        .unwrap_or_default();
    let mut next = first;
    for p in held {
        if p != next {
            break;
        }
        next += 1;
    }
    (u64::from(next) * piece).min(end).saturating_sub(start)
}
/// Serializes window changes with the storage read critical section. Cancelling
/// an old reader wakes its pending read before any seek-driven eviction.
/// A reader that jumps to something already held, outside the read-ahead,
/// is taken to be looking something up until it has read this much there.
const LOOK_BYTES: u64 = 4 * MIB;

/// Decides where the stream is planned from, and says whether the reader is
/// only looking at something.
///
/// A player reads the index at the end of a file when it opens it, and
/// comes straight back. If the window followed it there, the read-ahead
/// being fetched at the start would be cancelled, its answers would arrive
/// for nothing, and it would all be asked for again a moment later. On a
/// Fire TV that was 5 MiB thrown away in the six seconds after the player
/// opened, and a stream that went from calm to starving.
///
/// So a jump out of the read-ahead to pieces that are held moves nothing:
/// not the window, not what is known of the player's buffer. The stream
/// follows once the reader has read on for a while there, or needs
/// something that is not held.
///
/// Nor does a jump into the pinned tail of the file, held or not: a
/// container's index is there, those pieces are in the window whatever is
/// played (unless the budget is too short to hold them beside what is
/// read: then the tail is like any other place, and a jump there moves the
/// stream), and a stream that is ready with five seconds is opened before
/// its tail has been fetched. They go to the head of the schedule instead
/// (see `looked_at`). The pinned head gets no such treatment: a jump to the
/// start of a file is the start of playback.
///
/// A look that ends anywhere but back in the read-ahead was a seek, and is
/// reported as one: the caller forgets what it knew of the player's buffer,
/// as it does at any seek.
fn settle(stream: &Stream, chosen: &Chosen) -> Reading {
    let pos = stream.playback.position.load(Ordering::SeqCst);
    let piece = |at: u64| chosen.layout.pieces(at, at.saturating_add(1)).start;
    let mut look = lock(&stream.playback.look);
    let inside = lock(&stream.reaches)
        .as_ref()
        .is_none_or(|reach| reach.contains(&piece(pos)));
    let looking = !inside && {
        let began = *look.get_or_insert(pos);
        let next = pos
            .saturating_add(u64::from(chosen.layout.piece_len))
            .min(chosen.layout.file_len.saturating_sub(1));
        let wanted = piece(pos)..piece(next) + 1;
        // (A tail that a short budget made give way is not in the window:
        // a reader that goes there has moved, and the stream follows it.)
        let in_tail = window::tail_pin(&chosen.layout.pins())
            .is_some_and(|tail| tail.contains(&piece(pos)))
            && lock(&stream.applied)
                .as_ref()
                .is_none_or(|(window, _, _)| window.iter().any(|held| held.contains(&piece(pos))));
        in_tail
            || (pos >= began
                && pos - began < LOOK_BYTES
                && chosen
                    .handle
                    .have_pieces_in(wanted.clone())
                    .is_some_and(|held| held.len() == wanted.len()))
    };
    if looking {
        return Reading::Looking;
    }
    *look = None;
    stream.playback.planned.store(pos, Ordering::SeqCst);
    if inside {
        Reading::Inside
    } else {
        Reading::Moved
    }
}

/// Where a reader is, as `settle` found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// In the read-ahead: playing.
    Inside,
    /// Outside it, looking at something: nothing moves.
    Looking,
    /// Outside it, and not just looking: a seek. The stream is planned from
    /// there now.
    Moved,
}

/// At a seek or a new reader, nothing is known of the player's buffer, and
/// the read-ahead starts again from empty, which is no dip.
fn forget_the_player(stream: &Stream) {
    lock(&stream.playback.lead).reset();
    lock(&stream.read_ahead).reset();
}

async fn refresh_window(stream: &Stream, chosen: &Chosen) -> anyhow::Result<()> {
    let _reading = stream.playback.io.lock().await;
    refresh_window_locked(stream, chosen)
}
fn refresh_window_locked(stream: &Stream, chosen: &Chosen) -> anyhow::Result<()> {
    stream.cache.refresh(false);
    let cap = stream
        .cache
        .cap()
        .saturating_sub(stream.cache.outside(&stream.folder));
    stream
        .low_storage
        .store(cap < LOW_STORAGE_CAP, Ordering::Relaxed);
    let rate = rate_bps(stream, chosen);
    let plan_from = |pos: u64| {
        let wanted = lock(&stream.read_ahead).target_s();
        // What the read-ahead already reaches is not given back while the
        // reader is inside it: a lower estimate of the bitrate, or a target
        // that has shrunk, only stops its far end from moving on for a
        // while. Giving pieces back cancelled what had been asked for, and
        // megabytes of answers were thrown away as they arrived.
        let reading = chosen.layout.pieces(pos, pos.saturating_add(1)).start;
        let keep = window::keep_until(lock(&stream.reaches).as_ref(), reading);
        window::plan_keeping(&chosen.layout, pos, rate, wanted, cap, keep)
            .ok_or_else(|| anyhow::anyhow!("not enough free storage"))
    };
    let mut pos = stream.playback.planned.load(Ordering::SeqCst);
    let mut plan = plan_from(pos)?;
    // A reader that is looking at something reads there while the stream is
    // planned from where it plays. A plan that does not hold what it looks
    // at leaves it nothing to look at: the budget fell since the look
    // began, and an end of the file gave way. It has moved then, and the
    // stream is planned from where it reads. (The engine does not let go of
    // the piece a reader is on: planned from elsewhere, that piece was held
    // on room the plan had not set aside, and the stream ended.)
    let at = stream.playback.position.load(Ordering::SeqCst);
    let looking = lock(&stream.playback.look).is_some();
    if looking && !window::holds(&plan, &chosen.layout, pos, at) {
        *lock(&stream.playback.look) = None;
        stream.playback.planned.store(at, Ordering::SeqCst);
        forget_the_player(stream);
        pos = at;
        plan = plan_from(pos)?;
    }
    *lock(&stream.reaches) = plan
        .urgent
        .first()
        .zip(plan.urgent.last())
        .map(|(first, last)| *first..*last + 1);
    stream
        .read_ahead_s
        .store(plan.read_ahead_s.to_bits(), Ordering::Relaxed);
    stream
        .low_storage
        .store(plan.low_storage || cap < LOW_STORAGE_CAP, Ordering::Relaxed);
    // Pieces staged for the cache join the window, unless playback has moved
    // onto them since they were chosen.
    let will_play = chosen.layout.pieces(pos, chosen.layout.file_len);
    let mut staged: Vec<u32> = stream
        .duty
        .as_ref()
        .map(|duty| lock(&duty.state).staged().to_vec())
        .unwrap_or_default();
    staged.retain(|p| !will_play.contains(p) && !plan.window.iter().any(|r| r.contains(p)));
    if apply_window(stream, chosen, &plan, &staged, pos, cap)? {
        return Ok(());
    }
    // With the staged pieces the reservation does not fit: cache duty gives
    // way, and the stream goes on with what playback needs.
    anyhow::ensure!(
        !staged.is_empty() && apply_window(stream, chosen, &plan, &[], pos, cap)?,
        "cache reservation exceeds budget"
    );
    Ok(())
}

/// Applies the playback plan with these pieces staged for the cache: the
/// window, what is deleted, and the schedule. `false` when the reservation
/// would exceed the budget; nothing new is permitted then.
fn apply_window(
    stream: &Stream,
    chosen: &Chosen,
    plan: &window::Plan,
    staged: &[u32],
    pos: u64,
    cap: u64,
) -> anyhow::Result<bool> {
    let window = window::with_pieces(&plan.window, staged);
    // Close the old request set first, cancelling out-of-window work. The
    // engine drops those partial pieces before admitting new reservations.
    let previous = lock(&stream.applied).clone();
    if previous
        .as_ref()
        .is_some_and(|(w, k, c)| *w == window && *k == plan.keep_from_piece && *c == cap)
    {
        chosen
            .handle
            .set_urgent(schedule(stream, chosen, plan, staged, pos))?;
        return Ok(true);
    }
    let mut narrowed = Vec::new();
    if let Some((old, _, _)) = &previous {
        for a in old {
            for b in &window {
                let start = a.start.max(b.start);
                let end = a.end.min(b.end);
                if start < end {
                    narrowed.push(start..end);
                }
            }
        }
    }
    chosen.handle.set_piece_window(&narrowed)?;
    // The ends the plan holds: one that a short budget made give way is
    // let go like any other piece outside the window.
    let pins = &plan.pins;
    let retained = chosen
        .handle
        .have_pieces_in(0..chosen.layout.total_pieces)
        .unwrap_or_default();
    // Kept: the pinned head and tail as far as the plan holds them, what lies
    // behind the read position for rewinding, the window, and what is staged
    // for the cache until the cache has it.
    let forget: Vec<_> = retained
        .iter()
        .copied()
        .filter(|p| {
            !pins.iter().any(|r| r.contains(p))
                && !staged.contains(p)
                && (*p < plan.keep_from_piece
                    || !window.iter().any(|r| r.contains(p))
                        && *p >= chosen.layout.pieces(pos, pos.saturating_add(1)).start)
        })
        .collect();
    // The engine does not let go of the piece a reader is on, nor of the one
    // after it. Such a piece stays for now: it is charged with what is held
    // below, and it is let go at a later refresh. (A piece of the next file,
    // fetched for the cache, can be that piece when the reader is at the
    // end of this file; failing here ended the stream.)
    if let Err(error) = chosen.handle.forget_pieces(&forget)
        && error.downcast_ref::<librqbit::PiecesRefused>().is_none()
    {
        return Err(error);
    }
    // Charge every held or permitted piece once, including missing pieces in
    // flight. The additional reserve covers work finishing during cancellation.
    let held: HashSet<u32> = chosen
        .handle
        .have_pieces_in(0..chosen.layout.total_pieces)
        .unwrap_or_default()
        .into_iter()
        .collect();
    if let Some(duty) = &stream.duty {
        let gone: Vec<u32> = forget
            .iter()
            .copied()
            .filter(|p| !held.contains(p))
            .collect();
        lock(&duty.state).forgotten(&gone);
    }
    let mut reserved: HashSet<u32> = held;
    for range in &window {
        reserved.extend(range.clone());
    }
    let bytes = (reserved.len() as u64).saturating_mul(u64::from(chosen.layout.piece_len));
    if bytes.saturating_add(16 * MIB) > cap {
        return Ok(false);
    }
    // The window and the schedule in one step: a piece that comes into the
    // window is in the schedule at once. Set one after the other, it was in
    // the window alone for a moment, a peer with nothing to do took it
    // whole, and those requests were cancelled when the schedule caught up.
    chosen
        .handle
        .set_piece_window_and_urgent(&window, schedule(stream, chosen, plan, staged, pos))?;
    *lock(&stream.applied) = Some((window, plan.keep_from_piece, cap));
    Ok(true)
}

/// Hands verified pieces to the cache, at most two at a time: those fetched
/// for it first, then the lowest held, which is the next to be deleted. A
/// piece is read back and checked on a blocking thread, then given to the
/// cache; a piece deleted in the meantime is counted as missed. It never
/// keeps a piece from being deleted.
async fn hand_off(
    duty: Arc<DutyShared>,
    handle: Arc<ManagedTorrent>,
    info_hash: InfoHash,
    layout: window::Layout,
    playback: Arc<crate::reader::Playback>,
) {
    let total_pieces = layout.total_pieces;
    // The piece the reader is on: what lies before it is deleted first.
    let reading = || {
        let pos = playback.planned.load(Ordering::SeqCst);
        layout.pieces(pos, pos.saturating_add(1)).start
    };
    let mut in_hand = tokio::task::JoinSet::new();
    let mut again = tokio::time::interval(Duration::from_millis(200));
    again.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = again.tick() => {}
            Some(_) = in_hand.join_next() => {}
        }
        let held = handle.have_pieces_in(0..total_pieces).unwrap_or_default();
        let next = lock(&duty.state).next_hand_offs(&held, reading(), Instant::now());
        for piece in next {
            let (duty, handle) = (duty.clone(), handle.clone());
            in_hand.spawn(async move {
                if duty.sink.has(info_hash, piece) {
                    lock(&duty.state).cache_has(piece);
                    return;
                }
                let read = tokio::task::spawn_blocking(move || handle.read_piece(piece)).await;
                let Ok(Ok(data)) = read else {
                    lock(&duty.state).hand_off_dropped(piece);
                    return;
                };
                let bytes = data.len() as u64;
                let put = duty.sink.put(info_hash, piece, data.into());
                match tokio::time::timeout(HAND_OFF_TIMEOUT, put).await {
                    Ok(Ok(())) => lock(&duty.state).handed_off(piece, bytes),
                    _ => lock(&duty.state).hand_off_failed(piece, Instant::now()),
                }
            });
        }
    }
}

/// What the player has in hand, in seconds: what is ready behind its read
/// position, and what it already took beyond real time.
/// The pieces of the pinned tail a reader that is looking there reads
/// next: from where it is to the end of the file.
fn looked_at(stream: &Stream, chosen: &Chosen) -> Vec<u32> {
    if lock(&stream.playback.look).is_none() {
        return Vec::new();
    }
    let pos = stream.playback.position.load(Ordering::SeqCst);
    let at = chosen.layout.pieces(pos, pos.saturating_add(1)).start;
    window::tail_pin(&chosen.layout.pins())
        .filter(|tail| tail.contains(&at))
        .map(|tail| (at..tail.end).collect())
        .unwrap_or_default()
}

/// How short the player is, with `player_s` seconds in hand. One that
/// waits for something it is looking at has nothing, whatever is ready
/// where it will play.
fn urgency_of(stream: &Stream, chosen: &Chosen, player_s: f32) -> librqbit::Urgency {
    let waits = looked_at(stream, chosen).first().is_some_and(|piece| {
        chosen
            .handle
            .have_pieces_in(*piece..piece.saturating_add(1))
            .is_none_or(|held| held.is_empty())
    });
    if waits {
        librqbit::Urgency::Starving
    } else {
        window::urgency_for(player_s)
    }
}

fn player_buffer_s(stream: &Stream, chosen: &Chosen, pos: u64) -> f32 {
    window::buffered_seconds(contiguous(chosen, pos), rate_bps(stream, chosen))
        + lock(&stream.playback.lead).seconds(Instant::now())
}

/// What the engine's block scheduler is asked to fetch for this plan:
/// everything in the window. The read-ahead in playback order, its first
/// ten seconds as the near zone; right after those the pinned head and tail
/// of the file; how short the player is; and last the pieces staged for the
/// cache, as spare work.
fn schedule(
    stream: &Stream,
    chosen: &Chosen,
    plan: &window::Plan,
    staged: &[u32],
    pos: u64,
) -> librqbit::UrgentConfig {
    // (Only what the plan holds: a piece outside the window cannot be asked for.)
    let looked: Vec<u32> = looked_at(stream, chosen)
        .into_iter()
        .filter(|piece| plan.window.iter().any(|held| held.contains(piece)))
        .collect();
    let window::Scheduled {
        pieces,
        near,
        pinned,
        spare,
    } = window::scheduled(plan, &plan.pins, staged, &looked);
    librqbit::UrgentConfig {
        pieces,
        near,
        pinned,
        spare,
        urgency: urgency_of(stream, chosen, player_buffer_s(stream, chosen, pos)),
        min_tunnels: 4,
        block_timeout: Duration::from_secs(5),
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
    fn a_refused_peer_is_dialled_encrypted_unless_plain_text_only_is_asked_for() {
        assert_eq!(handshake_setting(false), librqbit::Encryption::WhenRefused);
        assert_eq!(handshake_setting(true), librqbit::Encryption::Allowed);
    }

    #[test]
    fn a_stream_reports_the_dials_made_since_it_began() {
        let map = |pairs: &[(&str, u64)]| -> std::collections::BTreeMap<String, u64> {
            pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
        };
        let before = map(&[("ExitTimeout", 5), ("Opened", 2)]);
        let now = map(&[("ExitTimeout", 9), ("Opened", 2), ("RemoteConnectionRefused", 1)]);
        assert_eq!(
            since(&now, &before),
            map(&[("ExitTimeout", 4), ("RemoteConnectionRefused", 1)])
        );
    }

    #[test]
    fn the_share_is_one_at_32_circuits_and_two_at_16_or_fewer() {
        assert_eq!(peer_share(32, 32), 1);
        assert_eq!(peer_share(32, 16), 2);
        // Never more than two, though 20 circuits of two would hold 40:
        // the stream's own limit keeps the total at 32.
        assert_eq!(peer_share(32, 20), 2);
        assert_eq!(peer_share(32, 4), 2);
        assert_eq!(peer_share(32, 0), 2);
        // A limit below the number of circuits: one each.
        assert_eq!(peer_share(1, 2), 1);
    }

    #[test]
    fn the_pool_stops_growing_where_every_peer_has_a_place() {
        // Sixteen tunnels of two: a place for all 32, with 31 live or 32.
        assert!(peer_room(Some(32), 16, false).placed);
        assert!(peer_room(Some(32), 20, false).placed);
        assert!(peer_room(Some(32), 32, false).placed);
        // Eight tunnels have sixteen places, four have eight: room to grow.
        assert!(!peer_room(Some(32), 8, false).placed);
        assert!(!peer_room(Some(32), 4, false).placed);
        assert!(!peer_room(Some(32), 4, false).full);
        assert!(peer_room(Some(32), 4, true).full);
        // Without a number of its own the stream may hold a peer for every
        // tunnel: a new tunnel brings its place, however many there are.
        for circuits in [4, 32, 256] {
            let room = peer_room(None, circuits, true);
            assert!(room.follows && !room.placed && room.full);
        }
    }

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
    fn a_stream_is_sized_for_the_film_and_for_what_the_player_reads_within_reason() {
        // Nothing known: 8 Mbit/s. Only a measurement: that.
        assert_eq!(sized_for(None, 0), 8_000_000);
        assert_eq!(sized_for(None, 40_000_000), 40_000_000);
        // The film's average, and more when this part of it runs above it.
        assert_eq!(sized_for(Some(6_000_000), 0), 6_000_000);
        assert_eq!(sized_for(Some(6_000_000), 4_000_000), 6_000_000);
        assert_eq!(sized_for(Some(6_000_000), 9_000_000), 9_000_000);
        // Not five times its average: that is a player filling a buffer of
        // its own, not the film. Three times is the most that is believed.
        assert_eq!(sized_for(Some(6_000_000), 30_000_000), 18_000_000);
    }
    #[test]
    fn bitrate_comes_from_the_runtime_or_defaults_to_8_mbit() {
        assert_eq!(bitrate_bps(1_000_000, Some(8)), 1_000_000);
        assert_eq!(bitrate_bps(1_000_000, None), 8_000_000);
        assert_eq!(bitrate_bps(1_000_000, Some(0)), 8_000_000);
    }
}
