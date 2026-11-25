# rvah-tor: the round trip, and the pinned pieces in the scheduler: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close the two open points behind the missed waste gate: the block scheduler learns each peer's round trip and stops mistaking it for slowness, and the pinned head and tail are fetched by the scheduler instead of whole.

**Architecture:** `vendor/librqbit/src/urgent.rs` keeps, per peer, the shortest time it has taken to answer a request (its round trip). What a peer may hold is its allowance in seconds or twice its round trip, whichever is more; an answer is late only once it could have arrived. `core` then puts the pinned pieces into the schedule after the near zone, so that nothing in the window is fetched by the engine's whole-piece logic.

**Tech Stack:** Rust; the vendored `librqbit` 9.1.0 (`rvah-tor/vendor/librqbit`), `rvah-tor/core`, the measuring scripts in `rvah-tor/scripts`.

**Spec:** `docs/superpowers/specs/2026-11-24-rvah-tor-high-bitrate-design.md`, section "Open", first two points; the owner's decision of 2026-11-25 to keep the softened focus rule.

## Global Constraints

- The repository is public: no hostnames, addresses, keys, personal names, site names or info hashes in code, tests, fixtures, logs, docs or commit messages. Live runs take hashes on the command line only.
- Nothing leaves the device except through Tor. The leak audit and its negative control pass on the final build.
- Gates (from the spec): ready within 60 s; no stall at the film's own bitrate; waste under 15 % of what is read at the film's own bitrate; 3x without a stall.
- The Shield is never woken and never sent input. Nothing is installed on any device.
- `master` is not touched and nothing is pushed.
- Build: `CARGO_TARGET_DIR=/mnt/vrdata/rvah-tor-target RUSTFLAGS="-C link-arg=-fuse-ld=mold"`, in `rvah-tor/`.

## Review Focus

- A peer far away that is also slow (its best answer takes seconds because it sends slowly, not because it is far): it must not be allowed to hold more near work of a starving stream than it could before.
- A peer whose first answer came back sooner than its real round trip (an answer to an earlier, cancelled request for the same block): its round trip must not be learned from that.
- A peer that stalls with a deep queue: the requests asked of it within its last round trip are found late one round trip later than the older ones; the older ones must still be found at once.
- A film whose read-ahead already contains the head or the tail (a short file, or playing near the end): no piece may appear twice in the schedule.
- A seek away from the start before the pinned pieces are held: they stay in the schedule, after the near zone of the new position.

---

### Task 1: The scheduler learns a peer's round trip and plans with it

**Files:**
- Modify: `rvah-tor/vendor/librqbit/src/urgent.rs`

**Interfaces:**
- Produces (private to the file): `Speed.lag: Option<Duration>`, the shortest time from a request to its answer; constants `FAR_QUEUE: f64 = 2.0` (round trips of work a peer may hold) and `FAR_SPARE: f64 = 1.5` (round trips within which it still has room to spare). No signature of `Urgent` changes.

- [ ] **Step 1: failing tests** (in `mod tests`), each simulating a peer `L` away by delivering what was asked at `t` at `t + L` with `note_arrival` followed by `arrive`:
  - `a_peer_far_away_is_asked_for_more_with_every_round_trip`: Starving, one peer 1.5 s away with capacity to spare. Rounds of "ask all it is given, deliver all 1.5 s later": 2 blocks in the first round, and at least 4, 8 and 16 in the next three.
  - `a_peer_far_away_that_cannot_keep_up_holds_twice_its_round_trip`: the same peer, saturated at 256 KiB/s (answers queue): asked at most 2 × 1.5 s × 256 KiB/s of work (48 blocks), not more.
  - `an_answer_is_not_late_before_it_could_have_arrived`: Starving; peer 1, 1.5 s away, known, takes a near block at `t`; peer 2 (proven, room, another tunnel) asks at `t + 600 ms` and gets a first request, not a copy; at `t + 1.5 s + 800 ms`, with nothing from peer 1, it gets the copy.
  - `a_peer_whose_requests_were_taken_away_within_its_round_trip_keeps_its_speed`: its requests are all answered by others 500 ms after it was asked; asked again with nothing outstanding it is still of known speed (`Room.quick` shows as a second request being admitted past the unknown depth).
  - `a_slow_peer_nearby_is_not_given_more_for_its_long_answers`: 16 KiB/s, answers take 1 s a block: while Starving it holds what it held before (the existing test `while_starving_a_near_block_needs_a_shorter_queue` keeps passing, and with a learned round trip of 1 s it is admitted at most 2 blocks).
