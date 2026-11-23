//! Which trackers the engine may use, and the magnet it is given.
//!
//! Tor carries no UDP, so a UDP tracker can never be reached. A release often
//! lists many of them; most also answer over HTTP(S), so each one is replaced
//! by the HTTP(S) addresses it plausibly answers on. This module does no I/O:
//! it only turns strings into URLs and URLs into a magnet string.

use std::collections::HashSet;

use anyhow::ensure;
use url::{Url, form_urlencoded};

/// The most trackers handed to the engine.
const MAX_TRACKERS: usize = 20;

/// Built-in trackers kept even when the release alone could fill the cap.
const MIN_BUILTIN: usize = 3;

/// The built-in list: one tracker per line, `#` comments and blank lines ignored.
const TRACKERS_TXT: &str = include_str!("../data/trackers.txt");

/// The data lines of a list file: trimmed, without blanks and comments.
fn data_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

/// The built-in HTTP(S) trackers, from `data/trackers.txt`.
pub fn builtin_trackers() -> Vec<Url> {
    data_lines(TRACKERS_TXT)
        .filter_map(|line| Url::parse(line).ok())
        .collect()
}

fn is_http(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

/// What one tracker string from a release stands for: nothing (junk, no host,
/// a scheme Tor cannot carry), the tracker itself, or, for a UDP tracker, the
/// HTTP(S) addresses to try instead.
fn candidates(raw: &str) -> Vec<Url> {
    let Ok(url) = Url::parse(raw.trim()) else {
        return Vec::new();
    };
    let Some(host) = url.host_str().filter(|host| !host.is_empty()) else {
        return Vec::new();
    };
    match url.scheme() {
        // Path and query stay exactly as written; some trackers carry a passkey.
        "http" | "https" => vec![url],
        "udp" => {
            // UDP has no default port, so a UDP tracker without one is unusable.
            let Some(port) = url.port().filter(|port| *port != 0) else {
                return Vec::new();
            };
            let mut guesses = Vec::with_capacity(3);
            // The same port over HTTP; 443 is TLS, so it is the https guess below.
            if port != 443 {
                guesses.push(format!("http://{host}:{port}/announce"));
            }
            guesses.push(format!("https://{host}/announce"));
            guesses.push(format!("http://{host}:80/announce"));
            guesses
                .iter()
                .filter_map(|guess| Url::parse(guess).ok())
                .collect()
        }
        _ => Vec::new(),
    }
}

/// The trackers the engine may use: the release's own, then the built-in ones.
///
/// Anything that is not `http`, `https` or `udp` is dropped, and a UDP tracker
/// is replaced by `http://host:port/announce`, `https://host/announce` and
/// `http://host:80/announce`, in place. Duplicates (by normalized URL) are
/// removed, keeping the first. At most 20 are returned; the release's entries
/// take priority, but up to 3 built-in trackers are always kept.
pub fn plan_trackers(from_release: &[String], builtin: &[Url]) -> Vec<Url> {
    let mut seen = HashSet::new();
    let mut out: Vec<Url> = from_release
        .iter()
        .flat_map(|raw| candidates(raw))
        .filter(|url| seen.insert(url.as_str().to_owned()))
        .collect();

    let mut seen = HashSet::new();
    let builtin: Vec<&Url> = builtin
        .iter()
        .filter(|url| is_http(url) && seen.insert(url.as_str()))
        .collect();

    out.truncate(MAX_TRACKERS - builtin.len().min(MIN_BUILTIN));

    let mut seen: HashSet<String> = out.iter().map(|url| url.as_str().to_owned()).collect();
    for url in builtin {
        if out.len() >= MAX_TRACKERS {
            break;
        }
        if seen.insert(url.as_str().to_owned()) {
            out.push(url.clone());
        }
    }
    out
}

/// The magnet link for an info hash and trackers:
/// `magnet:?xt=urn:btih:<40 hex>&tr=<percent-encoded tracker>…`.
///
/// The hash must be exactly 40 hexadecimal characters (any case; the output is
/// lowercase). The 32-character base32 form is not accepted.
pub fn magnet(info_hash: &str, trackers: &[Url]) -> anyhow::Result<String> {
    ensure!(
        info_hash.len() == 40 && info_hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "the info hash must be 40 hexadecimal characters"
    );
    let mut out = format!("magnet:?xt=urn:btih:{}", info_hash.to_ascii_lowercase());
    for tracker in trackers {
        out.push_str("&tr=");
        out.extend(form_urlencoded::byte_serialize(tracker.as_str().as_bytes()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(from_release: &[&str], builtin: &[Url]) -> Vec<String> {
        let owned: Vec<String> = from_release.iter().map(|s| (*s).to_owned()).collect();
        plan_trackers(&owned, builtin)
            .iter()
            .map(|u| u.as_str().to_owned())
            .collect()
    }

    fn urls(list: &[&str]) -> Vec<Url> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn udp_becomes_http_candidates_and_is_never_kept() {
        let out = plan_trackers(&["udp://t.example:1337/announce".into()], &[]);
        assert_eq!(
            out.iter().map(|u| u.as_str()).collect::<Vec<_>>(),
            [
                "http://t.example:1337/announce",
                "https://t.example/announce",
                "http://t.example/announce"
            ]
        );
        assert!(out.iter().all(|u| u.scheme() != "udp"));
    }

    #[test]
    fn udp_on_port_80_keeps_one_of_the_duplicate_candidates() {
        assert_eq!(
            plan(&["udp://t.example:80/announce"], &[]),
            ["http://t.example/announce", "https://t.example/announce"]
        );
    }

    #[test]
    fn udp_on_port_443_puts_https_first_and_has_no_http_443() {
        assert_eq!(
            plan(&["udp://t.example:443/announce"], &[]),
            ["https://t.example/announce", "http://t.example/announce"]
        );
    }

    #[test]
    fn udp_without_a_usable_port_is_dropped() {
        assert!(plan(&["udp://t.example/announce", "udp://t.example:0/x"], &[]).is_empty());
    }

    #[test]
    fn udp_host_case_is_normalized_and_ipv6_keeps_its_brackets() {
        assert_eq!(
            plan(&["udp://T.Example:1337/announce"], &[])[0],
            "http://t.example:1337/announce"
        );
        assert_eq!(
            plan(&["udp://[2001:db8::1]:6969/announce"], &[]),
            [
                "http://[2001:db8::1]:6969/announce",
                "https://[2001:db8::1]/announce",
                "http://[2001:db8::1]/announce"
            ]
        );
    }

    #[test]
    fn http_tracker_keeps_its_path_and_query() {
        assert_eq!(
            plan(
                &[
                    "https://t.example/secretpasskey/announce",
                    "http://t.example:8080/announce?uid=42&k=v"
                ],
                &[]
            ),
            [
                "https://t.example/secretpasskey/announce",
                "http://t.example:8080/announce?uid=42&k=v"
            ]
        );
    }

    #[test]
    fn release_trackers_come_first_in_order_with_udp_expanded_in_place() {
        let builtin = urls(&["http://b.example/announce"]);
        assert_eq!(
            plan(
                &[
                    "http://a.example/announce",
                    "udp://u.example:1337/announce",
                    "https://c.example/announce"
                ],
                &builtin
            ),
            [
                "http://a.example/announce",
                "http://u.example:1337/announce",
                "https://u.example/announce",
                "http://u.example/announce",
                "https://c.example/announce",
                "http://b.example/announce"
            ]
        );
    }

    #[test]
    fn inputs_are_trimmed() {
        assert_eq!(
            plan(
                &["  http://t.example/announce \n", "\tudp://u.example:80/a  "],
                &[]
            ),
            [
                "http://t.example/announce",
                "http://u.example/announce",
                "https://u.example/announce"
            ]
        );
    }

    #[test]
    fn duplicates_are_removed_keeping_the_first_by_normalized_url() {
        assert_eq!(
            plan(
                &[
                    "http://T.Example/announce",
                    "http://t.example:80/announce",
                    "udp://t.example:1337/announce",
                    "https://t.example/announce"
                ],
                &[]
            ),
            [
                "http://t.example/announce",
                "http://t.example:1337/announce",
                "https://t.example/announce"
            ]
        );
    }

    #[test]
    fn junk_and_other_schemes_are_dropped() {
        assert!(plan_trackers(&["wss://x".into(), "not a url".into()], &[]).is_empty());
        assert!(
            plan(
                &[
                    "",
                    "   ",
                    "ws://t.example/announce",
                    "wss://t.example/announce",
                    "ftp://t.example/announce",
                    "magnet:?xt=urn:btih:abc",
                    "http://"
                ],
                &[]
            )
            .is_empty()
        );
    }

    #[test]
    fn builtin_is_appended_without_duplicates_and_capped_at_20() {
        let builtin = urls(&[
            "http://b1.example/announce",
            "http://b2.example/announce",
            "http://b3.example/announce",
            "http://b4.example/announce",
        ]);
        let release: Vec<String> = (0..30)
            .map(|i| format!("http://r{i}.example/announce"))
            .collect();
        let release: Vec<&str> = release.iter().map(String::as_str).collect();
        let out = plan(&release, &builtin);
        assert_eq!(out.len(), 20);
        for b in &builtin {
            assert!(out.iter().filter(|u| *u == b.as_str()).count() <= 1);
        }

        // A built-in tracker the release also carries is listed once.
        let release = ["http://b2.example/announce", "http://r.example/announce"];
        let out = plan(&release, &builtin);
        assert_eq!(
            out,
            [
                "http://b2.example/announce",
                "http://r.example/announce",
                "http://b1.example/announce",
                "http://b3.example/announce",
                "http://b4.example/announce"
            ]
        );
    }

    #[test]
    fn a_long_release_list_keeps_17_of_its_own_and_3_builtin() {
        let builtin: Vec<Url> = (0..6)
            .map(|i| format!("http://b{i}.example/announce").parse().unwrap())
            .collect();
        let release: Vec<String> = (0..30)
            .map(|i| format!("http://r{i}.example/announce"))
            .collect();
        let out: Vec<String> = plan_trackers(&release, &builtin)
            .iter()
            .map(|u| u.as_str().to_owned())
            .collect();
        let expected: Vec<String> = (0..17)
            .map(|i| format!("http://r{i}.example/announce"))
            .chain((0..3).map(|i| format!("http://b{i}.example/announce")))
            .collect();
        assert_eq!(out, expected);
    }

    #[test]
    fn the_cap_reserves_only_what_the_builtin_list_has() {
        let builtin = urls(&["http://b0.example/announce", "http://b1.example/announce"]);
        let release: Vec<String> = (0..25)
            .map(|i| format!("http://r{i}.example/announce"))
            .collect();
        let out = plan_trackers(&release, &builtin);
        assert_eq!(out.len(), 20);
        assert_eq!(out[18].as_str(), "http://b0.example/announce");
        assert_eq!(out[19].as_str(), "http://b1.example/announce");

        // And with no built-in list at all, the release fills the 20.
        assert_eq!(plan_trackers(&release, &[]).len(), 20);
    }

    #[test]
    fn a_short_release_list_is_topped_up_from_the_builtin_list_to_20() {
        let builtin: Vec<Url> = (0..30)
            .map(|i| format!("http://b{i}.example/announce").parse().unwrap())
            .collect();
        let out = plan(&["http://r.example/announce"], &builtin);
        assert_eq!(out.len(), 20);
        assert_eq!(out[0], "http://r.example/announce");
        assert_eq!(out[1], "http://b0.example/announce");
        assert_eq!(out[19], "http://b18.example/announce");
    }

    #[test]
    fn the_cap_counts_udp_candidates_not_inputs() {
        let release: Vec<String> = (0..10)
            .map(|i| format!("udp://u{i}.example:1337/announce"))
            .collect();
        let builtin = urls(&["http://b0.example/announce", "http://b1.example/announce"]);
        let out = plan_trackers(&release, &builtin);
        assert_eq!(out.len(), 20);
        // 18 candidates, then the two built-in trackers.
        assert_eq!(out[17].as_str(), "http://u5.example/announce");
        assert_eq!(out[18].as_str(), "http://b0.example/announce");
        assert_eq!(out[19].as_str(), "http://b1.example/announce");
    }

    #[test]
    fn a_udp_builtin_entry_is_not_used() {
        let builtin = urls(&[
            "udp://b.example:1337/announce",
            "http://b1.example/announce",
        ]);
        assert_eq!(plan(&[], &builtin), ["http://b1.example/announce"]);
    }

    #[test]
    fn builtin_list_is_all_http_or_https() {
        assert!(
            builtin_trackers()
                .iter()
                .all(|u| matches!(u.scheme(), "http" | "https"))
                && !builtin_trackers().is_empty()
        );
    }

    #[test]
    fn builtin_list_has_enough_entries_for_the_reserve_and_no_duplicates() {
        let list = builtin_trackers();
        assert!(list.len() >= MIN_BUILTIN);
        let mut seen = std::collections::HashSet::new();
        assert!(list.iter().all(|u| seen.insert(u.as_str())));
    }

    #[test]
    fn every_data_line_of_the_builtin_file_parses() {
        let lines = data_lines(TRACKERS_TXT).count();
        assert_eq!(builtin_trackers().len(), lines);
    }

    #[test]
    fn data_lines_skip_comments_and_blanks_and_trim() {
        assert_eq!(
            data_lines(
                "# c\n\n  \n http://a.example/x \n#http://b.example/\r\nhttp://c.example/\r\n"
            )
            .collect::<Vec<_>>(),
            ["http://a.example/x", "http://c.example/"]
        );
    }

    #[test]
    fn magnet_rejects_a_bad_hash() {
        assert!(magnet("xyz", &[]).is_err());
    }

    #[test]
    fn magnet_rejects_wrong_lengths_non_hex_and_base32() {
        assert!(magnet("", &[]).is_err());
        assert!(magnet(&HASH[..39], &[]).is_err());
        assert!(magnet(&format!("{HASH}0"), &[]).is_err());
        assert!(magnet(&HASH.replace('0', "g"), &[]).is_err());
        assert!(magnet(&format!(" {}", &HASH[..39]), &[]).is_err());
        // A 32-character base32 info hash is not accepted.
        assert!(magnet("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567", &[]).is_err());
    }

    #[test]
    fn magnet_without_trackers_has_only_the_hash() {
        assert_eq!(
            magnet(HASH, &[]).unwrap(),
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"
        );
    }

    #[test]
    fn magnet_lowercases_the_hash() {
        assert_eq!(
            magnet("0123456789ABCDEF0123456789ABCDEF01234567", &[]).unwrap(),
            format!("magnet:?xt=urn:btih:{HASH}")
        );
    }

    #[test]
    fn magnet_adds_each_tracker_percent_encoded_in_order() {
        let trackers = urls(&[
            "http://t.example:1337/announce",
            "https://u.example/pass/announce?k=v&n=1",
        ]);
        assert_eq!(
            magnet(HASH, &trackers).unwrap(),
            format!(
                "magnet:?xt=urn:btih:{HASH}\
                 &tr=http%3A%2F%2Ft.example%3A1337%2Fannounce\
                 &tr=https%3A%2F%2Fu.example%2Fpass%2Fannounce%3Fk%3Dv%26n%3D1"
            )
        );
    }
}
