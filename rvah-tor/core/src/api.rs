//! The types the app (and, later, RVAH) exchanges with the core, as JSON.
//!
//! The JSON shapes are a contract: enums are snake_case strings, and optional
//! fields are `null` when absent, never left out.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// What to play: a torrent by its info hash, and which episode of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepareRequest {
    /// 40 hexadecimal characters (any case).
    pub info_hash: String,
    /// The release name, for display only.
    pub name: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// The runtime in seconds, when known; it sets the assumed bitrate.
    pub runtime_s: Option<u32>,
    /// The release's own trackers, as listed (any scheme; see `trackers`).
    pub trackers: Vec<String>,
}

/// A stream's id: 16 lowercase hexadecimal characters that do not reveal the
/// info hash.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StreamId(pub String);

impl fmt::Display for StreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why `prepare` refused.
///
/// JSON: `{"error":{"code":"tor_down"|"low_storage"|"busy"|"bad_request","message":"…"}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareError {
    TorDown,
    LowStorage,
    /// The request is sound, and cannot be taken now: another stream runs,
    /// or the cache is being cleared. A host tells this from a verdict on
    /// what was asked.
    Busy(String),
    /// What was asked for cannot be prepared, now or later.
    BadRequest(String),
}

impl PrepareError {
    /// The machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            PrepareError::TorDown => "tor_down",
            PrepareError::LowStorage => "low_storage",
            PrepareError::Busy(_) => "busy",
            PrepareError::BadRequest(_) => "bad_request",
        }
    }

    /// A human-readable message. It never carries an address or a URL.
    pub fn message(&self) -> String {
        match self {
            PrepareError::TorDown => "Tor is not connected".to_owned(),
            PrepareError::LowStorage => "not enough free storage".to_owned(),
            PrepareError::Busy(message) | PrepareError::BadRequest(message) => message.clone(),
        }
    }
}

impl fmt::Display for PrepareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}

impl std::error::Error for PrepareError {}

#[derive(Serialize, Deserialize)]
struct ErrorBody {
    code: String,
    message: String,
}

#[derive(Serialize, Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

impl Serialize for PrepareError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ErrorEnvelope {
            error: ErrorBody {
                code: self.code().to_owned(),
                message: self.message(),
            },
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PrepareError {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let ErrorEnvelope { error } = ErrorEnvelope::deserialize(deserializer)?;
        match error.code.as_str() {
            "tor_down" => Ok(PrepareError::TorDown),
            "low_storage" => Ok(PrepareError::LowStorage),
            "busy" => Ok(PrepareError::Busy(error.message)),
            "bad_request" => Ok(PrepareError::BadRequest(error.message)),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["tor_down", "low_storage", "busy", "bad_request"],
            )),
        }
    }
}

/// Where a stream is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Starting,
    Ready,
    Dead,
}

/// What a starting stream is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// The transport (Tor) is not ready for traffic.
    Tor,
    /// No connection to a peer a tracker named has succeeded yet.
    Peers,
    /// A peer was reached; the file list has not arrived.
    Metadata,
    /// The file is chosen; the first seconds are not on disk yet.
    Buffering,
}

/// Why a stream died.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadReason {
    /// No tracker named a peer and no peer was ever reached.
    NoPeers,
    /// Peers were named or reached, but the file list never arrived.
    NoMetadata,
    /// The torrent holds no video file to play.
    NoVideo,
    /// The file list arrived, then the bytes stopped (or the torrent hit a
    /// local storage error).
    Stalled,
}

