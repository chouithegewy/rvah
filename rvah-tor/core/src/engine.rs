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
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures::FutureExt;
use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, ConnectionOptions, ManagedTorrent, PeerConnectionOptions,
    PeerConnector, Session, SessionOptions, TrackerFetch, generate_azereus_style,
};
use sha2::{Digest, Sha256};
use tokio::task::JoinHandle;

use crate::api::{DeadReason, PrepareError, PrepareRequest, Stage, State, StreamId, StreamStatus};
use crate::pick::pick_file;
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

type InfoHash = [u8; 20];

/// Locks a mutex, ignoring poisoning: every value behind these locks stays
/// consistent between statements.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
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
    cleanups: Mutex<HashMap<StreamId, JoinHandle<()>>>,
    peers: PeerBook,
    runtime: tokio::runtime::Handle,
}

/// What a stream asked for, and where it is.
struct Stream {
    info_hash: InfoHash,
    season: Option<u32>,
    episode: Option<u32>,
    runtime_s: Option<u32>,
    phase: Mutex<Phase>,
    task: Mutex<Option<JoinHandle<()>>>,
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

        let stream = Arc::new(Stream {
            info_hash,
            season: req.season,
            episode: req.episode,
            runtime_s: req.runtime_s,
            phase: Mutex::new(Phase::Starting),
            task: Mutex::default(),
        });
        let mut streams = lock(&self.streams);
        if streams.contains_key(&id) {
            return Ok(id);
        }
        streams.insert(id.clone(), stream.clone());
        self.peers.watch(info_hash);

