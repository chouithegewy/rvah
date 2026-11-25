# High-bitrate playback through the tunnel pool, November 2026

What does the pool cost and deliver above the bitrates it was validated at,
and what does a player with its own buffer see? Measured before and after
the scheduler change of `2026-11-24-rvah-tor-high-bitrate-design.md`.

## Method

- **Binary:** `rvah-tor-cli start`, release build, on this desktop (32
  cores, a home connection), pool of 8, through real Tor to real swarms.
- **Films:** Sintel (about 1.2 Mbit/s, 129 MB) and Tears of Steel (about
  6.2 Mbit/s, 571 MB), both freely licensed, with healthy swarms. Hashes are
  given on the command line and are not recorded.
- **Higher bitrates.** No freely licensed film with a healthy swarm above
  8 Mbit/s was found. The transport does not look inside the file, so the
  larger film is played faster: the CLI is told a third or a sixth of its
  real running time, the engine sizes its window for three or six times the
  bitrate (about 19 and 37 Mbit/s), and the reader consumes at that rate.
  This tests the transport and the scheduler. It does not test decoding.
- **Two readers.**
  - *Paced:* reads at exactly the bitrate, with no buffer of its own. This
    is the reader of the earlier measurements.
  - *Player:* a model of a real player (`--player-buffer-s 50`). It reads
    as fast as it is served until it holds 50 s of video beyond its
    playback clock, then at playback speed. A stall is counted when the
    clock catches up with what was delivered for more than a second.
- **Runs:** three per row, in sequence; the first with fresh Tor state
  (cold), the others warm. 120 s played. The two films ran side by side.
- **Waste** is everything received and thrown away, by cause: copies that
  lost a race, and blocks that arrived for a request cancelled when the
  window moved (before the change this includes pieces discarded when they
  came within 10 s of the read position). It is given as a share of the
  bytes the reader read.
- **CPU** is the process's user and system time. On this desktop it is not a
  limit; it is recorded because on the Shield it is.

Reproduce a row with
`scripts/measure-start.sh -n 3 -p 8 -w 120 -B 50 "Title=<hash>:<runtime s>"`
(`-B 0` for the paced reader; a third of the runtime for 3×).

## Before (the scheduler of 2026-11-23)

Ranges over the three runs.

| film, speed | reader | bitrate | ready s | read MiB | stalls | waste, share of read | lost races MiB | cancelled MiB | CPU s |
|---|---|---|---|---|---|---|---|---|---|
| Sintel, 1× | paced | 1.2 Mbit/s | 8.0–14.9 | 16.7 | 0 | 23–34 % | 1.6–2.4 | 1.4–4.0 | 4.3–5.4 |
| Sintel, 1× | player | 1.2 Mbit/s | 10.5–12.2 | 23.6 | 0 | 35–68 % | 1.0–2.2 | 6.8–13.8 | 5.0–5.8 |
| Tears of Steel, 1× | paced | 6.2 Mbit/s | 15.1–18.4 | 89.1 | 0 | 17–26 % | 9.1–13.4 | 5.3–12.3 | 10.0–14.8 |
| Tears of Steel, 1× | player | 6.2 Mbit/s | 15.4–27.6 | 126.2 | 0 | 66–139 % | 18.4–39.0 | 59.1–135.9 | 17.4–25.3 |
| Tears of Steel, 3× | player | 19 Mbit/s | 21.9–29.4 | 366–378 | 0 | 35–79 % | 50.9–79.0 | 82.8–209.5 | 39.3–42.0 |
| Tears of Steel, 6× | player | 37 Mbit/s | 29.2–34.7 | 544.9 | 0 | 59–100 % | 147.7–292.5 | 171.2–251.2 | 40.3–43.7 |

All 18 runs played to the end with no stall.

What the numbers say:

- **It plays 37 Mbit/s on the desktop** from a healthy swarm with a pool of
  8. Speed was not the problem there.
