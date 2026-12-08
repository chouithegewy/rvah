use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, bail};
use futures::future::BoxFuture;
use librqbit_dualstack_sockets::ConnectOpts;
use librqbit_utp::{BindDevice, UtpSocketUdp};
use serde::Serialize;
use tracing::debug;

use crate::{
    Error, PeerConnectionOptions, Result,
    type_aliases::{BoxAsyncReadVectored, BoxAsyncWrite},
    vectored_traits::AsyncReadVectoredIntoCompat,
};

#[derive(Debug, Clone, Copy, Serialize)]
pub enum ConnectionKind {
    #[serde(rename = "tcp")]
    Tcp,
    #[serde(rename = "utp")]
    Utp,
    #[serde(rename = "socks")]
    Socks,
}

impl std::fmt::Display for ConnectionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectionKind::Tcp => f.write_str("tcp"),
            ConnectionKind::Utp => f.write_str("uTP"),
            ConnectionKind::Socks => f.write_str("socks"),
        }
    }
}

/// Opens outgoing peer connections on behalf of the engine.
///
/// When set in [`ConnectionOptions::custom_connector`], every outgoing peer
/// connection goes through it. TCP, uTP and SOCKS are never tried, not even
/// after the connector fails.
pub trait PeerConnector: Send + Sync + 'static {
    fn connect(&self, addr: SocketAddr) -> BoxFuture<'static, std::io::Result<BoxPeerStream>>;
}

pub type BoxPeerStream = Box<dyn PeerStream>;

pub trait PeerStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> PeerStream for T {}

impl std::fmt::Debug for dyn PeerConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dyn PeerConnector")
    }
}

pub struct ConnectionOptions {
    // socks5://[username:password@]host:port
    // If set, all outgoing connections will go through the proxy over TCP.
    pub proxy_url: Option<String>,
    // TCP outgoing connections are enabled by default
    pub enable_tcp: bool,
    pub peer_opts: Option<PeerConnectionOptions>,
    // If set, all outgoing peer connections go through it, and nothing else
    // (no TCP, uTP or SOCKS) is attempted, even if it fails.
    pub custom_connector: Option<Arc<dyn PeerConnector>>,
}

