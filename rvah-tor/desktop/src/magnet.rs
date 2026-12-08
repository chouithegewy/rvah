//! What to play, from a magnet link or a bare info hash.
//!
//! Error messages never repeat what was given: the link and the hash stay
//! out of anything printed.

/// A release to stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// 40 lowercase hexadecimal characters.
    pub info_hash: String,
    /// The trackers given, in their order, each once, whatever their scheme.
    /// The engine asks those it can reach through Tor, tries HTTP(S) in
    /// place of UDP ones, and adds its own list.
    pub trackers: Vec<String>,
}

/// Reads a magnet link (`magnet:?xt=urn:btih:…&tr=…`) or a bare info hash,
/// in hexadecimal or base32. `extra_trackers` come after the link's own.
pub fn parse(link_or_hash: &str, extra_trackers: &[String]) -> Result<Release, String> {
    let given = link_or_hash.trim();
    let (hash, mut trackers) = match given.strip_prefix("magnet:?") {
        Some(query) => {
            let mut hash = None;
            let mut trackers = Vec::new();
            for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
                match key.as_ref() {
                    "xt" => {
                        if let Some(btih) = value.strip_prefix("urn:btih:") {
                            hash.get_or_insert_with(|| btih.to_owned());
                        }
                    }
                    "tr" => trackers.push(value.into_owned()),
                    _ => {}
                }
            }
            (
                hash.ok_or("the magnet link names no torrent (no xt=urn:btih:)")?,
                trackers,
            )
        }
        None => (given.to_owned(), Vec::new()),
    };
    let info_hash =
        info_hash(&hash).ok_or("the info hash must be 40 hexadecimal or 32 base32 characters")?;
    trackers.extend(extra_trackers.iter().cloned());
    let mut kept: Vec<String> = Vec::new();
    for tracker in trackers {
        if !tracker.trim().is_empty() && !kept.contains(&tracker) {
            kept.push(tracker);
        }
    }
    Ok(Release {
        info_hash,
        trackers: kept,
    })
}

/// The hash as 40 lowercase hexadecimal characters, from those or from the
/// 32 base32 characters some links carry.
fn info_hash(text: &str) -> Option<String> {
    if text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(text.to_ascii_lowercase());
    }
    if text.len() != 32 {
        return None;
    }
    // RFC 4648 base32: five bits a character, 160 bits in all.
    let mut bits = 0u32;
    let mut held = 0u32;
    let mut out = String::with_capacity(40);
    for c in text.bytes() {
        let value = match c.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        bits = (bits << 5) | u32::from(value);
        held += 5;
        if held >= 8 {
            held -= 8;
            out.push_str(&format!("{:02x}", (bits >> held) & 0xff));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_bare_hash_is_enough() {
        // The engine has trackers of its own.
        let release = parse(HEX, &[]).unwrap();
        assert_eq!(release.info_hash, HEX);
        assert!(release.trackers.is_empty());
        let release = parse(HEX, &["https://tracker.example/announce".into()]).unwrap();
        assert_eq!(release.trackers, ["https://tracker.example/announce"]);
    }

    #[test]
    fn a_magnet_link_carries_its_hash_and_trackers() {
        let link = format!(
            "magnet:?xt=urn:btih:{}&dn=Some+Film&tr=https%3A%2F%2Fa.example%2Fannounce&tr=udp%3A%2F%2Fb.example%3A1337&tr=http%3A%2F%2Fc.example%2Fannounce&tr=https%3A%2F%2Fa.example%2Fannounce",
            HEX.to_uppercase()
        );
        let release = parse(
            &link,
            &[
                "http://c.example/announce".into(),
                "https://d.example/a".into(),
            ],
        )
        .unwrap();
        assert_eq!(release.info_hash, HEX);
        // As listed, each once, whatever their scheme: the engine knows
        // which it can ask through Tor and what to try in place of the rest.
        assert_eq!(
            release.trackers,
            [
                "https://a.example/announce",
                "udp://b.example:1337",
                "http://c.example/announce",
                "https://d.example/a"
            ]
        );
    }

    #[test]
    fn a_base32_hash_is_read() {
        // 20 bytes 0x00..0x13 in base32.
        let release = parse(
            "magnet:?xt=urn:btih:AAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQT&tr=https://t.example/a",
            &[],
        )
        .unwrap();
        assert_eq!(
            release.info_hash,
            "000102030405060708090a0b0c0d0e0f10111213"
        );
    }

    #[test]
    fn what_cannot_be_played_is_refused_without_repeating_it() {
        for (given, trackers) in [
            ("not a hash", vec!["https://t.example/a".to_string()]),
            ("magnet:?dn=x&tr=https://t.example/a", vec![]),
            (&HEX[..39], vec!["https://t.example/a".to_string()]),
            (
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef0123456&tr=https://t.example/a",
                vec![],
            ),
        ] {
            let error = parse(given, &trackers).unwrap_err();
            assert!(!error.contains("0123456789"), "{error}");
            assert!(!error.contains("example"), "{error}");
        }
    }
}
