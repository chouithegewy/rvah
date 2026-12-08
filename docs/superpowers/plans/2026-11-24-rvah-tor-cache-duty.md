# rvah-tor Cache Duty Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** With a cache attached, the companion hands every verified piece to it before deleting it, and uses the capacity playback leaves over to fetch for the cache what this session will not play.

**Architecture:** The engine learns to read a verified piece back and to schedule spare pieces after the read-ahead. The core gets a `CacheSink` trait, a pure planner (`Duty`) that decides what is handed off and what is staged for fill, a worker that reads pieces and gives them to the sink, and the wiring into the window, the scheduler and the pool. The first sink writes to a folder; the Veilid sender implements the same trait later.

**Tech Stack:** Rust (edition 2024), the `rvah-tor/` workspace, tokio.

**Spec:** `docs/superpowers/specs/2026-11-24-rvah-tor-cache-duty-design.md` (and `2026-11-24-rvah-tor-high-bitrate-design.md` for the scheduler it builds on).

## Global Constraints

- All code under `rvah-tor/`. Public repo: no hostnames, addresses, keys, names or info hashes in code, tests, logs, docs or commits.
- Nothing leaves the device except through Tor. Cache duty adds no socket: the folder sink writes files; the trait takes bytes.
- With no cache attached, nothing in the companion changes.
- Playback first: cache duty runs only while the stream is calm, its read-ahead is at least 90 % full, a reader has opened, and that has held for 5 s. It never holds a piece back from deletion.
- Fill fetches only what this session will not play: nothing in the playing file from the read position to its end, nothing in the playback window.
- Staging: fill pieces fetched and not yet handed off take at most 32 MiB of the cache budget, and never make the reservation exceed the budget; when room is short, cache duty gives way, the stream does not die.
- Fill rate cap: 4 Mbit/s by default with four cores or fewer, none otherwise; a setting.
- At most 2 pieces are being handed off at a time. After a failed hand-off, cache duty pauses for 5 s.
- Build and test inside `rvah-tor/` with `CARGO_TARGET_DIR=/mnt/vrdata/rvah-tor-target RUSTFLAGS="-C link-arg=-fuse-ld=mold"`; every task ends with `cargo test`, `cargo test -p librqbit` when the engine changed, clippy with warnings denied, `cargo fmt --check` for the own crates. Engine changes are separate commits starting `engine:`.

## Review Focus

1. The cache is slower than the film: playback is not slowed, the cache cap holds, and the pieces that could not be handed off are counted. (Task 3)
2. The reader seeks back into what fill is fetching, or forward past it: a piece is never both spare work and read-ahead, and what playback now needs is fetched as playback. (Task 1, Task 3)
3. The cache budget shrinks, or the read-ahead grows, while fill pieces are staged: cache duty gives the room back and the stream goes on. (Task 3)
4. The cache already holds part of the film: those pieces are neither sent nor fetched. (Task 1, Task 2)
5. The sink fails or hangs: playback goes on, cache duty pauses, nothing is fetched for a cache that is not taking it. (Task 1, Task 3)

---

### Task 0: Engine groundwork (done before this plan was written)

`ManagedTorrent::read_piece(index) -> anyhow::Result<Vec<u8>>` (verified read, refuses what is not held), `UrgentConfig.spare` (trailing pieces that are spare work), and the choke rule (late answers count for a second). Commits `f9f1d11`, `ae93360`, `885b6ca`.

### Task 1: The sink interface and the planner

**Files:**
- Create: `rvah-tor/core/src/cache_duty.rs`; Modify: `rvah-tor/core/src/lib.rs`

