//! The four start-up timings, worked out from the stream's statuses.

use rvah_tor::{State, StreamStatus};
use serde_json::{Value, json};

/// When each step of the start first happened, in seconds since the start of
/// the run. `None` for a step that has not happened (yet).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Timings {
    /// The transport first reported ready.
    pub tor_ready: Option<f64>,
    /// `peers_found` or `peers_live` first rose above 0.
    pub first_peer: Option<f64>,
    /// The status first showed a file name.
    pub metadata: Option<f64>,
    /// The state became `ready`.
    pub ready: Option<f64>,
}

impl Timings {
    /// Takes one observation: `t_s` seconds into the run, whether the
    /// transport is ready, and the stream's status (`None` before the stream
    /// exists). Each timing keeps the first time it is seen.
    pub fn observe(&mut self, t_s: f64, tor_ready: bool, status: Option<&StreamStatus>) {
        if tor_ready {
            self.tor_ready.get_or_insert(t_s);
        }
        let Some(status) = status else { return };
        if status.peers_found > 0 || status.peers_live > 0 {
            self.first_peer.get_or_insert(t_s);
        }
        if status.file_name.is_some() {
            self.metadata.get_or_insert(t_s);
        }
        if status.state == State::Ready {
            self.ready.get_or_insert(t_s);
        }
    }

    /// The final line: the result and the four timings, `null` where a step
    /// did not happen, plus the swaps and the peak memory of the process.
    pub fn final_line(&self, result: &str, swaps: u32, peak_rss_kb: Option<u64>) -> Value {
        json!({
            "result": result,
            "t_tor_ready_s": self.tor_ready,
            "t_first_peer_s": self.first_peer,
            "t_metadata_s": self.metadata,
            "t_ready_s": self.ready,
            "swaps": swaps,
            "peak_rss_kb": peak_rss_kb,
        })
    }
}

/// A status as one output line: the status JSON plus `t_s`.
pub fn status_line(status: &StreamStatus, t_s: f64) -> Value {
    let mut line = serde_json::to_value(status).expect("a status is always valid JSON");
    line["t_s"] = json!(t_s);
    line
}

/// Seconds rounded to a tenth, for output.
pub fn tenths(seconds: f64) -> f64 {
    (seconds * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use rvah_tor::Stage;

    fn status(state: State, stage: Option<Stage>) -> StreamStatus {
        StreamStatus {
            stream_id: "0123456789abcdef".into(),
            state,
            stage,
            tor_progress: 0,
            peers_found: 0,
            peers_live: 0,
            buffered_s: 0.0,
            needed_s: 10.0,
            file_name: None,
            file_bytes: None,
            bitrate_bps: None,
            cache_bytes: 0,
            cache_cap_bytes: 0,
            low_storage: false,
            warning: None,
            tunnels: 1,
            tunnels_ejected: 0,
            swaps: 0,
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
            piece_bytes: None,
            received_bytes: 0,
            circuits: Vec::new(),
            dead_reason: None,
        }
    }

    #[test]
    fn a_full_start_records_each_step_once_at_its_first_sight() {
        let mut t = Timings::default();

        // Before the stream exists: Tor comes up at 4.2 s.
        t.observe(1.0, false, None);
        t.observe(4.2, true, None);
        t.observe(4.3, true, None);

        let mut s = status(State::Starting, Some(Stage::Peers));
        t.observe(4.4, true, Some(&s));
        s.peers_found = 7;
        t.observe(6.0, true, Some(&s));
        s.peers_found = 9;
        t.observe(6.1, true, Some(&s));

        s.stage = Some(Stage::Buffering);
        s.file_name = Some("film.mkv".into());
        s.peers_live = 3;
        t.observe(9.5, true, Some(&s));

        s.buffered_s = 10.0;
        s.state = State::Ready;
        s.stage = None;
        t.observe(21.0, true, Some(&s));
        t.observe(22.0, true, Some(&s));

        assert_eq!(
            t,
            Timings {
                tor_ready: Some(4.2),
                first_peer: Some(6.0),
                metadata: Some(9.5),
                ready: Some(21.0),
            }
        );
    }

    #[test]
    fn a_peer_seen_only_live_counts_and_a_dead_stream_never_becomes_ready() {
        let mut t = Timings::default();
        let mut s = status(State::Starting, Some(Stage::Buffering));
        s.peers_live = 1;
        t.observe(3.0, true, Some(&s));
        let mut dead = status(State::Dead, None);
        dead.peers_live = 1;
        t.observe(50.0, true, Some(&dead));
        assert_eq!(t.first_peer, Some(3.0));
        assert_eq!(t.ready, None);
        assert_eq!(t.metadata, None);
    }

    #[test]
    fn steps_that_never_happened_are_null_in_the_final_line() {
        let mut t = Timings::default();
        t.observe(2.0, true, None);
        let line = t.final_line("timeout", 2, None);
        assert_eq!(
            line,
            json!({
                "result": "timeout",
                "t_tor_ready_s": 2.0,
                "t_first_peer_s": null,
                "t_metadata_s": null,
                "t_ready_s": null,
                "swaps": 2,
                "peak_rss_kb": null,
            })
        );
    }

    #[test]
    fn a_status_line_is_the_status_plus_t_s() {
        let s = status(State::Starting, Some(Stage::Tor));
        let line = status_line(&s, 3.0);
        assert_eq!(line["t_s"], 3.0);
        assert_eq!(line["state"], "starting");
        assert_eq!(line["stage"], "tor");
        assert_eq!(line["swaps"], 0);
    }

    #[test]
    fn output_times_are_rounded_to_a_tenth() {
        assert_eq!(tenths(1.04), 1.0);
        assert_eq!(tenths(1.06), 1.1);
    }
}
