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

/// How long a call may take: preparing a stream waits for Tor for a few
/// seconds.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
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
        stream.set_read_timeout(Some(CALL_TIMEOUT))?;
        stream.set_write_timeout(Some(CALL_TIMEOUT))?;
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
            companion.call("list", ""),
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
            cannot.call("list", ""),
            Err(CompanionError::Missing)
        ));
        let mut silent = SocketCompanion::new(dir.join("b.sock"), Some(Box::new(|| true)));
        silent.start_wait = Duration::from_millis(300);
        assert!(matches!(
            silent.call("list", ""),
            Err(CompanionError::Failed(_))
        ));
        std::fs::remove_dir_all(dir).unwrap();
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
