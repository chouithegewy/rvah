//! `rvah-tor-desktop`: the rvah-tor companion for a Linux desktop.
//!
//! `play` fetches one release through Tor with the same engine as the
//! Android companion, serves it to a player on this machine over a loopback
//! address, and starts mpv on it. What the stream is doing is drawn on the
//! player's screen and printed, one line a second.
//!
//! The link, the info hash, the trackers and the file's name are never
//! printed. No log subscriber is installed, so the engine's logs go nowhere.

mod control;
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

const USAGE: &str = "usage: rvah-tor-desktop serve [--pool N]\n\
       rvah-tor-desktop play LINK [--tracker URL]... [--runtime-s N] [--pool N] [--no-osd] [--no-player] [--player PROGRAM] [-- PLAYER-ARGUMENTS...]\n\
\n\
serve runs the companion in the background for a host on this machine (RVAH's\n\
desktop app): it answers the host on a control socket of the person's own and\n\
serves its streams on a loopback address. play fetches one release and plays it:\n";
const USAGE_PLAY: &str =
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

/// `serve` ends by itself when no host has asked anything for this long and
/// no stream runs.
const IDLE_EXIT: Duration = Duration::from_secs(600);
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

/// The most circuits a stream may grow to, as `RVAH_TOR_MAX_CIRCUITS` says
/// it: a number from 4 to 1024. Anything else is the default.
fn max_circuits(said: Option<&str>) -> Option<u32> {
    said?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (4..=1024).contains(n))
}

