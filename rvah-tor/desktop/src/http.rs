//! Serves one stream to a player on this machine: HTTP on a loopback
//! address, with byte ranges, behind a path nobody can guess.
//!
//! One request a connection, and the connection is closed after it: a
//! player that seeks opens a new one, and the engine lets the newest reader
//! take over from the one before.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The bytes a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// The request named a range: the answer is 206 with `Content-Range`.
    pub partial: bool,
}

/// A range that names no byte of the file: 416.
#[derive(Debug, PartialEq, Eq)]
pub struct Unsatisfiable;

impl Range {
    /// Reads a `Range` header for a file of `len` bytes. A header that
    /// cannot be read, or that names several ranges, is ignored, as the
    /// standard says: the whole file is sent.
    pub fn parse(header: Option<&str>, len: u64) -> Result<Range, Unsatisfiable> {
        let whole = Range {
            start: 0,
            end: len,
            partial: false,
        };
        let Some(header) = header else {
            return Ok(whole);
        };
        let compact: String = header.chars().filter(|c| !c.is_whitespace()).collect();
        let Some(spec) = compact.strip_prefix("bytes=") else {
            return Ok(whole);
        };
        let Some((first, last)) = spec.split_once('-') else {
            return Ok(whole);
        };
        if spec.contains(',') || (first.is_empty() && last.is_empty()) {
            return Ok(whole);
        }
        if first.is_empty() {
            // The last so many bytes.
            let Ok(count) = last.parse::<u64>() else {
                return Ok(whole);
            };
            if count == 0 || len == 0 {
                return Err(Unsatisfiable);
            }
            return Ok(Range {
                start: len.saturating_sub(count),
                end: len,
                partial: true,
            });
        }
        let Ok(start) = first.parse::<u64>() else {
            return Ok(whole);
        };
        let end = if last.is_empty() {
            len
        } else {
            match last.parse::<u64>() {
                Ok(last) if last >= start => last.saturating_add(1).min(len),
                _ => return Ok(whole),
            }
        };
        if start >= len {
            return Err(Unsatisfiable);
        }
        Ok(Range {
            start,
            end,
            partial: true,
        })
    }
}

/// A future a [`Source`] hands out.
pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A reader on a stream, from the place it was opened at.
pub trait Reading: Send {
    /// Some of the next bytes; 0 at the end. An error ends the answer: the
    /// stream was stopped, or a newer reader took over.
    fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> Boxed<'a, io::Result<usize>>;
    /// The player still holds this reader, and takes nothing just now.
    fn keep_alive(&mut self) {}
}

/// What is served.
pub trait Source: Send + Sync + 'static {
    fn len(&self) -> u64;
    fn open(&self, offset: u64) -> Boxed<'_, io::Result<Box<dyn Reading>>>;
}

/// The streams that can be served, by their id.
pub trait Streams: Send + Sync + 'static {
    /// The stream called `id`, once a player can open it.
    fn source(&self, id: &str) -> Option<Arc<dyn Source>>;
}

/// Answers requests for `/<token>/stream/<id>` on `listener` for every id
/// `streams` knows, until the task is dropped.
pub async fn serve_streams(
    listener: TcpListener,
    token: String,
    streams: Arc<dyn Streams>,
    keep_alive_every: Duration,
) {
    let prefix: Arc<str> = format!("/{token}/stream/").into();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            // Out of descriptors, say: the next player's connection may do better.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let (prefix, streams) = (prefix.clone(), streams.clone());
        tokio::spawn(async move {
            // A player that goes away mid-answer is the usual end of one.
            let _ = answer(stream, &prefix, &*streams, keep_alive_every).await;
        });
    }
}

/// The one stream [`serve`] has.
struct One(String, Arc<dyn Source>);
impl Streams for One {
    fn source(&self, id: &str) -> Option<Arc<dyn Source>> {
        (id == self.0).then(|| self.1.clone())
    }
}

/// Answers requests for `/<token>/stream/<id>` on `listener` from `source`
/// until the task is dropped. Anything else is not found.
pub async fn serve(listener: TcpListener, token: String, id: String, source: Arc<dyn Source>) {
    serve_every(listener, token, id, source, KEEP_ALIVE_EVERY).await
}

