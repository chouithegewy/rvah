//! `rvah-tor-cli start`: prepares one stream from a bare info hash through
//! Tor, prints its progress, and measures how long the start takes.
//!
//! Output: one JSON line per second (the stream's status plus `t_s`, the
//! seconds since the start), then one final line with the result and the
//! timings. Exit code: 0 ready, 2 dead, 3 timeout, 1 usage or start error.
//!
//! No log subscriber is installed, so the engine's logs (which carry torrent
//! names) go nowhere; nothing is written to disk but the cache and the Tor
//! state, and the cache is emptied on the way out.

mod args;
mod playback;
mod player;
mod timings;

use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use rvah_tor::{Engine, PrepareRequest, State, StreamId, Tor, TorTransport, Transport as _};
use serde_json::json;

use args::StartArgs;
use timings::{Timings, status_line, tenths};

/// How often the status is sampled for the timings.
const POLL: Duration = Duration::from_millis(100);
/// How often a status line is printed.
const PRINT_EVERY: Duration = Duration::from_secs(1);
/// How long to wait for a stopped stream's files to go before deleting them.
const CLEANUP_WAIT: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    let args = match args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("rvah-tor-cli: {message}\n{}", args::USAGE);
            return ExitCode::from(1);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("rvah-tor-cli: no async runtime: {e}");
            return ExitCode::from(1);
        }
    };
    let code = runtime.block_on(run(args));
    // Everything is cleaned up; do not wait for background tasks to finish.
    std::process::exit(code);
}

