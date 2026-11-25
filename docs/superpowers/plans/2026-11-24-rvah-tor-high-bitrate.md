# rvah-tor High-Bitrate Streaming Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The tunnel pool plays bitrates well above 8 Mbit/s with duplicate downloads cut to a small bounded share, by giving each peer only what it can deliver soon, repeating only late blocks, judging urgency from the player's side, and adapting the read-ahead.

**Architecture:** The vendored engine's urgent-block scheduler becomes the one scheduler for the whole read-ahead: it measures each peer's speed, admits requests by queue time, and repeats late blocks under a budget. The core feeds it the read-ahead in playback order with a near-zone count and an urgency level computed from the reader, and sizes the read-ahead with a small controller. The CLI gains a player model so the effect is measured through real Tor before and after.

**Tech Stack:** Rust (edition 2024), the `rvah-tor/` workspace: vendored `librqbit` 9.1.0, `arti-client` 0.47, tokio.

**Spec:** `docs/superpowers/specs/2026-11-24-rvah-tor-high-bitrate-design.md` (and `2026-11-23-companion-tor-streaming-design.md` for everything it does not change).

## Global Constraints

- All code under `rvah-tor/`. The repo is public: no hostnames, IP addresses, keys, personal names, site names or info hashes in code, tests, fixtures, logs, docs or commit messages. Live runs take hashes on the command line only.
- Nothing leaves the device except through Tor. No task adds a socket, a listener or UDP.
- Build and test inside `rvah-tor/` with `CARGO_TARGET_DIR=/mnt/vrdata/rvah-tor-target RUSTFLAGS="-C link-arg=-fuse-ld=mold"`. Every Rust task ends with `cargo test` (own crates), `cargo test -p librqbit` when the engine changed, `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` for the own crates.
- Changes to `vendor/` are separate commits whose message starts `engine:`.
- Numbers, verbatim from the spec: near zone = next 10 s; queue time 3 s (1.5 s for near-zone blocks when starving); unknown peer 2 blocks; late after 4×/3×/2× the peer's usual gap with floors 1 s/500 ms/300 ms (calm/short/starving), unknown speed 2 s/1.5 s/1 s, 5 s in any case; at most 2 copies, 3 when starving; repeat budget 10 %/25 %/50 %; starving under 4 s, short under 10 s; lead capped at 30 s; read-ahead 30 s to 120 s, grow ×1.5 on a dip under a third after being full (≥ 90 %), shrink ×0.85 after 180 s calm; min 4 tunnels on a near-zone piece.
- The Shield is never woken and never sent input. CLI runs there only when `mWakefulness=Awake` and nothing is playing (the measure script already checks).
- The pool rules of 2026-11-24 (owner) are not changed.

## Review Focus

1. A fast peer stops mid-queue while holding near-zone blocks (its circuit died): the blocks are asked again on another tunnel within the late limit, and playback goes on. (Task 3)
2. Only one or two tunnels have peers that hold the next piece: the quarter rule must not idle them; a tunnel at its quarter works on the following piece, and takes the rest after a quarter of a second. (Task 3)
3. No runtime is known and the film is far above 8 Mbit/s: once the player reads steadily the window is sized from its reads, not from 8 Mbit/s. (Task 5)
4. The player pauses for minutes and resumes, or seeks: the lead never goes negative, never exceeds 30 s, restarts at a seek, and a full read-ahead still reads as calm. (Task 4)
5. The read-ahead is full and the stream is calm: tunnels that are given nothing are not ejected as weak. (Task 4)

---

### Task 1: CLI player model and waste by cause (measurement first)

**Files:**
- Modify: `rvah-tor/vendor/librqbit/src/urgent.rs` (`UrgentStats`), `rvah-tor/vendor/librqbit/src/torrent_state/live/mod.rs` (the two places that count)
- Modify: `rvah-tor/core/src/api.rs`, `rvah-tor/core/src/engine.rs` (status fields)
- Create: `rvah-tor/cli/src/player.rs`; Modify: `rvah-tor/cli/src/main.rs`, `rvah-tor/cli/src/args.rs`, `rvah-tor/scripts/measure-start.sh`