        let previous_cleanup = lock(&self.cleanups).remove(&id);
        let task = self.runtime.spawn(run_stream(
            self.session.clone(),
            self.transport.clone(),
            stream.clone(),
            magnet,
            id.0.clone(),
            previous_cleanup,
        ));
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
            // One tunnel, no swaps and no wasted bytes until later tasks.
            tunnels: 1,
            swaps: 0,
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
                } else if status.peers_found == 0 {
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
        let cleanup = self.runtime.spawn(async move {
            if let Some(task) = task {
                // Aborted; waiting makes sure it no longer touches the engine.
                let _ = task.await;
            }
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
        });
        lock(&self.cleanups).insert(id.clone(), cleanup);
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
            custom_connector: Some(transport.connector()),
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

/// The life of one stream: wait for the transport, fetch the metadata (with
/// nothing selected), pick the file, select it.
async fn run_stream(
    session: Arc<Session>,
    transport: Arc<dyn Transport>,
    stream: Arc<Stream>,
    magnet: String,
    sub_folder: String,
    previous_cleanup: Option<JoinHandle<()>>,
) {
    if let Some(cleanup) = previous_cleanup {
        let _ = cleanup.await;
    }
    while !transport.ready().0 {
        tokio::time::sleep(TRANSPORT_POLL).await;
    }

    let options = AddTorrentOptions {
        paused: false,
        only_files: Some(Vec::new()),
        sub_folder: Some(sub_folder),
        overwrite: true,
        ..Default::default()
    };
    // The metadata is fetched inside this call, which returns only once it
    // has arrived. A later task bounds it in time.
    let added = session
        .add_torrent(AddTorrent::from_url(magnet), Some(options))
        .await;
    let Some(handle) = added.ok().and_then(|response| response.into_handle()) else {
        // Placeholder until the retry rules: the engine gave up on the torrent.
        stream.set(Phase::Dead(DeadReason::NoMetadata));
        return;
    };
    if handle.wait_until_initialized().await.is_err() {
        stream.set(Phase::Dead(DeadReason::Stalled));
        return;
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
    let Some(file_id) = pick_file(&files, stream.season, stream.episode) else {
        stream.set(Phase::Dead(DeadReason::NoVideo));
        let _ = session.delete(TorrentIdOrHash::Id(handle.id()), true).await;
        return;
    };
    if session
        .update_only_files(&handle, &HashSet::from([file_id]))
        .await
        .is_err()
    {
        stream.set(Phase::Dead(DeadReason::Stalled));
        return;
    }

    let (path, file_bytes) = files[file_id].clone();
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_owned();
    stream.set(Phase::Chosen(Chosen {
        handle,
        file_id,
        file_name,
        file_bytes,
        bitrate_bps: bitrate_bps(file_bytes, stream.runtime_s),
    }));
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

/// The distinct peer addresses trackers named, per info hash, for the
/// streams being watched. Before the metadata arrives the engine exposes
/// nothing per torrent, so the tracker answers are counted here.
#[derive(Clone, Default)]
struct PeerBook(Arc<Mutex<HashMap<InfoHash, HashSet<SocketAddr>>>>);

impl PeerBook {
    fn watch(&self, info_hash: InfoHash) {
        lock(&self.0).entry(info_hash).or_default();
    }

    fn forget(&self, info_hash: &InfoHash) {
        lock(&self.0).remove(info_hash);
    }

    fn count(&self, info_hash: &InfoHash) -> u32 {
        lock(&self.0)
            .get(info_hash)
            .map_or(0, |peers| peers.len().try_into().unwrap_or(u32::MAX))
    }

    fn record(&self, info_hash: &InfoHash, found: Vec<SocketAddr>) {
        if let Some(peers) = lock(&self.0).get_mut(info_hash) {
            peers.extend(found);
        }
    }

    /// The transport's tracker fetch, recording the peers of every answer.
    fn counting(&self, inner: TrackerFetch) -> TrackerFetch {
        let book = self.clone();
        Arc::new(move |url: url::Url| {
            let info_hash = announce_info_hash(&url);
            let answer = inner(url);
            let book = book.clone();
            async move {
                let body = answer.await?;
                if let Some(info_hash) = info_hash {
                    book.record(&info_hash, tracker_peers(&body));
                }
                Ok(body)
            }
            .boxed()
        })
    }
}

/// The `info_hash` parameter of an announce URL (raw bytes, percent-encoded).
fn announce_info_hash(url: &url::Url) -> Option<InfoHash> {
    let value = url
        .query()?
        .split('&')
        .find_map(|pair| pair.strip_prefix("info_hash="))?;
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(20);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out.try_into().ok()
}

/// A bencoded value, as far as peer lists need one.
enum Bencode<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Bencode<'a>>),
    Dict(Vec<(&'a [u8], Bencode<'a>)>),
}

/// Parses the bencoded value at the start of `b`; returns it and the rest.
fn bdecode(b: &[u8], depth: u8) -> Option<(Bencode<'_>, &[u8])> {
    if depth > 16 {
        return None;
    }
    match *b.first()? {
        b'i' => {
            let end = b.iter().position(|&c| c == b'e')?;
            let value = std::str::from_utf8(&b[1..end]).ok()?.parse().ok()?;
            Some((Bencode::Int(value), &b[end + 1..]))
        }
        b'l' => {
            let mut rest = &b[1..];
            let mut items = Vec::new();
            while *rest.first()? != b'e' {
                let (item, next) = bdecode(rest, depth + 1)?;
                items.push(item);
                rest = next;
            }
            Some((Bencode::List(items), &rest[1..]))
        }
        b'd' => {
            let mut rest = &b[1..];
            let mut items = Vec::new();
            while *rest.first()? != b'e' {
                let (Bencode::Bytes(key), next) = bdecode(rest, depth + 1)? else {
                    return None;
                };
                let (value, next) = bdecode(next, depth + 1)?;
                items.push((key, value));
                rest = next;
            }
            Some((Bencode::Dict(items), &rest[1..]))
        }
        b'0'..=b'9' => {
            let colon = b.iter().position(|&c| c == b':')?;
            let len: usize = std::str::from_utf8(&b[..colon]).ok()?.parse().ok()?;
            let start = colon + 1;
            let end = start.checked_add(len)?;
            Some((Bencode::Bytes(b.get(start..end)?), &b[end..]))
        }
        _ => None,
    }
}

/// The peer addresses of a tracker answer: `peers` (compact IPv4, or a list
/// of `{ip, port}` dictionaries) and `peers6` (compact IPv6). An unreadable
/// answer names none.
fn tracker_peers(body: &[u8]) -> Vec<SocketAddr> {
    let Some((Bencode::Dict(items), _)) = bdecode(body, 0) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, value) in &items {
        match (*key, value) {
            (b"peers", Bencode::Bytes(data)) => {
                out.extend(data.as_chunks::<6>().0.iter().map(|c| {
                    let ip = Ipv4Addr::new(c[0], c[1], c[2], c[3]);
                    SocketAddr::new(IpAddr::V4(ip), u16::from_be_bytes([c[4], c[5]]))
                }));
            }
            (b"peers", Bencode::List(list)) => out.extend(list.iter().filter_map(dict_peer)),
            (b"peers6", Bencode::Bytes(data)) => {
                out.extend(data.as_chunks::<18>().0.iter().map(|c| {
                    let mut octets = [0u8; 16];
                    octets.copy_from_slice(&c[..16]);
                    let port = u16::from_be_bytes([c[16], c[17]]);
                    SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port)
                }));
            }
            _ => {}
        }
    }
    out
}

