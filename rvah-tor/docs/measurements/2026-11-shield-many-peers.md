# Many peers on the Shield, 2026-11-30

How fast can the Shield pull one large, well-seeded file through Tor, and
what holds it back? Measured with the engine's command line on the Shield
on the afternoon of 2026-11-30. Nothing was decoded: the player model reads
bytes.

## Device and method

- **Device:** the Shield, as in
  [circuits and read-ahead](2026-11-shield-circuits.md). It was kept awake
  for each series and set back afterwards.
- **File:** the Ubuntu 26.04.1 desktop ISO (6.5 GB, 256 KiB pieces) from its
  official tracker, which listed about 1,200 seeders; the test films have
  about 20 peers. It stands in for a popular UHD release: the engine sees
  only bytes, and fetching a commercial film would be piracy. The hash is
  given on the command line and is not recorded.
- **Binary:** the release CLI at `39f0407` with two temporary lines, not
  committed. One let the engine stream a file that is not a video (it
  otherwise stops with `no_video`); the other took the peers per circuit
  (`PEERS_PER_TUNNEL` in `core/src/engine.rs`, 6) from an environment
  variable. Tears of Steel ran on the same binary with the default.
- **Network rate** is the Shield's own Wi-Fi receive counter, read every
  second, from the torrent's metadata to the end of the run: the engine
  reports no byte total. It includes Tor, TLS and IP overhead and the
  blocks thrown away; for Tears of Steel, read whole, it came to 1.12 times
  the film and the copies thrown away together. *Player rate* is what the
  player model read over the same time. *Cores busy* is the engine's CPU
  time over the run's length.
- **Top-speed runs:** the file is said to last 341 s (about 150 Mbit/s),
  the player model reads as fast as bytes come (`--play-s 600
  --player-buffer-s 600`), and the run is stopped after 180 s.
- **Playback runs:** the file is said to last as long as it would at 25,
  40, 60 or 80 Mbit/s, and the player model reads 120 s of it in real time
  behind a 30 s buffer (`--play-s 120 --player-buffer-s 30`). *Lost* is how
  much longer than 120 s those 120 s took. The player model counts only
  stops of more than a second as stalls, so lost time is the honest figure.
- **Order:** in each series every setting ran once a round, the second
  round in reverse order. The Tor state was kept between runs and the
  cache emptied before each.
- *Thrown away* is the copies of blocks that arrived after another copy had
  won (`lost_race_bytes`), over the network bytes.

## Top speed: fewer peers are faster

15 runs, 15:03 to 16:27. The first was a trial at 32 × 6 run for 480 s
(2.50 MiB/s, 197 peers, 277 MiB thrown away) and is left out of the table.

| circuits × peers each | runs | live peers | network MiB/s, mean (range) | player MiB/s | 20 live peers after | CPU s per MiB | cores busy | thrown away |
|---|---|---|---|---|---|---|---|---|
| 32 × 6 (the default) | 4 | 178–205 | 2.77 (2.54–3.33) | 1.83 | 8–9 s | 0.50 | 1.3 | 16–20 % |
| 64 × 2 | 2 | 129–149 | 3.21 (3.14–3.28) | 2.12 | 8 s | 0.44 | 1.4 | 18 % |
| 32 × 2 | 2 | 68–69 | 4.17 (4.07–4.28) | 3.14 | 9 s | 0.34 | 1.4 | 9–11 % |
| 64 × 1 | 2 | 65–70 | 4.53 (4.23–4.82) | 3.39 | 9–10 s | 0.33 | 1.5 | 9–10 % |
| 32 × 1 | 2 | 32–33 | 6.89 (6.39–7.38) | 5.20 | 27–32 s | 0.24 | 1.6 | 0.3–4 % |
| Tears of Steel, 32 × 6 | 2 | 19 | 5.77 (5.63–5.90) | 4.97 | never | 0.21 | 1.2 | 3–5 % |

Paired by round, 32 × 1 less 32 × 6: +3.56 ± 0.12 MiB/s at the player
(rounds +3.67 and +3.44); 32 × 2 less 32 × 6: +1.49 ± 0.17.

- **The number of live peers sets the speed, not the number of circuits.**
  About 32 peers pulled 6.9 MiB/s, about 65 pulled 4.2 to 4.5 whichever way
  they were spread, about 140 pulled 3.2 and about 200 pulled 2.8.
- **Many peers cost bytes.** At 32 × 6 a run asked for 5,000 to 6,000
  blocks again while their first request was still out, and 4,800 to 6,000
  copies were thrown away: nearly every repeat arrived twice. The cancel
  sent when one copy wins seldom reaches the other peer before its block is
  on the way. Requests given up after their peer's silence: 255 to 371 a run
  at 32 × 6, 18 and 58 at 32 × 1.
- **CPU does not explain the difference.** CPU per MiB doubled with many
  peers, but the faster setting kept more of the Shield busy (1.6 cores
  against 1.3), and no thread of the engine went above half a core in a
  per-thread sample (`top -H`, six samples 20 s apart, a 32 × 6 playback
  run). One system-wide reading in those samples had 0.8 of the four cores
  idle; what else was busy was not looked at.
