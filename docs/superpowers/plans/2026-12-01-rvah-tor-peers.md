# rvah-tor peers Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On a big swarm, keep about 32 live peers once a stream is ready
(the fastest, spread over the circuits). Dial a peer that answered again
soon, ahead of addresses never tried. Blame a bad block on its sender and
its circuit.

**Architecture:** Three phases on branch `rvah-tor-peers`. Each phase gets
a fresh review and is then merged into `rvah-tor`.
- The vendored librqbit gains:
  - limits on the tunnel pool, and leases for addresses known to answer;
  - a clean "release" path, and a queue of such addresses that the dial
    loop serves first;
  - a trim of live peers, at the engine's request;
  - a ledger of failed pieces and strikes.
- The engine:
  - sets the limits at ready;
  - reopens circuits that were removed for bad blocks;
  - holds pool growth while the stream is full;
  - reports the counters.

**Tech Stack:** Rust 2024, tokio, vendored librqbit 9.1.0
(`rvah-tor/vendor/librqbit`), the `rvah-tor` core and CLI. Host tests run
with cargo; the TVs get `cargo ndk` builds.

**Spec:** `docs/superpowers/specs/2026-12-01-rvah-tor-peers-design.md`
(approved 2026-12-01: approach C, 32 on every device, the blame by comparison
now).

## Global Constraints

- `STREAM_PEERS = 32` on every device. `PEERS_PER_TUNNEL` (6) and
  `ATTEMPTS_PER_TUNNEL` (32) are unchanged.
- After ready, a circuit's share is `clamp(ceil(limit / circuits), 1, 2)`.
  The share limits new peers only. The trim runs once, at ready, and only
  when more than `limit` peers are live.
- A peer turned away for lack of room, or let go by the trim, is closed
  without counting as an error. After a fixed 10 s wait it is dialled
  again, before addresses never tried: first those turned away, then those
  let go.
  - At most one address known to answer is tried per free place.
  - Addresses never tried are dialled only while no known address waits.
- The pool does not grow after ready while the stream holds all the peers
  it may.
- A failed check no longer disconnects the peer that sent the last block.
  When the piece passes, every block whose SHA-1 digest differs names its
  sender and its circuit:
  - the circuit is removed and a new one opened;
  - the sender gets a strike;
  - a second strike through a different circuit bans its IP, for the
    torrent, while the process lives.
- The digests of at most 8 failed pieces are kept. Blocks are 16 KiB
  (`CHUNK_SIZE`).
- Every change to the vendored librqbit is listed in
  `rvah-tor/vendor/UPSTREAM.md` with the prefix `engine:`.
- Committed files hold no info hashes, hostnames, IPs or personal names.
- Host builds:

  ```
  RUSTFLAGS="-C link-arg=-fuse-ld=mold" CARGO_TARGET_DIR=/mnt/vrdata/rvah-tor-target
  ```

  Device builds:

  ```
  RUSTFLAGS="" ANDROID_NDK_HOME=/home/david/Unity/Hub/Editor/6000.3.25f1/Editor/Data/PlaybackEngines/AndroidPlayer/NDK cargo ndk -t armeabi-v7a --platform 30 build --release -p <crate>
  ```
- adb: always `-s <serial>`. Never the Quest.

## Review Focus

1. **An address that keeps answering while every place is full** (a big
   swarm at its limit). It must not be dialled more than once per free
   place, nor more often than every 10 s. Pinned in Task 3:
   `an_answer_is_not_redialled_while_no_place_is_free`.
2. **Ready that comes while most peers have no measured speed.** Peers of
   unknown speed go first, but a circuit whose peers are all unknown still
   keeps one. Pinned in Task 4: `a_circuit_of_unknown_peers_keeps_one`.
3. **A pool that shrinks to four and grows back while the stream holds its
   32.** It must not take a growth step that cannot add peers, or growth
   stops for good. Pinned in Task 5:
   `a_full_stream_does_not_grow_the_pool`.
4. **A piece that fails twice before it passes.** Both failed copies are
   compared, and a sender whose two bad blocks came through one circuit is
   not banned. Pinned in Task 6:
   `two_failed_copies_are_both_compared` and
   `a_second_strike_through_the_same_circuit_does_not_ban`.
