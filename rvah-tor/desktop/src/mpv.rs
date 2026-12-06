//! The player: mpv, started on the stream's address, with the debug display
//! drawn on its screen through its JSON IPC.

use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;

/// A player that was started, and the way to its screen when it is mpv.
pub struct Player {
    child: Child,
    socket: Option<PathBuf>,
    ipc: Option<OwnedWriteHalf>,
}

/// Whether `program` is mpv: only mpv is given a control socket and drawn on.
pub fn is_mpv(program: &str) -> bool {
    std::path::Path::new(program)
        .file_name()
        .is_some_and(|name| name == "mpv")
}

/// mpv's own arguments for a stream at `url`, before any the person added.
/// The demuxer's read-ahead is held to what the TV app's player keeps, so
/// that a start here is like a start there.
pub fn mpv_arguments(socket: &std::path::Path) -> Vec<String> {
    vec![
        "--no-terminal".into(),
        "--force-window=immediate".into(),
        "--title=RVAH Tor".into(),
        "--demuxer-max-bytes=64MiB".into(),
        format!("--input-ipc-server={}", socket.display()),
    ]
}

/// The command that puts `ass` on mpv's screen (or takes the overlay away,
/// for an empty text), as one line of its JSON IPC.
pub fn overlay_command(ass: &str) -> String {
    let command = if ass.is_empty() {
        serde_json::json!({"command": {"name": "osd-overlay", "id": 0, "format": "none", "data": ""}})
    } else {
        serde_json::json!({"command": {"name": "osd-overlay", "id": 0, "format": "ass-events",
                                       "data": ass, "res_x": 0, "res_y": 720}})
    };
    format!("{command}\n")
}

impl Player {
    /// Starts `program` on `url`. `extra` are the person's own arguments.
    pub fn spawn(program: &str, url: &str, extra: &[String]) -> io::Result<Player> {
        let mut command = Command::new(program);
        let socket = is_mpv(program).then(|| {
            let dir = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            dir.join(format!("rvah-tor-desktop-{}.sock", std::process::id()))
        });
        if let Some(socket) = &socket {
            let _ = std::fs::remove_file(socket);
            command.args(mpv_arguments(socket));
        }
        let child = command
            .args(extra)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Player {
            child,
            socket,
            ipc: None,
        })
    }

    /// Whether the player has ended, and how.
    pub fn ended(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// Draws `ass` on the player's screen. Does nothing for a player that
    /// is not mpv, and until mpv has opened its socket.
    pub async fn overlay(&mut self, ass: &str) {
        let Some(socket) = &self.socket else {
            return;
        };
        if self.ipc.is_none() {
            let Ok(stream) = UnixStream::connect(socket).await else {
                return;
            };
            let (mut read, write) = stream.into_split();
            // mpv answers every command and reports events: read and drop
            // them, or its side of the socket fills up.
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while matches!(read.read(&mut buf).await, Ok(n) if n > 0) {}
            });
            self.ipc = Some(write);
        }
        if let Some(ipc) = &mut self.ipc {
            let sent = tokio::time::timeout(
                Duration::from_secs(1),
                ipc.write_all(overlay_command(ass).as_bytes()),
            )
            .await;
            if !matches!(sent, Ok(Ok(()))) {
                self.ipc = None;
            }
        }
    }

    /// Ends the player if it still runs, and tidies its socket away.
    pub fn stop(&mut self) {
        if self.ended().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mpv_is_drawn_on() {
        assert!(is_mpv("mpv"));
        assert!(is_mpv("/usr/bin/mpv"));
        assert!(!is_mpv("vlc"));
        assert!(!is_mpv("/opt/mpv-build/other"));
    }

    #[test]
    fn the_overlay_is_one_json_line_with_the_text_escaped_for_json() {
        let line = overlay_command("{\\an7}a\"b");
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["command"]["name"], "osd-overlay");
        assert_eq!(v["command"]["format"], "ass-events");
        assert_eq!(v["command"]["data"], "{\\an7}a\"b");
        let clear: serde_json::Value = serde_json::from_str(&overlay_command("")).unwrap();
        assert_eq!(clear["command"]["format"], "none");
    }

    #[test]
    fn mpv_is_told_where_its_socket_is_and_keeps_its_terminal_quiet() {
        let args = mpv_arguments(std::path::Path::new("/run/user/1/x.sock"));
        assert!(args.contains(&"--input-ipc-server=/run/user/1/x.sock".to_string()));
        assert!(args.contains(&"--no-terminal".to_string()));
    }
}
