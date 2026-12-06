//! `rvah-tor-desktop`: the rvah-tor companion for a Linux desktop.
//!
//! `play` fetches one release through Tor with the same engine as the
//! Android companion, serves it to a player on this machine over a loopback
//! address, and starts mpv on it. What the stream is doing is drawn on the
//! player's screen and printed, one line a second.
//!
//! The link, the info hash, the trackers and the file's name are never
//! printed. No log subscriber is installed, so the engine's logs go nowhere.

mod http;
mod magnet;
mod mpv;
mod panel;

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rvah_tor::{DeadReason, Engine, PrepareRequest, State, StreamId, Tor, TorTransport};

const USAGE: &str =
    "usage: rvah-tor-desktop play LINK [--tracker URL]... [--runtime-s N] [--pool N] \
[--no-osd] [--no-player] [--player PROGRAM] [-- PLAYER-ARGUMENTS...]

LINK is a magnet link or an info hash; - reads it from standard input, which keeps\n\
it off the command line. Its trackers, and any given with --tracker, go to the\n\
engine beside its own list.
--runtime-s   the film's length in seconds: sets the bitrate the engine plans for
--pool        how many circuits to start with (a power of two, 4 or more)
--no-osd      do not draw the stream's details on the player's screen
--no-player   start no player: print the address and serve it until Ctrl-C
--player      the player to start (mpv); only mpv is drawn on, and only mpv is\n\
              handed the address in a private file: another player gets it as an\n\
              argument, which others on this machine can read
A stream that no player has open for ten minutes is stopped.";

/// How often the stream's status is read.
const POLL: Duration = Duration::from_millis(250);
/// How often it is shown.
const SHOW_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq)]
struct Args {
    release: magnet::Release,
    runtime_s: Option<u32>,
    pool: Option<u32>,
    osd: bool,
    player: Option<String>,
    player_args: Vec<String>,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    parse_from(args, || {
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        Ok(line)
    })
}

/// One at a time: two would share a cache, and each would empty the
/// other's on its way out. The file is held until the program ends.
fn instance_lock(state: &std::path::Path) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("lock"))?;
    file.try_lock().map_err(|_| io::ErrorKind::WouldBlock)?;
    Ok(file)
}

/// [`parse`], with where a link given as `-` is read from.
fn parse_from(
    args: impl IntoIterator<Item = String>,
    read_link: impl FnOnce() -> io::Result<String>,
) -> Result<Args, String> {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("play") => {}
        Some(_) => return Err("the only command is `play`".into()),
        None => return Err("no command given".into()),
    }
    let mut link = None;
    let mut trackers = Vec::new();
    let mut runtime_s = None;
    let mut pool = None;
    let mut osd = true;
    let mut player = Some("mpv".to_owned());
    let mut player_args = Vec::new();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--tracker" => trackers.push(value("--tracker")?),
            "--runtime-s" => {
                runtime_s = Some(
                    value("--runtime-s")?
                        .parse::<u32>()
                        .ok()
                        .filter(|s| *s > 0)
                        .ok_or("--runtime-s must be a positive whole number of seconds")?,
                );
            }
            "--pool" => {
                pool = Some(
                    value("--pool")?
                        .parse::<u32>()
                        .ok()
                        .filter(|n| *n >= 4 && n.is_power_of_two())
                        .ok_or("--pool must be a power of two at least 4")?,
                );
            }
            "--no-osd" => osd = false,
            "--no-player" => player = None,
            "--player" => player = Some(value("--player")?),
            "--" => player_args.extend(args.by_ref()),
            _ if arg.starts_with("--") => return Err("unknown argument".into()),
            _ if link.is_none() => link = Some(arg),
            _ => return Err("only one link can be played".into()),
        }
    }
    let mut link = link.ok_or("no link given")?;
    if link == "-" {
        link = read_link().map_err(|_| "no link could be read from standard input")?;
    }
    Ok(Args {
        release: magnet::parse(&link, &trackers)?,
        runtime_s,
        pool,
        osd,
        player,
        player_args,
    })
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("rvah-tor-desktop: {message}\n{USAGE}");
            return ExitCode::from(1);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("rvah-tor-desktop: no async runtime: {e}");
            return ExitCode::from(1);
        }
    };
    let code = runtime.block_on(run(args));
    // Everything is cleaned up; do not wait for background tasks to finish.
    std::process::exit(code);
}

/// A folder under the person's own, made private if it has to be made.
fn private_dir(
    base: Option<std::ffi::OsString>,
    fallback: &str,
    name: &str,
) -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let base = match base.filter(|b| !b.is_empty()) {
        Some(base) => PathBuf::from(base),
        None => {
            PathBuf::from(std::env::var_os("HOME").ok_or(io::ErrorKind::NotFound)?).join(fallback)
        }
    };
    let dir = base.join(name);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    Ok(dir)
}