5. **The trim when circuits do not divide the limit** (20 circuits, share
   2). It must keep exactly the limit, not 40. Pinned in Task 4:
   `the_limit_holds_when_circuits_do_not_divide_it`.

---

## Phase 1: counters, and answered addresses dialled again soon

### Task 1: Peer counters, from the engine to the command line

**Files:**
- Create: `rvah-tor/vendor/librqbit/src/peer_policy.rs`
- Modify:
  - `rvah-tor/vendor/librqbit/src/lib.rs` (module, `pub use PeerPolicyStats`)
  - `rvah-tor/vendor/librqbit/src/torrent_state/mod.rs`: a
    `peer_policy: PeerPolicyCounters` field on `ManagedTorrentShared`, and
    `ManagedTorrent::peer_policy_stats`
  - `rvah-tor/core/src/api.rs` (`StreamStatus`)
  - `rvah-tor/core/src/engine.rs` (fill the status)
  - `rvah-tor/cli/src/timings.rs` (struct literal)
  - `rvah-tor/cli/src/main.rs` (the final line)
- Test: `rvah-tor/core/src/api.rs` (`stream_status_json_is_pinned`)

**Interfaces:**
- Produces:
  - `librqbit::PeerPolicyStats { answers_turned_away: u64, answers_dialled_again: u64, peers_let_go: u64, failed_checks: u64, peers_struck: u64, peers_banned: u64, circuits_replaced: u64 }`, deriving `Clone, Copy, Debug, Default, PartialEq, Eq`.
  - `pub(crate) struct PeerPolicyCounters`: one `AtomicU64` per field,
    with `fn snapshot(&self) -> PeerPolicyStats` and one `fn add_<field>(&self)`
    per field.
  - `ManagedTorrent::peer_policy_stats(&self) -> PeerPolicyStats`.
  - `StreamStatus` gains these fields, each `#[serde(default)]`:
    - `peers_at_ready: u32`
    - `peers_let_go: u64`
    - `answers_turned_away: u64`
    - `answers_dialled_again: u64`
    - `failed_checks: u64`
    - `peers_struck: u64`
    - `peers_banned: u64`
    - `circuits_replaced_for_bad_blocks: u64`
  - The CLI's final line gains `"peers": {"at_ready", "let_go",
    "turned_away", "dialled_again", "failed_checks", "struck", "banned",
    "circuits_replaced"}`.

- [ ] **Step 1: Write the failing test.** Add the eight new keys, all `0`,
  to the expected JSON of `stream_status_json_is_pinned`.
- [ ] **Step 2: Run it and watch it fail.**
  Run: `cargo test -p rvah-tor --lib api::tests::stream_status_json_is_pinned`
  Expected: FAIL, the JSON lacks the new keys.
- [ ] **Step 3: Implement.** Add `PeerPolicyCounters` and
  `PeerPolicyStats`, the fields, `peer_policy_stats`, and the engine's fill
  in its `Phase::Chosen` branch. `peers_at_ready` comes from the stream and
  is 0 until Task 5. Add the CLI's `peers` object.
- [ ] **Step 4: Run the suites.**
  Run: `cargo test -p rvah-tor -p rvah-tor-cli`
  Expected: PASS.
- [ ] **Step 5: Commit:** `engine: peer counters in the status and the CLI's final line`.

### Task 2: Tunnel limits, and leases for addresses known to answer

**Files:**
- Modify: `rvah-tor/vendor/librqbit/src/tunnels.rs`
- Test: `rvah-tor/vendor/librqbit/src/tunnels.rs` (`mod tests`)

**Interfaces:**
- Produces:
  - `TunnelPool::set_limits(&self, share: Option<usize>, stream: Option<usize>)`
    - `share` replaces the per-tunnel cap for new peers; `None` restores
      the cap given at construction.
    - `stream` caps the live peers summed over all tunnels; `None` means no
      cap.
    - It notifies `changed`. The limits live with the table (under its
      mutex), not in the immutable `cap` field.
  - `TunnelPool::assign_known(&self, addr: SocketAddr) -> Option<TunnelLease>`
    - A tunnel qualifies when `live + known < cap now`. With a stream cap,
      also `total live + total known < stream`.
    - Picks the fewest `live + connecting + known`, ties to the lowest id.
    - The lease counts in a new `known` counter, not in `connecting`.
  - `TunnelPool::assign` (addresses never tried) is as today, but it
    refuses while `total live >= stream`.
  - `TunnelLease::connected(&mut self) -> bool` returns `false` (turn
    away) when the tunnel holds its cap now or the stream holds its cap.
    Otherwise the lease moves to `live` (from `known` or `connecting`).
  - `TunnelPool::owner(&self, addr: SocketAddr) -> Option<TunnelId>`
  - `TunnelPool::live_total(&self) -> usize`
  - `TunnelPool::full(&self) -> bool`: a stream cap is set and
    `total live >= it`.
  - `TunnelStats` gains `known_peers: u32`.

