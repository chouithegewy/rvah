//! Cache duty against a local seeder and a cache that records what it is
//! given: hand-off of what is played, fill with what the session will not
//! play, and playback coming first throughout.
mod support;

use rvah_tor::{Engine, State, StreamId};
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use support::{PIECE_LENGTH, RecordingSink, Swarm};

const MIB: u64 = 1 << 20;
const PIECE: u64 = PIECE_LENGTH as u64;

/// An engine with `sink` attached, a stream of the swarm's film (said to
/// run `runtime_s` seconds) prepared and ready.
async fn ready(
    swarm: &Swarm,
    sink: &RecordingSink,
    budget: u64,
    runtime_s: u32,
) -> (Arc<Engine>, StreamId) {
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(budget))
        .await
        .unwrap();
    engine.set_cache_sink(Some(Arc::new(sink.clone())));
    engine.set_cache_fill_limit(None);
    let mut request = swarm.request();
    request.runtime_s = Some(runtime_s);
    let id = engine.prepare(request).await.unwrap();
    let status = support::wait_for(
        &engine,
        &id,
        |s| s.state != State::Starting,
        Duration::from_secs(30),
    )
    .await;
    assert_eq!(status.state, State::Ready);
    (engine, id)
}

/// Reads `len` bytes at `bytes_per_s` (as fast as they come when that is
/// zero), and returns their SHA-256. Checks the cache cap on the way.
async fn read(
    engine: &Engine,
    id: &StreamId,
    reader: &mut rvah_tor::Reader,
    len: u64,
    bytes_per_s: u64,
) -> [u8; 32] {
    let began = Instant::now();
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut taken = 0u64;
    while taken < len {
        if bytes_per_s > 0 && taken as f64 > began.elapsed().as_secs_f64() * bytes_per_s as f64 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            continue;
        }
        let want = buffer.len().min((len - taken) as usize);
        let n = reader.read(&mut buffer[..want]).await.unwrap();
        assert!(n > 0, "the file ended early");
        hasher.update(&buffer[..n]);
        taken += n as u64;
        let status = engine.status(id).unwrap();
        assert!(
            status.cache_bytes <= status.cache_cap_bytes,
            "the cache holds {} of {}",
            status.cache_bytes,
            status.cache_cap_bytes
        );
    }
    hasher.finalize().into()
}

