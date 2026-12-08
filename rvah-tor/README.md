# rvah-tor

A separate Tor streaming companion for Android TV, with a Linux test CLI.
Given an info hash, the core selects one video, downloads a moving window into
a bounded cache, and exposes cancellable random-access reads. The Android app
serves those reads through a seekable content URI. RVAH's side is in the main
tree: an add-on permission and host call, and the TV app's waiting, playing and
stopping of such a stream (`docs/developer-guide.md`, `android/README.md`). No
add-on in this repository uses it; with one that does, RVAH has played through
the companion on a Fire TV stick
([measurements](docs/measurements/2026-11-rvah-end-to-end.md)).

This directory is an independent Cargo workspace.

| Directory | Purpose |
|---|---|
| `core/` | Tor transport, isolated tunnel pool, file selection, reader, cache and cache duty |
| `cli/` | Native startup, paced-reader and player-model measurements |
| `desktop/` | The companion for a Linux desktop: plays a stream in a local player |
| `ffi/` | UniFFI interface and Kotlin generator |
| `android/` | Foreground service, signature-protected provider and TV screen |
| `vendor/` | Engine patch series; see [UPSTREAM.md](vendor/UPSTREAM.md) |
| `scripts/` | Measurements and network audits |

The pool starts with 32 tunnels on every device and holds one peer to a
tunnel: the stream may have as many peers as it has tunnels. Each tunnel has
a separate Tor isolation group and peer identity. While the player is short
of film and nearly every tunnel carries a peer, the pool doubles, up to 256
tunnels ("Most tunnels" in the companion's settings: 64, 128, 256 or 512;
`RVAH_TOR_MAX_CIRCUITS` for the desktop companion: 4 to 1024). A
step that brings nothing closes the tunnels it opened that no peer is on its
way to, and the next is tried after a pause that doubles each time. The pool
replaces silent paths and paths whose peer brings nothing. "Short of film"
is holding less than half the read-ahead; a pool that grew goes back to its
32 once the film has held its read-ahead for a minute.
One distinct stream is active at a time. Opening another reader replaces the
previous reader. Stop, clear-cache and shutdown cancel blocked reads.

The automatic cache budget is at most 256 MiB and one fifth of available
storage. A moving read-ahead and retained rewind share that budget with pinned
file headers/tail and a reserve. Room for the piece being read and the next
comes first: on a budget of a few pieces (pieces of 16 MiB on a device short
of storage) the pinned tail gives way to them, then the head, and a release
whose two pieces do not fit beside the 16 MiB reserve cannot be played. Linux/Android release evicted data with sparse
file hole punching. Status reports allocated disk bytes, the cap, the pool,
ejections, duplicate traffic and low-storage warnings.

The read-ahead is fetched block by block in playback order by one scheduler
(`vendor/librqbit/src/urgent.rs`). Each peer is asked for what it can deliver
within a few seconds at its measured speed; a block is asked for again, on
another tunnel, only when its request is late, and within a budget. How short
the stream is (calm, short, starving) is judged from the player's side: what
is ready behind its read position plus what it has already taken beyond real
time.

A stream is `ready` with ten seconds buffered, or with five when it took in
at least twice its bitrate over the last two seconds; the status says which
(`needed_s`). A host does not have to wait for that: the stream can be
opened as soon as its status names the file, and reads wait for what is not
there yet. A player that reads the index at the end of the file when it
opens it does not move the stream: what it looks at there comes first, and
the read-ahead stays where playback is. The design and its numbers are in
`docs/superpowers/specs/2026-11-24-rvah-tor-high-bitrate-design.md` at the
top of the repository; measurements are in
[docs/measurements](docs/measurements).

**Cache duty.** With a cache attached (`Engine::set_cache_sink`), every
verified piece is handed to it before it is deleted, what was played first,
and capacity that playback leaves over fetches what this session will not
play (what lies before the place playback started from). Fetching for the
cache starts only in a stream that is calm with a full read-ahead, takes
32 MiB of the cache budget at most, and stops while the cache is not
keeping up with the film. Without a cache nothing changes.
`core/src/dir_sink.rs` is a cache that is a folder, for tests and
measurements; the sender to the person's own cache server will implement
the same `CacheSink` trait.

## On a Linux desktop

`rvah-tor-desktop play LINK` runs the engine on a Linux machine and plays
the stream in mpv:

```sh
cargo build --release -p rvah-tor-desktop --offline --locked
target/release/rvah-tor-desktop play 'magnet:?xt=urn:btih:…' --runtime-s 7200
```

