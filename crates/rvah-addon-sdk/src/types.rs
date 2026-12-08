use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Kind of content a [`MediaItem`] represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentType {
    Movie,
    Episode,
    Series,
    Season,
    Clip,
    Other,
}

/// Artwork references for list items and detail views.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artwork {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fanart: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
}

/// A navigable directory entry: selecting it lists `path`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirectoryItem {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub artwork: Artwork,
    /// Provider-defined path passed back to `list` when the user enters it.
    pub path: String,
    /// It lists more directories (a group of groups, like "by genre"), so a
    /// host can show those as columns rather than this as one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub of_directories: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub badges: Vec<String>,
}

/// A playable media entry: selecting it resolves sources by `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: String,
    pub content_type: ContentType,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synopsis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f32>,
    #[serde(default)]
    pub artwork: Artwork,
    /// Provider-specific external IDs, e.g. `{"imdb": "tt0111161"}`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_ids: BTreeMap<String, String>,
    /// A short line about the item where it is listed, in place of its year
    /// and rating: say, a series' next episode ("S2E5 · in 3 days").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PageItem {
    Directory(DirectoryItem),
    Media(MediaItem),
}

/// One page of catalog or search results.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub items: Vec<PageItem>,
    /// Opaque cursor for the next page; `None` means last page (FR-024).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_next: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_hint: Option<u64>,
}

/// Streaming protocol of a resolved source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Http,
    Https,
    Hls,
    Dash,
    File,
    /// Opaque media reference resolved by the host's Veilid transport.
    Veilid,
    /// An https web page the host opens in its locked-down web player.
    /// Never inferred from a URL: an add-on says so explicitly.
    Web,
    /// A stream the companion app prepared. The url is the reference
    /// [`Protocol::companion_reference`] builds, and names no address. Only
    /// an add-on with the `companion` permission may return it, and it is
    /// never inferred from a URL.
    Companion,
}

/// Subtitle container/codec hint. Existing add-ons may omit this and hosts
/// will infer the format from the URL extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleFormat {
    WebVtt,
    SubRip,
    Ttml,
    Ssa,
    Ass,
}

impl SubtitleFormat {
    pub fn infer(url: &str) -> Option<Self> {
        let path = url.split(['?', '#']).next().unwrap_or(url);
        match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "vtt" => Some(Self::WebVtt),
            "srt" => Some(Self::SubRip),
            "ttml" | "xml" | "dfxp" => Some(Self::Ttml),
            "ssa" => Some(Self::Ssa),
            "ass" => Some(Self::Ass),
            _ => None,
        }
    }
}

/// Protected sources are represented explicitly so the clear-stream
/// milestone fails closed instead of passing DRM material to a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrmScheme {
    Widevine,
    PlayReady,
    FairPlay,
    Other,
}