**Interfaces:**
- Produces (engine): `pub struct UrgentStats { pub duplicate_bytes: u64, pub lost_race_bytes: u64, pub cancelled_bytes: u64, pub raced_blocks: u64, pub timed_out_blocks: u64 }`; `duplicate_bytes == lost_race_bytes + cancelled_bytes` always.
- Produces (core, JSON additive): `StreamStatus.wasted_race_bytes`, `.wasted_cancelled_bytes`, `.repeated_blocks`, `.timed_out_blocks`.
- Produces (CLI): `--player-buffer-s N` (default 0 = the paced reader, unchanged). `player::Model`:
```rust
pub struct Model { /* buffer_s, bitrate, clock */ }
pub enum Step { Read, Wait(Duration) }           // what the reader does next
impl Model {
    pub fn new(buffer_s: f64, bitrate_bps: u64) -> Self;
    pub fn delivered(&mut self, now: Instant, bytes: u64);   // bytes handed to the player
    pub fn next(&mut self, now: Instant) -> Step;            // Read while held < buffer_s, else Wait
    pub fn stalls(&self) -> (u64, f64);                      // count, seconds: playback clock caught up with delivery
    pub fn played_s(&self, now: Instant) -> f64;
}
```
  Playback starts at the first delivered byte and runs in real time while held seconds > 0; a stall is any time the clock is stopped after it started; a stall is counted once it has lasted over 1 s (as the paced reader does).
- Final CLI line adds `"waste":{"lost_race":…,"cancelled":…,"repeated_blocks":…,"timed_out_blocks":…}`, `"cpu_s"` (user+system of this process from `/proc/self/stat`) and `"player":{"buffer_s":…,"stalls":…,"stall_s":…,"played_s":…}`.
- `measure-start.sh` gets `-B SECONDS` (passes `--player-buffer-s`) and adds `waste_mb` and `cpu_s` columns.

- [ ] **Step 1: Failing tests** (`cli/src/player.rs`, fake clock by passing `Instant`s)
```rust
#[test] fn reads_until_the_buffer_is_full_then_waits() {
    let t = Instant::now(); let mut m = Model::new(20.0, 8_000_000);
    assert!(matches!(m.next(t), Step::Read));
    m.delivered(t, 20_000_000);                       // 20 s of video
    assert!(matches!(m.next(t), Step::Wait(_)));
    assert!(matches!(m.next(t + Duration::from_secs(5)), Step::Read));   // 15 s held
}
#[test] fn a_gap_longer_than_the_buffer_is_one_stall() {
    let t = Instant::now(); let mut m = Model::new(20.0, 8_000_000);
    m.delivered(t, 4_000_000);                        // 4 s held
    m.next(t + Duration::from_secs(10));              // ran dry at 4 s, stalled 6 s
    m.delivered(t + Duration::from_secs(10), 8_000_000);
    m.next(t + Duration::from_secs(11));
    let (n, s) = m.stalls(); assert_eq!(n, 1); assert!((s - 6.0).abs() < 0.01);
    assert!((m.played_s(t + Duration::from_secs(11)) - 5.0).abs() < 0.01);
}
#[test] fn a_short_dry_spell_is_not_counted() { /* 0.5 s dry -> (0, 0.0) */ }
```
  and in `urgent.rs`: after a lost race `stats().lost_race_bytes == 16384 && duplicate_bytes == 16384`; after `record_cancelled_bytes(100)` `cancelled_bytes == 100 && duplicate_bytes == 16484`.
- [ ] **Step 2:** Run `cargo test -p rvah-tor-cli player` and `cargo test -p librqbit urgent`. Expected: compile failure.
- [ ] **Step 3:** Implement. The player task loops `match model.next(now) { Read => read up to 64 KiB (30 s timeout) then delivered(); Wait(d) => sleep(d.min(100 ms)) }` until `--play-s` seconds have been *played* or end of file.
- [ ] **Step 4:** Run the tests, clippy, fmt. Expected: PASS.
- [ ] **Step 5:** Commit `engine: count duplicates by cause` (vendor) and `cli: a player model with its own buffer; waste by cause` (rest).

### Task 2: Baseline through Tor (before)

**Files:**
- Create: `rvah-tor/docs/measurements/2026-11-high-bitrate.md`

