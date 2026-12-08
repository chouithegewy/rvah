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

(As corrected the same night after a fresh review of the first version,
which planned one piece where one fitted and kept both ends while the file
was being opened. A seek one piece back then ended the stream.)

1. The engine does not let go of the piece a reader is on, nor of the one
   after it. Room for those two is set aside first, whether the read-ahead
   wants the second or not. When they do not fit, there is no plan.
2. The ends of the file are pinned as far as they fit beside those two:
   the tail gives way first, then the head. Which ends are held depends on
   the piece being read, not on where in it the reader is.
3. Then as before: what is kept behind shrinks first, then the read-ahead.
4. A plan says which ends it holds. The engine keeps and schedules those,
   and lets go of the others like any piece outside the window.
5. A jump into a tail that is not held is a move, not a look: the stream is
   planned from there, and from the start again when the reader comes back.
6. A look ends when the plan stops holding what is looked at (the budget
   follows free storage and can fall while a film plays): the stream is
   then planned from where the reader is.

With pieces of 16 MiB: 48 MiB of budget play (two pieces and the reserve),
64 hold the tail at the start as well, and 80 hold both ends anywhere.

## What it costs

On a budget under 64 MiB a player that reads the index at the end of the
file makes the stream fetch the tail, give up the second piece it had begun
at the start, and fetch that again. That is slower than a start with both
ends pinned, and it is a start.

## Tests

`window::tests`: the rule; which ends are held does not change inside a
piece; a sweep over piece sizes from 1 to 32 MiB, budgets from 32 to 160
MiB, three bitrates, files with a short last piece, files smaller than a
piece, positions up to and past the end, with and without a read-ahead
that is kept: a plan fits its budget together with the two pieces, has the
piece being read first and the next when the read-ahead reaches it, and
there is none only when the two do not fit.

`local_swarm` (a real engine against a local seeder, 16 MiB pieces):
- `a_film_in_big_pieces_plays_through_a_cache_too_small_to_pin_its_ends`:
  59 MiB; head, index at the end, five pieces in a row, a seek. On the
  code before the fix the stream is dead before a byte is read.
- `a_pinned_tail_is_looked_at_and_let_go_on_a_budget_of_a_few_pieces`
- `a_seek_one_piece_back_does_not_end_a_stream_on_a_small_cache`
- `a_look_into_a_tail_the_budget_no_longer_holds_moves_the_stream_there`

## Left for later

- A release whose two pieces do not fit dies as "stalled" when its file is
  known. It should say that storage is short.
- When a jump to the tail is a move, the stream counts its first buffer at
  the index read, and trims its peers early.
- A visit to the last piece on a short budget pins the head again, and
  fetches a piece that is not needed there.

## Not done

The budget itself (a fifth of what is free, 256 MiB at most) is unchanged.
A device with less than 160 MiB free is still refused.
