# rvah-tor: the companion app that streams a torrent through Tor on the TV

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
- **Many tunnels multiply speed.** One file split across separate circuits
  peaked at 125–134 Mbit/s with 32–64 tunnels on a desktop (5–8× one
  tunnel), then fell: 70 Mbit/s at 128 and 52 at 256, where a quarter of
  the tunnels delivered nothing. A 10 GiB fetch held 200 Mbit/s for 7
  minutes at 64. On the Shield 1, 2 and 4 tunnels gave about 5.5, 12.6 and
  23–26 Mbit/s. Two tunnels gave the fastest start (5–8 s against 14–17 s)
  and the only stall-free playback run. Each tunnel is a separate peer to
  the swarm, so on a small swarm the gain comes from taking several shares
  from the same seeders, and it all passes through Tor's volunteer relays.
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
| RVAH host changes | RVAH TV app and core | A companion call for add-ons, an opaque playable reference, a waiting screen, and since phase 3 a data source of its own (not for seeking: so that RVAH outlives the companion) |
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
   stream's status and shows "Starting through Tor…" with the progress the
   status carries (peers found, seconds buffered). *(Changed 2026-11-25:
   several times a second while a start is awaited, not once. The test
   player read the status once a second and so learned of "ready" up to a
   second late.)*
4. The companion starts Tor if needed, finds peers, fetches the torrent's
   file list, **picks the file itself** (the episode match, or the largest
   video) and fetches its start. Its status goes from `starting` to `ready`,
   or to `dead` (no peers, no metadata, or no video file).
5. RVAH's player opens the stream **as soon as the status names the file**,
   and plays when it has enough; the waiting screen stays up until its
   first picture. *(Changed 2026-11-25; it was "on `ready` RVAH plays". A
   player that opens early reads the file's start and the index at its end
   while the first seconds arrive. On a Fire TV with Tor running, the
   6 Mbit/s test film played 6.3 to 9.9 s after the request that way, in
   six starts; when the player waited for `ready`, after 8.2 to 9.3 s in
   five starts and 12.8 s in a sixth.)* `ready` stays in the
   status for hosts and players that want it: ten seconds buffered, or
   five when the stream fills fast. On `dead`, or after the start limit,
   RVAH treats the release as failed and moves to the next one, as its
   retry flow does today for a failed release. It does not remember the
   release as refused.
6. RVAH's player reads the stream through the content provider. Reads drive
   the window: the companion fetches what the player asks for next.
7. When playback ends or the player is released, RVAH tells the companion to
   stop the stream. A stream with no reads for 10 minutes is stopped by the
   companion itself. *(As built: RVAH stops the stream when the player is
   left, plays something else, or is released; not at the film's last
   frame, from which a person can still seek back.)*

### Companion app (Android)

- A separate APK named rvah-tor *(call: shown as "RVAH Tor", package
  `com.rvah.tor`, Rust crate `rvah-tor`)*, signed with the same key as
  RVAH's builds so the signature permission matches. Sideloaded like RVAH; `armeabi-v7a` and
  `arm64-v8a`.
- A **foreground service** with a notification while a stream is prepared or
  playing, holding a partial wake lock and a Wi-Fi lock. It stops, and
  releases Tor, a few minutes after the last stream closes.
- A **content provider**, exported, guarded by a signature-level permission:
  - `content://<authority>/stream/<id>?offset=<bytes>` opens a pipe that
    starts at `offset`. A seek is a new open at a new offset.
  - `content://<authority>/status/<id>` returns a small JSON status.
  - A `call` method for control: `prepare`, `status`, `stop`, `list`, and
    `warm` *(added 2026-11-25)*: it starts Tor if it is not running, keeps
    it and the service up for ten minutes from the call although no stream
    is active, and answers Tor's status. A host that is in front of the
    person repeats it; starting Tor is seconds a start has not got.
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
  huge swarms do not drown the circuits in handshakes *(call: per tunnel,
  30 live peers and 60 attempts in flight; across all tunnels, 200 live
  peers)*.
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

**Tunnels: a pool, at least four on the window** *(owner, 2026-11-24;
replaces the single start tunnel and the doubling rule of 2026-11-23)*.