- **One peer per circuit fills up slowly.** 20 live peers took 27 to 32 s
  here, and 25 to 93 s (median 56) over all ten runs of the day at
  32 × 1, against 8 to 11 s at six.
  - A circuit tries up to 32 addresses at once, since most never answer. An
    answer that comes once the circuit holds all the peers it may is
    closed, and the close counts as an error. (`on_connected` in
    `vendor/librqbit/src/torrent_state/live/mod.rs` asks for a disconnect,
    `peer_connection.rs` reports it as an error, and `on_peer_died` sets the
    address aside.)
  - The address is dialled again after a growing wait: 10 s or more, then
    six times longer each time, up to an hour. Only a verified piece resets
    the wait, and a peer turned away has delivered none.
  - With one place per circuit, every answer that comes while a circuit
    holds its peer goes this way. So addresses known to answer sit out
    while other circuits are still empty. That is the likely reason for the
    slow fill; it was not measured directly.
- **At about 150 Mbit/s the first buffer came sooner with fewer peers**
  (ready after 33 to 42 s at 32 × 1, 36 to 93 s at 32 × 6), because the
  faster setting filled it faster. At a film's own bitrate it is the other
  way round (below).
- **A small swarm should not notice the setting.** Tears of Steel's 19
  peers fit either way, one to a circuit. It ran only at the default.

## Playback at a fixed bitrate

10 runs, 16:32 to 17:12. Each cell gives the first round's run, then the
second's. The second round met a slower network: the 32 × 1 runs pulled
about a fifth less than in the first.

| circuits × peers each | Mbit/s | ready s | lost s in 120 | network MiB/s | thrown away |
|---|---|---|---|---|---|
| 32 × 1 | 40 | 33.9, 29.3 | 0, 11 | 6.23, 4.87 | 1 %, 10 % |
| 32 × 1 | 60 | 29.6, 31.9 | 29, 80 | 5.93, 5.10 | 4 %, 13 % |
| 32 × 1 | 80 | 35.0, 39.4 | 105, 187 | 6.06, 4.41 | 0.3 %, 12 % |
| 32 × 6 | 25 | 13.1, 14.2 | 48, 63 | 3.24, 3.08 | 18 %, 20 % |
| 32 × 6 | 40 | 25.8, 26.4 | 184, 196 | 2.81, 2.78 | 21 %, 22 % |

- **40 Mbit/s plays with 32 peers:** 0 and 11 s lost in 120. 60 and
  80 Mbit/s do not. 40 Mbit/s is about 36 GB for a film of two hours.
- **The default loses time even at 25 Mbit/s** on this swarm: 48 and 63 s
  in 120.
- **The default is ready sooner:** 13 to 14 s at 25 Mbit/s and 26 s at 40,
  against 29 to 34 s at 40 with one peer per circuit, whose peers come in
  slowly (above).
- **More is thrown away when the stream runs short.** At 32 × 1 it was
  10 to 13 % in the slower second round, when the player was often short of
  its buffer. A stream under four seconds may have three copies of a block
  out and one repeat for every two first requests
  (`vendor/librqbit/src/urgent.rs`).

## 16 circuits

6 runs, 17:13 to 17:32.

| circuits × peers each | runs | live peers | network MiB/s | player MiB/s | 20 live peers after |
|---|---|---|---|---|---|
| 16 × 1 | 2 | 16 | 7.21, 4.62 | 5.73, 3.72 | never |
| 16 × 2 | 2 | 32–33 | 6.34, 6.53 | 5.13, 5.13 | 57 s, 39 s |
| 32 × 1 | 2 | 32–33 | 6.70, 6.86 | 5.15, 5.04 | 57 s, 25 s |

Paired, 16 × 2 less 32 × 1: +0.03 ± 0.06 MiB/s at the player.

- **16 × 2 delivers what 32 × 1 does:** the same number of peers on half
  the circuits.
- **16 peers are too few to rely on:** 7.2 and 4.6 MiB/s.
- The four top-speed runs at 32 × 1 that day averaged 6.83 MiB/s
  (6.39 to 7.38).

## Seen by mistake

Two runs given a mistyped runtime (deleted) asked for a file of several
Gbit/s. A stream whose first buffer does not fit in the read-ahead never
becomes ready: on the Shield that is above about 200 Mbit/s, since ten
seconds of it come to the whole 240 MiB. Meanwhile the read-ahead stood
full for a minute, and the pool shrank to four circuits.

## Not measured here

- Other big swarms: one swarm, one afternoon.
- Decoded playback, and RVAH's own player.
- Live-peer counts between 16 and 32 and between 32 and 65.
- Few circuits with many peers each (such as 4 × 8), which is what the pool
  holds after it shrinks to four circuits.
- How often a piece fails its check: the test build logs nothing of it.
- The Fire TV and the Chromecast.
