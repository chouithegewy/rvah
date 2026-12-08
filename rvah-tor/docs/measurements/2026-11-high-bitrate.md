# High-bitrate playback through the tunnel pool, November 2026

What does the pool cost and deliver above the bitrates it was validated at,
and what does a player with its own buffer see? Measured before and after
the scheduler change of `2026-11-24-rvah-tor-high-bitrate-design.md`, and
again after each of the two changes that followed it the same day: the
round trip, and start-up.

| build | what it is | section |
|---|---|---|
| the scheduler of 2026-11-23 | before | "Before" |
| `e671d78` | one block scheduler for the read-ahead | "After" |
| `f960467` | the round trip in the scheduler; the pinned head and tail fetched by it | "After the round trip" |
| `d0f94d5` | start-up: more addresses tried at once, racing by urgency, looks, ready with five seconds | "Start-up" and "The full pass after the start-up work" |
| `9011bd8` | what a review of the start-up work found, corrected | "After the review" |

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

## After the round trip (build `f960467`, 2026-11-25)

What changed since `e671d78` (the design, "Changed on 2026-11-25: the round
trip"): the scheduler measures each peer's round trip and plans with it; a
starving stream races what is due and not everything; a block past the near
zone is asked again only when it is far behind its turn; and the pinned
head and tail of the file are fetched by the scheduler, right after the
near zone, the tail from the end of the file backwards.

The same method and rows, one row at a time with nothing beside it, and
two rows more: the larger film started from its middle (`-f 367`), without
a cache and with a folder as the cache being filled
(`2026-11-cache-duty.md` has that method).

| film, speed | reader | bitrate | runs | ready s | read MiB | stalls | waste, share of read | lost races MiB | cancelled MiB | asked again | given up | CPU s |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Sintel, 1× | paced | 1.2 Mbit/s | 3 | 9.5–15.8 | 16.7 | 0 | 1–2 % | 0.2–0.3 | 0.0 | 10–13 | 5–23 | 3.7–3.9 |
| Sintel, 1× | player | 1.2 Mbit/s | 3 | 8.5–10.9 | 23.6 | 0 | 0–1 % | 0.1–0.2 | 0.0 | 4–17 | 8–30 | 3.9–4.0 |
| Tears of Steel, 1× | paced | 6.2 Mbit/s | 3 | 13.5–15.2 | 89.1 | 0 | 0–3 % | 0.4–2.7 | 0.0 | 23–178 | 7–30 | 7.1–7.5 |
| Tears of Steel, 1× | player | 6.2 Mbit/s | 3 | 13.4–22.3 | 126.2 | 0 | 0–3 % | 0.6–4.1 | 0.0 | 33–310 | 10–29 | 8.5–9.4 |
| Tears of Steel, 3× | player | 19 Mbit/s | 3 | 22.3–36.0 | 357.0–378.1 | 0 | 1–7 % | 2.7–23.8 | 0.0 | 280–2004 | 40–117 | 20.4–23.1 |
| Tears of Steel, 6× | player | 37 Mbit/s | 5 | 20.6–37.5 | 544.9 | 0, 0, 0, 0, 13 | 4–11 % | 20.5–60.3 | 0.0 | 1451–4281 | 3–118 | 27.5–32.6 |
| Tears of Steel, 1×, from the middle | player | 6.2 Mbit/s | 3 | 15.1–17.1 | 126.2 | 0 | 1–3 % | 1.6–2.6 | 0.0–1.6 | 135–218 | 11–66 | 9.4–9.6 |
| the same, filling a cache | player | 6.2 Mbit/s | 3 | 12.2–24.1 | 126.2 | 0 | 3–5 % | 0.8–6.2 | 0.0–2.4 | 36–482 | 19–104 | 12.7–19.6 |

- **All four gates of the design were met on this build.** All 26 runs
  were ready within 60 s (the slowest took 37.5 s). The 12 runs at the
  films' own bitrate had no stall and threw away 3 % at most (the gate is
  15 %; `e671d78` missed it once with 15.5 %). The three runs at 3× had no
  stall.
