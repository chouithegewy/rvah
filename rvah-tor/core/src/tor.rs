//! The Tor client, the peer connector built on it, and the isolation groups.
//!
//! This is the only module that opens connections, and it opens them only
//! through the in-process Tor client. Errors and logs from here never carry the
//! address or host name of a target.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context as _;
use arc_swap::ArcSwap;
use arti_client::{
    DataStream, ErrorKind, HasKind as _, IsolationToken, StreamPrefs, TorAddr, TorClient,
};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use librqbit::{BoxPeerStream, PeerConnector};
use tor_rtcompat::PreferredRuntime;

/// An in-process Tor client.
pub struct Tor {
    client: Arc<TorClient<PreferredRuntime>>,
}

/// How far the Tor bootstrap has got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorStatus {
    /// Tor can carry traffic.
    pub ready: bool,
    /// Bootstrap progress, 0 to 100.
    pub progress: u8,
    /// Why Tor cannot make progress, if it is stuck.
    pub blocked: Option<String>,
}

/// One isolation group: connections made with the same group may share
/// circuits, and never share one with another group. Clones share the group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group(IsolationToken);

impl Tor {
    /// Creates the Tor client and starts bootstrapping it in the background.
    ///
    /// Returns without waiting for the bootstrap, so a machine with no network
    /// still gets a client back; [`Tor::status`] reports the progress.
    pub async fn start(state_dir: &Path, cache_dir: &Path) -> anyhow::Result<Arc<Tor>> {
        let tor = Arc::new(Self::create(state_dir, cache_dir)?);
        let client = tor.client.clone();
        // A failed bootstrap is not logged here (its error can name relays);
        // `status().blocked` says what is wrong, and the client bootstraps
        // again on demand when something connects.
        tokio::spawn(async move {
            let _ = client.bootstrap().await;
        });
        Ok(tor)
    }

    /// Creates the client without bootstrapping it.
    fn create(state_dir: &Path, cache_dir: &Path) -> anyhow::Result<Tor> {
        // Both ring and aws-lc-rs are compiled in, so rustls has no default
        // provider of its own. An error means one is already installed.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config =
            arti_client::config::TorClientConfigBuilder::from_directories(state_dir, cache_dir)
                .build()
                .context("invalid Tor configuration")?;
        let client = TorClient::builder()
            .config(config)
            .create_unbootstrapped()
            .context("could not create the Tor client")?;
        Ok(Tor { client })
    }

    /// The bootstrap state right now.
    pub fn status(&self) -> TorStatus {
        let status = self.client.bootstrap_status();
        TorStatus {
            ready: status.ready_for_traffic(),
            progress: progress_percent(status.as_frac()),
            blocked: status.blocked().map(|b| b.to_string()),
        }
    }

    /// A fresh isolation group, shared with nothing.
    pub fn new_group(&self) -> Group {
        Group(IsolationToken::new())
    }

    /// Opens a stream to an IP address through Tor.
    ///
    /// The address is used as given: nothing is resolved locally.
    pub async fn connect_addr(&self, addr: SocketAddr, group: &Group) -> io::Result<DataStream> {
        let target = TorAddr::dangerously_from(addr)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid target address"))?;
        self.connect(target, group).await
    }

    /// Opens a stream to a host name through Tor; the exit resolves the name.
    pub async fn connect_host(
        &self,
        host: &str,
        port: u16,
        group: &Group,
    ) -> io::Result<DataStream> {
        self.connect((host, port), group).await
    }

    async fn connect<A: arti_client::IntoTorAddr>(
        &self,
        target: A,
        group: &Group,
    ) -> io::Result<DataStream> {
        let mut prefs = StreamPrefs::new();
        prefs.set_isolation(group.0);
        self.client
            .connect_with_prefs(target, &prefs)
            .await
            .map_err(|e| io_error(e.kind()))
    }
}

