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
    assert_eq!(st.tunnels, rvah_tor::pool::default_pool().start);
    assert_eq!((st.swaps, st.wasted_bytes), (0, 0));
    assert_eq!(st.dead_reason, None);
    // What a debug display reads: the piece size, what came in, and one
    // entry for every circuit, whose bytes are all that came in here.
    assert_eq!(st.piece_bytes, Some(support::PIECE_LENGTH));
    assert!(st.received_bytes >= 10_000_000, "{st:?}");
    assert_eq!(st.circuits.len(), st.tunnels as usize);
    // The two are counted in different places and read a moment apart: while
    // blocks still arrive one can be ahead of the other, so they are
    // compared once they agree, which they must when nothing was swapped.
    support::wait_for(
        &engine,
        &id,
        |s| s.circuits.iter().map(|c| c.received_bytes).sum::<u64>() == s.received_bytes,
        WAIT,
    )
    .await;
    assert!(
        st.circuits
            .iter()
            .any(|c| c.peers == 1 && c.first_byte_s.is_some())
    );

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
    assert_eq!(st.cache_cap_bytes, 256 << 20);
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
async fn a_second_hash_is_refused_as_busy_while_a_stream_runs() {
    let swarm = support::Swarm::new(1 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    let first = engine.prepare(swarm.request()).await.unwrap();
    let mut other = swarm.request();
    other.info_hash = "0123456789abcdef0123456789abcdef01234567".into();
    // Not a fault of what was asked: the same request is taken once the
    // first stream has been stopped.
    match engine.prepare(other.clone()).await {
        Err(PrepareError::Busy(message)) => assert!(message.contains("one stream"), "{message}"),
        other => panic!("{other:?}"),
    }
    engine.stop(&first);
    let second = engine.prepare(other).await.unwrap();
    assert_ne!(first, second);
    engine.stop(&second);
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

    // A full read-ahead intentionally pauses downloads. Require an uncached
    // position after cutting the transport before expecting a stall death.
    transport.cut_now();
    let mut reader = engine.open(&id, 32 << 20).await.unwrap();
    let read = tokio::spawn(async move { reader.read(&mut [0u8; 4096]).await });
    let st = support::wait_for(&engine, &id, |s| s.state == State::Dead, WAIT).await;
    assert!(read.await.unwrap().is_err());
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

#[tokio::test(flavor = "multi_thread")]
async fn reads_and_seeks_match_source_and_cancel_the_old_reader() {
    let swarm = support::Swarm::new(64 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.file_bytes.is_some(), WAIT).await;
    let mut first = engine.open(&id, 0).await.unwrap();
    assert_eq!(first.len(), 64 << 20);
    let mut data = vec![0; 1 << 20];
    let n = first.read(&mut data).await.unwrap();
    assert_eq!(&data[..n], swarm.bytes(0, 0..n as u64));
    let mut second = engine.open(&id, 60 << 20).await.unwrap();
    assert!(first.read(&mut data).await.is_err());
    let n = second.read(&mut data).await.unwrap();
    assert_eq!(&data[..n], swarm.bytes(0, 60 << 20..(60 << 20) + n as u64));
    engine.clear_cache().await;
    assert!(engine.list().is_empty());
    assert!(second.read(&mut data).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_film_in_big_pieces_plays_through_a_cache_too_small_to_pin_its_ends() {
    // 16 MiB pieces and 59 MiB of cache: a large release on a device short
    // of storage. With the first and the last piece held there was no room
    // for a third, nothing was fetched where the film was read, and the
    // reader stopped at the end of the first piece.
    const PIECE: u64 = 16 << 20;
    let len = 8 * PIECE + 12_345;
    let swarm = support::Swarm::with_pieces(len, PIECE as u32).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(59 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.file_bytes.is_some(), WAIT).await;
    let mut data = vec![0; 1 << 20];
    // A read that is given what it asked for in good time.
    macro_rules! read {
        ($reader:expr, $at:expr) => {{
            let n = tokio::time::timeout(Duration::from_secs(20), $reader.read(&mut data))
                .await
                .unwrap_or_else(|_| panic!("nothing was fetched at {} MiB", $at >> 20))
                .unwrap();
            assert!(n > 0);
            assert_eq!(
                &data[..n],
                swarm.bytes(0, $at..$at + n as u64),
                "at {}",
                $at
            );
            n as u64
        }};
    }
    // As a player opens a file: its head, the index at its end, and back.
    let mut head = engine.open(&id, 0).await.unwrap();
    read!(head, 0u64);
    let mut tail = engine.open(&id, len - 4096).await.unwrap();
    read!(tail, len - 4096);
    // Then the film from its start, through five pieces.
    let mut film = engine.open(&id, 0).await.unwrap();
    let mut at = 0u64;
    while at < 5 * PIECE {
        at += read!(film, at);
    }
    // And a seek to the middle of the seventh.
    let mut seek = engine.open(&id, 6 * PIECE + 77).await.unwrap();
    read!(seek, 6 * PIECE + 77);
    let status = engine.status(&id).unwrap();
    assert!(status.low_storage);
    assert!(
        status.cache_bytes <= status.cache_cap_bytes,
        "{} of {}",
        status.cache_bytes,
        status.cache_cap_bytes
    );
}

/// A film of nine 16 MiB pieces whose last 4 MiB lie in its last piece
/// alone, so that its pinned tail is one piece, as it is in most files.
const BIG_PIECE: u64 = 16 << 20;
const BIG_FILM: u64 = 8 * BIG_PIECE + (5 << 20);

/// Reads once at `at` and checks what came against the source. A read that
/// is not answered in twenty seconds waits for a piece nobody fetches.
async fn read_at(swarm: &support::Swarm, reader: &mut rvah_tor::Reader, at: u64) -> u64 {
    let mut data = vec![0; 1 << 20];
    let n = tokio::time::timeout(Duration::from_secs(20), reader.read(&mut data))
        .await
        .unwrap_or_else(|_| panic!("nothing was fetched at {} MiB", at >> 20))
        .unwrap_or_else(|error| panic!("the read at {} MiB failed: {error}", at >> 20));
    assert!(n > 0);
    assert_eq!(&data[..n], swarm.bytes(0, at..at + n as u64), "at {at}");
    n as u64
}

async fn big_film(budget_mib: u64) -> (support::Swarm, std::sync::Arc<Engine>, StreamId) {
    let swarm = support::Swarm::with_pieces(BIG_FILM, BIG_PIECE as u32).await;
    let engine = Engine::new(
        swarm.transport(),
        swarm.tmp("cache"),
        Some(budget_mib << 20),
    )
    .await
    .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.file_bytes.is_some(), WAIT).await;
    (swarm, engine, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_tail_is_looked_at_and_let_go_on_a_budget_of_a_few_pieces() {
    // 64 MiB hold the two pieces at the start and the tail; further in, the
    // head and the tail no longer fit beside the two that are read.
    let (swarm, engine, id) = big_film(64).await;
    let mut head = engine.open(&id, 0).await.unwrap();
    read_at(&swarm, &mut head, 0).await;
    // The index: a look into the tail, which is held.
    let mut tail = engine.open(&id, BIG_FILM - 4096).await.unwrap();
    read_at(&swarm, &mut tail, BIG_FILM - 4096).await;
    // The film, from the start through three pieces: the tail is let go.
    let mut film = engine.open(&id, 0).await.unwrap();
    let mut at = 0;
    while at < 3 * BIG_PIECE + 1000 {
        at += read_at(&swarm, &mut film, at).await;
    }
    // The index again from the middle of the film, and back.
    let mut tail = engine.open(&id, BIG_FILM - 4096).await.unwrap();
    read_at(&swarm, &mut tail, BIG_FILM - 4096).await;
    let mut film = engine.open(&id, at).await.unwrap();
    read_at(&swarm, &mut film, at).await;
    let status = engine.status(&id).unwrap();
    assert_ne!(status.state, State::Dead, "{:?}", status.dead_reason);
    assert!(status.cache_bytes <= status.cache_cap_bytes);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_seek_one_piece_back_does_not_end_a_stream_on_a_small_cache() {
    // The engine holds the piece a reader is on and the one after it. A
    // reader that goes back one piece finds that next piece held: a plan
    // without room for it could not be applied, and the stream was dead.
    let (swarm, engine, id) = big_film(59).await;
    let mut film = engine.open(&id, 0).await.unwrap();
    let mut at = 0;
    while at < BIG_PIECE + 1000 {
        at += read_at(&swarm, &mut film, at).await;
    }
    // Back to the start, from the second piece.
    let mut back = engine.open(&id, 0).await.unwrap();
    read_at(&swarm, &mut back, 0).await;
    // On through four pieces, and one piece back from the middle of the film.
    let mut film = engine.open(&id, at).await.unwrap();
    while at < 4 * BIG_PIECE + 1000 {
        at += read_at(&swarm, &mut film, at).await;
    }
    let mut back = engine.open(&id, 3 * BIG_PIECE + 5).await.unwrap();
    read_at(&swarm, &mut back, 3 * BIG_PIECE + 5).await;
    let status = engine.status(&id).unwrap();
    assert_ne!(status.state, State::Dead, "{:?}", status.dead_reason);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_into_a_tail_the_budget_no_longer_holds_moves_the_stream_there() {
    // The budget follows what storage is free, and falls while a film
    // plays. A look into the tail then finds it outside the new plan.
    let (swarm, engine, id) = big_film(96).await;
    let mut film = engine.open(&id, 0).await.unwrap();
    let mut at = 0;
    while at < 3 * BIG_PIECE + 1000 {
        at += read_at(&swarm, &mut film, at).await;
    }
    engine.set_budget(Some(70 << 20));
    let mut tail = engine.open(&id, BIG_FILM - 4096).await.unwrap();
    read_at(&swarm, &mut tail, BIG_FILM - 4096).await;
    let mut film = engine.open(&id, at).await.unwrap();
    read_at(&swarm, &mut film, at).await;
    let status = engine.status(&id).unwrap();
    assert_ne!(status.state, State::Dead, "{:?}", status.dead_reason);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_budget_under_32_mib_is_refused() {
    let swarm = support::Swarm::new(1 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(31 << 20))
        .await
        .unwrap();
    assert_eq!(
        engine.prepare(swarm.request()).await.unwrap_err(),
        PrepareError::LowStorage
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cache_stays_capped_through_512_mib_and_refetches_a_deleted_seek() {
    use sha2::{Digest, Sha256};
    let swarm = support::Swarm::new(512 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.file_bytes.is_some(), WAIT).await;
    let mut reader = engine.open(&id, 0).await.unwrap();
    let monitoring = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let sample_engine = engine.clone();
    let sample_id = id.clone();
    let sample_flag = monitoring.clone();
    let cache_path = swarm.tmp("cache");
    let sampler = tokio::spawn(async move {
        let mut max_disk = 0;
        let mut samples = 0;
        while sample_flag.load(Ordering::SeqCst) {
            let status = sample_engine.status(&sample_id).unwrap();
            assert!(status.cache_bytes <= 64 << 20, "{status:?}");
            let output = std::process::Command::new("du")
                .arg("-s")
                .arg("-B1")
                .arg(&cache_path)
                .output()
                .unwrap();
            assert!(output.status.success());
            let output = String::from_utf8(output.stdout).unwrap();
            let bytes = output
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()
                .unwrap();
            max_disk = max_disk.max(bytes);
            assert!(bytes <= (64 + 2) << 20, "physical allocation {bytes}");
            samples += 1;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        (max_disk, samples)
    });
    let mut buf = vec![0; 1 << 20];
    let mut pos = 0;
    let mut actual = Sha256::new();
    let mut expected = Sha256::new();
    while pos < 512 << 20 {
        let n = tokio::time::timeout(WAIT, reader.read(&mut buf))
            .await
            .expect("read made progress")
            .unwrap();
        assert!(n > 0);
        actual.update(&buf[..n]);
        expected.update(swarm.bytes(0, pos..pos + n as u64));
        pos += n as u64;
        let st = engine.status(&id).unwrap();
        assert!(st.cache_bytes <= st.cache_cap_bytes, "{st:?}");
    }
    monitoring.store(false, Ordering::SeqCst);
    let (_max_disk, samples) = sampler.await.unwrap();
    assert!(samples > 1);
    assert_eq!(actual.finalize(), expected.finalize());
    assert_eq!(reader.read(&mut buf).await.unwrap(), 0);
    let path = swarm.tmp("cache").join(&id.0).join("film.mkv");
    use std::io::{Read, Seek};
    let mut file = std::fs::File::open(path).unwrap();
    file.seek(std::io::SeekFrom::Start(10 << 20)).unwrap();
    let mut hole = [1; 4096];
    file.read_exact(&mut hole).unwrap();
    assert!(
        hole.iter().all(|b| *b == 0),
        "old data really was reclaimed"
    );
    let mut reader = engine.open(&id, 10 << 20).await.unwrap();
    let n = reader.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], swarm.bytes(0, 10 << 20..(10 << 20) + n as u64));
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cache_a_little_under_the_most_is_not_called_low_storage() {
    // The most is 256 MiB, a fifth of 1.28 GB free. A device with a little
    // less free has a cache of 240 MiB, which cuts nothing short: it was
    // marked "low storage" on every film all the same.
    let swarm = support::Swarm::new(64 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(200 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    assert_eq!(st.cache_cap_bytes, 200 << 20);
    assert!(!st.low_storage, "{st:?}");
    assert_eq!(st.warning, None);
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shrinking_a_budget_sets_the_exact_warning_and_keeps_reading() {
    let swarm = support::Swarm::new(128 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(128 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    let mut reader = engine.open(&id, 50 << 20).await.unwrap();
    let mut buf = vec![0; 1 << 20];
    let n = reader.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], swarm.bytes(0, 50 << 20..(50 << 20) + n as u64));
    engine.set_budget(Some(48 << 20));
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.cache_cap_bytes == 48 << 20 && s.cache_bytes <= 48 << 20 && s.low_storage,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(
        st.warning.as_deref(),
        Some(rvah_tor::api::LOW_STORAGE_WARNING)
    );
    let n2 = reader.read(&mut buf).await.unwrap();
    assert_eq!(
        &buf[..n2],
        swarm.bytes(0, (50 << 20) + n as u64..(50 << 20) + n as u64 + n2 as u64)
    );
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_wakes_a_read_waiting_on_a_missing_piece() {
    let swarm = support::Swarm::new(128 << 20).await;
    let transport = support::LoopbackTransport::cut_after(swarm.seeder_addr(), 20 << 20);
    let engine = Engine::new(transport.clone(), swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    transport.cut_now();
    let mut reader = engine.open(&id, 60 << 20).await.unwrap();
    let read = tokio::spawn(async move { reader.read(&mut [0; 4096]).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    if read.is_finished() {
        panic!("expected blocked read: {:?}", read.await);
    }
    engine.stop(&id);
    let result = tokio::time::timeout(Duration::from_secs(2), read)
        .await
        .expect("stop woke the pending read")
        .unwrap();
    assert!(result.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_read_ahead_keeps_its_tunnels_and_stays_ready() {
    // (The ladder runs at a twentieth of its times here: the minute after
    // which a full stream used to close all but four tunnels is three
    // seconds.)
    let swarm = support::Swarm::new(64 << 20).await;
    let engine = Engine::with_ladder_scale(swarm.transport(), swarm.tmp("cache"), None, 0.05)
        .await
        .unwrap();
    engine.set_pool(Some(8));
    let mut req = swarm.request();
    req.runtime_s = Some(160);
    let id = engine.prepare(req).await.unwrap();
    support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready,
        Duration::from_secs(15),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let st = engine.status(&id).unwrap();
    assert_eq!(st.state, State::Ready);
    assert_eq!(st.tunnels, 8, "{st:?}");
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn peers_with_nothing_to_ask_for_do_not_keep_searching_for_a_piece_to_take_whole() {
    // Seen on a TV, 2026-12-07: a film that held its read-ahead, a hundred
    // peers with nothing to ask for. Each woke up to ten times a second and
    // searched, under the engine's state lock held for writing, for a piece
    // to take whole. With a schedule in force there is none: everything in
    // the window is asked for through the schedule. A thousand write locks
    // a second, and the player's own reads waited behind them.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::PerTunnelTransport::with_silent(swarm.seeder_addr(), 0);
    let engine = Engine::new(transport, swarm.tmp("cache"), None)
        .await
        .unwrap();
    engine.set_pool(Some(8));
    let mut req = swarm.request();
    req.runtime_s = Some(160);
    let id = engine.prepare(req).await.unwrap();
    // The read-ahead is held and nobody reads.
    support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready && s.peers_live == 8 && s.buffered_s >= 25.0,
        Duration::from_secs(30),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let before = engine.status(&id).unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let after = engine.status(&id).unwrap();
    assert_eq!(after.peers_live, 8, "{after:?}");
    assert_eq!(after.unscheduled_requests, 0, "{after:?}");
    let searches = after.whole_piece_searches - before.whole_piece_searches;
    // At most one a second for each of the eight peers, and some to spare;
    // and they are still made (and counted), for whatever a window may
    // hold outside its schedule.
    assert!(
        (8..=8 * 4 + 16).contains(&searches),
        "{searches} searches in four seconds"
    );
    engine.clear_cache().await;
}

/// Reads four MiB of a held film 64 KiB at a time, as fast as they come:
/// how many reads that took, how often the window was recomputed for them,
/// how long it took and how many seconds of film it was.
async fn recomputations(runtime_s: Option<u32>) -> (u64, u64, Duration, u64) {
    let swarm = support::Swarm::new(64 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), None)
        .await
        .unwrap();
    let mut req = swarm.request();
    req.runtime_s = runtime_s;
    let id = engine.prepare(req).await.unwrap();
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready && s.buffered_s >= 8.0,
        Duration::from_secs(30),
    )
    .await;
    let second = st.bitrate_bps.unwrap() / 8;
    let mut reader = engine.open(&id, 0).await.unwrap();
    let before = engine.status(&id).unwrap().window_refreshes;
    let began = std::time::Instant::now();
    let mut buf = vec![0; 64 << 10];
    let mut read = 0usize;
    let mut reads = 0u64;
    while read < 4 << 20 {
        let n = reader.read(&mut buf).await.unwrap();
        assert!(n > 0);
        assert_eq!(&buf[..n], swarm.bytes(0, read as u64..(read + n) as u64));
        read += n;
        reads += 1;
    }
    let took = began.elapsed();
    let refreshes = engine.status(&id).unwrap().window_refreshes - before;
    engine.clear_cache().await;
    (reads, refreshes, took, read as u64 / second)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_window_is_not_recomputed_for_every_read() {
    // A player reads a film in small pieces: 64 KiB here, some hundred
    // times a second. The window was recomputed before each of them, 8 to
    // 11 ms a time on a TV: that alone held the reads under 6 MiB/s.
    let (reads, refreshes, took, film_s) = recomputations(Some(160)).await;
    assert!(reads >= 64, "{reads} reads");
    assert_eq!(film_s, 10);
    // Ten seconds of film were read, in a fraction of a second. The window
    // follows the reader a second of film at a time: a reader that races
    // ahead and then waits must find the piece it waits for among the next
    // ten seconds the schedule puts first. (Recomputed by the clock alone
    // it was left where the reader had been a tenth of a second before,
    // many seconds of film back.)
    assert!(
        refreshes + 2 >= film_s,
        "{refreshes} recomputations for {film_s} s of film read in {took:?}"
    );
    // And not for every read: one for each second of film, one for every
    // tenth of a second the reading took, and one to spare.
    let most = film_s + took.as_millis() as u64 / 100 + 2;
    assert!(
        refreshes <= most,
        "{refreshes} recomputations for {reads} reads in {took:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nor_is_it_for_a_film_whose_runtime_is_not_known() {
    // Its rate is assumed (8 Mbit/s) until the reading has been measured,
    // which takes half a minute of steady reading: a second of film is a
    // MiB meanwhile, not "unknown, so every read".
    let (reads, refreshes, took, film_s) = recomputations(None).await;
    assert!(reads >= 64, "{reads} reads");
    assert_eq!(film_s, 4);
    let most = film_s + took.as_millis() as u64 / 100 + 2;
    assert!(
        refreshes <= most,
        "{refreshes} recomputations for {reads} reads in {took:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_that_takes_a_whole_piece_at_once_and_reads_on_is_answered() {
    // Pieces of 16 MiB, one peer at 2 MiB/s, no runtime. The player takes
    // the first piece in one read and reads on at once. With the window
    // recomputed by the clock alone, that second read came less than a
    // tenth of a second after the last recomputation: the window stayed
    // where the reader had been, the stream went starving with the piece
    // it waited for outside the schedule's next ten seconds, and a
    // starving stream asks for nothing else. The read was not answered in
    // a minute. (Found by the review of that change.)
    const PIECE: u64 = 16 << 20;
    let swarm = support::Swarm::with_pieces(8 * PIECE + 12_345, PIECE as u32).await;
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 2 << 20);
    let engine = Engine::new(transport, swarm.tmp("cache"), None)
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.file_bytes.is_some() && s.bitrate_bps.is_some(),
        Duration::from_secs(30),
    )
    .await;
    let piece_s = PIECE as f32 / (st.bitrate_bps.unwrap() as f32 / 8.0);
    support::wait_for(
        &engine,
        &id,
        |s| s.buffered_s >= piece_s * 0.99,
        Duration::from_secs(90),
    )
    .await;
    let mut film = engine.open(&id, 0).await.unwrap();
    let mut data = vec![0u8; PIECE as usize];
    assert_eq!(film.read(&mut data).await.unwrap() as u64, PIECE);
    assert_eq!(&data[..], swarm.bytes(0, 0..PIECE));
    let next = tokio::time::timeout(Duration::from_secs(40), film.read(&mut data))
        .await
        .expect("the read after the first piece is answered")
        .unwrap();
    assert!(next > 0);
    assert_eq!(&data[..next], swarm.bytes(0, PIECE..PIECE + next as u64));
    drop(film);
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn three_silent_tunnels_are_replaced_while_the_other_five_deliver() {
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::PerTunnelTransport::with_silent(swarm.seeder_addr(), 3);
    let engine =
        Engine::with_ladder_scale(transport.clone(), swarm.tmp("cache"), Some(64 << 20), 0.2)
            .await
            .unwrap();
    engine.set_pool(Some(8));
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready && s.tunnels_ejected >= 3,
        WAIT,
    )
    .await;
    assert_eq!(st.state, State::Ready);
    assert_eq!(st.tunnels_ejected, 3);
    assert_eq!(st.tunnels, 8);
    assert_eq!(transport.created.load(Ordering::SeqCst), 11);
    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut buf = vec![0; 64 << 10];
    let count = reader.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..count], swarm.bytes(0, 0..count as u64));
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_pool_of_four_is_respected() {
    let swarm = support::Swarm::new(32 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    engine.set_pool(Some(4));
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    assert_eq!(st.tunnels, 4);
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pool_that_grew_goes_back_to_its_start_once_the_film_is_calm() {
    // As the test below: four tunnels grow to eight for a film that is
    // short. Then the whole film is held and nothing is short any more: a
    // minute later (half of one here) the pool is back at four tunnels with
    // a peer each, and the stream plays on.
    let swarm = support::Swarm::new(256 << 20).await;
    let transport = support::PerTunnelTransport::with_silent(swarm.seeder_addr(), 0);
    let engine =
        Engine::with_ladder_scale(transport.clone(), swarm.tmp("cache"), Some(256 << 20), 0.5)
            .await
            .unwrap();
    engine.set_pool(Some(4));
    engine.set_pool_max(Some(8));
    let mut request = swarm.request();
    request.runtime_s = Some(16);
    let id = engine.prepare(request).await.unwrap();
    support::wait_for(&engine, &id, |s| s.tunnels == 8, Duration::from_secs(60)).await;
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.tunnels == 4 && s.peers_live == 4,
        Duration::from_secs(150),
    )
    .await;
    assert_eq!(st.tunnels_ejected, 4, "{st:?}");
    assert!(st.circuits.iter().all(|c| c.peers == 1), "{st:?}");
    assert_ne!(st.state, State::Dead);
    // It plays on: what a player reads now is the film.
    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut buf = vec![0; 1 << 20];
    let n = reader.read(&mut buf).await.unwrap();
    assert!(n > 0);
    assert_eq!(&buf[..n], swarm.bytes(0, 0..n as u64));
    drop(reader);
    // And it stays there.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let st = engine.status(&id).unwrap();
    assert_eq!((st.tunnels, st.tunnels_ejected), (4, 4), "{st:?}");
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_short_film_whose_tunnels_all_carry_a_peer_gets_more_tunnels_and_more_peers() {
    // Eight peers, and a pool that starts with four tunnels of 1 MiB/s and
    // may grow to eight. The film needs 16 MiB/s. Once the start is over
    // each tunnel keeps one peer; the film is short and every tunnel
    // carries its peer, so four more are opened, and the peers that were
    // let go take them: one peer to a tunnel, as many peers as tunnels.
    // (At half the ladder's times: the peers let go wait their ten real
    // seconds, and the step must be judged after they are back.)
    let swarm = support::Swarm::new(256 << 20).await;
    let transport = support::PerTunnelTransport::with_silent(swarm.seeder_addr(), 0);
    let engine =
        Engine::with_ladder_scale(transport.clone(), swarm.tmp("cache"), Some(256 << 20), 0.5)
            .await
            .unwrap();
    engine.set_pool(Some(4));
    engine.set_pool_max(Some(8));
    let mut request = swarm.request();
    request.runtime_s = Some(16);
    let id = engine.prepare(request).await.unwrap();
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.tunnels == 8 && s.peers_live == 8,
        Duration::from_secs(60),
    )
    .await;
    assert!(st.circuits.iter().all(|c| c.peers == 1), "{st:?}");
    // In one step that helped: nothing was closed on the way.
    assert_eq!(st.tunnels_ejected, 0, "{st:?}");
    assert_eq!(st.peers_let_go, 4, "{st:?}");
    // Never past the most it may have.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let st = engine.status(&id).unwrap();
    assert_eq!((st.tunnels, st.tunnels_ejected), (8, 0), "{st:?}");
    assert_eq!(transport.created.load(Ordering::SeqCst), 8);
    assert_ne!(st.state, State::Dead);
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_tunnel_whose_peer_delivers_is_kept() {
    // One of eight paths is far slower than the others. It carries a peer
    // that delivers, and stays (the owner's rule: keep circuits with
    // connected peers). It was once replaced after three rating windows.
    let swarm = support::Swarm::new(256 << 20).await;
    let transport = support::PerTunnelTransport::with_one_weak(swarm.seeder_addr());
    let engine =
        Engine::with_ladder_scale(transport.clone(), swarm.tmp("cache"), Some(256 << 20), 0.2)
            .await
            .unwrap();
    engine.set_pool(Some(8));
    let mut request = swarm.request();
    request.runtime_s = Some(32);
    let id = engine.prepare(request).await.unwrap();
    support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    // Five rating windows at a fifth of their length.
    tokio::time::sleep(Duration::from_secs(10)).await;
    let st = engine.status(&id).unwrap();
    assert_eq!(st.tunnels_ejected, 0, "{st:?}");
    assert_eq!(st.tunnels, 8);
    assert_eq!(transport.created.load(Ordering::SeqCst), 8);
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn equally_slow_tunnels_reach_ready_without_relative_ejections() {
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::PerTunnelTransport::equally_slow(swarm.seeder_addr());
    let engine =
        Engine::with_ladder_scale(transport.clone(), swarm.tmp("cache"), Some(64 << 20), 0.2)
            .await
            .unwrap();
    engine.set_pool(Some(8));
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    assert_eq!(st.tunnels_ejected, 0);
    assert_eq!(st.tunnels, 8);
    assert_eq!(transport.created.load(Ordering::SeqCst), 8);
    engine.clear_cache().await;
}

#[tokio::test]
async fn a_reader_that_fills_its_own_buffer_is_seen_as_calm() {
    // 64 MiB said to last 512 s is about 1 Mbit/s. A player takes 8 MiB of
    // it, a minute of video, as fast as it comes: it is far ahead of real
    // time, so nothing is urgent, although little is ready behind its read
    // position.
    let swarm = support::Swarm::new(64 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(512);
    let id = engine.prepare(request).await.unwrap();
    let ready = support::wait_for(
        &engine,
        &id,
        |s| s.state != State::Starting,
        Duration::from_secs(30),
    )
    .await;
    assert_eq!(ready.state, State::Ready);
    assert_eq!(ready.player_lead_s, 0.0);

    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut taken = 0;
    while taken < 8 << 20 {
        taken += reader.read(&mut buffer).await.unwrap();
    }
    let status = engine.status(&id).unwrap();
    assert!(status.player_lead_s > 20.0, "{}", status.player_lead_s);
    assert_eq!(status.urgency, "calm");
    // Once ready it stays ready, however little is left behind the reader.
    assert_eq!(status.state, State::Ready);
    assert!(status.read_ahead_s >= 30.0, "{}", status.read_ahead_s);
    assert_eq!(status.wasted_race_bytes, 0);
}

#[tokio::test]
async fn an_unknown_runtime_is_resized_from_what_the_player_reads() {
    // No runtime is given, so the engine starts by assuming 8 Mbit/s. The
    // player then reads steadily at 40 Mbit/s: the stream is resized to that.
    let swarm = support::Swarm::new(512 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let ready = support::wait_for(
        &engine,
        &id,
        |s| s.state != State::Starting,
        Duration::from_secs(30),
    )
    .await;
    assert_eq!(ready.state, State::Ready);
    assert_eq!(ready.bitrate_bps, Some(8_000_000));

    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut buffer = vec![0u8; 250_000];
    let began = Instant::now();
    let mut taken = 0u64;
    // 5 MB a second for 28 seconds, never ahead of the clock: a rate is
    // taken from 24 seconds of steady reading at least.
    while began.elapsed() < Duration::from_secs(28) {
        let due = (began.elapsed().as_secs_f64() * 5_000_000.0) as u64;
        if taken >= due {
            tokio::time::sleep(Duration::from_millis(10)).await;
            continue;
        }
        let mut filled = 0;
        while filled < buffer.len() {
            filled += reader.read(&mut buffer[filled..]).await.unwrap();
        }
        taken += filled as u64;
    }
    let rate = engine.status(&id).unwrap().bitrate_bps.unwrap();
    assert!(
        (36_000_000..=44_000_000).contains(&rate),
        "the stream is still sized for {rate} bit/s"
    );
}

#[tokio::test]
async fn a_stream_read_to_its_end_stays_ready_and_calm() {
    let swarm = support::Swarm::new(8 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(8); // 8 Mbit/s: the whole file is 8 s
    let id = engine.prepare(request).await.unwrap();
    let ready = support::wait_for(
        &engine,
        &id,
        |s| s.state != State::Starting,
        Duration::from_secs(30),
    )
    .await;
    assert_eq!(ready.state, State::Ready);
    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut buffer = vec![0u8; 64 * 1024];
    while reader.read(&mut buffer).await.unwrap() > 0 {}
    // The player took eight seconds of video at once.
    let lead = engine.status(&id).unwrap().player_lead_s;
    assert!((6.0..=8.5).contains(&lead), "{lead}");
    // Once that lead has run out nothing is ready behind the read position,
    // but nothing is left to fetch either: not a stream about to run dry.
    tokio::time::sleep(Duration::from_secs(9)).await;
    let status = engine.status(&id).unwrap();
    assert_eq!(status.player_lead_s, 0.0);
    assert_eq!(status.state, State::Ready);
    assert_eq!(status.urgency, "calm");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_read_still_tells_the_scheduler_how_short_the_player_is() {
    // 64 MiB said to last 64 s: a megabyte of video a second. Every
    // connection goes silent once 16 MiB have come through. The player takes
    // what there is as fast as it comes, a good ten seconds in hand, and its
    // next read waits.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::cut_after(swarm.seeder_addr(), 16 << 20);
    let engine = Engine::new(transport.clone(), swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(64);
    let id = engine.prepare(request).await.unwrap();
    let ready = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(ready.state, State::Ready);
    let mut reader = engine.open(&id, 0).await.unwrap();
    let reading = tokio::spawn(async move {
        let mut buffer = vec![0u8; 64 * 1024];
        while matches!(reader.read(&mut buffer).await, Ok(n) if n > 0) {}
    });
    // The read that waits holds the stream's storage lock for as long as it
    // waits. The player's lead runs out meanwhile, and the scheduler must
    // hear of it: this is when it matters most.
    // (The schedule's urgency is set when the window is recomputed and on
    // every tick: it may say "short" for a moment after the lead has passed
    // ten seconds.)
    let blocked = support::wait_for(
        &engine,
        &id,
        |s| s.player_lead_s >= 10.0 && s.urgency == "calm",
        WAIT,
    )
    .await;
    assert_eq!(blocked.urgency, "calm", "lead {}", blocked.player_lead_s);
    let status = support::wait_for(
        &engine,
        &id,
        |s| s.urgency == "starving" || s.state == State::Dead,
        WAIT,
    )
    .await;
    assert_eq!(
        (status.state, status.urgency.as_str()),
        (State::Ready, "starving"),
        "lead {}, buffered {}",
        status.player_lead_s,
        status.buffered_s
    );
    reading.abort();
}

#[tokio::test]
async fn with_no_runtime_and_no_measurement_the_player_is_credited_with_no_lead() {
    // No runtime is given, so 8 Mbit/s is assumed, and the film may run at
    // five times that. Until the player's reading has been measured, what it
    // takes says nothing about how long that will last it.
    let swarm = support::Swarm::new(64 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let ready = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(ready.state, State::Ready);
    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut taken = 0;
    while taken < 8 << 20 {
        taken += reader.read(&mut buffer).await.unwrap();
    }
    assert_eq!(engine.status(&id).unwrap().player_lead_s, 0.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_is_short_builds_its_read_ahead_when_it_has_capacity_to_spare() {
    // 64 MiB said to last 64 s: a megabyte of video a second, over a
    // connection that carries twice that, a second and a half away. The
    // reader holds no buffer of its own and reads at the bitrate from the
    // moment six seconds are ready: the stream is short. Each piece that
    // comes into the next ten seconds takes longer to arrive than it takes
    // to play.
    //
    // A short stream works on the next ten seconds first. If it worked on
    // nothing else, it could never hold more than those ten seconds, would
    // stay short for the whole film, and would go on racing blocks it does
    // not need to race.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::slow_and_far(
        swarm.seeder_addr(),
        2 << 20,
        Duration::from_millis(1500),
    );
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(64);
    let id = engine.prepare(request).await.unwrap();
    // The player starts as soon as six seconds are there.
    support::wait_for(&engine, &id, |s| s.buffered_s >= 6.0, WAIT).await;
    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut buffer = vec![0u8; 64 * 1024];
    let began = Instant::now();
    let mut taken = 0u64;
    while began.elapsed() < Duration::from_secs(34) {
        let due = (began.elapsed().as_secs_f64() * f64::from(1 << 20)) as u64;
        if taken >= due {
            tokio::time::sleep(Duration::from_millis(10)).await;
            continue;
        }
        taken += reader.read(&mut buffer).await.unwrap() as u64;
    }
    // (The connection's round trip and the engine's request window let a
    // third of a megabyte a second through beyond what is played. The first
    // twelve seconds of that go to the tail of the file, 4 MiB, which a
    // player reads when it opens it. Thirty-four seconds on, the stream is
    // calm and a few seconds further ahead. Stuck, it held nine seconds and
    // was short.)
    let status = engine.status(&id).unwrap();
    assert!(
        status.buffered_s >= 11.0 && status.urgency == "calm",
        "{} s ready behind the reader, {}",
        status.buffered_s,
        status.urgency
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_in_the_window_is_fetched_whole() {
    // 64 MiB said to last 64 s. The read-ahead is the first thirty seconds;
    // the pinned tail, the last 4 MiB, lies far outside it. Left to the
    // engine's own logic, the tail was fetched a whole piece at a time,
    // where one peer takes a piece over from another and the answers to
    // the cancelled requests are thrown away.
    let swarm = support::Swarm::new(64 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(64);
    let id = engine.prepare(request).await.unwrap();
    // Thirty seconds of read-ahead and the tail: 34 MiB.
    let status = support::wait_for(&engine, &id, |s| s.cache_bytes >= 34 << 20, WAIT).await;
    assert!(status.buffered_s >= 29.0, "{} s", status.buffered_s);
    assert_eq!(status.unscheduled_requests, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_the_file_is_there_when_a_player_opens_it() {
    // A player reads the end of a file when it opens it: the index of the
    // container is there. 64 MiB said to last 256 s, over a connection
    // that carries 2 MiB a second: the next ten seconds are 3 MiB, the tail
    // is 4 MiB, and the rest of the read-ahead 5 MiB more. If the tail waited for the read-ahead to
    // be full, the player's first read would wait for it, and what was
    // being fetched for the read-ahead would be cancelled to make way.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 2 << 20);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(256);
    let id = engine.prepare(request).await.unwrap();
    // 10 MiB held: the next ten seconds, the tail, and three megabytes to
    // spare for what was still on its way.
    support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready && s.cache_bytes >= 10 << 20,
        WAIT,
    )
    .await;
    let at = 63 << 20;
    let mut reader = engine.open(&id, at).await.unwrap();
    let mut data = vec![0; 64 << 10];
    // (Fetching that megabyte now would take half a second.)
    let read = tokio::time::timeout(Duration::from_millis(1500), reader.read(&mut data)).await;
    let n = read
        .expect("the tail of the file was not held when the player asked for it")
        .unwrap();
    assert_eq!(&data[..n], swarm.bytes(0, at..at + n as u64));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_swarm_where_most_addresses_never_answer_starts_at_once() {
    // A tracker names two hundred addresses that never answer, and then one
    // that does. Tried a few dozen at a time, each for as long as a
    // connection is given, the one that answers waits a minute for its turn.
    let swarm = support::Swarm::new(8 << 20).await;
    let transport = support::LoopbackTransport::mostly_unanswering(swarm.seeder_addr(), 200);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let began = Instant::now();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready,
        Duration::from_secs(8),
    )
    .await;
    assert!(began.elapsed() < Duration::from_secs(8));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_requires_encryption_is_spoken_to_encrypted() {
    // A peer set to require an encrypted connection closes one that begins
    // with the plain handshake: to an engine that only spoke that one it
    // was an address that opened and answered nothing. It is dialled once
    // more, in the same try, and spoken to encrypted. The file list comes
    // from it too: a bare hash has nothing else to ask.
    let swarm = support::Swarm::speaking(8 << 20, librqbit::Encryption::Required).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Ready, "{st:?}");
    assert_eq!(st.dial_answers, 1, "{st:?}");
    assert_eq!(st.dial_encrypted, 1, "{st:?}");
    // What it sent is the film.
    let on_disk = swarm.tmp("cache").join(&id.0).join("film.mkv");
    let mut start = std::fs::read(on_disk).unwrap();
    start.truncate(1 << 20);
    assert_eq!(start, swarm.bytes(0, 0..1 << 20));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_answers_the_plain_handshake_is_not_asked_for_an_encrypted_one() {
    // Most peers answer either. Encrypted first was measured on a real
    // swarm: no more answers, and a stream ready seconds later, each
    // connection a round trip longer through Tor. So a peer is spoken to
    // plainly first, and that is all when it answers: this seeder would
    // take an encrypted handshake too, and is not offered one.
    let swarm = support::Swarm::new(8 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Ready, "{st:?}");
    assert_eq!((st.dial_answers, st.dial_encrypted), (1, 0), "{st:?}");
    // Nor is one that only speaks plain text.
    let swarm = support::Swarm::speaking(8 << 20, librqbit::Encryption::Off).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache-2"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, WAIT).await;
    assert_eq!(st.state, State::Ready, "{st:?}");
    assert_eq!((st.dial_answers, st.dial_encrypted), (1, 0), "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_says_what_became_of_the_addresses_that_did_not_connect() {
    // Forty addresses that never answer and one that does: a stream starved
    // by its swarm. "41 addresses known, 1 peer connected" does not say
    // whether the other forty are still being tried. The status does: where
    // each address stands, and whether the peer that is connected lets us
    // download.
    let swarm = support::Swarm::new(8 << 20).await;
    let transport = support::LoopbackTransport::mostly_unanswering(swarm.seeder_addr(), 40);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(
        &engine,
        &id,
        |s| {
            s.state == State::Ready
                && s.peers_live == 1
                && s.peers_unchoked == 1
                && s.peers_queued + s.peers_connecting + s.peers_failed == 40
        },
        WAIT,
    )
    .await;
    // The local seeder has the whole film.
    assert_eq!(st.peers_seeding, 1, "{st:?}");
    // And how the dialling went: every address was dialled, one stream
    // answered the handshake, and no stream answered without being opened.
    assert!(st.dials >= 41, "{st:?}");
    assert_eq!(st.dial_answers, 1, "{st:?}");
    assert!(st.dial_streams >= st.dial_answers, "{st:?}");
    // A loopback transport has no Tor to give reasons.
    assert!(st.tor_dials.is_empty(), "{st:?}");
    // Nothing is tried without an end: an address that did not answer is
    // counted as failed while it waits for its next try.
    let st = support::wait_for(&engine, &id, |s| s.peers_failed > 0, WAIT).await;
    assert_eq!(st.peers_live, 1, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_at_the_end_of_the_file_does_not_cost_the_read_ahead() {
    // A player reads the index at the end of a file when it opens it, and
    // comes straight back to play from the start. 64 MiB said to last 64 s,
    // over a connection that carries 2 MiB a second: when the first ten
    // seconds and the tail are held, most of the thirty-second read-ahead
    // is still being fetched. If the window followed the player to the end
    // of the file, all of that would be cancelled, and arrive for nothing.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 2 << 20);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(64);
    let id = engine.prepare(request).await.unwrap();
    support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready && s.cache_bytes >= 16 << 20,
        WAIT,
    )
    .await;
    let mut data = vec![0; 64 << 10];
    // The player opens the file, reads its start, looks at its end, and
    // starts playing.
    let mut reader = engine.open(&id, 0).await.unwrap();
    reader.read(&mut data).await.unwrap();
    let before = engine.status(&id).unwrap().player_lead_s;
    let end = 63 << 20;
    let mut reader = engine.open(&id, end).await.unwrap();
    let n = tokio::time::timeout(Duration::from_millis(1500), reader.read(&mut data))
        .await
        .expect("the end of the file was held")
        .unwrap();
    assert_eq!(&data[..n], swarm.bytes(0, end..end + n as u64));
    // It reads the index to the end of the file: a megabyte, which is a
    // second of this film, and none of it is film in the player's hand.
    let mut index = n;
    while index < 1 << 20 {
        index += reader.read(&mut data).await.unwrap();
    }
    let after = engine.status(&id).unwrap().player_lead_s;
    assert!(
        after < before + 0.5,
        "the lead went from {before} to {after}"
    );
    let mut reader = engine.open(&id, 0).await.unwrap();
    let n = reader.read(&mut data).await.unwrap();
    assert_eq!(&data[..n], swarm.bytes(0, 0..n as u64));
    // Whatever was cancelled on the way has arrived by now.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let status = engine.status(&id).unwrap();
    assert_eq!(
        status.wasted_cancelled_bytes, 0,
        "the read-ahead was dropped for a look at the end of the file"
    );
    assert_eq!(status.urgency, "calm");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_fills_fast_is_ready_with_five_seconds() {
    // 64 MiB said to last 64 s plays 1 MiB a second, and the connection
    // carries three times that. Ten seconds would be held after three and a
    // half; it is ready once five are and two seconds have shown the pace.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 3 << 20);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(64);
    let id = engine.prepare(request).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    assert!((5.0..10.0).contains(&st.buffered_s), "{st:?}");
    assert_eq!(st.needed_s, 5.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_barely_keeps_up_is_ready_with_ten_seconds() {
    // The same film over a connection that carries a quarter more than it
    // plays: nothing says it will stay ahead, and it waits for the ten.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 5 << 18);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(64);
    let id = engine.prepare(request).await.unwrap();
    let half = support::wait_for(&engine, &id, |s| s.buffered_s >= 6.0, WAIT).await;
    assert_eq!(
        (half.state, half.needed_s),
        (State::Starting, 10.0),
        "{half:?}"
    );
    let st = support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    assert!(st.buffered_s >= 10.0, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_at_the_end_of_the_file_before_it_is_held_is_served_first() {
    // The stream is ready with five seconds, and the player opens it: the
    // end of the file, where its index is, has not been fetched yet. It
    // comes first, and what was being fetched at the start goes on: the
    // window does not follow the player to the end and back.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 3 << 20);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(64);
    let id = engine.prepare(request).await.unwrap();
    let ready = support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    assert!(ready.buffered_s < 10.0, "{ready:?}");
    let mut data = vec![0; 64 << 10];
    let mut reader = engine.open(&id, 0).await.unwrap();
    reader.read(&mut data).await.unwrap();
    let end = 63 << 20;
    let mut reader = engine.open(&id, end).await.unwrap();
    // The player is stopped on that piece: the stream is starving until it
    // is there, whatever is ready at the start of the film.
    let read = tokio::spawn(async move {
        let mut data = vec![0; 64 << 10];
        let n = reader.read(&mut data).await.unwrap();
        data.truncate(n);
        data
    });
    let (began, mut starving) = (Instant::now(), false);
    while !read.is_finished() && began.elapsed() < Duration::from_secs(8) {
        starving |= engine.status(&id).unwrap().urgency == "starving";
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(read.is_finished(), "the end of the file did not come");
    let tail = read.await.unwrap();
    let n = tail.len();
    assert_eq!(tail, swarm.bytes(0, end..end + n as u64));
    assert!(
        starving,
        "the stream was not starving while the player waited"
    );
    let mut reader = engine.open(&id, 0).await.unwrap();
    let n = reader.read(&mut data).await.unwrap();
    assert_eq!(&data[..n], swarm.bytes(0, 0..n as u64));
    // Whatever was cancelled on the way has arrived by now.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let status = engine.status(&id).unwrap();
    assert_eq!(
        status.wasted_cancelled_bytes, 0,
        "the read-ahead was dropped for a look at the end of the file"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_opened_before_its_first_buffer_keeps_its_tunnels() {
    // A host may open a stream as soon as its file is known and let the
    // player decide when it has enough. That is not the moment the pool
    // waits for to replace the tunnels that have delivered nothing: three
    // seconds in they have hardly been asked. 64 MiB said to last 64 s over
    // a connection that carries what the film plays: the first buffer takes
    // ten seconds.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 1 << 20);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(64);
    let id = engine.prepare(request).await.unwrap();
    support::wait_for(&engine, &id, |s| s.file_bytes.is_some(), WAIT).await;
    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut data = vec![0; 64 << 10];
    reader.read(&mut data).await.unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let st = engine.status(&id).unwrap();
    assert!(st.buffered_s < 9.0, "{st:?}");
    assert_eq!(st.tunnels_ejected, 0, "{st:?}");
    // Once the first buffer is there, those that delivered nothing go.
    let st = support::wait_for(&engine, &id, |s| s.tunnels_ejected > 0, WAIT).await;
    assert!(st.buffered_s + st.player_lead_s >= 5.0, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_that_turns_into_playback_is_a_seek() {
    // Playing from the middle, the player has taken seconds of film beyond
    // what it has shown. Then it is sent back to the start. The first 4 MiB
    // of a file are kept for good and come from disk, so the jump first
    // looks like a look; reading on past them shows that it was a seek.
    // What the player held in the middle of the film is gone with it, and
    // what it read on the way is not counted twice.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 2 << 20);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let mut request = swarm.request();
    request.runtime_s = Some(64);
    let id = engine.prepare(request).await.unwrap();
    support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    let mut data = vec![0; 256 << 10];
    let mut reader = engine.open(&id, 32 << 20).await.unwrap();
    let mut taken = 0;
    while taken < 8 << 20 {
        taken += reader.read(&mut data).await.unwrap();
    }
    let middle = engine.status(&id).unwrap();
    assert!(middle.player_lead_s >= 1.5, "{middle:?}");
    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut taken = 0;
    while taken < (4 << 20) + (256 << 10) {
        taken += reader.read(&mut data).await.unwrap();
    }
    let st = engine.status(&id).unwrap();
    assert!(st.player_lead_s < 1.0, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_film_of_unknown_length_waits_for_the_ten_seconds() {
    // No running time was given: the stream is sized for an assumed
    // 8 Mbit/s, and the film may play several times that. Three megabytes
    // a second look like three times its bitrate and may be less than it
    // plays, so nothing says that it fills fast.
    let swarm = support::Swarm::new(64 << 20).await;
    let transport = support::LoopbackTransport::throttled(swarm.seeder_addr(), 3 << 20);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let half = support::wait_for(&engine, &id, |s| s.buffered_s >= 7.0, WAIT).await;
    assert_eq!(
        (half.state, half.needed_s),
        (State::Starting, 10.0),
        "{half:?}"
    );
    let st = support::wait_for(&engine, &id, |s| s.state == State::Ready, WAIT).await;
    assert!(st.buffered_s >= 10.0, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_small_swarm_loses_no_peer_at_ready() {
    let swarm = support::Swarm::new(32 << 20).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready && s.peers_at_ready > 0,
        WAIT,
    )
    .await;
    assert_eq!(st.peers_at_ready, 1);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let st = engine.status(&id).unwrap();
    assert_eq!((st.peers_live, st.peers_let_go), (1, 0), "{st:?}");
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stream_holds_its_limit_after_ready() {
    use sha2::{Digest, Sha256};
    let swarm = support::Swarm::new(32 << 20).await;
    let second = swarm.add_seeder().await;
    let transport = support::LoopbackTransport::naming(vec![swarm.seeder_addr(), second]);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    // One peer for the whole stream, where two seeders answer.
    engine.set_stream_peers(Some(1));
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready && s.peers_at_ready > 0,
        WAIT,
    )
    .await;
    // The second seeder was let go at ready, or turned away just after.
    let st = support::wait_for(&engine, &id, |s| s.peers_live <= 1, Duration::from_secs(2)).await;
    assert!(st.peers_let_go + st.answers_turned_away >= 1, "{st:?}");
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(5) {
        let st = engine.status(&id).unwrap();
        assert!(st.peers_live <= 1, "more than the stream may hold: {st:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // And the film still arrives whole.
    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    let mut read = 0u64;
    while read < 32 << 20 {
        let n = reader.read(&mut buf).await.unwrap();
        assert!(n > 0, "the stream ended at {read}");
        hasher.update(&buf[..n]);
        read += n as u64;
    }
    let hash: [u8; 32] = hasher.finalize().into();
    assert_eq!(hash, swarm.sha256());
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_over_its_limit_at_ready_lets_go_of_the_peers_that_deliver_nothing() {
    let swarm = support::Swarm::new(64 << 20).await;
    // Eight tunnels with two peers each. Three tunnels' peers answer and
    // deliver nothing; the ten others deliver.
    let transport = support::PerTunnelTransport::two_a_tunnel(swarm.seeder_addr(), 3);
    let engine = Engine::new(transport.clone(), swarm.tmp("cache"), Some(128 << 20))
        .await
        .unwrap();
    engine.set_pool(Some(8));
    // Ten peers deliver, and the stream may hold ten. A tunnel through which
    // a peer answered stays at ready (it was once removed there, with its
    // peers): the limit lets go of the six that have shown no speed.
    engine.set_stream_peers(Some(10));
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.state == State::Ready && s.peers_at_ready > 0,
        WAIT,
    )
    .await;
    assert_eq!(st.peers_at_ready, 16, "{st:?}");
    let st = support::wait_for(&engine, &id, |s| s.peers_live == 10, WAIT).await;
    assert_eq!(st.peers_let_go, 6, "{st:?}");
    assert_eq!(st.tunnels_ejected, 0, "{st:?}");
    // Every tunnel that still carries a peer has delivered.
    assert!(
        st.circuits
            .iter()
            .filter(|c| c.peers > 0)
            .all(|c| c.received_bytes > 0),
        "{st:?}"
    );
    engine.clear_cache().await;
}

/// The engine's pool of tunnels at the start of a stream.
const POOL: u32 = 32;

/// Reads a film through the engine from `honest` honest seeders and
/// `spoilers` that spoil their blocks as `how` says, and returns the
/// stream's status once the film has arrived whole and things have settled:
/// only the honest seeders are connected, and the pool has its tunnels
/// again.
///
/// Every seeder has a loopback address of its own, as strikes and bans go
/// by IP address. The film is twice the cache: it is fetched as it is read,
/// so that most of it is still to come when the first bad blocks are
/// traced, and a spoiler that comes back through another circuit finds
/// something to spoil.
async fn film_among_spoilers(
    honest: usize,
    spoilers: usize,
    how: support::Spoils,
) -> rvah_tor::api::StreamStatus {
    use sha2::{Digest, Sha256};
    const FILM: u64 = 128 << 20;
    // (Seeders that speak plain text: the transport spoils blocks by reading
    // the protocol as it passes.)
    let swarm = support::Swarm::speaking(FILM, librqbit::Encryption::Off).await;
    let mut seeders = vec![swarm.seeder_addr()];
    for _ in 1..honest + spoilers {
        seeders.push(swarm.add_seeder().await);
    }
    let seeders: Vec<_> = seeders
        .into_iter()
        .enumerate()
        .map(|(n, addr)| support::own_ip(addr, n as u8 + 1))
        .collect();
    let transport =
        support::LoopbackTransport::spoiling_many(seeders.clone(), seeders[honest..].to_vec(), how);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(&engine, &id, |s| s.file_bytes.is_some(), WAIT).await;
    let mut reader = engine.open(&id, 0).await.unwrap();
    let whole = async {
        let mut hasher = Sha256::new();
        let mut buf = vec![0; 1 << 20];
        let mut read = 0u64;
        while read < FILM {
            let n = reader.read(&mut buf).await.unwrap();
            assert!(n > 0, "the stream ended at {read}");
            hasher.update(&buf[..n]);
            read += n as u64;
        }
        let hash: [u8; 32] = hasher.finalize().into();
        hash
    };
    let hash = tokio::time::timeout(Duration::from_secs(60), whole)
        .await
        .unwrap_or_else(|_| panic!("the film stopped: {:?}", engine.status(&id)));
    // Nothing spoilt reaches the player.
    assert_eq!(hash, swarm.sha256());
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.peers_live as usize == honest && s.tunnels == POOL,
        Duration::from_secs(10),
    )
    .await;
    engine.clear_cache().await;
    st
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_spoils_blocks_is_struck_then_banned_and_the_film_arrives_whole() {
    // Three seeders. What the third sends has a byte changed on the way,
    // the first time each block comes on a connection: a peer that sends
    // bad data, or an exit that tampers.
    let st = film_among_spoilers(2, 1, support::Spoils::Once).await;
    assert!(st.failed_checks >= 1, "{st:?}");
    // Its bad blocks came through one tunnel, which was replaced, and then
    // through another: its own doing. Nobody else was banned, and each
    // tunnel that went was opened again.
    assert_eq!(st.peers_banned, 1, "{st:?}");
    assert!(st.peers_struck >= 2, "{st:?}");
    assert_eq!(st.circuits_replaced_for_bad_blocks, 2, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_spoils_every_block_every_time_does_not_stop_the_film() {
    // Three seeders, and every piece has blocks from each. What the third
    // sends is spoilt every time, and the same way: no copy of a piece that
    // it had a hand in can pass, and its own copies agree with each other.
    let st = film_among_spoilers(2, 1, support::Spoils::Always).await;
    assert_eq!(st.peers_banned, 1, "{st:?}");
    assert_eq!(st.circuits_replaced_for_bad_blocks, 2, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn of_two_seeders_one_spoils_everything_and_the_film_still_arrives() {
    // Two seeders only. Wherever both have sent a block the two differ,
    // and no third peer can say which of them is right: comparing failed
    // copies decides nothing. One of the two fetches a copy alone, and
    // that settles it.
    let st = film_among_spoilers(1, 1, support::Spoils::Always).await;
    assert_eq!(st.peers_banned, 1, "{st:?}");
    assert_eq!(st.circuits_replaced_for_bad_blocks, 2, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_spoilers_that_agree_are_both_banned_and_the_honest_seeder_is_not() {
    // One honest seeder and two that send the same bad data. Compared
    // with each other, the failed copies clear the two and point at the
    // honest one; only copies fetched alone tell them apart. And once one
    // of the two is banned, no piece may wait for it.
    let st = film_among_spoilers(1, 2, support::Spoils::Always).await;
    assert_eq!(st.peers_banned, 2, "{st:?}");
    assert_eq!(st.circuits_replaced_for_bad_blocks, 4, "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lone_seeder_that_spoils_everything_is_banned() {
    let swarm = support::Swarm::speaking(32 << 20, librqbit::Encryption::Off).await;
    // The only holder of the film, and every block it sends is spoilt: no
    // copy of any piece can pass, so there is never a good one to compare
    // with. A copy that came whole from one sender names it all the same.
    let transport = support::LoopbackTransport::spoiling_how(
        vec![swarm.seeder_addr()],
        swarm.seeder_addr(),
        support::Spoils::Always,
    );
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(&engine, &id, |s| s.peers_banned == 1, WAIT).await;
    // Its copies came bad through one circuit, and then through another.
    assert_eq!(st.circuits_replaced_for_bad_blocks, 2, "{st:?}");
    assert!(st.failed_checks >= 2, "{st:?}");
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_never_fills_its_first_buffer_still_gets_its_limit() {
    let swarm = support::Swarm::new(32 << 20).await;
    let second = swarm.add_seeder().await;
    // Two seeders at 64 KiB/s each, for a film that plays at 1 MiB/s: the
    // first buffer of ten seconds would take over a minute, and a player
    // that reads from the start keeps it from ever being full. The limit
    // of peers must not wait for it: more peers were measured to be slower,
    // so the stream would stay slow for good.
    let transport =
        support::LoopbackTransport::naming_throttled(vec![swarm.seeder_addr(), second], 64 << 10);
    // The pool's start-up of fifteen seconds takes a second and a half.
    let engine = Engine::with_ladder_scale(transport, swarm.tmp("cache"), Some(64 << 20), 0.1)
        .await
        .unwrap();
    engine.set_stream_peers(Some(1));
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.peers_at_ready > 0 && s.peers_live <= 1,
        Duration::from_secs(10),
    )
    .await;
    assert_ne!(st.state, State::Ready, "{st:?}");
    assert!(st.peers_let_go + st.answers_turned_away >= 1, "{st:?}");
    engine.clear_cache().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn among_five_seeders_a_spoiler_is_found_after_few_failed_copies() {
    // With five seeders every piece still has blocks from each, but four
    // of them vouch for each other: from the second failed copy on, only
    // the spoiler and those whose blocks sat against its own are kept
    // away, and from the third the spoiler alone.
    let st = film_among_spoilers(4, 1, support::Spoils::Always).await;
    assert_eq!(st.peers_banned, 1, "{st:?}");
    // Measured on loopback: 7 to 10 failed checks with the narrower
    // pass-over, 43 to 64 with every copy shared by all five.
    assert!(st.failed_checks <= 25, "{st:?}");
}