**Interfaces:**
- Produces:
```rust
pub struct Torrent { pub info_hash: [u8; 20], pub info: bytes::Bytes /* bencoded info dictionary */,
                     pub piece_len: u32, pub total_pieces: u32, pub files: Vec<TorrentFile>, pub playing: usize }
pub struct TorrentFile { pub name: String, pub offset: u64, pub len: u64 }
pub trait CacheSink: Send + Sync + 'static {
    fn started(&self, _torrent: &Torrent) {}
    /// Pieces the cache wants beyond what is being played, most wanted first.
    fn wanted(&self, info_hash: [u8; 20]) -> Vec<std::ops::Range<u32>>;
    fn has(&self, info_hash: [u8; 20], piece: u32) -> bool;
    fn put(&self, info_hash: [u8; 20], piece: u32, data: bytes::Bytes) -> futures::future::BoxFuture<'static, anyhow::Result<()>>;
}
pub const STAGING: u64 = 32 << 20;
pub const HAND_OFFS: usize = 2;
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DutyStats { pub handed_off_pieces: u64, pub handed_off_bytes: u64, pub missed_pieces: u64,
                       pub fill_pieces: u64, pub fill_bytes: u64, pub failed: u64 }
pub struct Fill<'a> { pub now: Instant, pub allowed: bool, pub wanted: &'a [Range<u32>], pub held: &'a HashSet<u32>,
                      pub playback: &'a [Range<u32>], pub will_play: Range<u32>, pub piece_len: u32,
                      pub room: u64, pub rate_cap_bps: Option<u64> }
pub struct Duty { /* done, in hand, staged, allowance, pause, stats */ }
impl Duty {
    pub fn new() -> Self;
    /// The pieces to hand off next, marked as in hand: staged pieces first, then the lowest held.
    pub fn next_hand_offs(&mut self, held: &[u32], now: Instant) -> Vec<u32>;
    pub fn cache_has(&mut self, piece: u32);                       // the sink reports it holds it
    pub fn handed_off(&mut self, piece: u32, bytes: u64);
    pub fn hand_off_failed(&mut self, piece: u32, now: Instant);   // pauses duty for 5 s
    pub fn hand_off_dropped(&mut self, piece: u32);                // it was deleted before it could be read
    /// The pieces staged for the cache from now on (kept in the window; the ones not held are spare work).
    pub fn plan_fill(&mut self, fill: Fill<'_>) -> Vec<u32>;
    pub fn forgotten(&mut self, pieces: &[u32]);                   // counts the ones the cache never got
    pub fn staged(&self) -> &[u32];
    pub fn paused(&self, now: Instant) -> bool;
    pub fn stats(&self) -> DutyStats;
}
```
- `plan_fill`: staged pieces that are done, are now in `playback`, or are in `will_play` leave the list. When not `allowed` (or paused), staged pieces that are not held leave too. When `allowed`, wanted pieces are appended in the sink's order while `(staged + 1) × piece_len <= min(room, STAGING)` and the rate allowance covers a piece; a wanted piece is skipped when held, done, in hand, in `playback`, in `will_play` or staged. If the staged pieces no longer fit `room`, the last ones leave. The rate allowance fills at `rate_cap_bps / 8` bytes a second up to `STAGING`, starts full, and each newly staged piece spends `piece_len`.

- [ ] **Step 1: Failing tests** (in `cache_duty.rs`)
```rust
#[test] fn staged_pieces_are_handed_off_first_then_the_lowest_and_two_at_a_time() {}
#[test] fn a_piece_is_handed_off_once() {}                                   // done and in hand are skipped
#[test] fn fill_takes_only_what_this_session_will_not_play() {
    // wanted 0..100, will_play 50..100, playback [0..1, 50..58, 99..100], held {0, 50, 51}: staged == [1, 2, 3, ...]
}
#[test] fn fill_fits_the_room_and_32_mib() {}
#[test] fn fill_waits_for_permission_and_gives_unfinished_work_back_without_it() {}
#[test] fn a_piece_playback_now_needs_is_no_longer_spare_work() {}          // review focus 2
#[test] fn when_room_shrinks_the_last_staged_pieces_leave() {}              // review focus 3
#[test] fn what_the_cache_holds_is_neither_sent_nor_fetched() {}            // review focus 4
#[test] fn the_rate_cap_spaces_fill_out() {}                                 // 8 Mbit/s, 1 MiB pieces: one a second after the first 32
#[test] fn a_failed_hand_off_pauses_duty_for_five_seconds() {}              // review focus 5
#[test] fn what_is_deleted_before_the_cache_got_it_is_counted_as_missed() {}
```
- [ ] **Step 2:** Run `cargo test -p rvah-tor --lib cache_duty`. Expected: compile failure.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run. Expected: PASS. Commit `core: the cache sink interface and the cache duty planner`.

### Task 2: A cache that is a folder

**Files:**
- Create: `rvah-tor/core/src/dir_sink.rs`; Modify: `rvah-tor/core/src/lib.rs`