- [ ] **Step 1:** `cargo build --release -p rvah-tor-cli`.
- [ ] **Step 2:** On this machine, pool 8, 120 s played, 3 runs each, with `scripts/measure-start.sh` (hashes on the command line): both test films at their own runtime with `-B 0` and `-B 50`; the larger film at a third and a sixth of its runtime with `-B 50`.
- [ ] **Step 3:** Record in the measurements file, section "Before": ready time, stalls, waste by cause as a share of the bytes played, CPU seconds per played megabyte. No hashes, file names or addresses.
- [ ] **Step 4:** Commit `rvah-tor: high-bitrate baseline before the scheduler change`.

### Task 3: Engine: one scheduler that deals by speed and repeats only late blocks

**Files:**
- Modify: `rvah-tor/vendor/librqbit/src/urgent.rs` (rewrite of the policy; keep the type names)
- Modify: `rvah-tor/vendor/librqbit/src/torrent_state/live/mod.rs` (`request_urgent_block`, `on_received_piece`), `rvah-tor/vendor/librqbit/src/torrent_state/mod.rs` (`validate_urgent`), `rvah-tor/vendor/librqbit/src/lib.rs` (export `Urgency`)
- Test: `urgent.rs` tests module; `rvah-tor/vendor/librqbit/src/tests/e2e_urgent.rs`

**Interfaces:**
- Produces:
```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Urgency { #[default] Calm, Short, Starving }
pub struct UrgentConfig {
    pub pieces: Vec<u32>,        // the read-ahead, in playback order
    pub near: usize,             // how many leading pieces are the near zone
    pub urgency: Urgency,
    pub min_tunnels: u8,
    pub block_timeout: Duration,
}
impl Urgent {
    /// `inflight`: every request this peer has outstanding, of any kind.
    pub fn next_block(&mut self, peer: PeerHandle, tunnel: TunnelId, has: impl Fn(u32) -> bool,
                      available: usize, inflight: usize, now: Instant) -> Option<BlockKey>;
    /// Every block received from `peer`, scheduled here or not.
    pub fn note_arrival(&mut self, peer: PeerHandle, bytes: u32, now: Instant);
    pub fn peer_speed(&self, peer: PeerHandle) -> Option<f64>;   // bytes per second
}
```
  `copies` is gone; `validate_urgent` requires `near <= pieces.len()`.
- Rules, in the order `next_block` applies them:
  1. Admission. `queue_s = (inflight + 1) × 16384 / speed`. A peer with nothing outstanding is always admitted for one block. Unknown speed: admitted while `inflight < 2`. Known: needs `queue_s <= 3.0`; a near-zone block when `Starving` needs `queue_s <= 1.5`.
  2. Repeats (scanned at most every 50 ms when the scan finds nothing). A block with attempts, none on this tunnel, is taken if every attempt is late and either all are older than `block_timeout` (a timeout: no budget, any zone, any asker), or it is in the near zone, has fewer than 2 attempts (3 when `Starving`), the asker's speed is known, and the budget has a token.
  3. Otherwise the first unassigned block in playback order. In a near-zone piece, a tunnel that has taken `ceil(blocks / spread)` blocks while fewer than `spread = min(min_tunnels, available)` tunnels have taken part and the piece is younger than `block_timeout` skips to the next piece.
- Speed: bytes counted in buckets of at least 250 ms while the peer has requests outstanding; `speed = 0.7 × old + 0.3 × bucket`; the first bucket sets it. While requests are outstanding and nothing has arrived for over 1 s, the speed used is `speed × 1 s / silence`.
- Late: `now − max(attempt.since, peer's last arrival) >= limit`, `limit = min(block_timeout, max(floor, mult × 16384 / speed))`, values in Global Constraints.
- Budget: starts at 16 tokens, capped at 64; each first request of a block adds 0.10/0.25/0.50; a repeat that is not a timeout costs 1.

