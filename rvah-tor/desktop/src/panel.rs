//! The debug display: what a stream is doing, as a few lines of text, from
//! the readings of its status one after the other.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rvah_tor::StreamStatus;

const MIB: f64 = 1_048_576.0;
/// A circuit with peers that brought nothing for this long shows as quiet.
const QUIET_AFTER: Duration = Duration::from_secs(5);
/// Circuits shown on one line.
const PER_LINE: usize = 8;

/// Turns readings into lines. It remembers the reading before, for rates,
/// and when each circuit last brought something.
pub struct Panel {
    began: Instant,
    file_known_after: Option<Duration>,
    /// The bytes received at the reading before, and when it was taken.
    before: Option<(u64, Instant)>,
    rate: Option<f64>,
    /// Per circuit: its bytes at the last reading, and when they last grew.
    circuits: HashMap<u64, (u64, Instant)>,
}

impl Panel {
    /// `began`: when the stream was asked for.
    pub fn new(began: Instant) -> Self {
        Self {
            began,
            file_known_after: None,
            before: None,
            rate: None,
            circuits: HashMap::new(),
        }
    }

    /// The lines for `status`, read at `at`.
    pub fn lines(&mut self, status: &StreamStatus, at: Instant) -> Vec<String> {
        let since = at.saturating_duration_since(self.began);
        if status.file_bytes.is_some() && self.file_known_after.is_none() {
            self.file_known_after = Some(since);
        }
        // The time between this reading and the one before; none at the first.
        let step = self
            .before
            .map(|(_, before)| at.saturating_duration_since(before).as_secs_f64())
            .filter(|step| *step > 0.0);
        // A total that fell is a stream that started over: no rate from that.
        self.rate = match (self.before, step) {
            (Some((before, _)), Some(step))
                if status.received_bytes > 0 && status.received_bytes >= before =>
            {
                Some((status.received_bytes - before) as f64 / step)
            }
            _ => None,
        };
        self.before = Some((status.received_bytes, at));

        let mut lines = vec![self.start_line(status, since)];
        lines.push(format!(
            "Stream   held {:.0} s · read-ahead {:.0} s · {} · player {:.0} s ahead",
            status.buffered_s, status.read_ahead_s, status.urgency, status.player_lead_s
        ));
        let needs = status
            .bitrate_bps
            .map(|bps| format!(", needs {:.1}", bps as f64 / 8.0 / MIB))
            .unwrap_or_default();
        lines.push(format!(
            "Network  {} MiB/s in{needs} · thrown away {:.0} MiB · {} peers connected · {} addresses known",
            mib_s(self.rate, 1),
            status.wasted_bytes as f64 / MIB,
            status.peers_live,
            status.peers_found
        ));
        // What became of the addresses that are not connected, and whether
        // the peers that are let us download: with two peers of seventy
        // addresses a stream is starved by its swarm when the rest failed,
        // and by this program when they were never dialled.
        lines.push(format!(
            "Peers    {} connected, {} choking us · {} with the whole file · {} being dialled · {} queued · {} failed, to be tried again",
            status.peers_live,
            status.peers_live.saturating_sub(status.peers_unchoked),
            status.peers_seeding,
            status.peers_connecting,
            status.peers_queued,
            status.peers_failed
        ));
        // How the dialling went, once there is something to say: a swarm
        // that opens streams and answers no handshake turns us away, and one
        // that Tor cannot reach says so in Tor's own reasons.
        if status.dials > 0 || !status.tor_dials.is_empty() {
            let mut tor: Vec<(&String, &u64)> = status.tor_dials.iter().collect();
            tor.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            let tor = tor
                .iter()
                .map(|(what, n)| format!("{what} {n}"))
                .collect::<Vec<_>>()
                .join(", ");
            let encrypted = if status.dial_encrypted > 0 {
                format!(" ({} encrypted)", status.dial_encrypted)
            } else {
                String::new()
            };
            lines.push(format!(
                "Dials    {} made, {} opened, {} answered{encrypted}{}",
                status.dials,
                status.dial_streams,
                status.dial_answers,
                if tor.is_empty() {
                    String::new()
                } else {
                    format!(" · Tor: {tor}")
                }
            ));
        }
        lines.push(format!(
            "Storage  cache {:.0} of {:.0} MiB{}",
            status.cache_bytes as f64 / MIB,
            status.cache_cap_bytes as f64 / MIB,
            if status.low_storage {
                " · low storage"
            } else {
                ""
            }
        ));
        // How many there are and how many of them carry a peer: a circuit
        // that was closed is gone from the list below, and the one opened
        // in its place is at the end of it under a new number.
        // (A companion from before the display names no circuits: nothing
        // is said of their peers then.)
        let carrying = if status.circuits.is_empty() {
            String::new()
        } else {
            format!(
                ", {} with a peer",
                status.circuits.iter().filter(|c| c.peers > 0).count()
            )
        };
        lines.push(format!(
            "Circuits {} open{carrying} · {} closed as idle · {} for bad blocks · all swapped {} times",
            status.tunnels,
            status.tunnels_ejected,
            status.circuits_replaced_for_bad_blocks,
            status.swaps
        ));

        let mut cells = Vec::with_capacity(status.circuits.len());
        for circuit in &status.circuits {
            let cell = match self.circuits.get(&circuit.id).copied() {
                // Not seen before, or counting from the start again.
                None => "new".to_owned(),
                Some((bytes, _)) if circuit.received_bytes < bytes => "new".to_owned(),
                Some((bytes, _)) if circuit.received_bytes > bytes => match step {
                    Some(step) => mib_s(Some((circuit.received_bytes - bytes) as f64 / step), 2),
                    None => "new".to_owned(),
                },
                Some(_) if circuit.peers == 0 => "..".to_owned(),
                Some((_, changed)) if at.saturating_duration_since(changed) >= QUIET_AFTER => {
                    "--".to_owned()
                }
                Some(_) => "0.00".to_owned(),
            };
            let changed = match self.circuits.get(&circuit.id) {
                Some((bytes, changed)) if *bytes == circuit.received_bytes => *changed,
                _ => at,
            };
            self.circuits
                .insert(circuit.id, (circuit.received_bytes, changed));
            cells.push(format!("{:>3} {:<4}", circuit.id, cell));
        }
        self.circuits
            .retain(|id, _| status.circuits.iter().any(|c| c.id == *id));
        for row in cells.chunks(PER_LINE) {
            lines.push(row.join(" ").trim_end().to_owned());
        }
        lines
    }

