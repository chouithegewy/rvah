# rvah-tor: circuits and peers that follow the film

**Status:** approved by the owner on 2026-12-07 ("build"), with his figures
added the same hour. Built on `rvah-tor-peers`.

## What the owner saw and said

Watching the debug display on a TV, on a swarm of more than 600 addresses:
32 peers, 19 circuits ejected, and the circuits opened in their place
without a peer for the rest of the film. His words, in order: "don't shrink
to 4 circuits", "keep all circuits alive", "let a higher bandwidth circuit
handle more peers", "more peers in general", "32 peers is too few", "keep
circuits with connected peers, start more circuits", "dynamically", and
then the figures: 256 circuits for 256 peers on the TV, and a way to try
512 of each.

## What was wrong

- Peers that came during the start stayed where they connected, up to six
  on a circuit. When the limit of 32 peers first applied they were spread
  only if the stream held more than 32. With 32 or fewer, the stream was
  full, a circuit took new peers only up to its share of one, and every
  circuit opened afterwards got nobody. A circuit carries about what one
  peer delivers, so such a stream ran on a dozen circuits with the rest idle.
- Circuits that had brought nothing by the end of the start were closed
  with the peers on them, although those peers had answered and had simply
  not been asked for anything yet.
- A full minute of a full read-ahead closed all but four circuits; growth
  back took fifteen seconds a step and ended for good after one step that
  did not help.
- 32 peers were the most a stream held, whatever its swarm.

## Approaches

- **A, built:** one peer to a circuit, as many peers as circuits, and more
  circuits while the film is short. The unit that carries traffic is the
  pair of a circuit and its peer.
- **B:** keep 32 circuits and raise the peers on each. Measured earlier:
  two peers on a circuit delivered what one did, and about 200 peers on 32
  circuits delivered less than half of what 32 did.
- **C:** a fixed larger pool (256 circuits from the start). It pays for 256
  circuits on every film, also where a tenth of them would do.

## The rules

1. **Spread.** A circuit carries a peer once one has answered through it
   (its handshake came back; a connection that only opened is not one).
   While circuits carry none, peers that share a circuit are moved to them:
   the worst of each sharing group first, as many as there are free
   circuits, never one that alone holds a piece the player needs. They are
   let go without an error and dialled again as peers known to answer, and
   only a circuit with a free place takes them. Nothing more is moved for
   thirty seconds after a move.
2. **The limit follows the circuits.** A stream holds one peer for every
   circuit it has. (A number set with `set_stream_peers` still fixes it,
   for experiments.) When the limit first applies, peers that have
   delivered stay before peers that have not, whatever their circuit.
3. **Growth.** A stream starts with 32 circuits. While the player is behind
   for fifteen seconds and no more than an eighth of the circuits are
   without a peer, the pool doubles, up to the most it may have: 256 by
   default, set with "Most tunnels" in the companion's settings (64 to 512)
   or `RVAH_TOR_MAX_CIRCUITS` on Linux (4 to 1024). A step is judged after
   fifteen seconds: if what arrives has not risen by a tenth, the step's
   circuits that got no peer are closed, those that got one stay, and
   nothing is opened for a minute.
4. **What is closed.** At the end of the start, circuits through which no
   peer answered are replaced once. Later a circuit is replaced when it
   carries no peer, or when its peer has brought nothing at all for three
   ten-second windows while the film wants more and the others deliver. A
   circuit whose peer delivers stays, however slowly. Nothing is closed
   because the read-ahead is full.
5. **The display** says "N peers connected · M addresses known" and
   "N open, K with a peer · E closed as idle …".

## Changed by the review of the first build (the same night)

- Growth does not begin before the start is over, and counts its fifteen
  seconds from there. Grown in the tick the start ended, the first step was
  judged before the peers let go at that moment were back.
- A step that fails closes no circuit a peer is on its way to: one that
  holds a place for a peer being dialled again, or has a connection that
  has not answered yet. Nor is such a circuit replaced as idle.
- The pause after a failed step doubles with every further one in a row
  (60, 120, 240, 480, 960 seconds). Without that, a swarm with nobody left
  had 32 circuits opened and closed every 75 seconds, each announcing to
  every tracker, and a device that is itself the limit was at 256 circuits
  in under three minutes.
- Replacing idle circuits pauses for five minutes after four replacements
  that did not help. It once stopped for the rest of the stream.
