# Companion implementation and validation

The reader/cache/pool, real Kotlin bindings, Android foreground service,
signature-protected seekable provider, TV settings/status screen and network
validation tools are implemented. Changes are isolated to this companion
workspace. The main RVAH app and its catalogue integration were not changed.

| Check | Result |
|---|---|
| Vendored engine unit and loopback tests | 106 passed, 6 ignored |
| Tracker communication tests | 7 passed |
| Core unit tests | 99 passed |
| Core reader/cache/pool integration tests | 27 passed, five consecutive suite passes |
| Linux fail-closed descriptor/source checks | 3 passed, including actual UDP negative control |
| CLI tests | 12 passed |
| UniFFI tests | 6 passed |
| Rust documentation test | 1 passed |
| Live Tor tests in default test run | 2 ignored |
| Clippy with warnings denied; companion rustfmt | Passed |
| Python network-auditor tests | 13 passed, including actual pcap regression |
| Android JVM tests | 5 passed |
| Android native targets | armv7 and arm64 release builds passed |
| Generated Kotlin bindings | Built from the same native UniFFI metadata |
| APK builds | Debug and unsigned release passed |

The own-crate suite has 147 passing tests. Including vendor and documentation
tests gives 261 distinct Rust tests; the five integration repetitions are not
added to that unique count. Initial failures were reproduced and corrected;
the reports linked below preserve hardware failures and limitations.

Host network audit passed for the final pool/urgency implementation: 47 socket
samples, five verified Tor endpoints, five audited connect targets and 10,591
attributable packets. Three endpoints were bootstrap fallbacks. There were no
UDP sockets, listener successes or unknown outbound endpoints in the audit.
The audit uses syscall traces as well as socket samples and packet headers.