- [ ] **Step 1: Write the failing tests** in `tunnels.rs`:
  - `a_known_address_takes_a_free_place_and_no_more`
    - Setup: `TunnelPool::new(Some(2), Some(5))`, one tunnel, one lease
      `connected()`.
    - Assert: `assign_known(a)` is `Some` and `assign_known(b)` is `None`.
  - `the_stream_cap_turns_away_an_answer_when_full`
    - Setup: cap 6, attempts 32, two tunnels, `set_limits(None, Some(1))`.
    - Assert: `x = assign(1)` and `y = assign(2)` are both `Some`;
      `x.connected()` is `true`; `y.connected()` is `false`; `assign(3)` is
      `None`; `full()` is `true`.
  - `a_smaller_share_limits_new_peers_only`
    - Setup: cap 6, three live peers on tunnel a, then
      `set_limits(Some(1), None)`.
    - Assert: a still has 3 live (`stats()`); a new `assign` goes to
      tunnel b; once b holds one live peer, `assign` is `None`.
  - `known_leases_count_against_the_stream_cap`
    - Setup: `set_limits(None, Some(2))`, one live peer.
    - Assert: `assign_known(a)` is `Some`; `assign_known(b)` is `None`.
- [ ] **Step 2: Run them and watch them fail.**
  Run: `cargo test -p librqbit --lib tunnels::`
  Expected: compile errors for `set_limits`, `assign_known` and `full`.
- [ ] **Step 3: Implement** as in Interfaces. Today's tests must still
  pass unchanged.
- [ ] **Step 4: Run the tests.** `cargo test -p librqbit --lib tunnels::`.
  Expected: PASS (old and new).
- [ ] **Step 5: Commit:** `engine: tunnel limits for the stream, and places for addresses known to answer`.

### Task 3: Turned away without an error; the dial loop serves known addresses first

**Files:**
- Create: `rvah-tor/vendor/librqbit/src/known_queue.rs`
- Modify:
  - `rvah-tor/vendor/librqbit/src/torrent_state/live/peer/mod.rs`
    (`Release`, and `Peer.release`)
  - `rvah-tor/vendor/librqbit/src/torrent_state/live/mod.rs` (`KNOWN_WAIT`,
    a `known: KnownQueue` field, `on_connected`, `on_peer_died`,
    `task_peer_adder`)
- Test:
  - `rvah-tor/vendor/librqbit/src/known_queue.rs` (`mod tests`)
  - `rvah-tor/vendor/librqbit/src/tests/e2e_tunnels.rs`

**Interfaces:**
- Consumes: `assign_known`, `connected`, `set_limits` (Task 2), and
  `PeerPolicyCounters` (Task 1).
- Produces:
  - `pub(crate) enum Release { TurnedAway, LetGo }` and
    `Peer.release: Option<Release>`.
  - `pub(crate) struct KnownQueue` with:
    - `push(&self, addr: SocketAddr, why: Release)`
    - `pop(&self) -> Option<SocketAddr>` (all `TurnedAway` before any
      `LetGo`; first in, first out within each)
    - `is_empty(&self) -> bool`
    - `remove(&self, addr: SocketAddr)`
    - `notify: tokio::sync::Notify`
  - `const KNOWN_WAIT: Duration = Duration::from_secs(10)`.
