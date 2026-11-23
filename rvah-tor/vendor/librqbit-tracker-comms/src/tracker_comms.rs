use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use backon::ExponentialBuilder;
use backon::Retryable;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::stream::FuturesUnordered;
use tracing::Instrument;
use tracing::debug;
use tracing::debug_span;
use tracing::trace;
use url::Url;

use crate::tracker_comms_http;
use librqbit_core::hash_id::Id20;

/// Performs one tracker request. It receives the complete announce URL (query
/// string included) and returns the raw response body, which the caller parses.
/// Transport, name resolution and timeouts are entirely up to the function.
pub type TrackerFetch =
    Arc<dyn Fn(Url) -> BoxFuture<'static, anyhow::Result<bytes::Bytes>> + Send + Sync>;

pub struct TrackerComms {
    info_hash: Id20,
    peer_id: Id20,
    stats: Box<dyn TorrentStatsProvider>,
    force_tracker_interval: Option<Duration>,
    tx: Sender,
    // This MUST be set as trackers don't work with 0 port.
    announce_port: u16,
    fetch: TrackerFetch,
    key: u32,
}

#[derive(Default)]
pub enum TrackerCommsStatsState {
    #[default]
    None,
    Initializing,
    Paused,
    Live,
}

#[derive(Default)]
pub struct TrackerCommsStats {
    pub uploaded_bytes: u64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub torrent_state: TrackerCommsStatsState,
}

impl TrackerCommsStats {
    pub fn get_left_to_download_bytes(&self) -> u64 {
        let total = self.total_bytes;
        let down = self.downloaded_bytes;
        if total >= down {
            return total - down;
        }
        0
    }

    pub fn is_completed(&self) -> bool {
        self.downloaded_bytes >= self.total_bytes
    }
}

pub trait TorrentStatsProvider: Send + Sync {
    fn get(&self) -> TrackerCommsStats;
}

impl TorrentStatsProvider for () {
    fn get(&self) -> TrackerCommsStats {
        Default::default()
    }
}

type Sender = tokio::sync::mpsc::Sender<SocketAddr>;

enum SupportedTracker {
    Http(Url),
}

impl std::fmt::Debug for SupportedTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupportedTracker::Http(u) => std::fmt::Display::fmt(u, f),
        }
    }
}