The original running-relays-only criterion rejected legitimate bootstrap
endpoints. Every rejected IP/port pair matched the bundled `tor-dircommon`
0.47.0 fallback source. That source was verified against the cached crate
archive and its Cargo.lock checksum. The auditor now separately recognizes
318 exact pinned bootstrap endpoints; a modified snapshot or changed dependency
pin fails. `--running-relays-only` retains the original stricter criterion.
This is an explicit classification change: Tor clients use bundled fallback
lists for bootstrap, and those lists can differ from current relay catalogues.
See the [Tor directory-list specification](https://torproject.gitlab.io/torspec/dir-list-spec.html).
Unknown endpoints still fail. Device sampling limits are documented separately.

The capture parser also initially failed on unrelated ICMP errors containing
quoted UDP headers. A synthetic real-pcap regression reproduced the failure;
the auditor now excludes ICMP quotations and reads the first protocol-field
occurrence. It still rejects attributable UDP traffic and unknown TCP targets.

See [Shield results](measurements/2026-11-shield.md) for decoded playback,
seeks, physical cache allocation, CPU/RSS, sleep/wake and device audit results.
See [startup results](measurements/2026-11-start.md) for cold/warm measurements
and the passed performance gate: 20/20 Linux and 10/10 Shield starts under
60 seconds, zero Linux read stalls and one 1.3-second Shield read wait. A CLI paced read does not establish video decoding.
A short installed-VLC check rendered the granted content URI successfully;
its full playback duration and stall behavior were not measured. The next-phase
RVAH caller integration has not been validated here. No freely licensed healthy fixture
above 8 Mbit/s was available in the current fixture set.

Task 11 received independent review approval. Earlier task-10 findings were
fixed. Further independent subagent review could not run because the workspace
agent credit allowance was exhausted; remaining changes received author review
and the automated/device checks listed above. This is a validation limitation,
not an independent-review approval. Nothing was pushed or published.


## Peers are reached only through Tor, 2026-11-24

The earlier audit checked sockets and relay endpoints over 40 s of start-up.
It did not look at the swarm's peers, did not cover playback, attributed
packets only by sockets sampled twice a second, and would not have seen a
name looked up through the system's resolver service. It now plays the film
through the tunnel pool and adds trap peers, a check of the whole capture
against every peer address the transport dialled, and a check for local
name lookups (see the README).

Run on this desktop with a freely licensed film (about 1.2 Mbit/s), 90 s
played through the player model, pool of 16, final scheduler of this branch:

```
{"result": "PASS", "scope": "host CLI", "socket_samples": 178, "relay_endpoints": 5, "bootstrap_fallback_endpoints": 3, "audited_connect_endpoints": 6, "attributed_packets": 14386, "ready_observed": true, "udp_sockets": 0, "peers_dialled": 465, "trap_peers": 2, "trap_hits": 0, "packets_checked_against_peers": 42749, "local_name_lookups": 0, "last_result": "played", "addresses": "masked"}
```

465 swarm peers were dialled through Tor; none of the 42,749 packets on the
interface went to or came from any of them; the two trap peers (loopback and
LAN) were tried and received nothing; no name was looked up locally.

Negative control, same day: with one datagram planted by the auditor to a
documentation-range address named as a peer, the audit failed as it must:

```
{"result": "PASS", "scope": "negative control", "detail": "the planted packet to a peer address was caught"}
```

Offline, `core/tests/peer_trap.rs` passes: the engine tried the trap peer
through its transport, and no connection or datagram reached the trap, with
the trap also named as an HTTP and a UDP tracker.

Limits. This is one machine, one film and one run of each kind. The capture
sees this machine's interface: it cannot show what a peer on the internet
sees, which would take a listener on a public host that records where
connections come from. On the Shield there is still no packet capture; the
trap peer has not been run there yet.


## High bitrate and cache duty, 2026-11-25

Built on top of the above: one block scheduler for the read-ahead
(`vendor/librqbit/src/urgent.rs`), urgency judged from the player's side, a
read-ahead sized from what the player reads, a player model and playback
from the middle in the CLI, and cache duty with a folder as the cache. The
designs are `2026-11-24-rvah-tor-high-bitrate-design.md` and
`2026-11-24-rvah-tor-cache-duty-design.md`. The Android app was not changed
or rebuilt, and nothing was installed on a device.

Checks on the final commit of this work (`e671d78` and the documents after
it):

| Check | Result |
|---|---|
| Vendored engine unit and loopback tests | 157 passed, 6 ignored; four consecutive passes |
| Core unit tests | 145 passed |
| Core integration: local swarm | 33 passed |
| Core integration: cache duty | 6 passed |
| Core integration: no sockets outside the transport | 3 passed |
| Core integration: trap peer | 1 passed |
| CLI tests | 23 passed |
| UniFFI tests | 6 passed |
| Live Tor tests in default test run | 2 ignored |
| Clippy with warnings denied; companion rustfmt | Passed |
| Python network-auditor tests | 28 passed |
| Android native targets | armv7 and arm64 release builds of the CLI and the library passed; nothing was installed |

Changes of behaviour were made test first, each with a test seen to fail
before it. Three small ones have no test of their own: how long a lock is
held while a piece is read back, which plan the cache's room is reckoned
with, and the companion's side of setting the window and the schedule in
one call (the engine's test covers that one). Two reviews with fresh eyes
were run, one after the scheduler and one after cache duty; what they
graded Critical or Important was fixed, each with a failing test first, and
one correction of the first fix pass was withdrawn after the second review
showed it wrong.

Measured through Tor on this desktop, pool of 8 (see
[high bitrate](measurements/2026-11-high-bitrate.md) and
[cache duty](measurements/2026-11-cache-duty.md)):

- 15 of 15 runs at the films' own bitrate and at three times it played
  120 s without a stall, and 19 of 20 runs were ready within 60 s.
- In those runs what is thrown away fell from 17–139 % of the video to
  0–16 %, and CPU per run to about half for the larger film read by the
  player model.
- The gate "duplicates under 15 %" was missed by one run in twelve
  (15.5 %).
- At six times the larger film's bitrate (37 Mbit/s, not a gate) two of
  five runs stalled in the pass; in a paired comparison afterwards none of
  nine did.
- Handing every piece to a cache cost nothing measurable; fetching for the
  cache brought 174 to 266 MiB in two minutes beside playback.

Peer audit on the final build, with the smaller film (about 1.2 Mbit/s),
90 s played through the player model, the desktop's default pool of 16:

```
{"result": "PASS", "scope": "host CLI", "socket_samples": 184, "relay_endpoints": 5, "bootstrap_fallback_endpoints": 3, "audited_connect_endpoints": 7, "attributed_packets": 11202, "ready_observed": true, "udp_sockets": 0, "peers_dialled": 485, "trap_peers": 4, "trap_hits": 0, "packets_checked_against_peers": 32503, "capture_drops": 0, "local_name_lookups": 0, "last_result": "played", "tunnels_ejected": 11, "addresses": "masked"}
```

485 swarm peers were dialled through Tor, and none of the 32,503 packets on
the interface went to or came from any of them. The four trap peers
(loopback and this machine's private addresses, IPv4 and IPv6) were each
tried through the transport and received nothing. The capture dropped no
packet, no name was looked up locally, the companion played what it was
asked to, and 11 tunnels were ejected and replaced during the run.

Negative control, same build:

```
{"result": "PASS", "scope": "negative control", "detail": "the planted packet to a peer address was caught"}
```

Limits and what is left open:

- **Nothing here ran on the Shield.** It was asleep throughout and is
  never woken for a test. CPU is its limit; that CPU per megabit halved on
  the desktop is a reason to expect more of it, not a measurement.
- One machine, two films with one swarm each, three to five runs a row:
  ranges, not distributions. No real player decoded anything; the player
  model reads like one.
- The sender to a cache server, Veilid, the server itself, and the channel
  from the Android app do not exist. Cache duty was measured with a folder.
- The audit's trap peer has not been run on a device, and no listener on a
  public host has recorded where connections come from.
- Open in the design: a peer's speed is measured over the round trip; the
  pinned head and tail are fetched outside the scheduler; a pool cannot
  rotate away circuits that are slow together.
- Smaller things known and not done: (the pool's shrink, which picked by
  the last 10 s of bytes, is gone since 2026-12-07: a full read-ahead keeps
  its tunnels;) the
  read-ahead can see a false dip when the measured rate jumps, when a
  player gulps, and at the end of a film; the last reading-rate measurement
  never expires and the lead is not rescaled when the rate changes; a
  successful `nscd` connection is treated as benign by the audit's name
  check; `Engine::open` assumes clients open only after "ready"; the CLI's
  `player` object lacks the stall fields (they are under `playback`); no
  test has several peers on one tunnel, a paced player with a cache slower
  than the film and fill on, or a cache that hangs, and a budget that
  shrinks with pieces staged is tested in the planner only.

## The round trip and start-up, 2026-11-25 (later the same day)

Built on top of the above, in two steps. First the two points the last
section left open: the scheduler learns each peer's round trip and plans
with it, and the pinned head and tail of a file are fetched by the
scheduler like everything else. Then, for the owner's new goal of a start
in under ten seconds: a tunnel tries 32 addresses at a time beside the 6
peers it may hold, racing depends on how far behind a stream is, a
player's look at the end of the file no longer moves the window, a stream
that fills fast is ready with five seconds, and a stream may be opened
before it is ready. The design is
`2026-11-24-rvah-tor-high-bitrate-design.md` (its sections "Changed on
2026-11-25"). The app's debug player gained options for these
measurements; nothing else in the app changed. The debug app was
installed on a Fire TV stick the owner named for testing, and is still
there.

Checks on the final commit of this work (`60fc91f` and the documents after
it):

| Check | Result |
|---|---|
| Vendored engine unit and loopback tests | 177 passed, 6 ignored |
| Core unit tests | 153 passed |
| Core integration: local swarm | 43 passed |
| Core integration: cache duty | 6 passed |
| Core integration: no sockets outside the transport | 3 passed |
| Core integration: trap peer | 1 passed |
| CLI tests | 23 passed |
| UniFFI tests | 6 passed |
| Live Tor tests in default test run | 2 ignored |
| Clippy with warnings denied; companion rustfmt | Passed |
| Python network-auditor tests | 33 passed |
| Android: native CLI and library for armv7 and arm64, app unit tests, debug APK | Built; 5 unit tests passed |

Changes of behaviour were made test first. Two things have no test of
their own: the debug player's options, which are test tooling exercised on
the device, and the audit's orchestration on a device, of which only the
verdict and the control commands are tested. Two more reviews with fresh
eyes were run, one after the round trip and one after the start-up work.
What they graded Important was fixed with a failing test first each time:
a burst that was raced although it was on time, an idle tunnel beside the
piece playback was stopped on, a slow peer taken for a far one; and then
a look that became a seek without a seek's bookkeeping, a device trap
that counted a trap the device could not reach, and a pool that replaced
a stream's idle tunnels the moment it was opened. The five-second rule
was also narrowed after the second review (a known bitrate, and measured
on the read-ahead itself). What the reviews graded minor and was left is
listed in the design under "Open".

Measured through Tor (see [high bitrate](measurements/2026-11-high-bitrate.md),
[cache duty](measurements/2026-11-cache-duty.md) and
[the Fire TV](measurements/2026-11-firetv.md)):

- **Desktop, full pass, pool of 8** (build `d0f94d5`, 26 runs of two
  minutes): no run stalled, the five at 37 Mbit/s included; all were
  ready within 60 s; 0 to 3 % of what was read was thrown away at the
  films' own bitrate and at three times it, 0 to 8 % at six times;
  nothing was asked for outside the schedule.
- **Desktop, starts** (final build, ten): ready after a median of 8.1 s
  from a cold process, eight under ten seconds. That morning the median
  was 24 s.
- **Fire TV stick, the app's own player decoding, Tor already running**
  (final build): the 1.2 Mbit/s film played 5.5 to 6.9 s after the
  request in twelve starts. The 6 Mbit/s film played after 6.3 to 9.9 s
  when the player opened the stream as soon as its file was known (six
  starts), and after 8.2 to 9.3 s in five starts and 12.8 s in a sixth
  when it waited for "ready". That morning: 15 to 26 s to "ready".
- **Fire TV, ten minutes of the larger film** (`d0f94d5`): 14,236 frames,
  2 dropped, no stall, 2.3 MiB thrown away.
- **Fire TV, command line** (`8356621`): two minutes of each film and of
  the larger at three times its bitrate, nine runs, none stalled; the
  stick kept 0.5, 1.3 and 2.3 to 2.7 of its four cores busy.
- **Shield, top speed** (`49fd398`, 56 runs, see
  [circuits and read-ahead](measurements/2026-11-shield-circuits.md)):
  32 circuits pulled 6.4 MiB/s against 5.4 for 8, every paired block in
  favour, at no more CPU per MiB; a 448 MiB read-ahead pulled 5.4 against
  4.7 for 240 MiB. The relay crypto in hardware cut CPU per MiB by 62 %,
  to about one of the four cores.
- **Shield, a big swarm** (`39f0407` with two temporary lines, 31 runs,
  see [many peers](measurements/2026-11-shield-many-peers.md)): on a file
  with about 1,200 seeders the default's six peers per circuit came to
  about 200 live peers and 2.8 MiB/s. One peer per circuit (about 32 live)
  pulled 6.8 MiB/s and played 40 Mbit/s with 0 and 11 s lost in 120 s;
  the default lost 48 and 63 s at 25 Mbit/s. What to change is proposed in
  `docs/superpowers/specs/2026-12-01-rvah-tor-peers-design.md`.

Peer audit on the final build, on this desktop, with the smaller film
(about 1.2 Mbit/s), 90 s played through the player model, the desktop's
default pool of 16:

```
{"result": "PASS", "scope": "host CLI", "socket_samples": 179, "relay_endpoints": 4, "bootstrap_fallback_endpoints": 2, "audited_connect_endpoints": 6, "attributed_packets": 11523, "ready_observed": true, "udp_sockets": 0, "peers_dialled": 586, "trap_peers": 4, "trap_hits": 0, "packets_checked_against_peers": 37902, "capture_drops": 0, "local_name_lookups": 0, "last_result": "played", "tunnels_ejected": 9, "addresses": "masked"}
```

Negative control, same build:

```
{"result": "PASS", "scope": "negative control", "detail": "the planted packet to a peer address was caught"}
```

586 swarm peers were dialled through Tor, a fifth more than before a
tunnel tried 32 addresses at a time, and none of the 37,902 packets on the
interface went to or came from any of them. The four trap peers were each
tried through the transport and received nothing; the capture dropped no
packet and no name was looked up locally.

The control was run twice. The first attempt, started the moment the audit
before it had ended, stopped with a permission error inside the auditor
before anything was judged, and so failed; run again a minute later it
caught the planted packet. The auditor reports only the kind of such an
error (its messages may carry addresses), so what was denied is not known.
An audit that fails on its own trouble fails the safe way, but the fault
is not understood.

The same audit's trap on the Fire TV, where there is no packet capture,
passed on the final build with the corrected control (497 peers dialled,
nothing at the trap; the JSON is in the Fire TV report).

Limits and what is left open:

- **Starting Tor is outside these start times.** It adds 3 s on the stick
  with a warm state and 7 to 10 s with a fresh one, more on a bad day. A
  start under ten seconds needs Tor running when Play is pressed, which
  is the host's part (the next phase).
- **A host that waits for "ready" is over ten seconds now and then** on
  the stick with a 6 Mbit/s film; one that opens the stream as soon as
  its file is known was not, in twelve starts.
- **Nothing ran on the Shield**, which was asleep throughout and is never
  woken for a test. The Fire TV stick stood in for a small device.
- One afternoon, two films with one swarm each, three to twelve runs a
  figure: ranges, not distributions. One comparison of three builds was
  spoilt half way by something outside the companion and is not used.
- No sound, no seeks and no external player on the stick; RVAH's own
  player has not read a stream yet.
- Open in the design, with what was measured about each: the connections
  made for the file list are thrown away and made again (about a second
  of every start); the front of the film trails what has arrived; up to
  256 addresses are tried at once, which an exit relay may take for
  scanning; a connection that completes when its tunnel is full is not
  let go cleanly.
- From the list above, now done: the round trip, the pinned pieces in the
  scheduler, the audit's trap on a device. Still not done: a listener on
  a public host, and the smaller things named there except
  "`Engine::open` assumes clients open only after ready", which no longer
  holds: a stream may be opened as soon as its file is known.

