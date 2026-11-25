//! The command line, parsed by hand (no argument-parsing dependency).
//!
//! Error messages never repeat a value from the command line: the info hash
//! and the tracker URLs stay out of anything printed.

use rvah_tor::dir_sink::Want;
use std::net::SocketAddr;
use std::path::PathBuf;

pub const USAGE: &str = "usage: rvah-tor-cli start --state DIR --cache DIR --info-hash HEX \
[--tracker URL]... [--runtime-s N] [--timeout-s N] [--pool N] [--play-s N] [--player-buffer-s N] [--play-from-s N] \
[--cache-dir DIR [--cache-want nothing|file|everything]] [--peer ADDR]... [--audit-peers FILE]";

/// The default for `--timeout-s`.
const DEFAULT_TIMEOUT_S: u64 = 180;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartArgs {
    /// Tor's own state and cache go under here, in two sub-folders.
    pub state: PathBuf,
    /// The engine's cache; its contents are deleted on exit.
    pub cache: PathBuf,
    /// 40 hexadecimal characters.
    pub info_hash: String,
    pub trackers: Vec<String>,
    pub runtime_s: Option<u32>,
    pub timeout_s: u64,
    pub pool: Option<u32>,
    pub play_s: u64,
    /// Seconds of video the reader holds for itself, like a real player; 0
    /// reads at exactly the video's bitrate with no buffer of its own.
    pub player_buffer_s: u64,
    /// Extra peer addresses to try, as if a tracker had named them. The leak
    /// audit passes addresses that only a direct connection could reach.
    pub peers: Vec<SocketAddr>,
    /// Where to write every peer address the transport was asked to dial,
    /// one a line, on the way out. For the leak audit; the file is private.
    pub audit_peers: Option<PathBuf>,
    /// Where playback starts, in seconds into the film.
    pub play_from_s: u64,
    /// A folder that stands in for the person's own cache: every verified
    /// piece is handed to it, and it is kept on exit.
    pub cache_dir: Option<PathBuf>,
    /// What that cache asks to have fetched beyond what is played.
    pub cache_want: Want,
}

/// Parses the arguments after the program name.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<StartArgs, String> {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("start") => {}
        Some(_) => return Err("the only command is `start`".to_owned()),
        None => return Err("no command given".to_owned()),
    }

    let mut state = None;
    let mut cache = None;
    let mut info_hash = None;
    let mut trackers = Vec::new();
    let mut runtime_s = None;
    let mut timeout_s = DEFAULT_TIMEOUT_S;
    let mut pool = None;
    let mut play_s = 0;
    let mut player_buffer_s = 0;
    let mut peers = Vec::new();
    let mut audit_peers = None;
    let mut play_from_s = 0;
    let mut cache_dir = None;
    let mut cache_want = None;
    while let Some(flag) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--state" => state = Some(PathBuf::from(value("--state")?)),
            "--cache" => cache = Some(PathBuf::from(value("--cache")?)),
            "--info-hash" => {
                let hash = value("--info-hash")?;
                if !is_info_hash(&hash) {
                    return Err("the info hash must be 40 hexadecimal characters".to_owned());
                }
                info_hash = Some(hash);
            }
            "--tracker" => trackers.push(value("--tracker")?),
            "--runtime-s" => {
                runtime_s = Some(
                    value("--runtime-s")?
                        .parse()
                        .map_err(|_| "--runtime-s must be a whole number of seconds".to_owned())?,
                );
            }
            "--pool" => {
                let n: u32 = value("--pool")?
                    .parse()
                    .map_err(|_| "--pool must be a power of two at least 4")?;
                if n < 4 || !n.is_power_of_two() {
                    return Err("--pool must be a power of two at least 4".into());
                }
                pool = Some(n);
            }
            "--play-s" => {
                play_s = value("--play-s")?
                    .parse()
                    .map_err(|_| "--play-s must be a nonnegative whole number of seconds")?;
            }
            "--peer" => peers.push(
                value("--peer")?
                    .parse()
                    .map_err(|_| "--peer must be an address and a port, like 127.0.0.1:6881")?,
            ),
            "--audit-peers" => audit_peers = Some(PathBuf::from(value("--audit-peers")?)),
            "--play-from-s" => {
                play_from_s = value("--play-from-s")?
                    .parse()
                    .map_err(|_| "--play-from-s must be a nonnegative whole number of seconds")?;
            }
            "--cache-dir" => cache_dir = Some(PathBuf::from(value("--cache-dir")?)),
            "--cache-want" => {
                cache_want = Some(match value("--cache-want")?.as_str() {
                    "nothing" => Want::Nothing,
                    "file" => Want::PlayingFile,
                    "everything" => Want::Everything,
                    _ => return Err("--cache-want must be nothing, file or everything".into()),
                });
            }
            "--player-buffer-s" => {
                player_buffer_s = value("--player-buffer-s")?.parse().map_err(
                    |_| "--player-buffer-s must be a nonnegative whole number of seconds",
                )?;
            }
            "--timeout-s" => {
                timeout_s = value("--timeout-s")?
                    .parse()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .ok_or("--timeout-s must be a positive whole number of seconds")?;
            }
            _ => return Err("unknown argument".to_owned()),
        }
    }

    if cache_want.is_some() && cache_dir.is_none() {
        return Err("--cache-want needs --cache-dir".into());
    }
    Ok(StartArgs {
        state: state.ok_or("--state is required")?,
        cache: cache.ok_or("--cache is required")?,
        info_hash: info_hash.ok_or("--info-hash is required")?,
        trackers,
        runtime_s,
        timeout_s,
        pool,
        play_s,
        player_buffer_s,
        peers,
        audit_peers,
        play_from_s,
        cache_dir,
        cache_want: cache_want.unwrap_or(Want::PlayingFile),
    })
}