Start-up from a bare info hash was measured on 2026-11-24 with one tunnel
and no window: the file list arrives in about 5 s (20 s with Tor cold), but
the first 10 seconds of video took a median of 42 s, and only 4 of 6 runs on
healthy swarms were ready within 60 s. The first piece the player needed
could sit with one peer that neither delivered nor timed out, and the engine
reassigns a piece only to a peer that has already finished one. The rules
below are the owner's answer.

- A tunnel is one peer identity for the torrent: its own peer id and its own
  Tor isolation group, so its own circuits and usually its own exit. Tunnels
  share one piece store and one window.
- **A pool opens at once.** The pool size is a power of two: 8, 16, 32, and
  so on *(setting; default 32 on every device, decided by the owner on
  2026-11-30)*. Every tunnel in it asks the trackers and starts fetching the
  first pieces the player needs from the first second. There is no rating
  phase before playback: rating happens while they deliver.
- **At least four tunnels work on the window at all times.** The pieces the
  player needs next are shared out block by block across peers on at least
  four different tunnels, so no piece waits on one circuit or one peer.
- **Rating.** Each tunnel is rated by what it delivered over the last 10 s,
  relative to the other tunnels. There is no absolute speed threshold.
- **Ejecting and rotating.** A tunnel that does not pull its weight is closed
  and a fresh one (new isolation group, new peer id) takes its place:
  - at start-up, once the first buffer is ready (or after 15 s, whichever
    comes first), every tunnel that has delivered nothing is ejected;
  - after that, a tunnel that delivers under a quarter of the median of the
    others for 30 s is ejected;
  - never more than a quarter of the tunnels in one step (the start-up
    ejection excepted), never the best one, and a slot is refilled at most
    once per 20 s;
  - if the replacements do no better than what they replaced, rotation
    stops: the swarm is the limit.
- **How many stay.** Once the read-ahead has been full for a minute, the
  pool shrinks toward four, weakest first. When playback falls behind (the
  read-ahead under half, or arrival under 1.5× the bitrate, for 15 s), it
  doubles again, up to the setting's maximum. A doubling that adds under
  10% is undone.
- **Everything silent.** If no tunnel receives anything for 15 s, all are
  replaced at once; again after 15, 30 and 60 s more of silence; then the
  stream is `dead`.
- The Tor client cannot hold an idle circuit for a group without opening a
  stream on it, so there are no idle spares; a fresh tunnel builds its
  circuits when it opens.
- **What this costs.** More circuits through Tor's volunteer relays, and a
  tracker sees one peer per tunnel. On a four-core TV box, four tunnels at
  8 Mbit/s each reached the CPU limit in earlier tests; here the total
  download is held to what playback needs (see Window), so the pool costs
  circuits and connections, not throughput. That is to be measured on the
  Shield.

**Focus and overlap on what the player needs next** *(owner, 2026-11-23;
made the normal mode for the next pieces on 2026-11-24)*.
The tunnels converge on the data the player needs next. The aim is that the
next piece is never waiting on one slow circuit. The pieces covering the
next 10 s of playback are always handled this way; when data arrives slower
than the video plays, more of the window is.
- **Urgency** is how close the player is to running dry: seconds buffered
  against seconds needed, with the video's bitrate setting the pace. The
  higher the bitrate for the same arrival rate, the higher the urgency.
- **Focus.** Normally each tunnel works on its own 16 MiB segment. As
  urgency rises, the range the tunnels may work in narrows: from the whole
  read-ahead, to the next few segments, to the very next pieces. The higher
  the urgency, the tighter the overlap.
- **One piece from many circuits.** A torrent piece (1–4 MiB) is made of
  16 KiB blocks. In focus, the blocks of the next pieces are dealt out
  across all tunnels, so one piece is assembled from blocks that arrived on
  different circuits, and completes at the speed of all of them together.
- **Racing.** At the highest urgency the same missing block is asked for on
  two or more tunnels at once. The first copy to arrive is kept and the
  other requests are cancelled. This is BitTorrent's end-game method, used
  at the play position instead of at the end of the download.
- **Checked as always.** The piece is verified against the torrent's hash
  before the player sees it, so mixing blocks from different peers and
  circuits is safe. If the hash fails, the piece's blocks are fetched again
  from different tunnels than before.
- **What it costs.** Racing downloads some blocks more than once. The
  duplicate factor is bounded *(call: at most 2 copies when the buffer is
  under 10 s, 3 under 4 s)*, cancelled copies stop quickly, and the wasted
  bytes are counted and shown in the companion's status.
