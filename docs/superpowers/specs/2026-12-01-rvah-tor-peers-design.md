# rvah-tor: fewer, faster peers, and the right peer blamed for a bad block

**Status:** approved 2026-12-01 (see "Decided by the owner"); being built
on branch `rvah-tor-peers`. A builder check was done before approval (see
"Calls made here").
**Evidence:** [many peers on the Shield](../../../rvah-tor/docs/measurements/2026-11-shield-many-peers.md),
and the code as of `39f0407`.

## Why

The owner's aim is a UHD film through Tor on the Shield without a stop.
Three things stand in the way:

1. **Too many peers on a big swarm.** Each of the engine's 32 circuits may
   hold six peers. A popular release has hundreds of seeders, so the engine
   connects about 200, and on the Shield it then pulls 2.8 MiB/s.
   - With one peer per circuit (about 32 live) it pulls 6.8 MiB/s.
   - It then plays 40 Mbit/s without loss. The default loses 48 to 63 s in
     120 even at 25 Mbit/s.
   - It throws away 0.3 to 13 % of what it downloads, against 16 to 22 %.
   - The number of live peers sets the speed, not the number of circuits:
     16 circuits of two peers deliver what 32 of one do.
2. **One peer per circuit starts slowly.** 20 live peers came after 25 to
   93 s, against 8 to 11 s. At 40 Mbit/s the stream was ready after 29 to
   34 s, against 26 s.
   - A circuit tries up to 32 addresses at once, since most never answer.
     When a second one answers on a circuit that is already full, it is
     closed.
   - That close goes down the error path (`on_connected` and
     `on_peer_died` in `vendor/librqbit/src/torrent_state/live/mod.rs`). The
     address is dialled again only after a growing wait: 10 s or more, then
     six times longer each time, up to an hour.
   - Only a verified piece resets the wait, and a peer turned away has
     delivered none. So peers known to answer sit out while circuits stay
     empty.
3. **A failed piece check blames the wrong peer.** The scheduler assembles
   a piece from blocks of many peers on many circuits, and a piece has one
   SHA-1.
   - When the check fails (`write_to_disk`, same file), the engine
     disconnects the peer whose block completed the piece. That was right in
     stock librqbit, where one peer sent a whole piece. Here it is mostly an
     innocent peer, and even that one is dialled again after the wait.
   - The peer that sent the bad block stays connected.
   - Tor protects the bytes only as far as the exit relay; from there to the
     peer they travel as plain TCP. So a tampering exit spoils blocks from
     every peer on its circuit, and nothing looks at circuits.

## Goals

1. On a big swarm, about 32 live peers once the stream is ready: the
   fastest, spread over the circuits. They should deliver at least what one
   peer per circuit did: 6 MiB/s or more on the Shield, and 40 Mbit/s
   playing without loss.
2. A start as fast as today's.
3. No address that has answered is wasted. One turned away for lack of
   room, or let go as slower, is dialled again soon, before addresses never
   tried, and without flooding the circuits.
4. A failed piece check finds the block that was bad. Its circuit is
   replaced, and its sender is banned once it has sent bad blocks through
   two circuits.
5. The engine's status counts all of it.

## Non-goals

- The block size: 16 KiB stays (BEP 3; peers may refuse larger requests).
- BitTorrent v2 hashes, and letting the player read a piece before its
  check (a bad peer could then feed the decoder unchecked bytes).
- The rules for copies of late blocks. Fewer peers already cut the waste;
  look again after measuring.
- The number of circuits (32, decided 2026-11-30) and the pool's rules,
  apart from two changes (below).
- Keeping the fastest peers over time beyond what the pool's rotation of
  weak circuits already does.
- A file too heavy for the read-ahead (in the measurements note): separate.

## Anti-goals

- A first picture later than today's on the test films (the ten-second
  start).
- Fewer peers on a small swarm.
- Letting go of the only peer that holds a piece the player needs.
- Banning a peer on a guess.
- Any connection outside Tor: the fail-closed rule and the leak audit hold
  as they are.

