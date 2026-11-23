//! The engine against a local seeder: no Tor, no internet.

mod support;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use rvah_tor::{DeadReason, Engine, PrepareError, Stage, State, StreamId};

const WAIT: Duration = Duration::from_secs(30);

/// The retry ladder at 2 %: swaps after 0.3, 0.6 and 1.2 s without new
/// bytes, death 2.4 s after the last.
const FAST_LADDER: f64 = 0.02;

/// An info hash nobody seeds.
const UNSEEDED: &str = "0123456789abcdef0123456789abcdef01234567";

#[tokio::test(flavor = "multi_thread")]
async fn bare_hash_becomes_ready_from_a_local_seeder() {
    let swarm = support::Swarm::new(64 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Ready);
    assert_eq!(st.stage, None);
    assert_eq!(st.file_bytes, Some(64 << 20));
    assert_eq!(st.file_name.as_deref(), Some("film.mkv"));
    assert_eq!(st.bitrate_bps, Some(8_000_000));
    assert!(st.buffered_s >= 10.0, "{st:?}");
    assert_eq!(st.needed_s, 10.0);
    assert_eq!(st.peers_found, 1);
    assert_eq!(st.tor_progress, 100);
    assert_eq!(st.cache_cap_bytes, 256 << 20);
    assert!(st.cache_bytes > 0);
    assert_eq!((st.tunnels, st.swaps, st.wasted_bytes), (1, 0, 0));
    assert_eq!(st.dead_reason, None);

    // The buffered start of the file on disk is the seeder's.
    let on_disk = swarm.tmp("cache").join(&id.0).join("film.mkv");
    let mut start = std::fs::read(on_disk).unwrap();
    start.truncate(4 << 20);
    assert_eq!(start, swarm.bytes(0, 0..4 << 20));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_with_no_video_is_dead_no_video() {
    let swarm = support::Swarm::with_files(&[("readme.txt", 3 << 20), ("notes.nfo", 1000)]).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Dead);
    assert_eq!(st.dead_reason, Some(DeadReason::NoVideo));
    assert_eq!(st.stage, None);
    assert_eq!(st.file_name, None);
    assert_eq!(st.cache_cap_bytes, 0);
    assert_eq!(st.swaps, 0);

    // A dead stream leaves nothing behind, and stays readable until stopped.
    support::wait_until_gone(&swarm.tmp("cache").join(&id.0), WAIT).await;
    assert_eq!(engine.status(&id).unwrap().state, State::Dead);
    engine.stop(&id);
    assert_eq!(engine.status(&id), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn picks_the_requested_episode_from_a_pack() {
    let swarm = support::Swarm::with_files(&[
        ("Show.S01E01.mkv", 5 << 20),
        ("Show.S01E02.mkv", 3 << 20),
        ("Show.S01E02.sample.mkv", 1 << 20),
    ])
    .await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    let mut req = swarm.request();
    req.season = Some(1);
    req.episode = Some(2);
    // Five seconds long: shorter than the buffer target, so it is ready once
    // the whole file is held.
    req.runtime_s = Some(5);
    let id = engine.prepare(req).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Ready);
    assert_eq!(st.file_name.as_deref(), Some("Show.S01E02.mkv"));
    assert_eq!(st.file_bytes, Some(3 << 20));
    assert_eq!(st.bitrate_bps, Some((3u64 << 20) * 8 / 5));
    assert!((st.buffered_s - 5.0).abs() < 0.01, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn same_hash_twice_is_one_stream() {
    let swarm = support::Swarm::new(4 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    let first = engine.prepare(swarm.request()).await.unwrap();
    let mut upper = swarm.request();
    upper.info_hash = upper.info_hash.to_ascii_uppercase();
    let second = engine.prepare(upper).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(first.0.len(), 16);
    assert!(
        first
            .0
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert!(!swarm.info_hash().contains(&first.0));
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_hash_is_bad_request() {
    let swarm = support::Swarm::new(1 << 20).await;
    let loopback = swarm.loopback();
    let engine = Engine::new(loopback.clone(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    for hash in [
        "xyz",
        "",
        "0123456789abcdef0123456789abcdef0123456",   // 39
        "0123456789abcdef0123456789abcdef012345678", // 41
        "g123456789abcdef0123456789abcdef01234567",
        "MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U", // base32
    ] {
        let mut req = swarm.request();
        req.info_hash = hash.into();
        match engine.prepare(req).await {
            Err(PrepareError::BadRequest(message)) => {
                assert!(!message.contains(hash) || hash.is_empty())
            }
            other => panic!("{hash:?}: {other:?}"),
        }
    }
    assert!(!loopback.was_used());
}

#[tokio::test(flavor = "multi_thread")]
async fn tor_not_ready_is_tor_down_within_6_seconds() {
    let swarm = support::Swarm::new(1 << 20).await;
    let loopback = swarm.loopback();
    loopback.set_ready(false, 0);
    let engine = Engine::new(loopback.clone(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    let began = Instant::now();
    let result = engine.prepare(swarm.request()).await;
    let took = began.elapsed();
    assert_eq!(result, Err(PrepareError::TorDown));
    assert!(took < Duration::from_secs(6), "{took:?}");
    assert!(
        took >= Duration::from_secs(4),
        "it should wait for Tor first: {took:?}"
    );
    assert_eq!(loopback.connects.load(Ordering::SeqCst), 0);
    assert_eq!(loopback.fetches.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn tor_bootstrapping_is_stage_tor_and_then_proceeds() {
    let swarm = support::Swarm::new(4 << 20).await;
    let loopback = swarm.loopback();
    loopback.set_ready(false, 40);
    let engine = Engine::new(loopback.clone(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = engine.status(&id).unwrap();
    assert_eq!(
        (st.state, st.stage, st.tor_progress),
        (State::Starting, Some(Stage::Tor), 40)
    );
    assert!(!loopback.was_used());

    loopback.set_ready(true, 100);
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_removes_the_stream_and_its_files() {
    let swarm = support::Swarm::new(8 << 20).await;
    let cache = swarm.tmp("cache");
    let engine = Engine::new(swarm.transport(), cache.clone(), None)
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    assert!(support::bytes_under(&cache) > 0);

    engine.stop(&id);
    assert_eq!(engine.status(&id), None);
    let began = Instant::now();
    while support::has_files(&cache) {
        assert!(
            began.elapsed() < WAIT,
            "the stream's files were not deleted"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Stopping again, or an id never seen, does nothing.
    engine.stop(&id);
    engine.stop(&StreamId("0000000000000000".into()));

    // The same hash can be prepared again afterwards.
    let again = engine.prepare(swarm.request()).await.unwrap();
    assert_eq!(again, id);
    support::wait_for(&engine, &again, |s| s.state == State::Ready, WAIT).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_while_metadata_is_pending_cancels_it() {
    let swarm = support::Swarm::new(1 << 20).await;
    let loopback = swarm.loopback();
    let engine = Engine::new(loopback.clone(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    let mut req = swarm.request();
    // A hash nobody seeds: the metadata never arrives.
    req.info_hash = "0123456789abcdef0123456789abcdef01234567".into();
    let id = engine.prepare(req).await.unwrap();
    support::wait_for(&engine, &id, |s| s.stage == Some(Stage::Metadata), WAIT).await;
    engine.stop(&id);
    assert_eq!(engine.status(&id), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn status_of_an_unknown_stream_is_none() {
    let swarm = support::Swarm::new(1 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    assert_eq!(engine.status(&StreamId("0123456789abcdef".into())), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_and_re_prepare_of_one_hash_cannot_cross() {
    let swarm = support::Swarm::new(2 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;

    for round in 0..50 {
        // Stop on one thread while another prepares the same hash.
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let stopper = {
            let (engine, barrier, id) = (engine.clone(), barrier.clone(), id.clone());
            std::thread::spawn(move || {
                barrier.wait();
                engine.stop(&id);
            })
        };
        let preparer = {
            let (engine, request) = (engine.clone(), swarm.request());
            tokio::spawn(async move {
                barrier.wait();
                engine.prepare(request).await.unwrap()
            })
        };
        stopper.join().unwrap();
        let again = preparer.await.unwrap();
        assert_eq!(again, id);
        // A prepare that came first found the old stream, which the stop
        // then removed: prepare once more.
        if engine.status(&id).is_none() {
            engine.prepare(swarm.request()).await.unwrap();
        }
        let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
        assert_eq!(st.state, State::Ready, "round {round}: {st:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_seeder_is_dead_no_metadata_after_three_swaps() {
    let silent = support::SilentPeer::start().await;
    let transport = support::LoopbackTransport::naming(vec![silent.addr()]);
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let engine = Engine::with_ladder_scale(transport.clone(), cache.clone(), None, FAST_LADDER)
        .await
        .unwrap();
    let id = engine
        .prepare(support::request_for(UNSEEDED))
        .await
        .unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state == State::Dead, WAIT).await;
    assert_eq!(st.dead_reason, Some(DeadReason::NoMetadata), "{st:?}");
    assert_eq!(st.swaps, 3);
    assert_eq!(transport.swap_count(), 3);
    // Each attempt reached the peer again on the new group.
    assert!(silent.accepted() >= 4, "{}", silent.accepted());
    support::wait_until_gone(&cache.join(&id.0), WAIT).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_peers_is_dead_no_peers() {
    let transport = support::LoopbackTransport::naming(Vec::new());
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::with_ladder_scale(
        transport.clone(),
        dir.path().join("cache"),
        None,
        FAST_LADDER,
    )
    .await
    .unwrap();
    let id = engine
        .prepare(support::request_for(UNSEEDED))
        .await
        .unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state == State::Dead, WAIT).await;
    assert_eq!(st.dead_reason, Some(DeadReason::NoPeers), "{st:?}");
    assert_eq!((st.swaps, st.peers_found), (3, 0));
    assert_eq!(transport.swap_count(), 3);
    // The tracker was asked again after every swap.
    assert!(transport.fetches.load(Ordering::SeqCst) >= 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_swap_rescues_a_start_on_a_bad_group() {
    let swarm = support::Swarm::new(16 << 20).await;
    let transport = support::LoopbackTransport::refusing_until_swaps(swarm.seeder_addr(), 1);
    // 10 %: the first swap after 1.5 s, the next 1.5 s after it.
    let engine = Engine::with_ladder_scale(transport.clone(), swarm.tmp("cache"), None, 0.1)
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Ready, "{st:?}");
    assert_eq!(st.swaps, 1);
    assert_eq!(transport.swap_count(), 1);
    assert_eq!(st.peers_found, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ready_stream_that_stops_receiving_dies_stalled() {
    let swarm = support::Swarm::new(64 << 20).await;
    // Everything goes silent after 40 MiB: past the 4 MiB the stream needs
    // to be ready, short of the whole file.
    let transport = support::LoopbackTransport::cut_after(swarm.seeder_addr(), 40 << 20);
    let cache = swarm.tmp("cache");
    let engine = Engine::with_ladder_scale(transport.clone(), cache.clone(), None, 0.05)
        .await
        .unwrap();
    let mut req = swarm.request();
    // 64 MiB over 160 s: 10 s of playback is 4 MiB.
    req.runtime_s = Some(160);
    let id = engine.prepare(req).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Ready, "{st:?}");

    let st = support::wait_for(&engine, &id, |s| s.state != State::Ready, WAIT).await;
    assert_eq!(st.state, State::Dead, "{st:?}");
    assert_eq!(st.dead_reason, Some(DeadReason::Stalled));
    assert!(st.swaps >= 3, "{st:?}");
    assert_eq!(transport.swap_count(), st.swaps as usize);
    assert_eq!(st.file_name, None);
    // Its torrent and folder go; the status stays until stop.
    support::wait_until_gone(&cache.join(&id.0), WAIT).await;
    assert!(!support::has_files(&cache));
    assert_eq!(engine.status(&id).unwrap().state, State::Dead);
    engine.stop(&id);
    assert_eq!(engine.status(&id), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_cleanup_is_waited_for_through_a_second_stop() {
    let swarm = support::Swarm::new(2 << 20).await;
    let cache = swarm.tmp("cache");
    let engine = Engine::new(swarm.transport(), cache.clone(), None)
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;

    // The first cleanup takes 2 s. The second stream is stopped before its
    // task has finished waiting for it.
    let slow = Duration::from_secs(2);
    engine.delay_next_cleanup(slow);
    let began = Instant::now();
    engine.stop(&id);
    engine.prepare(swarm.request()).await.unwrap();
    engine.stop(&id);
    engine.prepare(swarm.request()).await.unwrap();

    support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    // Past the first cleanup's end, the last stream still has its torrent
    // and its folder.
    tokio::time::sleep((slow + Duration::from_millis(500)).saturating_sub(began.elapsed())).await;
    let st = engine.status(&id).unwrap();
    assert_eq!(st.state, State::Ready, "{st:?}");
    assert!(support::has_files(&cache.join(&id.0)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_but_working_circuit_is_not_swapped() {
    let swarm = support::Swarm::new(2 << 20).await;
    // 512 KiB/s: each 1 MiB piece takes about 2 s to verify, far past the
    // 0.75 s first rung of this ladder, while bytes keep arriving.
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 512 << 10);
    let engine = Engine::with_ladder_scale(transport.clone(), swarm.tmp("cache"), None, 0.05)
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Ready, "{st:?}");
    assert_eq!(st.swaps, 0);
    assert_eq!(transport.swap_count(), 0);
}
