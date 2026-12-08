//! The desktop app's way to the companion: the `rvah-tor-desktop serve`
//! process on this machine, asked over its control socket.
//!
//! The calls and their JSON answers are the Android companion's, so an
//! add-on with the `companion` permission sees no difference. One call a
//! connection: a line `{"method":…,"arg":…}` out, one line of JSON back.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rvah_addon_host::{Companion, CompanionError};

pub use crate::watched::{WatchedCompanion, COMPANION_MISSING, COMPANION_SILENT};

/// How long a call may take: preparing a stream waits for Tor for a few
/// seconds.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long any other call may take.
const LOOK_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a companion that was just started is given to open its socket.
const START_WAIT: Duration = Duration::from_secs(20);

/// Where the companion puts its control socket: in the person's runtime
/// folder when there is one, else beside its state.
pub fn socket_path(
    runtime: Option<OsString>,
    data_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let given = |value: Option<OsString>| value.filter(|v| !v.is_empty()).map(PathBuf::from);
    let folder = match given(runtime) {
        Some(runtime) => runtime.join("rvah-tor"),
        None => match given(data_home) {
            Some(data) => data.join("rvah-tor"),
            None => given(home)?.join(".local/share/rvah-tor"),
        },
    };
    Some(folder.join("control.sock"))
}

/// Starts the companion; false when it could not be started.
pub type Start = Box<dyn Fn() -> bool + Send + Sync>;

/// The companion on this machine.
pub struct SocketCompanion {
    socket: PathBuf,
    /// How a companion that is not running is started; none when its
    /// program is not to be found.
    start: Option<Start>,
    /// Held while one caller starts the companion, so that two do not.
    starting: Mutex<()>,
    start_wait: Duration,
}

impl SocketCompanion {
    pub fn new(socket: PathBuf, start: Option<Start>) -> Self {
        Self {
            socket,
            start,
            starting: Mutex::new(()),
            start_wait: START_WAIT,
        }
    }

    /// One call to a companion that is running.
    fn ask(&self, method: &str, arg: &str) -> std::io::Result<String> {
        let mut stream = UnixStream::connect(&self.socket)?;
        // Preparing a stream waits for Tor for a few seconds; anything else
        // is answered at once, or the companion hangs.
        let patience = if method == "prepare" {
            CALL_TIMEOUT
        } else {
            LOOK_TIMEOUT
        };
        stream.set_read_timeout(Some(patience))?;
        stream.set_write_timeout(Some(patience))?;
        let request = serde_json::json!({"method": method, "arg": arg});
        stream.write_all(format!("{request}\n").as_bytes())?;
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer)?;
        let answer = answer.trim_end();
        if answer.is_empty() {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(answer.to_owned())
    }
}