- Behaviour:
  - **`on_connected`, when the lease is turned away:**
    - set `release = Some(TurnedAway)` through `peers.with_peer_mut`;
    - count `answers_turned_away`;
    - send the disconnect as today.
  - **`on_peer_died`, when `release` is `Some(why)`** (take it):
    - the error is not counted and no backoff is drawn;
    - the state goes to `Queued`;
    - a task sleeps `KNOWN_WAIT` and then calls `known.push(addr, why)`.
  - **`task_peer_adder`:**
    - First, while `known` holds an address and `assign_known` gives a
      lease, dial it. Count `answers_dialled_again`, and pass the lease to
      `task_manage_outgoing_peer`.
    - Then wait, biased, on `known.notify`, `tunnels.changed` and, only
      while `known.is_empty()`, `peer_queue_rx.recv()`.
    - An address never tried keeps today's checks and today's wait for
      room.

- [ ] **Step 1: Write the failing tests.**
  - `known_queue::tests::turned_away_comes_before_let_go_and_each_is_first_in_first_out`
    - Push `(a, LetGo)`, `(b, TurnedAway)`, `(c, LetGo)`, `(d, TurnedAway)`.
    - Assert the pops are `b, d, a, c`, then `None`.
  - `tests::e2e_tunnels::an_answer_turned_away_is_dialled_again_once_a_place_frees`
    - Setup: two seeder sessions. The leecher has one tunnel,
      `peers_per_tunnel: Some(1)`, `attempts_per_tunnel: Some(32)`, and
      both seeders as `initial_peers`.
    - Wait until one live peer and `answers_turned_away == 1`. Then add a
      second tunnel.
    - Assert within 15 s: two live peers, `answers_dialled_again == 1`, and
      no error counted for the turned-away address.
  - `tests::e2e_tunnels::an_answer_is_not_redialled_while_no_place_is_free`
    - Setup: as above, but no second tunnel is added.
    - Assert for 20 s: `answers_dialled_again == 0`, and the custom
      connector saw at most one connect to the turned-away address after
      its first.
- [ ] **Step 2: Run them and watch them fail.**
  Run: `cargo test -p librqbit --lib known_queue:: tests::e2e_tunnels::`
  Expected: compile errors for `KnownQueue`, then e2e failures. Today the
  address comes back only after 10 s or more of backoff, and is counted as
  an error.
- [ ] **Step 3: Implement** as in Interfaces.
- [ ] **Step 4: Run the librqbit, core and CLI suites.**
  Run: `cargo test -p librqbit -p rvah-tor -p rvah-tor-cli > <workspace>/t3.log 2>&1; tail -30 <workspace>/t3.log`
  Expected: all pass. The known flaky
  `a_blocked_read_still_tells_the_scheduler_how_short_the_player_is` may
  fail once; rerun it alone before calling it flaky.
- [ ] **Step 5: Commit:** `engine: a peer turned away is dialled again after 10 s, before untried addresses`.
  Add the `engine:` lines to `vendor/UPSTREAM.md` for Tasks 2 and 3.

**Phase 1 gate:** run the full suites; a fresh review of
`rvah-tor..HEAD`; one fix pass; then fast-forward `rvah-tor` to this
branch.

## Phase 2: at most 32 peers after ready

### Task 4: Choosing whom to let go, and letting go

**Files:**
- Create: `rvah-tor/vendor/librqbit/src/trim.rs`
- Modify:
  - `rvah-tor/vendor/librqbit/src/torrent_state/mod.rs`
    (`set_peer_limits`, `trim_peers`)
  - `rvah-tor/vendor/librqbit/src/torrent_state/live/mod.rs`
    (`TorrentStateLive::trim_peers`)
- Test:
  - `rvah-tor/vendor/librqbit/src/trim.rs` (`mod tests`)
  - `rvah-tor/vendor/librqbit/src/tests/e2e_tunnels.rs`

**Interfaces:**
- Consumes:
  - `Release::LetGo` and `KnownQueue` (Task 3);
  - `set_limits`, `owner` (Task 2);
  - `Urgent::peer_speed`.
