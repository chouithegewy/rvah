# RVAH plays through the companion, end to end (phase 3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A release chosen in RVAH on a TV plays through the companion app, with a start under ten seconds when Tor is running, and the failures a person will meet (a stream that dies while starting, a long pause, a companion that crashes) end somewhere sensible.

**Architecture:** The streaming add-on itself is site-neutral but is kept outside this repository; this plan is the host's half of phase 3 and the first run on a device. The host passes the title's runtime to a `debrid` add-on, so the companion can size the stream. The TV app reads a companion stream through a data source of its own that holds the provider by an unstable reference, supervises a start until the first picture as part of the release tries, and prepares a stream again when the companion gave it up during a pause. A debug-only way to play a release by its info hash makes the run repeatable without a catalogue.

**Tech Stack:** Rust (`rvah-addon-sdk`, `rvah-addon-host`, `rvah-core`, `rvah-android`), Kotlin/Compose for TV with Media3 1.11 (`android/`), the companion app (`rvah-tor/android`) as it is.

**Spec:** `docs/superpowers/specs/2026-11-23-companion-tor-streaming-design.md`: "Flow", "RVAH host changes" with its "As built" list and "Known and left for phase 3", "Streaming add-on", "Phases" 3. The review that named the open items is summarised in that list.

## Global Constraints

- The repository is public: no hostnames, IP addresses, keys, personal names, site names or info hashes in code, tests, fixtures, logs, docs or commit messages. Test hashes are made-up patterns; a live run takes its hash on the command line.
- Nothing leaves a device except through Tor: the TV app opens no connection of its own for a companion stream.
- Additive on the wire: a new optional field is left out when empty; add-ons built against the older SDK keep working unchanged.
- The start limit stays 60 s from Play to the first picture; the goal is ten.
- Companion identity (do not invent others): authority `com.rvah.tor.stream`, package `com.rvah.tor`, stream URI `content://com.rvah.tor.stream/stream/<16 lowercase hex>`.
- A release that fails for its own reasons is marked and the next is tried; what the companion cannot do for its own reasons ends the tries (`CompanionDown`), as built in phase 2.
- Commands: `cargo fmt --all -- --check`; `cargo clippy --workspace -- -D warnings`; `cargo test --workspace`; `cargo test --workspace --all-features`; per example add-on `cargo test --locked --manifest-path examples/addons/<name>/Cargo.toml`; in `android/`: `./gradlew :app:testDebugUnitTest :app:assembleDebug`.

## Review Focus

- A stream whose swarm gives the file list and then nothing: the person sees the next release start within the limit, not a player error.
- The companion's process dies while a film plays: RVAH stays up and says what happened.
- A film paused past the companion's ten minutes: Play goes on from where it was, after a wait like a start's.
- An add-on built before the runtime field existed: it still resolves releases.
- The debug way to play a release exists in debug builds only, and cannot be reached in a release build.

---

### Task 1: The title's runtime reaches a `debrid` add-on