## Constraints

- The engine's changes are patches to the vendored librqbit, listed in
  `rvah-tor/vendor/UPSTREAM.md` with the prefix `engine:`.
- The Shield's userspace is 32-bit ARM, with four cores.
- Test hashes stay on the command line; the stand-in for a popular release
  is a large free file (the measurements used the Ubuntu ISO).
- The pool shrinks toward four circuits when the read-ahead is full, to
  spare Tor's volunteer relays (companion design, "The pool"). That stays.

## What was measured

| setting | live peers | network MiB/s | thrown away | 20 live peers after | 40 Mbit/s: lost s in 120 | ready at 40 Mbit/s |
|---|---|---|---|---|---|---|
| 32 circuits × 6 (default) | about 200 | 2.8 | 16–22 % | 8–11 s | 184, 196 | 26 s |
| 32 × 1 | about 32 | 6.8 | 0.3–13 % | 25–93 s | 0, 11 | 29–34 s |
| 16 × 2 | about 32 | 6.4 | 5–6 % | 39–57 s | not run | not run |

Top speed over 180 s; playback over 120 s behind a 30 s buffer. The rest,
and the method, are in the note.

## Approaches considered

### How many peers

- **A. One peer per circuit.** `PEERS_PER_TUNNEL` goes from 6 to 1.
  - It is one line, and it is the setting that was measured.
  - It keeps the slow start above.
  - After a minute with the read-ahead full, the pool shrinks to four
    circuits, so the stream then has four peers.
  - The pool judges a circuit and its one peer together, so a slow peer
    costs a new circuit.
- **B. 32 live peers for the stream, from the start.** Circuits keep room
  for six, and the stream stops taking peers at 32.
  - Peers come in fast, but 32 peers fetch the first buffer instead of about
    200. Whether that is slower was not measured.
  - The 32 bunch on the circuits that answered first, and others hold none.
    The pool replaces circuits that deliver nothing as weak, again and again
    until it stops rotating. After that it no longer replaces slow circuits
    either.
- **C. Many until ready, then about 32 (recommended).**
  - Until the stream is ready, nothing changes.
  - At ready, if more than 32 peers are live, each circuit keeps its
    fastest up to its share of 32 (one each at 32 circuits), and the rest
    are let go.
  - Addresses known to answer are dialled first.
  - The start is today's. After it the stream gets what one peer per
    circuit measured, with each circuit's fastest peer rather than its
    first.
  - It is the most work of the three.

If the owner wants the gain before C is built, A is the interim: one line,
with the costs above. Phase 1 below would ease its slow start.

### Blame for a bad block

- **Keep today's rule.** It is wrong most of the time once pieces come
  from many peers.
- **Compare the blocks once the piece passes (recommended).** This is
  libtorrent's "smart ban". On a failure it keeps a digest of each block
  and who sent it; once the piece passes, each block that differs names its
  sender and its circuit. It is exact, costs nothing until a piece fails,
  and needs no v2 hashes.
- **Fetch a failed piece again from one trusted peer.** This also names the
  sender. But the piece then waits on one peer, at the front of the stream,
  where speed matters most.

## Design

### Peers: many until ready, then about 32

1. **A new constant,** `STREAM_PEERS = 32`, goes in `core/src/engine.rs`
   next to `PEERS_PER_TUNNEL` (6) and `ATTEMPTS_PER_TUNNEL` (32), which stay
   as they are.
