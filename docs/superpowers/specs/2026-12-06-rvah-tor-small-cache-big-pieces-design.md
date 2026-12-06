# rvah-tor: what is read comes before the pinned ends

**Status:** approved by the owner on 2026-12-06 ("build the fix"); built on
`rvah-tor-debug`.

## Why

Large releases (20 GB) failed to start on a TV where smaller ones (6 GB)
played. The TV had 0.3 to 0.7 GB of storage free, and the cache budget is
a fifth of what is free: 59 to 145 MiB there. A large release is cut into
pieces of 16 MiB.

The plan for a stream charged the file's pinned head and tail (its first
and last 4 MiB, as whole pieces: two to four pieces) before any read-ahead,
and kept 16 MiB in reserve. With a budget of a few pieces:

- when the pins alone did not fit there was no plan, and the stream died as
  "stalled" the moment its file was known;
- when they did fit and no further piece did, the plan held nothing at the
  read position once the reader left the first piece. Nothing was fetched
  there, and the player's read timed out.

Either way the release was given up within seconds and the next one tried.

## Approaches

- **A, built:** the pinned ends give way to what is being read.
- **B:** a larger budget on small devices (a quarter or a third of what is
  free). It moves the limit without removing it, and takes storage the
  device does not have.
- **C:** refuse such a release at once with a message. The owner's rule is
  that these releases should play.

## The rule

1. As before: what is kept behind shrinks first, then the read-ahead.
2. A plan covers the piece being read and the next (fewer at the end of the
   file, or when the read-ahead wanted is itself shorter). A reader with
   one piece ahead crosses into nothing at every piece.
3. When that does not fit beside both ends, the tail gives way, then the
   head. With room for one piece, that piece is planned. Only when not even
   one piece fits is there no plan.
4. A reader inside the head or the tail is opening the file: both ends
   stay, as long as they fit, so that a start is what it was.
5. A plan says which ends it holds. The engine keeps and schedules those,
   and lets go of the others like any piece outside the window.
6. A jump into a tail that is not held is a move, not a look: the stream is
   planned from there, and from the start again when the reader comes back.

## What it costs

On a short budget a player that reads the index at the end of the file
makes the stream fetch the tail, give up what it had begun at the start,
and fetch that again. That is slower than a start with both ends pinned,
and it is a start.

## Tests

`window::tests` (the rule, and a sweep over piece sizes from 1 to 32 MiB,
budgets from 32 to 160 MiB and positions: a plan fits its budget and has
the piece being read first, and there is none only when one piece does not
fit); `local_swarm::a_film_in_big_pieces_plays_through_a_cache_too_small_to_pin_its_ends`
(a real engine against a local seeder: head, index at the end, five pieces
in a row, a seek; on the code before, the stream is dead before a byte is
read).

## Not done

The budget itself (a fifth of what is free, 256 MiB at most) is unchanged.
A device with less than 160 MiB free is still refused, and one piece larger
than the budget less its reserve cannot be played.
