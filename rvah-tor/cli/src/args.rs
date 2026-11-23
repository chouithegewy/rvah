//! The command line, parsed by hand (no argument-parsing dependency).
//!
//! Error messages never repeat a value from the command line: the info hash
//! and the tracker URLs stay out of anything printed.

use std::path::PathBuf;

pub const USAGE: &str = "usage: rvah-tor-cli start --state DIR --cache DIR --info-hash HEX \
[--tracker URL]... [--runtime-s N] [--timeout-s N]";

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

    Ok(StartArgs {
        state: state.ok_or("--state is required")?,
        cache: cache.ok_or("--cache is required")?,
        info_hash: info_hash.ok_or("--info-hash is required")?,
        trackers,
        runtime_s,
        timeout_s,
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
}