2. **Until ready, nothing changes.** Ready means the first time the
   stream's first buffer is in: `first_buffer` in the engine's pool loop.
   - **Or fifteen seconds after the circuits open, whichever comes first**
     (changed 2026-12-02, after the owner's first film on the Shield): the
     moment the pool's own start-up ends and silent circuits are dropped.
   - Ready alone was a trap. RVAH opens the stream early and plays what it
     gets. With a film whose bitrate is above what some 190 peers deliver
     (about 1.8 MiB/s in the paired runs), the first buffer then never
     fills, the limit never comes, and the stream stays slow for good: the
     film showed a picture after 35 s, played two seconds and starved.
   - The command line's player waits for ready before it reads, so the
     paired runs did not show it.
   - After fifteen seconds the peers that deliver have a measured speed
     for the choice of whom to keep.
3. **From ready on, the stream holds at most `STREAM_PEERS` live peers.**
   A circuit holds at most its share: `clamp(ceil(STREAM_PEERS / circuits),
   1, 2)`. That is one peer at 32 circuits, and two at 16 or fewer.
   - The share is worked out again when the pool changes size.
   - It limits new peers only: a circuit holding more keeps them.
   - With both limits the total never passes 32, however the pool shrinks
     and grows.
   - Why at most two: 16 × 2 delivered what 32 × 1 did. But with about
     20 peers, 8 circuits (about three peers each) pulled less than 32 (one
     each): the 32 pulled a fifth more (see
     [circuits and read-ahead](../../../rvah-tor/docs/measurements/2026-11-shield-circuits.md)).
4. **The trim, once, at ready, and only if more than 32 peers are live.**
   - Each circuit keeps its best peers, up to its share. A peer with the
     whole file comes before one with part of it; then the faster, by the
     scheduler's measured speed (`peer_speed` in
     `vendor/librqbit/src/urgent.rs`); peers of unknown speed rank last.
   - The rest are let go.
   - No piece of the read-ahead is left without a holder: where none of the
     kept peers has it, its best holder stays too, whatever the limit. The
     stream is full afterwards and dials nobody, so such a piece would not
     arrive.
   - A peer whose circuit the pool has just removed is not counted: it is
     on its way out.
   - A circuit left without a peer takes one under rule 5.
   - A small swarm, with 32 peers or fewer, loses none, however they are
     spread.
5. **Dialling again.**
   - A peer turned away for lack of room, or let go by the trim, is closed
     without counting as an error. It is then known to answer.
   - An address known to answer waits 10 s, then comes before every
     address never tried: first those turned away, then those let go.
   - At most one address known to answer is tried for each free place in
     the stream. So a free place does not dial 32 of them at once just to
     turn 31 away.
   - Addresses never tried are dialled as today (up to 32 at a time on a
     circuit), and after ready only while no address known to answer is
     waiting.
   - An address that does not answer, or fails, waits as today.
   - All this holds before ready too. There, a free place is any room a
     circuit has (six peers each).
6. **Refill as today.** A new peer goes to the circuit with the fewest. So
   a circuit the pool opens or replaces after ready gets an address known
   to answer, often one the trim let go.
7. **Two changes to the pool,** both from ready on.
   - **It does not grow where more circuits would add no peer:** while the
     stream holds all the peers it may, or while its circuits already have
     a place for every one of them (sixteen circuits of two).
     - New circuits could then take no peers, so the step would be judged
       useless.
     - A useless step stops growth for the rest of the stream
       (`growth_stopped` in `core/src/pool.rs`), and the next shrink after
       a full minute would then leave it stuck with four circuits.
     - So after its first shrink the pool lives between four and sixteen
       circuits, with two peers each.
   - **A circuit that holds no peer while the stream is full is not
     rated.** It can get no peer, so its silence says nothing about it.
     Replaced as weak, its replacement would do no better, and after four
     such replacements the pool stops replacing weak circuits altogether.
   - Shrinking and the rest of rotation are unchanged. At one peer per
     circuit, the rotation of weak circuits also replaces slow peers, as it
     did in the measured runs (18 to 48 circuits replaced a run at 32 × 1).

### Blame for a bad block

1. **On a failed check,** before the piece is fetched again, its blocks are
   read back from storage. For each block the engine keeps:
   - a SHA-1 digest;
   - the peer that sent it;
   - the circuit it came through.

   `urgent.rs` knows each block's winner. A piece fetched whole outside the
   schedule had one peer.