    fn start_line(&self, status: &StreamStatus, since: Duration) -> String {
        let (Some(known_after), Some(file_bytes)) = (self.file_known_after, status.file_bytes)
        else {
            let waiting = match (status.state, status.stage) {
                (rvah_tor::State::Dead, _) => "stopped".to_owned(),
                (_, Some(rvah_tor::Stage::Tor)) => {
                    format!("starting Tor {} %", status.tor_progress)
                }
                (_, Some(rvah_tor::Stage::Peers)) => "finding peers".to_owned(),
                (_, Some(rvah_tor::Stage::Metadata)) => "reading the file list".to_owned(),
                _ => "starting".to_owned(),
            };
            return format!("Start    {} s · {waiting}", since.as_secs());
        };
        let mut line = format!(
            "Start    file known after {} s · {:.1} GiB",
            known_after.as_secs(),
            file_bytes as f64 / MIB / 1024.0
        );
        if let Some(piece) = status.piece_bytes {
            line.push_str(&match piece {
                piece if piece >= 1 << 20 => format!(" · pieces {} MiB", piece >> 20),
                piece => format!(" · pieces {} KiB", piece >> 10),
            });
        }
        if let Some(bps) = status.bitrate_bps {
            line.push_str(&format!(" · {:.1} Mbit/s", bps as f64 / 1e6));
        }
        line
    }

    /// The bytes a second coming in at the last reading; none before the
    /// second reading.
    pub fn rate(&self) -> Option<f64> {
        self.rate
    }
}

/// Bytes a second as MiB a second with `places` decimals; a dash for none.
fn mib_s(rate: Option<f64>, places: usize) -> String {
    match rate {
        Some(rate) => format!("{:.*}", places, rate / MIB),
        None => "—".to_owned(),
    }
}

