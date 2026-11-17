# Veilid speed test (phase 0) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Measure how fast video-sized data can move over Veilid private routes, for one route and for several at once, through a browser-like node behind a `wss://` entry node, and turn the numbers into the quality tiers and switching thresholds of the personal media design.

**Architecture:** Extend `veilid-vc` (its existing reliable transfer: manifest by `app_call`, chunks by `app_message`, repair passes, a published pool of routes) with striping across several routes, a sweep that raises the offered rate step by step, a route-event log, and a browser-like node mode; deploy a `veilid-server` entry node behind nginx with TLS; run the measurements and write a report.

**Tech Stack:** Rust (edition 2024), `veilid-core` 0.5.7, `clap` 4, `tokio`; `veilid-server` and nginx on the website host.

**Spec:** `docs/superpowers/specs/2026-11-17-veilid-personal-media-design.md` (phase 0, transport, entry node).

## Global Constraints

- Code lives in `/home/david/projects/veilid-vc` (public repo). Keep `veilid-core = 0.5.7`; edition 2024.
- Commits in `veilid-vc` use its repo-local identity (the owner's GitHub no-reply address, already configured). Never the owner's personal email. Do not push.
- Public repos never get hostnames, IP addresses, node IDs, route blobs, or DHT record keys: not in code, tests, CSVs, reports, or commit messages. Use `<entry-host>` in text.
- Host builds on this machine: `RUSTFLAGS="-C link-arg=-fuse-ld=mold" cargo …`. Each code task ends with `cargo test`, `cargo clippy --all-targets -- -D warnings`, and `cargo fmt --check` clean.
- Tiers to measure against (from the spec): 1.5, 4 and 8 Mbit/s. The Veilid path is reliable for a tier when, over a 30-second window, delivered throughput is at least 1.25 × the tier's bitrate, no segment misses its deadline, and fewer than 2% of chunks need repair.
- Website host: never restart nginx (`nginx -t` then `systemctl reload nginx`); `/etc/nginx/sites-enabled` mixes symlinks and plain copies, so edit the live file; about 300 MB of memory is free.

## Review Focus

1. A route dies in the middle of a sweep step: the step is recorded with its failovers and the sweep fails over and continues, or stops with a clear message. It never reports throughput for bytes that didn't arrive.
2. A step larger than the receiver's `--max-bytes`: the sweep caps step sizes at `--max-step-bytes` (default 128 MiB, below the receiver's 256 MiB default) and reports a refused manifest instead of hanging.
3. An offered rate the pacer can't reach (very high chunk rates): each step records the rate actually sent (`sent_kbps`), not just the rate asked for.
4. Browser-like mode with an unreachable entry node: attaching gives up after 120 s with a message naming the bootstrap URL, instead of waiting forever.
5. Ctrl-C during a sweep: the CSV keeps every completed step (written and flushed after each step).

---

### Task 1: Stripe chunks across several routes

**Files:**
- Modify: `src/transfer.rs` (`blast`, `send`, `send_one`, `SendConfig`)
- Modify: `src/main.rs` (`Command::Send`: `--stripe`)
- Test: `src/transfer.rs` (tests module)

**Interfaces:**
- Produces: `pub fn route_for(position: usize, routes: usize) -> usize`; `blast(rc, remotes: &[RouteId], xfer, bytes, chunk_size, indices, rate) -> (u64, u64)`; `SendConfig.stripe: usize` (clamped to 1..=8).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn one_route_takes_every_chunk() {
    assert!((0..10).all(|p| route_for(p, 1) == 0));
}

