//! The companion's control calls on a socket of the person's own: the same
//! methods, arguments and JSON answers as the Android companion's provider,
//! so that a host talks to both alike. One request a connection: a line
//! `{"method":"…","arg":"…"}`, answered with one line of JSON.
//!
//! `address` is this companion's own: a player on Linux is handed a
//! loopback address where the Android one is handed a content URI.

use std::io;
use std::sync::Arc;

use rvah_tor::{PrepareError, PrepareRequest, StreamId, StreamStatus};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::http::Boxed;

/// What answers the calls: the engine, or a stand-in for it in tests.
pub trait Backend: Send + Sync + 'static {
    fn prepare(&self, request: PrepareRequest) -> Boxed<'_, Result<StreamId, PrepareError>>;
    fn status(&self, id: &StreamId) -> Option<StreamStatus>;
    fn list(&self) -> Vec<StreamStatus>;
    fn stop(&self, id: &StreamId);
    /// Tor: whether it carries traffic, how far its start has come, and
    /// whether it is stuck.
    fn tor(&self) -> (bool, u8, bool);
    /// Where a player on this machine reads the stream.
    fn address(&self, id: &StreamId) -> String;
    /// The debug display's lines for the stream as it stands now; none for
    /// a stream it does not have.
    fn panel(&self, id: &StreamId) -> Option<Vec<String>>;
}

fn error(code: &str, message: &str) -> String {
    json!({"error": {"code": code, "message": message}}).to_string()
}

/// The answer to one control call.
pub async fn call(backend: &dyn Backend, method: &str, arg: &str) -> String {
    let unknown = || error("unknown_stream", "Unknown stream");
    match method {
        "prepare" => match serde_json::from_str::<PrepareRequest>(arg) {
            Err(_) => error("bad_request", "Invalid prepare request"),
            Ok(request) => match backend.prepare(request).await {
                Ok(id) => json!({"stream_id": id.0}).to_string(),
                Err(e) => serde_json::to_string(&e)
                    .unwrap_or_else(|_| error("bad_request", "Invalid prepare request")),
            },
        },
        "status" => backend
            .status(&StreamId(arg.to_owned()))
            .and_then(|status| serde_json::to_string(&status).ok())
            .unwrap_or_else(unknown),
        "stop" => {
            backend.stop(&StreamId(arg.to_owned()));
            "{}".to_owned()
        }
        "list" => json!({"streams": backend.list()}).to_string(),
        // Tor runs for as long as this companion does; the answer is its status.
        "warm" => {
            let (ready, progress, blocked) = backend.tor();
            json!({"ready": ready, "progress": progress, "blocked": blocked.then_some("Tor is blocked")})
                .to_string()
        }
        "address" => {
            let id = StreamId(arg.to_owned());
            match backend.status(&id) {
                Some(_) => json!({"url": backend.address(&id)}).to_string(),
                None => unknown(),
            }
        }
        "panel" => match backend.panel(&StreamId(arg.to_owned())) {
            Some(lines) => json!({"lines": lines}).to_string(),
            None => unknown(),
        },
        _ => error("bad_request", "Unknown control method"),
    }
}

/// The longest request line read: a prepare request with a release's
/// trackers is a few kilobytes.
const LINE_LIMIT: u64 = 256 * 1024;

/// Answers control calls on `listener` until the task is dropped.
pub async fn serve(listener: UnixListener, backend: Arc<dyn Backend>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            continue;
        };
        let backend = backend.clone();
        tokio::spawn(async move {
            let _ = answer(stream, &*backend).await;
        });
    }
}

async fn answer(stream: UnixStream, backend: &dyn Backend) -> io::Result<()> {
    use tokio::io::AsyncReadExt;
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    BufReader::new(read.take(LINE_LIMIT))
        .read_line(&mut line)
        .await?;
    let request: Option<serde_json::Value> = serde_json::from_str(&line).ok();
    let asked = request.as_ref().and_then(|r| {
        // A call without an argument is one with an empty argument.
        Some((
            r.get("method")?.as_str()?,
            r.get("arg").and_then(|a| a.as_str()).unwrap_or(""),
        ))
    });
    let answer = match asked {
        Some((method, arg)) => call(backend, method, arg).await,
        None => error(
            "bad_request",
            "A control call is one line: {\"method\":…,\"arg\":…}",
        ),
    };
    write.write_all(answer.as_bytes()).await?;
    write.write_all(b"\n").await?;
    write.shutdown().await
}

