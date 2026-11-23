//! A small HTTP GET over a Tor stream, for tracker requests.
//!
//! HTTP/1.1 with `Connection: close`; redirects are not followed, the body is
//! capped and the whole request runs under one timeout. Errors never include
//! the host name.

use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Empty, Limited};
use hyper::Request;
use hyper::header::{CONNECTION, HOST, USER_AGENT};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use url::Url;

use crate::tor::{Group, Tor};

/// The largest response body accepted.
const MAX_BODY: usize = 1024 * 1024;

/// What trackers expect to see; a common torrent client.
const CLIENT_NAME: &str = "qBittorrent/4.6.7";

/// Where a URL points, split into what the connection and the request need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpTarget {
    /// The host name or IP literal, without brackets.
    pub host: String,
    pub port: u16,
    pub tls: bool,
    /// The path and the query, as written in the URL.
    pub path_and_query: String,
}

/// Splits an `http` or `https` URL; any other scheme is an error.
pub fn http_target(url: &Url) -> anyhow::Result<HttpTarget> {
    let tls = match url.scheme() {
        "http" => false,
        "https" => true,
        _ => bail!("unsupported tracker URL scheme"),
    };
    let host = match url.host().context("tracker URL has no host")? {
        url::Host::Domain(name) => name.to_owned(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => ip.to_string(),
    };
    let port = url
        .port_or_known_default()
        .context("tracker URL has no port")?;
    let mut path_and_query = url.path().to_owned();
    if let Some(query) = url.query() {
        path_and_query.push('?');
        path_and_query.push_str(query);
    }
    Ok(HttpTarget {
        host,
        port,
        tls,
        path_and_query,
    })
}

/// The `Host` header value: IPv6 literals in brackets, the port only when it
/// is not the scheme's default.
fn host_header(target: &HttpTarget) -> String {
    let host = if target.host.contains(':') {
        format!("[{}]", target.host)
    } else {
        target.host.clone()
    };
    let default_port = if target.tls { 443 } else { 80 };
    if target.port == default_port {
        host
    } else {
        format!("{host}:{}", target.port)
    }
}

/// GETs `url` through Tor and returns the body of a 200 answer.
///
/// Anything else is an error: another status, a redirect (not followed), a
/// body over 1 MiB, or running past `timeout`.
pub async fn tor_http_get(
    tor: &Tor,
    url: &Url,
    group: &Group,
    timeout: Duration,
) -> anyhow::Result<Bytes> {
    let target = http_target(url)?;
    fetch(
        tor.connect_host(&target.host, target.port, group),
        &target,
        timeout,
    )
    .await
}

/// Runs the request over the stream that `connect` opens, all under `timeout`.
async fn fetch<S, F>(connect: F, target: &HttpTarget, timeout: Duration) -> anyhow::Result<Bytes>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: Future<Output = std::io::Result<S>>,
{
    let request = async {
        let stream = connect.await.context("could not open the connection")?;
        if target.tls {
            let name = ServerName::try_from(target.host.clone())
                .map_err(|_| anyhow!("tracker host is not a valid TLS name"))?;
            let stream = tls_connector()
                .connect(name, stream)
                .await
                .context("TLS handshake failed")?;
            exchange(stream, target).await
        } else {
            exchange(stream, target).await
        }
    };
    tokio::time::timeout(timeout, request)
        .await
        .map_err(|_| anyhow!("request timed out"))?
}

/// Sends the request on `stream` and reads the answer.
async fn exchange<S>(stream: S, target: &HttpTarget) -> anyhow::Result<Bytes>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .context("HTTP handshake failed")?;
    // The connection is driven in the background and stopped with this
    // function, however it ends (including a timeout that drops us).
    let _driver = AbortOnDrop(tokio::spawn(async move {
        let _ = connection.await;
    }));

    let request = Request::get(target.path_and_query.as_str())
        .header(HOST, host_header(target))
        .header(USER_AGENT, CLIENT_NAME)
        .header(CONNECTION, "close")
        .body(Empty::<Bytes>::new())
        .context("invalid tracker request")?;
    let response = sender
        .send_request(request)
        .await
        .context("HTTP request failed")?;

    let status = response.status();
    if status.is_redirection() {
        bail!(
            "tracker answered with a redirect (HTTP {}), not followed",
            status.as_u16()
        );
    }
    if status != hyper::StatusCode::OK {
        bail!("tracker answered with HTTP {}", status.as_u16());
    }
    let body = Limited::new(response.into_body(), MAX_BODY)
        .collect()
        .await
        .map_err(|_| anyhow!("tracker answer is too large or was cut off"))?;
    Ok(body.to_bytes())
}