struct EngineSource {
    engine: Arc<Engine>,
    id: StreamId,
    len: u64,
}
struct EngineReading(rvah_tor::Reader);
impl http::Reading for EngineReading {
    fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> http::Boxed<'a, io::Result<usize>> {
        Box::pin(self.0.read(buf))
    }
    fn keep_alive(&mut self) {
        self.0.keep_alive();
    }
}
impl http::Source for EngineSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn open(&self, offset: u64) -> http::Boxed<'_, io::Result<Box<dyn http::Reading>>> {
        Box::pin(async move {
            let reader = self
                .engine
                .open(&self.id, offset)
                .await
                .map_err(io::Error::other)?;
            Ok(Box::new(EngineReading(reader)) as Box<dyn http::Reading>)
        })
    }
}

/// Resolves when the program is asked to end: an interrupt from the
/// keyboard, a terminal that closed, or a plain kill.
async fn asked_to_end() {
    use tokio::signal::unix::{SignalKind, signal};
    async fn on(kind: SignalKind) {
        match signal(kind) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    }
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = on(SignalKind::terminate()) => {}
        _ = on(SignalKind::hangup()) => {}
    }
}

/// The sentence for a stream that died, as the TV app says it.
fn dead_sentence(reason: Option<DeadReason>) -> &'static str {
    match reason {
        Some(DeadReason::NoPeers) => "No peers for this release",
        Some(DeadReason::NoMetadata) => "The release's file list could not be fetched",
        Some(DeadReason::NoVideo) => "This release has no video file",
        Some(DeadReason::Stalled) | None => "The stream stopped",
    }
}

/// The path nobody can guess: 32 hexadecimal characters.
fn token() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("no random numbers"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

async fn run(args: Args) -> i32 {
    let began = Instant::now();
    let dirs = private_dir(
        std::env::var_os("XDG_DATA_HOME"),
        ".local/share",
        "rvah-tor",
    )
    .and_then(|state| {
        let cache = private_dir(std::env::var_os("XDG_CACHE_HOME"), ".cache", "rvah-tor")?;
        Ok((state, cache))
    });
    let (state, cache) = match dirs {
        Ok(dirs) => dirs,
        Err(e) => {
            eprintln!("rvah-tor-desktop: no folder for the state and the cache: {e}");
            return 1;
        }
    };
    let _lock = match instance_lock(&state) {
        Ok(lock) => lock,
        Err(_) => {
            eprintln!("rvah-tor-desktop: another one is running; it plays one stream at a time");
            return 1;
        }
    };
    let tor = match Tor::start(&state.join("state"), &state.join("cache")).await {
        Ok(tor) => tor,
        Err(e) => {
            eprintln!("rvah-tor-desktop: could not start Tor: {e:#}");
            return 1;
        }
    };
    let engine = match Engine::new(TorTransport::new(tor), cache.join("streams"), None).await {
        Ok(engine) => engine,
        Err(e) => {
            eprintln!("rvah-tor-desktop: could not start the engine: {e:#}");
            return 1;
        }
    };
    engine.set_pool(args.pool);
    // What a run that was killed left behind would count against this one's
    // cache; with the lock held, nothing here is anyone else's.
    engine.clear_cache().await;
    let request = PrepareRequest {
        info_hash: args.release.info_hash.clone(),
        name: "stream".into(),
        season: None,
        episode: None,
        runtime_s: args.runtime_s,
        trackers: args.release.trackers.clone(),
    };
    let id = match engine.prepare(request).await {
        Ok(id) => id,
        Err(e) => {
            let message = serde_json::to_value(&e)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "the stream could not be prepared".into());
            eprintln!("rvah-tor-desktop: {message}");
            return 1;
        }
    };
    // What mpv is handed goes where only the person can read it.
    let private = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| state.clone());
    let code = play(&engine, &id, &args, began, &private).await;
    engine.stop(&id);
    engine.clear_cache().await;
    code
}

