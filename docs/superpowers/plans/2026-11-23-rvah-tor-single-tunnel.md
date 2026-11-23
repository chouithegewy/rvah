# rvah-tor Plan 1A: A Pool of Tunnels, End to End Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A companion Android app, rvah-tor, that takes a bare torrent info hash, fetches one video file through Tor into a capped cache, and serves it through a content provider that a stock player plays on an NVIDIA Shield.

**Architecture:** A standalone Rust workspace `rvah-tor/` holds a vendored, patched `librqbit` (every peer and tracker connection goes through a caller-supplied connector; no UDP code path), a core crate that joins it to `arti-client`, and a thin uniffi layer. A Kotlin app wraps the core in a foreground service and a content provider. Tasks 1–8 built a single tunnel and measured start-up; from Task 9 the plan follows the owner's decision of 2026-11-24: a pool of tunnels from the start, at least four on the window, weak ones ejected and rotated, and only the download continuous playback needs.

**Tech Stack:** Rust 1.92+ (edition 2024), `librqbit` 9.1.0 and `librqbit-tracker-comms` 9.1.0 (vendored), `arti-client` 0.47, `hyper` 1 + `tokio-rustls` 0.26 + `rustls` 0.23 (ring) + `webpki-roots` 1, `uniffi`, Kotlin, Android SDK 30+, cargo-ndk.

**Spec:** `docs/superpowers/specs/2026-11-23-companion-tor-streaming-design.md`. Out of phase 1: all RVAH host changes and the add-on.

## Global Constraints