- **A real player doubles the waste.** With the player model the larger
  film threw away 66 to 139 % of what it played, against 17 to 26 % with
  the paced reader. The player reads ahead into its own buffer, so nothing
  is "buffered" behind the read position and the scheduler stays in its
  most urgent mode.
- **Most of it is cancelled work, not lost races:** 59 to 136 MiB cancelled
  against 18 to 39 MiB of lost races at 1× with the player. That is pieces
  being discarded as they come within 10 s of the read position.
- **At 3× and 6× between a third and all of the video is fetched twice.**
  On a device limited by CPU, that is the difference between playing and
  not.
- **Start-up grows with the bitrate** (22 to 35 s at 3× and 6×), because
  10 s of video is 23 and 46 MB there.

## After (build `e671d78`, 2026-11-25)

The same method and the same rows, with five runs at 6×. Two rows ran side
by side at a time, the larger film's rows beside the cache-duty rows of
`2026-11-cache-duty.md` and the smaller film's. Two columns are new:
*asked again* is the number of blocks requested a second time while their
first request was still open (it was late, or the stream was behind and
raced it), and *given up* the number requested again because the first
request was lost: its peer had sent nothing for 5 s, or had choked us for
over a second. A block is 16 KiB.

| film, speed | reader | bitrate | runs | ready s | read MiB | stalls | waste, share of read | lost races MiB | cancelled MiB | asked again | given up | CPU s |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Sintel, 1× | paced | 1.2 Mbit/s | 3 | 7.4–13.2 | 16.7 | 0 | 1–11 % | 0.2–1.8 | 0.0–0.1 | 9–104 | 3–38 | 3.7 |
| Sintel, 1× | player | 1.2 Mbit/s | 3 | 7.3–24.4 | 23.6 | 0 | 1–7 % | 0.2–1.1 | 0.0–0.5 | 24–67 | 10–44 | 3.6–3.8 |
| Tears of Steel, 1× | paced | 6.2 Mbit/s | 3 | 14.5–15.3 | 89.1 | 0 | 3–16 % | 2.3–4.6 | 0.4–9.2 | 154–247 | 5–74 | 7.1–7.6 |
| Tears of Steel, 1× | player | 6.2 Mbit/s | 3 | 16.5–36.1 | 126.2 | 0 | 1–3 % | 1.1–3.7 | 0.0–0.2 | 81–275 | 4–46 | 8.5–8.9 |
| Tears of Steel, 3× | player | 19 Mbit/s | 3 | 23.4–31.4 | 378.1 | 0 | 0–3 % | 0.9–9.5 | 0.0–0.2 | 101–673 | 2–38 | 21.3–21.9 |
| Tears of Steel, 6× | player | 37 Mbit/s | 5 | 24.1–70.7 | 536–545 | 0, 65, 8, 0, 0 | 2–14 % | 8.2–73.9 | 0.0–5.3 | 567–5278 | 6–163 | 24.9–34.0 |

All 20 runs played their 120 s. The 15 runs at 1× and 3× had no stall. Two
of the five at 6× stalled; that row has a section of its own below.

Side by side with the scheduler of 2026-11-23:

| film, speed | reader | ready s before | after | waste before | after | CPU s before | after |
|---|---|---|---|---|---|---|---|
| Sintel, 1× | paced | 8.0–14.9 | 7.4–13.2 | 23–34 % | 1–11 % | 4.3–5.4 | 3.7 |
| Sintel, 1× | player | 10.5–12.2 | 7.3–24.4 | 35–68 % | 1–7 % | 5.0–5.8 | 3.6–3.8 |
| Tears of Steel, 1× | paced | 15.1–18.4 | 14.5–15.3 | 17–26 % | 3–16 % | 10.0–14.8 | 7.1–7.6 |
| Tears of Steel, 1× | player | 15.4–27.6 | 16.5–36.1 | 66–139 % | 1–3 % | 17.4–25.3 | 8.5–8.9 |
| Tears of Steel, 3× | player | 21.9–29.4 | 23.4–31.4 | 35–79 % | 0–3 % | 39.3–42.0 | 21.3–21.9 |
| Tears of Steel, 6× | player | 29.2–34.7 | 24.1–70.7 | 59–100 % | 2–14 % | 40.3–43.7 | 24.9–34.0 |