/// One line for a terminal: the stream at `t` seconds since it was asked for.
pub fn one_line(t: Duration, status: &StreamStatus, rate: Option<f64>) -> String {
    let state = match (status.state, status.stage) {
        (rvah_tor::State::Dead, _) => "dead".to_owned(),
        (rvah_tor::State::Ready, _) => "ready".to_owned(),
        (_, Some(rvah_tor::Stage::Tor)) => format!("tor {}%", status.tor_progress),
        (_, Some(rvah_tor::Stage::Peers)) => "peers".to_owned(),
        (_, Some(rvah_tor::Stage::Metadata)) => "file list".to_owned(),
        (_, Some(rvah_tor::Stage::Buffering)) => "buffering".to_owned(),
        _ => "starting".to_owned(),
    };
    format!(
        "{:>4} s  {state:<9}  held {:.0} s  ahead {:.0} s  {:<8}  {} MiB/s  {} peers  {} circuits  cache {:.0} MiB",
        t.as_secs(),
        status.buffered_s,
        status.read_ahead_s,
        status.urgency,
        mib_s(rate, 1),
        status.peers_live,
        status.tunnels,
        status.cache_bytes as f64 / MIB
    )
}

/// The lines as one overlay for mpv's screen (ASS events): top left, in a
/// fixed-width face, with everything a line holds shown as it is.
pub fn ass(lines: &[String]) -> String {
    let mut text = String::from("{\\an7}{\\fnmonospace}{\\fs16}{\\bord1}");
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            text.push_str("\\N");
        }
        for c in line.chars() {
            match c {
                // A hard space: columns stay in line and nothing wraps.
                ' ' => text.push_str("\\h"),
                // What would begin a style block, or an escape: shown instead.
                '{' => text.push_str("\\{"),
                '\\' => text.push_str("\\\u{feff}"),
                '\n' | '\r' => {}
                c => text.push(c),
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// A status as the companion gives it, with `change` laid over a film of
    /// 20 GiB at 22.4 Mbit/s that is playing calmly.
    fn status(change: Value) -> StreamStatus {
        let mut v = json!({
            "stream_id": "0123456789abcdef", "state": "ready", "stage": null, "tor_progress": 100,
            "peers_found": 190, "peers_live": 31, "buffered_s": 11.4, "needed_s": 10.0,
            "peers_queued": 1, "peers_connecting": 4, "peers_failed": 150, "peers_unchoked": 29, "peers_seeding": 30,
            "file_name": "film.mkv", "file_bytes": 21474836480u64, "bitrate_bps": 22_400_000,
            "cache_bytes": 100_663_296, "cache_cap_bytes": 143_654_912, "low_storage": true, "warning": null,
            "tunnels": 3, "swaps": 2, "tunnels_ejected": 1, "wasted_bytes": 12_582_912,
            "read_ahead_s": 28.2, "player_lead_s": 30.0, "urgency": "calm",
            "circuits_replaced_for_bad_blocks": 0,
            "piece_bytes": 16_777_216, "received_bytes": 104_857_600,
            "circuits": [
                {"id": 1, "peers": 2, "connecting": 0, "received_bytes": 10_485_760, "age_s": 40, "first_byte_s": 1.0},
                {"id": 2, "peers": 1, "connecting": 1, "received_bytes": 2_097_152, "age_s": 40, "first_byte_s": 2.0},
                {"id": 5, "peers": 0, "connecting": 0, "received_bytes": 0, "age_s": 3, "first_byte_s": null}
            ],
            "dead_reason": null
        });
        for (key, value) in change.as_object().unwrap() {
            v[key] = value.clone();
        }
        serde_json::from_value(v).unwrap()
    }
    fn circuits(bytes: [u64; 3]) -> Value {
        json!([
            {"id": 1, "peers": 2, "connecting": 0, "received_bytes": bytes[0], "age_s": 41, "first_byte_s": 1.0},
            {"id": 2, "peers": 1, "connecting": 1, "received_bytes": bytes[1], "age_s": 41, "first_byte_s": 2.0},
            {"id": 5, "peers": 0, "connecting": 0, "received_bytes": bytes[2], "age_s": 4, "first_byte_s": null}
        ])
    }

    #[test]
    fn two_readings_a_second_apart_give_the_lines_of_the_design() {
        let t0 = Instant::now();
        let mut panel = Panel::new(t0);
        panel.lines(&status(json!({})), t0 + Duration::from_secs(21));
        let lines = panel.lines(
            &status(json!({
                "received_bytes": 104_857_600u64 + 6_081_741,
                "circuits": circuits([10_485_760 + 325_059, 2_097_152 + 20_972, 0]),
            })),
            t0 + Duration::from_secs(22),
        );
        assert_eq!(
            lines,
            [
                "Start    file known after 21 s · 20.0 GiB · pieces 16 MiB · 22.4 Mbit/s",
                "Stream   held 11 s · read-ahead 28 s · calm · player 30 s ahead",
                "Network  5.8 MiB/s in, needs 2.7 · thrown away 12 MiB · 31 peers connected · 190 addresses known",
                "Peers    31 connected, 2 choking us · 30 with the whole file · 4 being dialled · 1 queued · 150 failed, to be tried again",
                "Storage  cache 96 of 137 MiB · low storage",
                "Circuits 3 open, 2 with a peer · 1 closed as idle · 0 for bad blocks · all swapped 2 times",
                "  1 0.31   2 0.02   5 ..",
            ]
        );
        assert!((panel.rate().unwrap() - 6_081_741.0).abs() < 1.0);
    }

    #[test]
    fn the_first_reading_has_no_rates() {
        let t0 = Instant::now();
        let mut panel = Panel::new(t0);
        let lines = panel.lines(&status(json!({})), t0 + Duration::from_secs(3));
        assert_eq!(
            lines[2],
            "Network  — MiB/s in, needs 2.7 · thrown away 12 MiB · 31 peers connected · 190 addresses known"
        );
        assert_eq!(lines[6], "  1 new    2 new    5 new");
        assert_eq!(panel.rate(), None);
    }

    #[test]
    fn a_circuit_with_peers_that_brings_nothing_for_five_seconds_shows_as_quiet() {
        let t0 = Instant::now();
        let mut panel = Panel::new(t0);
        panel.lines(&status(json!({})), t0);
        let same = status(json!({}));
        let after = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(panel.lines(&same, after(4))[6], "  1 0.00   2 0.00   5 ..");
        assert_eq!(panel.lines(&same, after(5))[6], "  1 --     2 --     5 ..");
        // Bytes again: a rate again.
        let again = status(json!({"circuits": circuits([10_485_760 + 1_048_576, 2_097_152, 0])}));
        assert_eq!(panel.lines(&again, after(6))[6], "  1 1.00   2 --     5 ..");
    }

    #[test]
    fn circuits_that_come_go_or_start_over_never_give_a_rate_below_nothing() {
        let t0 = Instant::now();
        let mut panel = Panel::new(t0);
        panel.lines(&status(json!({})), t0);
        // Circuit 1 is gone, 9 is new, 2 counts from the start again (the
        // stream was prepared again), and so does the total.
        let changed = status(json!({
            "received_bytes": 1000,
            "tunnels": 2,
            "circuits": [
                {"id": 2, "peers": 1, "connecting": 0, "received_bytes": 4096, "age_s": 1, "first_byte_s": 0.5},
                {"id": 9, "peers": 1, "connecting": 0, "received_bytes": 8192, "age_s": 1, "first_byte_s": 0.5}
            ],
        }));
        let lines = panel.lines(&changed, t0 + Duration::from_secs(1));
        assert!(lines[2].starts_with("Network  — MiB/s in"), "{}", lines[2]);
        assert_eq!(lines[6], "  2 new    9 new");
        assert_eq!(panel.rate(), None);
    }

    #[test]
    fn more_than_eight_circuits_go_on_the_next_line() {
        let t0 = Instant::now();
        let mut panel = Panel::new(t0);
        let many: Vec<Value> = (1..=10)
            .map(|id| json!({"id": id, "peers": 0, "connecting": 0, "received_bytes": 0, "age_s": 1, "first_byte_s": null}))
            .collect();
        let s = status(json!({"circuits": many, "tunnels": 10}));
        panel.lines(&s, t0);
        let lines = panel.lines(&s, t0 + Duration::from_secs(1));
        assert_eq!(lines.len(), 8);
        assert_eq!(
            lines[6],
            "  1 ..     2 ..     3 ..     4 ..     5 ..     6 ..     7 ..     8 .."
        );
        assert_eq!(lines[7], "  9 ..    10 ..");
    }

    #[test]
    fn a_status_from_before_the_display_shows_what_it_has() {
        let t0 = Instant::now();
        let mut panel = Panel::new(t0);
        let mut old = serde_json::to_value(status(json!({}))).unwrap();
        for key in ["piece_bytes", "received_bytes", "circuits"] {
            old.as_object_mut().unwrap().remove(key);
        }
        let old: StreamStatus = serde_json::from_value(old).unwrap();
        panel.lines(&old, t0);
        let lines = panel.lines(&old, t0 + Duration::from_secs(1));
        assert_eq!(
            lines[0],
            "Start    file known after 0 s · 20.0 GiB · 22.4 Mbit/s"
        );
        assert!(lines[2].starts_with("Network  — MiB/s in"), "{}", lines[2]);
        assert_eq!(
            lines[5],
            "Circuits 3 open · 1 closed as idle · 0 for bad blocks · all swapped 2 times"
        );
        assert_eq!(lines.len(), 6);
    }

    #[test]
    fn before_the_file_is_known_the_start_line_says_what_is_awaited() {
        let t0 = Instant::now();
        let mut panel = Panel::new(t0);
        let s = status(
            json!({"state": "starting", "stage": "peers", "file_bytes": null, "bitrate_bps": null,
                              "piece_bytes": null, "peers_live": 0, "peers_found": 4, "circuits": [], "tunnels": 1}),
        );
        let lines = panel.lines(&s, t0 + Duration::from_secs(7));
        assert_eq!(lines[0], "Start    7 s · finding peers");
    }

    #[test]
    fn what_became_of_the_dials_is_a_line_when_there_is_something_to_say() {
        let t0 = Instant::now();
        let mut panel = Panel::new(t0);
        // Nothing dialled yet: no line.
        assert!(
            !panel
                .lines(&status(json!({})), t0)
                .iter()
                .any(|l| l.starts_with("Dials"))
        );
        let dialled = status(json!({
            "dials": 130, "dial_streams": 5, "dial_answers": 3, "dial_encrypted": 2,
            "tor_dials": {"Opened": 9, "ExitTimeout": 150, "RemoteConnectionRefused": 40},
        }));
        let lines = panel.lines(&dialled, t0 + Duration::from_secs(1));
        assert_eq!(
            lines[4],
            "Dials    130 made, 5 opened, 3 answered (2 encrypted) · Tor: ExitTimeout 150, RemoteConnectionRefused 40, Opened 9"
        );
    }

    #[test]
    fn small_pieces_are_given_in_kib() {
        let t0 = Instant::now();
        let mut panel = Panel::new(t0);
        let lines = panel.lines(&status(json!({"piece_bytes": 262_144})), t0);
        assert!(lines[0].contains("pieces 256 KiB"), "{}", lines[0]);
    }

    #[test]
    fn the_terminal_line_is_short() {
        let s = status(json!({}));
        assert_eq!(
            one_line(Duration::from_secs(75), &s, Some(6_081_741.0)),
            "  75 s  ready      held 11 s  ahead 28 s  calm      5.8 MiB/s  31 peers  3 circuits  cache 96 MiB"
        );
        let starting = status(json!({"state": "starting", "stage": "tor", "tor_progress": 44}));
        assert!(one_line(Duration::from_secs(2), &starting, None).starts_with("   2 s  tor 44%  "));
    }

    #[test]
    fn the_overlay_shows_every_character_as_it_is() {
        let text = ass(&["Start    {x} a\\b".to_string(), "  1 0.31".to_string()]);
        assert_eq!(
            text,
            "{\\an7}{\\fnmonospace}{\\fs16}{\\bord1}Start\\h\\h\\h\\h\\{x}\\ha\\\u{feff}b\\N\\h\\h1\\h0.31"
        );
    }
}
