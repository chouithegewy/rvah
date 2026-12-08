use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rvah_addon_sdk::PlayableSource;
use rvah_auth::Redactor;
use rvah_player::{PlayerBackend, PlayerError, PlayerErrorCode, PlayerEvent};
use serde_json::{json, Value};

use crate::ipc::MpvIpc;

const OBS_PLAYBACK_TIME: u64 = 1;
const OBS_DURATION: u64 = 2;
const MAX_LOG_LINES: usize = 200;
type LogBuffer = Arc<Mutex<VecDeque<String>>>;

fn launch_args(socket_path: &Path, window_id: Option<u64>) -> Vec<String> {
    let mut args = vec![
        "--idle=yes".into(),
        "--force-window=yes".into(),
        "--no-terminal".into(),
        "--msg-level=all=warn".into(),
        "--input-default-bindings=no".into(),
        "--input-cursor=no".into(),
        format!("--input-ipc-server={}", socket_path.display()),
    ];
    if let Some(window_id) = window_id {
        args.push(format!("--wid={window_id}"));
    }
    args
}

/// The command that starts mpv. A window to draw into is an X11 window: a
/// Wayland compositor has no way into it, and mpv, finding a compositor
/// first, would open a window of its own beside the app. Given no Wayland
/// display to find, it uses X11 as it does in an X session.
fn launch_command(mpv: &str, socket_path: &Path, window_id: Option<u64>) -> Command {
    let mut command = Command::new(mpv);
    command.args(launch_args(socket_path, window_id));
    if window_id.is_some() {
        command
            .env("WAYLAND_DISPLAY", "")
            .env_remove("WAYLAND_SOCKET");
    }
    command
}

/// [`PlayerBackend`] driving an external mpv process over JSON IPC.
pub struct MpvBackend {
    ipc: MpvIpc,
    child: Option<Child>,
    /// `Loaded` is emitted once per `load`, on the first duration report.
    loaded_emitted: bool,
    /// The request id of the load mpv has not answered yet.
    load_request: Option<u64>,
    logs: LogBuffer,
}

fn capture_stderr(stderr: ChildStderr, logs: LogBuffer) {
    std::thread::spawn(move || {
        let redactor = Redactor::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let mut logs = logs.lock().unwrap();
            if logs.len() == MAX_LOG_LINES {
                logs.pop_front();
            }
            logs.push_back(redactor.redact(&line));
        }
    });
}

fn actionable_mpv_error(file_error: Option<&str>, last_log: Option<&str>) -> String {
    let raw = file_error.unwrap_or("mpv failed to play the source");
    let lower = format!("{raw} {}", last_log.unwrap_or_default()).to_ascii_lowercase();
    if lower.contains("http error 401") || lower.contains("http error 403") {
        "video server rejected the request (HTTP authorization failed)".into()
    } else if lower.contains("http error 404") {
        "video source is unavailable or expired (HTTP 404)".into()
    } else if lower.contains("protocol not found") || lower.contains("unsupported protocol") {
        "unsupported video protocol".into()
    } else if lower.contains("decoder") || lower.contains("codec") {
        "video decoder failed or the codec is unsupported".into()
    } else {
        Redactor::new().redact(raw)
    }
}

fn io_error(e: impl std::fmt::Display, fatal: bool) -> PlayerError {
    PlayerError {
        code: PlayerErrorCode::Io,
        message: e.to_string(),
        fatal,
    }
}

impl MpvBackend {
    /// Launch the system `mpv` binary and connect to its IPC socket.
    pub fn spawn(socket_path: &Path) -> Result<Self, PlayerError> {
        Self::spawn_binary_with_window("mpv", socket_path, None)
    }

    /// Launch mpv with its video output attached to an application-owned
    /// native child window instead of creating a separate top-level window.
    pub fn spawn_embedded(socket_path: &Path, window_id: u64) -> Result<Self, PlayerError> {
        Self::spawn_binary_with_window("mpv", socket_path, Some(window_id))
    }

    pub fn spawn_binary(mpv: &str, socket_path: &Path) -> Result<Self, PlayerError> {
        Self::spawn_binary_with_window(mpv, socket_path, None)
    }