`LINK` is a magnet link or an info hash, or `-` to read it from standard
input, which keeps it off the command line; its trackers, and any given with
`--tracker`, go to the engine beside its own list. One runs at a time. The stream is served on
a loopback address with byte ranges, behind a random path, to one reader at
a time; mpv is started on it as soon as the file is known and reads the
address from a file of the person's own, and the stream is stopped and the
cache emptied when the player ends, on Ctrl-C, and when the program is killed
or its terminal closes. `--no-player` prints the address instead, for another
player on the same machine; `--player` hands another player the address as an
argument, which others on the machine can read. A player that holds the
stream open keeps it alive through a pause; a stream no player has open for
ten minutes is stopped. Tor's state is kept
under `~/.local/share/rvah-tor`, the cache under `~/.cache/rvah-tor`.

What the stream is doing is drawn on mpv's screen once a second and printed
as one line (`--no-osd` leaves the screen alone): how long the file took to
be known, its size, piece size and bitrate; what is held and read ahead; the
rate coming in against what the film needs; the cache; and every circuit
with its own rate (`--` for one with peers that brought nothing for five
seconds, `..` for one with no peer). The TV app shows the same over its
player. Both read it from the stream's status, which names the piece size
(`piece_bytes`), the bytes received (`received_bytes`) and each circuit
(`circuits`).

`play` plays a release it is given. `rvah-tor-desktop serve` is the
companion in the background, for RVAH's desktop app: it answers the Android
companion's control calls (`prepare`, `status`, `stop`, `list`, `warm`) with
the same answers, one JSON line per connection, on a socket only the person
can open (`$XDG_RUNTIME_DIR/rvah-tor/control.sock`, or the state folder when
there is no runtime folder), and two of its own: `address`, where a player
on the machine reads a stream once its file is known, and `panel`, the lines
above. It ends by itself ten minutes after the last call when no stream
runs; a stream that died does not keep it.

RVAH's desktop app starts it when an add-on first asks for a stream and it
is not running: the program beside the app's own, the one `RVAH_TOR_DESKTOP`
names, or one on the path. Looking at a stream never starts it. With a
sources add-on and a debrid add-on enabled, choosing a title in the app
lists its releases; choosing one plays it, or the next that will play, in
the app's own player from the companion's address, with the lines above
under the video. The stream is stopped at the companion when the film ends,
when it is stopped, when another title plays and when the app closes. When
the companion cannot take a stream for a reason of its own (Tor not
connected, storage low, busy, not installed) the choice ends with that
reason and no release is marked.

## Build and verify

Use Rust 1.92+, a host C toolchain and CMake. From this directory:

```sh
cargo fetch --locked
cargo test --offline --locked
cargo test --workspace --no-default-features --offline --locked
cargo clippy --workspace --exclude librqbit --exclude librqbit-tracker-comms --all-targets --offline --locked -- -D warnings
cargo fmt --check -p rvah-tor -p rvah-tor-cli -p rvah-tor-desktop -p rvah-tor-ffi
cargo build --release -p rvah-tor-cli --offline --locked
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p test_leakcheck.py
```

See the [validation report](docs/validation.md) for results and review limits.

The full vendor workspace needs `--no-default-features` to avoid combining
upstream's mutually exclusive crypto backends. The companion enables its
required TLS backend explicitly. Live Tor tests are ignored by default;
loopback tests do not require Tor or internet access.

For an x86_64 Linux host, use the release CLI and its system runtime libraries
(including liblzma). This performs real file reads at the estimated media rate;
it does not decode video:

```sh
target/release/rvah-tor-cli start --state /tmp/rvah-tor-state \
  --cache /tmp/rvah-tor-cache --info-hash "$HASH" --runtime-s 888 \
  --pool 8 --play-s 120 --timeout-s 180
```

`--player-buffer-s 50` reads like a real player: as fast as it is served until
it holds 50 s of video of its own, then at playback speed, counting a stall
when its clock catches up with what it was given. `--play-from-s N` starts N
seconds into the film. `--cache-dir DIR` attaches a folder cache, and
`--cache-want nothing|file|everything` says what it asks for beyond what is
played. A runtime shorter than the film's real one plays it faster, which
stands in for a higher bitrate.

Hashes are runtime input. Keep raw CLI status logs private because they include
selected file names. Measurement summaries omit hashes and network addresses.
Use [measure-start.sh](scripts/measure-start.sh) for repeated cold/warm starts
(`-B` for the player model, `-f` to start mid-film, `-c` for a folder cache).

## Android and Shield

Follow [android/README.md](android/README.md) to build the real Kotlin bindings,
both Android native ABIs and the APK. Select the Shield from `adb devices -l`
and explicitly set `ANDROID_SERIAL`; another headset may also be connected.

```sh
adb -s "$ANDROID_SERIAL" install -r android/app/build/outputs/apk/debug/app-debug.apk
adb -s "$ANDROID_SERIAL" shell input keyevent KEYCODE_WAKEUP
adb -s "$ANDROID_SERIAL" shell am start -n com.rvah.tor/.MainActivity
```