- Nothing is moved in the turn in which the limit lets peers go.
- The low-storage mark is shown when the cache is under 128 MiB or the
  read-ahead is cut, not whenever the cache is under its full 256 MiB.

Known and left: a pool that was swapped whole restarts with 32 circuits; a
pool whose size is set ("Tunnel pool" in the companion) does not grow and
holds one peer to a circuit, where it held two; with one peer to a circuit
the rule that peers who delivered stay first decides nothing, and a circuit
of silent peers keeps one until the thirty-second rule replaces it.

Also left, from the same review: with a peer limit set by hand, a peer that
has the whole file and no measured speed yet ranks after peers that have
part of it and a speed; the count of peers at ready includes connections
that have not answered. No test of the engine covers the limit after a
failed step, a pool swapped whole after it grew, the thirty seconds between
two spreads, or a pool size set together with a most.

## Changed after the first film watched with it (2026-12-07, afternoon)

A 26 GiB film on the TV stalled 31 times in nine minutes, every time with
14 to 47 seconds held by the engine and about three in the player: the
bytes did not reach the player in time. Arrival came in bursts of up to
19 MiB/s with seconds of nothing between them, because the cache was full
and asked for nothing until the player had taken some. The pool counted
that as behind ("under the read-ahead and arriving slower than one and a
half times the bitrate") and grew from 32 circuits to 200 on a film that
was never short; the peers it took on slowed the reads of its own player.

- The pool now grows only for a stream that is short of film: with less in
  hand than half its read-ahead. The bitrate is no longer part of that.

- A pool that grew goes back to the size it started with (32) once the film
  has held nine tenths of its read-ahead for a minute: the circuits without
  a peer first, then those that bring least. The owner's word that day
  ("yes"), in place of "nothing is closed": the peers of a grown pool cost a
  calm film its player's reads. Not to four, as before 178771d.

## The player's reads (2026-12-07, evening; the owner's "build")

What starved the player with the film held was found in two places.

- A peer with nothing to ask for woke up to ten times a second and
  searched, under the engine's state lock held for writing, for a piece to
  take whole. With a schedule in force everything in the window is asked
  for through it, and the search finds none. Now a peer makes the next
  search a second after one that found nothing, while a schedule is in
  force.
- The window was recomputed before every read. Now, while the reader is in
  its read-ahead and not looking elsewhere, it is recomputed every 100 ms
  or when the reader has moved a second of film, whichever comes first;
  where the stream is planned from is noted at every read.

Changed by the review of that evening's commits: a film without a runtime
counts a second of film at its planning rate (it had fallen back to every
read); a dip of fewer than five ticks under nine tenths of the read-ahead
does not restart the minute of calm; a pool that has to grow again after it
shrank waits twice as long before it shrinks again (up to 32 minutes).

Known and left, from that review: growth begins when less than half the
read-ahead is in hand, which on a device short of storage (a read-ahead of
4 to 8 seconds) is late, and the owner's to weigh; the shrinking chooses
by bytes delivered and may close the circuit of the only peer that holds a
piece that is needed (the pool grows again); a film whose rate is not
known credits the player with no lead, so it looks short while the player
fills its own buffer; the stream's reach is noted before its window is
applied. One test (`a_stream_over_its_limit_at_ready_...`) fails about one
run in twelve, with and without these changes.

## Not built

The second peer on the fastest circuits once the pool is at its ceiling
(item 5 of the proposal): with a ceiling of 256 it would rarely apply, and
the earlier measurement says a second peer on a circuit adds nothing.

## What is not known

- Whether more than 32 pairs of circuit and peer raise what a TV receives.
  Its own client was the limit at about 5 to 7 MiB/s in the measurements of
  2026-12-03/04; the earlier figure of 200 peers against 32 was taken with
  six peers to a circuit, not one. To be measured on the TV.
- What 256 or 512 circuits cost there in memory and processor time.
- Whether a step's fifteen seconds are enough on a slow device for new
  circuits to show a gain; a step judged too early costs a minute.
- A slow path with a peer that delivers a little is never replaced now.

## Tests

`trim` (which peers move, who stays at the limit), `tunnels` (a peer that
answered), `e2e_tunnels::peers_that_share_a_tunnel_move_to_tunnels_that_carry_none`,
`pool` (what is closed, growth with a limit that follows, the pause),
`local_swarm::a_short_film_whose_tunnels_all_carry_a_peer_gets_more_tunnels_and_more_peers`,
and the earlier tests rewritten where the owner's rule reverses them.