- [ ] **Step 2: run them**: `cargo test -p librqbit --lib urgent::tests` — the first four fail, the fifth passes or fails by one block (record which).
- [ ] **Step 3: implement.** `arrive` records `now - attempt.since` into `Speed.lag` (minimum), skipping an attempt whose block had a retired request of the same peer when it was asked. `admit`: `far = (FAR_QUEUE * lag).min(timeout)`; admitted while `queue_s <= QUEUE_S.max(far)`; `near` while not starving or `queue_s <= QUICK_QUEUE_S.max(far)`; `quick` while `queue_s <= QUICK_QUEUE_S.max(FAR_SPARE * lag)`; `wait = queue_s.max(lag)`. With nothing outstanding, a peer is back on trial only when it was silent for its round trip and then its quiet limit. `judge`: silence counts from the later of the peer's last arrival and `attempt.since + lag`. `Speed::current`: only silence beyond the round trip counts against a peer. `proven_at_work`: delivered within a second or two round trips.
- [ ] **Step 4: run** `cargo test -p librqbit --lib` — all pass (157 before, plus the new ones).
- [ ] **Step 5: commit** `engine: the scheduler learns a peer's round trip and plans with it`.

### Task 2: The pinned head and tail go through the scheduler

**Files:**
- Modify: `rvah-tor/core/src/window.rs`, `rvah-tor/core/src/engine.rs`
- Test: `rvah-tor/core/src/window.rs` (unit), `rvah-tor/core/tests/local_swarm.rs`

**Interfaces:**
- Produces: `window::scheduled(plan: &Plan, pins: &[Range<u32>], staged: &[u32]) -> (Vec<u32>, usize, usize)`: the pieces in the order they are fetched (read-ahead, with the pinned pieces that are not in it placed after the near zone, then the staged pieces), the size of the near zone, and the number of spare pieces at the end.
- Consumes: `Layout::pins()`, `Plan`, `librqbit::UrgentConfig`.

- [ ] **Step 1: failing tests.**
  - `window::tests::the_pinned_pieces_are_scheduled_after_the_near_zone`: read-ahead `10..40` with near 5, pins `0..8` and `92..100`, staged `[50, 51]` → pieces `10..15, 0..8, 92..100, 15..40, 50, 51`, near 5, spare 2.
  - `window::tests::a_pinned_piece_inside_the_read_ahead_is_scheduled_once`: read-ahead `0..30`, pins `0..8` and `92..100` → `0..near, 92..100, near..30`.
  - `local_swarm::nothing_in_the_window_is_fetched_whole`: a start on the local swarm with a tail far from the read-ahead; once every pinned piece is held, the engine has sent no request outside the schedule (a new counter `unscheduled_requests` in the scheduler's stats, surfaced in `Status`).
- [ ] **Step 2: run**: the unit tests fail to compile (no `scheduled`), the swarm test fails with a non-zero count.
- [ ] **Step 3: implement** `scheduled`, use it in `engine::schedule`, count requests sent by the whole-piece path in the engine (`UrgentStats.unscheduled_requests`).
- [ ] **Step 4: run** the whole companion suite and the engine suite. `a_stream_that_is_short_builds_its_read_ahead_when_it_has_capacity_to_spare` must pass: it is the test that failed when this change was tried without Task 1.
- [ ] **Step 5: commit** `rvah-tor: the pinned head and tail are fetched by the scheduler`.

### Task 3: What circuits' round trips look like

- [ ] **Step 1:** a temporary build that prints, for every answered request, the peer, the answer time, the peer's learned round trip and what it had outstanding. Eight starts through Tor (pool of 8, 45 s played). Sources restored straight after the binary is copied out.
- [ ] **Step 2:** from the output: the spread of round trips over peers, and how far answers at shallow depth run over the peer's shortest. Settle from it how long after "could have arrived" an answer is late (Task 1 used half a round trip, never less than the urgency's floor), and change the constant and its test if the numbers say so.
- [ ] **Step 3: commit** only if a constant changed.

### Task 4: Measure, audit, write up

- [ ] **Step 1:** one full pass on the final build, the rows of `2026-11-high-bitrate.md` (Sintel paced and player, Tears paced and player, 3x, 6x), and a paired comparison against `e671d78` on one Tor state for the row that missed its gate (Tears, paced) and for 6x.
- [ ] **Step 2:** the leak audit and its negative control on the final build.
- [ ] **Step 3:** clippy, both Android targets build.
- [ ] **Step 4:** `rvah-tor/docs/measurements/2026-11-high-bitrate.md`, `rvah-tor/docs/validation.md`, the design's "Open" section and status, `rvah-tor/README.md`. The owner's decision on the focus rule is recorded in the design as theirs.
- [ ] **Step 5: commit**, final review, merge into `rvah-tor` locally.