- All new code lives under `rvah-tor/` in the public `rvah` repo. It is its own Cargo workspace (its own `[workspace]` table); the root workspace (`rust-version = "1.85"`) is not changed.
- The repo is public: no hostnames, IP addresses, keys, personal names, or site names in code, tests, fixtures, logs or commit messages. Test torrents are generated locally; live tests use a freely licensed film's info hash passed on the command line, never committed.
- **Nothing leaves the device except through Tor.** No UDP socket is ever created by the engine. No TCP socket is created except by `arti-client`. No DNS outside Tor. No listening socket, no SOCKS port.
- Engine settings, always: DHT off, uTP off, UPnP off, local peer discovery off, no incoming listener, upload disabled (`disable-upload` feature and option), no persistence, `peer_limit` 60, peer connect timeout 20 s, peer read/write timeout 30 s, tracker request timeout 45 s.
- Cache: default budget `min(256 MiB, 20% of free storage)`; below it the cache shrinks with the warning text `Low storage: playing with a small cache; expect more buffering and slower seeking`; below 32 MiB the companion refuses. **Only what continuous playback needs is fetched:** read-ahead 30 s of playback (at least 8 MiB), nothing further ahead; about 30 s already played is kept for rewinding while there is room; head and tail of the file pinned. Shrink order: rewind (to none), then read-ahead (to 10 s). Bitrate: file size ÷ runtime, else measured from reads, else 8 Mbit/s.
- Tunnels (from Task 11): a tunnel is one peer id and one Tor isolation group. A pool opens at once: 8 tunnels on devices with four cores or fewer, 16 elsewhere (a power-of-two setting: 8, 16, 32…). At least 4 tunnels work on the window at all times. Rating is relative: bytes delivered over the last 10 s against the other tunnels; no absolute speed threshold.
- Ejection and rotation: at start-up (first buffer ready, or 15 s) every tunnel that delivered nothing is ejected; afterwards a tunnel under a quarter of the median of the others for 30 s is ejected; never more than a quarter in one step (start-up excepted), never the best; a slot is refilled with a fresh tunnel at most once per 20 s; rotation stops if replacements do no better. Read-ahead full for 60 s: shrink toward 4, weakest first. Behind for 15 s (read-ahead under half, or arrival under 1.5× bitrate): double, up to the maximum; undo a doubling that adds under 10%.
- Everything silent for 15 s: every tunnel is replaced; again after 15, 30, 60 s more; then the stream is `dead` (Task 7's ladder, applied to the whole pool).
- The next pieces (covering the next 10 s of playback): their 16 KiB blocks are dealt across peers on at least 4 different tunnels; a block asked for and not arrived within 5 s may be asked again on another tunnel; copies of one block in flight: 1 when 10 s or more is buffered, 2 under 10 s, 3 under 4 s; first arrival wins, the rest are cancelled and counted as wasted bytes.
- Peers: 6 per tunnel, 64 in total (replaces `peer_limit` 60 from Task 11 on).
- First buffer: `ready` when 10 s of playback from the start is on disk.
- Names: app label "RVAH Tor", package `com.rvah.tor`, crate `rvah-tor`, provider authority `com.rvah.tor.stream`, permission `com.rvah.tor.permission.STREAM` (protection level `signature`).
- Android: `armeabi-v7a` and `arm64-v8a`; min SDK 30.
- Host builds on this machine: `RUSTFLAGS="-C link-arg=-fuse-ld=mold" cargo …` inside `rvah-tor/`. Each Rust task ends with `cargo test`, `cargo clippy --all-targets -- -D warnings` (vendored crates excluded with `--workspace --exclude librqbit --exclude librqbit-tracker-comms`), and `cargo fmt --check` for the non-vendored crates.
- Vendored code: Task 1 commits it pristine. Every later change to it is a separate commit whose message starts `engine:`, so the fork stays reviewable as a patch series.
- Devices: the Shield's adb serial is passed in `ANDROID_SERIAL` and never written in the repo. Never send input to the TV or launch anything on it except the companion's own activities, and only in Task 20.
- Peer limit: the spec asks for 30 live peers and 60 attempts in flight. The engine has one limit covering both, so Tasks 1–10 use `peer_limit` 60; Task 11 adds per-tunnel caps.

## Review Focus

1. A torrent whose only trackers are `udp://`: the stream starts through the built-in HTTP trackers or ends `dead`; no UDP packet is sent. (Task 5, Task 17)
2. The player seeks back to a part that was deleted: the pieces are fetched again and the bytes are correct, never zeros. (Task 14)
3. Free storage drops while playing (another app fills the disk): the cache shrinks, the stream keeps going or stops with a clear status; the engine never writes past the budget. (Task 13, Task 14)
4. Tor cannot bootstrap (no network): `prepare` answers `tor_down` within seconds; no direct connection is tried. (Task 6, Task 17)
5. The info hash has peers but none sends metadata: the stream ends `dead` with reason `no_metadata` after the retry rule; it does not hang. (Task 6, Task 7, Task 15)

---

### Task 1: Workspace and pristine vendored engine

**Files:**
- Create: `rvah-tor/Cargo.toml` (workspace: members `core`, `cli`, `ffi`; `[patch.crates-io]` for the two vendored crates; `rust-version = "1.92"`, edition 2024)
- Create: `rvah-tor/vendor/librqbit/` (copy of crate `librqbit` 9.1.0 **without** `webui/`), `rvah-tor/vendor/librqbit-tracker-comms/` (9.1.0)
- Create: `rvah-tor/vendor/UPSTREAM.md` (crate names, versions, crates.io checksums from `Cargo.lock`, licence Apache-2.0, "pristine at commit <this one>")
- Create: `rvah-tor/core/Cargo.toml`, `rvah-tor/core/src/lib.rs` (empty `pub fn version() -> &'static str`), `rvah-tor/cli/`, `rvah-tor/ffi/` (stubs)
- Create: `rvah-tor/README.md` (what it is, how to build, the fail-closed rule)

**Interfaces:**
- Produces: crate `rvah-tor` depending on `librqbit = { version = "9.1.0", default-features = false, features = ["rust-tls", "disable-upload"] }` and `arti-client = { version = "0.47", default-features = false, features = ["tokio", "rustls", "compression", "static-sqlite"] }`, `rustls = { version = "0.23", default-features = false, features = ["ring", "std"] }`.

- [ ] **Step 1:** Copy the two crates from the local cargo registry (`~/.cargo/registry/src/*/librqbit-9.1.0`, `…/librqbit-tracker-comms-9.1.0`), delete `webui/`, and check `diff -r` against the registry copy shows only the removed directory.
- [ ] **Step 2:** Write the workspace and stub crates. `core/src/lib.rs` test: `assert!(!rvah_tor::version().is_empty())`.
- [ ] **Step 3:** Run `cargo test` in `rvah-tor/`. Expected: builds both vendored crates, 1 test passes.
- [ ] **Step 4:** Run `cargo ndk -t armeabi-v7a -t arm64-v8a build -p rvah-tor` (NDK path in `ANDROID_NDK_HOME`). Expected: both targets build. If `aws-lc-sys` fails for a target, record the error in the task report and stop; do not swap crypto crates in this task.
- [ ] **Step 5:** Commit: `rvah-tor: workspace and pristine vendored librqbit 9.1.0`.

### Task 2: Engine: every peer connection through a supplied connector

**Files:**
- Modify: `rvah-tor/vendor/librqbit/src/stream_connect.rs` (`ConnectionOptions`, `StreamConnectorArgs`, `StreamConnector::new`, `StreamConnector::connect` at about line 212)
- Modify: `rvah-tor/vendor/librqbit/src/session.rs` (where `StreamConnector` is built, about lines 734–744)
- Modify: `rvah-tor/vendor/librqbit/src/lib.rs` (re-export)
- Test: `rvah-tor/vendor/librqbit/src/stream_connect.rs` (tests module)

**Interfaces:**
- Produces:
```rust
pub trait PeerConnector: Send + Sync + 'static {
    fn connect(&self, addr: std::net::SocketAddr)
        -> futures::future::BoxFuture<'static, std::io::Result<BoxPeerStream>>;
}
pub type BoxPeerStream = Box<dyn PeerStream>;
pub trait PeerStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> PeerStream for T {}
// ConnectionOptions gains:
pub custom_connector: Option<std::sync::Arc<dyn PeerConnector>>,
```
- Behaviour: when `custom_connector` is `Some`, `connect()` uses it and returns `ConnectionKind::Socks`; the TCP, uTP and SOCKS branches are unreachable (an unconditional `bail!` follows the custom branch when it is set). `StreamConnector::new` accepts "custom only" (no TCP, no uTP, no proxy).

- [ ] **Step 1: Failing tests**
```rust
#[tokio::test] async fn custom_connector_is_used_for_every_connect() {
    // connector counts calls and returns one end of tokio::io::duplex
    let (c, calls) = counting_duplex_connector();
    let sc = connector_with(ConnectionOptions { custom_connector: Some(c), enable_tcp: false, ..Default::default() });
    let _ = sc.connect("203.0.113.7:6881".parse().unwrap()).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
#[tokio::test] async fn custom_connector_error_is_not_retried_over_tcp() {
    let sc = connector_with(ConnectionOptions { custom_connector: Some(failing_connector()), enable_tcp: true, ..Default::default() });
    let err = sc.connect("127.0.0.1:1".parse().unwrap()).await.unwrap_err();
    assert!(format!("{err:#}").contains("custom connector"));   // not a TCP "connection refused"
}
```
- [ ] **Step 2:** Run `cargo test -p librqbit stream_connect`. Expected: compile failure (`custom_connector` unknown).
- [ ] **Step 3:** Implement as above; adapt the stream with `tokio::io::split` and `.into_vectored_compat()` (`vectored_traits.rs`).
- [ ] **Step 4:** Run the tests. Expected: PASS; `cargo test -p librqbit` still green.
- [ ] **Step 5:** Commit: `engine: peer connections through a caller-supplied connector`.

### Task 3: Engine: no UDP, tracker requests through a hook

**Files:**
- Modify: `rvah-tor/vendor/librqbit-tracker-comms/src/tracker_comms.rs` (scheme filter about lines 152–163; `SupportedTracker::Udp` path; the HTTP request about lines 263–317; `TrackerComms::start` signature)
- Delete: `rvah-tor/vendor/librqbit-tracker-comms/src/tracker_comms_udp.rs` and its `mod` line
- Modify: `rvah-tor/vendor/librqbit/src/session.rs` (remove the `UdpTrackerClient` field, its construction about line 768, and the argument about line 1593; replace the `reqwest::Client` passed to trackers with the hook; add the `SessionOptions` field)
- Modify: `rvah-tor/vendor/librqbit/src/dht_utils.rs` (the hard-coded 128 parallel metadata attempts, about line 42, takes the session's `peer_limit`)
- Test: tracker-comms tests module; `rvah-tor/vendor/librqbit/src/session.rs` tests

**Interfaces:**
- Produces:
```rust
// librqbit_tracker_comms
pub type TrackerFetch = std::sync::Arc<
    dyn Fn(url::Url) -> futures::future::BoxFuture<'static, anyhow::Result<bytes::Bytes>> + Send + Sync>;
// TrackerComms::start(info_hash, peer_id, trackers, stats, force_interval, announce_port, fetch: TrackerFetch)
// librqbit::SessionOptions gains:
pub tracker_fetch: Option<TrackerFetch>,   // None => trackers are not used at all
```
- Behaviour: a `udp://` URL is ignored (logged once at debug). With `tracker_fetch: None` no tracker request is made and `reqwest` is never called for trackers. `AddTorrent::Url("http…")` (fetching a `.torrent` over HTTP) returns an error "not supported" in this fork.

- [ ] **Step 1: Failing tests**
```rust
#[tokio::test] async fn udp_trackers_are_ignored() {
    let (fetch, seen) = recording_fetch(bencoded_peers(&["198.51.100.4:51413"]));
    let rx = TrackerComms::start(ih(), pid(), urls(&["udp://t.example:1337/announce", "http://t.example:1337/announce"]), stats(), None, 0, fetch).unwrap();
    let first = rx.take(1).collect::<Vec<_>>().await;
    assert_eq!(first, vec!["198.51.100.4:51413".parse().unwrap()]);
    assert!(seen.lock().unwrap().iter().all(|u: &Url| u.scheme() == "http"));
}
#[tokio::test] async fn only_udp_trackers_means_no_trackers() {
    assert!(TrackerComms::start(ih(), pid(), urls(&["udp://t.example:1337"]), stats(), None, 0, noop_fetch()).is_none());
}
#[test] fn the_crate_has_no_udp_socket_code() {
    let src = include_str!("tracker_comms.rs");
    assert!(!src.contains("UdpSocket") && !src.contains("lookup_host"));
}
```
- [ ] **Step 2:** Run `cargo test -p librqbit-tracker-comms`. Expected: compile failure.
- [ ] **Step 3:** Implement. Keep the announce query-string building and bencode parsing; only the transport changes.
- [ ] **Step 4:** Add in `session.rs` tests: a session built with `tracker_fetch: None`, `dht: None`, `listen: None`, `disable_local_service_discovery: true`, a failing `custom_connector` has **zero socket file descriptors**: count entries of `/proc/self/fd` whose link target starts with `socket:` before and after `Session::new_with_opts`; assert equal. (Linux only: `#[cfg(target_os = "linux")]`.)
- [ ] **Step 5:** Run `cargo test -p librqbit -p librqbit-tracker-comms`. Expected: PASS.
- [ ] **Step 6:** Commit: `engine: remove UDP trackers; tracker requests through a caller-supplied fetch`.

### Task 4: Core: Tor client, connector and HTTP over Tor

**Files:**
- Create: `rvah-tor/core/src/tor.rs`, `rvah-tor/core/src/tor_http.rs`
- Modify: `rvah-tor/core/src/lib.rs`
- Test: in both files; `rvah-tor/core/tests/tor_live.rs` (all `#[ignore]`)

**Interfaces:**
- Produces:
```rust
pub struct Tor { /* Arc<TorClient<PreferredRuntime>> */ }
pub struct TorStatus { pub ready: bool, pub progress: u8 /*0..=100*/, pub blocked: Option<String> }
#[derive(Clone)] pub struct Group(/* IsolationToken */);
impl Tor {
    pub async fn start(state_dir: &Path, cache_dir: &Path) -> anyhow::Result<Arc<Tor>>; // returns before bootstrap completes
    pub fn status(&self) -> TorStatus;
    pub fn new_group(&self) -> Group;
    pub async fn connect_addr(&self, addr: SocketAddr, group: &Group) -> io::Result<arti_client::DataStream>;
    pub async fn connect_host(&self, host: &str, port: u16, group: &Group) -> io::Result<arti_client::DataStream>;
}
/// One peer connector per torrent; `swap_group` gives later connections a fresh isolation group.
pub struct TorConnector { /* Arc<Tor>, ArcSwap<Group> */ }
impl TorConnector { pub fn new(tor: Arc<Tor>) -> Arc<Self>; pub fn swap_group(&self); pub fn group(&self) -> Group; }
impl librqbit::PeerConnector for TorConnector { /* connect_addr */ }
pub struct HttpTarget { pub host: String, pub port: u16, pub tls: bool, pub path_and_query: String }
pub fn http_target(url: &url::Url) -> anyhow::Result<HttpTarget>;
pub async fn tor_http_get(tor: &Tor, url: &url::Url, group: &Group, timeout: Duration) -> anyhow::Result<bytes::Bytes>;
```
- Behaviour: `Tor::start` installs the rustls ring provider once (`rustls::crypto::ring::default_provider().install_default()`, ignoring "already installed"), builds `TorClientConfigBuilder::from_directories`, creates the client unbootstrapped and spawns `bootstrap()`. Addresses go through `TorAddr::dangerously_from`; host names go to the exit as names. `tor_http_get` uses `hyper::client::conn::http1` over the stream (`tokio-rustls` with `webpki-roots` when `tls`), follows no redirects, caps the body at 1 MiB, and fails on a status other than 200.

- [ ] **Step 1: Failing tests**
```rust
#[test] fn http_target_parses_plain_and_tls() {
    let t = http_target(&"http://t.example:1337/announce?x=1".parse().unwrap()).unwrap();
    assert_eq!((t.host.as_str(), t.port, t.tls, t.path_and_query.as_str()), ("t.example", 1337, false, "/announce?x=1"));
    let t = http_target(&"https://t.example/announce".parse().unwrap()).unwrap();
    assert_eq!((t.port, t.tls), (443, true));
    assert!(http_target(&"udp://t.example:1".parse().unwrap()).is_err());
}
#[tokio::test] async fn tor_status_starts_not_ready() {
    let d = tempfile::tempdir().unwrap();
    let tor = Tor::start(&d.path().join("s"), &d.path().join("c")).await.unwrap();
    assert!(tor.status().progress <= 100);          // must not block on bootstrap
}
#[tokio::test] #[ignore = "needs the network"] async fn live_get_through_tor_reports_tor() {
    // GET https://check.torproject.org/api/ip, assert body contains "\"IsTor\":true"
}
```
- [ ] **Step 2:** Run `cargo test -p rvah-tor tor`. Expected: compile failure.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p rvah-tor` then `cargo test -p rvah-tor -- --ignored live_get_through_tor_reports_tor`. Expected: PASS (the live test within 90 s).
- [ ] **Step 5:** Commit: `core: Tor client, peer connector and HTTP over Tor`.

### Task 5: Core: tracker rules and the magnet

**Files:**
- Create: `rvah-tor/core/src/trackers.rs`, `rvah-tor/core/data/trackers.txt` (one `http(s)://…/announce` per line; start with the open HTTP trackers the test found reachable through Tor; names of public trackers are fine)
- Test: in `trackers.rs`

**Interfaces:**
- Produces:
```rust
pub fn builtin_trackers() -> Vec<url::Url>;                      // from data/trackers.txt, include_str!
pub fn plan_trackers(from_release: &[String], builtin: &[url::Url]) -> Vec<url::Url>;
pub fn magnet(info_hash: &str, trackers: &[url::Url]) -> anyhow::Result<String>;  // "magnet:?xt=urn:btih:<40 hex>&tr=…"
```
- Rules for `plan_trackers`: drop anything that is not `http`, `https` or `udp`; an `http(s)` tracker is kept as is; a `udp://host:port/…` tracker is replaced by `http://host:port/announce`, `https://host/announce`, `http://host:80/announce`; then the built-in list is appended; duplicates removed, order kept; at most 20 in total.

- [ ] **Step 1: Failing tests**
```rust
#[test] fn udp_becomes_http_candidates_and_is_never_kept() {
    let out = plan_trackers(&["udp://t.example:1337/announce".into()], &[]);
    assert_eq!(out.iter().map(|u| u.as_str()).collect::<Vec<_>>(),
        ["http://t.example:1337/announce", "https://t.example/announce", "http://t.example/announce"]);
    assert!(out.iter().all(|u| u.scheme() != "udp"));
}
#[test] fn builtin_is_appended_without_duplicates_and_capped_at_20() { /* 30 inputs -> 20, builtin present once */ }
#[test] fn junk_and_other_schemes_are_dropped() { assert!(plan_trackers(&["wss://x".into(), "not a url".into()], &[]).is_empty()); }
#[test] fn magnet_rejects_a_bad_hash() { assert!(magnet("xyz", &[]).is_err()); }
#[test] fn builtin_list_is_all_http_or_https() { assert!(builtin_trackers().iter().all(|u| matches!(u.scheme(), "http" | "https")) && !builtin_trackers().is_empty()); }
```
- [ ] **Step 2:** Run. Expected: FAIL (not defined).
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run. Expected: PASS.
- [ ] **Step 5:** Commit: `core: tracker rules (no UDP) and magnet building`.

### Task 6: Core: engine session, prepare and status

**Files:**
- Create: `rvah-tor/core/src/engine.rs`, `rvah-tor/core/src/api.rs`, `rvah-tor/core/src/pick.rs`
- Test: in each; `rvah-tor/core/tests/support/mod.rs` (local seeder), `rvah-tor/core/tests/local_swarm.rs`

**Interfaces:**
- Consumes: Task 2 `PeerConnector`, Task 3 `TrackerFetch`, Task 4 `Tor`/`TorConnector`/`tor_http_get`, Task 5 `plan_trackers`/`magnet`.
- Produces (`api.rs`, all `serde` with snake_case JSON):
```rust
pub struct PrepareRequest { pub info_hash: String, pub name: String, pub season: Option<u32>, pub episode: Option<u32>,
                            pub runtime_s: Option<u32>, pub trackers: Vec<String> }
pub struct StreamId(pub String);                       // 16 lowercase hex
pub enum PrepareError { TorDown, LowStorage, BadRequest(String) }   // JSON: {"error":{"code":"tor_down"|"low_storage"|"bad_request","message":…}}
pub enum State { Starting, Ready, Dead }
pub enum Stage { Tor, Peers, Metadata, Buffering }
pub enum DeadReason { NoPeers, NoMetadata, NoVideo, Stalled }
pub struct StreamStatus { pub stream_id: String, pub state: State, pub stage: Option<Stage>, pub tor_progress: u8,
    pub peers_found: u32, pub peers_live: u32, pub buffered_s: f32, pub needed_s: f32 /* 10.0 */,
    pub file_name: Option<String>, pub file_bytes: Option<u64>, pub bitrate_bps: Option<u64>,
    pub cache_bytes: u64, pub cache_cap_bytes: u64, pub low_storage: bool, pub warning: Option<String>,
    pub tunnels: u32 /* 1 */, pub swaps: u32, pub wasted_bytes: u64 /* 0 */, pub dead_reason: Option<DeadReason> }
```
- Produces (`engine.rs`):
```rust
/// How the engine reaches the outside; tests supply a loopback implementation.
pub trait Transport: Send + Sync + 'static {
    fn connector(&self) -> Arc<dyn librqbit::PeerConnector>;
    fn tracker_fetch(&self) -> librqbit_tracker_comms::TrackerFetch;
    fn swap_group(&self);                 // fresh isolation group for later connections
    fn ready(&self) -> (bool, u8);        // (ready for traffic, progress)
}
pub struct Engine;
impl Engine {
    pub async fn new(transport: Arc<dyn Transport>, cache_dir: PathBuf, budget: Option<u64>) -> anyhow::Result<Arc<Engine>>;
    pub fn prepare(self: &Arc<Self>, req: PrepareRequest) -> Result<StreamId, PrepareError>;   // returns at once
    pub fn status(&self, id: &StreamId) -> Option<StreamStatus>;
    pub fn stop(&self, id: &StreamId);
}
```
- Produces (`pick.rs`): `pub fn pick_file(files: &[(String, u64)], season: Option<u32>, episode: Option<u32>) -> Option<usize>`: video extensions `mkv mp4 m4v avi mov webm ts`; with season and episode, the first video whose name matches `S01E02`, `1x02` or `s01.e02` (any case, zero-padded or not); otherwise the largest video; `None` when there is no video.
- Behaviour: `Engine::new` builds one `librqbit::Session` with the Global Constraints settings and `client_name_and_version` set to a common client string. `prepare` validates the hash, checks `transport.ready()` (`TorDown` if not ready and progress is 0 after 5 s; otherwise it proceeds and the status shows stage `Tor`), then spawns the work: `add_torrent(AddTorrent::from_url(magnet), only_files = [], paused = false)` → metadata → `pick_file` → select that file → status `Buffering` → `Ready`. A second `prepare` for the same info hash returns the same `StreamId`.
- The local seeder in `tests/support`: a second `librqbit::Session` with `listen` on `127.0.0.1` seeding a generated 64 MiB file (`librqbit::create_torrent`), and a `LoopbackTransport` whose connector opens plain TCP to `127.0.0.1` only and whose tracker fetch answers a bencoded compact peer list with the seeder's address. No Tor, no internet.

- [ ] **Step 1: Failing tests** (`pick.rs`)
```rust
#[test] fn picks_the_episode() {
    let f = [("Show.S01E01.mkv".to_string(), 900u64), ("Show.S01E02.mkv".into(), 800), ("sample.mkv".into(), 5)];
    assert_eq!(pick_file(&f, Some(1), Some(2)), Some(1));
}
#[test] fn picks_the_largest_video_without_an_episode() { /* [("a.srt",9999),("film.mp4",700),("extra.mkv",50)] -> Some(1) */ }
#[test] fn no_video_is_none() { assert_eq!(pick_file(&[("readme.txt".into(), 10)], None, None), None); }
```
- [ ] **Step 2: Failing tests** (`tests/local_swarm.rs`)
```rust
#[tokio::test] async fn bare_hash_becomes_ready_from_a_local_seeder() {
    let swarm = support::Swarm::new(64 << 20).await;                    // seeder + LoopbackTransport
    let engine = Engine::new(swarm.transport(), swarm.tmp("cache"), Some(256 << 20)).await.unwrap();
    let id = engine.prepare(swarm.request()).unwrap();                  // info hash only, trackers = [swarm tracker url]
    let st = support::wait_for(&engine, &id, |s| s.state != State::Starting, Duration::from_secs(30)).await;
    assert_eq!(st.state, State::Ready);
    assert_eq!(st.file_bytes, Some(64 << 20));
    assert!(st.buffered_s >= 10.0);
}
#[tokio::test] async fn a_torrent_with_no_video_is_dead_no_video() { /* seed a .txt-only torrent; dead_reason == Some(DeadReason::NoVideo) */ }
#[tokio::test] async fn same_hash_twice_is_one_stream() { /* prepare twice -> equal ids */ }
#[tokio::test] async fn bad_hash_is_bad_request() { /* PrepareError::BadRequest */ }
#[tokio::test] async fn tor_not_ready_is_tor_down_within_6_seconds() {
    // a Transport whose ready() stays (false, 0): prepare returns Err(PrepareError::TorDown) in under 6 s,
    // and its connector and tracker fetch were never called
}
```
- [ ] **Step 3:** Run `cargo test -p rvah-tor`. Expected: FAIL (not defined).
- [ ] **Step 4:** Implement `pick.rs`, `api.rs`, `engine.rs`, the test support. `buffered_s` is contiguous verified bytes from the file's start ÷ bitrate (Global Constraints order for the bitrate).
- [ ] **Step 5:** Run `cargo test -p rvah-tor`. Expected: PASS.
- [ ] **Step 6:** Commit: `core: engine session, prepare and status from a bare info hash`.

### Task 7: Core: the single-tunnel retry rule

**Files:**
- Create: `rvah-tor/core/src/retry.rs`
- Modify: `rvah-tor/core/src/engine.rs` (drive it once a second per stream)
- Test: `retry.rs`; `rvah-tor/core/tests/local_swarm.rs`

**Interfaces:**
- Produces:
```rust
pub struct Retry { /* private */ }
pub enum Action { None, SwapGroup, Dead }
impl Retry {
    pub fn new() -> Self;
    /// Called once a second. `bytes_total`: verified bytes so far. `buffered_s`: playable seconds ahead of the reader
    /// (None before the first read). `playing`: a reader is open.
    pub fn tick(&mut self, now: Instant, bytes_total: u64, buffered_s: Option<f32>, playing: bool) -> Action;
    pub fn swaps(&self) -> u32;
}
```
- Rules: before playback, no new bytes for 15 s → `SwapGroup` (first), then wait 15 s, 30 s, 60 s of no new bytes before the 2nd, 3rd swap and `Dead` (so `Dead` comes 15+15+30+60 s after the last byte at the earliest); any new bytes reset the ladder. While `playing` with `buffered_s < 10`: no new bytes for 7 s → `SwapGroup` at once (counts toward the same 3). On `SwapGroup` the engine calls `transport.swap_group()` and drops the torrent's live peers so they reconnect on the new group. `Dead` sets `dead_reason`: `NoPeers` if no peer was ever live, `NoMetadata` if peers but no metadata, else `Stalled`.

- [ ] **Step 1: Failing tests** (fake clock: pass `Instant`s)
```rust
#[test] fn swaps_after_15s_of_nothing_then_15_30_60_then_dead() {
    let (mut r, t0) = (Retry::new(), Instant::now());
    let at = |s| t0 + Duration::from_secs(s);
    assert!(matches!(r.tick(at(14), 0, None, false), Action::None));
    assert!(matches!(r.tick(at(15), 0, None, false), Action::SwapGroup));
    assert!(matches!(r.tick(at(30), 0, None, false), Action::SwapGroup));
    assert!(matches!(r.tick(at(60), 0, None, false), Action::SwapGroup));
    assert!(matches!(r.tick(at(119), 0, None, false), Action::None));
    assert!(matches!(r.tick(at(120), 0, None, false), Action::Dead));
    assert_eq!(r.swaps(), 3);
}
#[test] fn new_bytes_reset_the_ladder() { /* swap at 15; bytes at 20; no swap until 35 */ }
#[test] fn playing_with_a_short_buffer_swaps_after_7s() { /* bytes stop at t; buffered 4.0, playing -> SwapGroup at t+7 */ }
#[test] fn playing_with_a_full_buffer_does_not_swap_at_7s() { /* buffered 40.0 -> None at t+7, SwapGroup at t+15 */ }
```
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement `Retry`; wire into the engine.
- [ ] **Step 4:** Add to `local_swarm.rs`: a swarm whose seeder accepts connections but never answers → status reaches `Dead` with `NoMetadata` and `swaps == 3` (test uses a shortened ladder through a `#[cfg(test)]`-only constructor `Retry::with_scale(0.02)`); a swarm with no peers → `Dead`, `NoPeers`.
- [ ] **Step 5:** Run `cargo test -p rvah-tor`. Expected: PASS.
- [ ] **Step 6:** Commit: `core: replace a dead tunnel, give up after three`.

### Task 8: CLI and the bare-info-hash start-up measurement

**Files:**
- Create: `rvah-tor/core/src/transport_tor.rs` (`TorTransport` implementing `Transport` with `Tor`, `TorConnector`, `tor_http_get`)
- Create: `rvah-tor/cli/src/main.rs` (binary `rvah-tor-cli`)
- Create: `rvah-tor/scripts/measure-start.sh`, `rvah-tor/docs/measurements/2026-11-start.md`

**Interfaces:**
- Consumes: Task 6 `Engine`, Task 4 `Tor`.
- Produces: `rvah-tor-cli start --state DIR --cache DIR --info-hash HEX [--tracker URL]… [--runtime-s N] [--timeout-s 180]` printing one JSON line per second (`StreamStatus` plus `t_s`) and a final line `{"result":"ready"|"dead"|"timeout","t_tor_ready_s":…,"t_first_peer_s":…,"t_metadata_s":…,"t_ready_s":…}`.

- [ ] **Step 1:** Implement `TorTransport` and the CLI (`clap`). Unit test: argument parsing rejects a non-hex hash.
- [ ] **Step 2:** Run on this machine for five freely licensed films' info hashes (two Blender open films, three public-domain films), three runs each, hashes on the command line only: `scripts/measure-start.sh HASH…`. Expected: a table of `t_tor_ready_s`, `t_first_peer_s`, `t_metadata_s`, `t_ready_s`.
- [ ] **Step 3:** Cross-compile the CLI for `armv7-linux-androideabi`, push to the Shield's `/data/local/tmp/rvah-tor-cli/`, run the same five from `adb shell` (`umask 077`), three runs each, with the TV asleep or idle. Delete the folder afterwards.
- [ ] **Step 4:** Write `docs/measurements/2026-11-start.md`: both tables, medians, the share of runs under 60 s, and one paragraph: is the spec's 60 s start limit realistic from a bare info hash; if under 80% of runs on healthy swarms make it, say what dominated (Tor bootstrap, first peer, metadata) and stop for the owner's decision before Task 9.
- [ ] **Step 5:** Commit: `rvah-tor: CLI and start-up from a bare info hash, measured`.

### Task 9: Engine: a piece window the caller sets

**Files:**
- Modify: `rvah-tor/vendor/librqbit/src/chunk_tracker.rs` (`update_only_files` about lines 328–372), `piece_tracker.rs` (`acquire_piece` about lines 123–165), `torrent_state/live/mod.rs` (`update_only_files` about line 812; the "finished" disconnect about lines 880–905), `torrent_state/mod.rs` (public method), `torrent_state/streaming.rs` (`PER_STREAM_BUF_DEFAULT`, line 29)
- Test: `chunk_tracker.rs`, `piece_tracker.rs` tests modules

**Interfaces:**
- Produces:
```rust
impl ManagedTorrent {
    /// Pieces the engine may fetch, as half-open piece-index ranges within the selected file. Replaces the previous window.
    pub fn set_piece_window(&self, ranges: &[std::ops::Range<u32>]) -> anyhow::Result<()>;
}
// AddTorrentOptions gains:
pub stream_read_ahead_bytes: Option<u64>,   // None => the old 32 MiB; Some(0) => the stream adds no priority of its own
pub keep_peers_when_window_complete: bool,  // true => do not disconnect seeders when every windowed piece is held
```
- Behaviour: pieces outside the window are never requested, including by the stream-priority path; a piece in flight that falls outside a new window is cancelled and its partial data dropped; pieces already held stay held.

- [ ] **Step 1: Failing tests**
```rust
#[test] fn pieces_outside_the_window_are_not_queued() {
    let mut ct = tracker_with_pieces(100);                    // nothing held, one file
    ct.set_window(&[10..20, 90..100]);
    assert_eq!(ct.iter_queued_pieces().map(|p| p.get()).collect::<Vec<_>>(), (10..20).chain(90..100).collect::<Vec<_>>());
}
#[test] fn moving_the_window_requeues_only_missing_pieces() { /* hold 12; window 10..15 -> queued 10,11,13,14 */ }
#[test] fn stream_priority_cannot_reach_outside_the_window() { /* acquire with a stream at piece 50 and window 0..10 never returns >= 10 */ }
#[test] fn inflight_piece_outside_a_new_window_is_released() { /* acquire 5; set_window 20..30; inflight is empty */ }
```
- [ ] **Step 2:** Run `cargo test -p librqbit chunk_tracker piece_tracker`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p librqbit`. Expected: PASS.
- [ ] **Step 5:** Commit: `engine: a caller-set piece window`.

### Task 10: Engine: forgetting a piece

**Files:**
- Modify: `rvah-tor/vendor/librqbit/src/chunk_tracker.rs` (next to `mark_piece_broken_if_not_have`, about line 255), `torrent_state/live/mod.rs` (stats `have_bytes`), `torrent_state/mod.rs` (public method), `storage/mod.rs` (`TorrentStorage` gains a defaulted method)
- Test: `chunk_tracker.rs` tests; `rvah-tor/vendor/librqbit/src/tests/` (one e2e)

**Interfaces:**
- Produces:
```rust
impl ManagedTorrent {
    /// Drop verified pieces: their "have" bits are cleared, their data is released by the storage,
    /// and they are fetched again if a later window includes them. Pieces being read by an open stream are refused.
    pub fn forget_pieces(&self, pieces: &[u32]) -> anyhow::Result<u64 /* bytes released */>;
}
pub trait TorrentStorage { /* … */ fn release_piece(&self, _piece: ValidPieceIndex, _offset_in_torrent: u64, _len: u32) -> anyhow::Result<()> { Ok(()) } }
```
- Behaviour: the filesystem storage implements `release_piece` with `fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)` on Linux/Android over the piece's byte range in each file it spans (piece boundaries, so neighbours are untouched), and a no-op elsewhere. `have`, chunk status, the queue (if in the window), `have_bytes`/`needed_bytes` and per-file bytes are all corrected.

- [ ] **Step 1: Failing tests**
```rust
#[test] fn a_forgotten_piece_is_missing_and_queued_again() {
    let mut ct = tracker_with_pieces(10); ct.set_window(&[0..10]); mark_have(&mut ct, 3);
    let before = ct.get_hns().have_bytes;
    ct.mark_piece_missing(piece(3));
    assert!(!ct.get_have_pieces()[3]);
    assert!(ct.iter_queued_pieces().any(|p| p.get() == 3));
    assert_eq!(ct.get_hns().have_bytes, before - piece_len());
}
#[test] fn forgetting_a_piece_we_do_not_have_changes_nothing() { /* hns equal before and after */ }
```
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** e2e test in the engine's test folder: seed a 16 MiB file locally, download it, `forget_pieces(&[2])`, check the file's blocks on disk shrank (`metadata.blocks()`), read piece 2's range through `stream()` and compare with the source bytes (it must be fetched again, not zeros).
- [ ] **Step 5:** Run `cargo test -p librqbit`. Expected: PASS.
- [ ] **Step 6:** Commit: `engine: forget verified pieces and release their storage`.

### Task 11: Engine: several tunnels for one torrent

**Files:**
- Modify: `rvah-tor/vendor/librqbit/src/session.rs` (`AddTorrentOptions`; `make_peer_rx`, about lines 1542–1607; `resolve_magnet`, about line 1649), `torrent_state/mod.rs` (`ManagedTorrentShared`: `peer_id`, `connector`), `torrent_state/live/mod.rs` (`task_manage_outgoing_peer`, about lines 534–575; the peer queue, about lines 198 and 608; peer limits, about line 289), `peer_connection.rs` (`PeerConnection::new` already takes the peer id and connector), `dht_utils.rs` (metadata attempts)
- Create: `rvah-tor/vendor/librqbit/src/tunnels.rs`
- Test: `tunnels.rs`; `rvah-tor/vendor/librqbit/src/tests/`

**Interfaces:**
- Produces:
```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)] pub struct TunnelId(pub u32);
pub struct TunnelSpec { pub peer_id: Id20, pub connector: Arc<dyn PeerConnector>, pub tracker_fetch: Option<TrackerFetch> }
pub struct TunnelStats { pub id: TunnelId, pub live_peers: u32, pub connecting_peers: u32,
                         pub fetched_bytes: u64, pub age: Duration, pub first_byte_after: Option<Duration> }
