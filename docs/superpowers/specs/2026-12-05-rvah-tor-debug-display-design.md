# rvah-tor: a debug display in the player

**Status:** approved by the owner on 2026-12-05 ("build debug display"), as
the short design shown to him. Built on `rvah-tor-debug`.

## Why

A 20 GB release failed to start where a 6 GB one played, and nothing on
screen said what the start was waiting for, how fast bytes came in, or what
the circuits were doing. The only numbers shown were the companion's
"Buffering N s of 10 s", which the app does not wait for, and one line in
debug builds. The owner asked for network statistics, circuit health and
speed per circuit in the client video player, switchable, on by default for
now.

## What is built

1. **The companion's status says more.** Three additions, all optional for
   older readers: the piece size of the torrent, the bytes received so far,
   and one entry per circuit: its number, live and connecting peers, bytes
   received, age, and how long its first byte took.
2. **The TV app shows a panel over the player** while a companion stream
   plays or starts, refreshed once a second from that status:

   ```
   Start    34 s of 60 · file known after 21 s · 20.1 GB · pieces 16 MiB · 22.3 Mbit/s
   Stream   held 11 s · read-ahead 28 s · calm · player 6 s / 14 MiB · 0 stalls
   Network  5.8 MiB/s in, needs 2.8 · thrown away 12 MiB · 31 of 190 peers
   Storage  cache 96 of 137 MiB · low storage
   Circuits 32 · 2 swapped · 1 ejected · 0 replaced for bad blocks
     1 0.31   2 0.02   3 --     4 0.44   5 0.12   6 ..     7 0.30   8 0.27
   ```

   Rates are the difference between two readings. A circuit shows its
   MiB/s, `--` when it has peers and brought nothing for five seconds, and
   `..` when it has no peer.
3. **A setting, "Show stream details while playing", on by default**, in the
   app's settings beside the existing one. It applies to release builds too.

## Approaches

- **A, built:** the TV app draws the panel from the companion's status call.
  The companion already answers that call four times a second during a
  start; the app is where the player and its clock are.
- **B:** the companion draws over other apps. Needs the overlay permission
  and puts a second app on screen.
- **C:** log only. It is what exists, and it is why this was asked for.

## Calls made here

- The panel covers the time from the moment the stream is handed to the
  player. Before that (Tor, peers, file list) the existing progress line
  stays; the panel then says how long that took.
- The status is asked once a second on a background thread, with the
  two-second guard the stall notes already use; an unanswered second shows
  "no answer", not old numbers.
- The Start line stays after the first picture as "first picture after N s".
- Text only, top left, small, on a dark plate; no charts.

## Not in this

The fix for big releases failing to start; the same panel for sources that
are not companion streams.