**Files:**
- Modify: `crates/rvah-addon-sdk/src/guest.rs` (`Op::ResolveRelease`), `crates/rvah-addon-sdk/src/provider.rs` (`AddonProvider`)
- Modify: `crates/rvah-addon-host/src/runtime.rs` (`AddonOp::ResolveRelease`, the in-process dispatch)
- Modify: `crates/rvah-core/src/app.rs` (`prepare_release`), `crates/rvah-core/tests/flows.rs`
- Modify: `crates/rvah-android/src/lib.rs` (`prepare_release`)
- Modify: `crates/rvah-testkit/src/fixtures.rs` (`DebridProvider` records the runtime)
- Modify: `examples/addons/real-debrid/src/lib.rs` (the pattern gains `..`)
- Modify: `android/app/src/main/java/com/rvah/tv/Sources.kt` (`SourcesTarget.runtimeSecs`, both `prepareRelease` calls), `RvahTvApp.kt` (the details' runtime into the target), the three test fakes

**Interfaces:**
- Produces:
  - `Op::ResolveRelease { release, season, episode, runtime_secs: Option<u32> }` and the same field on `AddonOp::ResolveRelease`, both `#[serde(default, skip_serializing_if = "Option::is_none")]`.
  - `AddonProvider::resolve_release_timed(&self, ctx: &dyn HostApi, release: &Release, season: Option<u32>, episode: Option<u32>, runtime_secs: Option<u32>) -> Result<ResolveResult, AddonError>`, defaulting to `resolve_release` without the runtime; the in-process runtime calls it.
  - `AppCore::prepare_release(&mut self, debrid_id, release, season, episode, runtime_secs: Option<u32>, title, capabilities)`.
  - `AndroidCore::prepare_release(debrid_id, release, season, episode, runtime_secs: Option<u32>, title_addon_id, title_item_id, title)`; Kotlin `prepareRelease(debridId, release, season, episode, runtimeSecs, titleAddonId, titleItemId, title)`.
  - `SourcesTarget(..., val runtimeSecs: UInt? = null)`, set from `ItemDetailsRecord.runtimeSecs`.

- [ ] **Step 1: Write the failing tests.**
  - `crates/rvah-addon-host/src/runtime.rs`: `resolve_release_carries_the_runtime_when_there_is_one` (the op with `runtime_secs: Some(5400)` serializes with `"runtime_secs":5400`; with `None` the key is absent; JSON without the key decodes to `None`).
  - `crates/rvah-addon-sdk/src/guest.rs` (feature `guest`): `a_guest_reads_the_runtime_of_a_release_to_resolve` (JSON with and without the key).
  - `crates/rvah-core/tests/flows.rs`: `a_release_is_resolved_with_the_titles_runtime` (the testkit's `DebridProvider` saw `Some(5400)`; and `None` when none was given).
- [ ] **Step 2: Run** `cargo test -p rvah-addon-host -p rvah-core && cargo test -p rvah-addon-sdk --features guest`. Expected: do not compile (no such field or parameter).
- [ ] **Step 3: Implement** the items under "Produces".
- [ ] **Step 4: Run** the workspace tests, both feature sets, each example add-on's tests, and in `android/` the unit tests (after regenerating the bindings). Expected: pass.
- [ ] **Step 5: Commit** (`host: the title's runtime reaches a debrid add-on`).

### Task 2: A debug way to play a release

**Files:**
- Create: `android/app/src/main/java/com/rvah/tv/DebugPlay.kt` (pure: `debugPlayRequest`)
- Modify: `android/app/src/main/java/com/rvah/tv/MainActivity.kt` (reads the extras in debug builds; `onNewIntent`), `RvahTvApp.kt` (opens the player for a request; timing lines), `RvahPlayerOwner.kt` (logs the first picture once)
- Test: `android/app/src/test/java/com/rvah/tv/DebugPlayTest.kt`

**Interfaces:**
- Produces:
  - `data class DebugPlay(val infoHash: String, val name: String, val runtimeSecs: UInt?, val season: UInt?, val episode: UInt?)` and `fun debugPlayRequest(debug: Boolean, extra: (String) -> String?): DebugPlay?`: null unless `debug` and `rvah.play_hash` is 40 hex digits; `rvah.play_name` (default `"release"`), `rvah.play_runtime_s`, `rvah.play_season`, `rvah.play_episode` are optional and ignored when not numbers.
  - The app, given a request, opens the player for that release through the first enabled `debrid` add-on, with no list behind it; Back leaves to Home.
  - Log lines under tag `rvah` in debug builds: `play: requested`, `play: stream <stage line>` as the waiting line changes, `play: prepared after <ms> ms`, `play: first picture after <ms> ms`, `play: failed after <ms> ms: <message>`; milliseconds from the request.

- [ ] **Step 1: Write the failing tests** (`DebugPlayTest.kt`): `aReleaseBuildNeverPlaysFromAnIntent`; `aHashThatIsNotFortyHexDigitsIsIgnored` (39, 41, a non-hex digit, empty, absent); `theOptionalPartsAreReadWhenTheyAreNumbers`.
- [ ] **Step 2: Run** the unit tests. Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `./gradlew :app:testDebugUnitTest :app:assembleDebug`. Expected: pass.
- [ ] **Step 5: Commit** (`tv: a debug build can be told to play a release`).

### Task 3: The first run on a device

Not code. With the streaming add-on built and signed outside this repository, and both apps built from this branch with one signing key:

- [ ] Install the companion, then RVAH; and on a second pass the other way round (does RVAH hold the permission either way?).
- [ ] Install the add-on; play the test film by its hash; note each timing line, three starts with Tor running and one with it cold.
- [ ] Seek forward and back; pause and resume; leave the player (is the stream stopped at the companion?).
- [ ] Force-stop the companion during playback: what happens to RVAH?
- [ ] Record what was found in `rvah-tor/docs/measurements/2026-11-rvah-end-to-end.md`, without device identifiers or hashes, and adjust Tasks 4 and 5 to it by ledgered rulings.

### Task 4: A data source of RVAH's own for a companion stream

**Files:**
- Create: `android/app/src/main/java/com/rvah/tv/CompanionDataSource.kt`
- Modify: `android/app/src/main/java/com/rvah/tv/Companion.kt` (the signature check shared with the client), `RvahPlayerOwner.kt` (the factory)
- Test: `android/app/src/test/java/com/rvah/tv/CompanionDataSourceTest.kt` (the pure parts)

**Interfaces:**
- Produces:
  - `internal fun isCompanionStream(uri: String): Boolean` (scheme `content`, authority `com.rvah.tor.stream`, path `/stream/<16 lowercase hex>`).
  - `internal fun bytesToRead(fileBytes: Long, position: Long, wanted: Long): Long` (`wanted` is Media3's length or -1 for "to the end"; a position past the end is an error the caller turns into `DataSourceException(ERROR_CODE_POSITION_OUT_OF_RANGE)`).
  - `class CompanionDataSource(context) : BaseDataSource(false)`: `open` checks who answers as `CompanionClient` does, takes an unstable provider client, opens the descriptor with `openFile(uri, "r")`, moves to `dataSpec.position`, and reports `bytesToRead`; `read` reads from it; `close` closes the descriptor and releases the client. A dead provider is an `IOException`, never a crash.
  - `RvahPlayerOwner` plays companion streams through it and everything else as before.

- [ ] **Step 1: Write the failing tests:** `onlyACompanionStreamIsRoutedToItsDataSource` (a stream URI; another authority; a path after the id; uppercase hex; an http URL); `theBytesToReadFollowThePositionAndTheLength` (to the end; a bounded read; at the end is 0; past the end throws).
- [ ] **Step 2: Run.** Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the unit tests and build; then on the device: play, seek, and force-stop the companion during playback. Expected: RVAH stays up and shows a player error.
- [ ] **Step 5: Commit** (`tv: a companion stream is read through a data source that survives the companion`).

### Task 5: A start is supervised to its first picture, and a stream the companion gave up is prepared again

**Files:**
- Modify: `android/app/src/main/java/com/rvah/tv/Companion.kt` (`startVerdict`), `Sources.kt` (`prepareFirstPlayable` can go on after a release that failed while starting), `RvahTvApp.kt` (`PlayerScreen`), `RvahPlayerOwner.kt` (what a player error means for a companion stream)
- Test: `android/app/src/test/java/com/rvah/tv/StartSupervisionTest.kt`, additions to `ReleaseChoiceTest.kt`

**Interfaces:**
- Produces:
  - `sealed interface StartVerdict { object Playing; data class Waiting(val line: String); data class Failed(val reason: String); data class Down(val reason: String) }` and `fun startVerdict(answer: CompanionAnswer, playing: Boolean, playerFailed: Boolean, elapsedMs: Long, limitMs: Long = 60_000): StartVerdict`: playing wins; a dead stream fails with its reason; an unknown stream fails with "The stream stopped"; a missing companion is `Down`; past the limit it fails with "This release did not start within a minute", or is `Down` when Tor is still connecting or the companion does not answer; a player error before the first picture fails with "The stream could not be read"; otherwise it waits with `companionProgress`.
  - `prepareFirstPlayable(..., after: ReleaseRecord? = null)`: with `after`, the tries go on with the candidates behind that release, which is marked failed already.
  - `PlayerScreen`: after `owner.play` of a companion stream, the status is read four times a second and judged by `startVerdict`; `Failed` stops the player, marks the release and prepares the next candidate; `Down` ends with its reason; the limit counts from when Play was pressed.
  - After the first picture, a player error on a companion stream whose status is dead or unknown has the same release prepared again and played from the position it was at; one such attempt per error, and its wait is shown like a start's.

- [ ] **Step 1: Write the failing tests** (`StartSupervisionTest.kt`): one test per rule of `startVerdict` named for it; in `ReleaseChoiceTest.kt`: `theTriesGoOnBehindAReleaseThatFailedWhileStarting`.
- [ ] **Step 2: Run.** Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the unit tests and build; on the device: a release with no peers after its file list (or a stream stopped at the companion from outside while starting) moves on; a film paused past ten minutes resumes.
- [ ] **Step 5: Commit** (`tv: a start is supervised to its first picture, and a stream given up is prepared again`).

### Task 6: Documents and the whole-tree check

- [ ] **Step 1:** The developer guide (the runtime field, `resolve_release_timed`), the TV app's README (the data source, the supervised start, the debug extras), the design's "As built" for phase 3, the measurements file.
- [ ] **Step 2: Run everything** as under "Commands", the companion's suites, and both apps' Gradle builds.
- [ ] **Step 3: Commit** (`docs: RVAH plays through the companion, end to end`).