The debug screen can play a runtime hash with a granted external-player URI or
its silent Media3 test player. The release app has no test player or debug
controls. The companion and signed control caller must use the same signing
key. An external player receives an exact read grant, without control access.
Unsigned release APKs need the intended signing key before installation.

See [Shield measurements](docs/measurements/2026-11-shield.md) and
[startup measurements](docs/measurements/2026-11-start.md) for measured results,
failed attempts and validation limits.

## Network validation

The engine disables its TCP/uTP listeners, DHT, discovery, UDP trackers,
port-mapping and direct connector paths. Its peer and HTTP tracker requests
use the supplied Tor transport; it does not fall back when Tor is unavailable.
Arti itself connects to Tor relays over TCP. There is no HTTP/SOCKS proxy port.

The Linux `no_sockets` tests exercise a failing transport and include a real UDP
negative control. The host auditor checks attempted network syscalls, sampled
process sockets and attributable captured packet headers. Python 3.11+, `ss`,
`strace`, `dumpcap`, `tshark` and packet-capture permissions are required.

```sh
python3 scripts/leakcheck.py "$IFACE" "$HASH" --runtime-s "$RUNTIME_S" --binary target/release/rvah-tor-cli
python3 scripts/leakcheck.py "$IFACE" "$HASH" --runtime-s "$RUNTIME_S" --plant-leak   # must also print PASS
ANDROID_SERIAL="$ANDROID_SERIAL" scripts/leakcheck-device.sh
ANDROID_SERIAL="$ANDROID_SERIAL" python3 scripts/leakcheck.py --device-trap "$IFACE" "$HASH" --runtime-s "$RUNTIME_S" --binary "$DEVICE_CLI"
```

**Peers are reached only through Tor.** A relay catalogue says where the
companion may connect; it does not say that the swarm's peers were left
alone. The host audit therefore plays the film through the tunnel pool
(90 s by default, with the player model) and checks four more things:

- *Trap peers.* The auditor listens, on TCP and UDP, on addresses of this
  machine that Tor cannot reach (loopback, and the capture interface's
  private IPv4 and unique-local IPv6 addresses), and gives them to the
  companion as peers (`--peer`). The companion must have tried them through
  its transport, and nothing may arrive. Each run first proves that the trap
  sees a direct connection. A public address is never a trap: an exit could
  reach it. Not being able to list the interface's addresses fails the audit.
- *The real peers on the wire.* The companion writes every address its
  transport was asked to dial to a private file (`--audit-peers`). No packet
  of the whole capture, in either direction and from any program on this
  machine, may involve one of them, and no connect call may go to one.
  Another torrent client running on the same machine will fail this check.
- *Names.* No read of `/etc/resolv.conf`, `/etc/hosts` or `/etc/gai.conf` and
  no call to the system's resolver service: a tracker's name is looked up by
  a Tor exit or not at all.
- *The negative control* (`--plant-leak`): the auditor itself sends one
  datagram to an address in the range reserved for documentation and names
  that address to the companion as a peer. The audit must catch it.

A run is evidence only if the companion played the film for the time asked:
one that died, timed out or was stopped before that fails the audit (give it
a longer `--duration`). The packet checks cover the capture interface and fail
if the capture dropped packets; the connect calls are traced on every
interface. The result reports how many tunnels were ejected during the run.

The offline test `core/tests/peer_trap.rs` does the same against the engine
alone: a trap peer and trap trackers beside a real local seeder, and a
transport that refuses the trap.

The auditor fetches a fresh running-relay catalogue itself. It also recognizes
exact bootstrap IP/port pairs from the checksum-pinned `tor-dircommon` source
used by this build. Those public endpoints are recorded in
[scripts/tor-bootstrap-fallbacks.json](scripts/tor-bootstrap-fallbacks.json).
The snapshot digest and Cargo.lock dependency pin must match. Use
`--running-relays-only` to reproduce the original stricter check; legitimate
bootstrap fallbacks can fail that check when absent from the current catalogue.
Unknown endpoints, UDP sockets and listening sockets still fail.

**On a device** there is no packet capture without root, so the trap is the
one check there that sees every packet. `--device-trap` puts the CLI built
for the device on it, plays the film there, and names this machine's own
addresses on the network both share (`$IFACE`) as peers. Before the run the
device connects to each trap directly and sends it a datagram, to show that
it could. A trap it cannot reach that way would stay empty whatever the
companion did: it is not counted, and with none left the audit fails. After
that nothing may arrive at any trap, and the companion must have tried the
traps that count through its transport. The CLI's sockets are sampled as in the other device audit, and
the CLI and its files are removed from the device afterwards.

Device audits use process file descriptors when permitted, otherwise the app's
unique UID. Sampled device sockets cannot rule out sockets shorter than the
sampling interval or independently attribute netd DNS. Device-wide UDP counters
are informational because other apps keep running. A passing audit is evidence
for the observed build and interval, not proof about every possible execution.