impl Companion for SocketCompanion {
    fn call(&self, method: &str, arg: &str) -> Result<String, CompanionError> {
        // Only the kind of a failure is passed on: its text can name paths.
        let failed = |e: std::io::Error| CompanionError::Failed(format!("{:?}", e.kind()));
        let not_running = |e: &std::io::Error| {
            matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            )
        };
        match self.ask(method, arg) {
            Ok(answer) => return Ok(answer),
            Err(e) if !not_running(&e) => return Err(failed(e)),
            Err(_) => {}
        }
        // A look at something that should be there starts nothing: a
        // companion that has gone has lost the stream with it.
        if !matches!(method, "prepare" | "warm") {
            return Err(CompanionError::Failed("NotRunning".into()));
        }
        let Some(start) = &self.start else {
            return Err(CompanionError::Missing);
        };
        let _starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
        // Another caller may have started it meanwhile.
        if let Ok(answer) = self.ask(method, arg) {
            return Ok(answer);
        }
        if !start() {
            return Err(CompanionError::Missing);
        }
        let began = Instant::now();
        loop {
            match self.ask(method, arg) {
                Ok(answer) => return Ok(answer),
                Err(e) if !not_running(&e) || began.elapsed() >= self.start_wait => {
                    return Err(failed(e))
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }
}

/// The companion's program: named by `RVAH_TOR_DESKTOP`, else beside this
/// app's own program, else on the path.
pub fn companion_program(
    named: Option<OsString>,
    beside: Option<&Path>,
    path: Option<OsString>,
) -> Option<PathBuf> {
    const NAME: &str = "rvah-tor-desktop";
    if let Some(named) = named.filter(|n| !n.is_empty()) {
        return Some(PathBuf::from(named));
    }
    beside
        .map(|dir| dir.join(NAME))
        .into_iter()
        .chain(path.iter().flat_map(|path| {
            std::env::split_paths(path)
                .map(|dir| dir.join(NAME))
                .collect::<Vec<_>>()
        }))
        .find(|candidate| candidate.is_file())
}

/// Starts `program` in the background as the companion (`serve`).
pub fn starter(program: PathBuf) -> Start {
    Box::new(move || {
        let child = std::process::Command::new(&program)
            .arg("serve")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match child {
            Ok(mut child) => {
                // It ends by itself when nothing has asked it for a while:
                // waited for here, so that it leaves nothing behind.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                true
            }
            Err(_) => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rvah-ui-companion-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A companion that answers every call with what it was asked.
    fn echo(listener: UnixListener) {
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let asked: serde_json::Value = serde_json::from_str(&line).unwrap();
                let answer = serde_json::json!({"asked": asked["method"], "with": asked["arg"]});
                stream.write_all(format!("{answer}\n").as_bytes()).unwrap();
            }
        });
    }

    #[test]
    fn a_call_is_one_line_out_and_one_line_back() {
        let dir = temp("call");
        let socket = dir.join("control.sock");
        echo(UnixListener::bind(&socket).unwrap());
        let companion = SocketCompanion::new(socket, None);
        let answer = companion.call("status", "0123456789abcdef").unwrap();
        assert_eq!(answer, r#"{"asked":"status","with":"0123456789abcdef"}"#);
        // Quotes and newlines in an argument stay inside it.
        let answer = companion.call("prepare", "{\"name\":\"a\nb\"}").unwrap();
        assert!(answer.contains(r#""asked":"prepare""#), "{answer}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn without_a_companion_or_its_program_it_is_missing() {
        let dir = temp("missing");
        let companion = SocketCompanion::new(dir.join("control.sock"), None);
        assert!(matches!(
            companion.call("warm", ""),
            Err(CompanionError::Missing)
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_companion_that_is_not_running_is_started_once() {
        let dir = temp("start");
        let socket = dir.join("control.sock");
        let started = Arc::new(AtomicU32::new(0));
        let start: Start = {
            let (socket, started) = (socket.clone(), started.clone());
            Box::new(move || {
                started.fetch_add(1, Ordering::SeqCst);
                echo(UnixListener::bind(&socket).unwrap());
                true
            })
        };
        let companion = SocketCompanion::new(socket, Some(start));
        assert!(companion.call("warm", "").unwrap().contains("warm"));
        assert!(companion.call("list", "").unwrap().contains("list"));
        assert_eq!(started.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_that_cannot_be_started_is_missing_and_one_that_never_listens_has_failed() {
        let dir = temp("nostart");
        let cannot = SocketCompanion::new(dir.join("a.sock"), Some(Box::new(|| false)));
        assert!(matches!(
            cannot.call("warm", ""),
            Err(CompanionError::Missing)
        ));
        let mut silent = SocketCompanion::new(dir.join("b.sock"), Some(Box::new(|| true)));
        silent.start_wait = Duration::from_millis(300);
        assert!(matches!(
            silent.call("warm", ""),
            Err(CompanionError::Failed(_))
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_call_that_begins_something_starts_the_companion() {
        // Asking how a stream stands, once a second, must not start a
        // companion that has gone: nothing would come of it but processes.
        let dir = temp("looks");
        let started = Arc::new(AtomicU32::new(0));
        let start: Start = {
            let started = started.clone();
            Box::new(move || {
                started.fetch_add(1, Ordering::SeqCst);
                false
            })
        };
        let companion = SocketCompanion::new(dir.join("control.sock"), Some(start));
        for method in ["status", "panel", "address", "stop", "list"] {
            assert!(
                matches!(companion.call(method, "x"), Err(CompanionError::Failed(_))),
                "{method}"
            );
        }
        assert_eq!(started.load(Ordering::SeqCst), 0);
        assert!(companion.call("warm", "").is_err());
        assert!(companion.call("prepare", "{}").is_err());
        assert_eq!(started.load(Ordering::SeqCst), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A companion that gives one answer to everything.
    struct Answers(Result<String, CompanionError>);
    impl Companion for Answers {
        fn call(&self, _method: &str, _arg: &str) -> Result<String, CompanionError> {
            match &self.0 {
                Ok(answer) => Ok(answer.clone()),
                Err(CompanionError::Missing) => Err(CompanionError::Missing),
                Err(CompanionError::Failed(why)) => Err(CompanionError::Failed(why.clone())),
            }
        }
    }
    fn watched(answer: Result<&str, CompanionError>) -> WatchedCompanion {
        WatchedCompanion::new(Arc::new(Answers(answer.map(str::to_owned))))
    }

    #[test]
    fn a_prepare_the_companion_could_not_take_for_its_own_reasons_is_remembered_once() {
        // Whatever the add-on then makes of it, no other release would have done better.
        let low = watched(Ok(
            r#"{"error":{"code":"low_storage","message":"not enough free storage"}}"#,
        ));
        assert!(low.call("prepare", "{}").is_ok());
        assert_eq!(
            low.take_trouble().as_deref(),
            Some("not enough free storage")
        );
        assert_eq!(low.take_trouble(), None, "told once");
        let busy = watched(Ok(r#"{"error":{"code":"busy","message":""}}"#));
        let _ = busy.call("prepare", "{}");
        assert_eq!(
            busy.take_trouble().as_deref(),
            Some("The RVAH Tor companion cannot take a stream now")
        );
        let missing = watched(Err(CompanionError::Missing));
        let _ = missing.call("prepare", "{}");
        assert_eq!(missing.take_trouble().as_deref(), Some(COMPANION_MISSING));
        let silent = watched(Err(CompanionError::Failed("TimedOut".into())));
        let _ = silent.call("prepare", "{}");
        assert_eq!(silent.take_trouble().as_deref(), Some(COMPANION_SILENT));
    }

    #[test]
    fn a_prepare_that_was_taken_or_turned_down_for_what_was_asked_is_no_trouble() {
        let taken = watched(Ok(r#"{"stream_id":"0123456789abcdef"}"#));
        let _ = taken.call("prepare", "{}");
        assert_eq!(taken.take_trouble(), None);
        // What was asked for cannot be prepared: that is for the add-on to judge.
        let bad = watched(Ok(
            r#"{"error":{"code":"bad_request","message":"the info hash is not valid"}}"#,
        ));
        let _ = bad.call("prepare", "{}");
        assert_eq!(bad.take_trouble(), None);
        // And only prepare is watched.
        let down = watched(Err(CompanionError::Missing));
        let _ = down.call("status", "x");
        assert_eq!(down.take_trouble(), None);
    }

    #[test]
    fn the_socket_is_where_the_companion_puts_it() {
        let os = |s: &str| Some(OsString::from(s));
        assert_eq!(
            socket_path(os("/run/user/1"), os("/d"), os("/h")),
            Some("/run/user/1/rvah-tor/control.sock".into())
        );
        assert_eq!(
            socket_path(None, os("/d"), os("/h")),
            Some("/d/rvah-tor/control.sock".into())
        );
        assert_eq!(
            socket_path(os(""), os(""), os("/h")),
            Some("/h/.local/share/rvah-tor/control.sock".into())
        );
        assert_eq!(socket_path(None, None, None), None);
    }

    #[test]
    fn the_program_is_the_one_named_then_the_one_beside_then_one_on_the_path() {
        let dir = temp("program");
        let (beside, on_path) = (dir.join("app"), dir.join("bin"));
        std::fs::create_dir_all(&beside).unwrap();
        std::fs::create_dir_all(&on_path).unwrap();
        let os = |p: &Path| Some(p.as_os_str().to_owned());
        assert_eq!(companion_program(None, Some(&beside), os(&on_path)), None);
        std::fs::write(on_path.join("rvah-tor-desktop"), "").unwrap();
        assert_eq!(
            companion_program(None, Some(&beside), os(&on_path)),
            Some(on_path.join("rvah-tor-desktop"))
        );
        std::fs::write(beside.join("rvah-tor-desktop"), "").unwrap();
        assert_eq!(
            companion_program(None, Some(&beside), os(&on_path)),
            Some(beside.join("rvah-tor-desktop"))
        );
        let named = dir.join("elsewhere");
        assert_eq!(
            companion_program(os(&named), Some(&beside), os(&on_path)),
            Some(named)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