impl Protocol {
    /// Return the opaque catalog ID of a canonical host-owned media reference.
    /// Route blobs, credentials, query strings and filesystem paths are forbidden.
    pub fn veilid_media_id(url: &str) -> Option<&str> {
        let id = url.strip_prefix("rvah+veilid://media/")?;
        (!id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
        .then_some(id)
    }

    /// What a companion reference starts with; the stream id follows.
    pub const COMPANION_PREFIX: &'static str = "rvah+companion://stream/";

    /// The stream id of a companion reference: exactly 16 lowercase hex
    /// digits after the prefix, and nothing else.
    pub fn companion_stream_id(url: &str) -> Option<&str> {
        let id = url.strip_prefix(Self::COMPANION_PREFIX)?;
        (id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some(id)
    }

    /// The reference for the stream the companion called `stream_id`, for
    /// a [`PlayableSource`] with [`Protocol::Companion`].
    pub fn companion_reference(stream_id: &str) -> Option<String> {
        let url = format!("{}{stream_id}", Self::COMPANION_PREFIX);
        Self::companion_stream_id(&url).is_some().then_some(url)
    }

    /// Classify a URL by scheme and well-known manifest extensions.
    pub fn from_url(url: &str) -> Option<Protocol> {
        let (scheme, rest) = url.split_once("://")?;
        let path = rest.split(['?', '#']).next().unwrap_or(rest);
        match scheme.to_ascii_lowercase().as_str() {
            "rvah+veilid" => Self::veilid_media_id(url).map(|_| Protocol::Veilid),
            "file" => Some(Protocol::File),
            "http" | "https" => {
                if path.to_ascii_lowercase().ends_with(".m3u8") {
                    Some(Protocol::Hls)
                } else if path.to_ascii_lowercase().ends_with(".mpd") {
                    Some(Protocol::Dash)
                } else if scheme.eq_ignore_ascii_case("https") {
                    Some(Protocol::Https)
                } else {
                    Some(Protocol::Http)
                }
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleTrack {
    pub url: String,
    pub lang: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<SubtitleFormat>,
}

impl SubtitleTrack {
    pub fn effective_format(&self) -> Option<SubtitleFormat> {
        self.format.or_else(|| SubtitleFormat::infer(&self.url))
    }
}

/// A fully resolved, host-validated candidate the player can load (FR-060).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayableSource {
    pub url: String,
    pub protocol: Protocol,
    /// Request headers; the host permits only user-agent/referer (FR-063),
    /// or, for a web source, only the cookie its page is opened with.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitles: Vec<SubtitleTrack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_lang: Option<String>,
    /// Unix seconds after which the URL is no longer valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Present only for protected streams. RVAH currently rejects every DRM
    /// scheme with a clear unsupported-DRM error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drm: Option<DrmScheme>,
    /// Host suffixes a web player must never block; web sources only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub never_block: Vec<String>,
}

/// Outcome of resolving a media item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ResolveResult {
    Playables(Vec<PlayableSource>),
    AuthRequired {
        provider_hint: String,
    },
    Unavailable {
        reason: String,
        /// The service will not serve this at all (a debrid service that
        /// blocks a release, say), as opposed to not having it ready yet:
        /// asking again later will not help. Hosts remember refused
        /// releases and stop offering them first.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        refused: bool,
    },
}

impl ResolveResult {
    /// Not ready now; asking again later may work.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        ResolveResult::Unavailable {
            reason: reason.into(),
            refused: false,
        }
    }

    /// Refused outright; asking again will not help.
    pub fn refused(reason: impl Into<String>) -> Self {
        ResolveResult::Unavailable {
            reason: reason.into(),
            refused: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccountStatus {
    SignedOut,
    SignedIn { display_name: Option<String> },
    Expired,
}

/// A started device-code sign-in (UC-04): the user opens
/// `verification_url` on another device and enters `user_code`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAuth {
    pub user_code: String,
    pub verification_url: String,
    /// Handle the host passes back to `auth_poll`. It stays in the host and
    /// is never shown, so it is left out of `Debug`.
    pub device_code: String,
    /// Minimum wait between polls.
    pub interval_secs: u32,
    pub expires_in_secs: u32,
}

impl fmt::Debug for DeviceAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuth")
            .field("user_code", &self.user_code)
            .field("verification_url", &self.verification_url)
            .field("interval_secs", &self.interval_secs)
            .field("expires_in_secs", &self.expires_in_secs)
            .finish_non_exhaustive()
    }
}

/// Secret values an add-on hands the host to store in its vault, keyed by
/// secret names its manifest declares (FR-083). `Debug` lists names only,
/// so a stray `{:?}` cannot put a token in diagnostics (FR-084).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Credentials(pub BTreeMap<String, String>);

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Credentials")
            .field(&self.0.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Everything a details page shows about one item (capability `details`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemDetails {
    pub item: MediaItem,
    /// For an episode, the series it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagline: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    /// Release (or first air) date, ISO 8601: `2026-03-14`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trailers: Vec<Trailer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratings: Vec<Rating>,
}

/// A trailer on a video site, named by the site's own video key; the host
/// builds the link, so an add-on cannot send the viewer to any other page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trailer {
    pub name: String,
    pub site: VideoSite,
    /// The site's video id, e.g. YouTube's `dQw4w9WgXcQ`.
    pub key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoSite {
    #[serde(rename = "youtube")]
    YouTube,
}

/// One score from one source, ready to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rating {
    /// Who rated: `tmdb`, `imdb`, `rotten_tomatoes`, `rt_audience`,
    /// `metacritic`, … Hosts may show a badge for sources they know.
    pub source: String,
    /// The score as shown: `93%`, `8.1/10`.
    pub value: String,
}

/// What a `sources` add-on is asked to find: one film or one episode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRequest {
    pub kind: SourceKind,
    /// IMDb id of the film or series, e.g. `tt0133093`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    /// Season and episode numbers, for `episode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
}

/// What a `subtitles` add-on is asked to find: subtitles for one film or
/// episode, in the viewer's languages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleRequest {
    pub kind: SourceKind,
    /// IMDb id of the film or series, e.g. `tt0133093`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    /// Season and episode numbers, for `episode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    /// ISO 639-1 codes, the most wanted first, e.g. `["en"]`.
    pub languages: Vec<String>,
    /// The name of the release playing, so subtitles timed for it can come
    /// first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Movie,
    Episode,
}

/// One release a `sources` add-on found, which a `debrid` add-on can play.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub name: String,
    /// BitTorrent info hash: 40 hex digits (or 32 base32 characters).
    pub info_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeders: Option<u32>,
    /// Where it was found, such as an indexer's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The trackers the release came with, when the place it was found
    /// gave any. Left out when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trackers: Vec<String>,
}