/// How often a reader is told that its player is still there while the
/// player takes nothing: well within the ten minutes after which the engine
/// stops a stream that nobody reads.
pub const KEEP_ALIVE_EVERY: Duration = Duration::from_secs(60);

/// [`serve`], telling a reader every `keep_alive_every` that a player which
/// takes nothing still holds it.
pub async fn serve_every(
    listener: TcpListener,
    token: String,
    id: String,
    source: Arc<dyn Source>,
    keep_alive_every: Duration,
) {
    serve_streams(listener, token, Arc::new(One(id, source)), keep_alive_every).await
}

/// The longest request head read; a player's is a few hundred bytes.
const HEAD_LIMIT: usize = 16 * 1024;
/// How much is read from the stream at a time.
const CHUNK: usize = 256 * 1024;

async fn answer(
    mut stream: TcpStream,
    prefix: &str,
    streams: &dyn Streams,
    keep_alive_every: Duration,
) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
    let Some(head) = read_head(&mut stream).await? else {
        return refuse(&mut stream, "400 Bad Request", None).await;
    };
    let mut lines = head.split("\r\n");
    let mut request = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some(version), None) = (
        request.next(),
        request.next(),
        request.next(),
        request.next(),
    ) else {
        return refuse(&mut stream, "400 Bad Request", None).await;
    };
    if !version.starts_with("HTTP/1.") {
        return refuse(&mut stream, "400 Bad Request", None).await;
    }
    let id = target
        .split('?')
        .next()
        .and_then(|path| path.strip_prefix(prefix))
        .filter(|id| !id.is_empty() && !id.contains('/'));
    let Some(source) = id.and_then(|id| streams.source(id)) else {
        return refuse(&mut stream, "404 Not Found", None).await;
    };
    if method != "GET" && method != "HEAD" {
        return refuse(&mut stream, "405 Method Not Allowed", None).await;
    }
    let range_header = lines.find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("range").then_some(value)
    });
    let len = source.len();
    let Ok(range) = Range::parse(range_header, len) else {
        return refuse(&mut stream, "416 Range Not Satisfiable", Some(len)).await;
    };
    let count = range.end - range.start;
    let mut reader = None;
    if method == "GET" && count > 0 {
        match source.open(range.start).await {
            Ok(opened) => reader = Some(opened),
            Err(_) => return refuse(&mut stream, "503 Service Unavailable", None).await,
        }
    }
    let mut head = String::from(if range.partial {
        "HTTP/1.1 206 Partial Content\r\n"
    } else {
        "HTTP/1.1 200 OK\r\n"
    });
    head.push_str("Content-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\n");
    head.push_str(&format!("Content-Length: {count}\r\n"));
    if range.partial {
        head.push_str(&format!(
            "Content-Range: bytes {}-{}/{len}\r\n",
            range.start,
            range.end - 1
        ));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await?;
    if let Some(mut reader) = reader {
        let mut left = count;
        let mut buf = vec![0u8; CHUNK];
        while left > 0 {
            let want = (left.min(CHUNK as u64)) as usize;
            let read = reader.read(&mut buf[..want]).await?;
            if read == 0 {
                // The stream ended short of its length: the player sees a
                // connection that closed early, and asks again.
                break;
            }
            let mut sent = 0;
            while sent < read {
                let write = stream.write(&buf[sent..read]);
                match tokio::time::timeout(keep_alive_every, write).await {
                    Ok(Ok(0)) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(Ok(count)) => sent += count,
                    Ok(Err(e)) => return Err(e),
                    // The player takes nothing just now (it is paused, its
                    // own buffer full): it still holds the stream.
                    Err(_) => reader.keep_alive(),
                }
            }
            left -= read as u64;
        }
    }
    stream.shutdown().await
}

/// The request's head, without the empty line that ends it. None for one
/// that is too long, is not text, or ends before that line.
async fn read_head(stream: &mut TcpStream) -> io::Result<Option<String>> {
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            head.truncate(end);
            return Ok(String::from_utf8(head).ok());
        }
        if head.len() > HEAD_LIMIT {
            return Ok(None);
        }
        let read = stream.read(&mut buf).await?;
        if read == 0 {
            return Ok(None);
        }
        head.extend_from_slice(&buf[..read]);
    }
}