// AddTorrentOptions gains:
pub tunnels: Vec<TunnelSpec>,          // empty => one tunnel from the session's own connector, fetch and peer id (today's behaviour)
pub peers_per_tunnel: Option<usize>,   // None => no per-tunnel cap
impl ManagedTorrent {
    pub fn add_tunnel(&self, spec: TunnelSpec) -> anyhow::Result<TunnelId>;
    pub fn remove_tunnel(&self, id: TunnelId) -> anyhow::Result<()>;   // closes its peers; their addresses may be used by other tunnels
    pub fn tunnel_stats(&self) -> Vec<TunnelStats>;
}
```
- Behaviour: every peer connection belongs to exactly one tunnel and uses that tunnel's peer id and connector. Each tunnel announces to the trackers itself (its own peer id, its own fetch). A peer address is used by at most one tunnel at a time; a newly learned address goes to the tunnel with the fewest connecting-plus-live peers that is under `peers_per_tunnel`; when a tunnel is removed its addresses return to the unassigned set. The total `peer_limit` still applies. Before the metadata is known (magnet), the metadata attempts are spread over the tunnels the same way. `fetched_bytes` counts blocks as they arrive, per tunnel, and never resets while the tunnel lives. Tunnel ids are never reused within a torrent.

- [ ] **Step 1: Failing tests** (`tunnels.rs`, pure assignment logic)
```rust
#[test] fn a_new_address_goes_to_the_tunnel_with_the_fewest_peers() { /* 3 tunnels with 2,0,1 peers -> the second */ }
#[test] fn an_address_is_never_held_by_two_tunnels() { /* assign A to t0; assigning A again returns None */ }
#[test] fn a_full_tunnel_is_skipped() { /* cap 2; t0 has 2, t1 has 1 -> t1; both full -> None */ }
#[test] fn removing_a_tunnel_frees_its_addresses() { /* remove t0; its addresses assign to t1 */ }
#[test] fn tunnel_ids_are_not_reused() { /* add, remove, add -> a new id */ }
```
- [ ] **Step 2:** Run `cargo test -p librqbit tunnels`. Expected: compile failure.
- [ ] **Step 3:** Implement the assignment table in `tunnels.rs` and thread the tunnel through the outgoing-peer path and the tracker start. Keep `PeerHandle = SocketAddr`.
- [ ] **Step 4: Integration test** (engine test folder, loopback): a local seeder; a torrent added with 4 `TunnelSpec`s whose connectors count their calls and tag connections; assert all 4 connectors were used, each announced with a different peer id (the test tracker fetch records the `peer_id` query value), the download completes and its bytes match; then `remove_tunnel` on one and assert its peers closed and `tunnel_stats` no longer lists it.
- [ ] **Step 5:** Run `cargo test -p librqbit --lib`. Expected: PASS, no existing test changed result.
- [ ] **Step 6:** Commit: `engine: several tunnels for one torrent`.

### Task 12: Engine: the next pieces, block by block across tunnels

**Files:**
- Modify: `rvah-tor/vendor/librqbit/src/piece_tracker.rs` (`acquire_piece`, in-flight pieces), `chunk_tracker.rs` (per-piece block status), `torrent_state/live/mod.rs` (`task_peer_chunk_requester`, about line 1627; the block-arrival path, about lines 1795–1830; cancels), `torrent_state/mod.rs` (public methods)
- Create: `rvah-tor/vendor/librqbit/src/urgent.rs`
- Test: `urgent.rs`; engine test folder

**Interfaces:**
- Consumes: Task 9 window, Task 11 tunnels.
- Produces:
```rust
pub struct UrgentConfig { pub pieces: Vec<u32>,        // most urgent first; must lie inside the piece window
                          pub copies: u8,              // 1..=3: how many requests for one block may be in flight
                          pub min_tunnels: u8,         // spread each piece's blocks over at least this many tunnels when available
                          pub block_timeout: Duration } // a block outstanding longer may be asked again at once
