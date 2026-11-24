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
