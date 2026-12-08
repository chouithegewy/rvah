// A caller-set piece window against a loopback seeder: only the window's pieces are
// fetched, moving it fetches the new ones and keeps the old, and the peer stays.

use std::{
    io::SeekFrom,
    net::Ipv4Addr,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    time::timeout,
};
use tracing::info;

use crate::{
    AddTorrent, CreateTorrentOptions, ManagedTorrent, Session, create_torrent,
    spawn_utils::BlockingSpawner,
    tests::test_util::{TestPeerMetadata, setup_test_logging},
};

use super::test_util::create_default_random_dir_with_torrents;

const PIECES: u32 = 64;
const PIECE_LEN: u32 = 256 * 1024;
// 16 MiB.
const FILE_LEN: usize = PIECES as usize * PIECE_LEN as usize;

fn live_peers(handle: &ManagedTorrent) -> u32 {
    handle
        .live()
        .map(|l| l.stats_snapshot().peer_stats.live)
        .unwrap_or(0)
}

// Wait until the held pieces are exactly `want`, then a little longer to see that
// nothing else arrives.
async fn wait_for_exactly(handle: &ManagedTorrent, want: &[u32]) -> anyhow::Result<()> {
    let held = || handle.have_pieces_in(0..PIECES).unwrap_or_default();
    timeout(Duration::from_secs(10), async {
        while held() != want {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .with_context(|| format!("timed out; held {:?}, want {want:?}", held()))?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(held(), want, "pieces outside the window were fetched");
    Ok(())
}

async fn read_range(handle: &Arc<ManagedTorrent>, pieces: Range<u32>) -> anyhow::Result<Vec<u8>> {
    let mut stream = handle.clone().stream(0).await?;
    stream
        .seek(SeekFrom::Start(pieces.start as u64 * PIECE_LEN as u64))
        .await?;
    let mut buf = vec![0u8; pieces.len() * PIECE_LEN as usize];
    stream.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn e2e_window() -> anyhow::Result<()> {
    setup_test_logging();
    let files = create_default_random_dir_with_torrents(1, FILE_LEN, Some("test_e2e_window"));
    let torrent = create_torrent(
        files.path(),
        CreateTorrentOptions {
            name: None,
            piece_length: Some(PIECE_LEN),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await?;
    let orig = std::fs::read(files.path().join("0.data")).unwrap();

    let server_session = Session::new_with_opts(
        files.path().into(),
        crate::SessionOptions {
            dht: None,
            peer_id: Some(TestPeerMetadata::good().as_peer_id()),
            persistence: None,
            listen: Some(crate::listen::ListenerOptions {
                listen_addr: (Ipv4Addr::LOCALHOST, 16021).into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .context("error creating server session")?;
    timeout(
        Duration::from_secs(10),
        server_session
            .add_torrent(
                AddTorrent::from_bytes(torrent.as_bytes()?),
                Some(crate::AddTorrentOptions {
                    paused: false,
                    output_folder: Some(files.path().to_str().unwrap().to_owned()),
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .unwrap()
            .wait_until_completed(),
    )
    .await?
    .context("error adding torrent")?;
    let peer = server_session
        .listen_addr()
        .context("expected listen_addr to be set")?;
    info!("server torrent was completed");

    let client_dir = TempDir::with_prefix("test_e2e_window_client")?;
    let client_session = Session::new_with_opts(
        client_dir.path().into(),
        crate::SessionOptions {
            dht: None,
            persistence: None,
            peer_id: Some(TestPeerMetadata::good().as_peer_id()),
            ..Default::default()
        },
    )
    .await?;

    // Paused, so that nothing is fetched before the window is set.
    let handle = client_session
        .add_torrent(
            AddTorrent::from_bytes(torrent.as_bytes()?),
            Some(crate::AddTorrentOptions {
                paused: true,
                initial_peers: Some(vec![peer]),
                stream_read_ahead_bytes: Some(0),
                keep_peers_when_window_complete: true,
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await?;
    assert_eq!(
        handle.with_metadata(|m| m.lengths().total_pieces())?,
        PIECES
    );

    // The middle quarter.
    let first: Range<u32> = PIECES * 3 / 8..PIECES * 5 / 8;
    handle.set_piece_window(std::slice::from_ref(&first))?;
    client_session.unpause(&handle).await?;
    wait_for_exactly(&handle, &first.clone().collect::<Vec<_>>()).await?;
    info!("first window held");

    // From here until the second window is held, the peer must stay connected.
    let lowest_peers = Arc::new(AtomicU32::new(u32::MAX));
    let watching = Arc::new(AtomicBool::new(true));
    let watcher = tokio::spawn({
        let handle = handle.clone();
        let lowest_peers = lowest_peers.clone();
        let watching = watching.clone();
        async move {
            while watching.load(Ordering::Relaxed) {
                lowest_peers.fetch_min(live_peers(&handle), Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    });

    // Idle with the window complete for a while, then move it to the last quarter.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let last: Range<u32> = PIECES * 3 / 4..PIECES;
    handle.set_piece_window(std::slice::from_ref(&last))?;
    let both: Vec<u32> = first.clone().chain(last.clone()).collect();
    wait_for_exactly(&handle, &both).await?;
    watching.store(false, Ordering::Relaxed);
    watcher.await?;
    assert!(
        lowest_peers.load(Ordering::Relaxed) >= 1,
        "the peer was dropped between windows"
    );

    // What was fetched is the source's bytes.
    for range in [first, last] {
        let start = range.start as usize * PIECE_LEN as usize;
        let end = range.end as usize * PIECE_LEN as usize;
        let got = read_range(&handle, range.clone()).await?;
        assert!(got == orig[start..end], "bytes differ in pieces {range:?}");
    }
    // Reading them asked for nothing else.
    assert_eq!(handle.have_pieces_in(0..PIECES).unwrap(), both);

    // A window over the whole file completes it: the torrent is finished, which
    // would disconnect the seeder, but while a window is set it is kept.
    handle.set_piece_window(std::slice::from_ref(&(0..PIECES)))?;
    wait_for_exactly(&handle, &(0..PIECES).collect::<Vec<_>>()).await?;
    assert!(
        live_peers(&handle) >= 1,
        "the seeder was disconnected with the window complete"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn test_e2e_window() -> anyhow::Result<()> {
    timeout(Duration::from_secs(60), e2e_window()).await?
}