pub struct UrgentStats { pub duplicate_bytes: u64, pub raced_blocks: u64, pub timed_out_blocks: u64 }
impl ManagedTorrent {
    pub fn set_urgent(&self, cfg: UrgentConfig) -> anyhow::Result<()>;   // replaces the previous set
    pub fn urgent_stats(&self) -> UrgentStats;
}
```
- Behaviour: an urgent piece is not owned by one peer. Any peer that has the piece and a free request slot takes the next block of the most urgent piece that still has a block to give, preferring a piece its tunnel is not yet working on until `min_tunnels` tunnels are on that piece. When every block of a piece has been asked for and some have not arrived, a block may be asked again from a peer on a different tunnel while its in-flight count is under `copies`; a block outstanding longer than `block_timeout` may be asked again regardless of `copies`. The first copy to arrive is kept; the others are cancelled (a `Cancel` message) and any that still arrive are dropped and added to `duplicate_bytes`. A piece is hashed when all its blocks are in; on a hash failure all its blocks become available again and the peers that supplied them are not preferred. A peer or tunnel that goes away returns its outstanding blocks at once. Urgent pieces are served before any other piece. Non-urgent pieces keep today's whole-piece assignment. No peer needs to have finished a piece before it can take urgent blocks.

- [ ] **Step 1: Failing tests** (`urgent.rs`, the pure block book-keeping, with fake peers and tunnels)
```rust
#[test] fn blocks_of_one_piece_are_dealt_to_different_tunnels() {
    let mut u = Urgent::new(cfg(&[7], 1, 4), piece_blocks(64));     // one piece of 64 blocks
    let got: Vec<_> = (0..4).map(|t| u.next_block(peer(t), tunnel(t)).unwrap()).collect();
    assert_eq!(got.iter().map(|b| b.piece).collect::<Vec<_>>(), [7, 7, 7, 7]);
    assert_eq!(distinct(got.iter().map(|b| b.block)), 4);             // four different blocks
}
#[test] fn with_one_copy_no_block_is_asked_twice() { /* ask 64 blocks; the 65th request returns None */ }
#[test] fn with_two_copies_an_outstanding_block_is_raced_on_another_tunnel_only() {
    /* all 64 asked by tunnel 0; tunnel 0 asking again -> None; tunnel 1 asking -> Some(an outstanding block) */ }