/// An answer with no body. `len` adds the file's size, for a range that
/// lies outside it.
async fn refuse(stream: &mut TcpStream, status: &str, len: Option<u64>) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n");
    if let Some(len) = len {
        head.push_str(&format!("Content-Range: bytes */{len}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn whole(len: u64) -> Range {
        Range {
            start: 0,
            end: len,
            partial: false,
        }
    }
    fn part(start: u64, end: u64) -> Range {
        Range {
            start,
            end,
            partial: true,
        }
    }

    #[test]
    fn ranges_are_read_as_the_standard_says() {
        assert_eq!(Range::parse(None, 100), Ok(whole(100)));
        assert_eq!(Range::parse(Some("bytes=10-"), 100), Ok(part(10, 100)));
        assert_eq!(Range::parse(Some("bytes=10-19"), 100), Ok(part(10, 20)));
        assert_eq!(Range::parse(Some("bytes=0-0"), 100), Ok(part(0, 1)));
        // An end past the file is cut to it.
        assert_eq!(Range::parse(Some("bytes=90-500"), 100), Ok(part(90, 100)));
        // The last so many bytes.
        assert_eq!(Range::parse(Some("bytes=-30"), 100), Ok(part(70, 100)));
        assert_eq!(Range::parse(Some("bytes=-500"), 100), Ok(part(0, 100)));
        assert_eq!(Range::parse(Some(" bytes = 5 - 9 "), 100), Ok(part(5, 10)));
    }

    #[test]
    fn a_range_past_the_end_cannot_be_served() {
        assert_eq!(Range::parse(Some("bytes=100-"), 100), Err(Unsatisfiable));
        assert_eq!(Range::parse(Some("bytes=200-300"), 100), Err(Unsatisfiable));
        assert_eq!(Range::parse(Some("bytes=-0"), 100), Err(Unsatisfiable));
        assert_eq!(Range::parse(Some("bytes=0-"), 0), Err(Unsatisfiable));
    }

    #[test]
    fn a_header_that_cannot_be_read_is_ignored() {
        for header in [
            "bytes=20-10",
            "bytes=a-b",
            "items=0-5",
            "bytes=0-5,10-15",
            "bytes=",
            "bytes=-",
        ] {
            assert_eq!(Range::parse(Some(header), 100), Ok(whole(100)), "{header}");
        }
    }

    /// 0, 1, 2 … 255, 0, 1 …: the byte at an offset says the offset.
    struct Counting {
        len: u64,
        opened: AtomicU64,
    }
    struct At(u64, u64);
    impl Reading for At {
        fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> Boxed<'a, io::Result<usize>> {
            Box::pin(async move {
                let n = (buf.len() as u64).min(self.1 - self.0).min(7) as usize;
                for (i, b) in buf[..n].iter_mut().enumerate() {
                    *b = ((self.0 + i as u64) % 256) as u8;
                }
                self.0 += n as u64;
                Ok(n)
            })
        }
    }
    impl Source for Counting {
        fn len(&self) -> u64 {
            self.len
        }
        fn open(&self, offset: u64) -> Boxed<'_, io::Result<Box<dyn Reading>>> {
            self.opened.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(Box::new(At(offset, self.len)) as Box<dyn Reading>) })
        }
    }

    async fn served(len: u64) -> (std::net::SocketAddr, Arc<Counting>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let source = Arc::new(Counting {
            len,
            opened: AtomicU64::new(0),
        });
        tokio::spawn(serve(
            listener,
            "tok".into(),
            "0123456789abcdef".into(),
            source.clone(),
        ));
        (addr, source)
    }

    /// One request, the whole answer: its head and its body.
    async fn ask(addr: std::net::SocketAddr, request: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.unwrap();
        let split = answer
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("a head");
        (
            String::from_utf8(answer[..split].to_vec()).unwrap(),
            answer[split + 4..].to_vec(),
        )
    }

    const PATH: &str = "/tok/stream/0123456789abcdef";

    /// As the engine: a reader opened later takes over, and the one before
    /// fails at its next read. Every byte is 9.
    struct OneAtATime {
        newest: Arc<AtomicU64>,
        kept_alive: Arc<AtomicU64>,
    }
    struct Turn {
        mine: u64,
        newest: Arc<AtomicU64>,
        kept_alive: Arc<AtomicU64>,
    }
    impl Reading for Turn {
        fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> Boxed<'a, io::Result<usize>> {
            Box::pin(async move {
                if self.newest.load(Ordering::SeqCst) != self.mine {
                    return Err(io::Error::other("a newer reader took over"));
                }
                buf.fill(9);
                Ok(buf.len())
            })
        }
        fn keep_alive(&mut self) {
            self.kept_alive.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl Source for OneAtATime {
        fn len(&self) -> u64 {
            1 << 40
        }
        fn open(&self, _offset: u64) -> Boxed<'_, io::Result<Box<dyn Reading>>> {
            let mine = self.newest.fetch_add(1, Ordering::SeqCst) + 1;
            let (newest, kept_alive) = (self.newest.clone(), self.kept_alive.clone());
            Box::pin(async move {
                Ok(Box::new(Turn {
                    mine,
                    newest,
                    kept_alive,
                }) as Box<dyn Reading>)
            })
        }
    }
    async fn one_at_a_time(keep_alive_every: Duration) -> (std::net::SocketAddr, Arc<AtomicU64>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let kept_alive = Arc::new(AtomicU64::new(0));
        let source = Arc::new(OneAtATime {
            newest: Arc::default(),
            kept_alive: kept_alive.clone(),
        });
        tokio::spawn(serve_every(
            listener,
            "tok".into(),
            "0123456789abcdef".into(),
            source,
            keep_alive_every,
        ));
        (addr, kept_alive)
    }

    /// The streams a companion in the background has: found by their id,
    /// and only once their file is known.
    struct Known(std::sync::Mutex<Option<Arc<dyn Source>>>);
    impl Streams for Known {
        fn source(&self, id: &str) -> Option<Arc<dyn Source>> {
            (id == "0123456789abcdef")
                .then(|| self.0.lock().unwrap().clone())
                .flatten()
        }
    }

    #[tokio::test]
    async fn a_stream_is_found_by_its_id_once_its_file_is_known() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let known = Arc::new(Known(std::sync::Mutex::new(None)));
        tokio::spawn(serve_streams(
            listener,
            "tok".into(),
            known.clone(),
            Duration::from_secs(60),
        ));
        let get = format!("GET {PATH} HTTP/1.1\r\nRange: bytes=0-9\r\n\r\n");
        // Prepared, and its file not known yet: nothing to open.
        let (head, _) = ask(addr, &get).await;
        assert!(head.starts_with("HTTP/1.1 404 "), "{head}");
        let source: Arc<dyn Source> = Arc::new(Counting {
            len: 1000,
            opened: AtomicU64::new(0),
        });
        *known.0.lock().unwrap() = Some(source);
        let (head, body) = ask(addr, &get).await;
        assert!(head.starts_with("HTTP/1.1 206 "), "{head}");
        assert_eq!(body, (0..10).collect::<Vec<u8>>());
        let (head, _) = ask(addr, "GET /tok/stream/ffffffffffffffff HTTP/1.1\r\n\r\n").await;
        assert!(head.starts_with("HTTP/1.1 404 "), "{head}");
        let (head, _) = ask(addr, "GET /nope/stream/0123456789abcdef HTTP/1.1\r\n\r\n").await;
        assert!(head.starts_with("HTTP/1.1 404 "), "{head}");
    }

    #[tokio::test]
    async fn a_newer_connection_takes_over_from_the_one_before() {
        let (addr, _) = one_at_a_time(Duration::from_secs(60)).await;
        // A player reads from the start, then seeks: it opens a second
        // connection while the first is still being answered.
        let mut first = TcpStream::connect(addr).await.unwrap();
        first
            .write_all(format!("GET {PATH} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut some = [0u8; 256];
        first.read_exact(&mut some).await.unwrap();
        let (head, body) = ask(
            addr,
            &format!("GET {PATH} HTTP/1.1\r\nRange: bytes=1000-1999\r\n\r\n"),
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 206 "), "{head}");
        assert_eq!(body, vec![9u8; 1000]);
        // The first answer ends short of the terabyte it promised.
        let ended = tokio::time::timeout(Duration::from_secs(10), async {
            let mut buf = vec![0u8; 1 << 20];
            while matches!(first.read(&mut buf).await, Ok(n) if n > 0) {}
        })
        .await;
        assert!(ended.is_ok(), "the older connection was closed");
    }

    #[tokio::test]
    async fn a_player_that_holds_the_stream_and_takes_nothing_keeps_it_alive() {
        let (addr, kept_alive) = one_at_a_time(Duration::from_millis(20)).await;
        // A paused player with a full buffer: connected, and not reading.
        let mut player = TcpStream::connect(addr).await.unwrap();
        player
            .write_all(format!("GET {PATH} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut some = [0u8; 64];
        player.read_exact(&mut some).await.unwrap();
        let waited = tokio::time::timeout(Duration::from_secs(10), async {
            while kept_alive.load(Ordering::SeqCst) < 3 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            waited.is_ok(),
            "kept alive {} times",
            kept_alive.load(Ordering::SeqCst)
        );
        drop(player);
    }

    #[tokio::test]
    async fn the_whole_file_is_sent_when_no_range_is_named() {
        let (addr, _) = served(1000).await;
        let (head, body) = ask(addr, &format!("GET {PATH} HTTP/1.1\r\nHost: x\r\n\r\n")).await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        assert!(head.contains("Content-Length: 1000"), "{head}");
        assert!(head.contains("Accept-Ranges: bytes"), "{head}");
        assert_eq!(body.len(), 1000);
        assert!(body.iter().enumerate().all(|(i, b)| *b == (i % 256) as u8));
    }

    #[tokio::test]
    async fn a_range_is_answered_with_its_bytes_and_where_they_lie() {
        let (addr, _) = served(1000).await;
        let (head, body) = ask(
            addr,
            &format!("GET {PATH} HTTP/1.1\r\nrange: bytes=300-309\r\n\r\n"),
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 206 "), "{head}");
        assert!(head.contains("Content-Range: bytes 300-309/1000"), "{head}");
        assert!(head.contains("Content-Length: 10"), "{head}");
        assert_eq!(
            body,
            (300..310).map(|i| (i % 256) as u8).collect::<Vec<u8>>()
        );
    }

    #[tokio::test]
    async fn a_head_request_says_the_size_and_reads_nothing() {
        let (addr, source) = served(1000).await;
        let (head, body) = ask(addr, &format!("HEAD {PATH} HTTP/1.1\r\n\r\n")).await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        assert!(head.contains("Content-Length: 1000"), "{head}");
        assert!(body.is_empty());
        assert_eq!(source.opened.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_range_past_the_end_is_refused_with_the_size() {
        let (addr, source) = served(1000).await;
        let (head, _) = ask(
            addr,
            &format!("GET {PATH} HTTP/1.1\r\nRange: bytes=1000-\r\n\r\n"),
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 416 "), "{head}");
        assert!(head.contains("Content-Range: bytes */1000"), "{head}");
        assert_eq!(source.opened.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn only_the_one_address_exists() {
        let (addr, source) = served(1000).await;
        for request in [
            "GET /wrong/stream/0123456789abcdef HTTP/1.1\r\n\r\n".to_string(),
            "GET /tok/stream/ffffffffffffffff HTTP/1.1\r\n\r\n".to_string(),
            "GET / HTTP/1.1\r\n\r\n".to_string(),
            format!("GET {PATH}/more HTTP/1.1\r\n\r\n"),
        ] {
            let (head, _) = ask(addr, &request).await;
            assert!(head.starts_with("HTTP/1.1 404 "), "{request}: {head}");
        }
        let (head, _) = ask(addr, &format!("POST {PATH} HTTP/1.1\r\n\r\n")).await;
        assert!(head.starts_with("HTTP/1.1 405 "), "{head}");
        let (head, _) = ask(addr, "nonsense\r\n\r\n").await;
        assert!(head.starts_with("HTTP/1.1 400 "), "{head}");
        assert_eq!(source.opened.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_player_that_goes_away_mid_answer_leaves_the_server_serving() {
        let (addr, _) = served(50_000_000).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(format!("GET {PATH} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut some = [0u8; 64];
        stream.read_exact(&mut some).await.unwrap();
        drop(stream);
        let (head, body) = ask(
            addr,
            &format!("GET {PATH} HTTP/1.1\r\nRange: bytes=5-6\r\n\r\n"),
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 206 "), "{head}");
        assert_eq!(body, [5, 6]);
    }
}