#[test]
fn route_for_spreads_chunks_evenly() {
    let mut count = [0usize; 3];
    for p in 0..300 { count[route_for(p, 3)] += 1; }
    assert_eq!(count, [100, 100, 100]);
}
```

- [ ] **Step 2: Run them to verify they fail** — `cargo test route_for` → fails: `route_for` not found.
- [ ] **Step 3: Implement** `route_for` (round-robin). `blast` takes a slice of routes and sends chunk *k* of the pass to `remotes[route_for(k, remotes.len())]`. `send` passes the first `stripe` live routes from the imported pool (fewer if fewer exist); when one fails, failover replaces only that route. `--stripe <n>` on `send`, default 1 (today's behaviour).
- [ ] **Step 4: Run the tests** — `cargo test` → all pass; clippy and fmt clean.
- [ ] **Step 5: Commit** — `git commit -m "send: stripe chunks across several routes (--stripe)"`

### Task 2: Sweep the offered rate

**Files:**
- Create: `src/sweep.rs`
- Modify: `src/transfer.rs` (extract `send_bytes`; `RecvConfig.discard`)
- Modify: `src/main.rs` (`Command::Sweep`; `Command::Recv --discard`)
- Test: `src/sweep.rs`, `src/transfer.rs`

**Interfaces:**
- Consumes: Task 1's `blast` and `SendConfig.stripe`.
- Produces:
  - `async fn send_bytes(rc: &RoutingContext, remotes: &[RouteId], name: &str, bytes: &[u8], cfg: &SendConfig, xfer: u64, stats: &mut FileStats) -> Result<(), SendError>` (`send_one` reads the file, then calls it).
  - `pub struct SweepConfig { pub start_kbps: u64, pub factor: f64, pub max_kbps: u64, pub step_secs: u64, pub chunk: usize, pub stripe: usize, pub settle_ms: u64, pub rounds: u32, pub max_step_bytes: u64, pub csv: Option<PathBuf>, pub events: Option<PathBuf> }`
  - `pub struct StepResult { pub offered_kbps: u64, pub sent_kbps: f64, pub delivered_kbps: f64, pub bytes: u64, pub elapsed_s: f64, pub first_pass_loss_pct: f64, pub repair_rounds: u32, pub failovers: u32 }`
  - `pub fn steps(start_kbps: u64, factor: f64, max_kbps: u64) -> Vec<u64>`, `pub fn chunk_rate(kbps: u64, chunk: usize) -> u64`, `pub fn step_bytes(kbps: u64, step_secs: u64, max_step_bytes: u64) -> u64`, `pub fn saturated(results: &[StepResult]) -> bool`, `StepResult::csv_header() -> &'static str`, `StepResult::csv_row(&self) -> String`.
  - `pub async fn sweep(api, updates, params, cfg: SweepConfig, source: RouteSource, done) -> Result<(), Box<dyn Error>>`.
  - `RecvConfig.discard: bool`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn steps_grow_geometrically_and_stop_at_max() {
    assert_eq!(steps(256, 1.5, 1000), vec![256, 384, 576, 864]);
}
#[test]
fn hold_is_one_step() { assert_eq!(steps(4000, 1.5, 4000), vec![4000]); }
#[test]
fn chunk_rate_is_chunks_per_second() {
    assert_eq!(chunk_rate(2048, 16384), 16); // 2048 kbit/s = 256,000 B/s, rounded up
    assert_eq!(chunk_rate(1, 16384), 1);     // never zero
}
#[test]
fn step_bytes_caps_at_the_limit() {
    assert_eq!(step_bytes(8000, 20, 128 << 20), 20_000_000);
    assert_eq!(step_bytes(80_000, 20, 128 << 20), 128 << 20);
}
#[test]
fn saturated_needs_two_short_steps_in_a_row() {
    let r = |o, d| StepResult { offered_kbps: o, delivered_kbps: d, ..Default::default() };
    assert!(!saturated(&[r(1000, 700.0)]));
    assert!(!saturated(&[r(1000, 700.0), r(1500, 1400.0)]));
    assert!(saturated(&[r(1000, 700.0), r(1500, 1000.0)])); // both under 80%
}
#[test]
fn csv_row_matches_header() {
    let cols = StepResult::csv_header().split(',').count();
    assert_eq!(StepResult::default().csv_row().split(',').count(), cols);
}
```

plus, in `transfer.rs`: `discard_writes_nothing` (a completed `Incoming` with `discard: true` leaves the output directory empty and still reports its CRC check).

- [ ] **Step 2: Run them to verify they fail** — `cargo test` → fails: `sweep` module and functions missing.
- [ ] **Step 3: Implement.** `steps` multiplies by `factor` and keeps values ≤ `max_kbps` (rounded down). `delivered_kbps` is bytes delivered (repairs included) over the step's wall time; `sent_kbps` is bytes handed to `app_message` over the blast time. `sweep` sends one synthetic buffer per step (`step_bytes` long, deterministic bytes) with `send_bytes` at `chunk_rate`, prints one line per step, appends and flushes the CSV row after each step, and stops when `saturated` or the last step is done. CLI: `sweep --rendezvous <key> [--start-kbps 256] [--factor 1.5] [--max-kbps 40000] [--step-secs 20] [--hold <kbps>] [--chunk 16384] [--stripe 1] [--max-step-bytes 134217728] [--csv <path>] [--events <path>]`; `--hold` sets start and max to the same value. `recv --discard` checks the CRC, prints the report, and writes no file.
- [ ] **Step 4: Run the tests** — `cargo test` → all pass; clippy and fmt clean.
- [ ] **Step 5: Commit** — `git commit -m "sweep: raise the offered rate step by step; recv --discard"`

### Task 3: Log route events

**Files:**
- Create: `src/events.rs`
- Modify: `src/transfer.rs`, `src/sweep.rs` (record events at failover points)
- Test: `src/events.rs`

**Interfaces:**
- Consumes: Task 2's `SweepConfig.events`, `StepResult.failovers`.
- Produces: `pub enum EventKind { RouteFailed, Failover, RecordReread, GaveUp }`, `pub struct TransferEvent { pub at_ms: u64, pub kind: EventKind }`, `pub fn events_csv(events: &[TransferEvent]) -> String` (header `at_ms,kind`), `pub fn mean_secs_between_failures(events: &[TransferEvent], run_secs: f64) -> Option<f64>`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn events_csv_lists_each_event() {
    let e = [TransferEvent { at_ms: 1500, kind: EventKind::RouteFailed },
             TransferEvent { at_ms: 1600, kind: EventKind::Failover }];
    assert_eq!(events_csv(&e), "at_ms,kind\n1500,route_failed\n1600,failover\n");
}
#[test]
fn mean_between_failures_uses_run_length() {
    let f = |ms| TransferEvent { at_ms: ms, kind: EventKind::RouteFailed };
    assert_eq!(mean_secs_between_failures(&[f(100_000), f(400_000)], 600.0), Some(300.0));
    assert_eq!(mean_secs_between_failures(&[], 600.0), None);
}
```