    fn spawn_binary_with_window(
        mpv: &str,
        socket_path: &Path,
        window_id: Option<u64>,
    ) -> Result<Self, PlayerError> {
        let mut command = launch_command(mpv, socket_path, window_id);
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| PlayerError {
                code: PlayerErrorCode::BackendMissing,
                message: format!("failed to launch mpv: {e}"),
                fatal: true,
            })?;
        let logs = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = child.stderr.take() {
            capture_stderr(stderr, Arc::clone(&logs));
        }
        // The socket appears once mpv is up; poll briefly.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match MpvIpc::connect(socket_path) {
                Ok(ipc) => return Self::from_parts_with_logs(ipc, Some(child), logs),
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100))
                }
                Err(e) => {
                    let detail = logs.lock().unwrap().back().cloned();
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io_error(
                        format!(
                            "mpv IPC socket: {e}{}",
                            detail.map(|line| format!("; {line}")).unwrap_or_default()
                        ),
                        true,
                    ));
                }
            }
        }
    }

    /// Attach to an already-running IPC endpoint.
    pub fn connect(socket_path: &Path) -> Result<Self, PlayerError> {
        let ipc = MpvIpc::connect(socket_path).map_err(|e| io_error(e, true))?;
        Self::from_parts(ipc, None)
    }

    /// Wrap an already-connected IPC session (tests, custom transports).
    pub fn from_ipc(ipc: MpvIpc) -> Result<Self, PlayerError> {
        Self::from_parts(ipc, None)
    }

    fn from_parts(ipc: MpvIpc, child: Option<Child>) -> Result<Self, PlayerError> {
        Self::from_parts_with_logs(ipc, child, Arc::new(Mutex::new(VecDeque::new())))
    }

    fn from_parts_with_logs(
        ipc: MpvIpc,
        child: Option<Child>,
        logs: LogBuffer,
    ) -> Result<Self, PlayerError> {
        ipc.observe_property(OBS_PLAYBACK_TIME, "playback-time")
            .and_then(|()| ipc.observe_property(OBS_DURATION, "duration"))
            .map_err(|e| io_error(e, true))?;
        Ok(Self {
            ipc,
            child,
            loaded_emitted: false,
            load_request: None,
            logs,
        })
    }

    /// Redacted, bounded stderr tail for diagnostics.
    pub fn recent_logs(&self) -> Vec<String> {
        self.logs.lock().unwrap().iter().cloned().collect()
    }

    /// Locate mpv on PATH, if present.
    pub fn find_mpv() -> Option<PathBuf> {
        let binary = if cfg!(windows) { "mpv.exe" } else { "mpv" };
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .map(|dir| dir.join(binary))
            .find(|candidate| candidate.is_file())
    }

    fn translate(&mut self, value: &Value) -> Option<PlayerEvent> {
        // mpv's answer to the load: a refusal is the end of it. Unread, the
        // app waited for a stream to open that mpv had turned down.
        if value.get("event").is_none() {
            if self.load_request.is_none() || value["request_id"].as_u64() != self.load_request {
                return None;
            }
            self.load_request = None;
            return match value["error"].as_str() {
                Some("success") | None => None,
                Some(refusal) => Some(PlayerEvent::Error(PlayerError {
                    code: PlayerErrorCode::Internal,
                    message: format!("The player (mpv) would not load this: {refusal}."),
                    fatal: true,
                })),
            };
        }
        match value["event"].as_str()? {
            "property-change" => match value["name"].as_str()? {
                "playback-time" => value["data"]
                    .as_f64()
                    .map(|position_secs| PlayerEvent::Progress { position_secs }),
                "duration" => {
                    let duration_secs = value["data"].as_f64().filter(|d| *d > 0.0)?;
                    if self.loaded_emitted {
                        None
                    } else {
                        self.loaded_emitted = true;
                        Some(PlayerEvent::Loaded { duration_secs })
                    }
                }
                _ => None,
            },
            "end-file" => match value["reason"].as_str() {
                Some("eof") => Some(PlayerEvent::Ended),
                Some("error") => Some(PlayerEvent::Error(PlayerError {
                    code: PlayerErrorCode::UnsupportedMedia,
                    message: actionable_mpv_error(
                        value["file_error"].as_str(),
                        self.logs.lock().unwrap().back().map(String::as_str),
                    ),
                    fatal: true,
                })),
                // stop/quit/redirect: the controller initiated it or mpv moved on.
                _ => None,
            },
            "seeking" | "playback-restart" => Some(PlayerEvent::Buffering),
            _ => None,
        }
    }
}

