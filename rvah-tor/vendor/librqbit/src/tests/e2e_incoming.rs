//! Incoming connections to a session that listens, on loopback only.
use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, Session, SessionOptions, create_torrent,
    spawn_utils::BlockingSpawner,
};
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

/// The 68 bytes a peer opens with.
fn handshake(info_hash: [u8; 20], peer_id: [u8; 20]) -> Vec<u8> {
    let mut out = vec![19u8];
    out.extend_from_slice(b"BitTorrent protocol");
    out.extend_from_slice(&[0u8; 8]);
    out.extend_from_slice(&info_hash);
    out.extend_from_slice(&peer_id);
    out
}

/// Two peers connect. The second names a torrent the session does not have
/// and is refused. The first, slower to speak, then sends a good handshake:
/// it must be answered without a third connection having to arrive first.
///
/// A refused connection used to switch off the wait for all the others until
/// the next connection came in. Each of those held the session, so a session
/// that was let go with such a connection pending never shut down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_handshake_does_not_stall_the_ones_still_pending() -> anyhow::Result<()> {
    let source = tempfile::tempdir()?;
    std::fs::write(source.path().join("data"), vec![7u8; 64 * 1024])?;
    let torrent = create_torrent(
        source.path(),
        CreateTorrentOptions {
            piece_length: Some(16 * 1024),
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
    let addr = seed.listen_addr().unwrap();

    let mut slow = TcpStream::connect(addr).await?;
    let mut refused = TcpStream::connect(addr).await?;
    // Both are accepted and waiting to be heard from.
    tokio::time::sleep(Duration::from_millis(200)).await;

    refused
        .write_all(&handshake([9u8; 20], [b'R'; 20]))
        .await?;
    let mut reply = [0u8; 68];
    let closed = timeout(Duration::from_secs(5), refused.read(&mut reply)).await??;
    assert_eq!(closed, 0, "a handshake for an unknown torrent is refused");

    slow.write_all(&handshake(torrent.info_hash().0, [b'S'; 20]))
        .await?;
    let answered = timeout(Duration::from_secs(3), slow.read_exact(&mut reply)).await;
    assert!(
        matches!(answered, Ok(Ok(_))),
        "the connection that was still pending was never looked at again: {answered:?}"
    );
    assert_eq!(&reply[1..20], b"BitTorrent protocol");
    assert_eq!(&reply[28..48], &torrent.info_hash().0);
    seed.stop().await;
    Ok(())
}
