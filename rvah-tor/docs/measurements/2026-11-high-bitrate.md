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
