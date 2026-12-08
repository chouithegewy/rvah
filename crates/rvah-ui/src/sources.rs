//! From a title's releases to one that plays: the rules of the TV app's
//! Sources screen, without a screen. Pure: no add-on, companion or player.

use std::collections::HashMap;
use std::time::Duration;

use rvah_addon_sdk::Release;

/// The most releases one choice tries.
pub const RELEASES_PER_CHOICE: usize = 41;
/// Tries start at least this far apart.
pub const TRY_SPACING: Duration = Duration::from_secs(1);
/// How long a busy service is waited for before the same release is asked
/// for again: three times, then the choice ends.
pub const BUSY_WAITS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// "2160p", "1080p", "720p" or "480p" from a release name.
pub fn resolution(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    let has = |wanted: &[&str]| {
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| wanted.contains(&word))
    };
    if has(&["2160p", "4k", "uhd"]) {
        Some("2160p")
    } else if has(&["1080p", "1080i"]) {
        Some("1080p")
    } else if has(&["720p"]) {
        Some("720p")
    } else if has(&["480p", "576p"]) {
        Some("480p")
    } else {
        None
    }
}

/// "2160p · 23.4 GB · 512 seeders · Example", leaving out what is unknown.
pub fn release_line(release: &Release) -> String {
    let size = release.size_bytes.map(|bytes| {
        let bytes = bytes as f64;
        if bytes >= 1e9 {
            format!("{:.1} GB", bytes / 1e9)
        } else {
            format!("{:.0} MB", bytes / 1e6)
        }
    });
    let seeders = release.seeders.map(|n| match n {
        1 => "1 seeder".to_owned(),
        n => format!("{n} seeders"),
    });
    let origin = release.origin.clone().filter(|o| !o.trim().is_empty());
    [
        resolution(&release.name).map(str::to_owned),
        size,
        seeders,
        origin,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

/// "Acme Corp · S01E02" for an episode, else the title.
pub fn sources_title(
    title: &str,
    series: Option<&str>,
    season: Option<u32>,
    episode: Option<u32>,
) -> String {
    match (series, season, episode) {
        (Some(series), Some(season), Some(episode)) => {
            format!("{series} · S{season:02}E{episode:02}")
        }
        _ => title.to_owned(),
    }
}

/// The releases as they are listed: as found, those refused before
/// (`refused`: info hash → why) last, the order otherwise kept.
pub fn listed(found: Vec<Release>, refused: &HashMap<String, String>) -> Vec<Release> {
    let (fresh, before): (Vec<Release>, Vec<Release>) = found
        .into_iter()
        .partition(|release| !refused.contains_key(&release.info_hash));
    fresh.into_iter().chain(before).collect()
}

/// What choosing the release `pick` tries, in order: it,
/// then the releases listed after it, then those above it, skipping any
/// that failed (`tried`) or were refused before, up to
/// [`RELEASES_PER_CHOICE`] in all.
pub fn candidates(
    listed: &[Release],
    pick: &Release,
    tried: &HashMap<String, String>,
    refused: &HashMap<String, String>,
) -> Vec<Release> {
    let at = listed.iter().position(|r| r.info_hash == pick.info_hash);
    let (above, below) = match at {
        Some(at) => (&listed[..at], &listed[at + 1..]),
        None => (&listed[..0], listed),
    };
    std::iter::once(pick)
        .chain(below.iter().chain(above).filter(|r| {
            r.info_hash != pick.info_hash
                && !tried.contains_key(&r.info_hash)
                && !refused.contains_key(&r.info_hash)
        }))
        .take(RELEASES_PER_CHOICE)
        .cloned()
        .collect()
}

/// How one try of a release ended, when it did not play.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TryError {
    /// This release will not play: it is marked, and the next one tried.
    Unavailable(String),
    /// No verdict on the release: the service is busy.
    Busy(String),
    /// Nothing more is tried: the companion is down, or the person left.
    Ended(String),
}

/// What the tries are made with.
pub trait Tries {
    /// What a release that plays gives.
    type Prepared;
    fn prepare(&mut self, release: &Release) -> Result<Self::Prepared, TryError>;
    /// A release that will not play, and why.
    fn failed(&mut self, release: &Release, reason: &str);
    fn progress(&mut self, line: &str);
    /// False once nobody waits for the outcome.
    fn wanted(&self) -> bool;
    /// Time on a clock that only moves forward.
    fn now(&self) -> Duration;
    fn pause(&mut self, time: Duration);
}

/// Try `candidates` in order until one plays.
pub fn first_playable<T: Tries>(
    tries: &mut T,
    candidates: &[Release],
) -> Result<(Release, T::Prepared), TryError> {
    let mut last: Option<String> = None;
    let mut last_start: Option<Duration> = None;
    for (index, release) in candidates.iter().enumerate() {
        if index > 0 {
            tries.progress(&format!(
                "That release can't play; trying another ({} of {})…",
                index + 1,
                candidates.len()
            ));
        }
        let mut waits = BUSY_WAITS.iter();
        loop {
            if !tries.wanted() {
                return Err(TryError::Ended("the player was left".into()));
            }
            if let Some(start) = last_start {
                let since = tries.now().saturating_sub(start);
                if since < TRY_SPACING {
                    tries.pause(TRY_SPACING - since);
                }
            }
            last_start = Some(tries.now());
            match tries.prepare(release) {
                Ok(prepared) => return Ok((release.clone(), prepared)),
                // Not a verdict on the release: ask again, a little later.
                Err(TryError::Busy(why)) => match waits.next() {
                    Some(wait) => {
                        tries.progress(&format!(
                            "The service is busy; trying again in {} s…",
                            wait.as_secs()
                        ));
                        tries.pause(*wait);
                    }
                    None => return Err(TryError::Busy(why)),
                },
                Err(TryError::Unavailable(why)) => {
                    tries.failed(release, &why);
                    last = Some(why);
                    break;
                }
                Err(ended) => return Err(ended),
            }
        }
    }
    Err(match last {
        Some(why) => TryError::Unavailable(why),
        None => TryError::Ended("no release to try".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(hash: &str) -> Release {
        Release {
            name: format!("Film {hash}"),
            info_hash: hash.into(),
            size_bytes: None,
            seeders: None,
            origin: None,
            trackers: vec![],
        }
    }
    fn hashes(list: &[Release]) -> Vec<&str> {
        list.iter().map(|r| r.info_hash.as_str()).collect()
    }
    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_release_line_leaves_out_what_is_unknown() {
        let mut r = release("a");
        r.name = "Some.Film.2026.2160p.WEB".into();
        r.size_bytes = Some(23_400_000_000);
        r.seeders = Some(512);
        r.origin = Some("Example".into());
        assert_eq!(release_line(&r), "2160p · 23.4 GB · 512 seeders · Example");
        r.name = "Some Film".into();
        r.size_bytes = Some(700_000_000);
        r.seeders = Some(1);
        r.origin = Some("  ".into());
        assert_eq!(release_line(&r), "700 MB · 1 seeder");
        assert_eq!(release_line(&release("b")), "");
        assert_eq!(resolution("A.4K.Thing"), Some("2160p"));
        assert_eq!(resolution("x 1080i y"), Some("1080p"));
        assert_eq!(resolution("x.576p"), Some("480p"));
        assert_eq!(resolution("the 720production"), None);
    }

    #[test]
    fn an_episode_is_headed_by_its_series_and_number() {
        assert_eq!(
            sources_title("Pilot", Some("Acme Corp"), Some(1), Some(2)),
            "Acme Corp · S01E02"
        );
        assert_eq!(sources_title("A Film", None, None, None), "A Film");
        assert_eq!(
            sources_title("Pilot", Some("Acme Corp"), Some(1), None),
            "Pilot"
        );
    }

    #[test]
    fn releases_refused_before_are_listed_last_in_their_order() {
        let found = vec![release("a"), release("b"), release("c"), release("d")];
        let shown = listed(found, &map(&[("a", "refused"), ("c", "refused")]));
        assert_eq!(hashes(&shown), ["b", "d", "a", "c"]);
    }

    #[test]
    fn a_choice_tries_the_pick_then_those_below_then_those_above() {
        let all: Vec<Release> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|h| release(h))
            .collect();
        assert_eq!(
            hashes(&candidates(&all, &release("c"), &map(&[]), &map(&[]))),
            ["c", "d", "e", "a", "b"]
        );
        // What failed or was refused is left out, except the pick itself.
        let tried = map(&[("d", "no peers"), ("c", "failed once")]);
        let refused = map(&[("a", "refused")]);
        assert_eq!(
            hashes(&candidates(&all, &release("c"), &tried, &refused)),
            ["c", "e", "b"]
        );
        // A pick that is not listed is still tried, before everything.
        assert_eq!(
            hashes(&candidates(&all, &release("z"), &map(&[]), &map(&[])))[..2],
            ["z", "a"]
        );
        let many: Vec<Release> = (0..100).map(|i| release(&format!("h{i}"))).collect();
        assert_eq!(
            candidates(&many, &release("h50"), &map(&[]), &map(&[])).len(),
            RELEASES_PER_CHOICE
        );
    }

    /// Answers by script: what each call to `prepare` gives.
    struct Script {
        answers: Vec<Result<u32, TryError>>,
        asked: Vec<(String, Duration)>,
        failed: Vec<(String, String)>,
        lines: Vec<String>,
        clock: Duration,
        leave_after: Option<usize>,
    }
    impl Script {
        fn new(answers: Vec<Result<u32, TryError>>) -> Self {
            Self {
                answers,
                asked: vec![],
                failed: vec![],
                lines: vec![],
                clock: Duration::ZERO,
                leave_after: None,
            }
        }
    }
    impl Tries for Script {
        type Prepared = u32;
        fn prepare(&mut self, release: &Release) -> Result<u32, TryError> {
            self.asked.push((release.info_hash.clone(), self.clock));
            self.answers.remove(0)
        }
        fn failed(&mut self, release: &Release, reason: &str) {
            self.failed
                .push((release.info_hash.clone(), reason.to_string()));
        }
        fn progress(&mut self, line: &str) {
            self.lines.push(line.to_string());
        }
        fn wanted(&self) -> bool {
            self.leave_after.is_none_or(|n| self.asked.len() < n)
        }
        fn now(&self) -> Duration {
            self.clock
        }
        fn pause(&mut self, time: Duration) {
            self.clock += time;
        }
    }
    fn unavailable(why: &str) -> Result<u32, TryError> {
        Err(TryError::Unavailable(why.into()))
    }
    fn busy() -> Result<u32, TryError> {
        Err(TryError::Busy("busy".into()))
    }

    #[test]
    fn a_release_that_cannot_play_is_marked_and_the_next_one_tried_a_second_later() {
        let all = [release("a"), release("b"), release("c")];
        let mut script = Script::new(vec![unavailable("no peers"), unavailable("refused"), Ok(7)]);
        let (played, prepared) = first_playable(&mut script, &all).unwrap();
        assert_eq!((played.info_hash.as_str(), prepared), ("c", 7));
        assert_eq!(
            script.failed,
            [
                ("a".to_string(), "no peers".to_string()),
                ("b".to_string(), "refused".to_string())
            ]
        );
        let at: Vec<u64> = script.asked.iter().map(|(_, t)| t.as_secs()).collect();
        assert_eq!(at, [0, 1, 2]);
        assert_eq!(
            script.lines,
            [
                "That release can't play; trying another (2 of 3)…",
                "That release can't play; trying another (3 of 3)…"
            ]
        );
    }

    #[test]
    fn when_none_plays_the_last_reason_is_given() {
        let all = [release("a"), release("b")];
        let mut script = Script::new(vec![unavailable("no peers"), unavailable("no video")]);
        assert_eq!(
            first_playable(&mut script, &all).unwrap_err(),
            TryError::Unavailable("no video".into())
        );
        assert_eq!(
            first_playable(&mut Script::new(vec![]), &[]).unwrap_err(),
            TryError::Ended("no release to try".into())
        );
    }

    #[test]
    fn a_busy_service_is_asked_again_for_the_same_release_three_times() {
        let all = [release("a"), release("b")];
        let mut script = Script::new(vec![busy(), busy(), Ok(1)]);
        let (played, _) = first_playable(&mut script, &all).unwrap();
        assert_eq!(played.info_hash, "a");
        assert!(script.failed.is_empty());
        let at: Vec<u64> = script.asked.iter().map(|(_, t)| t.as_secs()).collect();
        assert_eq!(at, [0, 2, 6]);
        assert_eq!(script.lines[0], "The service is busy; trying again in 2 s…");
        // Busy a fourth time: the choice ends, and no other release is tried.
        let mut script = Script::new(vec![busy(), busy(), busy(), busy()]);
        assert_eq!(
            first_playable(&mut script, &all).unwrap_err(),
            TryError::Busy("busy".into())
        );
        assert_eq!(script.asked.len(), 4);
        assert!(script.asked.iter().all(|(hash, _)| hash == "a"));
    }

    #[test]
    fn nothing_more_is_tried_once_it_has_ended_or_nobody_waits() {
        let all = [release("a"), release("b")];
        let mut script = Script::new(vec![Err(TryError::Ended("the companion is down".into()))]);
        assert_eq!(
            first_playable(&mut script, &all).unwrap_err(),
            TryError::Ended("the companion is down".into())
        );
        assert_eq!(script.asked.len(), 1);
        let mut script = Script::new(vec![unavailable("no peers"), Ok(1)]);
        script.leave_after = Some(1);
        assert!(matches!(
            first_playable(&mut script, &all),
            Err(TryError::Ended(_))
        ));
        assert_eq!(script.asked.len(), 1);
    }
}