impl TrackerComms {
    // TODO: fix too many args
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        info_hash: Id20,
        peer_id: Id20,
        trackers: HashSet<Url>,
        stats: Box<dyn TorrentStatsProvider>,
        force_interval: Option<Duration>,
        announce_port: u16,
        fetch: TrackerFetch,
    ) -> Option<BoxStream<'static, SocketAddr>> {
        let trackers = trackers
            .into_iter()
            .filter_map(|t| match t.scheme() {
                "http" | "https" => Some(SupportedTracker::Http(t)),
                "udp" => {
                    debug!("UDP trackers are not supported, ignoring {}", t);
                    None
                }
                _ => {
                    debug!("unsupported tracker URL: {}", t);
                    None
                }
            })
            .collect::<Vec<_>>();
        if trackers.is_empty() {
            debug!(?info_hash, "trackers list is empty");
            return None;
        }

        tracing::trace!(?trackers);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<SocketAddr>(16);

        let s = async_stream::stream! {
            use futures::StreamExt;
            let comms = Arc::new(Self {
                info_hash,
                peer_id,
                stats,
                force_tracker_interval: force_interval,
                tx,
                announce_port,
                fetch,
                key: rand::random(),
            });
            let mut futures = FuturesUnordered::new();
            for tracker in trackers {
                futures.push(comms.add_tracker(tracker))
            }
            while !(futures.is_empty()) {
                tokio::select! {
                    addr = rx.recv() => {
                        if let Some(addr) = addr {
                            yield addr;
                        }
                    }
                    e = futures.next(), if !futures.is_empty() => {
                        if let Some(Err(e)) = e {
                            debug!("error: {e}");
                        }
                    }
                }
            }
        };

        Some(s.boxed())
    }

    fn add_tracker(
        &self,
        url: SupportedTracker,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + '_ + Send {
        let info_hash = self.info_hash;
        match url {
            SupportedTracker::Http(url) => {
                let span = debug_span!(
                    parent: None,
                    "http_tracker",
                    tracker = %url,
                    info_hash = ?info_hash
                );
                self.task_single_tracker_monitor_http(url).instrument(span)
            }
        }
    }

    async fn task_single_tracker_monitor_http(&self, tracker_url: Url) -> anyhow::Result<()> {
        trace!(url=%tracker_url, "starting monitor");
        let mut event = Some(tracker_comms_http::TrackerRequestEvent::Started);

        loop {
            let interval = (|| self.tracker_one_request_http(&tracker_url, event))
                .retry(
                    ExponentialBuilder::new()
                        .without_max_times()
                        .with_jitter()
                        .with_factor(2.)
                        .with_min_delay(Duration::from_secs(10))
                        .with_max_delay(Duration::from_secs(600)),
                )
                .notify(|err, retry_in| debug!(?retry_in, "error calling tracker: {err:#}"))
                .await
                .context("this shouldn't fail")?;

            event = None;
            let interval = self.force_tracker_interval.unwrap_or(interval);
            debug!("sleeping for {:?} after calling tracker", interval);
            tokio::time::sleep(interval).await;
        }
    }

    async fn tracker_one_request_http(
        &self,
        tracker_url: &Url,
        event: Option<tracker_comms_http::TrackerRequestEvent>,
    ) -> anyhow::Result<Duration> {
        let stats = self.stats.get();
        let request = tracker_comms_http::TrackerRequest {
            info_hash: &self.info_hash,
            peer_id: &self.peer_id,
            port: self.announce_port,
            uploaded: stats.uploaded_bytes,
            downloaded: stats.downloaded_bytes,
            left: stats.get_left_to_download_bytes(),
            compact: true,
            no_peer_id: false,
            event,
            ip: None,
            numwant: None,
            key: Some(self.key),
            trackerid: None,
        };

        let mut url = tracker_url.clone();

        let mut queries = request.as_querystring();
        if let Some(url_query) = url.query() {
            queries.push_str(&format!("&{}", url_query));
        }
        url.set_query(Some(&queries));

        let bytes = (self.fetch)(url).await?;
        if let Ok((error, _)) =
            bencode::from_bytes_with_rest::<tracker_comms_http::TrackerError>(&bytes)
        {
            anyhow::bail!(
                "tracker returned failure. Failure reason: {}",
                error.failure_reason
            )
        };
        let response = bencode::from_bytes_with_rest::<tracker_comms_http::TrackerResponse>(&bytes)
            .map_err(|e| {
                tracing::trace!("error deserializing TrackerResponse: {e:#}");
                e.into_kind()
            })?
            .0;

        for peer in response.iter_peers() {
            self.tx.send(peer).await?;
        }
        Ok(Duration::from_secs(
            response.min_interval.unwrap_or(response.interval),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use std::net::SocketAddrV4;
    use std::sync::Mutex;

    use bytes::Bytes;

    fn ih() -> Id20 {
        Id20::new([1; 20])
    }

    fn pid() -> Id20 {
        Id20::new([2; 20])
    }

    fn urls(urls: &[&str]) -> HashSet<Url> {
        urls.iter().map(|u| u.parse().unwrap()).collect()
    }

    fn stats() -> Box<dyn TorrentStatsProvider> {
        Box::new(())
    }

    /// A compact announce response listing the given IPv4 peers.
    fn bencoded_peers(peers: &[&str]) -> Bytes {
        let mut compact = Vec::new();
        for p in peers {
            let addr: SocketAddrV4 = p.parse().unwrap();
            compact.extend_from_slice(&addr.ip().octets());
            compact.extend_from_slice(&addr.port().to_be_bytes());
        }
        let mut body = format!("d8:intervali1800e5:peers{}:", compact.len()).into_bytes();
        body.extend_from_slice(&compact);
        body.push(b'e');
        body.into()
    }

    /// A fetch that answers every request with `body` and records the URLs.
    fn recording_fetch(body: Bytes) -> (TrackerFetch, Arc<Mutex<Vec<Url>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fetch: TrackerFetch = {
            let seen = seen.clone();
            Arc::new(move |url| {
                seen.lock().unwrap().push(url);
                let body = body.clone();
                async move { Ok(body) }.boxed()
            })
        };
        (fetch, seen)
    }

    fn noop_fetch() -> TrackerFetch {
        Arc::new(|_| async { anyhow::bail!("no fetch in this test") }.boxed())
    }

    #[tokio::test]
    async fn udp_trackers_are_ignored() {
        let (fetch, seen) = recording_fetch(bencoded_peers(&["198.51.100.4:51413"]));
        let rx = TrackerComms::start(
            ih(),
            pid(),
            urls(&[
                "udp://t.example:1337/announce",
                "http://t.example:1337/announce",
            ]),
            stats(),
            None,
            0,
            fetch,
        )
        .unwrap();
        let first = rx.take(1).collect::<Vec<_>>().await;
        assert_eq!(first, vec!["198.51.100.4:51413".parse().unwrap()]);
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|u: &Url| u.scheme() == "http")
        );
    }

    #[tokio::test]
    async fn only_udp_trackers_means_no_trackers() {
        assert!(
            TrackerComms::start(
                ih(),
                pid(),
                urls(&["udp://t.example:1337"]),
                stats(),
                None,
                0,
                noop_fetch()
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn fetch_gets_the_full_announce_url() {
        let (fetch, seen) = recording_fetch(bencoded_peers(&["203.0.113.9:6881"]));
        let rx = TrackerComms::start(
            ih(),
            pid(),
            urls(&["https://t.example/announce?passkey=abc"]),
            stats(),
            None,
            6881,
            fetch,
        )
        .unwrap();
        let first = rx.take(1).collect::<Vec<SocketAddr>>().await;
        assert_eq!(first, vec!["203.0.113.9:6881".parse().unwrap()]);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let url = &seen[0];
        assert_eq!(url.host_str(), Some("t.example"));
        assert_eq!(url.path(), "/announce");
        let query = url.query().unwrap();
        assert!(query.contains("info_hash="), "{query}");
        assert!(query.contains("port=6881"), "{query}");
        assert!(query.contains("passkey=abc"), "{query}");
    }

    #[test]
    fn the_crate_has_no_udp_socket_code() {
        // Built with concat! so that this file does not match itself.
        let needles = [
            concat!("Udp", "Socket"),
            concat!("lookup", "_host"),
            concat!("tokio", "::net"),
            concat!("tracker_comms", "_udp"),
        ];
        for (name, src) in [
            ("lib.rs", include_str!("lib.rs")),
            ("tracker_comms.rs", include_str!("tracker_comms.rs")),
            (
                "tracker_comms_http.rs",
                include_str!("tracker_comms_http.rs"),
            ),
        ] {
            for needle in needles {
                assert!(!src.contains(needle), "{name} contains {needle}");
            }
        }
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = std::fs::read_dir(src_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        files.sort();
        assert_eq!(
            files,
            ["lib.rs", "tracker_comms.rs", "tracker_comms_http.rs"]
        );
    }
}