#[test] fn a_timed_out_block_can_be_asked_again_even_with_one_copy() { /* advance the clock past block_timeout */ }
#[test] fn the_first_arrival_wins_and_the_rest_are_cancelled_and_counted() {
    /* block asked by p0 and p1; p1 delivers -> Arrival::Keep + cancel list [p0]; p0 delivers later -> Arrival::Duplicate; duplicate_bytes == 16384 */ }
#[test] fn a_lost_peer_returns_its_blocks() { /* p0 holds 10 blocks; forget_peer(p0); those 10 are askable again */ }
#[test] fn a_failed_hash_makes_every_block_available_again() { /* complete(7) -> hash_failed(7) -> 64 blocks askable */ }
#[test] fn the_most_urgent_piece_is_served_first() { /* cfg(&[7, 8]): no block of 8 is given while 7 has an unasked block */ }
```
- [ ] **Step 2:** Run `cargo test -p librqbit urgent`. Expected: compile failure.
- [ ] **Step 3:** Implement `urgent.rs`, then wire it: the requester loop asks `Urgent` first; the arrival path consults it before writing a block; cancels go out on the peers named.
- [ ] **Step 4: Integration tests** (loopback; a test connector can stall or throttle a tunnel):
  - 4 tunnels, one of which accepts connections and never sends data: the first piece completes in under 3 s and no tunnel but the stalled one is waited on (with whole-piece assignment this test must be seen to hang past 3 s before the change).
  - 4 tunnels, `copies: 2`: the file's bytes match the source and `duplicate_bytes > 0` only when a tunnel is throttled.
  - a peer that sends a corrupt block: the piece is fetched again and the final bytes match.
- [ ] **Step 5:** Run `cargo test -p librqbit --lib`. Expected: PASS.
- [ ] **Step 6:** Commit: `engine: the next pieces are fetched block by block across tunnels`.

### Task 13: Core: window and cache arithmetic

**Files:**
- Create: `rvah-tor/core/src/window.rs`
- Test: in `window.rs`

**Interfaces:**
- Produces:
```rust
pub const MIB: u64 = 1 << 20;
pub struct Layout { pub file_offset: u64, pub file_len: u64, pub piece_len: u32, pub total_pieces: u32 }
pub struct Plan { pub window: Vec<std::ops::Range<u32>>,   // pieces the engine may fetch: pins + from the play position to the end of the read-ahead
                  pub urgent: Vec<u32>,                    // pieces covering the next 10 s from the play position, in order
                  pub keep_from_piece: u32,                // held pieces before this (pins excepted) are forgotten
                  pub low_storage: bool, pub read_ahead_s: f32, pub rewind_s: f32 }