/// What `serve` takes: how many circuits a stream starts with, if said.
fn parse_serve(args: &[String]) -> Result<Option<u32>, String> {
    match args {
        [] => Ok(None),
        [flag, n] if flag == "--pool" => n
            .parse::<u32>()
            .ok()
            .filter(|n| *n >= 4 && n.is_power_of_two())
            .map(Some)
            .ok_or_else(|| "--pool must be a power of two at least 4".into()),
        _ => Err("serve takes --pool N and nothing else".into()),
    }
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
    let given: Vec<String> = std::env::args().skip(1).collect();
    if given.first().map(String::as_str) == Some("serve") {
        let pool = match parse_serve(&given[1..]) {
            Ok(pool) => pool,
            Err(message) => {
                eprintln!("rvah-tor-desktop: {message}\n{USAGE}{USAGE_PLAY}");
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
        let code = runtime.block_on(run_serve(pool));
        std::process::exit(code);
    }
    let args = match parse(given) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("rvah-tor-desktop: {message}\n{USAGE}{USAGE_PLAY}");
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

/// Whether no stream is running: a stream that died stays listed until a
/// host stops it, and a host that has gone never will.
fn nothing_runs(streams: &[rvah_tor::StreamStatus]) -> bool {
    streams.iter().all(|stream| stream.state == State::Dead)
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

/// Where a host finds the companion's control socket: in the person's
/// runtime folder when there is one, else beside the state.
fn control_socket(
    runtime: Option<std::ffi::OsString>,
    state: &std::path::Path,
) -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = match runtime.filter(|dir| !dir.is_empty()) {
        Some(runtime) => PathBuf::from(runtime).join("rvah-tor"),
        None => state.to_owned(),
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    Ok(dir.join("control.sock"))
}

struct EngineStreams(Arc<Engine>);
impl http::Streams for EngineStreams {
    fn source(&self, id: &str) -> Option<Arc<dyn http::Source>> {
        let id = StreamId(id.to_owned());
        // A stream can be opened from the moment its file is known.
        let len = self.0.status(&id)?.file_bytes?;
        Some(Arc::new(EngineSource {
            engine: self.0.clone(),
            id,
            len,
        }))
    }
}

struct EngineBackend {
    engine: Arc<Engine>,
    tor: Arc<Tor>,
    /// The loopback address and the random path, up to the stream's id.
    base: String,
    /// The debug display of each stream, from when it was asked for.
    panels: std::sync::Mutex<std::collections::HashMap<String, panel::Panel>>,
    /// When a host last asked anything.
    asked: std::sync::Mutex<Instant>,
}
impl EngineBackend {
    fn touch(&self) {
        *self.asked.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }
}
impl control::Backend for EngineBackend {
    fn prepare(
        &self,
        request: PrepareRequest,
    ) -> http::Boxed<'_, Result<StreamId, rvah_tor::PrepareError>> {
        self.touch();
        Box::pin(async move {
            let id = self.engine.prepare(request).await?;
            self.panels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(id.0.clone())
                .or_insert_with(|| panel::Panel::new(Instant::now()));
            Ok(id)
        })
    }
    fn status(&self, id: &StreamId) -> Option<rvah_tor::StreamStatus> {
        self.touch();
        self.engine.status(id)
    }
    fn panel(&self, id: &StreamId) -> Option<Vec<String>> {
        self.touch();
        let status = self.engine.status(id)?;
        let now = Instant::now();
        let mut panels = self.panels.lock().unwrap_or_else(|e| e.into_inner());
        let panel = panels
            .entry(id.0.clone())
            .or_insert_with(|| panel::Panel::new(now));
        Some(panel.lines(&status, now))
    }
    fn list(&self) -> Vec<rvah_tor::StreamStatus> {
        self.touch();
        self.engine.list()
    }
    fn stop(&self, id: &StreamId) {
        self.touch();
        self.panels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id.0);
        self.engine.stop(id);
    }
    fn tor(&self) -> (bool, u8, bool) {
        self.touch();
        let status = self.tor.status();
        (status.ready, status.progress, status.blocked.is_some())
    }
    fn address(&self, id: &StreamId) -> String {
        format!("{}{id}", self.base)
    }
}

/// `serve`: the companion in the background. A host on this machine asks
/// it over its control socket, and a player reads its streams from a
/// loopback address, until it is asked to end.
async fn run_serve(pool: Option<u32>) -> i32 {
    let Started {
        state,
        tor,
        engine,
        _lock,
    } = match start(pool).await {
        Ok(started) => started,
        Err(code) => return code,
    };
    let listening = async {
        let streams = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let base = format!("http://{}/", streams.local_addr()?);
        let socket = control_socket(std::env::var_os("XDG_RUNTIME_DIR"), &state)?;
        // With the lock held, a socket that is there is a dead run's.
        let _ = std::fs::remove_file(&socket);
        let control = tokio::net::UnixListener::bind(&socket)?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok::<_, io::Error>((streams, base, control, socket, token()?))
    };
    let (streams, base, control, socket, token) = match listening.await {
        Ok(listening) => listening,
        Err(e) => {
            eprintln!("rvah-tor-desktop: could not listen: {e}");
            return 1;
        }
    };
    let backend = Arc::new(EngineBackend {
        engine: engine.clone(),
        tor,
        base: format!("{base}{token}/stream/"),
        panels: Default::default(),
        asked: std::sync::Mutex::new(Instant::now()),
    });
    let serving = tokio::spawn(http::serve_streams(
        streams,
        token,
        Arc::new(EngineStreams(engine.clone())),
        http::KEEP_ALIVE_EVERY,
    ));
    let answering = tokio::spawn(control::serve(control, backend.clone()));
    println!(
        "rvah-tor-desktop: in the background; control socket {}",
        socket.display()
    );
    // Like the companion on a TV, it does not stay for ever once nobody
    // needs it: the host starts it again when it does.
    let idle = async {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let asked = *backend.asked.lock().unwrap_or_else(|e| e.into_inner());
            if nothing_runs(&engine.list()) && asked.elapsed() >= IDLE_EXIT {
                break;
            }
        }
    };
    tokio::select! {
        _ = asked_to_end() => {}
        _ = idle => {}
    }
    answering.abort();
    serving.abort();
    let _ = std::fs::remove_file(&socket);
    for stream in engine.list() {
        engine.stop(&StreamId(stream.stream_id));
    }
    engine.clear_cache().await;
    0
}

/// The engine, started: Tor, the cache emptied of what an earlier run left,
/// and the lock that keeps a second one out.
struct Started {
    state: PathBuf,
    tor: Arc<Tor>,
    engine: Arc<Engine>,
    _lock: std::fs::File,
}

/// Starts Tor and the engine, or says why not and gives the exit code.
async fn start(pool: Option<u32>) -> Result<Started, i32> {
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
            return Err(1);
        }
    };
    let _lock = match instance_lock(&state) {
        Ok(lock) => lock,
        Err(_) => {
            eprintln!("rvah-tor-desktop: another one is running; it plays one stream at a time");
            return Err(1);
        }
    };
    let tor = match Tor::start(&state.join("state"), &state.join("cache")).await {
        Ok(tor) => tor,
        Err(e) => {
            eprintln!("rvah-tor-desktop: could not start Tor: {e:#}");
            return Err(1);
        }
    };
    let engine =
        match Engine::new(TorTransport::new(tor.clone()), cache.join("streams"), None).await {
            Ok(engine) => engine,
            Err(e) => {
                eprintln!("rvah-tor-desktop: could not start the engine: {e:#}");
                return Err(1);
            }
        };
    engine.set_pool(pool);
    engine.set_pool_max(max_circuits(
        std::env::var("RVAH_TOR_MAX_CIRCUITS").ok().as_deref(),
    ));
    // What a run that was killed left behind would count against this one's
    // cache; with the lock held, nothing here is anyone else's.
    engine.clear_cache().await;
    Ok(Started {
        state,
        tor,
        engine,
        _lock,
    })
}