- **A block that does not arrive.** A block of one of the next pieces that
  has been asked for and has not arrived within 5 s may be asked for again
  on another tunnel at once, whatever the buffer level.
- **Order with doubling.** Focus comes first, because it costs no new
  circuits; doubling the pool follows if the stream is still behind after
  15 s.
- **When it cannot help.** Focus and racing fix a slow or stalled circuit
  or peer, which is what caused most stalls in the measurements. They do
  not create data a swarm cannot supply: if every tunnel together delivers
  less than the bitrate, the stream keeps playing with stalls, and RVAH
  offers a smaller release on screen *(call)*.
- This is not measured yet. Phase 1 measures stalls with and without it at
  4 and 8 Mbit/s on the Shield.

**Window and cache.**
- **Only what continuous playback needs** *(owner, 2026-11-24)*. The engine
  fetches a window around the play position: a read-ahead of 30 s of
  playback (at least 8 MiB), and the pieces holding the file's head and
  tail (container index), which stay pinned. Nothing further ahead is
  fetched. Data already played is kept for rewinding (about 30 s) while the
  cache has room; keeping it costs no download.
- The file ahead is taken in segments of 16 MiB; when the read-ahead is
  full, fetching pauses until the player advances.
- **A hard cap inside the engine.** Before a piece is requested, space for
  it is reserved against the cache budget; verified pieces behind the rewind
  buffer are deleted first. In-flight pieces count, across all tunnels, so
  more tunnels do not mean more disk: they share the same reservation. The
  test's 100 MiB overshoot came from deleting from outside.
- **A deleted piece is forgotten by the engine**: its "have" bit is
  cleared, so a later seek back fetches it again, and a peer asking for it
  is refused. The test only deleted behind the engine's back, which is safe
  only while nothing reads the hole.
- Budget: a setting. Default `min(256 MiB, 20% of free storage)`.
- **When storage is nearly full, the cache shrinks and the person is
  warned** *(owner, 2026-11-23)*: the stream still starts, with a smaller
  window (see the order below), and both RVAH's waiting screen and the
  companion say "Low storage: playing with a small cache; expect more
  buffering and slower seeking". Only below 32 MiB, where one segment and
  the pieces in flight no longer fit, does the companion refuse, and say
  why *(the 32 MiB floor is a call)*.
- The window is sized in bytes from the bitrate: the file's size divided by
  the runtime RVAH passes, else measured from the player's reads, else
  8 Mbit/s. At 9 Mbit/s the full window is about 68 MiB (34 MiB ahead, 34
  behind), which fits the default with room for pieces in flight.