### The gates of the design

| gate | result |
|---|---|
| Start-up no worse than before: at least 80 % ready within 60 s | met: 19 of 20 (one 6× run took 70.7 s) |
| At the films' own bitrate, no stall over 1 s | met: 12 of 12 |
| At the films' own bitrate, duplicates under 15 % of the video with either reader | **missed once:** 11 of 12; one paced run of the larger film threw away 15.5 % |
| At 3×, plays without a stall over 1 s | met: 3 of 3 |

The run that missed threw away 9.2 MiB of cancelled work in its first 24 s
and almost nothing after; its lost races were 4.6 MiB. See "What is still
thrown away".

### What the numbers say

- **The duplicates are gone from playback.** With a real player's reading
  the larger film threw away 66 to 139 % of what it played; now 1 to 3 %.
  At 3× it was 134 to 288 MiB a run; now 0.9 to 9.8 MiB.
- **CPU per run is about half** where it was dominated by duplicates:
  8.5 to 8.9 CPU seconds against 17.4 to 25.3 for the larger film with the
  player, 21 to 22 against 39 to 42 at 3×. This is the number that decides
  what the Shield can play.
- **Start-up is where it was.** The ranges overlap in every row; the
  slowest start at 1× or 3× took 36.1 s (a cold run).
- **What is still asked twice is small.** At 1× with the player 81 to 275
  blocks a run were asked again while their first request was open, 1.3 to
  4.3 MiB.

### 37 Mbit/s

6× is not a gate (the design asks for 3×). It is where a pool of 8 on this
connection has nothing to spare, so it shows what happens at the edge.

| | runs | without a stall | ready s | took s to play 120 s | waste, share of read | CPU s |
|---|---|---|---|---|---|---|
| scheduler of 2026-11-23 | 3 | 3 | 29.2–34.7 | 120 | 59–100 % | 40.3–43.7 |
| `848772a`, in a full pass of its own | 5 | 5 | 18.8–32.9 | 120 | 1.5–3.7 % | 21.2–27.7 |
| `e671d78`, in the pass above | 5 | 3 | 24.1–70.7 | 120–302 | 2.5–13.6 % | 24.9–34.0 |
| `848772a`, paired | 5 | 5 | 22.4–30.6 | 120 | 1.7–6.6 % | 22.9–29.5 |
| `e671d78`, paired | 4 | 4 | 15.7–25.0 | 120 | 0.7–1.6 % | 21.9–24.5 |

`848772a` is this work three engine commits earlier, before the last
changes to what happens when a peer chokes us and serves us again. It had
been through the same full pass.

In the pass above, the first three runs of the row were slow from their
first seconds. Fetching the torrent's metadata took 13.6 s, 20.6 s and
4.1 s, and the first buffer 55 s, 71 s and 30 s. The second run averaged
15 Mbit/s of the 37 it needed: it took 302 s to play 120 s, with 65 stalls
of over a second (108 s in all). The third took 176 s
(8 stalls, 14 s). The first played without a stall and threw away 13.6 %.
The last two runs of the same row were ordinary.

To tell a regression from a slow quarter of an hour, the two builds were
then run in turn on one Tor state, nine runs, with nothing else running
on the machine but one short test build and test:

| run | build | ready s | stalls | waste, share of read | lost races MiB | cancelled MiB | asked again | given up | CPU s |
|---|---|---|---|---|---|---|---|---|---|
| 1 | `848772a` | 27.4 | 0 | 1.7 % | 8.0 | 1.4 | 786 | 35 | 22.9 |
| 2 | `e671d78` | 15.7 | 0 | 0.9 % | 5.1 | 0.0 | 345 | 10 | 21.9 |
| 3 | `848772a` | 22.4 | 0 | 4.8 % | 25.1 | 1.1 | 2389 | 0 | 28.5 |
| 4 | `e671d78` | 25.0 | 0 | 1.6 % | 8.9 | 0.0 | 852 | 36 | 24.5 |
| 5 | `848772a` | 30.6 | 0 | 5.8 % | 17.6 | 14.1 | 1422 | 32 | 29.5 |
| 6 | `e671d78` | 23.0 | 0 | 0.7 % | 3.5 | 0.1 | 302 | 0 | 24.5 |
| 7 | `848772a` | 22.7 | 0 | 6.6 % | 21.1 | 14.7 | 1546 | 21 | 24.9 |
| 8 | `e671d78` | 18.3 | 0 | 0.8 % | 4.2 | 0.0 | 323 | 19 | 22.3 |
| 9 | `848772a` | 24.5 | 0 | 3.2 % | 17.4 | 0.0 | 1405 | 17 | 25.8 |

Neither build stalled, and the final one threw away less than the run
before and the run after it every time. The stalls are therefore not put
down to the last three commits.

What made those three runs slow was not found. The smaller film's rows
ran beside the first two. Local test builds and test runs went on beside
the second to the fifth, of which the last two were ordinary, and the
first was slow with none running; so the machine's own load does not
explain it. Two things are known that fit, and neither was shown to be the
cause:

- All circuits of a pool leave through one guard relay, and the pool
  replaces a tunnel only when it has carried under a quarter of the others'
  median for half a minute. Circuits that are slow together stay.
- The scheduler measures a peer's speed over the time its requests were
  outstanding. On a circuit a second or more away that is the round trip,
  not what the circuit carries, and a stream that is starving then asks
  such a peer for very little (the design, under "Open").

What the row does say: at this bitrate, on this connection, a pool of 8
that falls behind does not catch up again within the run.

### What is still thrown away

- **Cancelled work at start-up.** In this pass it was under 1 MiB in every
  run but two: 9.2 MiB in the first 24 s of the run that missed the gate,
  and 5.3 MiB spread over one 6× run.

  To find the cause, a build that prints why each answer is thrown away
  was run for eight more starts of the larger film (paced, 45 s played).
  All 253 cancelled blocks (4.0 MiB) were blocks of the file's last pieces,
  arriving after their piece had been taken over by another peer; none
  came through the scheduler. The file's first and last megabytes are
  pinned and fetched as whole pieces by the engine's own logic, outside
  the block scheduler, and in that logic a peer with nothing else to do
  may take a piece over from a slower one. The requests of the peer it was
  taken from are cancelled, and their answers arrive anyway. Pieces were
  taken over 19 times, in four of the eight starts; in one start two peers
  took the same piece from each other seven times in 29 s. The 9.2 MiB of
  the pass was not reached again (the most was 1.7 MiB), so that run is
  put down to the same cause without having been seen.
- **Lost races when a stream is behind.** A stream that is starving asks
  for the blocks the player is waiting for on up to three tunnels. At the
  films' own bitrate that was 0.2 to 4.6 MiB a run, which on the smaller
  film can still be a tenth of what was read (1.8 MiB of 16.7). In the
  three slow 6× runs it was 41 to 74 MiB, 8 to 14 %.
- **A jump.** Starting in the middle of the film cost 5.5 to 14.3 MiB in
  the three runs of `2026-11-cache-duty.md`: the stream is ready at the
  start of the film, and the jump leaves it starving for some seconds.

### Not measured

- **The Shield.** It was asleep throughout this work and is never woken
  for a test. None of the numbers above are from the device this is for.
  CPU is its limit, and CPU per megabit about halved here; that is a reason
  to expect more of it, not a measurement.
- **A real player.** The player model reads the way one does; nothing was
  decoded.
- **More than two films and one swarm each**, and more than three to five
  runs a row. The rows are ranges, not distributions.
- **The default pool of 16** on this desktop: every row used 8, the
  Shield's size.
- **The round trip of the circuits**, which decides how much the open
  point about speed in the design matters.