async fn run(args: StartArgs) -> i32 {
    let began = Instant::now();
    let tor = match Tor::start(&args.state.join("state"), &args.state.join("cache")).await {
        Ok(tor) => tor,
        Err(e) => {
            eprintln!("rvah-tor-cli: could not start Tor: {e:#}");
            return 1;
        }
    };
    let transport = TorTransport::new(tor);
    let engine = match Engine::new(transport.clone(), args.cache.clone(), None).await {
        Ok(engine) => engine,
        Err(e) => {
            eprintln!("rvah-tor-cli: could not start the engine: {e:#}");
            return 1;
        }
    };
    engine.set_pool(args.pool);
    engine.set_extra_peers(args.peers.clone());
    if let Some(dir) = &args.cache_dir {
        match rvah_tor::dir_sink::DirSink::new(dir.clone(), args.cache_want) {
            Ok(sink) => engine.set_cache_sink(Some(std::sync::Arc::new(sink))),
            Err(e) => {
                eprintln!(
                    "rvah-tor-cli: could not open the cache folder: {}",
                    e.kind()
                );
                return 1;
            }
        }
    }
    let request = PrepareRequest {
        info_hash: args.info_hash.clone(),
        name: String::new(),
        season: None,
        episode: None,
        runtime_s: args.runtime_s,
        trackers: args.trackers.clone(),
    };

    let mut timings = Timings::default();
    let mut id: Option<StreamId> = None;
    let mut swaps = 0;
    let mut last_print: Option<Instant> = None;
    let mut interrupt = std::pin::pin!(tokio::signal::ctrl_c());
    let timeout = Duration::from_secs(args.timeout_s);
    let play_stats = std::sync::Arc::new(std::sync::Mutex::new(playback::PlaybackStats::default()));
    let mut player: Option<tokio::task::JoinHandle<Result<(), ()>>> = None;
    let mut peak_cache_bytes = 0u64;
    let mut max_ahead_bytes = 0u64;
    let mut tunnels_ejected = 0u32;
    let mut wasted_bytes = 0u64;
    // Lost races, cancelled requests, repeated blocks, timed-out blocks.
    let mut waste = (0u64, 0u64, 0u64, 0u64, 0u64);
    // The engine's peer counters, as the last status gave them.
    let mut peers = serde_json::Value::Null;
    let mut last_tunnels = 0u32;
    // Handed to the cache, fetched for it alone, and pieces it missed.
    let mut cache = (0u64, 0u64, 0u64);

    let (result, code) = loop {
        let now = Instant::now();
        let t_s = now.duration_since(began).as_secs_f64();
        let (tor_ready, tor_progress) = transport.ready();

        // Prepare once Tor has moved, so that `prepare` itself never waits.
        if id.is_none() && (tor_ready || tor_progress > 0) {
            match engine.prepare(request.clone()).await {
                Ok(new_id) => id = Some(new_id),
                Err(e) => {
                    eprintln!("rvah-tor-cli: {e}");
                    break ("error", 1);
                }
            }
        }
        let status = id.as_ref().and_then(|id| engine.status(id));
        timings.observe(t_s, tor_ready, status.as_ref());
        if let Some(status) = &status {
            swaps = status.swaps;
            peak_cache_bytes = peak_cache_bytes.max(status.cache_bytes);
            max_ahead_bytes = max_ahead_bytes.max(
                (status.buffered_s as f64 * status.bitrate_bps.unwrap_or(0) as f64 / 8.0) as u64,
            );
            tunnels_ejected = status.tunnels_ejected;
            wasted_bytes = status.wasted_bytes;
            waste = (
                status.wasted_race_bytes,
                status.wasted_cancelled_bytes,
                status.repeated_blocks,
                status.timed_out_blocks,
                status.unscheduled_requests,
            );
            peers = json!({"at_ready": status.peers_at_ready, "let_go": status.peers_let_go,
                "turned_away": status.answers_turned_away, "dialled_again": status.answers_dialled_again,
                "failed_checks": status.failed_checks, "struck": status.peers_struck,
                "banned": status.peers_banned, "circuits_replaced": status.circuits_replaced_for_bad_blocks});
            last_tunnels = status.tunnels;
            cache = (
                status.cache_handed_off_bytes,
                status.cache_fill_bytes,
                status.cache_missed_pieces,
            );
        }

        if args.play_s > 0
            && player.is_none()
            && status.as_ref().is_some_and(|s| s.state == State::Ready)
        {
            let id = id.as_ref().unwrap().clone();
            let rate = status
                .as_ref()
                .and_then(|s| s.bitrate_bps)
                .unwrap_or(8_000_000);
            let file_bytes = status.as_ref().and_then(|s| s.file_bytes);
            let from = player::start_offset(args.play_from_s, rate, file_bytes);
            player = Some(if args.player_buffer_s > 0 {
                tokio::spawn(player::play(
                    engine.clone(),
                    id,
                    args.play_s,
                    args.player_buffer_s as f64,
                    rate,
                    from,
                    play_stats.clone(),
                ))
            } else {
                tokio::spawn(playback::play(
                    engine.clone(),
                    id,
                    args.play_s,
                    rate,
                    from,
                    play_stats.clone(),
                ))
            });
        }
        let playback_done = if player.as_ref().is_some_and(|p| p.is_finished()) {
            Some(player.take().unwrap().await.is_ok_and(|r| r.is_ok()))
        } else {
            None
        };
        let outcome = if let Some(ok) = playback_done {
            Some((
                if ok { "played" } else { "playback_error" },
                if ok { 0 } else { 4 },
            ))
        } else {
            match status.as_ref().map(|s| s.state) {
                Some(State::Ready) if args.play_s == 0 => Some(("ready", 0)),
                Some(State::Dead) => Some(("dead", 2)),
                _ if timings.ready.is_none() && now.duration_since(began) >= timeout => {
                    Some(("timeout", 3))
                }
                _ => None,
            }
        };
        if outcome.is_some() || last_print.is_none_or(|at| now.duration_since(at) >= PRINT_EVERY) {
            last_print = Some(now);
            let line = match &status {
                Some(status) => status_line(status, tenths(t_s)),
                None => json!({
                    "t_s": tenths(t_s),
                    "state": "starting",
                    "stage": "tor",
                    "tor_progress": tor_progress,
                }),
            };
            println!("{line}");
        }
        if let Some(outcome) = outcome {
            break outcome;
        }

        tokio::select! {
            _ = tokio::time::sleep(POLL) => {}
            _ = &mut interrupt => break ("interrupted", 1),
        }
    };

    if let Some(player) = player {
        player.abort();
        let _ = player.await;
    }
    // Before the stream is stopped: its peers are forgotten with it.
    let dialled = engine.dialled_peers();
    if let Some(path) = &args.audit_peers
        && let Err(e) = write_private(path, &dialled)
    {
        eprintln!("rvah-tor-cli: could not write the audit file: {}", e.kind());
    }
    clean_up(engine, id, &args.cache).await;
    let rounded = Timings {
        tor_ready: timings.tor_ready.map(tenths),
        first_peer: timings.first_peer.map(tenths),
        metadata: timings.metadata.map(tenths),
        ready: timings.ready.map(tenths),
    };
    let stats = play_stats.lock().unwrap().clone();
    let mut final_line = rounded.final_line(result, swaps, peak_rss_kb());
    final_line["playback"] = json!({"requested_s":args.play_s,"bytes":stats.bytes,"elapsed_s":tenths(stats.elapsed_s),
        "stalls":stats.stalls,"stall_s":tenths(stats.stall_s),"first_read_s":stats.first_read_s,"eof":stats.eof});
    final_line["peak_cache_bytes"] = json!(peak_cache_bytes);
    final_line["max_ahead_bytes"] = json!(max_ahead_bytes);
    final_line["tunnels_ejected"] = json!(tunnels_ejected);
    final_line["tunnels"] = json!(last_tunnels);
    final_line["wasted_bytes"] = json!(wasted_bytes);
    final_line["waste"] = json!({"lost_race": waste.0, "cancelled": waste.1,
        "repeated_blocks": waste.2, "timed_out_blocks": waste.3, "unscheduled_requests": waste.4});
    final_line["peers"] = peers;
    final_line["player"] = json!({"buffer_s": stats.buffer_s, "played_s": tenths(stats.played_s)});
    final_line["cpu_s"] = json!(cpu_seconds().map(tenths));
    final_line["dialled_peers"] = json!(dialled.len());
    if args.cache_dir.is_some() {
        final_line["cache"] = json!({"handed_off_bytes": cache.0, "fill_bytes": cache.1,
            "missed_pieces": cache.2});
    }
    println!("{final_line}");
    code
}

