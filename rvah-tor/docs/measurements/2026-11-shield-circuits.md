# Circuits and read-ahead on the Shield, 2026-11-30

How fast does the Shield pull a film through Tor once the relay crypto runs
in hardware, and do more circuits or a larger read-ahead make it faster?
Measured with the engine's command line on the Shield on the evening of
2026-11-29 and the night after. Nothing here was decoded: the player model
reads bytes.

## Device and method

- **Device:** the Shield (Android 11, 32-bit ARM, four cores) on 5 GHz
  Wi-Fi with a 650 Mbit/s link. Asleep it is throttled to a small fraction
  of these speeds, so it was kept awake for each series (and set back
  afterwards), and every run checked that it was awake when it started.
- **Binary:** the release CLI (`cargo ndk`, API 30) at `49fd398`, the end
  of the relay-crypto series; nothing in the engine has changed since. The
  read-ahead series used the same source plus one temporary line that took
  the cache budget from an environment variable; it was not committed.
- **Film and test:** Tears of Steel (545 MiB) from its swarm, Tor state kept
  between runs, `--runtime-s 30 --play-s 100 --player-buffer-s 600
  --timeout-s 140`. The film is said to last 30 s, so the engine wants
  about 180 MiB before it is ready, and the player model then reads the
  whole file as fast as it comes. This measures top speed, not playback at
  a film's own bitrate. The hash is given on the command line and is not
  recorded.
- **Network rate** is the film's size over the time from metadata to its
  last byte read (ready, plus reading, less metadata). The speeds in the
  relay-crypto series' commit messages are bytes read over the reading time
  alone; about 180 MiB was already held when reading began, so they
  overstate the network by 1.4 to 1.5 times. *Cores busy* is CPU time over
  the run's length.
- **Pairing** (circuits and read-ahead): the two settings alternate in
  blocks of four runs (A, B, B, A), back to back. Each block gives one
  difference, B less A. The tables give its mean ± standard error and t
  over the blocks: 4 degrees of freedom for five blocks, 3 for four.

## The relay-crypto series, 2026-11-29

Each build ran twice, alternating with the build before it, at 8 circuits.
The hardware-crypto build ran four times: twice in its own comparison and
twice in the TLS one.

| build | runs | network MiB/s | CPU s per MiB | cores busy |
|---|---|---|---|---|
| before the series | 2 | 3.97 | 0.610 | 2.3 |
| event batches without 9 KB buffers (`86ecc95`) | 2 | 4.98 | 0.437 | 2.1 |
| fewer clock reads and allocations (`5a08500` to `316ceb9`) | 2 | 5.08 | 0.411 | 2.0 |
| AES and POLYVAL in hardware (`c7be8f4`, `34960c9`) | 4 | 4.68 | 0.254 | 1.1 |
| TLS through aws-lc (`49fd398`) | 2 | 4.75 | 0.233 | 1.0 |

- **CPU per MiB fell by 62 %.** The engine now keeps about one of the four
  cores busy, against more than two before.
- **The network rate rose from about 4 to about 5 MiB/s.** Two runs a build
  cannot rank the steps against each other: the hardware-crypto build gave
  5.27 in one session and 4.08 in the next.
- Profiled runs (under `simpleperf`) are left out of the table.

## Circuits: 8 against 16, and 8 against 32

Two series of 20 runs, 2026-11-29 23:39 to 2026-11-30 02:01. All 40
played to the end.

| circuits | runs | network MiB/s, mean (range) | whole film s | ready s | stalls | CPU s per MiB | cores busy | circuits replaced | peak RSS MiB |
|---|---|---|---|---|---|---|---|---|---|
| 8 | 10 | 5.06 (4.34–5.94) | 115 | 44.6 | 5.5 | 0.254 | 1.2 | 1.9 | 52 |
| 16 | 10 | 5.57 (3.88–6.57) | 106 | 40.5 | 6.2 | 0.235 | 1.2 | 7.9 | 52 |
| 8 | 10 | 5.35 (4.23–6.84) | 111 | 45.0 | 4.3 | 0.247 | 1.2 | 2.7 | 51 |
| 32 | 10 | 6.44 (5.30–6.79) | 91 | 36.3 | 2.7 | 0.221 | 1.3 | 17.5 | 54 |