impl PlayerBackend for MpvBackend {
    fn load(&mut self, source: &PlayableSource, start_at: f64) -> Result<(), PlayerError> {
        self.loaded_emitted = false;
        self.logs.lock().unwrap().clear();
        // Header policy: only user-agent/referer ever reach mpv (FR-063);
        // the source was already validated upstream.
        let mut header_fields = Vec::new();
        for (k, v) in &source.headers {
            match k.to_ascii_lowercase().as_str() {
                "user-agent" => {
                    self.ipc
                        .set_property("user-agent", json!(v))
                        .map_err(|e| io_error(e, false))?;
                }
                "referer" => header_fields.push(format!("Referer: {v}")),
                _ => {}
            }
        }
        self.ipc
            .set_property("http-header-fields", json!(header_fields))
            .map_err(|e| io_error(e, false))?;
        // Start paused at the resume position; the controller decides when to play.
        self.ipc
            .set_property("pause", json!(true))
            .map_err(|e| io_error(e, false))?;
        // The start is a property and the load carries no option. mpv 0.38
        // put a playlist index where loadfile's options were: a load with
        // its options third is refused from then on, and one with them
        // fourth is refused before.
        self.ipc
            .set_property("start", json!(format!("{start_at}")))
            .map_err(|e| io_error(e, false))?;
        let request = self
            .ipc
            .request(&["loadfile".into(), json!(source.url), "replace".into()])
            .map_err(|e| io_error(e, true))?;
        self.load_request = Some(request);
        // Attach resolver-provided subtitle tracks (FR-064 direction); the
        // UI selects among them via `select_subtitle`.
        for track in &source.subtitles {
            let label = track.label.clone().unwrap_or_else(|| track.lang.clone());
            self.ipc
                .command(&[
                    "sub-add".into(),
                    json!(track.url),
                    "auto".into(),
                    json!(label),
                    json!(track.lang),
                ])
                .map_err(|e| io_error(e, false))?;
        }
        Ok(())
    }

    fn play(&mut self) -> Result<(), PlayerError> {
        self.ipc
            .set_property("pause", json!(false))
            .map_err(|e| io_error(e, false))
    }

    fn pause(&mut self) -> Result<(), PlayerError> {
        self.ipc
            .set_property("pause", json!(true))
            .map_err(|e| io_error(e, false))
    }

    fn stop(&mut self) -> Result<(), PlayerError> {
        self.ipc
            .command(&["stop".into()])
            .map_err(|e| io_error(e, false))
    }

    fn seek(&mut self, secs: f64) -> Result<(), PlayerError> {
        self.ipc
            .command(&["seek".into(), json!(secs), "absolute".into()])
            .map_err(|e| io_error(e, false))
    }

    fn set_volume(&mut self, volume: f32) -> Result<(), PlayerError> {
        self.ipc
            .set_property("volume", json!((volume.clamp(0.0, 1.0) * 100.0) as f64))
            .map_err(|e| io_error(e, false))
    }

    fn poll_events(&mut self) -> Vec<PlayerEvent> {
        self.ipc
            .drain()
            .iter()
            .filter_map(|v| self.translate(v))
            .collect()
    }

    /// mpv demuxes DASH natively.
    fn supports_dash(&self) -> bool {
        true
    }

    fn select_subtitle(&mut self, index: Option<usize>) -> Result<(), PlayerError> {
        // mpv sub ids are 1-based; "no" disables subtitles.
        let sid = match index {
            Some(i) => json!(i as u64 + 1),
            None => json!("no"),
        };
        self.ipc
            .set_property("sid", sid)
            .map_err(|e| io_error(e, false))
    }
}