/// Stops the stream, waits for its files to go, and empties the cache
/// directory, so that a run leaves nothing behind.
async fn clean_up(engine: std::sync::Arc<Engine>, id: Option<StreamId>, cache: &Path) {
    if let Some(id) = &id {
        engine.stop(id);
        let folder = cache.join(&id.0);
        let began = Instant::now();
        while folder.exists() && began.elapsed() < CLEANUP_WAIT {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    drop(engine);

    let emptied = std::fs::read_dir(cache).is_ok_and(|entries| {
        entries.flatten().fold(true, |all_gone, entry| {
            let path = entry.path();
            let removed = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            all_gone && removed.is_ok()
        })
    });
    if !emptied && cache.exists() {
        eprintln!("rvah-tor-cli: could not delete everything in the cache directory");
    }
}

/// Writes the addresses one a line to a file only this user can read.
fn write_private(path: &Path, addresses: &[std::net::SocketAddr]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    for address in addresses {
        writeln!(file, "{address}")?;
    }
    Ok(())
}

/// User plus system CPU seconds of this process, where the system reports
/// them. The clock ticks 100 times a second on Linux and on Android.
fn cpu_seconds() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The command name may hold spaces; the fields after it do not. The first
    // of them is field 3, and the user and system ticks are fields 14 and 15.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let user: u64 = fields.nth(11)?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    Some((user + system) as f64 / 100.0)
}

/// The peak resident memory of this process in kB (`VmHWM`), where the
/// system reports it.
fn peak_rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}