Means per run. *Whole film* is from the request to the last byte read.

| paired | network MiB/s | whole film s | blocks in favour |
|---|---|---|---|
| 16 less 8 | +0.51 ± 0.35 (t 1.5) | −9.1 ± 6.7 | 4 of 5 |
| 32 less 8 | +1.09 ± 0.31 (t 3.6) | −20.5 ± 5.6 | 5 of 5 |

- **32 circuits pull a fifth more than 8,** and every block favoured them.
  The film was whole 20 s sooner and ready 9 s sooner, with fewer stalls.
- **16 sits between and cannot be told from 8** in 20 runs.
- **More circuits did not cost more CPU per MiB;** 32 used a little less.
  Memory rose by about 3 MiB.
- **The peers were the same in every run:** about 20 live, of 126 to 333
  found. So at 8 circuits about three peers shared each circuit, and at 32
  each had one to itself (a new peer goes to the circuit with the fewest).
  At 8 the circuits themselves held the peers back. What in a circuit does
  that (its exit, or the relays' congestion control) was not measured.
- **The pool replaces more of 32:** about 17 circuits a run, against 3.
- An earlier sweep the same evening (one run each of 8, 16, 32, 32, 16, 8)
  showed no difference: the runs of one setting spread wider than the
  settings did. One 8-circuit run in it crawled at about 1 MiB/s and never
  became ready, with the usual peers and the CPU mostly idle; none of the
  56 runs in this note did.

**Decided by the owner, 2026-11-30:** 32 circuits by default on every
device (`default_pool` in `core/src/pool.rs`). It had been 8 on devices
with four cores or fewer and 16 elsewhere.

## Read-ahead: 240 against 448 MiB

16 runs at 8 circuits, 2026-11-30 02:01 to 02:32. All 16 played to the
end. The read-ahead is held in the cache, whose budget is 256 MiB or a
fifth of free storage, whichever is less; a setting can only lower it
(`core/src/cache.rs`). On the Shield that night it came to 240 MiB.

| read-ahead | runs | network MiB/s, mean (range) | whole film s | ready s | stalls | CPU s per MiB | cores busy | cache peak MiB |
|---|---|---|---|---|---|---|---|---|
| 240 MiB | 8 | 4.72 (3.68–5.74) | 124 | 49.8 | 4.8 | 0.255 | 1.1 | 227 |
| 448 MiB | 8 | 5.37 (4.18–6.25) | 110 | 49.8 | 3.2 | 0.247 | 1.2 | 433 |

Paired, 448 less 240: +0.64 ± 0.11 MiB/s (t 5.6), every block in favour;
the film whole 14.3 ± 1.9 s sooner.

- **A larger read-ahead is about 14 % faster.** All of the gain comes after
  ready: both wait for the same 180 MiB first.
- **Both stood full:** the cache peaked at 95 and 97 % of its budget. The
  player reads strictly in order, so a few late blocks at the front hold
  back everything behind them, and while the read-ahead is full a peer
  that is done has nothing new to fetch. A larger one gives it more to
  work on meanwhile. That is the likely reading; it was not measured
  directly.
- **The budget rule is unchanged.** Whether it may take more of the
  storage is open.

## Not measured here

- 32 circuits together with a 448 MiB read-ahead.
- How much one peer may be asked for at once: up to three seconds of its
  own speed (`QUEUE_S` in `vendor/librqbit/src/urgent.rs`), never varied.
- Playback at a film's own bitrate, decoded by the app's player, and
  anything at the bitrate of a UHD remux.
- Other swarms: one film, one swarm.
- The Fire TV and the Chromecast.
- Fewer than 8 circuits, or more than 32.
