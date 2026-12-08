//! Loopback proxies alter only generated torrent blocks, never real network data.
use crate::{
    AddTorrent, AddTorrentOptions, BoxPeerStream, CreateTorrentOptions, PeerConnector, Session,
    SessionOptions, TunnelSpec, Urgency, UrgentConfig, UrgentStats, create_torrent,
    spawn_utils::BlockingSpawner,
};
use futures::FutureExt;
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Copy)]
enum Alter {
    Healthy,
    StallFirst,
    ThrottleFirst,
    CorruptFirst,
    /// The first tunnel delivers this many blocks, then nothing more.
    StopFirstAfter(usize),
    /// Every peer's own wake-up is fired from another thread, in bursts, for
    /// as long as the download runs.
    WakeStorm,
    /// Every tunnel delivers about 1 MiB/s, so that a peer that is being
    /// fed holds a couple of seconds of requests; the first delivers this
    /// many blocks and then nothing more.
    SlowAndStopFirstAfter(usize),
    /// The first tunnel's peer chokes us and at once serves us again, after
    /// this many blocks, and goes on answering what it had been asked. Only
    /// the first half of the pieces is scheduled; the rest is fetched whole,
    /// as the pinned head and tail of a film are.
    ChokeFlapFirstAfter(usize),
    /// The same flap, with every piece scheduled: all the peer was asked
    /// for are blocks of the schedule.
    ChokeFlapScheduledAfter(usize),
    /// Only the first tunnel's peer delivers anything. After this many
    /// blocks it chokes us, serves us again at once, and, as a peer should,
    /// has dropped everything it had been asked until then.
    OnlyFirstServesAndDropsAtChoke(usize),
}
struct Outcome {
    stats: UrgentStats,
    elapsed: Duration,
    requests: Vec<usize>,
    cancels: usize,
    /// Bytes fetched by each tunnel, in the order they were added.
    tunnel_bytes: Vec<u64>,
    /// The longest time in which nothing more was completed.
    longest_gap: Duration,
    /// The longest time in which nothing more could have been played: no
    /// growth in what is held without a gap from the start.
    longest_wait_in_order: Duration,
    /// How often one peer took a piece that was being fetched whole from
    /// another (the engine's own stealing, outside the schedule).
    steals: u32,
}
struct Proxy {
    seed: SocketAddr,
    index: usize,
    alter: Alter,
    gate: Arc<tokio::sync::Barrier>,
    corrupted: Arc<AtomicBool>,
    requests: Arc<Vec<AtomicUsize>>,
    cancels: Arc<AtomicUsize>,
}
impl PeerConnector for Proxy {
    fn connect(
        &self,
        _: SocketAddr,
    ) -> futures::future::BoxFuture<'static, std::io::Result<BoxPeerStream>> {
        let seed = self.seed;
        let index = self.index;
        let alter = self.alter;
        let gate = self.gate.clone();
        let corrupted = self.corrupted.clone();
        let requests = self.requests.clone();
        let cancels = self.cancels.clone();
        // What the peer has been asked for and has not sent yet, and what
        // of that it dropped at its choke: (piece, offset).
        let owed = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<(u32, u32)>::new()));
        let dropped = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<(u32, u32)>::new()));
        let (owed_out, owed_in) = (owed.clone(), owed);
        async move {
            gate.wait().await;
            let socket = tokio::net::TcpStream::connect(seed).await?;
            let (client, proxy) = tokio::io::duplex(1 << 20);
            tokio::spawn(async move {
                let (mut pr, mut pw) = tokio::io::split(proxy);
                let (mut sr, mut sw) = socket.into_split();
                let outgoing = async move {
                    let mut hs = [0u8; 68];
                    pr.read_exact(&mut hs).await?;
                    sw.write_all(&hs).await?;
                    loop {
                        let len = pr.read_u32().await?;
                        let mut msg = vec![0; len as usize];
                        pr.read_exact(&mut msg).await?;
                        if msg.first() == Some(&6) {
                            requests[index].fetch_add(1, Ordering::SeqCst);
                            if msg.len() >= 9 {
                                let at = |i: usize| u32::from_be_bytes(msg[i..i + 4].try_into().unwrap());
                                owed_out.lock().unwrap().insert((at(1), at(5)));
                            }
                        }
                        if msg.first() == Some(&8) {
                            cancels.fetch_add(1, Ordering::SeqCst);
                        }
                        sw.write_u32(len).await?;
                        sw.write_all(&msg).await?;
                    }
                    #[allow(unreachable_code)]
                    Ok::<_, std::io::Error>(())
                };
                let incoming = async move {
                    let mut hs = [0u8; 68];
                    sr.read_exact(&mut hs).await?;
                    if index > 0 && matches!(alter, Alter::StallFirst) {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    pw.write_all(&hs).await?;
                    let mut delivered = 0usize;
                    loop {
                        let len = sr.read_u32().await?;
                        let mut msg = vec![0; len as usize];
                        sr.read_exact(&mut msg).await?;
                        if msg.first() == Some(&7)
                            && matches!(alter, Alter::SlowAndStopFirstAfter(_))
                        {
                            tokio::time::sleep(Duration::from_micros(15_000)).await;
                        }
                        if let Alter::OnlyFirstServesAndDropsAtChoke(blocks) = alter
                            && msg.first() == Some(&7)
                            && msg.len() >= 9
                        {
                            if index > 0 {
                                continue;
                            }
                            let at = |i: usize| u32::from_be_bytes(msg[i..i + 4].try_into().unwrap());
                            let block = (at(1), at(5));
                            if dropped.lock().unwrap().remove(&block) {
                                continue;
                            }
                            owed_in.lock().unwrap().remove(&block);
                            if delivered == blocks {
                                // Choke, then unchoke; all it still owes is dropped.
                                *dropped.lock().unwrap() = std::mem::take(&mut *owed_in.lock().unwrap());
                                pw.write_u32(len).await?;
                                pw.write_all(&msg).await?;
                                pw.write_all(&[0, 0, 0, 1, 0, 0, 0, 0, 1, 1]).await?;
                                delivered += 1;
                                continue;
                            }
                            delivered += 1;
                        }
                        if msg.first() == Some(&7) && index == 0 {
                            match alter {
                                Alter::StallFirst => continue,
                                Alter::ThrottleFirst => {
                                    tokio::time::sleep(Duration::from_millis(250)).await
                                }
                                Alter::CorruptFirst if !corrupted.swap(true, Ordering::SeqCst) => {
                                    let last = msg.last_mut().unwrap();
                                    *last ^= 1;
                                }
                                Alter::StopFirstAfter(blocks)
                                | Alter::SlowAndStopFirstAfter(blocks) => {
                                    if delivered >= blocks {
                                        continue;
                                    }
                                    delivered += 1;
                                }
                                Alter::ChokeFlapFirstAfter(blocks)
                                | Alter::ChokeFlapScheduledAfter(blocks) => {
                                    if delivered == blocks {
                                        // choke, then unchoke
                                        pw.write_all(&[0, 0, 0, 1, 0, 0, 0, 0, 1, 1]).await?;
                                    }
                                    delivered += 1;
                                }
                                _ => {}
                            }
                        }
                        pw.write_u32(len).await?;
                        pw.write_all(&msg).await?;
                    }
                    #[allow(unreachable_code)]
                    Ok::<_, std::io::Error>(())
                };
                tokio::select! {_=outgoing=>{},_=incoming=>{}}
            });
            Ok(Box::new(client) as BoxPeerStream)
        }
        .boxed()
    }
}