pub fn default_budget(free_bytes: u64) -> u64;                       // min(256 MiB, free/5)
pub fn bitrate_bps(file_len: u64, runtime_s: Option<u32>, measured_bps: Option<u64>) -> u64;  // else 8_000_000
/// None when budget < 32 MiB.
pub fn plan(layout: &Layout, play_pos: u64, bitrate_bps: u64, budget: u64) -> Option<Plan>;
pub fn buffered_seconds(contiguous_from_pos: u64, bitrate_bps: u64) -> f32;
pub fn copies_for(buffered_s: f32) -> u8;                            // 1 at 10 s or more, 2 under 10 s, 3 under 4 s
```
- Rules for `plan`: pins = the pieces covering the first 4 MiB and the last 4 MiB of the file (always in `window`); read-ahead bytes = `max(8 MiB, 30 s × bitrate ÷ 8)`; nothing beyond the read-ahead is in `window`; rewind bytes = `30 s × bitrate ÷ 8` (kept, never fetched: `keep_from_piece` is the first piece of the rewind range); reserve 16 MiB of the budget for blocks in flight; if pins + read-ahead + rewind + reserve > budget, shrink rewind to 0, then read-ahead down to `10 s × bitrate ÷ 8` (the 8 MiB minimum no longer applies), and set `low_storage`; if even that does not fit, the read-ahead takes what remains and `low_storage` stays true; ranges are clipped to the file and merged.

- [ ] **Step 1: Failing tests**
```rust
#[test] fn default_budget_is_256_mib_or_a_fifth_of_free() {
    assert_eq!(default_budget(100 * 1024 * MIB), 256 * MIB);
    assert_eq!(default_budget(500 * MIB), 100 * MIB);
}
#[test] fn bitrate_prefers_runtime_then_measured_then_8_mbit() {
    assert_eq!(bitrate_bps(900 * MIB, Some(3600), Some(1)), 900 * MIB * 8 / 3600);
    assert_eq!(bitrate_bps(900 * MIB, None, Some(5_000_000)), 5_000_000);
    assert_eq!(bitrate_bps(900 * MIB, None, None), 8_000_000);
}
#[test] fn the_window_is_30_s_ahead_and_nothing_more() {
    let l = layout(4096 * MIB, 4 * MIB);
    let p = plan(&l, 1024 * MIB, 9_000_000, 256 * MIB).unwrap();
    assert!(!p.low_storage);
    assert_eq!((p.read_ahead_s.round(), p.rewind_s.round()), (30.0, 30.0));
    let ahead = bytes_ahead_of(&p.window, &l, 1024 * MIB);            // excluding pins
    assert!(ahead >= 30 * 9_000_000 / 8 && ahead <= 30 * 9_000_000 / 8 + 2 * 4 * MIB);   // piece rounding only
}
#[test] fn a_low_bitrate_file_still_gets_8_mib_ahead() { /* 1 Mbit/s: bytes ahead >= 8 MiB */ }
#[test] fn urgent_is_the_next_10_s_in_order() {
    let l = layout(4096 * MIB, 4 * MIB);
    let p = plan(&l, 1024 * MIB, 9_000_000, 256 * MIB).unwrap();
    assert_eq!(p.urgent.first().copied(), Some(256));                 // the piece under the play position
    assert!(p.urgent.windows(2).all(|w| w[1] == w[0] + 1));
    assert!(bytes_of(&p.urgent, &l) >= 10 * 9_000_000 / 8);
}
#[test] fn small_budget_drops_rewind_first_then_read_ahead_and_warns() {
    let l = layout(4096 * MIB, 4 * MIB);
    let p = plan(&l, 1024 * MIB, 9_000_000, 48 * MIB).unwrap();
    assert!(p.low_storage); assert_eq!(p.rewind_s, 0.0); assert!(p.read_ahead_s >= 10.0 && p.read_ahead_s < 30.0);
}
#[test] fn under_32_mib_is_refused() { assert!(plan(&layout(4096 * MIB, 4 * MIB), 0, 9_000_000, 31 * MIB).is_none()); }
#[test] fn head_and_tail_are_always_in_the_window() { /* first and last piece in p.window for play_pos in the middle */ }
#[test] fn window_is_clipped_at_the_end_of_the_file() { /* play_pos near the end: no range past total_pieces */ }
#[test] fn copies_follow_the_buffer() { assert_eq!((copies_for(12.0), copies_for(9.9), copies_for(3.9)), (1, 2, 3)); }
```
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run. Expected: PASS.
- [ ] **Step 5:** Commit: `core: window and cache arithmetic`.

### Task 14: Core: the reader, the moving window and the hard cap

**Files:**
- Create: `rvah-tor/core/src/reader.rs`, `rvah-tor/core/src/cache.rs`
- Modify: `rvah-tor/core/src/engine.rs` (per-stream window task; `open`), `rvah-tor/core/src/api.rs` (warning text)
- Test: `rvah-tor/core/tests/local_swarm.rs`

**Interfaces:**
- Consumes: Task 9 `set_piece_window`, Task 10 `forget_pieces`, Task 12 `set_urgent`, Task 13 `plan`, `copies_for`.
- Produces:
```rust
impl Engine {
    pub async fn open(self: &Arc<Self>, id: &StreamId, offset: u64) -> anyhow::Result<Reader>;
    pub fn list(&self) -> Vec<StreamStatus>;
    pub fn set_budget(&self, bytes: Option<u64>);      // None => automatic (default_budget)
    pub async fn clear_cache(&self);                   // stops every stream, empties the cache directory
}
pub struct Reader { /* wraps librqbit FileStream */ }
impl Reader {
    pub async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize>;   // 0 at end of file
    pub fn len(&self) -> u64;
}
pub struct Cache { /* budget, bytes on disk by piece accounting */ }
impl Cache { pub fn bytes(&self) -> u64; pub fn cap(&self) -> u64; }
```
- Behaviour: once a second, and on every `open`, the engine computes `plan(…)` from the reader's position (or 0 before the first open), forgets held pieces before `plan.keep_from_piece` and held pieces beyond the read-ahead that a seek left behind (pins excepted; never a piece under an open reader), then calls `set_piece_window(plan.window)` and `set_urgent` with `plan.urgent`, `copies_for(buffered_s)`, `min_tunnels: 4` and `block_timeout: 5 s`. When the read-ahead is full nothing more is requested until the reader advances. Free storage is re-read every 10 s; the budget is `min(setting, default_budget(free + cache.bytes()))`. Before the window is widened, `cache.bytes() + new window bytes ≤ budget` must hold, so the engine never asks for more than fits. `low_storage` sets `warning` to the Global Constraints text. One `Reader` at a time per stream: opening a new one closes the old. Streams are added with `stream_read_ahead_bytes: Some(0)` and `keep_peers_when_window_complete: true`. A stream with no read for 10 minutes is stopped.

- [ ] **Step 1: Failing tests** (64 MiB and 512 MiB generated files, local seeder; piece length 1 MiB)
```rust
#[tokio::test] async fn reads_from_the_start_match_the_source() { /* open(0), read 8 MiB, compare with the seeder's bytes */ }
#[tokio::test] async fn the_cache_never_exceeds_its_cap_while_reading_512_mib() {
    // budget 64 MiB; read the whole 512 MiB file at full speed; sample cache.bytes() and `du` of the cache dir every 100 ms
    // also: a reader paced at the file's bitrate never has more than 30 s + one piece fetched ahead of it
    assert!(max_accounted <= 64 * MIB);
    assert!(max_on_disk <= 64 * MIB + 2 * MIB);       // filesystem block rounding
    assert_eq!(sha256_of_read_bytes, swarm.sha256());
}
#[tokio::test] async fn seeking_back_to_a_deleted_part_returns_the_right_bytes() {
    // budget 64 MiB; read to 300 MiB; open(10 MiB); read 4 MiB; compare with the source (must be re-fetched, not zeros)
}
#[tokio::test] async fn seeking_to_95_percent_works_and_keeps_the_head_pinned() { /* open(486 MiB) reads correctly; piece 0 still held */ }
#[tokio::test] async fn a_budget_under_32_mib_is_low_storage_refusal() { /* prepare -> Err(PrepareError::LowStorage) */ }
#[tokio::test] async fn a_small_budget_sets_the_warning() { /* budget 48 MiB: status.low_storage && status.warning == Some(WARNING.into()) */ }
#[tokio::test] async fn shrinking_the_budget_mid_stream_evicts_down_to_it() { /* set budget 128 -> 48 MiB while reading; within 3 s cache.bytes() <= 48 MiB; reads still correct */ }
```
- [ ] **Step 2:** Run `cargo test -p rvah-tor --test local_swarm`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p rvah-tor`. Expected: PASS.
- [ ] **Step 5:** Commit: `core: reader, moving window and a hard cache cap`.

### Task 15: Core: the tunnel pool (open, rate, eject, rotate)

**Files:**
- Create: `rvah-tor/core/src/pool.rs`
- Modify: `rvah-tor/core/src/engine.rs` (one tunnel set per stream; the per-second tick), `rvah-tor/core/src/transport_tor.rs` and the `Transport` trait (a tunnel factory), `rvah-tor/core/src/retry.rs` (the ladder now answers "everything silent"), `rvah-tor/core/src/api.rs` (`tunnels`, `swaps` become real; add `tunnels_ejected`)
- Test: `pool.rs`; `rvah-tor/core/tests/local_swarm.rs`; `tests/support/mod.rs` (tunnels that can be stalled, throttled or made silent individually)

