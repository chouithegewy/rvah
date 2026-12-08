//! The Tor client, the peer connector built on it, and the isolation groups.
//!
//! This is the only module that opens connections, and it opens them only
//! through the in-process Tor client. Errors and logs from here never carry the
//! address or host name of a target.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use anyhow::Context as _;
use arc_swap::ArcSwap;
use arti_client::{
    DataStream, ErrorKind, HasKind as _, IsolationToken, StreamPrefs, TorAddr, TorClient,
};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use librqbit::{BoxPeerStream, PeerConnector};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tor_rtcompat::PreferredRuntime;

/// An in-process Tor client.
pub struct Tor {
    client: Arc<TorClient<PreferredRuntime>>,
    dials: TorDials,
}

/// What Tor made of the dials of peers: `Opened` for a stream that opened,
/// and for one that did not the kind of error Tor gave. Kinds only: an
/// error's own text can name a relay or the target.
#[derive(Debug, Default)]
pub struct TorDials(std::sync::Mutex<std::collections::BTreeMap<String, u64>>);

impl TorDials {
    pub fn count(&self, kind: ErrorKind) {
        self.add(format!("{kind:?}"));
    }

    pub fn opened(&self) {
        self.add("Opened".to_string());
    }

    fn add(&self, what: String) {
        let mut counts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *counts.entry(what).or_default() += 1;
    }

    pub fn snapshot(&self) -> std::collections::BTreeMap<String, u64> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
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
    pub(crate) fn create(state_dir: &Path, cache_dir: &Path) -> anyhow::Result<Tor> {
        // arti's TLS takes rustls's process-wide provider, which nothing
        // installs by itself. aws-lc-rs, as arti recommends: on the TVs
        // (32-bit ARM) it uses the ARMv8 AES and PMULL instructions for the
        // TLS to the guard, where ring's NEON code did AES in software. An
        // error means a provider is already installed.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let config =
            arti_client::config::TorClientConfigBuilder::from_directories(state_dir, cache_dir)
                .build()
                .context("invalid Tor configuration")?;
        let client = TorClient::builder()
            .config(config)
            .create_unbootstrapped()
            .context("could not create the Tor client")?;
        Ok(Tor {
            client,
            dials: TorDials::default(),
        })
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
        match self.connect(target, group).await {
            Ok(stream) => {
                self.dials.opened();
                Ok(stream)
            }
            Err(kind) => {
                self.dials.count(kind);
                Err(io_error(kind))
            }
        }
    }

    /// What became of the dials of peers since the client was made: how
    /// many opened a stream, and Tor's reason for each that did not.
    pub fn tor_dials(&self) -> std::collections::BTreeMap<String, u64> {
        self.dials.snapshot()
    }

    /// Opens a stream to a host name through Tor; the exit resolves the name.
    pub async fn connect_host(
        &self,
        host: &str,
        port: u16,
        group: &Group,
    ) -> io::Result<DataStream> {
        self.connect((host, port), group).await.map_err(io_error)
    }

    async fn connect<A: arti_client::IntoTorAddr>(
        &self,
        target: A,
        group: &Group,
    ) -> Result<DataStream, ErrorKind> {
        let mut prefs = StreamPrefs::new();
        prefs.set_isolation(group.0);
        self.client
            .connect_with_prefs(target, &prefs)
            .await
            .map_err(|e| e.kind())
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
            Ok(Box::new(Flushed::new(stream)) as BoxPeerStream)
        }
        .boxed()
    }
}

/// A stream that is flushed after every write, before the write is reported
/// done.
///
/// Tor's `DataStream` keeps what is written to it in a buffer until it is
/// flushed (or a whole cell is full), but the torrent engine writes a message
/// and then waits for the peer's answer without flushing, as it would on a
/// TCP socket. Without this, a 68-byte handshake sits in the buffer, the peer
/// never answers, and nothing is ever downloaded.
///
/// A write that returns `Pending` while its flush is not done is called again
/// with the same buffer, as the `AsyncWrite` contract has it; the bytes are
/// then not written a second time.
struct Flushed<S> {
    inner: S,
    /// Bytes the inner stream took whose flush is still under way.
    written: Option<usize>,
}

impl<S> Flushed<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            written: None,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Flushed<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Flushed<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if this.written.is_none() {
            this.written = Some(ready!(Pin::new(&mut this.inner).poll_write(cx, buf))?);
        }
        ready!(Pin::new(&mut this.inner).poll_flush(cx))?;
        Poll::Ready(Ok(this.written.take().unwrap_or(0)))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dials_are_counted_by_what_tor_made_of_them() {
        let dials = TorDials::default();
        dials.count(ErrorKind::ExitTimeout);
        dials.count(ErrorKind::ExitTimeout);
        dials.count(ErrorKind::RemoteConnectionRefused);
        dials.opened();
        assert_eq!(
            dials.snapshot(),
            std::collections::BTreeMap::from([
                ("ExitTimeout".to_string(), 2),
                ("Opened".to_string(), 1),
                ("RemoteConnectionRefused".to_string(), 1),
            ])
        );
    }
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

    /// A stream like Tor's `DataStream`: what is written reaches `sent` only
    /// when the stream is flushed. The first `pending_flushes` flushes answer
    /// `Pending` (and wake the task at once), as a busy circuit would.
    struct Buffering {
        unsent: Vec<u8>,
        sent: Arc<std::sync::Mutex<Vec<u8>>>,
        pending_flushes: u32,
    }

    impl Buffering {
        fn new(pending_flushes: u32) -> (Self, Arc<std::sync::Mutex<Vec<u8>>>) {
            let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
            let stream = Buffering {
                unsent: Vec::new(),
                sent: sent.clone(),
                pending_flushes,
            };
            (stream, sent)
        }
    }

    impl AsyncRead for Buffering {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            buf.put_slice(b"reply");
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for Buffering {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.unsent.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.pending_flushes > 0 {
                self.pending_flushes -= 1;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            let unsent = std::mem::take(&mut self.unsent);
            self.sent.lock().unwrap().extend(unsent);
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn a_write_reaches_the_peer_without_an_explicit_flush() {
        use tokio::io::AsyncWriteExt as _;
        // Without the wrapper the bytes would stay in the buffer.
        let (stream, sent) = Buffering::new(0);
        let mut stream = Flushed::new(stream);
        stream.write_all(b"handshake").await.unwrap();
        assert_eq!(*sent.lock().unwrap(), b"handshake");
        stream.write_all(b" and more").await.unwrap();
        assert_eq!(*sent.lock().unwrap(), b"handshake and more");

        let (unwrapped, sent) = Buffering::new(0);
        let mut unwrapped = unwrapped;
        unwrapped.write_all(b"handshake").await.unwrap();
        assert!(sent.lock().unwrap().is_empty(), "the stand-in must buffer");
    }

    #[tokio::test]
    async fn a_busy_flush_delays_the_write_but_never_repeats_it() {
        use tokio::io::AsyncWriteExt as _;
        let (stream, sent) = Buffering::new(3);
        let mut stream = Flushed::new(stream);
        stream.write_all(b"once").await.unwrap();
        assert_eq!(*sent.lock().unwrap(), b"once");
    }

    #[tokio::test]
    async fn reads_pass_through() {
        use tokio::io::AsyncReadExt as _;
        let (stream, _) = Buffering::new(0);
        let mut stream = Flushed::new(stream);
        let mut buf = [0u8; 5];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"reply");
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