fn is_info_hash(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789ABCDEF01234567";

    fn parse_of(args: &[&str]) -> Result<StartArgs, String> {
        parse(args.iter().map(|a| a.to_string()))
    }

    fn full(extra: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = ["start", "--state", "s", "--cache", "c", "--info-hash", HASH]
            .map(String::from)
            .into();
        args.extend(extra.iter().map(|a| a.to_string()));
        args
    }

    #[test]
    fn the_required_arguments_alone_use_the_defaults() {
        let parsed = parse(full(&[])).unwrap();
        assert_eq!(parsed.state, PathBuf::from("s"));
        assert_eq!(parsed.cache, PathBuf::from("c"));
        assert_eq!(parsed.info_hash, HASH);
        assert!(parsed.trackers.is_empty());
        assert_eq!(parsed.runtime_s, None);
        assert_eq!(parsed.timeout_s, 180);
    }

    #[test]
    fn every_option_is_read_and_trackers_repeat() {
        let parsed = parse(full(&[
            "--tracker",
            "http://a.example/announce",
            "--runtime-s",
            "5400",
            "--tracker",
            "http://b.example/announce",
            "--timeout-s",
            "60",
        ]))
        .unwrap();
        assert_eq!(
            parsed.trackers,
            ["http://a.example/announce", "http://b.example/announce"]
        );
        assert_eq!(parsed.runtime_s, Some(5400));
        assert_eq!(parsed.timeout_s, 60);
    }

    #[test]
    fn a_non_hex_or_wrong_length_hash_is_rejected_without_echoing_it() {
        for bad in [
            "zz23456789abcdef0123456789abcdef01234567",
            "0123456789abcdef0123456789abcdef0123456",
            "0123456789abcdef0123456789abcdef012345678",
            "",
            "0123456789abcdef0123456789abcdef0123456é",
        ] {
            let args = ["start", "--state", "s", "--cache", "c", "--info-hash", bad];
            let err = parse_of(&args).unwrap_err();
            assert!(err.contains("40 hexadecimal"), "{err}");
            assert!(!err.contains(bad) || bad.is_empty(), "{err}");
        }
    }

    #[test]
    fn missing_or_malformed_arguments_are_errors() {
        assert!(parse_of(&[]).is_err());
        assert!(parse_of(&["stop"]).is_err());
        assert!(parse_of(&["start"]).is_err());
        let mut no_hash = full(&[]);
        no_hash.truncate(5);
        assert!(parse(no_hash).unwrap_err().contains("--info-hash"));
        let mut no_cache = full(&[]);
        no_cache.drain(3..5);
        assert!(parse(no_cache).unwrap_err().contains("--cache"));
        assert!(parse(full(&["--bogus"])).is_err());
        assert!(parse(full(&["--runtime-s"])).is_err());
        assert!(parse(full(&["--runtime-s", "ninety"])).is_err());
        assert!(parse(full(&["--timeout-s", "0"])).is_err());
        assert!(parse(full(&["--timeout-s", "-3"])).is_err());
    }

    #[test]
    fn an_unknown_argument_is_not_echoed() {
        let err = parse(full(&["--tracker-secret-flag"])).unwrap_err();
        assert!(!err.contains("secret"), "{err}");
    }
    #[test]
    fn pool_and_playback_options_are_parsed_and_validated() {
        let parsed = parse(full(&["--pool", "8", "--play-s", "120"])).unwrap();
        assert_eq!(parsed.pool, Some(8));
        assert_eq!(parsed.play_s, 120);
        for bad in ["0", "1", "2", "3", "7", "12", "-8", "many"] {
            assert!(
                parse(full(&["--pool", bad])).is_err(),
                "invalid pool accepted"
            );
        }
        assert!(parse(full(&["--play-s", "-1"])).is_err());
        assert_eq!(parse(full(&[])).unwrap().play_s, 0);
        assert_eq!(parse(full(&[])).unwrap().pool, None);
    }
    #[test]
    fn extra_peers_repeat_and_a_bad_one_is_not_echoed() {
        assert!(parse(full(&[])).unwrap().peers.is_empty());
        let parsed = parse(full(&["--peer", "127.0.0.1:5000", "--peer", "[::1]:5001"])).unwrap();
        assert_eq!(
            parsed.peers,
            [
                "127.0.0.1:5000".parse().unwrap(),
                "[::1]:5001".parse().unwrap()
            ]
        );
        let err = parse(full(&["--peer", "peer.example:5000"])).unwrap_err();
        assert!(err.contains("--peer"), "{err}");
        assert!(!err.contains("example"), "{err}");
        assert!(parse(full(&["--peer"])).is_err());
    }
    #[test]
    fn the_audit_file_is_optional() {
        assert_eq!(parse(full(&[])).unwrap().audit_peers, None);
        let parsed = parse(full(&["--audit-peers", "peers.txt"])).unwrap();
        assert_eq!(parsed.audit_peers, Some(PathBuf::from("peers.txt")));
        assert!(parse(full(&["--audit-peers"])).is_err());
    }
    #[test]
    fn the_player_buffer_is_whole_seconds_and_off_by_default() {
        assert_eq!(parse(full(&[])).unwrap().player_buffer_s, 0);
        let parsed = parse(full(&["--player-buffer-s", "50"])).unwrap();
        assert_eq!(parsed.player_buffer_s, 50);
        assert!(parse(full(&["--player-buffer-s", "-1"])).is_err());
        assert!(parse(full(&["--player-buffer-s", "long"])).is_err());
        assert!(parse(full(&["--player-buffer-s"])).is_err());
    }
    #[test]
    fn a_folder_cache_is_optional_and_wants_the_playing_file_unless_told() {
        let parsed = parse(full(&[])).unwrap();
        assert_eq!(parsed.cache_dir, None);
        let parsed = parse(full(&["--cache-dir", "kept"])).unwrap();
        assert_eq!(parsed.cache_dir, Some(PathBuf::from("kept")));
        assert_eq!(parsed.cache_want, Want::PlayingFile);
        for (word, want) in [
            ("nothing", Want::Nothing),
            ("file", Want::PlayingFile),
            ("everything", Want::Everything),
        ] {
            let parsed = parse(full(&["--cache-want", word, "--cache-dir", "kept"])).unwrap();
            assert_eq!(parsed.cache_want, want);
        }
        let err = parse(full(&["--cache-dir", "kept", "--cache-want", "all-of-it"])).unwrap_err();
        assert!(err.contains("--cache-want"), "{err}");
        assert!(!err.contains("all-of-it"), "{err}");
        // What a cache should want means nothing without a cache.
        let err = parse(full(&["--cache-want", "everything"])).unwrap_err();
        assert!(err.contains("--cache-dir"), "{err}");
        assert!(parse(full(&["--cache-dir"])).is_err());
    }
    #[test]
    fn playback_can_start_some_seconds_into_the_film() {
        assert_eq!(parse(full(&[])).unwrap().play_from_s, 0);
        let parsed = parse(full(&["--play-from-s", "367"])).unwrap();
        assert_eq!(parsed.play_from_s, 367);
        assert!(parse(full(&["--play-from-s", "-1"])).is_err());
        assert!(parse(full(&["--play-from-s", "half"])).is_err());
        assert!(parse(full(&["--play-from-s"])).is_err());
    }
}