- Produces:
  - `pub(crate) struct TrimPeer { pub addr: PeerHandle, pub tunnel: Option<TunnelId>, pub speed: Option<f64>, pub sole_holder: bool }`
  - `pub(crate) fn choose_let_go(peers: &[TrimPeer], share: usize, limit: usize) -> Vec<PeerHandle>`. The algorithm:
    1. If `peers.len() <= limit`, return nothing.
    2. Within each tunnel (a `None` tunnel is a group of its own), rank the
       peers by speed, fastest first. Unknown speeds rank last; ties go by
       address.
    3. The eligible peers are those ranked within the `share`.
    4. Order the eligible peers by (rank, then speed descending with
       unknown last, then address).
    5. Keep the first `limit` of that order, plus every `sole_holder`.
       Everyone else is let go.
  - `ManagedTorrent::set_peer_limits(&self, share: Option<usize>, stream: Option<usize>)`
    calls `tunnels.set_limits`.
  - `ManagedTorrent::trim_peers(&self) -> usize`: the number let go.
    - Build a `TrimPeer` for each live peer. The tunnel comes from
      `owner`, the speed from `peer_speed`.
    - `sole_holder` means the peer alone, among live peers, holds a
      scheduled piece not yet held.
    - For each peer chosen: set `release = Some(LetGo)`, send the
      disconnect, and count `peers_let_go`.

- [ ] **Step 1: Write the failing tests** in `trim.rs`:
  - `nothing_is_let_go_at_or_below_the_limit`: 3 peers, limit 3. Assert
    the result is empty.
  - `each_circuit_keeps_its_fastest_up_to_the_share`: 4 tunnels × 3 peers
    of known speeds, share 1, limit 4. Assert exactly the 8 slower are let
    go.
  - `a_circuit_of_unknown_peers_keeps_one`: tunnel a has 2 peers of
    unknown speed; tunnels b and c have 2 known each. Share 1, limit 3.
    Assert one of a's is kept.
  - `a_sole_holder_is_never_let_go`: 3 peers on one tunnel, the slowest a
    sole holder, share 1, limit 1. Assert it is kept together with the
    fastest.
  - `the_limit_holds_when_circuits_do_not_divide_it`: 20 tunnels × 3
    peers, share 2, limit 32. Assert exactly 32 are kept: all 20 fastest,
    plus the 12 fastest seconds.
  - `tests::e2e_tunnels::trimming_lets_go_of_the_slowest_and_keeps_them_waiting`
    - Setup: three seeders, two tunnels with room for 6. Once three are
      live, call `set_peer_limits(Some(1), Some(1))` and `trim_peers()`.
    - Assert: it returns 2; within 5 s one peer is live; `peers_let_go == 2`.
    - For 15 s after: `answers_dialled_again == 0`, since the stream is
      full.
- [ ] **Step 2: Run them and watch them fail.**
  Run: `cargo test -p librqbit --lib trim:: tests::e2e_tunnels::trimming`
  Expected: compile errors.
- [ ] **Step 3: Implement** as in Interfaces.
- [ ] **Step 4: Run the tests.** Same command; expected PASS.
- [ ] **Step 5: Commit:** `engine: the trim keeps each circuit's fastest peers up to the stream's limit`.

### Task 5: The engine applies the limit at ready; the pool holds growth while full

**Files:**
- Modify:
  - `rvah-tor/core/src/engine.rs`:
    - `STREAM_PEERS`, `peer_share`, `Engine::set_stream_peers`;
    - the stream's `stream_peers`, `peers_at_ready` and `circuits_seen`;
    - in the pool loop: limits and trim at the first ready, the share
      updated when the circuit count changes, `peers_full` passed to the
      pool.
  - `rvah-tor/core/src/pool.rs` (a `peers_full: bool` parameter on `tick`)
  - `rvah-tor/core/tests/support/mod.rs` (`Swarm::add_seeder`)
- Test:
  - `rvah-tor/core/src/pool.rs`
  - `rvah-tor/core/src/engine.rs` (`mod tests`)
  - `rvah-tor/core/tests/local_swarm.rs`

**Interfaces:**
- Consumes: `set_peer_limits`, `trim_peers` (Task 4) and `TunnelPool::full`,
  through a new `ManagedTorrent::peers_full(&self) -> bool`.
- Produces:
  - `const STREAM_PEERS: usize = 32;`
  - `fn peer_share(limit: usize, circuits: usize) -> usize`:
    `ceil(limit / max(circuits, 1))` clamped to `1..=2`.
  - `Engine::set_stream_peers(&self, peers: Option<u32>)`. `None` means
    `STREAM_PEERS`. It applies to streams prepared from now on, like
    `set_pool`.
  - `Pool::tick(…, spare_work: bool, peers_full: bool)`: the growth
    branch is skipped while `peers_full`.
  - `Swarm::add_seeder(&self) -> SocketAddr`: one more session seeding
    the same torrent, from the same generated files.