- [ ] **Step 1: Failing unit tests** (`urgent.rs`; helper `book(pieces, near, urgency, blocks)`; `feed(u, peer, n, ms)` notes `n` arrivals of 16384 bytes `ms` apart to give a peer a speed)
```rust
#[test] fn an_unknown_peer_gets_two_blocks_then_waits() { /* inflight 0,1 -> Some; inflight 2 -> None */ }
#[test] fn a_fast_peer_may_queue_three_seconds_of_its_speed() {
    // 1 MiB/s known: admitted at inflight 190 (3.0 s), refused at 192
}
#[test] fn a_slow_peer_holds_few_blocks() { /* 16 KiB/s known: admitted at inflight 2, refused at 3 */ }
#[test] fn an_idle_peer_is_always_admitted_for_one_block() { /* speed decayed to ~0, inflight 0 -> Some */ }
#[test] fn nothing_is_repeated_while_the_first_request_is_on_time() {
    // Starving, peer 1 (fast, tunnel 0) holds every block and arrived 100 ms ago: peer 2 on tunnel 1 gets None
}
#[test] fn a_quiet_peers_near_block_is_repeated_on_another_tunnel() {
    // Calm: at +0.9 s None, at +1.1 s Some(same block); stats().raced_blocks == 1; same tunnel never
}
#[test] fn a_far_block_is_repeated_only_at_the_timeout() { /* near = 0: None at +4.9 s, Some at +5.1 s, timed_out_blocks == 1 */ }
#[test] fn repeats_stop_when_the_budget_is_spent() {
    // Calm, 200 late near blocks: exactly 16 + floor(0.10 × first requests) repeats are handed out
}
#[test] fn copies_are_two_or_three_by_urgency() { /* a block late on two tunnels: third attempt only when Starving */ }
#[test] fn a_tunnel_at_its_quarter_moves_to_the_next_piece() {
    // near piece 7 (64 blocks, min_tunnels 4, available 4): tunnel 0 takes 16 of piece 7, then blocks of piece 8
}
#[test] fn the_quarter_rule_lapses_after_the_timeout() { /* +5.1 s: tunnel 0 takes piece 7 again */ }
#[test] fn the_earliest_piece_is_served_first() { /* as today */ }
#[test] fn a_failed_hash_makes_every_block_available_again() { /* as today */ }
#[test] fn a_lost_peer_returns_its_blocks_and_its_speed_is_forgotten() {}
#[test] fn cancellation_history_is_bounded_by_the_current_window() { /* as today */ }
```
- [ ] **Step 2:** Run `cargo test -p librqbit urgent`. Expected: compile failure.
- [ ] **Step 3:** Implement the scheduler and the two call sites (`request_urgent_block` passes the peer's `requested_inflight_count()`; `on_received_piece` calls `note_arrival` for every block before the urgent/normal split).
- [ ] **Step 4: e2e** (`tests/e2e_urgent.rs`): keep the four tests passing with `near`/`urgency` in place of `copies`; add
```rust
#[tokio::test] async fn a_throttled_tunnel_carries_a_small_share() {
    // 4 tunnels, one throttled to 64 KiB/s, 16 MiB urgent: the throttled tunnel fetched < 10 % of the bytes,
    // duplicate_bytes < 5 % of 16 MiB, bytes match the source
}
#[tokio::test] async fn a_tunnel_that_stops_mid_stream_does_not_stall_the_rest() {
    // one tunnel delivers 1 MiB then hangs: all 16 MiB complete, no gap in completed bytes longer than 2 s
}
```
- [ ] **Step 5:** Run `cargo test -p librqbit`. Expected: PASS.
- [ ] **Step 6:** Commit `engine: one block scheduler that deals by speed and repeats only late blocks`.

### Task 4: Core: the read-ahead in the scheduler, urgency from the player, pool rating only when wanting

**Files:**
- Create: `rvah-tor/core/src/adapt.rs` (`Lead`, later `ReadAhead` and `Consumption`)
- Modify: `rvah-tor/core/src/window.rs`, `rvah-tor/core/src/engine.rs`, `rvah-tor/core/src/reader.rs`, `rvah-tor/core/src/pool.rs`, `rvah-tor/core/src/api.rs`, `rvah-tor/core/src/lib.rs`
- Test: in each; `rvah-tor/core/tests/local_swarm.rs`

**Interfaces:**
- Consumes: Task 3 `UrgentConfig`, `Urgency`.
- Produces:
```rust
// window.rs
pub struct Plan { pub window: Vec<Range<u32>>, pub urgent: Vec<u32> /* whole read-ahead from the read position */,
                  pub near: usize, pub keep_from_piece: u32, pub low_storage: bool, pub read_ahead_s: f32, pub rewind_s: f32 }
pub fn plan(layout: &Layout, play_pos: u64, rate_bps: u64, target_s: f32, budget: u64) -> Option<Plan>;
pub fn urgency_for(buffer_s: f32) -> librqbit::Urgency;      // < 4 Starving, < 10 Short, else Calm; replaces copies_for
// adapt.rs
pub struct Lead { /* first delivery time, bytes since open */ }
impl Lead { pub fn new() -> Self; pub fn reset(&mut self); pub fn delivered(&mut self, now: Instant, bytes: u64);
            pub fn seconds(&self, now: Instant, rate_bps: u64) -> f32; }     // clamp(delivered_s − elapsed_s, 0, 30)
// pool.rs: tick gains the player's buffer
pub fn tick(&mut self, now: Instant, tunnels: &[Sample], buffered_s: f32, player_buffer_s: f32,
            read_ahead_target_s: f32, arrival_bps: u64, bitrate_bps: u64, ready: bool) -> Vec<Action>;
// api.rs (JSON additive)
StreamStatus { …, pub read_ahead_s: f32, pub player_lead_s: f32, pub urgency: String /* "calm" | "short" | "starving" */ }
```
- Behaviour: `plan` keeps as much rewind as fits (down to none) before cutting the read-ahead; `low_storage` is set only when the read-ahead is cut below `target_s`. The engine's player buffer is `buffered_seconds(contiguous) + lead.seconds()`; it sets `urgency` and the pool's "behind" (`player_buffer_s < target / 2`, or `< target` with arrival under 1.5× the bitrate). The pool counts a tunnel's 10 s window toward "weak" only when `buffered_s < 0.9 × read_ahead_target_s`. `Reader::read` reports delivered bytes to the stream's `Lead`; `Engine::open` resets it.

- [ ] **Step 1: Failing tests**
```rust
// window.rs
#[test] fn the_whole_read_ahead_is_scheduled_and_ten_seconds_are_near() {
    let p = plan(&layout(), 1024 * MIB, 9_000_000, 30.0, 256 * MIB).unwrap();
    assert_eq!(p.urgent, (256..265).collect::<Vec<_>>()); assert_eq!(p.near, 3);
}
#[test] fn rewind_shrinks_to_fit_before_the_read_ahead_does() {
    let p = plan(&layout(), 2048 * MIB, 40_000_000, 30.0, 256 * MIB).unwrap();   // 143 MiB ahead
    assert!(!p.low_storage); assert_eq!(p.read_ahead_s.round(), 30.0); assert!(p.rewind_s > 5.0 && p.rewind_s < 30.0);
}
#[test] fn low_storage_only_when_the_read_ahead_is_cut() { /* 80 Mbit/s, 256 MiB: low_storage, read_ahead_s < 30 */ }
#[test] fn a_longer_target_asks_for_more() { /* target 60.0 at 9 Mbit/s: read_ahead_s 60, near still 10 s */ }
#[test] fn urgency_levels() { assert_eq!((urgency_for(3.9), urgency_for(9.9), urgency_for(10.0)), (Starving, Short, Calm)); }
// adapt.rs
#[test] fn the_lead_is_what_the_player_took_beyond_real_time() {
    let t = Instant::now(); let mut l = Lead::new();
    l.delivered(t, 20_000_000); l.delivered(t + Duration::from_secs(5), 10_000_000);       // 30 s of 8 Mbit/s in 5 s
    assert!((l.seconds(t + Duration::from_secs(5), 8_000_000) - 25.0).abs() < 0.01);
}
#[test] fn the_lead_is_never_negative_never_over_thirty_and_restarts_at_a_seek() {}
// pool.rs
#[test] fn a_full_read_ahead_rates_nobody() { /* buffered 30 of 30, one tunnel at 0 for 120 s: no Eject before the 60 s shrink */ }
#[test] fn behind_is_judged_from_the_players_buffer() { /* buffered 2, player 40: no Open after 15 s */ }
```
- [ ] **Step 2:** Run `cargo test -p rvah-tor`. Expected: compile failure.
- [ ] **Step 3:** Implement; update every caller of `plan`, `copies_for` and `Pool::tick`.
- [ ] **Step 4:** Add to `tests/local_swarm.rs`: `a_greedy_reader_does_not_cause_repeats` (read 64 MiB as fast as possible from the local seeder: `wasted_race_bytes` under 2 % of 64 MiB, bytes match).
- [ ] **Step 5:** Run `cargo test`, clippy, fmt. Expected: PASS (all earlier integration tests included).
- [ ] **Step 6:** Commit `core: the whole read-ahead in one scheduler; urgency seen from the player`.

### Task 5: Core: the adaptive read-ahead

**Files:**
- Modify: `rvah-tor/core/src/adapt.rs`, `rvah-tor/core/src/engine.rs`, `rvah-tor/core/src/reader.rs`
- Test: `adapt.rs`; `rvah-tor/core/tests/local_swarm.rs`

**Interfaces:**
- Produces:
```rust
pub struct ReadAhead { /* target, was_full, calm_since */ }
impl ReadAhead { pub fn new() -> Self;                         // 30 s
                 pub fn target_s(&self) -> f32;
                 pub fn observe(&mut self, now: Instant, ahead_s: f32);
                 pub fn reset(&mut self); }                    // at a seek: keeps the target, forgets "was full"
pub struct Consumption { /* 60 one-second buckets */ }
impl Consumption { pub fn new() -> Self;
                   pub fn record(&mut self, now: Instant, bytes: u64, waited: bool);
                   pub fn peak_bps(&self, now: Instant) -> Option<u64>; }   // fastest 10 s span, last 60 s, no waited bucket in it
```
- Behaviour: the engine's rate for sizing is `max(average bitrate, consumption.peak_bps())`; `StreamStatus.bitrate_bps` reports it. `waited` is true when the read had to wait for a piece.

- [ ] **Step 1: Failing tests**
```rust
#[test] fn a_dip_after_full_grows_the_target_by_half_up_to_120() {
    // observe 30 (full), then 9 -> 45; full then dip again -> 67.5; -> 101.25; -> 120
}
#[test] fn a_low_buffer_that_was_never_full_is_not_a_dip() { /* start-up and after reset(): target stays 30 */ }
#[test] fn three_calm_minutes_shrink_it_by_15_percent_not_below_30() {}
#[test] fn the_peak_is_the_fastest_ten_seconds_without_waiting() {
    // 10 s at 5 MB/s unwaited among 50 s at 1 MB/s -> Some(40_000_000); the same span with one waited second is ignored
}
#[test] fn under_ten_seconds_of_reading_there_is_no_peak() {}
```
- [ ] **Step 2:** Run. Expected: compile failure.
- [ ] **Step 3:** Implement and wire into `watch` (observe once a tick) and `refresh_window_locked` (target and rate).
- [ ] **Step 4:** Add to `local_swarm.rs`: `an_unknown_runtime_is_resized_from_what_the_player_reads` (512 MiB file, no runtime, reader paced at 40 Mbit/s for 15 s: `status.bitrate_bps` is between 36 and 44 Mbit/s afterwards).
- [ ] **Step 5:** Run `cargo test`, clippy, fmt. Expected: PASS.
- [ ] **Step 6:** Commit `core: a read-ahead that grows with bursty delivery and follows what the player reads`.

### Task 6: After, through Tor; the Shield if it is free

**Files:**
- Modify: `rvah-tor/docs/measurements/2026-11-high-bitrate.md`, `rvah-tor/docs/validation.md`, `rvah-tor/README.md` (the new CLI flag)

- [ ] **Step 1:** Repeat Task 2's runs with the new build; add section "After" with the same columns and the gates' verdicts (start-up ≥ 80 % under 60 s; own bitrate: no stall over 1 s and waste under 15 % with either reader; 3×: no stall over 1 s).
- [ ] **Step 2:** If a gate fails, find the cause with the engine's debug log on one run, fix under a failing test, and re-measure. Do not tune a number without a measurement that asks for it.
- [ ] **Step 3:** Shield: cross-compile the CLI (`cargo ndk -t armeabi-v7a --platform 30 build --release -p rvah-tor-cli`), and run `measure-start.sh -a` for the larger film at 1× and 3× with `-B 50` only if the device check passes. Record CPU per played megabyte before/after if a "before" binary can also be run; otherwise say it was not measured.
- [ ] **Step 4:** Commit `rvah-tor: high-bitrate results`.

### Task 7: Peers are reached only through Tor: trap peers, the real peers on the wire, names

Added on 2026-11-24 at the owner's word (see the spec's "Fail closed" section). Done before Tasks 4 to 6.