- [ ] **Step 2: Run them to verify they fail** — `cargo test events` → fails.
- [ ] **Step 3: Implement**, and record an event wherever the sender already notices a dead route, fails over, re-reads the rendezvous record, or gives up. `sweep` and `send` write `--events` CSV at the end (sweep: also after each step) and print the mean time between route failures.
- [ ] **Step 4: Run the tests** — all pass; clippy and fmt clean.
- [ ] **Step 5: Commit** — `git commit -m "Log route failures and failovers during transfers"`

### Task 4: Browser-like node mode

**Files:**
- Modify: `src/main.rs` (`config`, global flags)
- Test: `src/main.rs` (tests module)

**Interfaces:**
- Produces: `pub enum NodeMode { Native, BrowserLike { bootstrap: String } }`; `fn parse_bootstrap(url: &str) -> Result<String, String>`; `fn config(namespace: &str, mode: &NodeMode) -> Result<VeilidConfig, Box<dyn Error>>`; global `--browser-like --bootstrap <url>`. Rates are kbit/s = 1000 bit/s throughout.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn browser_like_config_only_connects_out_over_websocket() {
    let c = config("t", &NodeMode::BrowserLike { bootstrap: "wss://<entry-host>/veilid".into() }).unwrap();
    let p = &c.network.protocol;
    assert!(!p.udp.enabled && !p.tcp.connect && !p.tcp.listen);
    assert!(p.ws.connect && !p.ws.listen && p.wss.connect && !p.wss.listen);
    assert_eq!(c.network.routing_table.bootstrap, vec!["wss://<entry-host>/veilid".to_string()]);
}
#[test]
fn native_config_is_unchanged() {
    let n = config("t", &NodeMode::Native).unwrap();
    assert!(n.network.protocol.udp.enabled);
}
#[test]
fn bootstrap_must_be_websocket() {
    assert!(parse_bootstrap("https://example.invalid/").is_err());
    assert!(parse_bootstrap("wss://example.invalid/veilid").is_ok());
}
```

(Field names as in `veilid-core` 0.5.7; adjust the test to the real names, not the other way round.)

- [ ] **Step 2: Run them to verify they fail.**
- [ ] **Step 3: Implement** `NodeMode`, `parse_bootstrap(&str) -> Result<String, String>` (ws:// or wss:// only), the flags, and `config` (browser-like: UDP off, TCP off, WebSocket and secure WebSocket connect on, all listen off, bootstrap replaced). In browser-like mode, attaching gives up after 120 s with a message naming the bootstrap URL (Review Focus 4).
- [ ] **Step 4: Run the tests** — all pass; clippy and fmt clean.
- [ ] **Step 5: Commit** — `git commit -m "Browser-like node mode: WebSocket only, through one bootstrap"`

### Task 5: Entry node on the website host (operations; may run alongside Tasks 1–4)

**Files:** none in public repos. Server: a `veilid-server` config, a systemd unit, and one nginx `location` in the website's existing site file.

- [ ] **Step 1: Record the before state:** status codes of every site on the host, `free -m`, `ss -ltnp`.
- [ ] **Step 2: Install `veilid-server` 0.5.x** (release build or the project's Debian package) as its own system user, with a WebSocket listener on `127.0.0.1` only and its public WebSocket URL set to `wss://<entry-host>/veilid`; systemd unit with `MemoryMax=200M` and restart on failure.
- [ ] **Step 3: Add the nginx location** `/veilid` proxying to the loopback listener with WebSocket upgrade headers and a long read timeout, in the live site file (back it up first); `nginx -t`, then reload.
- [ ] **Step 4: Verify:** the node attaches to the public network (`veilid-server` logs or its CLI); a `veilid-vc --browser-like --bootstrap wss://<entry-host>/veilid listen` run from this machine attaches and prints a route (needs Task 4); every site answers as in step 1; memory headroom stays above 100 MB.
- [ ] **Step 5: Note** the deployed paths and how to undo it, outside the public repos.