- [ ] **Step 1: Write the failing tests.**
  - `pool::tests::a_full_stream_does_not_grow_the_pool`
    - Setup: four tunnels, behind for 16 s.
    - Assert: with `peers_full = true`, no `Action::Open`; with `false`,
      `Open(4)`.
  - `engine::tests::the_share_is_one_at_32_circuits_and_two_at_16_or_fewer`
    - `peer_share(32, 32) == 1`
    - `peer_share(32, 16) == 2`
    - `peer_share(32, 20) == 2`
    - `peer_share(32, 4) == 2`
    - `peer_share(1, 2) == 1`
  - `local_swarm::a_small_swarm_loses_no_peer_at_ready`
    - Setup: one seeder.
    - Assert at `Ready`: `peers_at_ready == 1` and `peers_let_go == 0`.
  - `local_swarm::the_stream_holds_its_limit_after_ready`
    - Setup: two seeders (`add_seeder`, `LoopbackTransport::naming`), and
      `set_stream_peers(Some(1))`.
    - Assert, after `Ready`: `peers_live <= 1` at every status read for
      5 s, and the file reads whole (`sha256`).
- [ ] **Step 2: Run them and watch them fail.**
  Run: `cargo test -p rvah-tor` (the four tests by name).
  Expected: compile errors, then failures.
- [ ] **Step 3: Implement** as in Interfaces.
  - At the first `ready` in the pool loop: `set_peer_limits(Some(share),
    Some(limit))`, then `trim_peers()`; store `peers_at_ready`.
  - Afterwards, when the tunnel count changes, call
    `set_peer_limits(Some(share), Some(limit))` with the new share.
- [ ] **Step 4: Run the suites.**
  Run: `cargo test -p librqbit -p rvah-tor -p rvah-tor-cli > <workspace>/t5.log 2>&1; tail -30 <workspace>/t5.log`
  Expected: all pass.
- [ ] **Step 5: Commit:** `engine: at most 32 peers after ready; the pool does not grow while the stream is full`.
  Add the `engine:` line to `vendor/UPSTREAM.md` for Task 4.

**Phase 2 gate:** as for phase 1.

## Phase 3: the blame by comparison

### Task 6: The ledger, the digests, and each block's sender and circuit

**Files:**
- Create: `rvah-tor/vendor/librqbit/src/smart_ban.rs`
- Modify:
  - `rvah-tor/vendor/librqbit/src/urgent.rs`: `Block.winner_tunnel`;
    `won` takes the tunnel; `hash_failed` returns the senders.
  - `rvah-tor/vendor/librqbit/src/file_ops.rs` (`block_digests`)
- Test:
  - `rvah-tor/vendor/librqbit/src/smart_ban.rs` (`mod tests`)
  - `rvah-tor/vendor/librqbit/src/urgent.rs` (`mod tests`)

**Interfaces:**
- Produces:
  - `pub(crate) struct BlockSender { pub block: u32, pub peer: PeerHandle, pub tunnel: Option<TunnelId> }`
  - `Urgent::hash_failed(&mut self, id: u32) -> Vec<BlockSender>`: every
    block with a recorded winner, in block order. What it resets is
    unchanged.
    - In the normal arrival path, the winner's tunnel is the removed
      attempt's tunnel.
    - In the path for a dropped request, the tunnel is `None`.
  - `smart_ban::digests_of(piece: &[u8]) -> Vec<[u8; 20]>`: the SHA-1 of
    each `CHUNK_SIZE` slice; the last may be short.
  - `FileOps::block_digests(&self, piece: ValidPieceIndex) -> anyhow::Result<Vec<[u8; 20]>>`:
    `read_piece`, then `digests_of`.
  - `smart_ban::Record { pub block: u32, pub digest: [u8; 20], pub peer: PeerHandle, pub tunnel: Option<TunnelId> }`
  - `smart_ban::Suspects`, with `const MAX_FAILED_PIECES: usize = 8`:
    - `failed(&mut self, piece: u32, records: Vec<Record>)` stores one
      failed copy. The oldest piece is dropped past 8.
    - `contains(&self, piece: u32) -> bool`
    - `passed(&mut self, piece: u32, digests: &[[u8; 20]]) -> Vec<(PeerHandle, Option<TunnelId>)>`
      returns, for each failed copy kept, each sender of a block whose
      digest differs, once per copy. Then it forgets the piece.
  - `smart_ban::Strikes`:
    - `strike(&mut self, peer: PeerHandle, tunnel: Option<TunnelId>) -> Verdict`
      returns `Verdict::Banned` when the peer has an earlier strike through
      a different, known tunnel, and `Verdict::Struck` otherwise.
    - `is_banned(&self, ip: IpAddr) -> bool`

