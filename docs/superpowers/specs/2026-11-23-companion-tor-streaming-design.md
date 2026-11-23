# Companion app: streaming a torrent through Tor on the TV

Status: design for review (2026-11-23). First of four projects; the other
three are a roadmap at the end. Builds on
`2026-11-17-veilid-personal-media-design.md` and replaces its line that the
fetcher is "part of the RVAH TV app": native networking code moves to a
separate companion app.

## Why

A person should be able to pick a release in RVAH and watch it with no debrid
service in between: the TV fetches the torrent through Tor and plays it as it
arrives. Later the same app is the TV's end of a debrid service the person
owns (a cache on their own storage). It has to work on a small TV box that
cannot hold the file.

Add-ons cannot do this. They are sandboxed WebAssembly with HTTPS to
allowlisted public hosts only: no sockets, no local addresses, no native
code. Loosening that sandbox was considered and rejected (see Approaches), so
the native parts live in a second app that RVAH talks to.

## Goals

- From a release a sources add-on found (an info hash), play the video in
  RVAH on an NVIDIA Shield, fetched through Tor, with seeking.
- Work in place of a debrid service: RVAH can use it as its only way to play
  releases.
- Never hold the whole file: a fixed-size cache around the play position.
- Nothing leaves the device except through Tor, by construction and by test.
- The add-on sandbox and RVAH's secrets stay as they are.

## Non-goals (this project)

- A cache on the person's own server, handing chunks to it, pre-fetching
  (projects 2 to 4 below).