**Interfaces:**
- Consumes: Task 11 `TunnelSpec`, `add_tunnel`, `remove_tunnel`, `tunnel_stats`; Task 7 `Retry`.
- Produces:
```rust
// Transport changes: one tunnel is one peer id + one isolation group.
pub trait Transport: Send + Sync + 'static {
    fn new_tunnel(&self) -> librqbit::TunnelSpec;     // fresh isolation group, fresh peer id, connector and tracker fetch bound to that group
    fn ready(&self) -> (bool, u8);
}
pub struct PoolConfig { pub start: u32, pub min_active: u32 /* 4 */, pub max: u32 }
pub fn default_pool(cores: usize) -> PoolConfig;       // <= 4 cores: start 8, max 8; otherwise start 16, max 16
pub struct Sample { pub id: u32, pub age_s: f32, pub bytes_10s: u64 }        // one per live tunnel, once a second
pub enum Action { Open(u32), Eject(Vec<u32>), ReplaceAll, Dead }
pub struct Pool { /* private */ }
impl Pool {
    pub fn new(cfg: PoolConfig) -> Self;               // the first tick returns Open(cfg.start)
    pub fn tick(&mut self, now: Instant, tunnels: &[Sample], buffered_s: f32, read_ahead_target_s: f32,
                arrival_bps: u64, bitrate_bps: u64, ready: bool) -> Vec<Action>;
    pub fn ejected(&self) -> u32;
}
```
- Rules, in the order they are checked each tick (all from the Global Constraints):
  1. **Silent:** total bytes over all tunnels unchanged for 15 s → `ReplaceAll`; then after 15, 30, 60 s more of silence; then `Dead`. Any byte resets this.
  2. **Start-up ejection**, once: when `ready` first becomes true, or 15 s after the first tick, whichever is first → `Eject` every tunnel whose total delivered is 0, then `Open` the same number.
  3. **Weak tunnel:** a tunnel at least 15 s old whose `bytes_10s` has been under a quarter of the median `bytes_10s` of the other tunnels for 3 consecutive 10-second windows → `Eject` it and `Open(1)`. At most a quarter of the tunnels per tick (at least 1), never the tunnel with the highest `bytes_10s`, and no slot refilled within 20 s of its last refill.
  4. **Rotation stops** when the last 4 replacements each delivered no more in their first 30 s than the tunnels they replaced had in their last 30 s.
  5. **Shrink:** `buffered_s >= read_ahead_target_s` for 60 s → `Eject` the weakest tunnels until `min_active` remain (no `Open`).
  6. **Grow:** `buffered_s < read_ahead_target_s / 2` or `arrival_bps < 1.5 × bitrate_bps` for 15 s → `Open` enough to double the live count, up to `max`; if 15 s later `arrival_bps` rose by under 10%, `Eject` the newest half and do not grow again for this stream.
  7. Never fewer than `min_active` live tunnels: any shortfall is `Open`ed.
- Engine: a stream owns its tunnels. `Action::Open(n)` → `transport.new_tunnel()` n times → `add_tunnel`; `Eject` → `remove_tunnel`; `ReplaceAll` → remove every tunnel and open `start` new ones (before metadata: restart the add with fresh tunnels); `Dead` → Task 7's death path. `StreamStatus.tunnels` is the live count, `swaps` counts `ReplaceAll`s, `tunnels_ejected` counts ejections.

- [ ] **Step 1: Failing tests** (`pool.rs`, fake clock; `s(id, age, bytes)` builds a sample)
```rust
#[test] fn opens_the_whole_pool_at_once() { /* first tick -> [Open(8)] */ }
#[test] fn at_15_s_tunnels_that_delivered_nothing_are_ejected_and_refilled() {
    /* 8 tunnels, 3 with zero bytes; tick at 15 s -> [Eject([3 ids]), Open(3)]; ejected() == 3 */ }
#[test] fn start_up_ejection_happens_when_ready_comes_before_15_s() { /* ready at 6 s -> same actions at 6 s, and not again at 15 s */ }
#[test] fn a_tunnel_under_a_quarter_of_the_median_for_30_s_is_ejected_and_replaced() {
    /* 8 tunnels at 1 MB/10 s, one at 100 kB/10 s for three windows -> [Eject([it]), Open(1)]; two windows -> nothing */ }
#[test] fn equal_slow_tunnels_are_never_ejected() { /* 8 tunnels all at 50 kB/10 s for 5 minutes -> no Eject */ }
#[test] fn the_best_tunnel_is_never_ejected_and_at_most_a_quarter_go_at_once() { /* 8 tunnels, 5 far below the median -> Eject of exactly 2, neither the best */ }
#[test] fn a_slot_is_not_refilled_twice_within_20_s() { /* replacement of slot X at t; X's replacement weak at once -> no Eject before t+20 */ }
#[test] fn rotation_stops_when_replacements_do_no_better() { /* 4 replacements, each no better -> later weak tunnels are left alone */ }
#[test] fn a_full_read_ahead_for_60_s_shrinks_to_4() { /* buffered >= target for 60 s -> Eject of the 4 weakest, no Open; never below 4 */ }
#[test] fn falling_behind_for_15_s_doubles_up_to_the_maximum() { /* cfg start 4, max 16: behind 15 s -> Open(4); behind again -> Open(8); at 16 nothing */ }
#[test] fn a_doubling_that_adds_under_10_percent_is_undone() { /* Open(4), arrival 10.0 -> 10.5 Mbit/s after 15 s -> Eject(the 4 newest); no later growth */ }
#[test] fn silence_replaces_everything_then_gives_up() { /* no bytes: ReplaceAll at 15, 30, 60 s; Dead at 120 s; one byte at 40 s resets */ }
#[test] fn the_pool_never_drops_below_four() { /* 3 tunnels reported live -> Open(1) */ }
#[test] fn default_pool_follows_the_core_count() { assert_eq!((default_pool(4).start, default_pool(8).start), (8, 16)); }
```
- [ ] **Step 2:** Run `cargo test -p rvah-tor pool`. Expected: compile failure.
- [ ] **Step 3:** Implement `Pool`; change `Transport` and its two implementations (`TorTransport`: each tunnel gets its own `TorConnector` and group; the test transport: tunnels that can be controlled one by one); wire the engine.
- [ ] **Step 4: Integration tests** (`local_swarm.rs`, scaled clock as in Task 7):
  - a pool of 8 with 3 silent tunnels: the stream is `Ready`, `tunnels_ejected == 3`, 8 tunnels live afterwards;
  - one tunnel throttled to a trickle while 7 are fast: it is ejected after the scaled 30 s and replaced; a pool where all 8 are equally throttled: nothing is ejected and the stream becomes `Ready`;
  - every tunnel silent: `Dead` with `NoPeers` or `NoMetadata` as in Task 7, `swaps == 3`;
  - a reader paced at the bitrate for the scaled 2 minutes: the live tunnel count falls to 4 and stays there.
- [ ] **Step 5:** Run `cargo test -p rvah-tor` (integration suite five times in a row). Expected: PASS, no flake.
- [ ] **Step 6:** Commit: `core: a pool of tunnels, rated against each other, weak ones rotated out`.

### Task 16: Start-up measured again

**Files:**
- Modify: `rvah-tor/cli/src/main.rs` (`--pool N`, `--play-s N`), `rvah-tor/scripts/measure-start.sh`, `rvah-tor/docs/measurements/2026-11-start.md` (a new dated section; the earlier tables stay)

- [ ] **Step 1:** CLI: `--pool N` (default from `default_pool`), and `--play-s N`: after `ready`, open a reader and read at the file's bitrate for N seconds, reporting stalls (a read that waits more than 1 s), `tunnels`, `tunnels_ejected`, `swaps`, `wasted_bytes`, and the largest amount fetched ahead of the reader. Unit-test the argument parsing and the stall counter.
- [ ] **Step 2:** On this machine, real Tor, bare info hashes with real runtimes as in Task 8 (hashes on the command line only): the two Blender films, five runs each (first cold), pool 8 and pool 16, `--play-s 120`. Add one film of 8 Mbit/s or more if a freely licensed one with a live swarm is at hand; say so if not.
- [ ] **Step 3:** The Shield, only if it is awake and idle (never woken, nothing installed, folder deleted afterwards, serial from `ANDROID_SERIAL` only): the same with pool 8, plus process CPU and memory.
- [ ] **Step 4:** Add the section to the doc: time to ready per run, the share within 60 s on healthy swarms, stalls during the two minutes of play, tunnels ejected, wasted bytes, bytes fetched ahead, CPU. **Stop rule:** if fewer than 80% of healthy-swarm runs are ready within 60 s, or playback stalled for more than 5 s in total in more than one run in five, stop and report to the owner before Task 17.
- [ ] **Step 5:** Commit: `rvah-tor: start-up and two minutes of playback with the tunnel pool, measured`.

### Task 17: Fail-closed tests

**Files:**
- Create: `rvah-tor/core/tests/no_sockets.rs`, `rvah-tor/scripts/leakcheck.py`, `rvah-tor/scripts/leakcheck-device.sh`
- Modify: `rvah-tor/README.md` (how to run them)

**Interfaces:**
- Consumes: Task 6 `Engine`, `Transport`; Task 8 CLI.