- **Nothing is cancelled at a start any more.** In the six rows that start
  at the beginning of the film, 0.0 MiB were thrown away as cancelled in
  every run (`e671d78`: up to 9.2 MiB), and no request was sent outside
  the schedule in any of the 26.
- **At 37 Mbit/s** four of five runs played without a stall; the fifth
  stalled 13 times, 18.2 s in all, and took 187 s to play 120 s.
- **A jump** now costs 1.6 to 2.6 MiB of lost races and at most 1.6 MiB
  cancelled, where it had cost 5.5 to 14.3 MiB. After the jump the first
  bytes were read after 1.8 to 2.8 s.
- **Filling a cache brought less in two of the three runs:** 224.0, 34.5
  and 64.0 MiB were fetched for the cache in two minutes, where `e671d78`
  had fetched 174 to 266 MiB. Fetching for the cache starts only while the
  read-ahead is nine tenths full, and on this build it was that full in
  47 % of the samples where it had been in 73 %: a hole past the near
  zone now waits until its request is far behind its turn before it is
  asked again, and while it waits the read-ahead counts as short of full.
  Playback did not suffer (no stall, 3 to 5 % thrown away, nothing
  missed). See "The full pass after the start-up work" for where this
  stands.

What the probes of this change showed, copy by copy, is in the design
("Changed on 2026-11-25: the round trip").

## Start-up (2026-11-25)