/// A stream's progress, as reported to the app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamStatus {
    pub stream_id: String,
    pub state: State,
    pub stage: Option<Stage>,
    pub tor_progress: u8,
    pub peers_found: u32,
    pub peers_live: u32,
    pub buffered_s: f32,
    pub needed_s: f32,
    pub file_name: Option<String>,
    pub file_bytes: Option<u64>,
    pub bitrate_bps: Option<u64>,
    pub cache_bytes: u64,
    pub cache_cap_bytes: u64,
    pub low_storage: bool,
    pub warning: Option<String>,
    pub tunnels: u32,
    pub swaps: u32,
    pub tunnels_ejected: u32,
    /// Everything received and thrown away: the two causes below together.
    pub wasted_bytes: u64,
    /// Copies of a block that arrived after another copy had won.
    #[serde(default)]
    pub wasted_race_bytes: u64,
    /// Blocks that arrived for a request cancelled when the window moved.
    #[serde(default)]
    pub wasted_cancelled_bytes: u64,
    /// Blocks asked for a second time while the first request was outstanding.
    #[serde(default)]
    pub repeated_blocks: u64,
    /// Blocks asked for again because nothing came for the whole timeout.
    #[serde(default)]
    pub timed_out_blocks: u64,
    /// Requests the engine sent for pieces that are not in the schedule: it
    /// fetches those whole, and one peer may take such a piece over from
    /// another. Nothing in a stream's window should be left to that.
    #[serde(default)]
    pub unscheduled_requests: u64,
    /// Searches for a piece to take whole that peers made, under the
    /// engine's state lock held for writing, while a schedule was in force:
    /// work that finds nothing when everything in the window is scheduled.
    #[serde(default)]
    pub whole_piece_searches: u64,
    /// How often the stream's window was recomputed for a read.
    #[serde(default)]
    pub window_refreshes: u64,
    /// The read-ahead the engine keeps, in seconds of playback.
    #[serde(default)]
    pub read_ahead_s: f32,
    /// How far ahead of real time the player has been served (at most 30).
    #[serde(default)]
    pub player_lead_s: f32,
    /// `calm`, `short` or `starving`: how close the player is to running dry.
    #[serde(default)]
    pub urgency: String,
    /// Bytes handed to the cache, when one is attached.
    #[serde(default)]
    pub cache_handed_off_bytes: u64,
    /// Pieces that were deleted before the cache got them.
    #[serde(default)]
    pub cache_missed_pieces: u64,
    /// Of the bytes handed off, those fetched for the cache alone.
    #[serde(default)]
    pub cache_fill_bytes: u64,
    /// Room taken by pieces fetched for the cache and not yet handed off.
    #[serde(default)]
    pub cache_staged_bytes: u64,
    /// Live peers when the stream first became ready.
    #[serde(default)]
    pub peers_at_ready: u32,
    /// Addresses waiting for their turn to be dialled.
    #[serde(default)]
    pub peers_queued: u32,
    /// Addresses being dialled now.
    #[serde(default)]
    pub peers_connecting: u32,
    /// Addresses that did not connect, or whose connection broke, and that
    /// wait to be tried again.
    #[serde(default)]
    pub peers_failed: u32,
    /// Connected peers that let us download now. A peer chokes those it has
    /// no upload place for: connected and silent.
    #[serde(default)]
    pub peers_unchoked: u32,
    /// Connected peers that have the whole torrent.
    #[serde(default)]
    pub peers_seeding: u32,
    /// Dials of addresses since the stream began, the streams they opened
    /// and the handshakes that were answered. A swarm that opens streams and
    /// answers no handshake turns us away; one that opens none is not
    /// reached.
    #[serde(default)]
    pub dials: u32,
    #[serde(default)]
    pub dial_streams: u32,
    #[serde(default)]
    pub dial_answers: u32,
    /// Of the handshakes answered, those that came over an encrypted one.
    #[serde(default)]
    pub dial_encrypted: u32,
    /// What Tor made of the dials since the stream began, the dials for the
    /// file list before any file is known among them: `Opened`, or its
    /// reason for a dial that failed.
    #[serde(default)]
    pub tor_dials: std::collections::BTreeMap<String, u64>,
    /// Peers let go to bring the stream down to its limit.
    #[serde(default)]
    pub peers_let_go: u64,
    /// Peers that shared a circuit and were moved to one that carried none.
    #[serde(default)]
    pub peers_moved: u64,
    /// Answers closed because their circuit, or the stream, held all the
    /// peers it may.
    #[serde(default)]
    pub answers_turned_away: u64,
    /// Addresses known to answer that were dialled again.
    #[serde(default)]
    pub answers_dialled_again: u64,
    /// Pieces whose check failed.
    #[serde(default)]
    pub failed_checks: u64,
    /// Strikes given to the senders of bad blocks.
    #[serde(default)]
    pub peers_struck: u64,
    /// Peers banned for a second strike through another circuit.
    #[serde(default)]
    pub peers_banned: u64,
    /// Circuits replaced because a bad block came through them.
    #[serde(default)]
    pub circuits_replaced_for_bad_blocks: u64,
    /// The torrent's piece size, once the file is known. A read returns
    /// whole checked pieces only, so this is the least a player waits for.
    #[serde(default)]
    pub piece_bytes: Option<u32>,
    /// All block bytes received from peers so far, those thrown away among
    /// them. Two readings give the rate coming in.
    #[serde(default)]
    pub received_bytes: u64,
    /// The circuits the stream uses now, in the order they were opened.
    #[serde(default)]
    pub circuits: Vec<CircuitStatus>,
    pub dead_reason: Option<DeadReason>,
}