async fn run(args: Args) -> i32 {
    let began = Instant::now();
    let Started {
        state,
        tor: _,
        engine,
        _lock,
    } = match start(args.pool).await {
        Ok(started) => started,
        Err(code) => return code,
    };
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
    fn serve_takes_a_pool_and_nothing_else() {
        let list = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_serve(&list(&[])), Ok(None));
        assert_eq!(max_circuits(Some(" 512 ")), Some(512));
        assert_eq!(max_circuits(Some("2000")), None);
        assert_eq!(max_circuits(Some("many")), None);
        assert_eq!(max_circuits(None), None);
        assert_eq!(parse_serve(&list(&["--pool", "32"])), Ok(Some(32)));
        assert!(parse_serve(&list(&["--pool", "5"])).is_err());
        assert!(parse_serve(&list(&["--loud"])).is_err());
    }

    #[test]
    fn the_control_socket_is_in_a_folder_of_the_persons_own() {
        use std::os::unix::fs::PermissionsExt;
        let base =
            std::env::temp_dir().join(format!("rvah-tor-desktop-sock-{}", std::process::id()));
        let state = base.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let with = control_socket(Some(base.join("run").into_os_string()), &state).unwrap();
        assert_eq!(with, base.join("run/rvah-tor/control.sock"));
        let mode = std::fs::metadata(base.join("run/rvah-tor"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        assert_eq!(
            control_socket(None, &state).unwrap(),
            state.join("control.sock")
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_stream_that_died_does_not_keep_the_companion_running() {
        let stream = |state: &str| -> rvah_tor::StreamStatus {
            serde_json::from_value(serde_json::json!({
                "stream_id": "0123456789abcdef", "state": state, "stage": null, "tor_progress": 100,
                "peers_found": 0, "peers_live": 0, "buffered_s": 0.0, "needed_s": 10.0, "file_name": null,
                "file_bytes": null, "bitrate_bps": null, "cache_bytes": 0, "cache_cap_bytes": 0,
                "low_storage": false, "warning": null, "tunnels": 0, "swaps": 0, "tunnels_ejected": 0,
                "wasted_bytes": 0, "dead_reason": null
            }))
            .unwrap()
        };
        assert!(nothing_runs(&[]));
        assert!(nothing_runs(&[stream("dead")]));
        assert!(!nothing_runs(&[stream("dead"), stream("ready")]));
        assert!(!nothing_runs(&[stream("starting")]));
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