**Files:**
- Modify: `rvah-tor/core/src/peer_book.rs`, `rvah-tor/core/src/engine.rs`
- Create: `rvah-tor/core/tests/peer_trap.rs`
- Modify: `rvah-tor/cli/src/args.rs`, `rvah-tor/cli/src/main.rs`
- Modify: `rvah-tor/scripts/leakcheck.py`, `rvah-tor/scripts/test_leakcheck.py`, `rvah-tor/README.md`, `rvah-tor/docs/validation.md`

**Interfaces:**
- Produces (core):
```rust
impl Engine {
    /// Extra peer addresses for streams prepared from now on, dialled like any a tracker names.
    pub fn set_extra_peers(&self, peers: Vec<SocketAddr>);
    /// Every peer address the transport has been asked to dial, for the audit.
    pub fn dialled_peers(&self) -> Vec<SocketAddr>;
}
```
  Neither is reachable from the app's JSON requests.
- Produces (CLI): `--peer ADDR` (repeatable), `--audit-peers FILE` (written at exit, one address a line, mode 0600), and `"dialled_peers": N` in the final line.
- Produces (auditor): `leakcheck.py IFACE HASH [--play-s 90] [--player-buffer-s 50] [--runtime-s N] [--duration 150]`; functions `Trap(hosts)` with `.addresses()`, `.hits()`, `.self_test()`, `.close()`; `read_peers(path) -> set[(ip, port)]`; `peer_packet_check(capture, peers, allowed) -> int`; `name_lookups(trace) -> int`; `connect` targets are checked against `peers` before the relay check. Output gains `peers_dialled`, `trap_peers`, `trap_hits`, `local_name_lookups`.

