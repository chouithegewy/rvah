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
    playlist: Option<PathBuf>,
    ipc: Option<OwnedWriteHalf>,
}

/// Whether `program` is mpv: only mpv is given a control socket and drawn on.
pub fn is_mpv(program: &str) -> bool {
    std::path::Path::new(program)
        .file_name()
        .is_some_and(|name| name == "mpv")
}

/// How a player is started: its arguments, and for mpv the file its
/// address is written to and its control socket, both under `dir`.
pub struct Launch {
    pub args: Vec<String>,
    pub playlist: Option<PathBuf>,
    pub socket: Option<PathBuf>,
}

/// How `program` is started on `url` with the person's own arguments `extra`.
pub fn launch(program: &str, url: &str, extra: &[String], dir: &std::path::Path) -> Launch {
    if !is_mpv(program) {
        // Another player has to be told on its command line, where anyone
        // on the machine can read it.
        let mut args = extra.to_vec();
        args.push(url.to_owned());
        return Launch {
            args,
            playlist: None,
            socket: None,
        };
    }
    let name = format!("rvah-tor-desktop-{}", std::process::id());
    let playlist = dir.join(format!("{name}.m3u"));
    let socket = dir.join(format!("{name}.sock"));
    // The demuxer's read-ahead is held to what the TV app's player keeps,
    // so that a start here is like a start there.
    let mut args = vec![
        "--no-terminal".to_owned(),
        "--force-window=immediate".to_owned(),
        "--title=RVAH Tor".to_owned(),
        "--demuxer-max-bytes=64MiB".to_owned(),
        format!("--input-ipc-server={}", socket.display()),
        format!("--playlist={}", playlist.display()),
    ];
    args.extend(extra.iter().cloned());
    Launch {
        args,
        playlist: Some(playlist),
        socket: Some(socket),
    }
}

/// Writes `text` to `path`, readable and writable by the person alone.
pub fn write_private(path: &std::path::Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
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
    /// Starts `program` on `url`. `extra` are the person's own arguments;
    /// `dir` is a folder of the person's own for what mpv is handed.
    pub fn spawn(
        program: &str,
        url: &str,
        extra: &[String],
        dir: &std::path::Path,
    ) -> io::Result<Player> {
        let plan = launch(program, url, extra, dir);
        if let Some(playlist) = &plan.playlist {
            write_private(playlist, &format!("{url}\n"))?;
        }
        if let Some(socket) = &plan.socket {
            let _ = std::fs::remove_file(socket);
        }
        let child = Command::new(program)
            .args(&plan.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let child = match child {
            Ok(child) => child,
            Err(e) => {
                if let Some(playlist) = &plan.playlist {
                    let _ = std::fs::remove_file(playlist);
                }
                return Err(e);
            }
        };
        Ok(Player {
            child,
            socket: plan.socket,
            playlist: plan.playlist,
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
        for left in [&self.socket, &self.playlist].into_iter().flatten() {
            let _ = std::fs::remove_file(left);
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

    const URL: &str = "http://127.0.0.1:4000/tokentokentoken/stream/0123456789abcdef";

    #[test]
    fn the_address_is_kept_off_mpvs_command_line() {
        // Anyone on the machine can read a command line; the address holds
        // the path that keeps others out of the stream.
        let dir = std::path::Path::new("/run/user/1");
        let plan = launch("/usr/bin/mpv", URL, &["--vo=null".to_string()], dir);
        assert!(
            plan.args
                .iter()
                .all(|a| !a.contains("tokentoken") && !a.contains("4000")),
            "{:?}",
            plan.args
        );
        let playlist = plan.playlist.expect("mpv reads the address from a file");
        assert!(playlist.starts_with(dir));
        assert!(
            plan.args
                .contains(&format!("--playlist={}", playlist.display()))
        );
        let socket = plan.socket.expect("mpv is given a control socket");
        assert!(
            plan.args
                .contains(&format!("--input-ipc-server={}", socket.display()))
        );
        assert!(plan.args.contains(&"--no-terminal".to_string()));
        assert_eq!(plan.args.last().map(String::as_str), Some("--vo=null"));
    }

    #[test]
    fn another_player_is_given_the_address_itself() {
        let plan = launch(
            "vlc",
            URL,
            &["-f".to_string()],
            std::path::Path::new("/run/user/1"),
        );
        assert_eq!(plan.args, ["-f", URL]);
        assert!(plan.playlist.is_none() && plan.socket.is_none());
    }

    #[test]
    fn what_is_written_for_the_player_is_the_persons_alone() {
        use std::os::unix::fs::PermissionsExt;
        let path =
            std::env::temp_dir().join(format!("rvah-tor-desktop-test-{}", std::process::id()));
        write_private(&path, "line\n").unwrap();
        // Written again over what is there, as a second run would.
        write_private(&path, "other\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "other\n");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_file(&path).unwrap();
    }
}