impl Drop for MpvBackend {
    fn drop(&mut self) {
        let _ = self.ipc.command(&["quit".into()]);
        if let Some(child) = &mut self.child {
            std::thread::sleep(Duration::from_millis(50));
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc::{channel, Receiver};

    use rvah_addon_sdk::Protocol;

    #[test]
    fn an_embedded_player_is_kept_off_wayland_and_a_separate_one_is_not() {
        use std::ffi::OsStr;
        // The window id is an X11 window's. In a Wayland session mpv would
        // find the compositor first and open a window of its own.
        let embedded = launch_command("mpv", Path::new("/tmp/s"), Some(7));
        let envs: Vec<_> = embedded.get_envs().collect();
        assert!(
            envs.contains(&(OsStr::new("WAYLAND_DISPLAY"), Some(OsStr::new("")))),
            "{envs:?}"
        );
        assert!(
            envs.contains(&(OsStr::new("WAYLAND_SOCKET"), None)),
            "{envs:?}"
        );
        assert!(embedded.get_args().any(|arg| arg == "--wid=7"));
        // A player with its own window stays what the session is.
        let own = launch_command("mpv", Path::new("/tmp/s"), None);
        assert_eq!(own.get_envs().count(), 0);
        assert!(!own
            .get_args()
            .any(|arg| arg.to_string_lossy().starts_with("--wid")));
    }

    /// Fake mpv: accepts one IPC connection, records every command line, and
    /// lets the test inject event lines toward the client. Runs over TCP
    /// loopback so the suite exercises every platform, including the CI
    /// windows job (the real transport differs only in `MpvIpc::connect`).
    struct FakeMpv {
        received: Receiver<Value>,
        event_tx: std::sync::mpsc::Sender<String>,
    }

    fn fake_mpv(listener: TcpListener) -> FakeMpv {
        let (cmd_tx, cmd_rx) = channel();
        let (event_tx, event_rx) = channel::<String>();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut write_half = stream.try_clone().unwrap();
            std::thread::spawn(move || {
                for line in event_rx {
                    write_half.write_all(line.as_bytes()).unwrap();
                    write_half.write_all(b"\n").unwrap();
                }
            });
            let reader = BufReader::new(stream);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let v: Value = serde_json::from_str(&line).unwrap();
                if cmd_tx.send(v).is_err() {
                    break;
                }
            }
        });
        FakeMpv {
            received: cmd_rx,
            event_tx,
        }
    }

    impl FakeMpv {
        fn commands(&self) -> Vec<Vec<Value>> {
            std::thread::sleep(Duration::from_millis(100));
            self.received
                .try_iter()
                .map(|v| v["command"].as_array().unwrap().clone())
                .collect()
        }

        /// Every message received, whole: a command with its request id.
        fn messages(&self) -> Vec<Value> {
            std::thread::sleep(Duration::from_millis(100));
            self.received.try_iter().collect()
        }

        fn emit(&self, line: &str) {
            self.event_tx.send(line.to_string()).unwrap();
        }
    }

    fn source_with_headers() -> PlayableSource {
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".into(), "rvah/0.1".into());
        headers.insert("Referer".into(), "https://ex.com".into());
        PlayableSource {
            url: "https://cdn.example.com/movie.mp4".into(),
            protocol: Protocol::Https,
            headers,
            subtitles: vec![],
            quality: None,
            audio_lang: None,
            expires_at: None,
            drm: None,
            never_block: Vec::new(),
        }
    }

    fn setup() -> (FakeMpv, MpvBackend) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let fake = fake_mpv(listener);
        let stream = TcpStream::connect(addr).unwrap();
        let reader = stream.try_clone().unwrap();
        let backend = MpvBackend::from_ipc(MpvIpc::from_stream(stream, reader)).unwrap();
        (fake, backend)
    }

    #[test]
    fn embedded_launch_targets_app_window_without_own_input_bindings() {
        let args = launch_args(Path::new("/tmp/rvah-mpv.sock"), Some(4242));
        assert!(args.iter().any(|arg| arg == "--wid=4242"));
        assert!(args.iter().any(|arg| arg == "--input-default-bindings=no"));
        assert!(args.iter().any(|arg| arg == "--input-cursor=no"));
    }

    #[test]
    fn player_errors_are_actionable_and_redacted() {
        assert!(actionable_mpv_error(Some("HTTP error 403"), None).contains("rejected"));
        assert!(actionable_mpv_error(Some("decoder failed"), None).contains("decoder"));
        let message =
            actionable_mpv_error(Some("GET /video?access_token=secret-token failed"), None);
        assert!(!message.contains("secret-token"));
    }

    /// The real transport still works end-to-end on unix: same suite entry
    /// point, actual `MpvIpc::connect` over a Unix socket.
    #[cfg(unix)]
    #[test]
    fn unix_socket_transport_connects_and_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("mpv.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (cmd_tx, cmd_rx) = channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let reader = BufReader::new(stream);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let v: Value = serde_json::from_str(&line).unwrap();
                if cmd_tx.send(v).is_err() {
                    break;
                }
            }
        });
        let mut backend = MpvBackend::connect(&socket).unwrap();
        backend.play().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let cmds: Vec<Value> = cmd_rx.try_iter().collect();
        assert!(cmds
            .iter()
            .any(|v| v["command"][0] == "set_property" && v["command"][1] == "pause"));
    }

    #[test]
    fn load_sends_headers_pause_and_loadfile_with_resume() {
        let (fake, mut backend) = setup();
        backend.load(&source_with_headers(), 42.5).unwrap();

        let cmds = fake.commands();
        // observe_property x2 first, then user-agent, header-fields, pause, loadfile.
        assert_eq!(cmds[0][0], "observe_property");
        assert_eq!(cmds[1][0], "observe_property");
        assert!(cmds
            .iter()
            .any(|c| c[0] == "set_property" && c[1] == "user-agent" && c[2] == "rvah/0.1"));
        assert!(cmds.iter().any(|c| c[0] == "set_property"
            && c[1] == "http-header-fields"
            && c[2] == json!(["Referer: https://ex.com"])));
        assert!(cmds
            .iter()
            .any(|c| c[0] == "set_property" && c[1] == "pause" && c[2] == json!(true)));
        // mpv 0.38 put a playlist index where loadfile's options were: a
        // load with its options third is refused from then on ("invalid
        // parameter"), and one with them fourth is refused before. So the
        // start is a property, set before a load that carries no option.
        let start = cmds
            .iter()
            .position(|c| c[0] == "set_property" && c[1] == "start")
            .expect("the start is set as a property");
        assert_eq!(cmds[start][2], "42.5");
        let load = cmds.iter().position(|c| c[0] == "loadfile").unwrap();
        assert!(start < load);
        assert_eq!(
            cmds[load],
            vec![
                json!("loadfile"),
                json!("https://cdn.example.com/movie.mp4"),
                json!("replace")
            ]
        );
    }

    #[test]
    fn a_load_mpv_refuses_is_an_error_and_not_a_wait_without_end() {
        // The app showed "Opening stream" for ever: mpv had answered the
        // load with an error, and nobody read the answer.
        let (fake, mut backend) = setup();
        backend.load(&source_with_headers(), 0.0).unwrap();
        let messages = fake.messages();
        let id = |name: &str| {
            messages
                .iter()
                .find(|m| m["command"][0] == name)
                .unwrap_or_else(|| panic!("no {name} in {messages:?}"))["request_id"]
                .clone()
        };
        // Another command's refusal is not the load's.
        fake.emit(&format!(
            r#"{{"request_id":{},"error":"property not found"}}"#,
            id("observe_property")
        ));
        assert_eq!(
            {
                std::thread::sleep(Duration::from_millis(100));
                backend.poll_events()
            },
            vec![]
        );
        fake.emit(&format!(
            r#"{{"request_id":{},"error":"invalid parameter"}}"#,
            id("loadfile")
        ));
        std::thread::sleep(Duration::from_millis(100));
        let events = backend.poll_events();
        assert_eq!(events.len(), 1, "{events:?}");
        let PlayerEvent::Error(err) = &events[0] else {
            panic!("expected an error, got {events:?}");
        };
        assert!(err.fatal);
        assert!(err.message.contains("invalid parameter"), "{}", err.message);
    }

    #[test]
    fn a_load_mpv_takes_is_no_error() {
        let (fake, mut backend) = setup();
        backend.load(&source_with_headers(), 0.0).unwrap();
        let messages = fake.messages();
        let id = messages
            .iter()
            .find(|m| m["command"][0] == "loadfile")
            .unwrap()["request_id"]
            .clone();
        fake.emit(&format!(
            r#"{{"request_id":{id},"error":"success","data":{{"playlist_entry_id":1}}}}"#
        ));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(backend.poll_events(), vec![]);
    }

    /// The fake takes whatever it is sent. This asks the mpv installed
    /// here, when there is one: a load in a shape it refuses, or a start it
    /// does not honour, shows only against the real program.
    #[cfg(unix)]
    #[test]
    fn the_mpv_installed_here_takes_the_load_and_starts_where_it_is_told() {
        let Some(mpv) = MpvBackend::find_mpv() else {
            eprintln!("no mpv on this machine: not checked against the real one");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("mpv.sock");
        // No window, no sound, no settings of the person's own.
        let mut child = Command::new(mpv)
            .args([
                "--no-config",
                "--idle=yes",
                "--no-terminal",
                "--vo=null",
                "--ao=null",
            ])
            .arg(format!("--input-ipc-server={}", socket.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !socket.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut backend = MpvBackend::connect(&socket).unwrap();
        let mut source = source_with_headers();
        source.headers.clear();
        // A picture mpv makes itself: eight seconds, nothing fetched.
        source.url = "av://lavfi:testsrc=duration=8:size=64x64:rate=10".into();
        backend.load(&source, 3.0).unwrap();
        backend.play().unwrap();
        let mut seen = Vec::new();
        let mut first_position = None;
        while first_position.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            for event in backend.poll_events() {
                if let PlayerEvent::Progress { position_secs } = &event {
                    first_position.get_or_insert(*position_secs);
                }
                seen.push(event);
            }
        }
        drop(backend);
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            !seen.iter().any(|e| matches!(e, PlayerEvent::Error(_))),
            "{seen:?}"
        );
        let first = first_position.unwrap_or_else(|| panic!("nothing played: {seen:?}"));
        assert!((3.0..4.0).contains(&first), "started at {first}: {seen:?}");
    }

    #[test]
    fn transport_commands_map_to_ipc() {
        let (fake, mut backend) = setup();
        backend.play().unwrap();
        backend.pause().unwrap();
        backend.seek(300.0).unwrap();
        backend.set_volume(0.5).unwrap();
        backend.stop().unwrap();

        let cmds = fake.commands();
        assert!(cmds
            .iter()
            .any(|c| c[0] == "set_property" && c[1] == "pause" && c[2] == json!(false)));
        assert!(cmds
            .iter()
            .any(|c| c[0] == "seek" && c[1] == json!(300.0) && c[2] == "absolute"));
        assert!(cmds
            .iter()
            .any(|c| c[0] == "set_property" && c[1] == "volume" && c[2] == json!(50.0)));
        assert!(cmds.iter().any(|c| c[0] == "stop"));
    }

    #[test]
    fn subtitles_added_and_selected() {
        let (fake, mut backend) = setup();
        let mut src = source_with_headers();
        src.subtitles.push(rvah_addon_sdk::SubtitleTrack {
            url: "https://cdn.example.com/en.srt".into(),
            lang: "en".into(),
            label: Some("English".into()),
            format: None,
        });
        backend.load(&src, 0.0).unwrap();
        backend.select_subtitle(Some(0)).unwrap();
        backend.select_subtitle(None).unwrap();

        let cmds = fake.commands();
        let sub_add = cmds
            .iter()
            .find(|c| c[0] == "sub-add")
            .expect("sub-add sent");
        assert_eq!(sub_add[1], "https://cdn.example.com/en.srt");
        assert_eq!(sub_add[3], "English");
        assert_eq!(sub_add[4], "en");
        assert!(cmds
            .iter()
            .any(|c| c[0] == "set_property" && c[1] == "sid" && c[2] == json!(1)));
        assert!(cmds
            .iter()
            .any(|c| c[0] == "set_property" && c[1] == "sid" && c[2] == json!("no")));
    }

    #[test]
    fn events_translate_to_player_events() {
        let (fake, mut backend) = setup();
        backend.load(&source_with_headers(), 0.0).unwrap();

        fake.emit(r#"{"event":"property-change","id":2,"name":"duration","data":100.5}"#);
        fake.emit(r#"{"event":"property-change","id":1,"name":"playback-time","data":7.25}"#);
        fake.emit(r#"{"event":"property-change","id":2,"name":"duration","data":100.5}"#);
        fake.emit(r#"{"event":"end-file","reason":"eof"}"#);
        std::thread::sleep(Duration::from_millis(100));

        let events = backend.poll_events();
        assert_eq!(
            events,
            vec![
                PlayerEvent::Loaded {
                    duration_secs: 100.5
                },
                PlayerEvent::Progress {
                    position_secs: 7.25
                },
                // duplicate duration suppressed
                PlayerEvent::Ended,
            ]
        );
    }

    #[test]
    fn end_file_error_is_fatal() {
        let (fake, mut backend) = setup();
        fake.emit(r#"{"event":"end-file","reason":"error","file_error":"unsupported codec"}"#);
        std::thread::sleep(Duration::from_millis(100));
        let events = backend.poll_events();
        assert_eq!(events.len(), 1);
        let PlayerEvent::Error(err) = &events[0] else {
            panic!("expected error event");
        };
        assert!(err.fatal);
        assert_eq!(err.code, PlayerErrorCode::UnsupportedMedia);
        assert!(err.message.contains("decoder") && err.message.contains("unsupported"));
    }
}