The owner's goal, set that day: a start, from Play to picture, in under ten
seconds. What changed for it is in the design ("Changed on 2026-11-25:
start-up"). On the desktop a start is timed from the launch of the CLI with
warm Tor state, so it includes starting Tor (a median of 1.1 s), to "ready".
`scripts/measure-start.sh -p 8 -w 0`, the larger film (6.2 Mbit/s), builds
taking turns run by run on one Tor state.

### More addresses tried at once

Six starts of each build.

| build | what it is | ready s | median | file list to ready, median s |
|---|---|---|---|---|
| `f960467` | a tunnel's 6 places counted the addresses it was still trying | 10.5, 12.9, 20.2, 28.6, 29.9, 31.1 | 24.4 | 12.0 |
| `0768e8f` | a tunnel tries 32 addresses beside its 6 peers | 10.7, 11.4, 12.3, 12.4, 13.2, 14.8 | 12.4 | 7.9 |
| `52d2914` | and a request is raced only by a peer that should answer well before it | 9.0, 10.2, 12.3, 15.1, 15.7, 16.3 | 13.7 | 9.7 |

The third build's rule cost a starving stream a second and a half at the
median (2.8 s over the first five starts of each, when the change was
decided). It was kept for a stream that is short and taken back for one
that is starving (`f57a56f`).

### Ready with five seconds when the stream fills fast

Twenty starts, alternating.

| build | ready s | median | under 10 s | file list to ready, median s |
|---|---|---|---|---|
| `ff41876`: ready with ten seconds | 7.9, 8.2, 9.2, 9.2, 9.3, 9.8, 12.0, 12.2, 13.7, 21.2 | 9.6 | 7 of 10 | 5.3 |
| `9d0482f`: with five when it took in twice its bitrate | 7.6, 8.1, 8.1, 8.6, 8.6, 8.8, 8.9, 8.9, 9.4, 17.4 | 8.7 | 9 of 10 | 4.6 |

In the one start of `9d0482f` that took 17.4 s the stream never took in
twice its bitrate, and waited for the ten seconds: the bar is the old one
when a swarm is slow.

A three-build comparison an hour earlier is not used. From its eighteenth
run on, every build had starts of 88 s and more, with 14 to 16 peers
connected and nothing arriving, the unchanged `0768e8f` among them. Its
first seventeen runs gave medians of 11.7 s (`0768e8f`, six runs), 9.5 s
(`ff41876`, six) and 11.9 s (`eed0859`, five). What it was is not known;
twenty minutes later the comparison above ran clean.

### Where a start goes

A build that prints the moment of every step, six starts. From the first
peer address a tracker names:

| step | median | middle half |
|---|---|---|
| until the file list is there (connect, handshakes, the list) | 1.35 s | 1.15 to 1.7 s (all six) |
| then, for each peer connected again for the film: dialled to connected | 0.46 s | 0.36 to 0.58 s |
| connected to handshake | 0.49 s | 0.39 to 0.63 s |
| handshake to unchoked | 0 | 0 to 0.44 s |
| unchoked to its first block | 0.55 s | 0.42 to 0.80 s |
| dialled to first block | 1.77 s | 1.33 to 2.66 s |

(51 to 98 peers a step.) The first block of a start arrived 0.9 to 1.7 s
after the file list, and five peers were delivering within 2.0 to 3.3 s of
it in the four starts that had that many.

And the film's first seconds, from a build that prints every block, six
starts on `52d2914`. Milliseconds after the first request; *held* is when
the film was there without a gap up to that point, *arrived* when that many
bytes had come in:

| start | 3 s of film: held / arrived | 5 s | 7.4 s | 9.3 s (ready with ten) |
|---|---|---|---|---|
| 1 | 2691 / 2197 | 3876 / 2753 | 4223 / 3267 | 4223 / 3613 |
| 2 | 3980 / 1762 | 5391 / 2261 | 5790 / 3381 | 6085 / 4107 |
| 3 | 8228 / 7493 | 9419 / 8730 | 11355 / 9825 | 11355 / 10531 |
| 4 | 3461 / 2766 | 4200 / 3328 | 4782 / 3950 | 6289 / 4336 |
| 5 | 2671 / 1802 | 2671 / 2183 | 2736 / 2585 | 3159 / 2913 |
| 6 | 7158 / 2144 | 7971 / 3507 | 9479 / 6341 | 9479 / 7819 |

The front of the film trails what has arrived by a quarter of a second to
five seconds. In start 2 two fast peers were given a second and a half of
work each and then slowed to a trickle; their blocks were spread over nine
pieces, and the copies were asked for 1.8 to 3.4 s after the requests. In
starts 4 and 6 a slower peer held blocks of nearly every piece at the front
for 1.1 to 1.4 s each (the others answered in half that). Both are open in
the design.

## The full pass after the start-up work (build `d0f94d5`)

The same eight rows as on `f960467`, one at a time with nothing beside
them but short test builds at low priority.

| film, speed | reader | bitrate | runs | ready s | read MiB | stalls | waste, share of read | lost races MiB | cancelled MiB | asked again | given up | CPU s |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Sintel, 1× | paced | 1.2 Mbit/s | 3 | 5.5–9.1 | 16.7 | 0 | 1–2 % | 0.2–0.4 | 0.0 | 5–13 | 8–16 | 4.7–5.3 |
| Sintel, 1× | player | 1.2 Mbit/s | 3 | 5.8–12.7 | 23.6 | 0 | 1–2 % | 0.3–0.5 | 0.0 | 10–24 | 13–27 | 5.8–7.1 |
| Tears of Steel, 1× | paced | 6.2 Mbit/s | 3 | 8.5–20.8 | 89.1 | 0 | 0–1 % | 0.3–1.0 | 0.0 | 22–82 | 11–84 | 7.6–7.8 |
| Tears of Steel, 1× | player | 6.2 Mbit/s | 3 | 9.9–15.7 | 126.2 | 0 | 0–1 % | 0.4–1.0 | 0.0 | 43–89 | 4–27 | 9.3–10.1 |
| Tears of Steel, 3× | player | 19 Mbit/s | 3 | 15.4–23.8 | 378.1 | 0 | 2–3 % | 7.7–10.2 | 0.0 | 655–755 | 50–83 | 23.0–29.0 |
| Tears of Steel, 6× | player | 37 Mbit/s | 5 | 17.6–37.3 | 544.9 | 0 | 0–8 % | 0.8–42.0 | 0.0 | 115–3277 | 3–82 | 25.1–36.1 |
| Tears of Steel, 1×, from the middle | player | 6.2 Mbit/s | 3 | 7.7–13.2 | 126.2 | 0 | 1–3 % | 1.8–2.2 | 0.0–1.5 | 122–207 | 7–13 | 9.7–10.4 |
| the same, filling a cache | player | 6.2 Mbit/s | 3 | 6.9–10.2 | 126.2 | 0 | 3–5 % | 2.1–3.2 | 1.2–2.8 | 140–238 | 7–107 | 16.0–21.5 |

In each row the first run starts Tor from fresh state, which is where the
upper end of "ready" comes from.

- **All 26 runs played their two minutes without a stall**, the five at
  37 Mbit/s among them, and all were ready within 60 s (the slowest took
  37.3 s). Nothing was asked for outside the schedule.
- **The gates of the design hold with room:** at the films' own bitrate
  1 to 2 % is thrown away where the gate is 15 %.
- **Starts are shorter in every row that begins at the start of a film.**
  Against `f960467`: the smaller film 5.5 to 12.7 s where it was 8.5 to
  15.8 s; the larger 8.5 to 20.8 s where it was 13.4 to 22.3 s; at
  19 Mbit/s 15.4 to 23.8 s where it was 22.3 to 36.0 s.
- **Trying more addresses costs CPU while little else is going on:** the
  smaller film took 4.7 to 7.1 CPU seconds a run where it had taken 3.7 to
  4.0. At 6 Mbit/s and above the difference is inside the spread.
- **A jump** was read from 1.5 to 2.2 s after it.
- **Filling a cache** brought 267.5, 183.5 and 172.5 MiB in two minutes
  beside playback, with 329 to 425 MiB handed to the cache in all and no
  piece missed: where `e671d78` was, and not where `f960467` was (224,
  35 and 64 MiB). This build still counts a read-ahead with one late
  piece in it as not full, which is what the note on `f960467` put the
  two thin runs down to; with three runs a build, that it was the cause
  is not shown. The rule was changed after this pass all the same
  (`8356621`: nine tenths of the read-ahead's pieces held, wherever the
  missing ones are); see below for the row on it.

### After the review (build `9011bd8`)

A review of the start-up work was made on `d0f94d5`. What it found is in
the design ("Changed on 2026-11-25: start-up") and changed three things a
measurement can see: when a stream is ready with five seconds (a known
bitrate, and measured on the pieces of the read-ahead that are held and
not on what arrives), the rule for the cache above, and what a stream
opened before it is ready does to its pool. The CLI opens a stream only
once it is ready, so the pass above stands for everything but the first
two. Those were measured again.

Starts, the build before the review's corrections and the one after
taking turns on one Tor state, ten each:

| build | ready s | median | under 10 s | file list to ready, median s | ready with five seconds |
|---|---|---|---|---|---|
| `8356621` | 6.7, 6.7, 7.5, 7.7, 8.1, 8.3, 9.8, 10.5, 11.3, 14.1 | 8.2 | 7 of 10 | 4.4 | 10 of 10 |
| `9011bd8` | 7.0, 7.1, 7.9, 8.0, 8.1, 8.1, 8.2, 9.4, 10.3, 12.7 | 8.1 | 8 of 10 | 4.4 | 10 of 10 |

Measuring "fills fast" on the read-ahead's own pieces costs a start
nothing here. On this build a start from a cold process, Tor's own
second included, is ready after a median of 8.1 s.

The row that fills a cache, three runs on `9011bd8`:

| ready s | stalls | waste, share of read | lost races MiB | cancelled MiB | CPU s | to the cache MiB | fetched for it MiB | missed |
|---|---|---|---|---|---|---|---|---|
| 8.7–16.0 | 0 | 2–8 % | 1.5–6.5 | 0.8–3.8 | 16.7–18.3 | 336.5–368.0 | 178.5–211.0 | 0 |

The leak audit and its negative control on this build are in
`docs/validation.md`; the device trap is in `2026-11-firetv.md`.

## Not measured

- **The Shield.** It was asleep throughout this work and is never woken
  for a test. A Fire TV stick was measured instead, on the builds from
  `f960467` on: see `2026-11-firetv.md`.
- **A real player on the desktop.** The player model reads the way one
  does; nothing was decoded here. On the Fire TV the app's own player
  decoded both films.
- **More than two films and one swarm each**, and more than three to five
  runs a row. The rows are ranges, not distributions.
- **The default pool of 16** on this desktop: every row used 8, the
  Shield's size.
- **More than one afternoon.** The swarms, the relays and this
  connection were what they were on 2026-11-25.
