# rvah-tor debug display and Linux companion: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans (native execution, chosen by the owner's
> standing preference). Steps use checkbox syntax.

**Goal:** show what a Tor stream is doing, in the TV app's player and in a Linux companion that plays through mpv.

**Architecture:** the companion's status gains three fields; the TV app and a new Linux program each turn two
readings of it into the same few lines of text.

**Tech stack:** Rust (rvah-tor workspace, tokio), Kotlin/Compose (TV app), mpv over JSON IPC.

**Specs:** `docs/superpowers/specs/2026-12-05-rvah-tor-debug-display-design.md`,
`docs/superpowers/specs/2026-12-05-rvah-tor-linux-companion-design.md`.

## Global constraints

- Branch `rvah-tor-debug` (from `rvah-tor-peers`, 1f0f3b7). Local commits only.
- No hostnames, IP addresses, keys, personal names, site names or info hashes in committed files.
- No new crate dependencies. Rust builds `--offline`; `RUSTFLAGS=""`, `CARGO_TARGET_DIR=/mnt/vrdata/rvah-tor-target`.
- New status fields are `#[serde(default)]`: an older reader and an older companion both keep working.
- Engine tests: `cargo test -p rvah-tor` (core) and `-p rvah-tor-desktop`; TV app: `:app:testDebugUnitTest`.

## Review focus

1. A companion older than the app (no new fields): the panel must show what it can, not crash or show zeros as facts.
2. A circuit that disappears between two readings, or a counter that goes down (stream prepared again): no negative rate.
3. A player that opens two connections at once, or asks for a range past the end.
4. The status call hanging for seconds while the companion is busy: the panel must not block the player or the UI thread.
5. Text escaping on mpv's screen: a file name with braces or backslashes.

---

### Task 1: the status says more (core)

**Files:** `rvah-tor/core/src/api.rs`, `rvah-tor/core/src/engine.rs`.

**Produces:** in `StreamStatus`: `piece_bytes: Option<u32>`, `received_bytes: u64`,
`circuits: Vec<CircuitStatus>`; `pub struct CircuitStatus { id: u64, peers: u32, connecting: u32,
received_bytes: u64, age_s: u32, first_byte_s: Option<f32> }` (serde, snake_case JSON).

- [ ] Test first: extend `stream_status_json_is_pinned` with the three keys; add `an_older_status_still_reads`
      (JSON without them deserialises to `None`, `0`, empty).
- [ ] Fill them in `Engine::status` for `Phase::Chosen`: piece size from the layout, received bytes from the live
      state's snapshot, circuits from `handle.tunnel_stats()`.
- [ ] `cargo test -p rvah-tor --offline`; commit.

### Task 2: the Linux companion (new crate `rvah-tor/desktop`, package and binary `rvah-tor-desktop`)

**Files:** `rvah-tor/Cargo.toml` (member), `rvah-tor/desktop/Cargo.toml`, `src/main.rs`, `src/magnet.rs`,
`src/http.rs`, `src/panel.rs`, `src/mpv.rs`.

**Interfaces:**
- `magnet::parse(link_or_hash: &str, extra_trackers: &[String]) -> Result<Release, String>` with
  `Release { info_hash: String /* 40 hex */, trackers: Vec<String>, name: Option<String> }`; base32 hashes accepted.
- `http::Range::parse(header: Option<&str>, len: u64) -> Result<Range, Unsatisfiable>`;
  `trait Source: Send + Sync + 'static { fn len(&self) -> u64; async fn read_at(&self, offset: u64, buf: &mut [u8], turn: u64) -> io::Result<usize>; }`
  (a read for an older `turn` fails: a newer connection took over); `http::serve(listener, token, id, source)`.
- `panel::lines(now: &Reading, before: Option<&Reading>, clock: &StartClock) -> Vec<String>` where `Reading` holds a
  `StreamStatus` and the instant it was taken; `panel::ass(lines) -> String` (escaped for mpv).
- `mpv::Player::spawn(program, url, title) -> io::Result<Player>`, `.overlay(text)`, `.wait()`.

- [ ] Tests first, each seen to fail: magnet (hex, base32, trackers kept in order without repeats, no tracker is an
      error, the link is not echoed in errors); range (none, `a-`, `a-b`, suffix `-n`, past the end → 416, garbage →
      whole file); HTTP over a real loopback socket with an in-memory source (200 whole, 206 part with
      `Content-Range`, HEAD, wrong token → 404, second connection takes over); panel (the lines of the spec from two
      readings, a circuit gone, a counter that fell, no previous reading, an old status without the new fields);
      ASS escaping.
- [ ] `play`: start Tor and the engine, prepare, print the stage once a second, when the file is known start the
      server and mpv, then every second read the status, draw the panel (unless `--no-osd`) and print one line; on
      the player's end or Ctrl-C stop the stream, clear the cache, shut down.
- [ ] `cargo test -p rvah-tor-desktop --offline`, clippy as in the README; a smoke run with a freely licensed film
      and `--player` set to mpv without video output; commit.

### Task 3: the panel in the TV app

**Files:** `android/app/src/main/java/com/rvah/tv/DebugPanel.kt` (new), `AppSettings.kt`, `RvahPlayerOwner.kt`,
`RvahTvApp.kt`, `Home.kt` (settings row); tests `DebugPanelTest.kt`, `AppSettingsTest.kt` (or the existing settings test).

**Interfaces:** `internal data class StreamReading(...)` with `companion fun parse(json: String, atMs: Long): StreamReading?`;
`internal fun debugPanel(now: StreamReading?, before: StreamReading?, clock: StartClock, player: PlayerNumbers): List<String>`;
`AppSettings.streamDetails` (default true) with `chooseStreamDetails(on)`; `PlayerUi.debug: List<String>`.

- [ ] Tests first: parse (new fields, old status, error answer → null); the panel's lines as in the spec; rates never
      negative; "no answer" when `now` is null; the setting defaults to on and remembers off.
- [ ] The owner asks the status once a second on `Dispatchers.IO` under `withTimeoutOrNull(COMPANION_ANSWER_MS)`
      while a companion stream is active and the setting is on; the player screen draws the lines top left.
- [ ] `:app:testDebugUnitTest`, `:app:assembleDebug`; commit.

### Task 4: builds and notes

- [ ] Companion native libraries and APK with Task 1; TV APK with Task 3. Linux binary copied to the owner's
      second machine. `rvah-tor/README.md`: the new program and the status fields.
- [ ] Whole-branch review by a fresh reviewer; fix what is Critical or Important with a failing test first.
