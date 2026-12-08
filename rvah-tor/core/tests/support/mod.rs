//! A local test swarm: a seeder in this process, reached over loopback TCP,
//! and a [`Transport`] that leads the engine to it. No Tor, no internet.
//!
//! The seeder is a second engine session listening on `127.0.0.1` (an
//! ephemeral port) with upload enabled. Its files hold deterministic
//! pseudo-random bytes, so [`Swarm::bytes`] recomputes them instead of storing
//! them twice.

#![allow(dead_code)] // Each test binary uses a different part of this module.

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures::FutureExt;
use librqbit::{
    BoxPeerStream, CreateTorrentOptions, ListenerMode, ListenerOptions, PeerConnector, Session,
    SessionOptions, TrackerFetch,
};
use rvah_tor::{Engine, PrepareRequest, StreamId, StreamStatus, Transport};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The tracker URL a [`Swarm::request`] carries. Its host is never contacted:
/// the loopback tracker fetch answers every URL itself.
pub const TRACKER_URL: &str = "http://t.example:6969/announce";

/// The piece length of the generated torrents.
pub const PIECE_LENGTH: u32 = 1 << 20;

/// One generated file of the swarm.
struct SeedFile {
    /// The path inside the torrent, as the engine lists it.
    path: String,
    len: u64,
    /// The seed of the file's byte generator.
    seed: u64,
}

/// A seeder session and the torrent it serves.
pub struct Swarm {
    dir: tempfile::TempDir,
    seeder: Arc<Session>,
    addr: SocketAddr,
    info_hash: String,
    /// In the torrent's file order.
    files: Vec<SeedFile>,
    /// What the torrent was made from: the file, or the folder of files.
    source: PathBuf,
    /// Further seeders of the same torrent; see `add_seeder`.
    more: std::sync::Mutex<Vec<Arc<Session>>>,
    /// The piece length the torrent was made with.
    piece_length: u32,
    encryption: librqbit::Encryption,
    /// The torrent file, for another client to seed the same content from.
    torrent: Vec<u8>,
}

impl Swarm {
    /// A swarm seeding one generated video file, `film.mkv`, of `len` bytes.
    pub async fn new(len: u64) -> Swarm {
        Swarm::build(&[("film.mkv", len)], true, PIECE_LENGTH).await
    }

    /// As [`Swarm::new`], cut into pieces of `piece_length` bytes: a large
    /// release has pieces of many megabytes.
    #[allow(dead_code)]
    pub async fn with_pieces(len: u64, piece_length: u32) -> Swarm {
        Swarm::build(&[("film.mkv", len)], true, piece_length).await
    }

    /// A swarm seeding one torrent with several generated files (in a folder
    /// named `pack`), for file choice tests.
    pub async fn with_files(files: &[(&str, u64)]) -> Swarm {
        Swarm::build(files, false, PIECE_LENGTH).await
    }

    /// As [`Swarm::new`], by a seeder that treats the encrypted handshake as
    /// `encryption` says: one that requires it, or one that does not speak
    /// it at all.
    #[allow(dead_code)]
    pub async fn speaking(len: u64, encryption: librqbit::Encryption) -> Swarm {
        Swarm::build_speaking(&[("film.mkv", len)], true, PIECE_LENGTH, encryption).await
    }

    async fn build(files: &[(&str, u64)], single: bool, piece_length: u32) -> Swarm {
        Swarm::build_speaking(files, single, piece_length, librqbit::Encryption::default()).await
    }

    async fn build_speaking(
        files: &[(&str, u64)],
        single: bool,
        piece_length: u32,
        encryption: librqbit::Encryption,
    ) -> Swarm {
        let dir = tempfile::tempdir().unwrap();
        let seed_root = dir.path().join("seed");
        let content = if single {
            seed_root.clone()
        } else {
            seed_root.join("pack")
        };
        std::fs::create_dir_all(&content).unwrap();
        for (name, len) in files {
            let path = content.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, generate(seed_of(name), 0..*len)).unwrap();
        }

