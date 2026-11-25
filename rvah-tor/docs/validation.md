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
