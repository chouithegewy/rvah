# Cache duty through Tor, November 2026

What does it cost playback to hand every piece to a cache, and to fetch for
the cache what this session will not play? Measured on the build of
`e671d78` with a folder as the cache (`core/src/dir_sink.rs`), for the design
`2026-11-24-rvah-tor-cache-duty-design.md`. The sender to the person's own
cache server is not built; nothing here measures Veilid.

## Method

- **Binary, film, pool:** as in `2026-11-high-bitrate.md`: the release CLI
  on this desktop, the larger test film at its own bitrate (about
  6.2 Mbit/s), pool of 8, real Tor, a real swarm, the player model with a
  50 s buffer, 120 s played, three runs per row (the first with fresh Tor
  state). The hash is given on the command line and is not recorded.
- **The cache** is a fresh folder for every run, deleted afterwards.
- **Four rows:**
  - *No cache.* The row of the high-bitrate report.
  - *Hand-off only.* A cache that asks for nothing beyond what is played
    (`--cache-want nothing`): every verified piece goes to it before it is
    deleted.
  - *From the middle, no cache.* The player starts 367 s into the film
    (`--play-from-s 367`). This is the control for the next row: the stream
    gets ready at the start of the film, then the player jumps, and that
    jump has a cost of its own.
  - *Fill.* A cache that wants the file (`--cache-want file`), with the
    player starting 367 s in. What lies before that point will not be
    played in this session; capacity that playback leaves over fetches it.
- **Columns** as in the high-bitrate report. *To the cache* is the size of
  the verified pieces handed over; *fetched for it* is the part of that
  which was fetched only for the cache; *missed* counts pieces that were
  deleted before the cache had them.

Reproduce with `scripts/measure-start.sh -n 3 -p 8 -w 120 -B 50` and
`-c nothing` (hand-off only), `-f 367` (from the middle), or
`-f 367 -c file` (fill).

## Results

Ranges over the three runs.

| | ready s | first read after the jump s | stalls | waste, share of read | lost races MiB | cancelled MiB | CPU s | peak cache MiB | to the cache MiB | fetched for it MiB | missed |
|---|---|---|---|---|---|---|---|---|---|---|---|
| no cache | 16.5–36.1 | - | 0 | 1–3 % | 1.1–3.7 | 0.0–0.2 | 8.5–8.9 | 55 | - | - | - |
| hand-off only | 13.9–21.6 | - | 0 | 1–3 % | 1.4–3.4 | 0.0 | 8.6–9.0 | 55 | 151.5–152.5 | 0 | 0 |
| from the middle, no cache | 8.9–20.6 | 2.0–2.5 | 0 | 4–11 % | 3.7–10.5 | 1.8–4.4 | 9.1–9.3 | 55 | - | - | - |
| fill, from the middle | 9.2–18.2 | 1.5–3.1 | 1, 0, 0 | 9–14 % | 8.9–14.6 | 2.6–5.5 | 17.0–19.6 | 65–71 | 333.0–424.5 | 174.0–265.5 | 0 |

All twelve runs played to the end. Every run read 126.2 MiB.

## What the numbers say

- **Handing pieces over costs nothing that shows.** Waste, CPU and start-up
  are those of the row without a cache, there was no stall, and all of the
  152 MiB fetched reached the cache (what was read, the read-ahead held at
  the end, and the pinned tail). No piece was missed.
- **Starting in the middle costs waste by itself.** Without any cache, the
  jump to 367 s left 5.5 to 14.3 MiB thrown away (4 to 11 % of what was
  read), against 1.3 to 3.7 MiB when playing from the start. The stream is
  starving for the first seconds after the jump and races its blocks. The
  fill row has to be read against this row, not against the first.
- **Fill fetched 174 to 266 MiB for the cache in two minutes of playback**,
  beside the 126 MiB the player read: 1.4 to 2.2 MiB a second, averaged
  over the run, of capacity that playback did not need. It threw away
  11.6 to 17.2 MiB in all, against 5.5 to 14.3 MiB for the same jump
  without a cache: 3 to 5 % of everything fetched. With three runs each,
  that is no more than "about the same, perhaps a few megabytes more".
- **Fill costs CPU in proportion to what it fetches:** 7.8 to 10.4 CPU
  seconds more than the control for 174 to 266 MiB, about 4 CPU seconds per
  100 MiB on this desktop. Here that is nothing. On the Shield CPU is what
  limits playback (about one core per 10 Mbit/s), which is why the design
  holds fill to 4 Mbit/s on devices with four cores or fewer. That cap was
  not in effect in these runs (32 cores), and fill has not been run on the
  Shield.
- **One stall of 1.2 s in one of the three fill runs.** It came 18 to 21 s
  into the run, right after the jump to the middle; the player was never
  without video again in that run. Nothing had been staged or fetched for
  the cache by then (that began at 50 s: fill starts only once the stream is
  calm with a full read-ahead). The control row went through the same
  starving seconds after its jump without a stall. Three runs of each do not
  settle whether the cache had any part in it; nothing in the run points to
  one.
- **The staging limit held.** The cache peaked 10 to 16 MiB above the rows
  without fill; the limit is 32 MiB.

## The two rows from the middle, on the later builds

The table above is build `e671d78`. The scheduler changed three times
after it the same day, and each time the two rows that start from the
middle of the film were run again (three runs each; the method is the
same, the full tables are in `2026-11-high-bitrate.md`).

| build | no cache: lost races + cancelled MiB | fill: stalls | fill: waste | fill: to the cache MiB | fill: fetched for it MiB | missed |
|---|---|---|---|---|---|---|
| `e671d78` | 5.5–14.3 | 1, 0, 0 | 9–14 % | 333.0–424.5 | 174.0–265.5 | 0 |
| `f960467` (the round trip) | 1.6–4.2 | 0 | 3–5 % | 194.0–383.5 | 34.5–224.0 | 0 |
| `d0f94d5` (start-up) | 1.8–3.7 | 0 | 3–5 % | 329.0–424.5 | 172.5–267.5 | 0 |
| `9011bd8` (after the review) | not run again | 0 | 2–8 % | 336.5–368.0 | 178.5–211.0 | 0 |

- **A jump costs a third of what it did.** The stream after a jump is
  starving, and since the round trip is in the scheduler a starving
  stream races what is due and not everything.
- **Fill brought little in two runs of `f960467`** (34.5 and 64.0 MiB) and
  was back where it had been on the next build. Fetching for the cache
  runs only while the read-ahead is full, and full was counted from the
  read position without a gap, so one late piece far ahead made a
  read-ahead that was nearly all there look half empty; on `f960467` a
  hole past the near zone had begun to wait longer before it was asked
  again. Whether that was what thinned those two runs was not shown: the
  next build still had the rule and fetched 172.5 to 267.5 MiB. The rule
  is changed all the same since `8356621` (nine tenths of the
  read-ahead's pieces held, wherever the missing ones are), and the last
  row is with it.

## Not measured

- A cache that is slower than the film and a cache that fails are covered
  by tests through the engine (`core/tests/cache_duty.rs`), and room that
  shrinks while pieces are staged by the planner's own tests
  (`core/src/cache_duty.rs`). A cache that hangs has no test. None of
  these was run through Tor.
- `--cache-want everything` (the other files of a torrent).
- The Shield, where the CPU cost above matters.
- Sending to a cache server: the sender, Veilid and the server do not exist
  yet. The folder cache writes at disk speed, so "the cache keeps up" was
  true in every run here.
