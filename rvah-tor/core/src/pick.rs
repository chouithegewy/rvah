//! Which file of a torrent to play.

/// The extensions of files that can be played, compared without regard to case.
const VIDEO_EXTENSIONS: [&str; 7] = ["mkv", "mp4", "m4v", "avi", "mov", "webm", "ts"];

/// The index of the file to play, from the torrent's `(path, length)` list.
///
/// Only video files count (by extension: `mkv mp4 m4v avi mov webm ts`, any
/// case). Files whose path contains `sample` (any case) are ignored unless no
/// other video is left. With a season and an episode, the first video whose
/// name carries that episode (`S01E02`, `1x02` or `s01.e02`, any case, zero
/// padded or not) wins; otherwise the largest video. `None` when there is no
/// video at all.
pub fn pick_file(
    files: &[(String, u64)],
    season: Option<u32>,
    episode: Option<u32>,
) -> Option<usize> {
    let videos: Vec<usize> = (0..files.len())
        .filter(|&i| is_video(&files[i].0))
        .collect();
    let main: Vec<usize> = videos
        .iter()
        .copied()
        .filter(|&i| !files[i].0.to_ascii_lowercase().contains("sample"))
        .collect();
    let pool = if main.is_empty() { videos } else { main };

    if let (Some(season), Some(episode)) = (season, episode)
        && let Some(&i) = pool
            .iter()
            .find(|&&i| names_episode(&files[i].0, season, episode))
    {
        return Some(i);
    }
    // The first of equally large files wins.
    pool.into_iter().rev().max_by_key(|&i| files[i].1)
}

fn is_video(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => VIDEO_EXTENSIONS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(ext)),
        _ => false,
    }
}

/// The number written at `at` (a whole run of digits, at most 4) and the
/// position after it.
fn number_at(b: &[u8], at: usize) -> Option<(u32, usize)> {
    let end = b[at..]
        .iter()
        .position(|c| !c.is_ascii_digit())
        .map_or(b.len(), |n| at + n);
    if end == at || end - at > 4 {
        return None;
    }
    let digits = std::str::from_utf8(&b[at..end]).ok()?;
    Some((digits.parse().ok()?, end))
}

/// Whether `name` carries this episode as `S01E02`, `s01.e02` or `1x02` (any
/// case, padded or not). The numbers are read whole, so `S01E021` is episode
/// 21 and `11x02` is season 11.
fn names_episode(name: &str, season: u32, episode: u32) -> bool {
    let b = name.to_ascii_lowercase().into_bytes();
    let starts_word = |i: usize| i == 0 || !b[i - 1].is_ascii_alphanumeric();
    let found = |s: u32, e: u32| s == season && e == episode;
    (0..b.len()).filter(|&i| starts_word(i)).any(|i| {
        if b[i] == b's'
            && let Some((s, mut at)) = number_at(&b, i + 1)
        {
            if b.get(at) == Some(&b'.') {
                at += 1;
            }
            if b.get(at) == Some(&b'e')
                && let Some((e, _)) = number_at(&b, at + 1)
                && found(s, e)
            {
                return true;
            }
        }
        if let Some((s, at)) = number_at(&b, i)
            && b.get(at) == Some(&b'x')
            && let Some((e, _)) = number_at(&b, at + 1)
        {
            return found(s, e);
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(list: &[(&str, u64)]) -> Vec<(String, u64)> {
        list.iter().map(|(n, l)| ((*n).to_owned(), *l)).collect()
    }

    #[test]
    fn picks_the_episode() {
        let f = [
            ("Show.S01E01.mkv".to_string(), 900u64),
            ("Show.S01E02.mkv".into(), 800),
            ("sample.mkv".into(), 5),
        ];
        assert_eq!(pick_file(&f, Some(1), Some(2)), Some(1));
    }

    #[test]
    fn picks_the_largest_video_without_an_episode() {
        let f = files(&[("a.srt", 9999), ("film.mp4", 700), ("extra.mkv", 50)]);
        assert_eq!(pick_file(&f, None, None), Some(1));
    }

    #[test]
    fn no_video_is_none() {
        assert_eq!(pick_file(&[("readme.txt".into(), 10)], None, None), None);
    }

    #[test]
    fn episode_forms_match_in_any_case_and_padding() {
        for name in [
            "show.s1e2.mkv",
            "Show 1x02.mp4",
            "SHOW.S01.E02.avi",
            "show_s001e002.mkv",
            "Show - 01x2 - Title.webm",
        ] {
            let f = files(&[("other.mkv", 5000), (name, 100)]);
            assert_eq!(pick_file(&f, Some(1), Some(2)), Some(1), "{name}");
        }
    }

    #[test]
    fn episode_does_not_match_inside_longer_numbers() {
        let f = files(&[
            ("Show.S01E021.mkv", 900),
            ("Show.S011E02.mkv", 900),
            ("Show.11x02.mkv", 900),
            ("Show.1x020.mkv", 900),
            ("Show.S01E02.mkv", 100),
        ]);
        assert_eq!(pick_file(&f, Some(1), Some(2)), Some(4));
    }

    #[test]
    fn a_missing_episode_falls_back_to_the_largest_video() {
        let f = files(&[("Show.S01E01.mkv", 100), ("Show.S01E03.mkv", 300)]);
        assert_eq!(pick_file(&f, Some(1), Some(2)), Some(1));
    }

    #[test]
    fn extensions_are_compared_without_case() {
        let f = files(&[("FILM.MKV", 700), ("notes.TXT", 9000)]);
        assert_eq!(pick_file(&f, None, None), Some(0));
        assert_eq!(pick_file(&files(&[("clip.Mp4", 1)]), None, None), Some(0));
        assert_eq!(pick_file(&files(&[("mkv", 1)]), None, None), None);
    }

    #[test]
    fn samples_are_ignored_unless_nothing_else_qualifies() {
        let f = files(&[("Film.SAMPLE.mkv", 9000), ("Film.mkv", 700)]);
        assert_eq!(pick_file(&f, None, None), Some(1));
        let f = files(&[("Sample/film.mkv", 9000), ("film.mkv", 700)]);
        assert_eq!(pick_file(&f, None, None), Some(1));
        let f = files(&[("readme.txt", 9000), ("film-sample.mkv", 70)]);
        assert_eq!(pick_file(&f, None, None), Some(1));
    }
}
