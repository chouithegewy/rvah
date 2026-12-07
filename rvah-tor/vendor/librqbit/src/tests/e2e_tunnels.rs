//! Generated data, a loopback seed, and explicitly supplied transports only.
use crate::{
    AddTorrent, AddTorrentOptions, BoxPeerStream, ConnectionOptions, CreateTorrentOptions,
    PeerConnector, Session, SessionOptions, TrackerFetch, TunnelSpec, create_torrent,
    spawn_utils::BlockingSpawner,
};
use futures::FutureExt;
use std::{
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};

struct Tagged {
    stream: tokio::net::TcpStream,
    closed: Arc<AtomicUsize>,
    sent: Arc<Mutex<Vec<u8>>>,
}
impl Drop for Tagged {
    fn drop(&mut self) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }
}
impl AsyncRead for Tagged {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl AsyncWrite for Tagged {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let ret = Pin::new(&mut self.stream).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = ret {
            let mut sent = self.sent.lock().unwrap();
            let take = n.min(68usize.saturating_sub(sent.len()));
            sent.extend_from_slice(&buf[..take]);
        }
        ret
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
struct Connector {
    seed: SocketAddr,
    calls: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    sent: Arc<Mutex<Vec<u8>>>,
    gate: Arc<tokio::sync::Barrier>,
}
impl PeerConnector for Connector {
    fn connect(
        &self,
        _: SocketAddr,
    ) -> futures::future::BoxFuture<'static, std::io::Result<BoxPeerStream>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let seed = self.seed;
        let closed = self.closed.clone();
        let sent = self.sent.clone();
        let gate = self.gate.clone();
        async move {
            gate.wait().await;
            Ok(Box::new(Tagged {
                stream: tokio::net::TcpStream::connect(seed).await?,
                closed,
                sent,
            }) as BoxPeerStream)
        }
        .boxed()
    }
}
struct Refuse;
impl PeerConnector for Refuse {
    fn connect(
        &self,
        _: SocketAddr,
    ) -> futures::future::BoxFuture<'static, std::io::Result<BoxPeerStream>> {
        async { Err(std::io::Error::other("unexpected session transport")) }.boxed()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_tunnels_download_announce_and_remove() -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(30), async {
        let seed_dir = tempfile::tempdir()?;
        let data: Vec<u8> = (0..2 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        std::fs::write(seed_dir.path().join("data"), &data)?;
        let torrent = create_torrent(
            seed_dir.path(),
            CreateTorrentOptions {
                piece_length: Some(64 * 1024),
                ..Default::default()
            },
            &BlockingSpawner::new(1),
        )
        .await?;
        let seed = Session::new_with_opts(
            seed_dir.path().into(),
            SessionOptions {
                dht: None,
                persistence: None,
                disable_local_service_discovery: true,
                listen: Some(crate::listen::ListenerOptions {
                    listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await?;
        let seed_handle = seed
            .add_torrent(
                AddTorrent::from_bytes(torrent.as_bytes()?),
                Some(AddTorrentOptions {
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .unwrap();
        seed_handle.wait_until_completed().await?;
        let seed_addr = seed.listen_addr().unwrap();
        let gate = Arc::new(tokio::sync::Barrier::new(4));
        let announces = Arc::new(Mutex::new(Vec::new()));
        let mut tags = Vec::new();
        let mut tunnels = Vec::new();
        for i in 0..4u8 {
            let calls = Arc::new(AtomicUsize::new(0));
            let closed = Arc::new(AtomicUsize::new(0));
            let sent = Arc::new(Mutex::new(Vec::new()));
            let fetch: TrackerFetch = {
                let announces = announces.clone();
                Arc::new(move |url| {
                    announces.lock().unwrap().push((i, url));
                    async { Ok(bytes::Bytes::from_static(b"d8:intervali1800e5:peers0:e")) }.boxed()
                })
            };
            tunnels.push(TunnelSpec {
                peer_id: librqbit_core::hash_id::Id20::new([b'A' + i; 20]),
                connector: Arc::new(Connector {
                    seed: seed_addr,
                    calls: calls.clone(),
                    closed: closed.clone(),
                    sent: sent.clone(),
                    gate: gate.clone(),
                }),
                tracker_fetch: Some(fetch),
            });
            tags.push((calls, closed, sent));
        }
        let out = tempfile::tempdir()?;
        let client = Session::new_with_opts(
            out.path().into(),
            SessionOptions {
                dht: None,
                persistence: None,
                disable_local_service_discovery: true,
                listen: None,
                connect: Some(ConnectionOptions {
                    custom_connector: Some(Arc::new(Refuse)),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await?;
        let handle = client
            .add_torrent(
                AddTorrent::from_bytes(torrent.as_bytes()?),
                Some(AddTorrentOptions {
                    paused: true,
                    tunnels,
                    peers_per_tunnel: Some(1),
                    peer_limit: Some(4),
                    initial_peers: Some((1..=4).map(|p| (Ipv4Addr::LOCALHOST, p).into()).collect()),
                    trackers: Some(vec!["http://tracker.invalid/announce".into()]),
                    keep_peers_when_window_complete: true,
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .unwrap();
        handle.wait_until_initialized().await?;
        handle.set_piece_window(&[0..32])?;
        client.unpause(&handle).await?;
        handle.wait_until_completed().await?;
        let mut stream = handle.clone().stream(0).await?;
        let mut actual = vec![0; data.len()];
        stream.read_exact(&mut actual).await?;
        assert_eq!(actual, data);
        while announces.lock().unwrap().len() < 4 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for (i, (calls, _, sent)) in tags.iter().enumerate() {
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(&sent.lock().unwrap()[48..68], &[b'A' + i as u8; 20]);
        }
        let announced = announces.lock().unwrap();
        for i in 0..4u8 {
            assert!(announced.iter().any(|(tag, url)| {
                *tag == i
                    && url
                        .query_pairs()
                        .any(|(k, v)| k == "peer_id" && v.as_bytes() == [b'A' + i; 20])
            }));
        }
        drop(announced);
        let stats = handle.tunnel_stats();
        assert_eq!(stats.len(), 4);
        assert_eq!(
            stats.iter().map(|s| s.fetched_bytes).sum::<u64>(),
            data.len() as u64
        );
        assert!(stats.iter().all(|s| s.connecting_peers + s.live_peers <= 1));
        let removed = stats[0].id;
        handle.remove_tunnel(removed)?;
        while tags[0].1.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!handle.tunnel_stats().iter().any(|s| s.id == removed));
        let fresh = handle.add_tunnel(TunnelSpec {
            peer_id: librqbit_core::hash_id::Id20::new([b'Z'; 20]),
            connector: Arc::new(Refuse),
            tracker_fetch: Some({
                let announces = announces.clone();
                Arc::new(move |url| {
                    announces.lock().unwrap().push((4, url));
                    async { Ok(bytes::Bytes::from_static(b"d8:intervali1800e5:peers0:e")) }.boxed()
                })
            }),
        })?;
        while !announces.lock().unwrap().iter().any(|(tag, _)| *tag == 4) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(fresh.0 > stats[3].id.0);
        handle.remove_tunnel(fresh)?;
        client.stop().await;
        seed.stop().await;
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    Ok(())
}

/// Connects each address to the seed it stands for, and counts the connects
/// per address.
#[derive(Clone)]
struct Routes {
    to: Arc<std::collections::HashMap<SocketAddr, SocketAddr>>,
    /// Addresses that are connected only after a wait.
    slow: Arc<std::collections::HashMap<SocketAddr, Duration>>,
    calls: Arc<Mutex<std::collections::HashMap<SocketAddr, usize>>>,
}
impl PeerConnector for Routes {
    fn connect(
        &self,
        addr: SocketAddr,
    ) -> futures::future::BoxFuture<'static, std::io::Result<BoxPeerStream>> {
        *self.calls.lock().unwrap().entry(addr).or_default() += 1;
        let seed = self.to.get(&addr).copied();
        let wait = self.slow.get(&addr).copied();
        async move {
            let seed = seed.ok_or_else(|| std::io::Error::other("no such test peer"))?;
            if let Some(wait) = wait {
                tokio::time::sleep(wait).await;
            }
            Ok(Box::new(tokio::net::TcpStream::connect(seed).await?) as BoxPeerStream)
        }
        .boxed()
    }
}

/// Peers with nothing to exchange stay connected through a test: the read
/// timeout (10 s by default) is far longer than the test, since keep-alives
/// come only every 120 s.
fn idle_but_alive() -> crate::PeerConnectionOptions {
    crate::PeerConnectionOptions {
        read_write_timeout: Some(Duration::from_secs(300)),
        ..Default::default()
    }
}

/// What stands behind the second address.
enum Second {
    /// Another seed of the torrent.
    Seed,
    /// Something that accepts the connection, half a second after the seed
    /// is connected, and hangs up without a handshake.
    HangsUp,
}

/// Addresses for one torrent, each with a seed behind it (or, for the last,
/// what `Second` says), and a client with tunnels that try many addresses
/// at once. `start` has two addresses and one tunnel that holds one peer:
/// one answer is turned away.
struct TurnAway {
    client: Arc<Session>,
    seeds: Vec<Arc<Session>>,
    handle: Arc<crate::ManagedTorrent>,
    routes: Routes,
    addrs: Vec<SocketAddr>,
    _dirs: Vec<tempfile::TempDir>,
    _hangs_up: Option<tokio::task::JoinHandle<()>>,
}
impl TurnAway {
    async fn start() -> anyhow::Result<TurnAway> {
        TurnAway::start_with(Second::Seed).await
    }
    async fn start_with(second: Second) -> anyhow::Result<TurnAway> {
        TurnAway::with(2, 1, 1, second).await
    }
    /// `addresses` addresses, and `tunnels` tunnels that hold `room` peers
    /// each.
    async fn with(
        addresses: usize,
        tunnels: u8,
        room: usize,
        second: Second,
    ) -> anyhow::Result<TurnAway> {
        let data: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
        // One folder a seed, and the last for the client.
        let dirs: Vec<tempfile::TempDir> = (0..=addresses)
            .map(|_| tempfile::tempdir())
            .collect::<Result<_, _>>()?;
        for dir in &dirs[..addresses] {
            std::fs::write(dir.path().join("data"), &data)?;
        }
        // One single-file torrent, "data", which both seeds serve from their
        // own copy: a torrent made from a folder is named after the folder.
        let torrent = create_torrent(
            &dirs[0].path().join("data"),
            CreateTorrentOptions {
                piece_length: Some(64 * 1024),
                ..Default::default()
            },
            &BlockingSpawner::new(1),
        )
        .await?;
        let mut seeds = Vec::new();
        let seeding = match second {
            Second::Seed => addresses,
            Second::HangsUp => addresses - 1,
        };
        for dir in &dirs[..seeding] {
            let seed = Session::new_with_opts(
                dir.path().into(),
                SessionOptions {
                    dht: None,
                    persistence: None,
                    disable_local_service_discovery: true,
                    listen: Some(crate::listen::ListenerOptions {
                        listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;
            seed.add_torrent(
                AddTorrent::from_bytes(torrent.as_bytes()?),
                Some(AddTorrentOptions {
                    overwrite: true,
                    peer_opts: Some(idle_but_alive()),
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .unwrap()
            .wait_until_completed()
            .await?;
            seeds.push(seed);
        }
        let addrs: Vec<SocketAddr> = (1..=addresses as u16)
            .map(|port| (Ipv4Addr::LOCALHOST, port).into())
            .collect();
        let mut to: std::collections::HashMap<SocketAddr, SocketAddr> = addrs
            .iter()
            .zip(&seeds)
            .map(|(a, s)| (*a, s.listen_addr().unwrap()))
            .collect();
        let mut slow = std::collections::HashMap::new();
        let mut hangs_up = None;
        if let Second::HangsUp = second {
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let last = addrs[addresses - 1];
            to.insert(last, listener.local_addr()?);
            slow.insert(last, Duration::from_millis(500));
            hangs_up = Some(tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    drop(stream);
                }
            }));
        }
        let routes = Routes {
            to: Arc::new(to),
            slow: Arc::new(slow),
            calls: Default::default(),
        };
        let client = Session::new_with_opts(
            dirs[addresses].path().into(),
            SessionOptions {
                dht: None,
                persistence: None,
                disable_local_service_discovery: true,
                listen: None,
                connect: Some(ConnectionOptions {
                    custom_connector: Some(Arc::new(Refuse)),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await?;
        let handle = client
            .add_torrent(
                AddTorrent::from_bytes(torrent.as_bytes()?),
                Some(AddTorrentOptions {
                    paused: true,
                    tunnels: (0..tunnels)
                        .map(|i| TunnelSpec {
                            peer_id: librqbit_core::hash_id::Id20::new([b'A' + i; 20]),
                            connector: Arc::new(routes.clone()),
                            tracker_fetch: None,
                        })
                        .collect(),
                    peers_per_tunnel: Some(room),
                    attempts_per_tunnel: Some(32),
                    initial_peers: Some(addrs.clone()),
                    keep_peers_when_window_complete: true,
                    peer_opts: Some(idle_but_alive()),
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .unwrap();
        handle.wait_until_initialized().await?;
        // Nothing is fetched: the peers only have to stay.
        handle.set_piece_window(&[])?;
        client.unpause(&handle).await?;
        Ok(TurnAway {
            client,
            seeds,
            handle,
            routes,
            addrs,
            _dirs: dirs,
            _hangs_up: hangs_up,
        })
    }
    fn live(&self) -> u32 {
        self.handle
            .live()
            .map_or(0, |l| l.stats_snapshot().peer_stats.live)
    }
    async fn until(&self, within: Duration, ok: impl Fn(&Self) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        while tokio::time::Instant::now() < deadline {
            if ok(self) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        ok(self)
    }
    async fn stop(self) {
        self.client.stop().await;
        for seed in self.seeds {
            seed.stop().await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_turned_away_is_dialled_again_once_a_place_frees() -> anyhow::Result<()> {
    let t = TurnAway::start().await?;
    assert!(
        t.until(Duration::from_secs(10), |t| t.live() == 1
            && t.handle.peer_policy_stats().answers_turned_away == 1)
            .await,
        "one peer live and one answer turned away"
    );
    t.handle.add_tunnel(TunnelSpec {
        peer_id: librqbit_core::hash_id::Id20::new([b'B'; 20]),
        connector: Arc::new(t.routes.clone()),
        tracker_fetch: None,
    })?;
    assert!(
        t.until(Duration::from_secs(15), |t| t.live() == 2
            && t.handle.peer_policy_stats().answers_dialled_again == 1)
            .await,
        "the address turned away is dialled again and live: {} live, {:?}",
        t.live(),
        t.handle.peer_policy_stats()
    );
    let live = t.handle.live().unwrap();
    for addr in &t.addrs {
        assert_eq!(live.peer_errors(*addr), Some(0), "no error counted for {addr}");
    }
    t.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_is_not_redialled_while_no_place_is_free() -> anyhow::Result<()> {
    let t = TurnAway::start().await?;
    assert!(
        t.until(Duration::from_secs(10), |t| t.live() == 1
            && t.handle.peer_policy_stats().answers_turned_away == 1)
            .await
    );
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(t.handle.peer_policy_stats().answers_dialled_again, 0);
    let calls = t.routes.calls.lock().unwrap().clone();
    assert_eq!(calls.values().sum::<usize>(), 2, "each address dialled once: {calls:?}");
    assert_eq!(t.live(), 1);
    t.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_after_a_turn_away_is_still_an_error() -> anyhow::Result<()> {
    // The second address connects while the tunnel is full, so it is turned
    // away; then it hangs up before any handshake. That is a failure like
    // any other: counted, and not an address known to answer.
    let t = TurnAway::start_with(Second::HangsUp).await?;
    assert!(
        t.until(Duration::from_secs(10), |t| t.live() == 1
            && t.handle.peer_policy_stats().answers_turned_away == 1)
            .await,
        "the seed live and the other answer turned away: {} live, {:?}",
        t.live(),
        t.handle.peer_policy_stats()
    );
    let live = t.handle.live().unwrap();
    let hung_up = t.addrs[1];
    assert!(
        t.until(Duration::from_secs(5), |_| live.peer_errors(hung_up) == Some(1))
            .await,
        "the hang-up is counted as an error: {:?}",
        live.peer_errors(hung_up)
    );
    // A place frees. Were the address known to answer, it would take it
    // after the fixed wait.
    t.handle.add_tunnel(TunnelSpec {
        peer_id: librqbit_core::hash_id::Id20::new([b'B'; 20]),
        connector: Arc::new(t.routes.clone()),
        tracker_fetch: None,
    })?;
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(t.handle.peer_policy_stats().answers_dialled_again, 0);
    assert_eq!(t.live(), 1);
    t.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trimming_lets_go_of_the_slowest_and_keeps_them_waiting() -> anyhow::Result<()> {
    // Three seeds on two tunnels with room for six each.
    let t = TurnAway::with(3, 2, 6, Second::Seed).await?;
    assert!(
        t.until(Duration::from_secs(10), |t| t.live() == 3).await,
        "three peers live: {}",
        t.live()
    );
    // The stream may hold one peer, and a tunnel one.
    t.handle.set_peer_limits(Some(1), Some(1));
    assert_eq!(t.handle.trim_peers(), 2);
    assert!(
        t.until(Duration::from_secs(5), |t| t.live() == 1).await,
        "one peer stays: {}",
        t.live()
    );
    assert_eq!(t.handle.peer_policy_stats().peers_let_go, 2);
    // The two let go are known to answer, and wait: the stream is full.
    tokio::time::sleep(Duration::from_secs(15)).await;
    let stats = t.handle.peer_policy_stats();
    assert_eq!(stats.answers_dialled_again, 0, "{stats:?}");
    assert_eq!(t.live(), 1);
    let live = t.handle.live().unwrap();
    for addr in &t.addrs {
        assert_eq!(live.peer_errors(*addr), Some(0), "no error counted for {addr}");
    }
    // A second place: one of them takes it.
    t.handle.set_peer_limits(Some(1), Some(2));
    assert!(
        t.until(Duration::from_secs(5), |t| t.live() == 2
            && t.handle.peer_policy_stats().answers_dialled_again == 1)
            .await,
        "one of those let go is dialled again: {} live, {:?}",
        t.live(),
        t.handle.peer_policy_stats()
    );
    t.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peers_that_share_a_tunnel_move_to_tunnels_that_carry_none() -> anyhow::Result<()> {
    // Four seeds on two tunnels with room for six each: two on each, as
    // peers come during a start.
    let t = TurnAway::with(4, 2, 6, Second::Seed).await?;
    assert!(t.until(Duration::from_secs(10), |t| t.live() == 4).await);
    // The start is over: one peer a tunnel from now on, four in the stream.
    t.handle.set_peer_limits(Some(1), Some(4));
    assert_eq!(t.handle.trim_peers(), 0, "at its limit nobody is let go");
    // Two fresh tunnels, as when the pool replaces silent ones. The stream
    // holds all the peers it may: they get nobody.
    for i in 0..2u8 {
        t.handle.add_tunnel(TunnelSpec {
            peer_id: librqbit_core::hash_id::Id20::new([b'Q' + i; 20]),
            connector: Arc::new(t.routes.clone()),
            tracker_fetch: None,
        })?;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let carried: Vec<u32> = t.handle.tunnel_stats().iter().map(|s| s.live_peers).collect();
    assert_eq!(carried, [2, 2, 0, 0]);
    // The slower of each pair moves.
    assert_eq!(t.handle.spread_peers(), 2);
    assert!(
        // (Answered: a connection that has only opened is not there yet.)
        t.until(Duration::from_secs(25), |t| t
            .handle
            .tunnel_stats()
            .iter()
            .all(|s| s.answered_peers == 1))
            .await,
        "every tunnel carries one peer: {:?}",
        t.handle
            .tunnel_stats()
            .iter()
            .map(|s| s.live_peers)
            .collect::<Vec<_>>()
    );
    assert_eq!(t.live(), 4);
    assert_eq!(t.handle.peer_policy_stats().peers_moved, 2);
    // Nobody shares a tunnel any more.
    assert_eq!(t.handle.spread_peers(), 0);
    let live = t.handle.live().unwrap();
    for addr in &t.addrs {
        assert_eq!(live.peer_errors(*addr), Some(0), "no error counted for {addr}");
    }
    t.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peers_of_a_tunnel_just_removed_do_not_count_in_the_trim() -> anyhow::Result<()> {
    // Three seeds on two tunnels with room for six: two on one tunnel and
    // one on the other.
    let t = TurnAway::with(3, 2, 6, Second::Seed).await?;
    assert!(t.until(Duration::from_secs(10), |t| t.live() == 3).await);
    let stats = t.handle.tunnel_stats();
    let one = stats
        .iter()
        .find(|s| s.live_peers == 1)
        .map(|s| s.id)
        .expect("two peers on one tunnel and one on the other");
    // As the engine does when a stream becomes ready: the pool removes a
    // tunnel, the limits are set and the trim runs, with nothing in
    // between. The removed tunnel's peer is still live for a moment.
    t.handle.remove_tunnel(one)?;
    t.handle.set_peer_limits(Some(1), Some(2));
    // Two peers on the tunnel that stays, and the stream may hold two:
    // nobody is to go.
    assert_eq!(t.handle.trim_peers(), 0);
    assert!(
        t.until(Duration::from_secs(5), |t| t.live() == 2).await,
        "the two stay: {}",
        t.live()
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(t.live(), 2);
    assert_eq!(t.handle.peer_policy_stats().peers_let_go, 0);
    t.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bad_block_moves_its_sender_and_a_second_circuit_bans_it() -> anyhow::Result<()> {
    // One seed and three tunnels.
    let t = TurnAway::with(1, 3, 6, Second::Seed).await?;
    let seed = t.addrs[0];
    assert!(t.until(Duration::from_secs(10), |t| t.live() == 1).await);
    let live = t.handle.live().expect("the torrent is live");
    let tunnel_of_the_seed = |t: &TurnAway| {
        t.handle
            .tunnel_stats()
            .iter()
            .find(|s| s.live_peers == 1)
            .map(|s| s.id)
    };
    let first = tunnel_of_the_seed(&t).expect("the seed is on a tunnel");

    // A bad block from the seed through its tunnel: the tunnel goes, and
    // the seed comes back through another.
    live.blame(vec![(seed, Some(first))]);
    assert_eq!(t.handle.take_replaced_circuits(), 1);
    assert!(
        t.until(Duration::from_secs(10), |t| {
            tunnel_of_the_seed(t).is_some_and(|now| now != first)
        })
        .await,
        "the seed is dialled again through another tunnel"
    );
    let second = tunnel_of_the_seed(&t).unwrap();
    let stats = t.handle.peer_policy_stats();
    assert_eq!(
        (stats.peers_struck, stats.circuits_replaced, stats.peers_banned),
        (1, 1, 0)
    );

    // Another bad block traced to the tunnel that is already gone (an older
    // copy of a piece, compared later): a strike, and nothing more. The
    // seed was moved for that tunnel's sake already.
    live.blame(vec![(seed, Some(first))]);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(tunnel_of_the_seed(&t), Some(second), "the seed stays");
    assert_eq!(live.peer_errors(seed), Some(0));
    let stats = t.handle.peer_policy_stats();
    assert_eq!(
        (stats.peers_struck, stats.circuits_replaced, stats.peers_banned),
        (2, 1, 0)
    );
    assert_eq!(t.handle.take_replaced_circuits(), 0);

    // A bad block through the second tunnel: its own doing. Banned, and
    // not dialled again although the third tunnel has room.
    live.blame(vec![(seed, Some(second))]);
    let stats = t.handle.peer_policy_stats();
    assert_eq!(
        (stats.peers_struck, stats.circuits_replaced, stats.peers_banned),
        (3, 2, 1)
    );
    assert!(t.until(Duration::from_secs(5), |t| t.live() == 0).await);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(t.live(), 0, "a banned peer is not dialled again");
    assert_eq!(t.handle.tunnel_stats().len(), 1);
    t.stop().await;
    Ok(())
}