- When the budget is smaller than the window, things give way in this
  order: the rewind buffer (down to none), then the read-ahead (down to
  10 s), then pieces in flight (the reservation already limits them, so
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
  limit *(call: 60 s to first playable data, then try the next release;
  that is the limit for giving up, not the goal, which is ten seconds)*.
  The add-on interface gets no new answer for this; today an `Unavailable`
  answer moves straight to the next release, and that stays.
- **Three things for a start under ten seconds** *(added 2026-11-25, with
  the owner's goal; the companion's own part is in the high-bitrate
  design)*:
  1. *Tor is running before Play is pressed.* Starting it takes 3 s on a
     Fire TV with a warm state and 7 to 10 s with a fresh one, and nothing
     in the companion can hide that. While RVAH is in the foreground and a
     streaming add-on with the companion permission is enabled, the host
     asks the companion to keep Tor up (a new control method, `warm`,
     which holds the service for some minutes and is repeated).
  2. *The player opens as soon as the file is known* (the flow, step 5).
  3. *Prepare before Play*, behind a setting, off at first: when the
     sources for a title are shown and the first of them is a companion
     release, the host has it prepared while the person is still looking,
     and stops it when another release is played or the page is left. It
     costs a swarm announce and some megabytes for a title that may not be
     played, which is why it is a setting.
- The check that add-ons cannot reach local or private addresses stays
  untouched.

#### As built (phase 2, 2026-11-25)

The plan is `docs/superpowers/plans/2026-11-25-rvah-host-companion.md`; what
an add-on author needs is in `docs/developer-guide.md`. Where the result
differs from the list above, or settles what it left open:

- **The reference** an add-on returns is `rvah+companion://stream/<id>`,
  the id being the 16 lowercase hex digits the companion answered. The
  core accepts exactly that form, and only from an add-on that declared
  the permission, on a platform that has a companion (Android TV). The
  Android layer hands the player `content://com.rvah.tor.stream/stream/<id>`.
- **No data source of RVAH's own.** The companion's provider hands out a
  seekable descriptor, and Media3's content source seeks in it, which is
  how the companion's test player has played and seeked from the start.
  The container is found by reading it; the file name is not needed.
- **The companion call** carries a method name and a text argument and
  returns the companion's JSON. On Android the Rust host calls back into
  the app, which makes one `ContentResolver.call` on the provider. A
  companion that is missing, or signed with another key, is "not
  installed" to the add-on and to the person.
- **The waiting** has two halves. Choosing a release waits, four times a
  second, until the stream's status names its file, for at most 60 s; a
  stream that is dead, unknown, or late is stopped and the next release
  tried, with its reason shown in the list and nothing remembered as
  refused. The player screen then shows the companion's line ("Finding
  peers · 14 found", "Buffering 3 s of 5 s") until the first picture.
- **Tor is kept up** by a `warm` call at once and every five minutes while
  RVAH is in front and an enabled add-on declared the permission; the
  companion holds for ten minutes from each call.
- **Prepare before Play** is a setting of the app's own ("Prepare the first
  source before Play"), off until switched on and shown only while an
  add-on may use the companion. It does less than "has it prepared"
  suggests: the add-on is asked for the first release as soon as the list
  shows one, which begins the stream at the companion, and the session the
  core opened for it is ended at once. Play then asks the add-on again and
  finds the stream running, because the companion answers `prepare` for a
  hash it is already streaming with the same stream. Nothing prepared is
  handed from the list to the player: there is one way to the player, and
  a playback held for minutes can have gone stale (the companion gives up
  a stream nobody reads). What moves from the list to the try is the
  ownership of the stream: the try stops it unless it ends up playing
  it. The stream begun is stopped when another
  release is played, the list or the app is left, or another title's list
  is opened; all of it runs on one queue, which the player waits for
  before it prepares anything, since the companion runs one stream at a
  time. A stream the companion gave up meanwhile (ten minutes unread) is
  stopped at Play so that it starts afresh. A release the add-on cannot
  play is marked in the list as a try would mark it.
- **RVAH keeps the companion's streams accounted for** *(after the
  review)*. It is the companion's only host, and the companion runs one
  stream. Before an add-on with the permission is asked for something to
  play, RVAH has the companion list its streams and stops every one but
  the player's own; when a try ends without a playback it does the same.
  What was prepared for a player that was left in that very moment is
  stopped. So a stream left by an app that was killed, by a start nobody
  heard the end of, or by an add-on whose call failed after `prepare`,
  is gone at the next Play at the latest, and cannot have every other
  release refused for ten minutes.
