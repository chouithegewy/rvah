use std::{collections::HashSet, net::SocketAddr, sync::Arc};

use anyhow::Context;
use buffers::ByteBufOwned;
use futures::{Stream, StreamExt, stream::FuturesUnordered};
use librqbit_core::torrent_metainfo::TorrentMetaV1Info;
use tracing::{Instrument, debug, debug_span};

use crate::{
    peer_connection::PeerConnectionOptions, peer_info_reader, spawn_utils::BlockingSpawner,
    stream_connect::StreamConnector,
};
use librqbit_core::hash_id::Id20;

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum ReadMetainfoResult<Rx> {
    Found {
        info: TorrentMetaV1Info<ByteBufOwned>,
        info_bytes: ByteBufOwned,
        rx: Rx,
        seen: HashSet<SocketAddr>,
    },
    ChannelClosed {
        #[allow(dead_code)]
        seen: HashSet<SocketAddr>,
    },
}

#[allow(clippy::too_many_arguments)]
pub async fn read_metainfo_from_peer_receiver<A: Stream<Item = SocketAddr> + Unpin>(
    peer_id: Id20,
    info_hash: Id20,
    initial_addrs: Vec<SocketAddr>,
    addrs_stream: A,
    peer_connection_options: Option<PeerConnectionOptions>,
    connector: Arc<StreamConnector>,
    client_name_and_version: String,
    max_parallel: usize,
    tunnels: Option<crate::tunnels::TunnelPool>,
) -> ReadMetainfoResult<A> {
    let mut seen = HashSet::<SocketAddr>::new();
    let mut addrs = addrs_stream;

    let semaphore = tokio::sync::Semaphore::new(max_parallel);

    let read_info_guarded = |addr| {
        let semaphore = &semaphore;
        let connector = connector.clone();
        let tunnels = tunnels.clone();
        let client_name_and_version = client_name_and_version.clone();
        async move {
            let token = semaphore.acquire().await?;
            let lease = if let Some(pool) = tunnels.as_ref() {
                loop {
                    let changed = pool.changed.notified();
                    tokio::pin!(changed);
                    changed.as_mut().enable();
                    if let Some(lease) = pool.assign(addr) {
                        break Some(lease);
                    }
                    changed.await;
                }
            } else {
                None
            };
            let peer_id = lease.as_ref().map_or(peer_id, |l| l.peer_id);
            let connector = lease.as_ref().map_or(connector, |l| l.connector.clone());
            let cancel = lease.as_ref().map(|l| l.cancel.clone()).unwrap_or_default();
            let ret = tokio::select! {
                _ = cancel.cancelled() => Err(anyhow::anyhow!("tunnel removed")),
                ret = peer_info_reader::read_metainfo_from_peer(
                addr,
                peer_id,
                info_hash,
                peer_connection_options,
                // This shouldn't be called anyway as we aren't reading/writing to disk, so it's
                // ok not to use a shared one.
                BlockingSpawner::new(1),
                connector,
                client_name_and_version,
            )
            .instrument(debug_span!("read_metainfo_from_peer", ?addr))
            => ret,
            }
            .with_context(|| format!("error reading metainfo from {addr}"));
            drop(token);
            ret
        }
    };

    let mut unordered = FuturesUnordered::new();

    for a in initial_addrs {
        seen.insert(a);
        unordered.push(read_info_guarded(a));
    }

    let mut addrs_completed = false;

    loop {
        if addrs_completed && unordered.is_empty() {
            return ReadMetainfoResult::ChannelClosed { seen };
        }

        tokio::select! {
            done = unordered.next(), if !unordered.is_empty() => {
                match done {
                    Some(Ok((info, info_bytes))) => return ReadMetainfoResult::Found { info, info_bytes, seen, rx: addrs },
                    Some(Err(e)) => {
                        debug!("{:#}", e);
                    },
                    None => unreachable!()
                }
            }

            next_addr = addrs.next(), if !addrs_completed => {
                match next_addr {
                    Some(addr) => {
                        if seen.insert(addr) {
                            unordered.push(read_info_guarded(addr));
                        }
                        continue;
                    },
                    None => {
                        addrs_completed = true;
                    },
                }
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use dht::{DhtBuilder, Id20};
    use librqbit_core::peer_id::generate_peer_id;

    use super::*;
    use std::{
        str::FromStr,
        sync::{Arc, Once},
    };

    static LOG_INIT: Once = Once::new();

    fn init_logging() {
        #[allow(unused_must_use)]
        LOG_INIT.call_once(|| {
            // pretty_env_logger::try_init();
        })
    }

    #[tokio::test]
    #[ignore]
    async fn read_metainfo_from_dht() {
        init_logging();

        let info_hash = Id20::from_str("cab507494d02ebb1178b38f2e9d7be299c86b862").unwrap();
        let dht = DhtBuilder::new().await.unwrap();

        let peer_rx = dht.get_peers(info_hash, None);
        let peer_id = generate_peer_id(b"-xx1234-");
        match read_metainfo_from_peer_receiver(
            peer_id,
            info_hash,
            Vec::new(),
            peer_rx,
            None,
            Arc::new(StreamConnector::new(Default::default()).await.unwrap()),
            crate::client_name_and_version().to_owned(),
            128,
            None,
        )
        .await
        {
            ReadMetainfoResult::Found { info, .. } => dbg!(info),
            ReadMetainfoResult::ChannelClosed { .. } => todo!("should not have happened"),
        };
    }

    // Counts calls and never connects.
    struct HangingConnector {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::PeerConnector for HangingConnector {
        fn connect(
            &self,
            _addr: SocketAddr,
        ) -> futures::future::BoxFuture<'static, std::io::Result<crate::BoxPeerStream>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(futures::future::pending())
        }
    }

    #[tokio::test]
    async fn metadata_attempts_are_limited_by_max_parallel() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let connector = StreamConnector::new(crate::stream_connect::StreamConnectorArgs {
            custom_connector: Some(Arc::new(HangingConnector {
                calls: calls.clone(),
            })),
            ..Default::default()
        })
        .await
        .unwrap();
        let addrs = (1..=10)
            .map(|i| SocketAddr::from(([198, 51, 100, i], 6881)))
            .collect::<Vec<_>>();
        let read = read_metainfo_from_peer_receiver(
            Id20::new([1; 20]),
            Id20::new([2; 20]),
            Vec::new(),
            futures::stream::iter(addrs),
            None,
            Arc::new(connector),
            crate::client_name_and_version().to_owned(),
            3,
            None,
        );
        let _ = tokio::time::timeout(std::time::Duration::from_millis(500), read).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }
    #[tokio::test]
    async fn metadata_attempts_use_all_tunnels_and_respect_their_caps() {
        let pool = crate::tunnels::TunnelPool::new(Some(1), None);
        let mut calls = Vec::new();
        for i in 0..4 {
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            pool.add(crate::TunnelSpec {
                peer_id: Id20::new([i; 20]),
                connector: Arc::new(HangingConnector {
                    calls: count.clone(),
                }),
                tracker_fetch: None,
            })
            .unwrap();
            calls.push(count);
        }
        let addrs = (1..=8)
            .map(|port| SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port)))
            .collect::<Vec<_>>();
        let read = read_metainfo_from_peer_receiver(
            Id20::new([0; 20]),
            Id20::new([1; 20]),
            Vec::new(),
            futures::stream::iter(addrs),
            None,
            Arc::new(StreamConnector::custom(Arc::new(HangingConnector {
                calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }))),
            crate::client_name_and_version().to_owned(),
            8,
            Some(pool.clone()),
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), read)
                .await
                .is_err()
        );
        assert!(
            calls
                .iter()
                .all(|c| c.load(std::sync::atomic::Ordering::SeqCst) == 1)
        );
        assert!(
            pool.stats()
                .iter()
                .all(|s| s.connecting_peers == 0 && s.live_peers == 0)
        );
    }
}