/// One call from a host: connect, ask, read the answer.
#[cfg(test)]
async fn ask(path: &std::path::Path, method: &str, arg: &str) -> io::Result<String> {
    let stream = UnixStream::connect(path).await?;
    let (read, mut write) = stream.into_split();
    write
        .write_all(format!("{}\n", json!({"method": method, "arg": arg})).as_bytes())
        .await?;
    let mut answer = String::new();
    BufReader::new(read).read_line(&mut answer).await?;
    Ok(answer.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        stopped: Mutex<Vec<String>>,
    }
    fn status(id: &str, file_bytes: Option<u64>) -> StreamStatus {
        serde_json::from_value(json!({
            "stream_id": id, "state": "starting", "stage": "buffering", "tor_progress": 100, "peers_found": 3,
            "peers_live": 1, "buffered_s": 2.5, "needed_s": 10.0, "file_name": null, "file_bytes": file_bytes,
            "bitrate_bps": null, "cache_bytes": 0, "cache_cap_bytes": 0, "low_storage": false, "warning": null,
            "tunnels": 1, "swaps": 0, "tunnels_ejected": 0, "wasted_bytes": 0, "dead_reason": null
        }))
        .unwrap()
    }
    impl Backend for Fake {
        fn prepare(&self, request: PrepareRequest) -> Boxed<'_, Result<StreamId, PrepareError>> {
            Box::pin(async move {
                match request.name.as_str() {
                    "busy" => Err(PrepareError::Busy("only one stream may be active".into())),
                    _ => Ok(StreamId("0123456789abcdef".into())),
                }
            })
        }
        fn status(&self, id: &StreamId) -> Option<StreamStatus> {
            (id.0 == "0123456789abcdef").then(|| status(&id.0, Some(1000)))
        }
        fn list(&self) -> Vec<StreamStatus> {
            vec![status("0123456789abcdef", None)]
        }
        fn stop(&self, id: &StreamId) {
            self.stopped.lock().unwrap().push(id.0.clone());
        }
        fn tor(&self) -> (bool, u8, bool) {
            (false, 44, false)
        }
        fn address(&self, id: &StreamId) -> String {
            format!("http://127.0.0.1:1/token/stream/{id}")
        }
        fn panel(&self, id: &StreamId) -> Option<Vec<String>> {
            self.status(id)
                .map(|_| vec!["Start    3 s · finding peers".to_owned()])
        }
    }
    async fn answer(fake: &Fake, method: &str, arg: &str) -> Value {
        serde_json::from_str(&call(fake, method, arg).await).unwrap()
    }
    fn request(name: &str) -> String {
        json!({"info_hash": "ab".repeat(20), "name": name, "season": null, "episode": null,
               "runtime_s": 7200, "trackers": []})
        .to_string()
    }

    #[tokio::test]
    async fn the_calls_answer_as_the_android_companion_does() {
        let fake = Fake::default();
        assert_eq!(
            answer(&fake, "prepare", &request("film")).await,
            json!({"stream_id": "0123456789abcdef"})
        );
        assert_eq!(
            answer(&fake, "prepare", &request("busy")).await,
            json!({"error": {"code": "busy", "message": "only one stream may be active"}})
        );
        assert_eq!(
            answer(&fake, "prepare", "{").await["error"]["code"],
            "bad_request"
        );
        let read = answer(&fake, "status", "0123456789abcdef").await;
        assert_eq!(
            (&read["state"], &read["file_bytes"]),
            (&json!("starting"), &json!(1000))
        );
        assert_eq!(
            answer(&fake, "status", "ffffffffffffffff").await["error"]["code"],
            "unknown_stream"
        );
        assert_eq!(
            answer(&fake, "list", "").await["streams"][0]["stream_id"],
            "0123456789abcdef"
        );
        assert_eq!(answer(&fake, "stop", "0123456789abcdef").await, json!({}));
        assert_eq!(*fake.stopped.lock().unwrap(), ["0123456789abcdef"]);
        assert_eq!(
            answer(&fake, "warm", "").await,
            json!({"ready": false, "progress": 44, "blocked": null})
        );
        assert_eq!(
            answer(&fake, "shutdown", "").await["error"]["code"],
            "bad_request"
        );
    }

    #[tokio::test]
    async fn a_stream_the_companion_has_is_given_an_address() {
        let fake = Fake::default();
        assert_eq!(
            answer(&fake, "address", "0123456789abcdef").await,
            json!({"url": "http://127.0.0.1:1/token/stream/0123456789abcdef"})
        );
        assert_eq!(
            answer(&fake, "address", "ffffffffffffffff").await["error"]["code"],
            "unknown_stream"
        );
        assert_eq!(
            answer(&fake, "panel", "0123456789abcdef").await,
            json!({"lines": ["Start    3 s · finding peers"]})
        );
        assert_eq!(
            answer(&fake, "panel", "ffffffffffffffff").await["error"]["code"],
            "unknown_stream"
        );
    }

    #[tokio::test]
    async fn a_host_asks_over_the_socket_one_call_a_connection() {
        let dir = std::env::temp_dir().join(format!("rvah-tor-control-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("control.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        tokio::spawn(serve(listener, Arc::new(Fake::default())));
        let first: Value =
            serde_json::from_str(&ask(&path, "prepare", &request("film")).await.unwrap()).unwrap();
        assert_eq!(first, json!({"stream_id": "0123456789abcdef"}));
        let second: Value = serde_json::from_str(&ask(&path, "warm", "").await.unwrap()).unwrap();
        assert_eq!(second["progress"], 44);
        // What is not a request is told so, and the next caller is served.
        let mut stream = UnixStream::connect(&path).await.unwrap();
        stream.write_all(b"not json\n").await.unwrap();
        let mut answer = String::new();
        BufReader::new(&mut stream)
            .read_line(&mut answer)
            .await
            .unwrap();
        assert!(answer.contains("bad_request"), "{answer}");
        assert!(ask(&path, "list", "").await.unwrap().contains("streams"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