- [ ] **Step 1: Test** `no_sockets.rs` (Linux only): build an `Engine` with a `Transport` whose connector and tracker fetch always fail and `ready()` is `(true, 100)`; `prepare` a random info hash with a `udp://` and an `http://` tracker; wait 5 s; assert the process holds **no** socket file descriptors (`/proc/self/fd` links starting `socket:`) other than those present before `Engine::new`. Second test: the same inside the test for `TorTransport` is not possible offline, so assert instead that `rvah_tor` has no direct dependency on `tokio::net` in non-test code: `grep -rn "tokio::net\|std::net::TcpStream\|UdpSocket" rvah-tor/core/src` returns nothing (run as a test with `include_str!` over the source list, or as a script step).
- [ ] **Step 2:** Run `cargo test -p rvah-tor --test no_sockets`. Expected: PASS (it must fail first if Task 3's removal is reverted; check by temporarily enabling a `udp://` path in a scratch copy and seeing it fail, then discard the scratch copy).
- [ ] **Step 3:** `scripts/leakcheck.py IFACE HASH`: starts `rvah-tor-cli start`, captures the interface with `dumpcap -s 128`, snapshots the process's sockets every 0.5 s with `ss -tunpH`, and after 40 s fails unless: the process has no UDP socket; every remote TCP endpoint of the process is one the Tor Project's relay search reports as a running relay (looked up through the script's own HTTPS, not through the CLI); no packet in the capture has the process's ports and a non-relay destination. Prints masked addresses only.
- [ ] **Step 4:** `scripts/leakcheck-device.sh`: on the device, lists the companion process's sockets from `/proc/<pid>/fd` and `/proc/net/{tcp,tcp6,udp,udp6}`, fails on any UDP socket or any TCP remote not seen as a relay; prints the device-wide UDP `OutDatagrams` delta over the run for information.
- [ ] **Step 5:** Run `scripts/leakcheck.py` once on this machine with a freely licensed film's hash. Expected: `PASS`, output pasted into the task report.
- [ ] **Step 6:** Commit: `rvah-tor: fail-closed tests (no sockets, capture check, device check)`.

### Task 18: FFI

**Files:**
- Create: `rvah-tor/ffi/Cargo.toml`, `rvah-tor/ffi/src/lib.rs`, `rvah-tor/ffi/src/bin/uniffi-bindgen.rs`
- Test: in `lib.rs`

**Interfaces:**
- Consumes: `Engine`, `TorTransport`, `api.rs` types.
- Produces (uniffi, proc-macro style; one tokio runtime owned by the object):
```rust
#[derive(uniffi::Object)] pub struct RvahTor;
#[uniffi::export] impl RvahTor {
    #[uniffi::constructor] pub fn start(state_dir: String, cache_dir: String, budget_bytes: Option<u64>) -> Result<Arc<Self>, TorError>;
    pub fn tor_status_json(&self) -> String;                 // {"ready":bool,"progress":0..100,"blocked":string|null}
    pub fn prepare_json(&self, request_json: String) -> String;   // {"stream_id":…} or {"error":{…}}
    pub fn status_json(&self, stream_id: String) -> String;       // StreamStatus or {"error":{"code":"unknown_stream",…}}
    pub fn list_json(&self) -> String;                            // {"streams":[StreamStatus…]}
    pub fn stop(&self, stream_id: String);
    pub fn open(&self, stream_id: String, offset: u64) -> Result<u64 /* reader handle */, TorError>;
    pub fn read(&self, handle: u64, max: u32) -> Result<Vec<u8>, TorError>;   // blocks; empty at end of file
    pub fn length(&self, handle: u64) -> Result<u64, TorError>;
    pub fn close(&self, handle: u64);
    pub fn set_budget(&self, bytes: Option<u64>);
    pub fn set_pool(&self, start: Option<u32>);                   // None => default for the device; applies to new streams
    pub fn clear_cache(&self);                                    // stops every stream, deletes the cache dir's contents
    pub fn shutdown(&self);
}
```
- [ ] **Step 1: Failing tests**: `prepare_json("{}")` contains `"bad_request"`; `status_json("nope")` contains `"unknown_stream"`; `read` on an unknown handle is `Err`.
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p rvah-tor-ffi`; build `cargo ndk -t armeabi-v7a -t arm64-v8a build --release -p rvah-tor-ffi --lib`. Expected: PASS; two `.so` files.
- [ ] **Step 5:** Commit: `ffi: the companion core for Kotlin`.

### Task 19: Android app: service, provider, screen

**Files:**
- Create: `rvah-tor/android/` (Gradle project `RVAH Tor`, module `app`, same Gradle, AGP and Kotlin versions as `android/` in this repo), `rvah-tor/android/build-rust.sh` (like `android/build-rust.sh`, for `rvah-tor-ffi`, two ABIs)
- Create under `rvah-tor/android/app/src/main/java/com/rvah/tor/`: `TorService.kt`, `StreamProvider.kt`, `Core.kt` (owns the one `RvahTor`), `MainActivity.kt`, `StatusFormat.kt`
- Create: `rvah-tor/android/app/src/main/AndroidManifest.xml`
- Test: `rvah-tor/android/app/src/test/java/com/rvah/tor/StatusFormatTest.kt`, `StreamUriTest.kt`

**Interfaces:**
- Consumes: Task 14 `RvahTor`.
- Produces:
  - Permission `com.rvah.tor.permission.STREAM`, `protectionLevel="signature"`.
  - Provider `com.rvah.tor.stream`, exported, `readPermission` = that permission, `grantUriPermissions="true"`.
    - `openFile(content://com.rvah.tor.stream/stream/<id>?offset=<bytes>, "r")`: returns the read end of a pipe; a thread calls `open(id, offset)` then `read(handle, 65536)` in a loop into the pipe and `close` when the pipe breaks or the file ends. A missing `offset` is 0.
    - `query` on the same URI: one row with `OpenableColumns.SIZE` and `DISPLAY_NAME`.
    - `call(method, arg, extras)`: `prepare` (arg = request JSON), `status` (arg = stream id), `stop`, `list`; the answer is a `Bundle` with one string `json`.
  - `TorService`: foreground service (`foregroundServiceType="dataSync"`), notification "RVAH Tor · <state>", partial wake lock and Wi-Fi lock held while any stream exists; started by the provider on `prepare`/`openFile`; stops itself 5 minutes after the last stream ends, calling `shutdown`.
  - `MainActivity` (Leanback launcher): Tor status, the current stream's line (`StatusFormat`), cache size setting (64, 128, 256, 512 MiB, "Automatic"), tunnel pool setting (8, 16, 32, "Automatic"), "Clear cache", a log of the last 50 status changes without addresses, and for debug builds a "Play test stream" row: an info hash typed in, then `ACTION_VIEW` on the stream URI with `FLAG_GRANT_READ_URI_PERMISSION` to an external player.
  - `StatusFormat.line(status: JSONObject): String`, e.g. `Starting · finding peers · 14 found`, `Buffering 6 s of 10 s`, `Playing · 6 tunnels · 212 of 256 MiB cached`, `Stopped · no peers`, and the low-storage warning text appended when set.

- [ ] **Step 1: Failing tests** (JVM): `StatusFormat.line` for each of the five examples above gives exactly those strings; `StreamUri.parse("content://com.rvah.tor.stream/stream/ab12?offset=1048576")` gives id `ab12`, offset `1048576`; a missing or negative offset gives 0; an id that is not 16 hex characters is rejected.
- [ ] **Step 2:** Run `./gradlew --offline :app:testDebugUnitTest`. Expected: FAIL.
- [ ] **Step 3:** Implement the app. Build environment notes are in `android/README.md` of this repo (JDK 17, SDK path, build-tools version); follow them and do not change `android/`.
- [ ] **Step 4:** Run the unit tests and `./gradlew --offline :app:assembleDebug`. Expected: PASS; an APK with both ABIs' `librvah_tor_ffi.so`.
- [ ] **Step 5:** Commit: `rvah-tor: Android app with foreground service and content provider`.

### Task 20: The Shield, end to end

**Files:**
- Create: `rvah-tor/docs/measurements/2026-11-shield.md`
- Modify: `rvah-tor/README.md` (install and try-it steps)

- [ ] **Step 1:** With the owner's go-ahead for using the TV: install the debug APK on the Shield (`adb -s "$ANDROID_SERIAL" install -r`; never the headset that is also connected). Open RVAH Tor; wait for Tor ready.
- [ ] **Step 2:** "Play test stream" with a freely licensed film's hash into an external player. Record: time to Tor ready, time to `ready`, whether the picture plays, a seek to the middle and one to near the end (time to picture), 10 minutes of playback (stalls counted from the status log), peak `cache_bytes` against the cap, tunnels live and ejected, wasted bytes, CPU of the app while playing, and `du` of the app's cache directory (`run-as com.rvah.tor du -sk cache`).
- [ ] **Step 3:** Run `scripts/leakcheck-device.sh` during playback. Expected: `PASS`.
- [ ] **Step 4:** Put the TV to sleep with the remote for 2 minutes during playback, wake it: record whether the stream survived (the wake lock and Wi-Fi lock should hold it).
- [ ] **Step 5:** Set the cache to 64 MiB, replay: record the warning shown and the stalls.
- [ ] **Step 6:** Write `docs/measurements/2026-11-shield.md` with those numbers and anything that broke; uninstall is the owner's choice. Commit: `rvah-tor: Shield end-to-end results`.

---

## Notes

- Tasks 1–8 were written for a single tunnel; Task 7's ladder survives as the pool's "everything silent" rule and Task 8's measurement is the baseline the pool is judged against.
- The engine's stream holds a blocking-pool permit for its whole life and piece writes use the same pool (default 8): keep readers few, or patch, now that many tunnels raise write load (Task 14 owns this check).
