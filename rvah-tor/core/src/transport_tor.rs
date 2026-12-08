//! The engine's [`Transport`] over Tor: peers and trackers both go through the
//! in-process Tor client, in one isolation group at a time.
//!
//! Nothing here opens a socket or resolves a name; it only hands the engine
//! the connector and tracker-fetch function that already do it through Tor.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use librqbit::{PeerConnector, TrackerFetch};
use url::Url;

use crate::engine::Transport;
use crate::tor::{Group, Tor, TorConnector};
use crate::tor_http::tor_http_get;

/// How long one tracker request may take, circuit building included.
const TRACKER_TIMEOUT: Duration = Duration::from_secs(45);

/// A [`Transport`] on one Tor client.
///
/// Tracker requests and peer connections share one isolation group at a time,
/// and [`Transport::swap_group`] moves both to a fresh group. That is the "one
/// peer id and one Tor isolation group per torrent" rule, as long as the
/// engine holds one torrent: this transport has a single group, so every
/// torrent in the same engine shares it. The command line runs one torrent,
/// so that is fine here; the app decides whether to give each torrent its own
/// transport.
pub struct TorTransport {
    tor: Arc<Tor>,
    connector: Arc<TorConnector>,
}

impl TorTransport {
    pub fn new(tor: Arc<Tor>) -> Arc<Self> {
        let connector = TorConnector::new(tor.clone());
        Arc::new(Self { tor, connector })
    }

    /// The isolation group new connections and tracker requests use now.
    pub fn group(&self) -> Group {
        self.connector.group()
    }
}

impl Transport for TorTransport {
    fn new_tunnel(&self) -> librqbit::TunnelSpec {
        let connector = TorConnector::new(self.tor.clone());
        let group = connector.group();
        let tor = self.tor.clone();
        let fetch = tracker_fetch_in_group(
            move || group.clone(),
            move |url, group| {
                let tor = tor.clone();
                async move { tor_http_get(&tor, &url, &group, TRACKER_TIMEOUT).await }.boxed()
            },
        );
        librqbit::TunnelSpec {
            peer_id: librqbit::generate_azereus_style(*b"qB", (5, 0, 4, 0)),
            connector,
            tracker_fetch: Some(fetch),
        }
    }
    fn connector(&self) -> Arc<dyn PeerConnector> {
        self.connector.clone()
    }

    fn tor_dials(&self) -> std::collections::BTreeMap<String, u64> {
        self.tor.tor_dials()
    }

    fn tracker_fetch(&self) -> TrackerFetch {
        let tor = self.tor.clone();
        let connector = self.connector.clone();
        tracker_fetch_in_group(
            move || connector.group(),
            move |url, group| {
                let tor = tor.clone();
                async move { tor_http_get(&tor, &url, &group, TRACKER_TIMEOUT).await }.boxed()
            },
        )
    }

    fn swap_group(&self) {
        self.connector.swap_group();
    }

    fn ready(&self) -> (bool, u8) {
        let status = self.tor.status();
        (status.ready, status.progress)
    }
}

/// A tracker-fetch function that reads the current group when it is called,
/// not when the transport made it, so a swap reaches the later requests.
fn tracker_fetch_in_group(
    group: impl Fn() -> Group + Send + Sync + 'static,
    get: impl Fn(Url, Group) -> BoxFuture<'static, anyhow::Result<Bytes>> + Send + Sync + 'static,
) -> TrackerFetch {
    Arc::new(move |url| get(url, group()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;

    fn offline_transport() -> (tempfile::TempDir, Arc<TorTransport>) {
        let d = tempfile::tempdir().unwrap();
        let tor = Tor::create(&d.path().join("s"), &d.path().join("c")).unwrap();
        (d, TorTransport::new(Arc::new(tor)))
    }

    #[tokio::test]
    async fn a_tor_that_has_not_bootstrapped_is_not_ready() {
        let (_d, transport) = offline_transport();
        let began = Instant::now();
        let (ready, progress) = transport.ready();
        assert!(!ready);
        assert_eq!(progress, 0);
        assert!(began.elapsed() < Duration::from_secs(1), "ready() blocked");
    }

    #[tokio::test]
    async fn swap_group_moves_the_connector_and_the_trackers() {
        let (_d, transport) = offline_transport();
        let first = transport.group();
        assert_eq!(first, transport.group());
        transport.swap_group();
        assert_ne!(first, transport.group());
    }

    #[tokio::test]
    async fn every_tracker_request_reads_the_group_at_call_time() {
        let (_d, transport) = offline_transport();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fetch = {
            let (connector, seen) = (transport.connector.clone(), seen.clone());
            tracker_fetch_in_group(
                move || connector.group(),
                move |_url, group| {
                    seen.lock().unwrap().push(group);
                    async { Ok(Bytes::new()) }.boxed()
                },
            )
        };
        let url: Url = "http://tracker.invalid/announce".parse().unwrap();
        let before = transport.group();
        fetch(url.clone()).await.unwrap();
        fetch(url.clone()).await.unwrap();
        transport.swap_group();
        let after = transport.group();
        fetch(url).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), [before.clone(), before, after]);
    }

    #[tokio::test]
    async fn a_tracker_request_that_cannot_be_made_fails_without_the_host() {
        let (_d, transport) = offline_transport();
        let fetch = transport.tracker_fetch();
        // A scheme the Tor HTTP client refuses: no network is involved.
        let url: Url = "udp://secret-tracker.invalid:6969/announce"
            .parse()
            .unwrap();
        let err = fetch(url).await.unwrap_err();
        assert!(!format!("{err:#}").contains("secret-tracker"), "{err:#}");
    }
}