- [ ] **Step 1: Write the failing tests** in `smart_ban.rs`:
  - `a_block_that_differs_names_its_sender`
  - `a_block_that_matches_clears_its_sender`
  - `one_strike_per_sender_per_failed_copy`: two bad blocks from one
    sender give one entry.
  - `two_failed_copies_are_both_compared`
  - `the_ninth_failed_piece_drops_the_oldest`
  - `a_second_strike_through_another_circuit_bans`
  - `a_second_strike_through_the_same_circuit_does_not_ban`
  - `a_strike_with_no_known_circuit_does_not_ban`
  - `a_ban_is_by_ip`: the same IP on another port is banned.
  - `digests_of_hashes_each_16_kib_block`: 40 KiB in gives three digests,
    equal to the SHA-1 of 0..16 Ki, 16..32 Ki and 32..40 Ki.

  And in `urgent.rs`:
  - `hash_failed_reports_each_blocks_sender_and_tunnel`: two peers on
    tunnels 1 and 2 each win one block of a two-block piece. Assert
    `hash_failed` gives both, with their tunnels.
- [ ] **Step 2: Run them and watch them fail.**
  Run: `cargo test -p librqbit --lib smart_ban:: urgent::tests::hash_failed`
  Expected: compile errors.
- [ ] **Step 3: Implement** as in Interfaces.
- [ ] **Step 4: Run the tests.** Same command; expected PASS. Then run
  `cargo test -p librqbit --lib urgent::` and expect PASS: the old
  `hash_failed` callers are adapted.
- [ ] **Step 5: Commit:** `engine: a ledger of failed pieces and strikes, and each block's circuit`.

### Task 7: Strikes, bans and replaced circuits, in the engine

**Files:**
- Modify:
  - `rvah-tor/vendor/librqbit/src/torrent_state/live/mod.rs`:
    - `write_to_disk`'s failure and success paths;
    - `suspects`, `strikes` and `replaced` fields;
    - banned IPs skipped in `task_peer_adder`;
    - a banned peer ends as `NotNeeded` and is dropped from `known`.
  - `rvah-tor/vendor/librqbit/src/torrent_state/mod.rs`
    (`take_replaced_circuits`)
  - `rvah-tor/core/src/engine.rs`: reopen the circuits; fill the strike
    counters.
  - `rvah-tor/core/tests/support/mod.rs` (`LoopbackTransport::spoiling`)
- Test: `rvah-tor/core/tests/local_swarm.rs`

**Interfaces:**
- Consumes: everything in Task 6, `KnownQueue::remove` (Task 3), and
  `PeerPolicyCounters` (Task 1).
- Produces:
  - `ManagedTorrent::take_replaced_circuits(&self) -> usize`: how many
    tunnels the engine removed for bad blocks since the last call.
  - `LoopbackTransport::spoiling(peers: Vec<SocketAddr>, spoiler: SocketAddr) -> Arc<LoopbackTransport>`.
    It names `peers`. On each connection to `spoiler` it parses the peer
    wire messages it reads and flips the first byte of the block in the
    first copy of each `(index, begin)` piece message on that connection.