/// Downloads `pieces` pieces of 1 MiB through four tunnels, the first of
/// them altered, with every piece in the near zone.
async fn download(
    alter: Alter,
    urgency: Urgency,
    urgent: bool,
    pieces: u32,
    block_timeout: Duration,
) -> anyhow::Result<Outcome> {
    let source = tempfile::tempdir()?;
    let data: Vec<u8> = (0..pieces as usize * 1024 * 1024)
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(source.path().join("data"), &data)?;
    let torrent = create_torrent(
        source.path(),
        CreateTorrentOptions {
            piece_length: Some(1024 * 1024),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await?;
    let seed = Session::new_with_opts(
        source.path().into(),
        SessionOptions {
            dht: None,
            listen: Some(crate::listen::ListenerOptions {
                listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                ..Default::default()
            }),
            disable_local_service_discovery: true,
            persistence: None,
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
    let gate = Arc::new(tokio::sync::Barrier::new(4));
    let corrupted = Arc::new(AtomicBool::new(false));
    let requests = Arc::new((0..4).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>());
    let cancels = Arc::new(AtomicUsize::new(0));
    let tunnels = (0..4)
        .map(|index| TunnelSpec {
            peer_id: librqbit_core::hash_id::Id20::new([b'A' + index as u8; 20]),
            connector: Arc::new(Proxy {
                seed: seed.listen_addr().unwrap(),
                index,
                alter,
                gate: gate.clone(),
                corrupted: corrupted.clone(),
                requests: requests.clone(),
                cancels: cancels.clone(),
            }),
            tracker_fetch: None,
        })
        .collect();
    let target = tempfile::tempdir()?;
    let client = Session::new_with_opts(
        target.path().into(),
        SessionOptions {
            dht: None,
            listen: None,
            disable_local_service_discovery: true,
            persistence: None,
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
                keep_peers_when_window_complete: true,
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await?;
    handle.set_piece_window(&[0..pieces])?;
    if urgent {
        let scheduled = match alter {
            Alter::ChokeFlapFirstAfter(_) => pieces / 2,
            _ => pieces,
        };
        handle.set_urgent(UrgentConfig {
            pieces: (0..scheduled).collect(),
            near: scheduled as usize,
            pinned: 0,
            spare: 0,
            urgency,
            min_tunnels: 4,
            block_timeout,
        })?;
    }
    let start = Instant::now();
    client.unpause(&handle).await?;
    let limit = match alter {
        Alter::StallFirst => Duration::from_secs(3),
        Alter::WakeStorm => Duration::from_secs(10),
        Alter::SlowAndStopFirstAfter(_) => Duration::from_secs(40),
        _ => Duration::from_secs(20),
    };
    let storm_over = Arc::new(AtomicBool::new(false));
    let storm = matches!(alter, Alter::WakeStorm).then(|| {
        let (live, over) = (handle.live().unwrap(), storm_over.clone());
        std::thread::spawn(move || {
            let mut slots: Vec<Option<Arc<tokio::sync::Notify>>> = vec![None; 4];
            while !over.load(Ordering::Relaxed) {
                for (index, slot) in slots.iter_mut().enumerate() {
                    if slot.is_none() {
                        let addr = (Ipv4Addr::LOCALHOST, index as u16 + 1).into();
                        *slot = live.peer_request_slots(addr);
                    }
                }
                // A burst long enough for a woken peer to be back at the
                // top of its loop while it lasts, then a pause in which the
                // peer's own traffic is served.
                for _ in 0..20_000 {
                    for slot in slots.iter().flatten() {
                        slot.notify_waiters();
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    });
    let watched = handle.clone();
    let gaps = tokio::spawn(async move {
        let (mut longest, mut last, mut seen) = (Duration::ZERO, Instant::now(), 0);
        let (mut longest_in_order, mut last_in_order, mut seen_in_order) =
            (Duration::ZERO, Instant::now(), 0);
        loop {
            let stats = watched.stats();
            if stats.progress_bytes != seen {
                (seen, last) = (stats.progress_bytes, Instant::now());
            }
            longest = longest.max(last.elapsed());
            let in_order = watched.file_contiguous_have_bytes(0).unwrap_or(0);
            if in_order != seen_in_order {
                (seen_in_order, last_in_order) = (in_order, Instant::now());
            }
            longest_in_order = longest_in_order.max(last_in_order.elapsed());
            if stats.finished {
                return (longest, longest_in_order);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let completed = tokio::time::timeout(limit, handle.wait_until_completed()).await;
    storm_over.store(true, Ordering::Relaxed);
    if let Some(storm) = storm {
        storm.join().unwrap();
    }
    completed??;
    let elapsed = start.elapsed();
    let (longest_gap, longest_wait_in_order) = gaps.await?;
    let tunnel_bytes = handle
        .tunnel_stats()
        .iter()
        .map(|t| t.fetched_bytes)
        .collect();
    let mut stream = handle.clone().stream(0).await?;
    let mut read = vec![0; data.len()];
    stream.read_exact(&mut read).await?;
    assert_eq!(read, data);
    // Already-sent copies behind the throttled proxy must arrive and be counted.
    if matches!(alter, Alter::ThrottleFirst) && pieces == 1 {
        // Late copies must still count after the playback window moved on.
        handle.set_urgent(UrgentConfig {
            pieces: Vec::new(),
            near: 0,
            pinned: 0,
            spare: 0,
            urgency,
            min_tunnels: 4,
            block_timeout,
        })?;
        tokio::time::timeout(Duration::from_secs(3), async {
            while handle.urgent_stats().duplicate_bytes == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
    }
    let stats = handle.urgent_stats();
    let steals = handle
        .stats()
        .live
        .map_or(0, |live| live.snapshot.peer_stats.steals);
    let requests = requests.iter().map(|r| r.load(Ordering::SeqCst)).collect();
    let cancels = cancels.load(Ordering::SeqCst);
    if matches!(alter, Alter::CorruptFirst) {
        assert!(corrupted.load(Ordering::SeqCst));
    }
    client.stop().await;
    seed.stop().await;
    Ok(Outcome {
        stats,
        elapsed,
        requests,
        cancels,
        tunnel_bytes,
        longest_gap,
        longest_wait_in_order,
        steals,
    })
}
const HALF_SECOND: Duration = Duration::from_millis(500);
const MIB: u64 = 1 << 20;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit whole-piece baseline; no live network"]
async fn whole_piece_baseline_stalls_past_three_seconds() {
    assert!(
        download(Alter::StallFirst, Urgency::Calm, false, 1, HALF_SECOND)
            .await
            .is_err()
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_piece_finishes_with_a_stalled_tunnel_under_three_seconds() -> anyhow::Result<()> {
    let out = download(Alter::StallFirst, Urgency::Calm, true, 1, HALF_SECOND).await?;
    assert!(out.elapsed < Duration::from_secs(3));
    assert!(out.requests.iter().all(|n| *n > 0));
    assert!(out.stats.timed_out_blocks > 0);
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_races_a_throttled_tunnel_and_counts_late_copies() -> anyhow::Result<()> {
    let out = download(Alter::ThrottleFirst, Urgency::Starving, true, 1, HALF_SECOND).await?;
    assert!(out.stats.duplicate_bytes > 0);
    assert!(out.stats.lost_race_bytes > 0);
    assert!(out.stats.raced_blocks > 0);
    assert!(out.cancels > 0);
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_download_without_throttling_matches_the_source() -> anyhow::Result<()> {
    let out = download(Alter::Healthy, Urgency::Starving, true, 1, HALF_SECOND).await?;
    assert_eq!(out.stats.duplicate_bytes, 0, "healthy tunnels were raced");
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_corrupt_block_is_refetched_and_bytes_match() -> anyhow::Result<()> {
    let out = download(Alter::CorruptFirst, Urgency::Calm, true, 1, HALF_SECOND).await?;
    assert!(out.requests.iter().sum::<usize>() > 64);
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_throttled_tunnel_carries_a_small_share() -> anyhow::Result<()> {
    // One tunnel at 64 KiB/s beside three fast ones, dealt by speed: it is
    // asked for little, so it neither holds the others up nor needs racing.
    let out = download(
        Alter::ThrottleFirst,
        Urgency::Calm,
        true,
        16,
        Duration::from_secs(5),
    )
    .await?;
    // It may hold three seconds of its own speed, and no more.
    assert!(out.elapsed < Duration::from_secs(5), "{:?}", out.elapsed);
    assert!(
        out.tunnel_bytes[0] < 16 * MIB / 10,
        "{:?}",
        out.tunnel_bytes
    );
    assert!(
        out.stats.duplicate_bytes < 16 * MIB / 20,
        "{:?}",
        out.stats
    );
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tunnel_that_stops_mid_stream_does_not_stall_the_rest() -> anyhow::Result<()> {
    // A fast tunnel dies holding everything it had been asked for.
    let out = download(
        Alter::StopFirstAfter(64),
        Urgency::Starving,
        true,
        16,
        Duration::from_secs(5),
    )
    .await?;
    assert!(
        out.longest_gap < Duration::from_secs(2),
        "{:?}",
        out.longest_gap
    );
    assert!(out.stats.raced_blocks > 0);
    Ok(())
}

/// Four healthy tunnels fetch four pieces. With `hold_the_writers`, every
/// write waits behind the engine's limit on blocking sections (as on a slow
/// device while a piece is being hashed) at the moment the first tunnel is
/// removed, as the pool removes a weak one. Returns whether the download
/// finished once the writers were let go.
async fn tunnel_removed_mid_write(hold_the_writers: bool) -> anyhow::Result<bool> {
    let pieces = 4u32;
    let source = tempfile::tempdir()?;
    let data: Vec<u8> = (0..pieces as usize * 1024 * 1024)
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(source.path().join("data"), &data)?;
    let torrent = create_torrent(
        source.path(),
        CreateTorrentOptions {
            piece_length: Some(1024 * 1024),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await?;
    let seed = Session::new_with_opts(
        source.path().into(),
        SessionOptions {
            dht: None,
            listen: Some(crate::listen::ListenerOptions {
                listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                ..Default::default()
            }),
            disable_local_service_discovery: true,
            persistence: None,
            ..Default::default()
        },
    )
    .await?;
    seed.add_torrent(
        AddTorrent::from_bytes(torrent.as_bytes()?),
        Some(AddTorrentOptions {
            overwrite: true,
            ..Default::default()
        }),
    )
    .await?
    .into_handle()
    .unwrap()
    .wait_until_completed()
    .await?;
    let gate = Arc::new(tokio::sync::Barrier::new(4));
    let corrupted = Arc::new(AtomicBool::new(false));
    let requests = Arc::new((0..4).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>());
    let cancels = Arc::new(AtomicUsize::new(0));
    let tunnels = (0..4)
        .map(|index| TunnelSpec {
            peer_id: librqbit_core::hash_id::Id20::new([b'A' + index as u8; 20]),
            connector: Arc::new(Proxy {
                seed: seed.listen_addr().unwrap(),
                index,
                alter: Alter::Healthy,
                gate: gate.clone(),
                corrupted: corrupted.clone(),
                requests: requests.clone(),
                cancels: cancels.clone(),
            }),
            tracker_fetch: None,
        })
        .collect();
    let target = tempfile::tempdir()?;
    let client = Session::new_with_opts(
        target.path().into(),
        SessionOptions {
            dht: None,
            listen: None,
            disable_local_service_discovery: true,
            persistence: None,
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
                keep_peers_when_window_complete: true,
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await?;
    handle.set_piece_window(&[0..pieces])?;
    handle.set_urgent(UrgentConfig {
        pieces: (0..pieces).collect(),
        near: pieces as usize,
        pinned: 0,
        spare: 0,
        urgency: Urgency::Starving,
        min_tunnels: 4,
        block_timeout: Duration::from_secs(5),
    })?;
    let writers = handle.shared().spawner.semaphore();
    let held = if hold_the_writers {
        Some(writers.clone().acquire_many_owned(8).await?)
    } else {
        None
    };
    client.unpause(&handle).await?;
    // Every tunnel has received a block; with the writers held, each of
    // those blocks is waiting to be written.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let stats = handle.tunnel_stats();
            if stats.len() == 4 && stats.iter().all(|t| t.fetched_bytes > 0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    let first = handle.tunnel_stats()[0].id;
    handle.remove_tunnel(first)?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(held);
    let finished = tokio::time::timeout(Duration::from_secs(20), handle.wait_until_completed())
        .await
        .is_ok();
    client.stop().await;
    seed.stop().await;
    Ok(finished)
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_block_counted_as_arrived_is_a_block_that_gets_written() -> anyhow::Result<()> {
    assert!(tunnel_removed_mid_write(false).await?, "the control run");
    // A tunnel removed while its block waited to be written: the block must
    // be asked for again, not counted as held and never written.
    assert!(
        tunnel_removed_mid_write(true).await?,
        "a block was counted as arrived, never written, and never asked for again"
    );
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_can_be_woken_at_any_moment() -> anyhow::Result<()> {
    // Another peer winning a race cancels this one's request and wakes it,
    // from another thread and at any point of its loop: also between the
    // moment it registers for that wake-up and the moment it starts to wait.
    // A peer whose task died there stayed counted as connected, and what it
    // had been asked for stayed asked of it.
    let out = download(
        Alter::WakeStorm,
        Urgency::Calm,
        true,
        4,
        Duration::from_secs(5),
    )
    .await?;
    assert!(out.tunnel_bytes.iter().all(|bytes| *bytes > 0), "{:?}", out.tunnel_bytes);
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tunnel_that_dies_under_load_does_not_hold_up_what_plays_next() -> anyhow::Result<()> {
    // Three tunnels at about 1 MiB/s are kept fed, each with a couple of
    // seconds of requests. The fourth dies three quarters of a second in,
    // holding blocks of every piece then being fetched. What it held must be
    // asked again of the others long before the five seconds after which it
    // would count as lost.
    for urgency in [Urgency::Calm, Urgency::Short] {
        let out = download(
            Alter::SlowAndStopFirstAfter(48),
            urgency,
            true,
            32,
            Duration::from_secs(5),
        )
        .await?;
        println!(
            "{urgency:?}: longest wait in order {:?}, in all {:?}, {:?}",
            out.longest_wait_in_order, out.elapsed, out.stats
        );
        assert!(
            out.longest_wait_in_order < Duration::from_millis(4500),
            "{urgency:?}: {:?}",
            out.longest_wait_in_order
        );
        assert!(out.stats.raced_blocks > 0, "{urgency:?}");
    }
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_schedule_again_is_not_rebuilt_and_only_the_urgency_is_taken() -> anyhow::Result<()> {
    // A player's every read hands the engine its schedule again. While the
    // read position stays inside one piece nothing in it has changed.
    let source = tempfile::tempdir()?;
    std::fs::write(source.path().join("data"), vec![3u8; 4 * 1024 * 1024])?;
    let torrent = create_torrent(
        source.path(),
        CreateTorrentOptions {
            piece_length: Some(1024 * 1024),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await?;
    let target = tempfile::tempdir()?;
    let client = Session::new_with_opts(
        target.path().into(),
        SessionOptions {
            dht: None,
            listen: None,
            disable_local_service_discovery: true,
            persistence: None,
            ..Default::default()
        },
    )
    .await?;
    let handle = client
        .add_torrent(
            AddTorrent::from_bytes(torrent.as_bytes()?),
            Some(AddTorrentOptions {
                paused: true,
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await?;
    client.unpause(&handle).await?;
    #[allow(clippy::single_range_in_vec_init)]
    handle.set_piece_window(&[0..4])?;
    let schedule = |urgency| UrgentConfig {
        pieces: vec![0, 1, 2, 3],
        near: 2,
        pinned: 0,
        spare: 0,
        urgency,
        min_tunnels: 4,
        block_timeout: Duration::from_secs(5),
    };
    handle.set_urgent(schedule(Urgency::Calm))?;
    let built = handle.urgent_stats().rebuilt;
    handle.set_urgent(schedule(Urgency::Calm))?;
    handle.set_urgent(schedule(Urgency::Short))?;
    assert_eq!(handle.urgent_stats().rebuilt, built);
    assert_eq!(handle.urgency(), Urgency::Short);
    // The urgency alone can be handed over too.
    handle.set_urgency(Urgency::Starving);
    assert_eq!(handle.urgency(), Urgency::Starving);
    assert_eq!(handle.urgent_stats().rebuilt, built);
    // A different set of pieces is a new schedule.
    handle.set_urgent(UrgentConfig {
        pieces: vec![1, 2, 3],
        near: 2,
        ..schedule(Urgency::Calm)
    })?;
    assert_eq!(handle.urgent_stats().rebuilt, built + 1);
    assert_eq!(handle.urgency(), Urgency::Calm);

    // The urgency is said from one thread (a timer) while another hands
    // over new schedules (the reader). Saying it must never put back a
    // schedule that has just been replaced.
    let built = handle.urgent_stats().rebuilt;
    let said = {
        let handle = handle.clone();
        std::thread::spawn(move || {
            for round in 0..200_000u32 {
                handle.set_urgency(if round % 2 == 0 {
                    Urgency::Short
                } else {
                    Urgency::Starving
                });
            }
        })
    };
    let rounds = 2_000u64;
    for round in 0..rounds {
        let first = if round % 2 == 0 { 0 } else { 1 };
        handle.set_urgent(UrgentConfig {
            pieces: (first..4).collect(),
            near: 2,
            ..schedule(Urgency::Calm)
        })?;
    }
    said.join().unwrap();
    assert_eq!(handle.urgent_stats().rebuilt, built + rounds);
    client.stop().await;
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_comes_into_the_window_goes_straight_to_the_schedule() -> anyhow::Result<()> {
    // As a player reads, the window and the schedule move forward together,
    // a piece at a time. Between moves the four peers have nothing to do. A
    // piece that was in the window for a moment before it was in the
    // schedule was taken whole by one of them, and those requests were
    // cancelled when the schedule caught up: answers thrown away, through
    // Tor a steady tenth of a slow film.
    let pieces = 192u32;
    let source = tempfile::tempdir()?;
    let data: Vec<u8> = (0..pieces as usize * 65536).map(|i| (i % 251) as u8).collect();
    std::fs::write(source.path().join("data"), &data)?;
    let torrent = create_torrent(
        source.path(),
        CreateTorrentOptions {
            piece_length: Some(65536),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await?;
    let seed = Session::new_with_opts(
        source.path().into(),
        SessionOptions {
            dht: None,
            listen: Some(crate::listen::ListenerOptions {
                listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                ..Default::default()
            }),
            disable_local_service_discovery: true,
            persistence: None,
            ..Default::default()
        },
    )
    .await?;
    seed.add_torrent(
        AddTorrent::from_bytes(torrent.as_bytes()?),
        Some(AddTorrentOptions {
            overwrite: true,
            ..Default::default()
        }),
    )
    .await?
    .into_handle()
    .unwrap()
    .wait_until_completed()
    .await?;
    let gate = Arc::new(tokio::sync::Barrier::new(4));
    let corrupted = Arc::new(AtomicBool::new(false));
    let requests = Arc::new((0..4).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>());
    let cancels = Arc::new(AtomicUsize::new(0));
    let tunnels = (0..4)
        .map(|index| TunnelSpec {
            peer_id: librqbit_core::hash_id::Id20::new([b'A' + index as u8; 20]),
            connector: Arc::new(Proxy {
                seed: seed.listen_addr().unwrap(),
                index,
                alter: Alter::Healthy,
                gate: gate.clone(),
                corrupted: corrupted.clone(),
                requests: requests.clone(),
                cancels: cancels.clone(),
            }),
            tracker_fetch: None,
        })
        .collect();
    let target = tempfile::tempdir()?;
    let client = Session::new_with_opts(
        target.path().into(),
        SessionOptions {
            dht: None,
            listen: None,
            disable_local_service_discovery: true,
            persistence: None,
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
                keep_peers_when_window_complete: true,
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await?;
    client.unpause(&handle).await?;
    for first in 0..pieces {
        let last = (first + 4).min(pieces);
        #[allow(clippy::single_range_in_vec_init)]
        handle.set_piece_window_and_urgent(
            &[first..last],
            UrgentConfig {
                pieces: (first..last).collect(),
                near: 2.min((last - first) as usize),
                pinned: 0,
                spare: 0,
                urgency: Urgency::Calm,
                min_tunnels: 4,
                block_timeout: Duration::from_secs(5),
            },
        )?;
        tokio::time::timeout(Duration::from_secs(10), async {
            while handle.have_pieces_in(first..first + 1).unwrap_or_default().is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await?;
    }
    let stats = handle.urgent_stats();
    assert_eq!(
        (stats.taken_back_requests, stats.cancelled_bytes),
        (0, 0),
        "{stats:?}"
    );
    client.stop().await;
    seed.stop().await;
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_tunnel_is_made_up_for_long_before_the_five_second_timeout() -> anyhow::Result<()> {
    // Five seconds is the companion's block timeout. One of four tunnels
    // takes its share of the only piece and never delivers. Once the others
    // have delivered theirs nothing is outstanding but its blocks, and
    // nothing arrives from anyone: that is the silent tunnel's own silence.
    // Its blocks are late after a second at most and go to the others. (On
    // a clock that ran only while the swarm was heard from, this took ten
    // seconds: the blocks were freed only when the engine gave the peer up.)
    for urgency in [Urgency::Calm, Urgency::Short, Urgency::Starving] {
        let out = download(Alter::StallFirst, urgency, true, 1, Duration::from_secs(5)).await?;
        assert!(out.elapsed < Duration::from_secs(3), "{urgency:?}: {:?}", out.elapsed);
        assert!(out.stats.raced_blocks > 0, "{urgency:?}");
        assert_eq!(out.stats.timed_out_blocks, 0, "{urgency:?}");
    }
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_that_chokes_and_serves_again_has_its_answers_kept() -> anyhow::Result<()> {
    // Not every peer drops what it was asked when it chokes. This one chokes
    // us, serves us again at once, and goes on answering. Its answers are
    // to requests of two kinds: for blocks of the schedule, and for pieces
    // fetched whole (as the pinned tail of a film is). Both are still
    // wanted. Thrown away, the tail of a film was fetched twice at the
    // start of one stream in three.
    //
    // Pieces fetched whole can also be taken from one peer by another (the
    // engine's own stealing), which cancels requests and is not what this
    // is about: a run in which that happened says nothing either way.
    for _ in 0..5 {
        let out = download(
            Alter::ChokeFlapFirstAfter(8),
            Urgency::Calm,
            true,
            16,
            Duration::from_secs(5),
        )
        .await?;
        if out.steals == 0 {
            assert_eq!(out.stats.cancelled_bytes, 0, "{:?}", out.stats);
            return Ok(());
        }
    }
    anyhow::bail!("every run had pieces stolen between peers")
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_a_choke_and_unchoke_a_peer_is_not_asked_twice_for_the_same_blocks() -> anyhow::Result<()> {
    // The peer chokes us, serves us again at once, and goes on answering
    // what it had been asked. Handed the same blocks again the moment it
    // unchoked (they were the first free ones), it sent each of them twice:
    // through Tor a trickle of blocks thrown away whenever a peer did this.
    let out = download(
        Alter::ChokeFlapScheduledAfter(40),
        Urgency::Calm,
        true,
        16,
        Duration::from_secs(5),
    )
    .await?;
    assert_eq!(out.stats.duplicate_bytes, 0, "{:?}", out.stats);
    Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_that_did_drop_its_requests_at_a_choke_is_asked_for_them_again() -> anyhow::Result<()> {
    // The other way round: this peer does what a choking peer should, and
    // drops all it had been asked. It is the only one that delivers. What it
    // dropped stays asked of it for two seconds and is then given up: it
    // must be cancelled at the peer too, or a whole window of requests that
    // will never be answered goes on counting as work it owes, and it is
    // asked for nothing more.
    let out = download(
        Alter::OnlyFirstServesAndDropsAtChoke(60),
        Urgency::Calm,
        true,
        8,
        Duration::from_secs(5),
    )
    .await?;
    assert!(out.elapsed < Duration::from_secs(16), "{:?}", out.elapsed);
    assert_eq!(out.tunnel_bytes[1..].iter().sum::<u64>(), 0, "{:?}", out.tunnel_bytes);
    Ok(())
}