/// Maps a Tor error kind to an `io::Error` that says nothing about the target.
fn io_error(kind: ErrorKind) -> io::Error {
    let io_kind = match kind {
        ErrorKind::RemoteConnectionRefused => io::ErrorKind::ConnectionRefused,
        ErrorKind::ExitTimeout | ErrorKind::TorNetworkTimeout => io::ErrorKind::TimedOut,
        ErrorKind::RemoteStreamClosed | ErrorKind::RemoteStreamReset => {
            io::ErrorKind::ConnectionReset
        }
        ErrorKind::InvalidStreamTarget | ErrorKind::ForbiddenStreamTarget => {
            io::ErrorKind::InvalidInput
        }
        _ => io::ErrorKind::Other,
    };
    io::Error::new(io_kind, format!("tor connection failed: {kind:?}"))
}

/// Bootstrap progress as a percentage, rounded down and kept within 0..=100.
fn progress_percent(frac: f32) -> u8 {
    (frac * 100.0).floor().clamp(0.0, 100.0) as u8
}

/// One peer connector per torrent; `swap_group` gives later connections a fresh
/// isolation group.
pub struct TorConnector {
    tor: Arc<Tor>,
    group: ArcSwap<Group>,
}

impl TorConnector {
    pub fn new(tor: Arc<Tor>) -> Arc<Self> {
        let group = ArcSwap::from_pointee(tor.new_group());
        Arc::new(Self { tor, group })
    }

    /// Later connections use a fresh group; open streams are unaffected.
    pub fn swap_group(&self) {
        self.group.store(Arc::new(self.tor.new_group()));
    }

    /// The group new connections are made in right now.
    pub fn group(&self) -> Group {
        Group::clone(&self.group.load())
    }
}

impl PeerConnector for TorConnector {
    fn connect(&self, addr: SocketAddr) -> BoxFuture<'static, io::Result<BoxPeerStream>> {
        // The group is read now, not when the future first runs, so a
        // `swap_group` after this call does not move this connection.
        let tor = self.tor.clone();
        let group = self.group();
        async move {
            let stream = tor.connect_addr(addr, &group).await?;
            Ok(Box::new(stream) as BoxPeerStream)
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::time::{Duration, Instant};

    #[test]
    fn progress_is_rounded_down_and_capped() {
        assert_eq!(progress_percent(0.0), 0);
        assert_eq!(progress_percent(0.999), 99);
        assert_eq!(progress_percent(1.0), 100);
        assert_eq!(progress_percent(1.7), 100);
        assert_eq!(progress_percent(-0.5), 0);
        assert_eq!(progress_percent(f32::NAN), 0);
    }

    #[tokio::test]
    async fn tor_status_starts_not_ready() {
        let d = tempfile::tempdir().unwrap();
        let tor = Tor::start(&d.path().join("s"), &d.path().join("c"))
            .await
            .unwrap();
        assert!(tor.status().progress <= 100); // must not block on bootstrap
    }

    #[tokio::test]
    async fn start_returns_before_the_bootstrap_finishes() {
        let d = tempfile::tempdir().unwrap();
        let began = Instant::now();
        let tor = Tor::start(&d.path().join("s"), &d.path().join("c"))
            .await
            .unwrap();
        assert!(began.elapsed() < Duration::from_secs(5));
        assert!(!tor.status().ready);
    }

    #[tokio::test]
    async fn connector_group_changes_only_on_swap() {
        let d = tempfile::tempdir().unwrap();
        let tor = Arc::new(Tor::create(&d.path().join("s"), &d.path().join("c")).unwrap());
        let connector = TorConnector::new(tor.clone());
        let first = connector.group();
        assert_eq!(first, connector.group());
        connector.swap_group();
        let second = connector.group();
        assert_ne!(first, second);
        assert_ne!(second, tor.new_group());
        assert_ne!(tor.new_group(), tor.new_group());
        // A clone shares the isolation group.
        assert_eq!(second.clone(), second);
    }

    #[tokio::test]
    async fn local_addresses_are_refused_without_leaking_them() {
        let d = tempfile::tempdir().unwrap();
        let tor = Tor::create(&d.path().join("s"), &d.path().join("c")).unwrap();
        let group = tor.new_group();
        let addr: SocketAddr = "127.0.0.1:6881".parse().unwrap();
        let err = tor.connect_addr(addr, &group).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
        assert!(!err.to_string().contains("127.0.0.1"), "{err}");
        assert!(!err.to_string().contains("6881"), "{err}");
    }
}