impl Default for ConnectionOptions {
    fn default() -> Self {
        Self {
            enable_tcp: true,
            proxy_url: None,
            peer_opts: None,
            custom_connector: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SocksProxyConfig {
    pub host: String,
    pub port: u16,
    pub username_password: Option<(String, String)>,
}

#[derive(Default, Debug, Clone)]
pub(crate) struct StreamConnectorArgs {
    pub enable_tcp: bool,
    pub socks_proxy_config: Option<SocksProxyConfig>,
    pub utp_socket: Option<Arc<UtpSocketUdp>>,
    pub bind_device: Option<BindDevice>,
    pub ipv4_only: bool,
    pub custom_connector: Option<Arc<dyn PeerConnector>>,
}

impl SocksProxyConfig {
    /// socks5h:// resolves hostnames via the proxy; socks5:// resolves them locally.
    pub fn parse(url: &str) -> anyhow::Result<Self> {
        let url = ::url::Url::parse(url).context("invalid proxy URL")?;
        match url.scheme() {
            "socks5" | "socks5h" => {}
            other => anyhow::bail!("unsupported proxy URL scheme \"{other}\""),
        }
        let host = url.host_str().context("missing host")?;
        let port = url.port().context("missing port")?;
        let up = url
            .password()
            .map(|p| (url.username().to_owned(), p.to_owned()));
        Ok(Self {
            host: host.to_owned(),
            port,
            username_password: up,
        })
    }

    async fn connect(
        &self,
        addr: SocketAddr,
    ) -> tokio_socks::Result<(
        impl tokio::io::AsyncRead + Unpin + 'static,
        impl tokio::io::AsyncWrite + Unpin + 'static,
    )> {
        let proxy_addr = (self.host.as_str(), self.port);

        let stream = if let Some((username, password)) = self.username_password.as_ref() {
            tokio_socks::tcp::Socks5Stream::connect_with_password(
                proxy_addr,
                addr,
                username.as_str(),
                password.as_str(),
            )
            .await?
        } else {
            tokio_socks::tcp::Socks5Stream::connect(proxy_addr, addr).await?
        };

        Ok(tokio::io::split(stream))
    }
}

gen_stats!(SingleStatAtomic SingleStatSnapshot, [
    attempts u64,
    successes u64,
    errors u64
], []);
gen_stats!(PerFamilyAtomic PerFamilySnapshot, [], [
    v4 SingleStatAtomic SingleStatSnapshot,
    v6 SingleStatAtomic SingleStatSnapshot
]);
gen_stats!(ConnectStatsAtomic ConnectStatsSnapshot, [], [
    socks PerFamilyAtomic PerFamilySnapshot,
    tcp PerFamilyAtomic PerFamilySnapshot,
    utp PerFamilyAtomic PerFamilySnapshot
]);

#[derive(Debug)]
pub(crate) struct StreamConnector {
    proxy_config: Option<SocksProxyConfig>,
    enable_tcp: bool,
    bind_device: Option<BindDevice>,
    utp_socket: Option<Arc<librqbit_utp::UtpSocketUdp>>,
    stats: ConnectStatsAtomic,
    ipv4_only: bool,
    custom_connector: Option<Arc<dyn PeerConnector>>,
}

impl StreamConnector {
    // An explicitly supplied tunnel never falls back to a native transport.
    pub(crate) fn custom(connector: Arc<dyn PeerConnector>) -> Self {
        Self {
            proxy_config: None,
            enable_tcp: false,
            bind_device: None,
            utp_socket: None,
            stats: Default::default(),
            ipv4_only: false,
            custom_connector: Some(connector),
        }
    }

    pub async fn new(config: StreamConnectorArgs) -> anyhow::Result<Self> {
        #[allow(clippy::single_match)]
        match (
            config.socks_proxy_config.is_some(),
            config.enable_tcp,
            config.utp_socket.is_some(),
            config.custom_connector.is_some(),
        ) {
            (false, false, false, false) => {
                bail!("no way to connect to peers, enable TCP, uTP or socks proxy")
            }
            _ => {
                // TODO: maybe validate other combinations. For now there's no way to disable TCP
            }
        }

        Ok(Self {
            proxy_config: config.socks_proxy_config,
            enable_tcp: config.enable_tcp,
            utp_socket: config.utp_socket,
            bind_device: config.bind_device,
            stats: Default::default(),
            ipv4_only: config.ipv4_only,
            custom_connector: config.custom_connector,
        })
    }

    fn get_stat(&self, kind: ConnectionKind, is_v6: bool) -> &SingleStatAtomic {
        let stat = match kind {
            ConnectionKind::Tcp => &self.stats.tcp,
            ConnectionKind::Utp => &self.stats.utp,
            ConnectionKind::Socks => &self.stats.socks,
        };
        if is_v6 { &stat.v6 } else { &stat.v4 }
    }

    async fn with_stat<R, E>(
        &self,
        kind: ConnectionKind,
        is_v6: bool,
        fut: impl Future<Output = std::result::Result<R, E>>,
    ) -> std::result::Result<R, E> {
        let stat = self.get_stat(kind, is_v6);
        stat.attempts(1);
        fut.await
            .inspect(|_| stat.successes(1))
            .inspect_err(|_| stat.errors(1))
    }

    async fn tcp_connect(
        &self,
        addr: SocketAddr,
    ) -> librqbit_dualstack_sockets::Result<tokio::net::TcpStream> {
        self.with_stat(
            ConnectionKind::Tcp,
            addr.is_ipv6(),
            librqbit_dualstack_sockets::tcp_connect(
                addr,
                ConnectOpts {
                    // Setting source port doesn't work with cloudflare warp on linux
                    // source_port: self.tcp_source_port,
                    source_port: None,
                    bind_device: self.bind_device.as_ref(),
                },
            ),
        )
        .await
    }

    pub fn stats(&self) -> &ConnectStatsAtomic {
        &self.stats
    }

    pub async fn connect(
        &self,
        addr: SocketAddr,
    ) -> Result<(ConnectionKind, BoxAsyncReadVectored, BoxAsyncWrite)> {
        if addr.port() == 0 {
            return Err(Error::Anyhow(anyhow::anyhow!(
                "invalid peer address (port 0): {}",
                addr
            )));
        }

        if self.ipv4_only && addr.is_ipv6() {
            return Err(Error::Anyhow(anyhow::anyhow!(
                "ipv6 disabled, skipping connection to {}",
                addr
            )));
        }

        // A custom connector is the only way out when it is set. Both outcomes
        // return, so a failure can never fall through to TCP, uTP or SOCKS.
        if let Some(custom) = self.custom_connector.as_ref() {
            let stream = self
                .with_stat(ConnectionKind::Socks, addr.is_ipv6(), custom.connect(addr))
                .await
                .map_err(|e| {
                    Error::Anyhow(anyhow::anyhow!(
                        "error connecting through custom connector: {e}"
                    ))
                })?;
            debug!(?addr, "connected through custom connector");
            let (r, w) = tokio::io::split(stream);
            return Ok((
                ConnectionKind::Socks,
                Box::new(r.into_vectored_compat()),
                Box::new(w),
            ));
        }

        if let Some(proxy) = self.proxy_config.as_ref() {
            let (r, w) = self
                .with_stat(ConnectionKind::Socks, addr.is_ipv6(), proxy.connect(addr))
                .await?;
            debug!(?addr, "connected through SOCKS5");
            return Ok((
                ConnectionKind::Socks,
                Box::new(r.into_vectored_compat()),
                Box::new(w),
            ));
        }

        // Try to connect over TCP first. If in 1 second we haven't connected, try uTP also (if configured).
        // Whoever connects first wins.
        let tcp_connect = async {
            if !self.enable_tcp {
                return Ok(None);
            }
            let conn = self.tcp_connect(addr).await?;
            debug!(?addr, "connected over TCP");
            Ok::<_, librqbit_dualstack_sockets::Error>(Some(conn))
        };

        let tcp_failed_notify = tokio::sync::Notify::new();

        let utp_connect = async {
            let sock = match self.utp_socket.as_ref() {
                Some(sock) => sock,
                None => return Ok(None),
            };

            // Give TCP priority as it's more mature and simpler.
            if self.enable_tcp {
                // wait until either 1 second has passed or TCP failed.
                tokio::select! {
                    _ = tcp_failed_notify.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
            }

            let conn = self
                .with_stat(ConnectionKind::Utp, addr.is_ipv6(), sock.connect(addr))
                .await?;

            debug!(?addr, "connected over uTP");
            Ok(Some(conn))
        };

        tokio::pin!(tcp_connect);
        tokio::pin!(utp_connect);

        let mut tcp_err: Option<Option<librqbit_dualstack_sockets::Error>> = None;
        let mut utp_err: Option<Option<librqbit_utp::Error>> = None;

        // wait until all fail, or one succeeds.
        loop {
            if let (Some(tcp), Some(utp)) = (tcp_err.as_mut(), utp_err.as_mut()) {
                match (tcp.take(), utp.take()) {
                    (Some(tcp), Some(utp)) => return Err(Error::Connect { tcp, utp }),
                    (Some(tcp), None) => return Err(Error::TcpConnect(tcp)),
                    (None, Some(utp)) => return Err(Error::UtpConnect(utp)),
                    (None, None) => return Err(Error::ConnectDisabled),
                }
            }
            tokio::select! {
                tcp_res = &mut tcp_connect, if tcp_err.is_none() => {
                    match tcp_res {
                        Ok(Some(stream)) => {
                            let (r, w) = stream.into_split();
                            return Ok((ConnectionKind::Tcp, Box::new(r), Box::new(w)));
                        },
                        Ok(None) => {
                            tcp_err = Some(None);
                            tcp_failed_notify.notify_waiters();
                        }
                        Err(e) => {
                            tcp_err = Some(Some(e));
                            tcp_failed_notify.notify_waiters();
                        }
                    }
                },
                utp_res = &mut utp_connect, if utp_err.is_none() => {
                    match utp_res {
                        Ok(Some(stream)) => {
                            let (r, w) = stream.split();
                            return Ok((ConnectionKind::Utp, Box::new(r), Box::new(w)));
                        },
                        Ok(None) => {
                            utp_err = Some(None);
                        }
                        Err(e) => {
                            utp_err = Some(Some(e));
                        }
                    }
                },
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_socks5() {
        let c = SocksProxyConfig::parse("socks5://myhost:1234").unwrap();
        assert_eq!(c.host, "myhost");
        assert_eq!(c.port, 1234);
        assert_eq!(c.username_password, None);
    }

    #[test]
    fn test_parse_socks5h() {
        let c = SocksProxyConfig::parse("socks5h://myhost:1234").unwrap();
        assert_eq!(c.host, "myhost");
        assert_eq!(c.port, 1234);
    }

    #[test]
    fn test_parse_with_password() {
        let c = SocksProxyConfig::parse("socks5h://user:pass@myhost:1234").unwrap();
        assert_eq!(c.host, "myhost");
        assert_eq!(c.port, 1234);
        assert_eq!(
            c.username_password,
            Some(("user".to_owned(), "pass".to_owned()))
        );
    }

    #[test]
    fn test_parse_rejects_other_schemes() {
        for url in [
            "http://myhost:1234",
            "socks4://myhost:1234",
            "socks4a://myhost:1234",
        ] {
            assert!(SocksProxyConfig::parse(url).is_err(), "should reject {url}");
        }
    }

    #[test]
    fn test_parse_rejects_garbage() {
        assert!(SocksProxyConfig::parse("not a url").is_err());
        assert!(SocksProxyConfig::parse("socks5://").is_err());
    }

    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use futures::{FutureExt, future::BoxFuture};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    // Hands out one end of a `tokio::io::duplex` per call and keeps the other
    // end, so that a test can talk to the "peer".
    struct DuplexConnector {
        calls: Arc<AtomicUsize>,
        peer_ends: Arc<Mutex<Vec<DuplexStream>>>,
    }

    impl PeerConnector for DuplexConnector {
        fn connect(&self, _addr: SocketAddr) -> BoxFuture<'static, std::io::Result<BoxPeerStream>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let (ours, theirs) = tokio::io::duplex(1024);
            self.peer_ends.lock().unwrap().push(theirs);
            Box::pin(async move { Ok(Box::new(ours) as BoxPeerStream) })
        }
    }

    struct FailingConnector;

    impl PeerConnector for FailingConnector {
        fn connect(&self, _addr: SocketAddr) -> BoxFuture<'static, std::io::Result<BoxPeerStream>> {
            Box::pin(async {
                Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "tunnel refused",
                ))
            })
        }
    }

    fn counting_duplex_connector() -> (Arc<dyn PeerConnector>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let connector = DuplexConnector {
            calls: calls.clone(),
            peer_ends: Default::default(),
        };
        (Arc::new(connector), calls)
    }

    fn failing_connector() -> Arc<dyn PeerConnector> {
        Arc::new(FailingConnector)
    }

    // Builds the connector the way `Session` does, from `ConnectionOptions`.
    fn connector_with(opts: ConnectionOptions) -> StreamConnector {
        StreamConnector::new(StreamConnectorArgs {
            enable_tcp: opts.enable_tcp,
            custom_connector: opts.custom_connector,
            ..Default::default()
        })
        .now_or_never()
        .expect("StreamConnector::new does not wait")
        .unwrap()
    }

    #[tokio::test]
    async fn custom_connector_is_used_for_every_connect() {
        // connector counts calls and returns one end of tokio::io::duplex
        let (c, calls) = counting_duplex_connector();
        let sc = connector_with(ConnectionOptions {
            custom_connector: Some(c),
            enable_tcp: false,
            ..Default::default()
        });
        let _ = sc
            .connect("203.0.113.7:6881".parse().unwrap())
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn custom_connector_error_is_not_retried_over_tcp() {
        let sc = connector_with(ConnectionOptions {
            custom_connector: Some(failing_connector()),
            enable_tcp: true,
            ..Default::default()
        });
        // `.err().unwrap()`, not `unwrap_err()`: the boxed streams are not `Debug`.
        let err = sc
            .connect("127.0.0.1:1".parse().unwrap())
            .await
            .err()
            .unwrap();
        assert!(format!("{err:#}").contains("custom connector")); // not a TCP "connection refused"
    }

    #[tokio::test]
    async fn custom_connector_error_makes_no_tcp_attempt() {
        // Something is listening on the address, so a fallback to TCP would
        // be seen as an incoming connection.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sc = connector_with(ConnectionOptions {
            custom_connector: Some(failing_connector()),
            enable_tcp: true,
            ..Default::default()
        });
        let err = sc
            .connect(listener.local_addr().unwrap())
            .await
            .err()
            .unwrap();
        assert!(format!("{err:#}").contains("custom connector"));
        let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(accepted.is_err(), "the listener saw a direct connection");
    }

    #[tokio::test]
    async fn custom_connector_stream_carries_bytes_both_ways() {
        use crate::vectored_traits::AsyncReadVectoredExt;

        let calls = Arc::new(AtomicUsize::new(0));
        let peer_ends = Arc::new(Mutex::new(Vec::new()));
        let sc = connector_with(ConnectionOptions {
            custom_connector: Some(Arc::new(DuplexConnector {
                calls: calls.clone(),
                peer_ends: peer_ends.clone(),
            })),
            enable_tcp: false,
            ..Default::default()
        });

        let (kind, mut r, mut w) = sc
            .connect("203.0.113.7:6881".parse().unwrap())
            .await
            .unwrap();
        assert!(matches!(kind, ConnectionKind::Socks));
        let mut theirs = peer_ends.lock().unwrap().pop().unwrap();

        w.write_all(b"hello").await.unwrap();
        let mut buf = [0u8; 5];
        theirs.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello");

        theirs.write_all(b"world").await.unwrap();
        let mut buf = [0u8; 5];
        let mut got = 0;
        while got < buf.len() {
            let mut slices = [std::io::IoSliceMut::new(&mut buf[got..])];
            let n = r.read_vectored(&mut slices).await.unwrap();
            assert_ne!(n, 0, "stream ended early");
            got += n;
        }
        assert_eq!(&buf, b"world");

        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