- **What the companion cannot do for its own reasons is no verdict on a
  release** *(after the review)*. The app carries the add-on's call, so
  it knows when `prepare` met no companion, no answer, or an error other
  than `bad_request` (`tor_down`, `low_storage`, `busy`, `stopped`; `busy`
  is new in the companion for "another stream runs" and "the cache is
  being cleared"). Whatever the add-on then answers, the tries end with
  the companion's sentence, and no release is marked. The same holds
  when a wait ends with Tor still connecting, or with no answer.
- **RVAH checks who answers.** It calls only the package `com.rvah.tor`
  signed like itself, and holds the provider by an unstable reference
  for control calls, so that a companion that dies during one does not
  take RVAH with it.
- **The install screen** names the permission: "start streams through the
  RVAH Tor app".
- **Known after phase 2 and built in phase 3** (below):
  1. *The stream was read through Media3's content source*, which holds a
     stable reference to the provider while the descriptor is open. When
     the companion's process dies during playback, Android kills RVAH
     with it; seen on the first device run.
  2. *A start was not supervised once the player had opened the stream.*
     The wait ended when the file was known; a stream that died after
     that ended in a player error, not in the next release.
  3. *A film paused for more than ten minutes could not go on*: the
     companion stops a stream nobody reads, and the player's reopen
     failed.

- **Phase 2 was not shown on a device.** Its pieces were unit tested (the
  core, the host call, the Android boundary, the waiting, prepare before
  Play), and the companion's `warm` method with them. The first end-to-end
  run needed an add-on that returns a companion source, and came with
  phase 3.

#### As built (phase 3, 2026-11-25)

The plan is `docs/superpowers/plans/2026-11-25-rvah-companion-end-to-end.md`;
the first run on a device is in
`rvah-tor/docs/measurements/2026-11-rvah-end-to-end.md`.

- **The title's runtime reaches the add-on.** `resolve_release` carries
  `runtime_secs` when the details gave one, and the add-on passes it to
  `prepare`: the companion sizes a stream by it, and an add-on can tell
  what a release's size means.
- **A data source of RVAH's own** reads a companion stream through an
  unstable provider client, after checking that the provider is the
  companion signed like RVAH. A companion that dies is then a read that
  fails. This is the data source the design listed at first, for a reason
  it did not name: seeking never needed it.
- **A start is watched to its first picture**, four times a second, as
  part of the release tries (`superviseStart`, which is the player
  screen's whole start and is tested as a unit). A dead or unknown
  stream, a player that gives up, or a minute without a picture fails the
  release: it is marked and the next one tried. The minute is the
  release's own, from when its try began, so that one reached behind
  others is not failed for their time. A start the person paused has
  started. The companion's own trouble ends the tries, and is said above
  the list without marking a release.
- **A stream the companion gave up during the film is prepared again.**
  RVAH looks at the stream when the player gives up and when it plays
  again after a pause; when it is gone, RVAH asks the add-on once more
  for the release that was playing, which is not the one chosen when the
  tries had moved on, and plays on from where the film was. Not twice
  within a minute. A pause of more than ten minutes comes to this as soon
  as Play is pressed, with a wait like a start's; a crash of the
  companion when the player has played out what it had buffered.
- **A stop is never sent late.** The player's stop of its stream goes
  through the queue that every prepare waits for: within one run of the
  companion a release keeps its stream id, and a late stop would take
  away the stream just prepared again.
- **A native library that does not match the bindings is refused at
  start-up**, in both apps. The check existed in the generated bindings
  and nothing ran it; on the first device run an old library crashed at
  the first changed call.
- **The player keeps the screen on** while a film starts or plays. It had
  not, for any source; a device that dreams on a timer put its
  screensaver over the film.
- **A debug build can be told to play a release** by an intent, through
  the first enabled `debrid` add-on, and logs each step of a start with
  the milliseconds since Play. That is how the device run was timed.

### Streaming add-on (private repo)

- Capability `debrid`: `resolve_release(release, season, episode)`.
- Asks the companion to prepare the release (info hash, name, season and
  episode, runtime, trackers) and returns the opaque reference at once. It
  answers `Unavailable` only when the companion is missing or refuses the
  job (Tor down, storage too low).
- `account_status`: whether the companion is installed and Tor is up.
- Settings: a size limit per hour of video *(call: default about 4 GiB per
  hour, roughly 9 Mbit/s)*, since a single tunnel carries 4–13 Mbit/s.

*As built (2026-11-25):* the add-on does the first, second and fourth of
these, with no network permission at all. A release over the limit, or
with an info hash that is neither 40 hex digits nor the base32 form, is
`Unavailable` before the companion is asked; a season pack is let through,
since its size is the season's. It has no `account_status`: whether Tor is
up cannot be asked through the two methods an add-on may use, and the TV
words the answer as a sign-in. A call needs 0.2 M of the 50 M fuel it
gets.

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
   waiting state, and the three things for a start under ten seconds.
3. **Streaming add-on** in the private repo, and the Shield end to end.
   *(Done on 2026-11-25 on a Fire TV stick, not on the Shield, which is
   never woken for a test.)*
4. **Hardening**: sleep and wake behaviour, low storage, Tor unreachable,
   dead swarms, the Chromecast.

## Roadmap after this project (each gets its own design)

2. **Cache server**: on the person's always-on machine; fetches through Tor
   into their storage under a budget; the TV plays cached items at once;
   TV and server talk over Veilid.
3. **Live hand-off**: while watching something uncached, the TV passes its
   verified pieces to the server before deleting them.
4. **Pre-fetch**: the server fetches next episodes, seasons, lists and
   upcoming episodes by rule, quietly, with its own tunnel setting (fills
   have no start-up deadline, so they can use more tunnels and a rated
   pool).

## Decided by the owner

- A separate companion app, not an insecure add-on.
- Android content provider for the stream.
- Streaming a torrent through Tor on the TV comes first; the Shield first.
- It works in place of a debrid service, and later with a self-hosted cache.
- Small devices never hold the whole file.
- Keep rated pools out of the playback path; replace tunnels by a rule
  relative to the other tunnels, never an absolute speed.
- The companion is named **rvah-tor** (2026-11-23).
- When storage is nearly full: a smaller cache with a warning, not a
  refusal (2026-11-23).
- **A start takes under ten seconds** from Play to picture; that is the
  goal. Sixty seconds, the limit this design started with, is too long
  (2026-11-25). Measured that morning on a Fire TV: 15 to 26 s to "ready"
  with a warm or fresh Tor state, and 1.4 s more to the first picture. By
  the evening, with Tor already running: 5.5 to 6.9 s to playback for a
  1.2 Mbit/s film and 6.3 to 9.9 s for a 6 Mbit/s one when the player
  opens as soon as the file is known; 4 to 6 s more when Tor has to start
  first. See `rvah-tor/docs/measurements/2026-11-firetv.md`.
- When a stream is too slow for its bitrate: point many tunnels at the same
  place in the video, overlapping more tightly the higher the bitrate, and
  build each piece from blocks downloaded on different circuits
  (2026-11-23).
- **A pool of tunnels from the start** (2026-11-24): begin with a large pool
  (8, 16, 32…), keep at least 4 tunnels downloading the same window, eject
  and rotate out the ones not pulling their weight, and download only the
  minimum continuous playback needs. This is the owner's answer to the
  60-second start problem, and it replaces "start on 2, double when
  behind".
- **Many tunnels are allowed, in powers of two** (2026-11-23). This
  replaces the anti-goal "many Tor clients or circuits used to multiply
  speed or to appear as many peers", which the owner first kept and then
  dropped the same day.
- **32 tunnels by default on every device** (2026-11-30). On the Shield 32
  pulled a fifth more than 8, with no more CPU per MiB. It had been a call
  of this design: 8 on devices with four cores or fewer, 16 elsewhere. See
  `rvah-tor/docs/measurements/2026-11-shield-circuits.md`.
- The server does the pre-fetching (later project).

## Calls made in this design (open to change)

- **The focus defaults:** the urgency steps, the duplicate limits, focus
  before doubling, and "keep playing and offer a smaller release" when the
  swarm itself is too slow.
- **The pool defaults:** at least 4 tunnels kept, start-up ejection at
  first buffer or 15 s, the quarter-of-the-median rule over 30 s,
  shrinking after a minute of full read-ahead, doubling when behind.
- **The window defaults:** 30 s read-ahead (at least 8 MiB), about 30 s kept
  behind, 10 s to become ready.
- **One engine, several identities per torrent.** The test ran one torrent
  client per tunnel. The design has one engine and one piece store, with
  each tunnel a separate peer id and isolation group inside it; this is
  more engine work, and the alternative (several engine instances sharing a
  store) is left open to the builder.
- `librqbit` and `arti` as libraries, in a Rust core; the engine changes are
  made in a fork and offered upstream. The fork is larger than a patch: the
  engine's connector is internal and knows only TCP, uTP and SOCKS, and its
  tracker client only takes a proxy address. Both get a Tor-backed
  replacement.
- RVAH waits and polls; the add-on answers at once. The companion picks the
  file.
- RVAH's player opens the stream when the file is known and does not wait
  for `ready`; Tor is kept up while RVAH is in the foreground; preparing
  before Play is a setting that starts off (2026-11-25).
- `Release` gains optional trackers.
- No idle spare circuits; a replacement is a fresh isolation group.
- Web seeds are left out.
- The companion's code lives in the public repo (it is generic); the
  streaming add-on lives in the private add-ons repo.
- Peer limits, the 60 s start limit, the size limit per hour, the cache
  default.
- No VPN-style lock on Android in this project; the engine having no other
  way out is the guarantee. A per-app lock can be added later.

## Open: for the owner

- Nothing is open at present.

## Left to the builder

- The exact shape of the engine fork: how several peer identities for one
  torrent, the shared segment queue, block-level requests across tunnels
  with racing and cancelling, the window, the reservation against
  the cache budget, clearing a deleted piece, and the Tor connector and
  tracker client fit into `librqbit` (the test drove a patched `rqbit`
  binary from outside).
- The uniffi surface between the Kotlin app and the Rust core.
- The provider's pipe handling (back-pressure, closing on seek).
- How the foreground service is typed and shown on Android TV.
- The test harness for the leak tests on a build machine and on a device.