/// A peer given as a `{ip, port}` dictionary.
fn dict_peer(value: &Bencode<'_>) -> Option<SocketAddr> {
    let Bencode::Dict(items) = value else {
        return None;
    };
    let mut ip = None;
    let mut port = None;
    for (key, value) in items {
        match (*key, value) {
            (b"ip", Bencode::Bytes(text)) => {
                ip = std::str::from_utf8(text).ok()?.parse::<IpAddr>().ok();
            }
            (b"port", Bencode::Int(number)) => port = u16::try_from(*number).ok(),
            _ => {}
        }
    }
    Some(SocketAddr::new(ip?, port?))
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
    fn bitrate_comes_from_the_runtime_or_defaults_to_8_mbit() {
        assert_eq!(bitrate_bps(1_000_000, Some(8)), 1_000_000);
        assert_eq!(bitrate_bps(1_000_000, None), 8_000_000);
        assert_eq!(bitrate_bps(1_000_000, Some(0)), 8_000_000);
    }

    #[test]
    fn tracker_answers_give_their_peers() {
        let mut body = b"d8:intervali1800e5:peers12:".to_vec();
        body.extend_from_slice(&[127, 0, 0, 1, 0x1a, 0xe1, 192, 0, 2, 7, 0, 80]);
        body.extend_from_slice(b"6:peers618:");
        body.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        body.extend_from_slice(&[0, 81]);
        body.push(b'e');
        assert_eq!(
            tracker_peers(&body),
            [
                "127.0.0.1:6881".parse::<SocketAddr>().unwrap(),
                "192.0.2.7:80".parse().unwrap(),
                "[::1]:81".parse().unwrap(),
            ]
        );

        let dicts = b"d8:intervali60e5:peersld2:ip9:192.0.2.14:porti6881eed2:ip3:bad4:porti1eeee";
        assert_eq!(
            tracker_peers(dicts),
            ["192.0.2.1:6881".parse::<SocketAddr>().unwrap()]
        );

        assert!(tracker_peers(b"d14:failure reason3:nope").is_empty());
        assert!(tracker_peers(b"5:peers").is_empty());
        assert!(tracker_peers(b"d5:peers999:").is_empty());
        assert!(tracker_peers(b"").is_empty());
    }

    #[test]
    fn the_info_hash_is_read_from_an_announce_url() {
        let hash: InfoHash = core::array::from_fn(|i| if i == 0 { b'A' } else { i as u8 * 13 });
        let encoded: String = hash.iter().map(|b| format!("%{b:02X}")).collect();
        let url: url::Url =
            format!("http://t.example/announce?info_hash={encoded}&peer_id=x&port=1&passkey=abc")
                .parse()
                .unwrap();
        assert_eq!(announce_info_hash(&url), Some(hash));

        // Unreserved bytes may be left unencoded.
        let url: url::Url = format!("http://t.example/a?info_hash=AAAAAAAAAAAAAAAAAAA{}", "%00")
            .parse()
            .unwrap();
        let mut expected = [b'A'; 20];
        expected[19] = 0;
        assert_eq!(announce_info_hash(&url), Some(expected));

        let short: url::Url = "http://t.example/a?info_hash=%01".parse().unwrap();
        assert_eq!(announce_info_hash(&short), None);
        let none: url::Url = "http://t.example/a?x=1".parse().unwrap();
        assert_eq!(announce_info_hash(&none), None);
    }
}