- Veilid in the companion. It arrives with project 2.
- Seeding. Tor allows no incoming connections, and upload stays near zero.
- Desktop. Android TV only; the Shield first, the Chromecast next.
- Picking releases by licence. What a person fetches is their responsibility
  (owner's decision, 2026-11-17).

## Anti-goals

- **Many Tor clients or circuits used to multiply speed or to appear as many
  peers** (kept by the owner, 2026-11-23, after the measurements below).
- Any packet outside Tor from the companion: no UDP, no direct tracker or
  peer connection, no DNS outside Tor.
- A local port other apps on the device can use (a SOCKS port, an HTTP
  stream).
- RVAH or an add-on gaining native or network abilities through the
  companion beyond "play this release".
- Filling the device's storage.

## What was measured (2026-11-22)

A throwaway test ran `arti` (Tor in Rust) and `rqbit` (a Rust torrent
client), cross-compiled for 32-bit ARM, as plain programs on the Shield
(Android 11, kernel 4.9, 4 cores, about 0.9 GB free memory, 1.6 GB free
storage), and on a desktop. Legal torrents only. Most numbers are single
runs; differences under about 2× are noise.

- **It plays.** A film streamed through Tor on the Shield and played in a
  stock player from a local stream.
- **One tunnel on the Shield:** 4 to 13 Mbit/s when it works. But on 6 of 10
  torrents a single tunnel stayed under 4 Mbit/s for 90 seconds: the first
  circuit, or the first peers, were bad.
- **Replacing a dead first circuit rescues that case** (1.2 → 11.2 Mbit/s in
  the clearest run), with no cost to start-up. Rating a pool of circuits
  first did not beat it and delayed the start from about 11 s to 22–30 s.
- **Start-up:** 4 to 10 s to playable on healthy swarms; minutes on a swarm
  with one seeder.
- **Seeking:** 1 to 13 s to the first byte (once 26 s), including to 95% of
  the file where MP4 and MKV keep their index.
- **File size does not matter:** 0.8 to 119 GiB behaved alike. Memory was
  about 115–140 MB for Tor and 22–37 MB for the torrent client; adding a
  119 GiB torrent took 0.2 s.
- **A window works.** The client could be confined to a moving range of
  pieces, wrote sparse files, never allocated the file, and tolerated
  verified pieces being deleted behind it. The 256 MiB cap was overshot by
  up to 100 MiB because deletion ran outside the engine every 2 s.
- **CPU:** Tor uses 0.5 to 1 core for about 10 Mbit/s. Four tunnels at
  8 Mbit/s reached 87% of all four cores: the Shield's limit.
- **Cost on the home connection:** a 1.5 Mbit/s stream uses about
  2–3 Mbit/s down and 0.3 up; bulk fetching costs 1.2–1.4× its size.
- **Peer connections through Tor:** of 223,000 attempts 37% connected, 38%
  timed out at the exit, 0.8% were refused by exit policy. Huge peer lists
  waste effort (overhead 3–8× on a swarm of thousands).
- **Many tunnels do multiply speed** (5–8× at 32 tunnels on a desktop, by
  taking many shares from the same seeders). This is what the anti-goal
  forbids, and playback does not need it.
- **A real leak was found:** the torrent client sent UDP tracker requests
  directly, around its SOCKS proxy setting, exposing the home address to
  those trackers. Fixed in the test by removing UDP trackers and patching the
  client. A proxy setting alone must never be trusted.
- **Trackers:** 7 of 20 well-known UDP trackers also answer over HTTP through
  Tor, including the largest. One tracker gave Tor users a single peer per
  request, so a second tracker was needed.
- **Sleep:** the box sleeps and stops plain programs; a real app must hold a
  foreground service and wake and Wi-Fi locks.

## Approaches considered

1. **A separate companion app** holding Tor and the torrent engine, with
   RVAH brokering a narrow "play this release" call *(chosen by the owner)*.
   RVAH's secrets stay out of reach, a crash does not take RVAH down, and
   installing the app is the opt-in. Costs a second app to ship.
2. **An opt-in "insecure" native add-on** inside RVAH. Rejected: native code
   in RVAH's process can read the whole vault, escapes the memory and CPU
   limits, turns add-on updates into code pushes, and conflicts with
   Android's rules on downloaded code.
3. **A server does it** (a torrent bridge on a public host, streamed over
   HTTPS). Fits the add-on model today, but needs a public endpoint with
   disk, moves every film across a server, and is the opposite of "machines
   they own, no public endpoint". Kept as a possible later source.

Engine, inside approach 1:

- **`librqbit` and `arti` as libraries in one Rust core** *(call)*. Both ran
  on the Shield, the memory is small, the window was shown to work, and RVAH
  already ships a Rust core through uniffi. Needs changes to the engine (see
  Engine).
- A Go streaming server with its own piece cache plus a separate Tor app:
  the cache exists already, but two more runtimes, a SOCKS port on the
  device, and less control over what leaves outside Tor.
- A C++ torrent library with a custom storage layer: possible, heavy, and
  nothing else in RVAH is C++.

Stream hand-off to the player:

- **Android content provider** *(chosen by the owner)*: `content://` behind a
  signature permission, no port, no token.
- Local HTTP with a token: simplest, and what the test used, but it is a
  port other apps can probe.

## Design

### Parts

| Part | Where | What it does |
|---|---|---|
| Companion app | New APK, own process | Tor, torrent engine, cache, content provider, foreground service |
| Companion core | Rust crate inside it | `arti` + `librqbit`, window, cache, tracker rules, tunnel rule |
| RVAH host changes | RVAH TV app and core | A companion call for add-ons, an opaque playable reference, a seekable data source, a waiting screen |
| Streaming add-on | Private add-ons repo | Debrid-style `resolve_release` that asks the companion |

### Flow

1. A sources add-on lists releases (info hash, size, seeders), as today.
2. RVAH asks the streaming add-on to `resolve_release`. The add-on calls the
   companion through RVAH: "prepare this info hash", with the release name,
   the season and episode, the runtime when known, and any trackers the
   release carries. The companion accepts the job and answers at once with a
   stream id. The add-on returns a playable source holding that id. It does
   not wait.
3. **RVAH, not the add-on, does the waiting.** It asks the companion for the
   stream's status about once a second and shows "Starting through Tor…"
   with the progress the status carries (peers found, seconds buffered).
4. The companion starts Tor if needed, finds peers, fetches the torrent's
   file list, **picks the file itself** (the episode match, or the largest
   video) and fetches its start. Its status goes from `starting` to `ready`,
   or to `dead` (no peers, no metadata, or no video file).
5. On `ready` RVAH plays. On `dead`, or after the start limit, RVAH treats
   the release as failed and moves to the next one, as its retry flow does
   today for a failed release. It does not remember the release as refused.
6. RVAH's player reads the stream through the content provider. Reads drive
   the window: the companion fetches what the player asks for next.
7. When playback ends or the player is released, RVAH tells the companion to
   stop the stream. A stream with no reads for 10 minutes is stopped by the
   companion itself.

### Companion app (Android)

- A separate APK, package and signing key shared with RVAH's builds so the
  signature permission matches. Sideloaded like RVAH; `armeabi-v7a` and
  `arm64-v8a`.
- A **foreground service** with a notification while a stream is prepared or
  playing, holding a partial wake lock and a Wi-Fi lock. It stops, and
  releases Tor, a few minutes after the last stream closes.
- A **content provider**, exported, guarded by a signature-level permission:
  - `content://<authority>/stream/<id>?offset=<bytes>` opens a pipe that
    starts at `offset`. A seek is a new open at a new offset.
  - `content://<authority>/status/<id>` returns a small JSON status.
  - A `call` method for control: `prepare`, `status`, `stop`, `list`.
- One screen, for people: status of Tor, the current stream, the cache size
  setting, "clear cache", and a log without addresses.
- No other exported component, no listening socket, no SOCKS port.

### Companion core (Rust)

**Tor.** `arti` in-process through its client library. The torrent engine
gets a connector that opens every TCP stream through it; there is no SOCKS
hop and no port. Names are resolved by Tor. One Tor client per device. Each
torrent gets its own isolation group, so its circuits are shared with
nothing else.

**Torrent engine.** `librqbit` with:
- DHT, uTP, UPnP, local peer discovery and the incoming listener off, and
  the UDP tracker code path compiled out or made unreachable (see Fail
  closed).
- Upload limited to about 1 KiB/s; no seeding.
- A cap on concurrent peer connection attempts and on known peers tried, so
  huge swarms do not drown the circuit in handshakes *(call: 30 live peers,
  60 attempts in flight)*.
- A timeout on tracker requests (45 s in the test; stock had none).

**Trackers and peers.**
- Every `udp://` tracker is dropped before the engine sees it. For each one
  dropped, the same host is tried over HTTP and HTTPS.
- A short built-in list of open HTTP(S) trackers is added to every torrent.
  It is data, not code, and can be updated.
- A release may carry its own tracker addresses (see RVAH host changes);
  they go through the same rule. With none, the built-in list is all there
  is.
- Peer exchange stays on.
- The torrent's file list is fetched from peers through Tor, since a release
  is only an info hash. If no tracker or peer can supply it, the stream is
  `dead`.
- Web seeds (BEP 19) are not in this project: the engine has no support for
  them.
- Tracker requests are made by a small HTTP client built on the Tor
  connector, replacing the engine's own, which can only be pointed at a
  proxy address.

**Tunnels: one peer identity per torrent** *(follows from the anti-goal;
see Calls)*.
- One identity means one peer id and one Tor isolation group for the
  torrent. Tor may still spread that group over a few circuits and exits,
  because exits differ in which ports they allow; the swarm sees one
  downloader, sometimes from more than one exit address.
- Playback starts at once. If nothing arrives for 15 s, the torrent moves to
  a **fresh isolation group** (new circuits, usually new exits) and its peer
  connections are reopened there, at most 3 times (waiting 15, 30, 60 s),
  then the stream is `dead`.
- During playback the same swap happens sooner when the buffer is short:
  nothing for 6–8 s with under 10 s buffered.
- There is no pre-built spare. The Tor client keeps a few circuits ready on
  its own, which is what makes a swap quick; it cannot hold an idle circuit
  for one group without opening a stream on it.
- Never two groups fetching the same torrent at once. No pool, no rating
  phase.

**Window and cache.**
- The engine fetches a window around the play position: read-ahead of about
  90 s of playback (at least 32 MiB), a rewind buffer of about 60 s, and the
  pieces holding the file's head and tail (container index), which stay
  pinned.
- The file ahead is taken in segments of 16 MiB; when the read-ahead is
  full, fetching pauses until the player advances.
- **A hard cap inside the engine.** Before a piece is requested, space for
  it is reserved against the cache budget; verified pieces behind the rewind
  buffer are deleted first. In-flight pieces count. The test's 100 MiB
  overshoot came from deleting from outside.
- **A deleted piece is forgotten by the engine**: its "have" bit is
  cleared, so a later seek back fetches it again, and a peer asking for it
  is refused. The test only deleted behind the engine's back, which is safe
  only while nothing reads the hole.
- Budget: a setting. Default `min(256 MiB, 20% of free storage)`, never
  below 96 MiB; below that the companion refuses to start a stream and says
  why.
- The window is sized in bytes from the bitrate: the file's size divided by
  the runtime RVAH passes, else measured from the player's reads, else
  8 Mbit/s. At 9 Mbit/s the full window is about 170 MiB, which fits the
  default with room for pieces in flight.
- When the budget is smaller than the window, things give way in this
  order: the rewind buffer (down to none), then the read-ahead (down to
  20 s), then pieces in flight (the reservation already limits them, so
  fewer peers are asked at once). The pinned head and tail are a few MiB and
  are never dropped.
- Storage is the app's private directory, sparse files, deleted when a
  stream closes (a short grace period lets a paused film resume).
- A seek outside the window moves the window; what was fetched elsewhere is
  dropped unless pinned.

**Fail closed.**
- The engine has no way to open a socket except through the Tor connector;
  UDP is not compiled in.
- An automated test runs a download in a network namespace whose only route
  is the Tor client, and separately captures the interface and fails on one
  packet that is not Tor's. On the device, a test compares per-process
  sockets and the UDP counters before and after.
- If Tor is not ready, nothing else is attempted.

### RVAH host changes (public repo, generic)

- **A companion call for add-ons.** A new permission in the manifest
  (`companion = true`) and a host function that passes a small JSON request
  to the installed companion and returns its JSON answer. Add-ons may call
  `prepare` and `status` only. Without the permission, or without the
  companion installed, it fails with a clear error. The add-on never gets an
  address. On Android the Rust host reaches the companion through a callback
  into the app, which makes the provider call; on desktop the callback
  answers "no companion".
- **The host uses the same channel itself** for the status it polls while
  waiting and for `stop` when playback ends.
- **An opaque playable reference.** A new `Protocol` value for "resolved by
  the companion", carrying the companion's stream id. Only an add-on granted
  `companion` may return it; from any other add-on it is rejected. The host
  turns it into the `content://` address. There is no existing pattern for
  this: the `Veilid` value is declared but not supported by the player
  today.
- **Releases may carry trackers.** `Release` gains an optional list of
  tracker addresses, which sources add-ons fill when the site gives them.
  It is an additive change to the add-on interface.
- **A seekable data source** for the Android player (Media3): opens the
  provider at an offset, reopens on seek, reports length from the status
  call.
- **A waiting state** in the play flow, for sources with the companion
  reference only: RVAH polls the companion and shows progress, with a time
  limit *(call: 60 s to first playable data, then try the next release)*.
  The add-on interface gets no new answer for this; today an `Unavailable`
  answer moves straight to the next release, and that stays.
- The check that add-ons cannot reach local or private addresses stays
  untouched.

### Streaming add-on (private repo)

- Capability `debrid`: `resolve_release(release, season, episode)`.
- Asks the companion to prepare the release (info hash, name, season and
  episode, runtime, trackers) and returns the opaque reference at once. It
  answers `Unavailable` only when the companion is missing or refuses the
  job (Tor down, storage too low).
- `account_status`: whether the companion is installed and Tor is up.
- Settings: a size limit per hour of video *(call: default about 4 GiB per
  hour, roughly 9 Mbit/s)*, since a single tunnel carries 4–13 Mbit/s.

### What the person sees

```
 Play ▸  (release chosen)
 ┌──────────────────────────────────────────┐
 │  Starting through Tor…                   │
 │  Finding peers · 14 found                │
 │  Buffering 6 s of 10 s                   │
 │  [ Try another release ]                 │
 └──────────────────────────────────────────┘
```

During playback nothing new: RVAH's player, with seeking. A stall shows the
player's normal buffering state.

## Phases

1. **Companion core and app**, proven without RVAH: stream a legal torrent
   to a stock player through the provider, under the cache cap, with the
   leak tests. It starts by measuring what the test did not: the time from a
   **bare info hash** to playable (the test always had the `.torrent` file,
   with its trackers and file list), since that decides whether the 60 s
   start limit is realistic.
2. **RVAH host changes**: companion call, opaque reference, data source,
   waiting state.
3. **Streaming add-on** in the private repo, and the Shield end to end.
4. **Hardening**: sleep and wake behaviour, low storage, Tor unreachable,
   dead swarms, the Chromecast.

## Roadmap after this project (each gets its own design)

2. **Cache server**: on the person's always-on machine; fetches through Tor
   into their storage under a budget; the TV plays cached items at once;
   TV and server talk over Veilid.
3. **Live hand-off**: while watching something uncached, the TV passes its
   verified pieces to the server before deleting them.
4. **Pre-fetch**: the server fetches next episodes, seasons, lists and
   upcoming episodes by rule, quietly, one tunnel per torrent and several
   torrents at once.

## Decided by the owner

- A separate companion app, not an insecure add-on.
- Android content provider for the stream.
- Streaming a torrent through Tor on the TV comes first; the Shield first.
- It works in place of a debrid service, and later with a self-hosted cache.
- Small devices never hold the whole file.
- Start on one circuit and replace it only if it is dead; keep pools out of
  the playback path.
- The anti-goal on many tunnels stays.
- The server does the pre-fetching (later project).

## Calls made in this design (open to change)

- **"One peer identity per torrent" as the reading of the anti-goal.** The
  measurements showed two tunnels start faster (5–8 s against 14–17 s) and
  gave the only stall-free run. This design does not use two at once; it
  relies on the idle spare, a shorter swap trigger and a larger first buffer
  (10 s). If the owner means "a small number is fine", the tunnel rule
  changes to two active tunnels and nothing else does.
- `librqbit` and `arti` as libraries, in a Rust core; the engine changes are
  made in a fork and offered upstream. The fork is larger than a patch: the
  engine's connector is internal and knows only TCP, uTP and SOCKS, and its
  tracker client only takes a proxy address. Both get a Tor-backed
  replacement.
- RVAH waits and polls; the add-on answers at once. The companion picks the
  file.
- `Release` gains optional trackers.
- No pre-built spare circuit; a swap is a fresh isolation group.
- Web seeds are left out.
- The companion's code lives in the public repo (it is generic); the
  streaming add-on lives in the private add-ons repo.
- Peer limits, the 60 s start limit, the size limit per hour, the cache
  default.
- No VPN-style lock on Android in this project; the engine having no other
  way out is the guarantee. A per-app lock can be added later.

## Open: for the owner

- **Name and package** of the companion ("RVAH Node"?).
- **Where the cache lives when storage is nearly full**: refuse to play, or
  allow a smaller cache with a warning.
- **A stream that is too slow for its bitrate**: keep playing with stalls,
  or stop and offer a smaller release.

## Left to the builder

- The exact shape of the engine fork: how the window, the reservation
  against the cache budget, clearing a deleted piece, and the Tor connector
  and tracker client fit into `librqbit` (the test drove a patched `rqbit`
  binary from outside).
- The uniffi surface between the Kotlin app and the Rust core.
- The provider's pipe handling (back-pressure, closing on seek).
- How the foreground service is typed and shown on Android TV.
- The test harness for the leak tests on a build machine and on a device.