2. **The peer that sent the last block is no longer disconnected for it.**
   The piece's senders are still passed over for that piece while it is
   fetched again, as long as others can do the work (`hash_failed` in
   `urgent.rs`, unchanged).
3. **When the piece passes,** each block whose digest differs from the one
   kept was bad. It names its sender and the circuit it came through.
   - The circuit is replaced at once (ejected and a new one opened, as the
     pool does), since its exit relay may have changed the block.
   - The sender is disconnected and gets a strike. It may be dialled again,
     and then reaches the engine through another circuit.
   - A copy compared later can name a circuit that is already gone. That
     is a strike and nothing more: the sender was moved when the circuit
     went, and is not closed a second time for it.
4. **A second strike is a ban.** A sender that has sent bad blocks through
   two circuits is banned:
   - disconnected;
   - its IP never dialled again for this torrent while it is in the
     session (the engine adds the torrent anew for each stream, so a second
     viewing starts clean);
   - counted.

   This holds even for the only holder of a piece: its copy of that piece
   came bad through two circuits.
5. **What the engine cannot do:** tell the Tor client to avoid an exit
   relay. A new circuit could pick the same exit as the replaced one, and
   then a second strike would wrongly land on the peer. That is unlikely,
   and costs one peer.
6. **Memory is bounded.** Digests are kept for at most eight failed pieces
   and four failed copies of each (the oldest copy dropped first).
   - A remembered piece keeps its place until it passes, as long as it is
     still being fetched.
   - A ninth failed piece takes the place of the oldest that the player has
     moved away from. With none such, it takes the place of the remembered
     piece that is fetched last of all, if it comes before that one: the
     piece the player waits for is the one that has to pass (after the
     review of phase 3). Otherwise it is fetched again without being
     remembered, and nobody is named for it.

   (First designed as "the oldest piece dropped first". With more than
   eight pieces failing in turn, each then lost its first copy before its
   second came, and none was ever compared; found by test.)

#### A piece that keeps failing

Added in the build of phase 3. The rules above need the piece to pass once.
A peer that spoils every block it sends, in a piece that every peer has a
hand in, sees to it that no copy passes: nothing is ever compared, nobody
is named, and the film stops. (Passing over all of the piece's senders
leaves nobody to fetch it; passing over none lets the same peer spoil the
next copy.) Found by test: 11 000 failed checks in a minute, and no
strike.

So a failed copy already says what it can:

1. **A copy that came whole from one sender through one circuit names it
   at once.** Nobody else had a hand in it. This is the piece fetched whole
   outside the schedule, and the peer that alone holds a piece. It is
   passed over for the next copy, if anyone else can fetch it.
2. **From the second failed copy on, the copies are compared with each
   other,** block by block:
   - two senders whose versions of a block differ: one of them sent a bad
     one, and both are doubted;
   - a version that two peers sent alike is taken as good, and the sender
     of another version of that block is contradicted.

   The contradicted are passed over for the next copy; where nobody is
   contradicted, the doubted. The others fetch it.
3. **Those passed over wait for as long as the others deliver.** The
   scheduler's own rule lets a piece's senders back in after the block
   timeout (5 s). A big piece on slow circuits takes longer than that, and
   the sender of the bad blocks would then spoil the end of the copy. So
   every block of the piece that arrives from the others starts the wait
   again; when they stop delivering, anyone may help after 5 s. A block
   from one who was let in then does not start the wait again.
4. **After four failed copies, one sender fetches the next alone.** Four
   are as many as are kept, and by then the comparison is not getting
   anywhere: with two senders only, nothing can settle which is right; and
   peers that agree on bad data clear each other.
   - The sender of most of the last copy is chosen, among those the
     copies do not point at; where they point at every sender, among all.
     It must still be connected and not banned, or the next in that order
     is taken; with none left the piece is left to nobody.
   - Its copy passes, and the copies kept are compared with it; or it
     fails, and rule 1 names it.
   - The others wait for as long as it delivers (rule 3). If it leaves or
     is banned, the piece is anybody's at once.
   - Every failed copy after the fourth is handled the same way.