**Interfaces:**
- Produces:
```rust
pub enum Want { Nothing, PlayingFile, Everything }
pub struct DirSink { /* folder, want, what it holds per torrent */ }
impl DirSink { pub fn new(dir: PathBuf, want: Want) -> std::io::Result<Arc<Self>>; }
impl CacheSink for DirSink { /* … */ }
```
- Layout: `<dir>/<40 hex of the info hash>/info` (the bencoded info dictionary) and `<dir>/<hex>/pieces/<index>`. A piece is written to a temporary name and renamed. What a torrent's folder already holds is read at `started`.

- [ ] **Step 1: Failing tests:** a piece put is on disk with its bytes and `has` it; a second `DirSink` on the same folder has it after `started`; `wanted` is nothing, the playing file's missing pieces, or every missing piece; a half-written file is not counted as held.
- [ ] **Step 2–4:** Run (fails), implement, run (passes). Commit `core: a cache that is a folder`.

### Task 3: Wiring: hand-off, fill, room, the pool

**Files:**
- Modify: `rvah-tor/core/src/engine.rs`, `rvah-tor/core/src/pool.rs`, `rvah-tor/core/src/api.rs`
- Test: `rvah-tor/core/tests/support/mod.rs` (a recording sink), `rvah-tor/core/tests/cache_duty.rs`, `pool.rs`

**Interfaces:**
- Consumes: Task 0, Task 1.
- Produces:
```rust
impl Engine {
    pub fn set_cache_sink(&self, sink: Option<Arc<dyn CacheSink>>);     // for streams prepared from now on
    pub fn set_cache_fill_limit(&self, bits_per_s: Option<u64>);        // None: no cap
}
// pool.rs: tick gains `spare_work: bool` (last argument): no shrinking and tunnels are rated while it is true.
// api.rs (JSON additive): StreamStatus { cache_handed_off_bytes, cache_missed_pieces, cache_fill_bytes, cache_staged_bytes }
```
- Behaviour: the window is the playback plan's plus the staged pieces; the scheduler's list is the read-ahead followed by the staged pieces that are not held, as `spare`. A held piece is deleted as before, plus: staged pieces are kept until handed off. If the reservation with the staged pieces would exceed the budget, the staged pieces are dropped and the playback plan applied alone. A worker hands pieces off (`read_piece` on a blocking thread, then `put`); it ends with the stream.

- [ ] **Step 1: Failing tests** (`tests/cache_duty.rs`, local seeder, recording sink)
```rust
#[tokio::test] async fn everything_played_reaches_the_cache_once_and_matches() {
    // 128 MiB, budget 64 MiB, read to the end: every piece put exactly once, the pieces in order hash to the source,
    // missed == 0, and the cache never exceeded its cap
}
#[tokio::test] async fn a_slow_cache_does_not_slow_playback_and_what_it_missed_is_counted() {}   // review focus 1
#[tokio::test] async fn what_this_session_will_not_play_is_fetched_for_the_cache() {
    // open at 75 %, do not read; the sink wants everything: every piece before the read position arrives,
    // nothing beyond the read-ahead is fetched, cache_bytes <= cap throughout, staged <= 32 MiB
}
#[tokio::test] async fn a_failing_cache_does_not_stop_playback() {}                               // review focus 5
// pool.rs
#[test] fn spare_work_keeps_the_pool_from_shrinking() {}
```
- [ ] **Step 2–4:** Run (fails), implement, run the whole suite (passes), clippy, fmt. Commit `core: cache duty: hand-off, fill with spare capacity, and the pool keeps its tunnels for it`.

### Task 4: CLI and a measurement through Tor

**Files:**
- Modify: `rvah-tor/cli/src/args.rs`, `rvah-tor/cli/src/main.rs`, `rvah-tor/cli/src/player.rs`, `rvah-tor/README.md`
- Create: `rvah-tor/docs/measurements/2026-11-cache-duty.md`

**Interfaces:**
- Produces: `--cache-dir DIR`, `--cache-want nothing|file|everything` (default `file`), `--play-from-s N` (the player model starts N seconds into the film); the final line gains `"cache":{"handed_off_bytes":…,"missed_pieces":…,"fill_bytes":…}`.

- [ ] **Step 1:** Failing args tests; implement.
- [ ] **Step 2:** Through Tor, the larger test film at its own bitrate with the player model, three runs each: without a cache; with a cache and `--cache-want nothing` (hand-off only); with a cache, `--play-from-s` at half the film and `--cache-want file` (fill). Record stalls, waste, CPU seconds, bytes handed off, bytes filled, pieces missed.
- [ ] **Step 3:** Write the report; commit `rvah-tor: cache duty through Tor, measured`.