/// Sees one stream through: waits for its file, serves it, starts the
/// player, and shows what the stream does until the player ends, the stream
/// dies or Ctrl-C. Returns the exit code; the caller stops the stream.
async fn play(
    engine: &Arc<Engine>,
    id: &StreamId,
    args: &Args,
    began: Instant,
    private: &std::path::Path,
) -> i32 {
    let mut panel = panel::Panel::new(began);
    let mut player: Option<mpv::Player> = None;
    let mut serving = false;
    let mut shown: Option<Instant> = None;
    // Ctrl-C, a closed terminal and a plain kill all end the same way: the
    // player is stopped and the caller empties the cache.
    let asked_to_end = asked_to_end();
    tokio::pin!(asked_to_end);
    let code = loop {
        let Some(status) = engine.status(id) else {
            eprintln!("rvah-tor-desktop: the stream is gone");
            break 2;
        };
        if status.state == State::Dead {
            eprintln!("rvah-tor-desktop: {}", dead_sentence(status.dead_reason));
            break 2;
        }
        if let (false, Some(len)) = (serving, status.file_bytes) {
            // The file is known: from here a player can open it; its reads
            // wait for what is not there yet.
            serving = true;
            let listener = match tokio::net::TcpListener::bind(("127.0.0.1", 0)).await {
                Ok(listener) => listener,
                Err(e) => {
                    eprintln!("rvah-tor-desktop: no loopback address to serve on: {e}");
                    break 1;
                }
            };
            let (Ok(address), Ok(token)) = (listener.local_addr(), token()) else {
                eprintln!("rvah-tor-desktop: no address to serve on");
                break 1;
            };
            let url = format!("http://{address}/{token}/stream/{id}");
            let source = Arc::new(EngineSource {
                engine: engine.clone(),
                id: id.clone(),
                len,
            });
            tokio::spawn(http::serve(listener, token, id.0.clone(), source));
            match &args.player {
                None => {
                    println!("serving at {url}\nopen it in a player on this machine; Ctrl-C ends")
                }
                Some(program) => {
                    match mpv::Player::spawn(program, &url, &args.player_args, private) {
                        Ok(started) => player = Some(started),
                        Err(e) => {
                            eprintln!("rvah-tor-desktop: could not start {program}: {e}");
                            break 1;
                        }
                    }
                }
            }
        }
        if shown.is_none_or(|shown| shown.elapsed() >= SHOW_EVERY) {
            let now = Instant::now();
            shown = Some(now);
            let lines = panel.lines(&status, now);
            println!(
                "{}",
                panel::one_line(began.elapsed(), &status, panel.rate())
            );
            if let (true, Some(player)) = (args.osd, player.as_mut()) {
                player.overlay(&panel::ass(&lines)).await;
            }
        }
        if let Some(ended) = player.as_mut().and_then(|p| p.ended()) {
            break if ended.success() { 0 } else { 3 };
        }
        tokio::select! {
            _ = &mut asked_to_end => break 130,
            _ = tokio::time::sleep(POLL) => {}
        }
    };
    if let Some(mut player) = player {
        player.stop();
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, String> {
        parse(list.iter().map(|s| s.to_string()))
    }
    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn play_takes_a_link_and_its_choices() {
        let a = args(&[
            "play",
            HASH,
            "--tracker",
            "https://t.example/a",
            "--runtime-s",
            "7200",
            "--pool",
            "32",
            "--no-osd",
            "--player",
            "/usr/bin/mpv",
            "--",
            "--vo=null",
            "--length=5",
        ])
        .unwrap();
        assert_eq!(a.release.info_hash, HASH);
        assert_eq!(a.release.trackers, ["https://t.example/a"]);
        assert_eq!((a.runtime_s, a.pool, a.osd), (Some(7200), Some(32), false));
        assert_eq!(a.player.as_deref(), Some("/usr/bin/mpv"));
        assert_eq!(a.player_args, ["--vo=null", "--length=5"]);
    }

    #[test]
    fn the_player_is_mpv_with_the_display_on_unless_said_otherwise() {
        let a = args(&["play", HASH, "--tracker", "https://t.example/a"]).unwrap();
        assert_eq!(
            (a.player.as_deref(), a.osd, a.pool, a.runtime_s),
            (Some("mpv"), true, None, None)
        );
        let b = args(&[
            "play",
            HASH,
            "--tracker",
            "https://t.example/a",
            "--no-player",
        ])
        .unwrap();
        assert_eq!(b.player, None);
    }

    #[test]
    fn what_is_wrong_on_the_command_line_is_said_without_repeating_it() {
        for list in [
            &["play"][..],
            &["start", HASH],
            &[
                "play",
                HASH,
                "--pool",
                "6",
                "--tracker",
                "https://t.example/a",
            ],
            &[
                "play",
                HASH,
                "--runtime-s",
                "0",
                "--tracker",
                "https://t.example/a",
            ],
            &["play", HASH, "--tracker"],
            &["play", HASH, HASH, "--tracker", "https://t.example/a"],
            &["play", HASH, "--loud", "--tracker", "https://t.example/a"],
        ] {
            let error = args(list).unwrap_err();
            assert!(
                !error.contains("0123456789") && !error.contains("example"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_dash_reads_the_link_from_standard_input() {
        // A command line can be read by anyone on the machine, and is kept
        // in the shell's history.
        let list = ["play", "-", "--runtime-s", "60"].map(String::from);
        let a = parse_from(list, || Ok(format!("  magnet:?xt=urn:btih:{HASH}\n"))).unwrap();
        assert_eq!(a.release.info_hash, HASH);
        assert_eq!(a.runtime_s, Some(60));
        let failed = parse_from(["play", "-"].map(String::from), || {
            Err(io::ErrorKind::BrokenPipe.into())
        });
        assert!(failed.is_err());
    }

    #[test]
    fn only_one_runs_at_a_time() {
        let dir =
            std::env::temp_dir().join(format!("rvah-tor-desktop-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = instance_lock(&dir).unwrap();
        assert!(instance_lock(&dir).is_err(), "a second one is refused");
        drop(first);
        assert!(
            instance_lock(&dir).is_ok(),
            "and let in when the first has gone"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dead_stream_is_named_as_on_the_tv() {
        assert_eq!(
            dead_sentence(Some(DeadReason::NoVideo)),
            "This release has no video file"
        );
        assert_eq!(dead_sentence(None), "The stream stopped");
    }

    #[test]
    fn tokens_are_long_and_differ() {
        let (a, b) = (token().unwrap(), token().unwrap());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }
}