Nobody is struck by rules 2 to 4: comparing failed copies proves nothing,
it only chooses who fetches the next one. Strikes still come only from a
copy that passes, or from a copy with one sender.

### Counters

The engine's status and the command line's final line gain:
- `failed_checks`
- `peers_struck`
- `peers_banned`
- `circuits_replaced_for_bad_blocks`
- `peers_let_go`
- `answers_turned_away`
- `answers_dialled_again`
- the live-peer count at ready

### Where it goes

- `vendor/librqbit/src/tunnels.rs`: a share per circuit and a limit for
  the stream that can change while the torrent runs (today the room is
  fixed when the pool is made); turned-away answers.
- `vendor/librqbit/src/torrent_state/live/mod.rs`:
  - closing without an error, and the queue of addresses known to answer
    with one try per free place (`on_connected`, `on_peer_died`, the dial
    loop);
  - the trim;
  - the failed-check path in `write_to_disk`.
- `vendor/librqbit/src/urgent.rs`: each block's sender and circuit for a
  failed piece, and the speeds for the trim.
- `core/src/engine.rs`: `STREAM_PEERS`, the limits at ready and when the
  pool changes, replacing a circuit for a bad block, and the counters.
- `core/src/pool.rs`: no growth after ready while the stream is full.
- `rvah-tor/vendor/UPSTREAM.md`: the new patches.

## Testing

- **Units:**
  - The stream never holds more than 32 peers after ready, whatever the
    pool does.
  - A circuit's share follows the pool's size: one at 32 circuits, two at
    16 or fewer.
  - The trim keeps each circuit's fastest and never the only holder of a
    needed piece.
  - The trim does nothing with 32 peers or fewer, however they are spread.
  - Peers turned away or let go:
    - are not counted as errors;
    - are dialled before addresses never tried, after 10 s;
    - get at most one try per free place.
  - The pool does not grow after ready while the stream is full.
  - The comparison strikes the sender of the block that differs, not the
    sender of the last block, and replaces its circuit.
  - A second strike through another circuit bans the sender.
  - The memory bound holds, and a remembered piece keeps its place while
    it is fetched.
  - A copy from one sender names it at once; two copies doubt the senders
    that differ; a version two peers sent alike leaves the odd one out;
    the fourth failed copy leaves the next to one sender.
  - The scheduler passes over the doubted senders only, for as long as the
    others deliver, and gives a piece left to one peer to that peer alone.
- **The engine with real connections** (`e2e_tunnels`): a bad block moves
  its sender to another circuit; one traced to the circuit already gone
  does nothing more; one through the second circuit bans it, and it is not
  dialled again.
- **Local swarm** (`local_swarm`):
  - a seeder that corrupts one block among honest seeders;
  - a seeder among three that spoils every block, every time: the film
    arrives and it is banned;
  - the same with two seeders only;
  - a lone seeder that spoils everything is banned;
  - a small swarm loses no peer at ready.
- **The leak audit** (`scripts/leakcheck.py`) and its negative control.

## Measuring

On the Shield, with the Ubuntu ISO standing in for a popular release (hash
on the command line only), the new build takes turns with today's, for at
least three rounds:

- **Top speed, 180 s:**
  - at least 6 MiB/s on the network;
  - at most 5 % thrown away;
  - 20 live peers within 12 s.
- **Playback at 40 Mbit/s,** 120 s behind a 30 s buffer:
  - at most 15 s lost in a run;
  - ready no more than 2 s later than today's build.
- **Ten minutes of playback at 25 Mbit/s,** so that the pool shrinks and
  grows again: at most 15 s lost.
- **The test films** (Tears of Steel, Sintel): first picture and speed
  unchanged, ten runs paired.
- **The Fire TV:** one series of each kind.
- **An hour on a big swarm** with the counters on: how often pieces fail,
  peers are struck or banned, and circuits are replaced.

## Phases

1. The counters, and peers turned away dialled again soon (rule 5). This
   fixes a fault on its own, at today's six per circuit too.