- Behaviour:
  - **A failed check:**
    1. Count `failed_checks`.
    2. Find the senders:
       - for a scheduled piece, `urgent.hash_failed`;
       - for a piece fetched whole, every block is `(addr, this handler's
         tunnel)`.
    3. Read `block_digests` before the piece is marked failed. The
       `disk_writes` lock is held throughout.
    4. Call `suspects.failed` and mark the piece failed.
    5. Return `Ok(())`: no disconnect.
  - **A passing piece that `suspects` holds:** compute `block_digests`;
    for each sender from `passed`:
    1. count `peers_struck`;
    2. call `strikes.strike`;
    3. if its tunnel is still in the pool, remove it, add 1 to
       `replaced`, and count `circuits_replaced`;
    4. on `Banned`: count `peers_banned`, disconnect the peer, and
       `known.remove` its address.
  - **The engine,** on every pool tick: `for _ in 0..take_replaced_circuits() { add_tunnel(spec) }`.

- [ ] **Step 1: Write the failing test.**
  `local_swarm::a_peer_that_spoils_blocks_is_struck_then_banned_and_the_film_arrives_whole`
  - Setup: three seeders (`Swarm::new(32 << 20)` and two `add_seeder`),
    `spoiling` with one of them, and the whole file read through the
    engine.
  - Assert:
    - the bytes read match `swarm.sha256()`;
    - `failed_checks >= 1`;
    - `peers_banned == 1`;
    - `circuits_replaced_for_bad_blocks >= 2`.
- [ ] **Step 2: Run it and watch it fail.**
  Run: `cargo test -p rvah-tor --test local_swarm a_peer_that_spoils`
  Expected: FAIL. Today the counters stay 0, and the peer that completes a
  bad piece is disconnected instead.
- [ ] **Step 3: Implement** as in Behaviour.
- [ ] **Step 4: Run the suites.**
  Run: `cargo test -p librqbit -p rvah-tor -p rvah-tor-cli -p rvah-tor-ffi > <workspace>/t7.log 2>&1; tail -30 <workspace>/t7.log`
  Expected: all pass.
- [ ] **Step 5: Commit:** `engine: a bad block strikes its sender and replaces its circuit; a second strike bans`.
  Add the `engine:` lines to `vendor/UPSTREAM.md` for Tasks 6 and 7.

**Phase 3 gate:** as for phase 1.

## Task 8: Measure on the Shield, audit, and build for the TVs

No code. Every result goes into
`rvah-tor/docs/measurements/2026-12-shield-peers.md`, linked from
`validation.md`.

- [ ] **Step 1: Build the two command lines for the Shield.**
  - Today's: the existing `rvah-tor-cli-anyfile` (`39f0407` with the
    any-file line).
  - The new one: merged `rvah-tor`, plus the same any-file line in
    `core/src/pick.rs` (not committed). Restore the source with
    `git checkout` right after copying the binary out.
- [ ] **Step 2: Run paired series on the Shield, with Stay awake on**
  (set back at the end), with the Ubuntu ISO's hash and the test films'
  hashes on the command line only:
  - top speed, 180 s, 3 rounds;
  - playback at 40 Mbit/s (120 s behind a 30 s buffer), 3 rounds, noting
    the seconds just after ready (the trim drops what about 170 peers had
    in flight);
  - playback at 25 Mbit/s and at 40 Mbit/s for 10 minutes each, 1 round:
    the pool shrinks and grows again, which the review of phase 2 found
    could leave a stream on eight peers;
  - Tears of Steel and Sintel, 5 rounds each.

  Expected, from the design's Measuring:
  - ≥ 6 MiB/s, ≤ 5 % thrown away, 20 live peers within 12 s;
  - ≤ 15 s lost at 40 Mbit/s, ready ≤ today's + 2 s;
  - ≤ 15 s lost in the 10 minutes;
  - test films unchanged.
- [ ] **Step 3: Run the leak audit on the desktop** with the new CLI:
  `scripts/leakcheck.py enp6s0 HASH --runtime-s N --binary BINARY`, and
  its negative control `--plant-leak`.
- [ ] **Step 4: Build for the TVs.** Rebuild the FFI's `jniLibs`
  (armeabi-v7a and arm64-v8a) and the companion APK. Install it with
  `adb -s` on the Chromecast and the Shield.
- [ ] **Step 5: The Fire TV,** if the second machine answers over ssh. It is
  reachable only from there, as in `2026-11-firetv.md`. Run one top-speed
  and one playback run of a test film for each build. Otherwise, record it
  as not measured.
- [ ] **Step 6: Commit** the note, the design's status and
  `validation.md`: `docs: fewer, faster peers measured on the Shield`.