/// One circuit of a stream, for a debug display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CircuitStatus {
    /// Its number within this stream: a circuit that replaces another gets a
    /// new one.
    pub id: u64,
    /// Peers it holds a live connection to.
    pub peers: u32,
    /// Peers it is connecting to.
    pub connecting: u32,
    /// Block bytes received through it, thrown-away ones among them.
    pub received_bytes: u64,
    /// Seconds since it was opened.
    pub age_s: u32,
    /// How long after it was opened its first block byte came; none yet
    /// when absent.
    pub first_byte_s: Option<f32>,
}

/// Shown whenever a reduced cache affects playback.
pub const LOW_STORAGE_WARNING: &str =
    "Low storage: playing with a small cache; expect more buffering and slower seeking";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn status() -> StreamStatus {
        StreamStatus {
            stream_id: "0123456789abcdef".into(),
            state: State::Starting,
            stage: Some(Stage::Buffering),
            tor_progress: 100,
            peers_found: 3,
            peers_live: 1,
            buffered_s: 2.5,
            needed_s: 10.0,
            file_name: Some("film.mkv".into()),
            file_bytes: Some(1000),
            bitrate_bps: None,
            cache_bytes: 500,
            cache_cap_bytes: 2000,
            low_storage: false,
            warning: None,
            tunnels: 1,
            swaps: 0,
            tunnels_ejected: 0,
            wasted_bytes: 0,
            wasted_race_bytes: 0,
            wasted_cancelled_bytes: 0,
            repeated_blocks: 0,
            timed_out_blocks: 0,
            unscheduled_requests: 0,
            whole_piece_searches: 0,
            window_refreshes: 0,
            read_ahead_s: 0.0,
            player_lead_s: 0.0,
            urgency: "calm".into(),
            cache_handed_off_bytes: 0,
            cache_missed_pieces: 0,
            cache_fill_bytes: 0,
            cache_staged_bytes: 0,
            peers_at_ready: 0,
            peers_queued: 0,
            peers_connecting: 0,
            peers_failed: 0,
            peers_unchoked: 0,
            peers_seeding: 0,
            dials: 0,
            dial_streams: 0,
            dial_answers: 0,
            dial_encrypted: 0,
            tor_dials: Default::default(),
            peers_let_go: 0,
            peers_moved: 0,
            answers_turned_away: 0,
            answers_dialled_again: 0,
            failed_checks: 0,
            peers_struck: 0,
            peers_banned: 0,
            circuits_replaced_for_bad_blocks: 0,
            piece_bytes: Some(4_194_304),
            received_bytes: 3000,
            circuits: vec![CircuitStatus {
                id: 7,
                peers: 2,
                connecting: 1,
                received_bytes: 2048,
                age_s: 12,
                first_byte_s: Some(1.5),
            }],
            dead_reason: None,
        }
    }

    #[test]
    fn stream_status_json_is_pinned() {
        let mut expected = json!({
            "stream_id": "0123456789abcdef",
            "state": "starting",
            "stage": "buffering",
            "tor_progress": 100,
            "peers_found": 3,
            "peers_live": 1,
            "buffered_s": 2.5,
            "needed_s": 10.0,
            "file_name": "film.mkv",
            "file_bytes": 1000,
            "bitrate_bps": null,
            "cache_bytes": 500,
            "cache_cap_bytes": 2000,
            "low_storage": false,
            "warning": null,
            "tunnels": 1,
            "swaps": 0,
            "tunnels_ejected":0,
            "wasted_bytes": 0,
            "wasted_race_bytes": 0,
            "wasted_cancelled_bytes": 0,
            "repeated_blocks": 0,
            "timed_out_blocks": 0,
            "unscheduled_requests": 0,
            "read_ahead_s": 0.0,
            "player_lead_s": 0.0,
            "urgency": "calm",
            "cache_handed_off_bytes": 0,
            "cache_missed_pieces": 0,
            "cache_fill_bytes": 0,
            "cache_staged_bytes": 0,
            "peers_at_ready": 0,
            "peers_let_go": 0,
            "answers_turned_away": 0,
            "answers_dialled_again": 0,
            "failed_checks": 0,
            "peers_struck": 0,
            "peers_banned": 0,
            "circuits_replaced_for_bad_blocks": 0,
            "dead_reason": null
        });
        // What the debug display reads; set apart because one `json!` takes
        // no more keys than it has.
        expected["peers_moved"] = json!(0);
        for key in [
            "peers_queued",
            "peers_connecting",
            "peers_failed",
            "peers_unchoked",
            "peers_seeding",
            "dials",
            "dial_streams",
            "dial_answers",
            "dial_encrypted",
        ] {
            expected[key] = json!(0);
        }
        expected["tor_dials"] = json!({});
        expected["whole_piece_searches"] = json!(0);
        expected["window_refreshes"] = json!(0);
        expected["piece_bytes"] = json!(4194304);
        expected["received_bytes"] = json!(3000);
        expected["circuits"] = json!([{"id": 7, "peers": 2, "connecting": 1,
            "received_bytes": 2048, "age_s": 12, "first_byte_s": 1.5}]);
        let st = status();
        assert_eq!(serde_json::to_value(&st).unwrap(), expected);
        let back: StreamStatus = serde_json::from_value(expected).unwrap();
        assert_eq!(back, st);
    }

    /// A status from a companion built before the debug display has none of
    /// its fields: it still reads, and says that it does not know.
    #[test]
    fn an_older_status_still_reads() {
        let mut older = serde_json::to_value(status()).unwrap();
        let map = older.as_object_mut().unwrap();
        for key in ["piece_bytes", "received_bytes", "circuits"] {
            assert!(map.remove(key).is_some(), "{key} is in the status");
        }
        let read: StreamStatus = serde_json::from_value(older).unwrap();
        assert_eq!(read.piece_bytes, None);
        assert_eq!(read.received_bytes, 0);
        assert!(read.circuits.is_empty());
    }

    #[test]
    fn dead_status_and_enums_are_snake_case() {
        let mut st = status();
        st.state = State::Dead;
        st.stage = None;
        st.dead_reason = Some(DeadReason::NoVideo);
        let v = serde_json::to_value(&st).unwrap();
        assert_eq!(v["state"], "dead");
        assert_eq!(v["stage"], Value::Null);
        assert_eq!(v["dead_reason"], "no_video");
        for (reason, text) in [
            (DeadReason::NoPeers, "no_peers"),
            (DeadReason::NoMetadata, "no_metadata"),
            (DeadReason::NoVideo, "no_video"),
            (DeadReason::Stalled, "stalled"),
        ] {
            assert_eq!(serde_json::to_value(reason).unwrap(), text);
        }
        for (stage, text) in [
            (Stage::Tor, "tor"),
            (Stage::Peers, "peers"),
            (Stage::Metadata, "metadata"),
            (Stage::Buffering, "buffering"),
        ] {
            assert_eq!(serde_json::to_value(stage).unwrap(), text);
        }
        assert_eq!(serde_json::to_value(State::Ready).unwrap(), "ready");
    }

    #[test]
    fn errors_json_is_pinned_and_round_trips() {
        for (err, expected) in [
            (
                PrepareError::TorDown,
                json!({"error": {"code": "tor_down", "message": "Tor is not connected"}}),
            ),
            (
                PrepareError::LowStorage,
                json!({"error": {"code": "low_storage", "message": "not enough free storage"}}),
            ),
            (
                PrepareError::BadRequest("the info hash must be 40 hexadecimal characters".into()),
                json!({"error": {"code": "bad_request",
                                  "message": "the info hash must be 40 hexadecimal characters"}}),
            ),
            (
                PrepareError::Busy("only one stream may be active".into()),
                json!({"error": {"code": "busy", "message": "only one stream may be active"}}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&err).unwrap(), expected);
            let back: PrepareError = serde_json::from_value(expected).unwrap();
            assert_eq!(back, err);
        }
        assert!(
            serde_json::from_value::<PrepareError>(json!({"error": {"code": "x", "message": ""}}))
                .is_err()
        );
    }

    #[test]
    fn stream_id_and_request_json() {
        assert_eq!(
            serde_json::to_value(StreamId("00112233aabbccdd".into())).unwrap(),
            "00112233aabbccdd"
        );
        let req = PrepareRequest {
            info_hash: "ab".repeat(20),
            name: "Show".into(),
            season: Some(1),
            episode: None,
            runtime_s: None,
            trackers: vec![],
        };
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["episode"], Value::Null);
        assert_eq!(serde_json::from_value::<PrepareRequest>(v).unwrap(), req);
    }
}
