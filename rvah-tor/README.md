# rvah-tor

A separate Tor streaming companion for Android TV, with a Linux test CLI.
Given an info hash, the core selects one video, downloads a moving window into
a bounded cache, and exposes cancellable random-access reads. The Android app
serves those reads through a seekable content URI. The RVAH catalogue and player
integration remain a separate phase; this does not change the main app.

This directory is an independent Cargo workspace.

| Directory | Purpose |
|---|---|
| `core/` | Tor transport, isolated tunnel pool, file selection, reader and cache |
| `cli/` | Native startup and paced-reader measurements |
| `ffi/` | UniFFI interface and Kotlin generator |
| `android/` | Foreground service, signature-protected provider and TV screen |
| `vendor/` | Engine patch series; see [UPSTREAM.md](vendor/UPSTREAM.md) |
| `scripts/` | Measurements and network audits |

The default pool starts with 8 tunnels on up to four logical CPUs, otherwise
16. Each tunnel has a separate Tor isolation group and peer identity. The pool
replaces silent or persistently weak paths and shrinks a full buffer to four.
One distinct stream is active at a time. Opening another reader replaces the
previous reader. Stop, clear-cache and shutdown cancel blocked reads.

The automatic cache budget is at most 256 MiB and one fifth of available
storage. A moving read-ahead and retained rewind share that budget with pinned
file headers/tail and a reserve. Linux/Android release evicted data with sparse
file hole punching. Status reports allocated disk bytes, the cap, the pool,
ejections, duplicate traffic and low-storage warnings.

## Build and verify

Use Rust 1.92+, a host C toolchain and CMake. From this directory:

```sh
cargo fetch --locked
cargo test --offline --locked
cargo test --workspace --no-default-features --offline --locked
cargo clippy --workspace --exclude librqbit --exclude librqbit-tracker-comms --all-targets --offline --locked -- -D warnings
cargo fmt --check -p rvah-tor -p rvah-tor-cli -p rvah-tor-ffi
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

Hashes are runtime input. Keep raw CLI status logs private because they include
selected file names. Measurement summaries omit hashes and network addresses.
Use [measure-start.sh](scripts/measure-start.sh) for repeated cold/warm starts.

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
```

**Peers are reached only through Tor.** A relay catalogue says where the
companion may connect; it does not say that the swarm's peers were left
alone. The host audit therefore plays the film through the tunnel pool
(90 s by default, with the player model) and checks four more things:

- *Trap peers.* The auditor listens, on TCP and UDP, on this machine's
  loopback and LAN addresses, which Tor cannot reach, and gives them to the
  companion as peers (`--peer`). The companion must have tried them through
  its transport, and nothing may arrive. Each run first proves that the trap
  sees a direct connection.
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

Device audits use process file descriptors when permitted, otherwise the app's
unique UID. Sampled device sockets cannot rule out sockets shorter than the
sampling interval or independently attribute netd DNS. Device-wide UDP counters
are informational because other apps keep running. A passing audit is evidence
for the observed build and interval, not proof about every possible execution.