### Task 6: Measure and report

**Files:**
- Create: `measurements/<date>/*.csv` and `docs/speed-report.md` in `veilid-vc`
- Modify: `docs/superpowers/specs/2026-11-17-veilid-personal-media-design.md` in `rvah` (a "Phase 0 results" section)

**Interfaces:**
- Consumes: Tasks 1–5 (`sweep`, `--stripe`, `--events`, `recv --discard`, browser-like mode, the entry node).

- [ ] **Step 1: Run the matrix**, each sweep from 256 kbit/s, factor 1.5, to saturation, 20-second steps, chunk 16384 and also 32000 for the best case, receiver `recv --discard --pool 8`. Both ends on this machine in separate namespaces (route hops still cross the internet); the sender stands in for the library node, the receiver for the browser:
  1. native → native, stripe 1;
  2. native → native, stripe 3, 5 and 8;
  3. native → browser-like receiver through the entry node, stripe 1 and the best stripe from 2;
  4. a 30-minute `--hold` at 80% of the best sustained rate from 3, with `--events`.
- [ ] **Step 2: Save the CSVs** (numbers only) under `measurements/<date>/`.
- [ ] **Step 3: Write `docs/speed-report.md`:** method, a table per run (offered, sent, delivered, first-pass loss, repairs, failovers), the saturation point, mean time between route failures, and for each tier (1.5, 4, 8 Mbit/s) whether the Veilid path meets the spec's reliability rule.
- [ ] **Step 4: Add "Phase 0 results" to the rvah design:** measured ceilings, recommended tiers and stripe count, the thresholds kept or changed, and whether browser traffic crosses the entry node.
- [ ] **Step 5: Commit** in each repo (`veilid-vc`: "Speed report: Veilid private routes against video bitrates"; `rvah`: "docs: personal media design: phase 0 results").