/// Aborts the task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The TLS client settings: the Mozilla root set, the ring provider.
fn tls_connector() -> TlsConnector {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    let config = CONFIG.get_or_init(|| {
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("the ring provider supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(config)
    });
    TlsConnector::from(config.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    #[test]
    fn http_target_parses_plain_and_tls() {
        let t = http_target(&"http://t.example:1337/announce?x=1".parse().unwrap()).unwrap();
        assert_eq!(
            (t.host.as_str(), t.port, t.tls, t.path_and_query.as_str()),
            ("t.example", 1337, false, "/announce?x=1")
        );
        let t = http_target(&"https://t.example/announce".parse().unwrap()).unwrap();
        assert_eq!((t.port, t.tls), (443, true));
        assert!(http_target(&"udp://t.example:1".parse().unwrap()).is_err());
    }

    #[test]
    fn http_target_defaults_and_ip_literals() {
        let t = http_target(&"http://t.example".parse().unwrap()).unwrap();
        assert_eq!((t.port, t.path_and_query.as_str()), (80, "/"));
        let t = http_target(&"http://t.example?a=%AB".parse().unwrap()).unwrap();
        assert_eq!(t.path_and_query, "/?a=%AB");
        let t = http_target(&"http://[::1]:8080/a".parse().unwrap()).unwrap();
        assert_eq!(t.host, "::1");
        assert_eq!(host_header(&t), "[::1]:8080");
    }

    #[test]
    fn host_header_omits_the_default_port() {
        let t = http_target(&"http://t.example/".parse().unwrap()).unwrap();
        assert_eq!(host_header(&t), "t.example");
        let t = http_target(&"https://t.example:443/".parse().unwrap()).unwrap();
        assert_eq!(host_header(&t), "t.example");
        let t = http_target(&"http://t.example:1337/".parse().unwrap()).unwrap();
        assert_eq!(host_header(&t), "t.example:1337");
    }

    fn target() -> HttpTarget {
        http_target(&"http://t.example:1337/announce?x=1".parse().unwrap()).unwrap()
    }

    /// Serves one canned response on the far end of an in-memory stream and
    /// returns the request it saw.
    async fn serve(mut server: DuplexStream, response: Vec<u8>) -> String {
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = server.read(&mut buf).await.unwrap();
            assert!(n > 0, "client closed before finishing its request");
            request.extend_from_slice(&buf[..n]);
        }
        // The client may give up early (body cap), so write errors are fine.
        let _ = server.write_all(&response).await;
        let _ = server.shutdown().await;
        String::from_utf8(request).unwrap()
    }

    async fn get_with(response: Vec<u8>) -> (anyhow::Result<bytes::Bytes>, String) {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(serve(server, response));
        let got = fetch(
            async { Ok::<_, std::io::Error>(client) },
            &target(),
            Duration::from_secs(10),
        )
        .await;
        (got, server.await.unwrap())
    }

    fn response(status: &str, extra: &str, body: &[u8]) -> Vec<u8> {
        let mut r = format!("HTTP/1.1 {status}\r\n{extra}\r\n").into_bytes();
        r.extend_from_slice(body);
        r
    }

    #[tokio::test]
    async fn get_sends_a_plain_request_and_returns_the_body() {
        let (got, request) = get_with(response("200 OK", "Content-Length: 5\r\n", b"hello")).await;
        assert_eq!(&got.unwrap()[..], b"hello");
        let request = request.to_ascii_lowercase();
        assert!(
            request.starts_with("get /announce?x=1 http/1.1\r\n"),
            "{request}"
        );
        assert!(
            request.contains("\r\nhost: t.example:1337\r\n"),
            "{request}"
        );
        assert!(request.contains("\r\nconnection: close\r\n"), "{request}");
        assert!(request.contains("\r\nuser-agent: "), "{request}");
    }

    #[tokio::test]
    async fn get_fails_on_any_status_but_200_and_names_it() {
        let (got, _) = get_with(response("404 Not Found", "Content-Length: 0\r\n", b"")).await;
        assert!(got.unwrap_err().to_string().contains("404"));
        let (got, _) = get_with(response(
            "503 Service Unavailable",
            "Content-Length: 4\r\n",
            b"nope",
        ))
        .await;
        assert!(got.unwrap_err().to_string().contains("503"));
    }

    #[tokio::test]
    async fn get_does_not_follow_redirects() {
        let (got, _) = get_with(response(
            "302 Found",
            "Location: http://other.example/\r\nContent-Length: 0\r\n",
            b"",
        ))
        .await;
        let err = got.unwrap_err().to_string();
        assert!(err.contains("302") && err.contains("redirect"), "{err}");
    }

    #[tokio::test]
    async fn get_caps_the_body_at_one_mib() {
        let limit = 1024 * 1024;
        let exact = vec![b'a'; limit];
        let (got, _) = get_with(response(
            "200 OK",
            &format!("Content-Length: {limit}\r\n"),
            &exact,
        ))
        .await;
        assert_eq!(got.unwrap().len(), limit);

        let over = vec![b'a'; limit + 1];
        let (got, _) = get_with(response(
            "200 OK",
            &format!("Content-Length: {}\r\n", limit + 1),
            &over,
        ))
        .await;
        assert!(got.is_err());

        // No Content-Length: the body runs until the server closes.
        let (got, _) = get_with(response("200 OK", "Connection: close\r\n", &over)).await;
        assert!(got.is_err());
    }

    #[tokio::test]
    async fn get_gives_up_after_the_timeout() {
        let (client, _server) = tokio::io::duplex(1024); // never answers
        let began = Instant::now();
        let got = fetch(
            async { Ok::<_, std::io::Error>(client) },
            &target(),
            Duration::from_millis(150),
        )
        .await;
        assert!(got.unwrap_err().to_string().contains("timed out"));
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn get_gives_up_when_the_connection_never_opens() {
        let began = Instant::now();
        let got = fetch(
            std::future::pending::<std::io::Result<DuplexStream>>(),
            &target(),
            Duration::from_millis(150),
        )
        .await;
        assert!(got.unwrap_err().to_string().contains("timed out"));
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn get_reports_a_connection_failure_without_the_host() {
        let got = fetch(
            async { Err::<DuplexStream, _>(std::io::Error::other("tor connection failed")) },
            &target(),
            Duration::from_secs(5),
        )
        .await;
        let err = format!("{:#}", got.unwrap_err());
        assert!(err.contains("tor connection failed"), "{err}");
        assert!(!err.contains("t.example"), "{err}");
    }
}