/// What an add-on asks the companion app to prepare: see
/// [`guest::companion_prepare`](crate::guest::companion_prepare). Every key
/// is always written; what is not known is `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionPrepare {
    /// BitTorrent info hash: 40 hex digits.
    pub info_hash: String,
    /// The release's name, from which the companion picks the file.
    pub name: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// The title's running time in seconds, which sets the bitrate the
    /// stream is sized for.
    pub runtime_s: Option<u32>,
    pub trackers: Vec<String>,
}

/// What is playing, for a `scrobble` add-on: a film, or an episode of a
/// series, named by its TMDB id (and IMDb id when known).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleItem {
    pub kind: SourceKind,
    /// The film's, or for an episode the series', TMDB id.
    pub tmdb_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
}

/// A change in playback a `scrobble` add-on reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrobbleAction {
    Start,
    Pause,
    Stop,
}

/// What one `auth_poll` saw at the provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "credentials", rename_all = "snake_case")]
pub enum AuthPoll {
    /// The user has not approved the code yet.
    Pending,
    Denied,
    Authorized(Credentials),
}

/// A search filter, e.g. `{key: "year", value: "1999"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filter {
    pub key: String,
    pub value: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_page() -> Page {
        Page {
            items: vec![
                PageItem::Directory(DirectoryItem {
                    id: "dir-1".into(),
                    title: "Movies".into(),
                    subtitle: None,
                    artwork: Artwork::default(),
                    path: "/movies".into(),
                    of_directories: false,
                    badges: vec!["new".into()],
                }),
                PageItem::Media(MediaItem {
                    id: "m-1".into(),
                    content_type: ContentType::Movie,
                    title: "Example".into(),
                    year: Some(1999),
                    season: None,
                    episode: None,
                    runtime_secs: Some(7200),
                    synopsis: Some("A film.".into()),
                    rating: Some(8.1),
                    artwork: Artwork {
                        poster: Some("https://img.example/p.jpg".into()),
                        ..Default::default()
                    },
                    provider_ids: BTreeMap::from([("imdb".into(), "tt123".into())]),
                    note: None,
                }),
            ],
            cursor_next: Some("page-2".into()),
            total_hint: Some(42),
        }
    }

    #[test]
    fn a_companion_reference_is_sixteen_hex_characters_and_nothing_else() {
        let id = "0123456789abcdef";
        let url = Protocol::companion_reference(id).unwrap();
        assert_eq!(url, "rvah+companion://stream/0123456789abcdef");
        assert_eq!(Protocol::companion_stream_id(&url), Some(id));
        for bad in [
            "rvah+companion://stream/0123456789abcde",
            "rvah+companion://stream/0123456789abcdef0",
            "rvah+companion://stream/0123456789ABCDEF",
            "rvah+companion://stream/0123456789abcdef?offset=1",
            "rvah+companion://stream/0123456789abcdef/x",
            "rvah+companion://stream/0123456789abcdef#x",
            "rvah+companion://other/0123456789abcdef",
            "RVAH+COMPANION://stream/0123456789abcdef",
            "content://com.rvah.tor.stream/stream/0123456789abcdef",
            "https://example.invalid/0123456789abcdef",
            "",
        ] {
            assert_eq!(Protocol::companion_stream_id(bad), None, "{bad}");
        }
        assert_eq!(Protocol::companion_reference("xyz"), None);
        assert_eq!(Protocol::companion_reference("0123456789ABCDEF"), None);
        // An add-on has to say so: the protocol is never read off a url.
        assert_eq!(Protocol::from_url(&url), None);
        assert_eq!(
            serde_json::to_string(&Protocol::Companion).unwrap(),
            "\"companion\""
        );
    }

    #[test]
    fn trackers_are_optional_on_the_wire() {
        // A release from an add-on built before trackers existed still
        // parses, and one without trackers looks exactly as it did.
        let bare = Release {
            name: "n".into(),
            info_hash: "a".repeat(40),
            size_bytes: None,
            seeders: None,
            origin: None,
            trackers: Vec::new(),
        };
        let json = serde_json::to_string(&bare).unwrap();
        assert!(!json.contains("trackers"), "{json}");
        assert_eq!(serde_json::from_str::<Release>(&json).unwrap(), bare);
        let with = Release {
            trackers: vec!["https://tracker.invalid/announce".into()],
            ..bare
        };
        let json = serde_json::to_string(&with).unwrap();
        assert!(json.contains("trackers"), "{json}");
        assert_eq!(serde_json::from_str::<Release>(&json).unwrap(), with);
    }

    #[test]
    fn a_prepare_request_writes_every_key() {
        // The companion reads optional fields as null, never as missing.
        let request = CompanionPrepare {
            info_hash: "a".repeat(40),
            name: "n".into(),
            season: None,
            episode: None,
            runtime_s: None,
            trackers: Vec::new(),
        };
        let value = serde_json::to_value(&request).unwrap();
        for key in [
            "info_hash",
            "name",
            "season",
            "episode",
            "runtime_s",
            "trackers",
        ] {
            assert!(value.get(key).is_some(), "{key}");
        }
        assert!(value["season"].is_null() && value["runtime_s"].is_null());
        assert_eq!(value["trackers"], serde_json::json!([]));
        assert_eq!(
            serde_json::from_value::<CompanionPrepare>(value).unwrap(),
            request
        );
    }

    #[test]
    fn refused_is_optional_on_the_wire() {
        // An add-on built before `refused` existed still parses, as not refused.
        let old: ResolveResult =
            serde_json::from_str(r#"{"kind":"unavailable","value":{"reason":"not cached"}}"#)
                .unwrap();
        assert_eq!(old, ResolveResult::unavailable("not cached"));
        // A plain unavailable answer looks exactly as it did before.
        assert_eq!(
            serde_json::to_string(&ResolveResult::unavailable("not cached")).unwrap(),
            r#"{"kind":"unavailable","value":{"reason":"not cached"}}"#
        );
        let refused = serde_json::to_string(&ResolveResult::refused("blocked")).unwrap();
        assert_eq!(
            refused,
            r#"{"kind":"unavailable","value":{"reason":"blocked","refused":true}}"#
        );
        assert_eq!(
            serde_json::from_str::<ResolveResult>(&refused).unwrap(),
            ResolveResult::refused("blocked")
        );
    }

    #[test]
    fn credentials_never_debug_print_their_values() {
        let creds = Credentials(BTreeMap::from([("api_token".into(), "tok-secret".into())]));
        let poll = format!("{:?}", AuthPoll::Authorized(creds));
        assert!(poll.contains("api_token"));
        assert!(!poll.contains("tok-secret"));

        let auth = DeviceAuth {
            user_code: "ABCD".into(),
            verification_url: "https://example.com/device".into(),
            device_code: "dev-secret".into(),
            interval_secs: 5,
            expires_in_secs: 600,
        };
        let shown = format!("{auth:?}");
        assert!(shown.contains("ABCD"));
        assert!(!shown.contains("dev-secret"));
    }

    #[test]
    fn auth_poll_wire_shape() {
        let pending = serde_json::to_value(AuthPoll::Pending).unwrap();
        assert_eq!(pending, serde_json::json!({ "status": "pending" }));
        let wire = serde_json::json!({
            "status": "authorized",
            "credentials": { "api_token": "t" }
        });
        let parsed: AuthPoll = serde_json::from_value(wire).unwrap();
        assert_eq!(
            parsed,
            AuthPoll::Authorized(Credentials(BTreeMap::from([(
                "api_token".into(),
                "t".into()
            )])))
        );
    }

    #[test]
    fn page_roundtrips_through_json() {
        let page = sample_page();
        let json = serde_json::to_string(&page).unwrap();
        let back: Page = serde_json::from_str(&json).unwrap();
        assert_eq!(page, back);
    }

    #[test]
    fn resolve_result_roundtrips() {
        let rr = ResolveResult::Playables(vec![PlayableSource {
            url: "https://cdn.example/v.m3u8".into(),
            protocol: Protocol::Hls,
            headers: BTreeMap::from([("User-Agent".into(), "rvah".into())]),
            subtitles: vec![SubtitleTrack {
                url: "https://cdn.example/v.srt".into(),
                lang: "en".into(),
                label: None,
                format: None,
            }],
            quality: Some("1080p".into()),
            audio_lang: Some("en".into()),
            expires_at: Some(1_800_000_000),
            drm: None,
            never_block: Vec::new(),
        }]);
        let json = serde_json::to_string(&rr).unwrap();
        assert_eq!(rr, serde_json::from_str::<ResolveResult>(&json).unwrap());

        let auth = ResolveResult::AuthRequired {
            provider_hint: "example".into(),
        };
        let json = serde_json::to_string(&auth).unwrap();
        assert!(json.contains("auth_required"));
        assert_eq!(auth, serde_json::from_str::<ResolveResult>(&json).unwrap());
    }

    #[test]
    fn protocol_from_url() {
        assert_eq!(
            Protocol::from_url("rvah+veilid://media/demo_1"),
            Some(Protocol::Veilid)
        );
        for invalid in [
            "rvah+veilid://media/",
            "rvah+veilid://media/../secret",
            "rvah+veilid://media/demo?key=secret",
            "rvah+veilid://media/demo#route",
            "rvah+veilid://media/%61",
            "rvah+veilid://user@media/demo",
            "RVAH+VEILID://media/demo",
            "rvah+veilid://media/a/b",
        ] {
            assert_eq!(Protocol::from_url(invalid), None, "{invalid}");
        }
        assert_eq!(
            Protocol::from_url("https://a.example/x.mp4"),
            Some(Protocol::Https)
        );
        assert_eq!(
            Protocol::from_url("http://a.example/x.mp4"),
            Some(Protocol::Http)
        );
        assert_eq!(
            Protocol::from_url("https://a.example/master.m3u8?tok=1"),
            Some(Protocol::Hls)
        );
        assert_eq!(
            Protocol::from_url("https://a.example/man.mpd"),
            Some(Protocol::Dash)
        );
        assert_eq!(
            Protocol::from_url("file:///tmp/x.mp4"),
            Some(Protocol::File)
        );
        assert_eq!(Protocol::from_url("rtmp://a.example/live"), None);
        assert_eq!(Protocol::from_url("not-a-url"), None);
    }

    #[test]
    fn web_protocol_round_trips_as_web() {
        assert_eq!(serde_json::to_string(&Protocol::Web).unwrap(), "\"web\"");
        assert_eq!(
            serde_json::from_str::<Protocol>("\"web\"").unwrap(),
            Protocol::Web
        );
    }

    #[test]
    fn from_url_never_infers_web() {
        for url in [
            "https://ex.com/page.php",
            "https://ex.com/",
            "http://ex.com/embed",
        ] {
            assert_ne!(Protocol::from_url(url), Some(Protocol::Web));
        }
    }

    #[test]
    fn never_block_defaults_empty_and_is_skipped() {
        let s: PlayableSource =
            serde_json::from_str(r#"{"url":"https://ex.com/","protocol":"web"}"#).unwrap();
        assert!(s.never_block.is_empty());
        assert!(!serde_json::to_string(&s).unwrap().contains("never_block"));
    }
}