        let seeder = Session::new_with_opts(
            dir.path().join("seeder-default"),
            SessionOptions {
                dht: None,
                disable_local_service_discovery: true,
                listen: Some(ListenerOptions {
                    mode: ListenerMode::TcpOnly,
                    listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                    enable_upnp_port_forwarding: false,
                    ipv4_only: true,
                    ..Default::default()
                }),
                persistence: None,
                tracker_fetch: None,
                disable_upload: false,
                connect: Some(librqbit::ConnectionOptions {
                    peer_opts: Some(librqbit::PeerConnectionOptions {
                        encryption,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let addr = seeder.listen_addr().expect("the seeder listens");
        assert!(addr.ip().is_loopback() && addr.port() != 0);

        let source = if single {
            content.join(files[0].0)
        } else {
            content.clone()
        };
        let (torrent, handle) = seeder
            .create_and_serve_torrent(
                &source,
                CreateTorrentOptions {
                    piece_length: Some(piece_length),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        handle.wait_until_initialized().await.unwrap();
        assert!(handle.stats().finished, "the seeder holds every piece");

        let ordered = handle
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .map(|fi| {
                        let path = fi.relative_filename.to_string_lossy().into_owned();
                        let name = files
                            .iter()
                            .find(|(name, _)| Path::new(name) == fi.relative_filename)
                            .map(|(name, _)| *name)
                            .unwrap_or_else(|| panic!("unknown file {path}"));
                        SeedFile {
                            path,
                            len: fi.len,
                            seed: seed_of(name),
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap();

        Swarm {
            dir,
            seeder,
            addr,
            info_hash: torrent.info_hash().as_string(),
            files: ordered,
            source,
            more: Default::default(),
            piece_length,
            encryption,
            torrent: torrent.as_bytes().unwrap().to_vec(),
        }
    }

    /// The torrent file's bytes.
    #[allow(dead_code)]
    pub fn torrent(&self) -> &[u8] {
        &self.torrent
    }

    /// Where the seeded content lies on disk: the folder another client is
    /// told to find `film.mkv` in.
    #[allow(dead_code)]
    pub fn content_dir(&self) -> PathBuf {
        self.dir.path().join("seed")
    }

    /// One more seeder of the same torrent, serving the same files, on its
    /// own loopback address.
    pub async fn add_seeder(&self) -> SocketAddr {
        let n = self.more.lock().unwrap().len();
        let seeder = Session::new_with_opts(
            self.dir.path().join(format!("seeder-{n}")),
            SessionOptions {
                dht: None,
                disable_local_service_discovery: true,
                listen: Some(ListenerOptions {
                    mode: ListenerMode::TcpOnly,
                    listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                    enable_upnp_port_forwarding: false,
                    ipv4_only: true,
                    ..Default::default()
                }),
                persistence: None,
                tracker_fetch: None,
                disable_upload: false,
                connect: Some(librqbit::ConnectionOptions {
                    peer_opts: Some(librqbit::PeerConnectionOptions {
                        encryption: self.encryption,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let addr = seeder.listen_addr().expect("the seeder listens");
        let (torrent, handle) = seeder
            .create_and_serve_torrent(
                &self.source,
                CreateTorrentOptions {
                    piece_length: Some(self.piece_length),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        handle.wait_until_initialized().await.unwrap();
        assert!(handle.stats().finished, "the seeder holds every piece");
        assert_eq!(
            torrent.info_hash().as_string(),
            self.info_hash,
            "the same torrent"
        );
        self.more.lock().unwrap().push(seeder);
        addr
    }

    /// The seeder's loopback address.
    pub fn seeder_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The torrent's info hash: 40 lowercase hex characters.
    pub fn info_hash(&self) -> &str {
        &self.info_hash
    }

    /// The torrent's files, in torrent order, as the engine lists them.
    pub fn files(&self) -> Vec<(String, u64)> {
        self.files.iter().map(|f| (f.path.clone(), f.len)).collect()
    }

    /// A transport to this swarm: ready, loopback only.
    pub fn transport(&self) -> Arc<dyn Transport> {
        self.loopback()
    }

    /// The same transport with its counters and readiness reachable.
    pub fn loopback(&self) -> Arc<LoopbackTransport> {
        LoopbackTransport::new(self.addr)
    }

    /// A request for this swarm's torrent: the info hash only, plus the
    /// swarm's tracker URL.
    pub fn request(&self) -> PrepareRequest {
        request_for(&self.info_hash)
    }

    /// A path in this swarm's temporary directory (not created).
    pub fn tmp(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The source bytes of file `file` (torrent order) in `range`.
    pub fn bytes(&self, file: usize, range: Range<u64>) -> Vec<u8> {
        let f = &self.files[file];
        assert!(range.end <= f.len, "range past the end of the file");
        generate(f.seed, range)
    }

    /// The SHA-256 of the first file's whole content.
    pub fn sha256(&self) -> [u8; 32] {
        let f = &self.files[0];
        let mut hasher = Sha256::new();
        let mut at = 0;
        while at < f.len {
            let end = (at + (4 << 20)).min(f.len);
            hasher.update(generate(f.seed, at..end));
            at = end;
        }
        hasher.finalize().into()
    }
}

impl Drop for Swarm {
    fn drop(&mut self) {
        self.seeder.cancellation_token().cancel();
        for seeder in self.more.lock().unwrap().iter() {
            seeder.cancellation_token().cancel();
        }
    }
}

/// The generator seed of a file, from its name.
fn seed_of(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// SplitMix64: a counter-based generator, so any byte can be recomputed alone.
fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The generated bytes of a file with this seed, in `range`.
fn generate(seed: u64, range: Range<u64>) -> Vec<u8> {
    let mut out = Vec::with_capacity((range.end - range.start) as usize);
    let mut block = range.start / 8;
    let mut skip = (range.start % 8) as usize;
    while (out.len() as u64) < range.end - range.start {
        let word = splitmix(seed ^ block.wrapping_mul(0x2545_f491_4f6c_dd1d)).to_le_bytes();
        let want = (range.end - range.start) as usize - out.len();
        let take = (8 - skip).min(want);
        out.extend_from_slice(&word[skip..skip + take]);
        skip = 0;
        block += 1;
    }
    out
}

/// A [`Transport`] for tests: plain TCP to `127.0.0.1` only, and a tracker
/// fetch that names the same peers whatever URL it is given.
pub struct LoopbackTransport {
    /// The peers every tracker answer names (IPv4 only).
    peers: Vec<SocketAddr>,
    ready: AtomicBool,
    progress: AtomicU8,
    /// Connections asked of the connector.
    pub connects: Arc<AtomicUsize>,
    /// Tracker requests asked of the fetch.
    pub fetches: Arc<AtomicUsize>,
    /// Calls to `swap_group`.
    pub swaps: Arc<AtomicUsize>,
    /// The connector refuses every connection until `swap_group` has been
    /// called this many times.
    refuse_until_swaps: usize,
    /// Once the connections have read this many bytes in all, every
    /// connection goes silent: reads and writes never complete, as on a dead
    /// circuit.
    cut_after_bytes: Option<u64>,
    read_bytes: Arc<AtomicU64>,
    /// Each connection reads at most this many bytes a second.
    throttle_bps: Option<u64>,
    /// Every byte read arrives this much later.
    delay: Option<Duration>,
    /// Addresses that never answer: a connection to one neither succeeds nor
    /// fails, as through an exit whose target drops what it is sent.
    unanswering: Arc<Vec<SocketAddr>>,
    /// Peers whose blocks arrive spoilt, and whether every time or only
    /// the first; see [`Spoiling`].
    spoilers: Arc<Vec<(SocketAddr, Spoils)>>,
}

/// `addr` under a loopback address of its own, 127.0.1.`n`: the test
/// transports reach any 127.x.y.z at 127.0.0.1. Strikes and bans go by IP
/// address, so seeders that must be told apart need one each.
pub fn own_ip(addr: SocketAddr, n: u8) -> SocketAddr {
    (Ipv4Addr::new(127, 0, 1, n), addr.port()).into()
}

/// How often a spoiler's blocks arrive spoilt.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Spoils {
    /// The first time each block is sent on a connection.
    Once,
    /// Every time, and the same way: a peer whose file is not the film.
    Always,
}

impl LoopbackTransport {
    /// A ready transport (`(true, 100)`) whose trackers name `seeder`.
    pub fn new(seeder: SocketAddr) -> Arc<LoopbackTransport> {
        LoopbackTransport::build(vec![seeder], 0, None)
    }

    /// A ready transport to `seeder` whose connections each read at most
    /// `bytes_per_s`: a slow but working circuit.
    pub fn throttled(seeder: SocketAddr, bytes_per_s: u64) -> Arc<LoopbackTransport> {
        let mut transport = LoopbackTransport::build(vec![seeder], 0, None);
        Arc::get_mut(&mut transport).unwrap().throttle_bps = Some(bytes_per_s);
        transport
    }

    /// A ready transport whose trackers name `peers`, with every connection
    /// reading at most `bytes_per_s`: a swarm slower than the film plays.
    pub fn naming_throttled(peers: Vec<SocketAddr>, bytes_per_s: u64) -> Arc<LoopbackTransport> {
        let mut transport = LoopbackTransport::build(peers, 0, None);
        Arc::get_mut(&mut transport).unwrap().throttle_bps = Some(bytes_per_s);
        transport
    }

    /// A ready transport to `seeder` whose connections carry `bytes_per_s`
    /// and deliver every byte `delay` late: a circuit with a long way round.
    pub fn slow_and_far(
        seeder: SocketAddr,
        bytes_per_s: u64,
        delay: Duration,
    ) -> Arc<LoopbackTransport> {
        let mut transport = LoopbackTransport::throttled(seeder, bytes_per_s);
        Arc::get_mut(&mut transport).unwrap().delay = Some(delay);
        transport
    }

    /// A ready transport whose trackers name `dead` addresses that never
    /// answer and then `seeder`: most addresses of a real swarm are behind
    /// home routers and cannot be reached.
    pub fn mostly_unanswering(seeder: SocketAddr, dead: u16) -> Arc<LoopbackTransport> {
        let unanswering: Vec<SocketAddr> = (0..dead)
            .map(|n| SocketAddr::from((Ipv4Addr::LOCALHOST, 2000 + n)))
            .filter(|addr| *addr != seeder)
            .collect();
        let mut peers = unanswering.clone();
        peers.push(seeder);
        let mut transport = LoopbackTransport::build(peers, 0, None);
        Arc::get_mut(&mut transport).unwrap().unanswering = Arc::new(unanswering);
        transport
    }

    /// A ready transport whose trackers name `peers` (none, for a torrent
    /// nobody seeds).
    pub fn naming(peers: Vec<SocketAddr>) -> Arc<LoopbackTransport> {
        LoopbackTransport::build(peers, 0, None)
    }

    /// A ready transport whose trackers name `peers`. On every connection to
    /// `spoiler`, each block arrives with a byte changed the first time it
    /// is sent, and as it was sent after that.
    pub fn spoiling(peers: Vec<SocketAddr>, spoiler: SocketAddr) -> Arc<LoopbackTransport> {
        LoopbackTransport::spoiling_how(peers, spoiler, Spoils::Once)
    }

    /// As [`LoopbackTransport::spoiling`], spoiling as `how` says.
    pub fn spoiling_how(
        peers: Vec<SocketAddr>,
        spoiler: SocketAddr,
        how: Spoils,
    ) -> Arc<LoopbackTransport> {
        LoopbackTransport::spoiling_many(peers, vec![spoiler], how)
    }

    /// As [`LoopbackTransport::spoiling_how`] with several spoilers. With
    /// [`Spoils::Always`] they all spoil a block the same way: peers that
    /// agree on the same bad data.
    pub fn spoiling_many(
        peers: Vec<SocketAddr>,
        spoilers: Vec<SocketAddr>,
        how: Spoils,
    ) -> Arc<LoopbackTransport> {
        let mut transport = LoopbackTransport::build(peers, 0, None);
        Arc::get_mut(&mut transport).unwrap().spoilers =
            Arc::new(spoilers.into_iter().map(|s| (s, how)).collect());
        transport
    }

    /// A ready transport to `seeder` that refuses every connection until
    /// `swaps` calls of `swap_group`.
    pub fn refusing_until_swaps(seeder: SocketAddr, swaps: usize) -> Arc<LoopbackTransport> {
        LoopbackTransport::build(vec![seeder], swaps, None)
    }

    /// A ready transport to `seeder` whose connections all go silent once
    /// they have read `bytes` in all.
    pub fn cut_after(seeder: SocketAddr, bytes: u64) -> Arc<LoopbackTransport> {
        LoopbackTransport::build(vec![seeder], 0, Some(bytes))
    }

    fn build(
        peers: Vec<SocketAddr>,
        refuse_until_swaps: usize,
        cut_after_bytes: Option<u64>,
    ) -> Arc<LoopbackTransport> {
        assert!(peers.iter().all(SocketAddr::is_ipv4));
        Arc::new(LoopbackTransport {
            peers,
            ready: AtomicBool::new(true),
            progress: AtomicU8::new(100),
            connects: Arc::default(),
            fetches: Arc::default(),
            swaps: Arc::default(),
            refuse_until_swaps,
            cut_after_bytes,
            read_bytes: Arc::default(),
            throttle_bps: None,
            delay: None,
            unanswering: Arc::default(),
            spoilers: Arc::default(),
        })
    }

    /// Makes an already cuttable transport silent immediately.
    pub fn cut_now(&self) {
        assert!(self.cut_after_bytes.is_some());
        self.read_bytes.store(u64::MAX, Ordering::SeqCst);
    }

    /// What `ready()` answers from now on.
    pub fn set_ready(&self, ready: bool, progress: u8) {
        self.ready.store(ready, Ordering::SeqCst);
        self.progress.store(progress, Ordering::SeqCst);
    }

    /// Whether the connector or the tracker fetch was ever called.
    pub fn was_used(&self) -> bool {
        self.connects.load(Ordering::SeqCst) > 0 || self.fetches.load(Ordering::SeqCst) > 0
    }

    /// Calls to `swap_group` so far.
    pub fn swap_count(&self) -> usize {
        self.swaps.load(Ordering::SeqCst)
    }
}

struct LoopbackConnector {
    connects: Arc<AtomicUsize>,
    swaps: Arc<AtomicUsize>,
    refuse_until_swaps: usize,
    cut_after_bytes: Option<u64>,
    read_bytes: Arc<AtomicU64>,
    throttle_bps: Option<u64>,
    delay: Option<Duration>,
    unanswering: Arc<Vec<SocketAddr>>,
    spoilers: Arc<Vec<(SocketAddr, Spoils)>>,
}

impl PeerConnector for LoopbackConnector {
    fn connect(
        &self,
        addr: SocketAddr,
    ) -> futures::future::BoxFuture<'static, io::Result<BoxPeerStream>> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        let refused = self.swaps.load(Ordering::SeqCst) < self.refuse_until_swaps;
        let cut = self
            .cut_after_bytes
            .map(|limit| (limit, self.read_bytes.clone()));
        let throttle = self.throttle_bps;
        let delay = self.delay;
        let unanswering = self.unanswering.contains(&addr);
        let spoilt = self
            .spoilers
            .iter()
            .find(|(spoiler, _)| *spoiler == addr)
            .copied();
        async move {
            if unanswering {
                return std::future::pending().await;
            }
            // Any 127.x.y.z stands for 127.0.0.1, so that test seeders can
            // have addresses of their own (see `own_ip`).
            if !addr.ip().is_loopback() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the loopback transport only reaches 127.0.0.1",
                ));
            }
            if refused {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "refused until the group is swapped",
                ));
            }
            let real: SocketAddr = (Ipv4Addr::LOCALHOST, addr.port()).into();
            let stream = tokio::net::TcpStream::connect(real).await?;
            if let Some((_, how)) = spoilt {
                return Ok(Box::new(Spoiling::new(stream, how)) as BoxPeerStream);
            }
            if let (Some(bytes_per_s), Some(delay)) = (throttle, delay) {
                return Ok(Box::new(far_away(stream, bytes_per_s, delay)) as BoxPeerStream);
            }
            if let Some(bytes_per_s) = throttle {
                return Ok(Box::new(Throttled {
                    inner: stream,
                    bytes_per_s,
                    began: Instant::now(),
                    read: 0,
                    sleep: None,
                }) as BoxPeerStream);
            }
            Ok(match cut {
                None => Box::new(stream) as BoxPeerStream,
                Some((limit, read)) => Box::new(Cuttable {
                    inner: stream,
                    limit,
                    read,
                }),
            })
        }
        .boxed()
    }
}

/// A connection on which what the far end sends arrives `delay` later, at
/// `bytes_per_s` at most; what is sent to it goes out at once.
fn far_away(
    stream: tokio::net::TcpStream,
    bytes_per_s: u64,
    delay: Duration,
) -> tokio::io::DuplexStream {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (near, far) = tokio::io::duplex(1 << 20);
    let (mut far_read, mut far_write) = tokio::io::split(far);
    let (mut tcp_read, mut tcp_write) = stream.into_split();
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut far_read, &mut tcp_write).await;
    });
    let (late, mut due) = tokio::sync::mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        let began = Instant::now();
        let mut read = 0u64;
        let mut chunk = vec![0u8; 16 << 10];
        while let Ok(n) = tcp_read.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            read += n as u64;
            let earned = Duration::from_secs_f64(read as f64 / bytes_per_s as f64);
            if let Some(wait) = earned.checked_sub(began.elapsed()) {
                tokio::time::sleep(wait).await;
            }
            if late
                .send((Instant::now() + delay, chunk[..n].to_vec()))
                .is_err()
            {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some((at, bytes)) = due.recv().await {
            tokio::time::sleep_until(at.into()).await;
            if far_write.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    near
}

/// A connection that goes silent, both ways, once all connections together
/// have read `limit` bytes.
struct Cuttable {
    inner: tokio::net::TcpStream,
    limit: u64,
    read: Arc<AtomicU64>,
}

impl Cuttable {
    fn is_cut(&self) -> bool {
        self.read.load(Ordering::SeqCst) >= self.limit
    }
}

impl AsyncRead for Cuttable {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.is_cut() {
            // Never woken: a dead circuit.
            return Poll::Pending;
        }
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        let got = (buf.filled().len() - before) as u64;
        let mut current = self.read.load(Ordering::SeqCst);
        while let Err(actual) = self.read.compare_exchange_weak(
            current,
            current.saturating_add(got),
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            current = actual;
        }
        result
    }
}

impl AsyncWrite for Cuttable {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.is_cut() {
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.is_cut() {
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A connection on which every block the far end sends has its first byte
/// changed: a peer that sends bad data, or an exit that tampers with it.
/// With [`Spoils::Once`] only the first time that block comes on this
/// connection, and the same block sent again arrives as it was sent.
struct Spoiling {
    inner: tokio::net::TcpStream,
    how: Spoils,
    /// Bytes of the peer's handshake still to pass.
    handshake: usize,
    /// The start of the message being read: its length, its id and, for a
    /// piece message, the piece index and offset.
    header: Vec<u8>,
    /// Bytes of the current message still to pass.
    body: usize,
    /// The next byte is the first of a block to change.
    spoil_next: bool,
    /// The blocks sent so far, as (piece, offset).
    seen: std::collections::HashSet<(u32, u32)>,
}

impl Spoiling {
    fn new(inner: tokio::net::TcpStream, how: Spoils) -> Spoiling {
        Spoiling {
            inner,
            how,
            // The length byte, the 19-byte protocol name, 8 reserved bytes,
            // the info hash and the peer id.
            handshake: 68,
            header: Vec::new(),
            body: 0,
            spoil_next: false,
            seen: Default::default(),
        }
    }

    /// One byte from the far end, in order.
    fn pass(&mut self, byte: &mut u8) {
        if self.handshake > 0 {
            self.handshake -= 1;
            return;
        }
        if self.body > 0 {
            if std::mem::take(&mut self.spoil_next) {
                *byte ^= 0xff;
            }
            self.body -= 1;
            return;
        }
        self.header.push(*byte);
        let word =
            |at: usize, h: &[u8]| u32::from_be_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]);
        match self.header.len() {
            // A keep-alive is a length of zero and nothing more.
            4 if word(0, &self.header) == 0 => self.header.clear(),
            // Anything but a piece message (id 7) passes as it is.
            5 if self.header[4] != 7 => {
                self.body = word(0, &self.header) as usize - 1;
                self.header.clear();
            }
            13 => {
                let (index, begin) = (word(5, &self.header), word(9, &self.header));
                self.body = word(0, &self.header) as usize - 9;
                let first = self.seen.insert((index, begin));
                self.spoil_next = self.body > 0 && (first || self.how == Spoils::Always);
                self.header.clear();
            }
            _ => {}
        }
    }
}

impl AsyncRead for Spoiling {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = result {
            for byte in &mut buf.filled_mut()[before..] {
                this.pass(byte);
            }
        }
        result
    }
}

impl AsyncWrite for Spoiling {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A connection that reads no faster than `bytes_per_s` (with a 16 KiB
/// allowance), so that bytes trickle in steadily.
struct Throttled {
    inner: tokio::net::TcpStream,
    bytes_per_s: u64,
    began: Instant,
    read: u64,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl AsyncRead for Throttled {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if let Some(sleep) = self.sleep.as_mut() {
                std::task::ready!(sleep.as_mut().poll(cx));
                self.sleep = None;
            }
            let earned = (self.began.elapsed().as_secs_f64() * self.bytes_per_s as f64) as u64;
            let allowed = (earned + (16 << 10)).saturating_sub(self.read);
            if allowed == 0 {
                self.sleep = Some(Box::pin(tokio::time::sleep(Duration::from_millis(10))));
                continue;
            }
            let take = (allowed as usize).min(buf.remaining());
            let mut limited = buf.take(take);
            let result = Pin::new(&mut self.inner).poll_read(cx, &mut limited);
            let got = limited.filled().len();
            // SAFETY: `limited` filled (and so initialised) `got` bytes of
            // `buf`'s unfilled part.
            unsafe { buf.assume_init(got) };
            buf.advance(got);
            self.read += got as u64;
            return result;
        }
    }
}

impl AsyncWrite for Throttled {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl Transport for LoopbackTransport {
    fn connector(&self) -> Arc<dyn PeerConnector> {
        Arc::new(LoopbackConnector {
            connects: self.connects.clone(),
            swaps: self.swaps.clone(),
            refuse_until_swaps: self.refuse_until_swaps,
            cut_after_bytes: self.cut_after_bytes,
            read_bytes: self.read_bytes.clone(),
            throttle_bps: self.throttle_bps,
            delay: self.delay,
            unanswering: self.unanswering.clone(),
            spoilers: self.spoilers.clone(),
        })
    }

    fn tracker_fetch(&self) -> TrackerFetch {
        let fetches = self.fetches.clone();
        let mut compact = Vec::new();
        for peer in &self.peers {
            let SocketAddr::V4(peer) = peer else {
                unreachable!("IPv4 only")
            };
            compact.extend_from_slice(&peer.ip().octets());
            compact.extend_from_slice(&peer.port().to_be_bytes());
        }
        let mut body = format!("d8:intervali1800e5:peers{}:", compact.len()).into_bytes();
        body.extend_from_slice(&compact);
        body.push(b'e');
        let body = bytes::Bytes::from(body);
        Arc::new(move |_url| {
            fetches.fetch_add(1, Ordering::SeqCst);
            let body = body.clone();
            async move { Ok(body) }.boxed()
        })
    }

    fn swap_group(&self) {
        self.swaps.fetch_add(1, Ordering::SeqCst);
    }

    fn ready(&self) -> (bool, u8) {
        (
            self.ready.load(Ordering::SeqCst),
            self.progress.load(Ordering::SeqCst),
        )
    }
}

/// A peer that accepts connections on loopback and never sends a byte.
pub struct SilentPeer {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl SilentPeer {
    pub async fn start() -> SilentPeer {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        let task = tokio::spawn(async move {
            // Held open, never written to.
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                held.push(socket);
            }
        });
        SilentPeer {
            addr,
            accepted,
            task,
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Connections accepted so far.
    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

impl Drop for SilentPeer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A request for a torrent by info hash alone, with the test tracker URL.
pub fn request_for(info_hash: &str) -> PrepareRequest {
    PrepareRequest {
        info_hash: info_hash.into(),
        name: "film".into(),
        season: None,
        episode: None,
        runtime_s: None,
        trackers: vec![TRACKER_URL.into()],
    }
}

/// Polls `engine.status(id)` until `pred` holds, and returns that status.
/// Panics with the last status after `timeout`.
pub async fn wait_for(
    engine: &Engine,
    id: &StreamId,
    pred: impl Fn(&StreamStatus) -> bool,
    timeout: Duration,
) -> StreamStatus {
    let began = Instant::now();
    loop {
        let status = engine.status(id);
        if let Some(status) = &status
            && pred(status)
        {
            return status.clone();
        }
        assert!(
            began.elapsed() < timeout,
            "condition not met after {timeout:?}; last status: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The total length of the regular files under `dir` (0 if it does not exist).
pub fn bytes_under(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                bytes_under(&path)
            } else {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            }
        })
        .sum()
}

/// Whether any regular file exists under `dir`.
pub fn has_files(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            has_files(&path)
        } else {
            true
        }
    })
}

/// Waits until `path` no longer exists; panics after `timeout`.
pub async fn wait_until_gone(path: &Path, timeout: Duration) {
    let began = Instant::now();
    while path.exists() {
        assert!(began.elapsed() < timeout, "still there after {timeout:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Independent circuits with distinct advertised endpoints. The production
/// pool deliberately assigns each peer endpoint to only one tunnel, so eight
/// circuits cannot be exercised by advertising a single seeder address.
pub struct PerTunnelTransport {
    first: Vec<Arc<LoopbackTransport>>,
    healthy: Arc<LoopbackTransport>,
    advertised: Arc<LoopbackTransport>,
    actual: SocketAddr,
    pub created: AtomicUsize,
}
impl PerTunnelTransport {
    pub fn with_silent(seeder: SocketAddr, silent: usize) -> Arc<Self> {
        Arc::new(Self {
            first: (0..8)
                .map(|i| {
                    if i < silent {
                        LoopbackTransport::cut_after(seeder, 0)
                    } else {
                        LoopbackTransport::throttled(seeder, 1 << 20)
                    }
                })
                .collect(),
            healthy: LoopbackTransport::new(seeder),
            // These endpoints are test labels only. RedirectedConnector maps
            // each to the real loopback listener before opening a socket.
            advertised: LoopbackTransport::naming(
                (0..8)
                    .map(|i| SocketAddr::from((Ipv4Addr::LOCALHOST, 50000 + i)))
                    .collect(),
            ),
            actual: seeder,
            created: AtomicUsize::new(0),
        })
    }
    pub fn with_one_weak(seeder: SocketAddr) -> Arc<Self> {
        let mut transport = Self::with_silent(seeder, 0);
        Arc::get_mut(&mut transport).unwrap().first[0] =
            LoopbackTransport::throttled(seeder, 64 << 10);
        transport
    }
    pub fn equally_slow(seeder: SocketAddr) -> Arc<Self> {
        let mut transport = Self::with_silent(seeder, 0);
        Arc::get_mut(&mut transport).unwrap().first = (0..8)
            .map(|_| LoopbackTransport::throttled(seeder, 256 << 10))
            .collect();
        transport
    }
    /// Eight tunnels and sixteen addresses, two to a tunnel. The first
    /// `silent` tunnels connect their peers, which then deliver next to
    /// nothing (a byte a second: never a whole block); the others carry
    /// 1 MiB/s a connection.
    pub fn two_a_tunnel(seeder: SocketAddr, silent: usize) -> Arc<Self> {
        Arc::new(Self {
            first: (0..8)
                .map(|i| {
                    if i < silent {
                        LoopbackTransport::throttled(seeder, 1)
                    } else {
                        LoopbackTransport::throttled(seeder, 1 << 20)
                    }
                })
                .collect(),
            healthy: LoopbackTransport::new(seeder),
            advertised: LoopbackTransport::naming(
                (0..16)
                    .map(|i| SocketAddr::from((Ipv4Addr::LOCALHOST, 50000 + i)))
                    .collect(),
            ),
            actual: seeder,
            created: AtomicUsize::new(0),
        })
    }
    fn redirected(&self, path: &LoopbackTransport) -> Arc<dyn PeerConnector> {
        Arc::new(RedirectedConnector {
            inner: path.connector(),
            actual: self.actual,
        })
    }
}
struct RedirectedConnector {
    inner: Arc<dyn PeerConnector>,
    actual: SocketAddr,
}
impl PeerConnector for RedirectedConnector {
    fn connect(
        &self,
        addr: SocketAddr,
    ) -> futures::future::BoxFuture<'static, io::Result<BoxPeerStream>> {
        if addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) || !(50000..50016).contains(&addr.port()) {
            return async {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "unknown test endpoint",
                ))
            }
            .boxed();
        }
        self.inner.connect(self.actual)
    }
}
impl Transport for PerTunnelTransport {
    fn ready(&self) -> (bool, u8) {
        (true, 100)
    }
    fn connector(&self) -> Arc<dyn PeerConnector> {
        self.redirected(&self.healthy)
    }
    fn tracker_fetch(&self) -> TrackerFetch {
        self.advertised.tracker_fetch()
    }
    fn new_tunnel(&self) -> librqbit::TunnelSpec {
        let index = self.created.fetch_add(1, Ordering::SeqCst);
        let path = self.first.get(index).unwrap_or(&self.healthy);
        librqbit::TunnelSpec {
            peer_id: librqbit::generate_azereus_style(*b"qB", (5, 0, 4, 0)),
            connector: self.redirected(path),
            tracker_fetch: Some(self.tracker_fetch()),
        }
    }
}

/// A cache that keeps what it is given in memory, for tests of cache duty.
#[derive(Clone)]
pub struct RecordingSink(Arc<Recorded>);
struct Recorded {
    /// It asks for every piece of the torrent, or for nothing.
    wants_everything: bool,
    /// How long it takes to store one piece.
    delay: Duration,
    failing: AtomicBool,
    total_pieces: AtomicU64,
    puts: std::sync::Mutex<Vec<(u32, Vec<u8>)>>,
}
impl RecordingSink {
    pub fn new(wants_everything: bool, delay: Duration) -> RecordingSink {
        RecordingSink(Arc::new(Recorded {
            wants_everything,
            delay,
            failing: AtomicBool::new(false),
            total_pieces: AtomicU64::new(0),
            puts: Default::default(),
        }))
    }
    /// From now on every hand-off is refused.
    pub fn fail(&self) {
        self.0.failing.store(true, Ordering::SeqCst);
    }
    /// The pieces it holds, in the order it was given them.
    pub fn pieces(&self) -> Vec<u32> {
        self.0
            .puts
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| *p)
            .collect()
    }
    /// What it was given for this piece.
    pub fn bytes_of(&self, piece: u32) -> Option<Vec<u8>> {
        let puts = self.0.puts.lock().unwrap();
        puts.iter()
            .find(|(p, _)| *p == piece)
            .map(|(_, d)| d.clone())
    }
}
impl rvah_tor::cache_duty::CacheSink for RecordingSink {
    fn started(&self, torrent: &rvah_tor::cache_duty::Torrent) {
        self.0
            .total_pieces
            .store(u64::from(torrent.total_pieces), Ordering::SeqCst);
    }
    // One range: the whole torrent.
    #[allow(clippy::single_range_in_vec_init)]
    fn wanted(&self, _info_hash: [u8; 20]) -> Vec<Range<u32>> {
        if self.0.wants_everything {
            vec![0..self.0.total_pieces.load(Ordering::SeqCst) as u32]
        } else {
            Vec::new()
        }
    }
    fn has(&self, _info_hash: [u8; 20], piece: u32) -> bool {
        self.0.puts.lock().unwrap().iter().any(|(p, _)| *p == piece)
    }
    fn put(
        &self,
        _info_hash: [u8; 20],
        piece: u32,
        data: bytes::Bytes,
    ) -> futures::future::BoxFuture<'static, anyhow::Result<()>> {
        let recorded = self.0.clone();
        async move {
            tokio::time::sleep(recorded.delay).await;
            anyhow::ensure!(
                !recorded.failing.load(Ordering::SeqCst),
                "the test cache refuses"
            );
            recorded.puts.lock().unwrap().push((piece, data.to_vec()));
            Ok(())
        }
        .boxed()
    }
}
