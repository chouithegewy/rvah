// Forgetting verified pieces against a loopback seeder: the space on disk is released,
// the neighbours survive, a forgotten piece is fetched again (not read back as zeros),
// and a piece an open stream is reading is refused.

// One-range windows are spelled `&[a..b]`.
#![allow(clippy::single_range_in_vec_init)]

use std::{
    io::SeekFrom,
    net::Ipv4Addr,
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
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
    AddTorrent, CreateTorrentOptions, ManagedTorrent, PiecesRefused, Session, create_torrent,
    spawn_utils::BlockingSpawner,
    tests::test_util::{TestPeerMetadata, setup_test_logging},
};

use super::test_util::create_default_random_dir_with_torrents;

const PIECES: u32 = 64;
const PIECE_LEN: u32 = 256 * 1024;
// 16 MiB.
const FILE_LEN: usize = PIECES as usize * PIECE_LEN as usize;

fn held(handle: &ManagedTorrent) -> Vec<u32> {
    handle.have_pieces_in(0..PIECES).unwrap_or_default()
}

async fn wait_for_held(handle: &ManagedTorrent, want: &[u32]) -> anyhow::Result<()> {
    timeout(Duration::from_secs(10), async {
        while held(handle) != want {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .with_context(|| format!("timed out; held {:?}, want {want:?}", held(handle)))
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

fn find_file(dir: &Path, name: &str) -> PathBuf {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .find(|e| e.file_type().is_file() && e.file_name() == name)
        .map(|e| e.into_path())
        .unwrap()
}

fn blocks(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().blocks()
}

fn piece_bytes(data: &[u8], pieces: Range<u32>) -> &[u8] {
    &data[pieces.start as usize * PIECE_LEN as usize..pieces.end as usize * PIECE_LEN as usize]
}

async fn e2e_forget() -> anyhow::Result<()> {
    setup_test_logging();
    let files = create_default_random_dir_with_torrents(1, FILE_LEN, Some("test_e2e_forget"));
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
                listen_addr: (Ipv4Addr::LOCALHOST, 16031).into(),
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

    let client_dir = TempDir::with_prefix("test_e2e_forget_client")?;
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
    let all: Vec<u32> = (0..PIECES).collect();
    handle.set_piece_window(&[0..PIECES])?;
    client_session.unpause(&handle).await?;
    wait_for_held(&handle, &all).await?;
    info!("downloaded");

    let path = find_file(client_dir.path(), "0.data");
    let len_before = std::fs::metadata(&path)?.len();

    // A held piece can be read back whole, as it was verified.
    let piece = PIECE_LEN as usize;
    assert_eq!(handle.read_piece(2)?, &orig[2 * piece..3 * piece]);
    assert_eq!(
        handle.read_piece(PIECES - 1)?,
        &orig[(PIECES as usize - 1) * piece..]
    );
    assert!(handle.read_piece(PIECES).is_err());

    // An index past the torrent: an error, and nothing forgotten.
    assert!(handle.forget_pieces(&[2, PIECES]).is_err());
    assert_eq!(held(&handle), all);

    // Piece 2, with the window off it so that it is not fetched straight back.
    handle.set_piece_window(&[0..2, 3..PIECES])?;
    let blocks_before = blocks(&path);
    assert_eq!(handle.forget_pieces(&[2])?, PIECE_LEN as u64);
    let blocks_after = blocks(&path);
    // Reclamation is optional on unsupported platforms/filesystems. Probe a
    // separate file on this filesystem so logical/refetch coverage still runs.
    let probe = tempfile::tempfile_in(client_dir.path())?;
    probe.set_len(PIECE_LEN as u64)?;
    use crate::storage::filesystem::OurFileExt;
    probe.pwrite_all(0, &vec![1u8; PIECE_LEN as usize])?;
    let probe_before = probe.metadata()?.blocks();
    let supported = crate::storage::filesystem::punch_hole(&probe, 0, PIECE_LEN as u64)?;
    if supported && probe.metadata()?.blocks() < probe_before {
        assert!(
            blocks_after + (PIECE_LEN / 512) as u64 <= blocks_before,
            "the piece's blocks were not released: {blocks_before} -> {blocks_after}"
        );
    }
    assert_eq!(std::fs::metadata(&path)?.len(), len_before);
    let without_2: Vec<u32> = all.iter().copied().filter(|p| *p != 2).collect();
    assert_eq!(held(&handle), without_2);
    // Outside the window it stays missing.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(held(&handle), without_2);
    // What is not held is refused, never read back as a hole's zeros.
    assert!(handle.read_piece(2).is_err());
    assert_eq!(handle.read_piece(3)?, &orig[3 * piece..4 * piece]);
    // Forgetting it again forgets nothing.
    assert_eq!(handle.forget_pieces(&[2])?, 0);

    // An open stream at piece 10: it and the next are refused, the rest forgotten.
    {
        handle.set_piece_window(&[0..2, 3..20, 21..PIECES])?;
        let mut stream = handle.clone().stream(0).await?;
        stream.seek(SeekFrom::Start(10 * PIECE_LEN as u64)).await?;
        let err = handle.forget_pieces(&[10, 10, 11, 20]).unwrap_err();
        let refused = err
            .downcast_ref::<PiecesRefused>()
            .with_context(|| format!("not a PiecesRefused: {err:#}"))?;
        assert_eq!(refused.refused, 2);
        assert_eq!(refused.released_bytes, PIECE_LEN as u64);
        assert_eq!(handle.have_pieces_in(10..12), Some(vec![10, 11]));
        assert_eq!(handle.have_pieces_in(20..21), Some(vec![]));
        // The stream still reads its piece.
        let mut buf = vec![0u8; PIECE_LEN as usize];
        stream.read_exact(&mut buf).await?;
        assert!(buf == piece_bytes(&orig, 10..11), "piece 10 differs");
    }

    // Paused too.
    client_session.pause(&handle).await?;
    assert_eq!(handle.forget_pieces(&[30])?, PIECE_LEN as u64);
    assert_eq!(handle.have_pieces_in(30..31), Some(vec![]));
    client_session.unpause(&handle).await?;

    // The window back over everything: the forgotten pieces are fetched again, and
    // read back as the source's bytes, not as the zeros of the hole.
    handle.set_piece_window(&[0..PIECES])?;
    wait_for_held(&handle, &all).await?;
    for range in [1..4, 19..22, 29..32] {
        let got = read_range(&handle, range.clone()).await?;
        assert!(
            got == piece_bytes(&orig, range.clone()),
            "bytes differ in pieces {range:?}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn test_e2e_forget() -> anyhow::Result<()> {
    timeout(Duration::from_secs(60), e2e_forget()).await?
}
