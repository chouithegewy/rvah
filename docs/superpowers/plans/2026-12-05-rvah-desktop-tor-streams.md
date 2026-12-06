# RVAH desktop plays through the companion: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans (native execution). Steps use checkboxes.

**Goal:** the Linux desktop app goes from a title to its sources and plays a release through the companion.

**Spec:** `docs/superpowers/specs/2026-12-05-rvah-desktop-tor-streams-design.md`. Branch `rvah-tor-debug`, local commits.

**Builds:** root workspace `RUSTFLAGS="-C link-arg=-fuse-ld=mold" CARGO_TARGET_DIR=/mnt/vrdata/rvah-host-target cargo test --offline -p <crate>`;
rvah-tor workspace `RUSTFLAGS="" CARGO_TARGET_DIR=/mnt/vrdata/rvah-tor-target cargo +stable test --offline -p rvah-tor-desktop` (from `rvah-tor/`).

## Review focus

1. The service thread is blocked while a release is tried: Back must still end the wait (a shared cancel flag).
2. A companion that dies mid-film, or was never started: the app says so and does not hang.
3. A stream left running at the companion when the app exits, the player is stopped, or another release is tried.
4. An item from the debrid add-on's own catalogue must still play directly, not go through sources.
5. No title, info hash or tracker in logs or diagnostics.

## Tasks

- [x] **1. Companion in the background** (`rvah-tor/desktop`: `control.rs`, `serve`). Done: 6069f0c.
- [x] **2. The app's link** (`crates/rvah-ui/src/companion.rs`: `SocketCompanion`, `socket_path`, `companion_program`, `starter`). Done: 84be80e.
- [x] **3. Companion extras** (`rvah-tor/desktop`): control call `panel` (arg: stream id) → `{"lines":[…]}` from a `Panel` the
      backend keeps per stream; `serve` ends by itself after ten minutes with no call and no stream.
- [x] **4. Sources rules** (`crates/rvah-ui/src/sources.rs`, pure, tested): `listed(found, refused)` (refused before go last,
      order kept), `candidates(listed, pick_hash, tried, refused)` (pick, then below, then above, skipping tried and
      refused, at most `RELEASES_PER_CHOICE = 41`), `release_line(release)`, `first_playable(tries, candidates)` with
      `TRY_SPACING = 1 s`, `BUSY_WAITS = [2, 4, 8] s`: Unavailable marks the release and goes on, Busy waits and asks
      the same again, anything else ends the try.
- [x] **5. Service** (`crates/rvah-ui/src/service.rs`): `CoreService::spawn_full(core, factory, companion)`;
      `CoreRequest::OpenTitle{addon_id,item_id,title}` (sources when a `sources` and a `debrid` add-on are enabled and the
      item's add-on is not the debrid one, else `Play`), `PlayRelease{info_hash}`, `LeaveSources`; search on a worker
      thread (`begin_sources` / `SourcesCall::run` / `finish_sources`), partial lists as found;
      `CoreEvent::Sources{title, rows, searching, note}`, `Preparing{line}`, `StreamDetails{lines}`. A companion
      stream: wait for `file_bytes` (250 ms polls, one minute), ask `address`, rewrite the URL, `start_prepared_playback`,
      `play`; `stop` it at the companion when playback stops or another release is tried; `panel` once a second.
      `PlaybackCapabilities::desktop(backend, companion)` in rvah-core. Test with fixture add-ons, a fake companion and
      the mock player.
- [x] **6. Screens** (`state.rs`, `views.rs`): `Screen::Sources`; rows with name, line and note; status line; Enter plays;
      Back leaves and cancels; the stream's details beside the player. Reducer and focus tests.
- [x] **7. Wiring and delivery** (`crates/rvah-app/src/bootstrap.rs`): build the `SocketCompanion`, attach it to every
      add-on host (`.with_companion`) and hand it to the service. Build `rvah-app` and `rvah` (CLI), copy with
      `rvah-tor-desktop` to the second machine; install the add-on packages there.
- [ ] Whole-branch review by a fresh reviewer; fix Critical and Important with a failing test first.

## Review of 2026-12-06 (a fresh reviewer, the desktop commits)

No Critical finding. Six Important ones, all fixed test-first in one pass
(the design's "Added by the review" says what each became):

1. Leaving was one flag that both sides cleared: a second press, a leave
   by the top bar, and a start after a leave all got through.
2. Nothing stopped the stream when the film ended or the app closed, and
   the core's thread no longer ended with the app.
3. The background companion never ended while a stream that died was listed.
4. A title played directly kept the stream of the one before.
5. The details poll could hold the core's thread for seconds per look, and
   started a companion process per look.
6. A release the companion refused for its own reason was marked, up to 41
   in a row.

Fixed with them: "Preparing…" left standing when a chosen release was no
longer listed; the list of a title that was left shown again.

Rulings on what the reviewer declined to judge:

- mpv inside the app after the window closes: not judged here either; the
  core now stops its player when the app goes. Needs a look on a screen.
- What the real add-ons answer when the companion refuses: no longer
  matters, the app watches the call itself.
- A series (not an episode) chosen from a catalogue is searched as a film
  by its name. Stands until somebody uses it; costs a list of wrong releases.
- Two hosts on one machine stop each other's stream: as on the TV, by design.

Deferred (not fixed):

- A title of an add-on without details cannot open sources: the click
  passes no name, so the search by name is never reached.
- An add-on that plays its own titles and answers with a companion stream
  is turned down (the direct path has no companion capability).
- Focus in the list is by position: a list that grows above it moves it to
  another release.
- One failed `status` ends the choice; the TV asks again until the minute.
- A load that fails leaves the core's session open.
- A stream begun by an add-on call that then fails is stopped only by the
  next try, or dies unread after ten minutes.
- The control socket has no time limit for a client that says nothing
  (the same person only), and a call between the idle check and the exit
  loses its stream.
- A companion that exits at once (its lock held by `play`) costs a start
  twenty seconds that Back cannot end.
- Tests: no service test takes the details path; no clock can be injected
  for the one-minute limits; a stale search and "unavailable, then the
  next" are tested in the rules only, not at the service.