- [ ] **Step 1: Failing test** (`core/tests/peer_trap.rs`)
```rust
#[tokio::test] async fn a_trap_peer_is_tried_through_the_transport_and_never_directly() {
    // A local seeder, a trap (TCP listener and UDP socket on one loopback port), and a transport that
    // passes everything to the seeder's loopback transport except the trap, which it records and refuses.
    // engine.set_extra_peers(vec![trap]); prepare; wait Ready; read 4 MiB and compare with the source.
    assert!(asked.contains(&trap));                      // the engine did dial it, through the transport
    assert!(engine.dialled_peers().contains(&trap));
    assert_eq!(trap_tcp.accepted(), 0);
    assert!(trap_udp_received_nothing);
    // The trap works: one direct connection is counted.
}
```
- [ ] **Step 2:** Run `cargo test -p rvah-tor --test peer_trap`. Expected: compile failure.
- [ ] **Step 3:** Implement the two engine methods (`initial_peers` on the torrent; the peer book records every address its connector is asked for).
- [ ] **Step 4: Failing tests** (`cli/src/args.rs`): `--peer 127.0.0.1:5000 --peer [::1]:5001` gives two addresses; a bad address is an error that does not echo it; `--audit-peers f` is read. Then implement, with the file written before clean-up on every exit path.
- [ ] **Step 5: Failing tests** (`scripts/test_leakcheck.py`): a packet to a peer endpoint fails, a packet from one fails, a packet to a peer's host on a relay endpoint passes, a packet to a peer's host on any other port fails; a connect call to a peer fails with a message that says peer; `openat` of `/etc/resolv.conf` or `/etc/hosts` and a connect to the resolver service's socket each count as a name lookup, other files do not; the trap counts one TCP connection and one datagram and its self-test leaves the count at zero; peers that were never dialled make the trap check fail; the peers file reads IPv4 and bracketed IPv6. Then implement.
- [ ] **Step 6:** Run `cargo test`, `python3 scripts/test_leakcheck.py`, clippy, fmt. Expected: PASS.
- [ ] **Step 7:** Run the audit on this machine with a freely licensed film's hash: `scripts/leakcheck.py IFACE HASH --runtime-s N`. Expected: `PASS` with `trap_hits: 0`, `peers_dialled` over 20, `local_name_lookups: 0`. Paste the line (it holds counts only) into `docs/validation.md`.
- [ ] **Step 8:** Commit `rvah-tor: prove peers are reached only through Tor (trap peers, peers on the wire, names)`.