/// Waits until `done` holds, or fails with `what`.
async fn until(what: &str, limit: Duration, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn everything_played_reaches_the_cache_once_and_matches() {
    let swarm = Swarm::new(96 * MIB).await;
    let sink = RecordingSink::new(false, Duration::ZERO);
    let (engine, id) = ready(&swarm, &sink, 64 * MIB, 96).await;
    let mut reader = engine.open(&id, 0).await.unwrap();
    // 16 MiB a second: sixteen times the film's speed.
    let read = read(&engine, &id, &mut reader, 96 * MIB, 16 * MIB).await;
    assert_eq!(read, swarm.sha256());

    until(
        "the last pieces to be handed off",
        Duration::from_secs(15),
        || sink.pieces().len() == 96,
    )
    .await;
    let mut pieces = sink.pieces();
    pieces.sort_unstable();
    assert_eq!(
        pieces,
        (0..96).collect::<Vec<_>>(),
        "a piece twice or missing"
    );
    let mut hasher = Sha256::new();
    for piece in 0..96 {
        hasher.update(sink.bytes_of(piece).unwrap());
    }
    let handed: [u8; 32] = hasher.finalize().into();
    assert_eq!(handed, swarm.sha256());

    let status = engine.status(&id).unwrap();
    assert_eq!(status.cache_missed_pieces, 0);
    assert_eq!(status.cache_handed_off_bytes, 96 * MIB);
    // Nothing was fetched for the cache alone: it asked for nothing.
    assert_eq!(status.cache_fill_bytes, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_cache_does_not_slow_playback_and_what_it_missed_is_counted() {
    let swarm = Swarm::new(96 * MIB).await;
    // Half a second a piece, two at a time: 4 MiB a second at best.
    let sink = RecordingSink::new(false, Duration::from_millis(500));
    let (engine, id) = ready(&swarm, &sink, 64 * MIB, 96).await;
    let mut reader = engine.open(&id, 0).await.unwrap();
    let began = Instant::now();
    let read = read(&engine, &id, &mut reader, 96 * MIB, 0).await;
    let took = began.elapsed();
    assert_eq!(read, swarm.sha256());
    // The cache alone would have needed 24 s for 96 pieces.
    assert!(took < Duration::from_secs(15), "{took:?}");
    let status = engine.status(&id).unwrap();
    assert!(status.cache_missed_pieces > 0, "{status:?}");
    assert!(sink.pieces().len() < 96);
    // What it did get is right.
    for piece in sink.pieces() {
        let at = u64::from(piece) * PIECE;
        assert_eq!(
            sink.bytes_of(piece).unwrap(),
            swarm.bytes(0, at..at + PIECE)
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_this_session_will_not_play_is_fetched_for_the_cache() {
    // 128 MiB said to run 128 s: a megabyte a second, so the read-ahead is
    // about 31 MiB. The player opens in the middle and waits.
    let swarm = Swarm::new(128 * MIB).await;
    let sink = RecordingSink::new(true, Duration::ZERO);
    let (engine, id) = ready(&swarm, &sink, 256 * MIB, 128).await;
    let _reader = engine.open(&id, 64 * MIB).await.unwrap();

    // Everything before the read position reaches the cache.
    let began = Instant::now();
    while !(0..64).all(|piece| sink.pieces().contains(&piece)) {
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "the cache has {} pieces; status {:?}",
            sink.pieces().len(),
            engine.status(&id)
        );
        let status = engine.status(&id).unwrap();
        assert!(status.cache_bytes <= status.cache_cap_bytes);
        assert!(status.cache_staged_bytes <= 32 * MIB, "{status:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for piece in 0..64 {
        let at = u64::from(piece) * PIECE;
        assert_eq!(
            sink.bytes_of(piece).unwrap(),
            swarm.bytes(0, at..at + PIECE)
        );
    }
    // Nothing ahead of the player was fetched for the cache: beyond the
    // read-ahead only the pinned tail is held, and so only that was handed
    // off. The player will get to the rest itself.
    let ahead: Vec<u32> = sink
        .pieces()
        .into_iter()
        .filter(|piece| (100..124).contains(piece))
        .collect();
    assert!(ahead.is_empty(), "fetched ahead of the player: {ahead:?}");
    let status = engine.status(&id).unwrap();
    // What had been fetched from the film's start before the player opened
    // in the middle (at most the first read-ahead, 32 MiB) was handed off as
    // it was; the rest of the first half can only have been fetched for the
    // cache.
    assert!(status.cache_fill_bytes >= 28 * MIB, "{status:?}");
    assert_eq!(status.state, State::Ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_cache_does_not_stop_playback() {
    let swarm = Swarm::new(64 * MIB).await;
    let sink = RecordingSink::new(true, Duration::ZERO);
    sink.fail();
    let (engine, id) = ready(&swarm, &sink, 64 * MIB, 64).await;
    let mut reader = engine.open(&id, 0).await.unwrap();
    let read = read(&engine, &id, &mut reader, 64 * MIB, 0).await;
    assert_eq!(read, swarm.sha256());
    let status = engine.status(&id).unwrap();
    assert_eq!(status.state, State::Ready);
    assert_eq!(status.cache_handed_off_bytes, 0);
    assert!(sink.pieces().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_cache_nothing_is_staged_or_counted() {
    let swarm = Swarm::new(32 * MIB).await;
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(64 * MIB))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    support::wait_for(
        &engine,
        &id,
        |s| s.state != State::Starting,
        Duration::from_secs(30),
    )
    .await;
    let mut reader = engine.open(&id, 0).await.unwrap();
    read(&engine, &id, &mut reader, 32 * MIB, 0).await;
    let status = engine.status(&id).unwrap();
    assert_eq!(
        (
            status.cache_handed_off_bytes,
            status.cache_missed_pieces,
            status.cache_fill_bytes,
            status.cache_staged_bytes
        ),
        (0, 0, 0, 0)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_piece_of_the_next_file_held_for_the_cache_does_not_end_the_stream() {
    // A pack of two files; the cache wants all of it, so the next episode
    // is fetched for it while this one plays. The player then seeks into
    // the last piece of the file it is playing. The first piece of the next
    // file lies right behind that one, and the engine will not let go of
    // the piece after a reader's position. When the cache has taken that
    // piece and the companion tries to delete it, it is refused: it has to
    // wait, not bring the stream down.
    let swarm = Swarm::with_files(&[("e02.mkv", 16 * MIB), ("e01.mkv", 24 * MIB)]).await;
    // Four seconds a piece, two at a time.
    let sink = RecordingSink::new(true, Duration::from_secs(4));
    let (engine, id) = ready(&swarm, &sink, 256 * MIB, 24).await;
    let reader = engine.open(&id, 0).await.unwrap();
    until(
        "something to be staged for the cache",
        Duration::from_secs(30),
        || engine.status(&id).unwrap().cache_staged_bytes > 0,
    )
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    drop(reader);
    let mut reader = engine.open(&id, 23 * MIB + 10).await.unwrap();
    let mut byte = [0u8; 16];
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(25) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let read = reader.read(&mut byte).await;
        let status = engine.status(&id).unwrap();
        assert!(
            read.is_ok() && status.state != State::Dead,
            "{:.1} s after the seek: read {read:?}, {:?} {:?}",
            began.elapsed().as_secs_f32(),
            status.state,
            status.dead_reason
        );
    }
}