2. The limit of 32 after ready (rules 3, 4, 6 and 7), measured against
   today's build.
3. The blame by comparison.

Each phase gets a fresh review before merging, as before.

## Calls made here (open to change)

- **32:** the best measured on the Shield. 24 and 48 were not tried.
- **The limit is for the stream, and the trim acts only above it** (after
  the builder check). A circuit's share (one at 32 circuits, at most two)
  keeps new peers spread. Peers that came before ready stay where they
  are, so a circuit can still sit empty in a full stream; the pool does not
  rate such a circuit (after the review of phase 2).
- **Ready is the moment to trim, all at once.** If the measurements show a
  dip just after ready, it can go in steps.
- **Peers set aside wait a fixed 10 s, not a growing one,** and get one
  try per free place (after the builder check). The order is turned away,
  then let go, then never tried.
- **No growth after ready where it would add no peer** (after the builder
  check and the review of phase 2), so that the pool cannot get stuck
  small.
- **After a shrink to four circuits the stream holds eight peers,** two a
  circuit, until the pool grows again; before, four circuits held up to
  24. This sits against "fewer peers on a small swarm" for the time after
  a shrink. It stands for now: at four circuits the circuits set the
  speed, more than two peers a circuit did not deliver more in the
  measurements, and with two a circuit every growth step brings peers
  with it. The owner may want it otherwise; the ten-minute runs will show
  what it costs.
- **A seeder is kept before a faster peer with part of the file** (after
  the review of phase 2): the stream dials nobody while it is full, and
  what the player needs later only the seeders have.
- **The first bad block moves a peer, the second bans it** (after the
  builder check). The circuit takes the blame first, since an exit can
  change blocks.
- **SHA-1 for the block digests:** it is already in the build, and nobody
  can make a bad block match a good one's digest.
- **A ban lasts for the torrent while the process lives,** and is by IP.
- **Eight failed pieces remembered,** four copies of each; a piece keeps
  its place while it is fetched (in the build of phase 3).
- **A piece that keeps failing is narrowed down by comparing its failed
  copies, and after four of them one sender fetches it alone** (in the
  build of phase 3; the design had no answer to a peer that spoils
  everything). What it costs:
  - the copy fetched alone waits on one peer, at the front of the stream.
    That was the reason not to fetch every failed piece that way; here it
    comes only after four failed copies, when nothing else is left;
  - peers that agree on the same bad data are not told apart by the
    comparison. The copy fetched alone names them, one at a time.

## Open: for the owner

1. A, B or C, or A now and C after. Recommended: C.
2. 32 on every device, or a number per device: only the Shield was
   measured.
3. The blame by comparison now (phase 3), or once the counters from phase 1
   show failed checks on real swarms.
4. The rules for a piece that keeps failing were added in the build, after
   the approval, because a test showed the film stopping for good without
   them. They stand as built. Two of them cost speed at the front of the
   stream, and may be wanted otherwise:
   - after a second failed copy the piece comes from the senders not
     doubted only, which can be the slower half;
   - after a fourth, it waits on one peer.
5. **No limit on how long a piece is left to one peer** (from the review
   of phase 3). It keeps the piece for as long as it delivers a block
   every five seconds. A hostile peer in a swarm of two could hold the
   piece the player waits for by trickling, and stopping short of the last
   block. A limit would also cut off an honest slow peer; which is worse
   is the owner's call. The reviewer's other idea: give a suspect peer
   whole pieces of its own further on, so that the piece the player waits
   for is never reserved (libtorrent's "parole", not checked).

## Decided by the owner

**2026-12-01:** "build it out with your recommendations".
- **Approach:** C.
- **The limit:** 32 on every device, until another device is measured.
- **The blame by comparison:** built now, as phase 3.

## Left to the builder

- How the limits and the queue of addresses known to answer are stored.
- Whether the trim waits until a peer has no requests outstanding.
- The test seeder that corrupts a block, and the test circuit.
