# rvah-tor: high-bitrate streaming on the tunnel pool

Status: built and measured (2026-11-25); see
`rvah-tor/docs/measurements/2026-11-high-bitrate.md`. Second step for the companion
described in `2026-11-23-companion-tor-streaming-design.md`, which stays the
reference for everything not changed here. The owner asked for this work in
one line and then said to go ahead without a design conversation, so **every
choice below is a call made by the builder, open to change**, except where
it says "owner".

Cache duty (spare tunnels feeding the person's own cache over Veilid) is a
separate design: `2026-11-24-rvah-tor-cache-duty-design.md`.

## Why

The owner's list: a pool of Tor circuits that keeps the fastest and rotates
out the weak, a buffer window that adapts, high-bitrate video, and several
circuits fetching the same window with their results put together into
playable video.

The pool, the window and the racing exist and pass their gates at 1.2 and
6.2 Mbit/s. They do not yet carry high bitrates, for reasons found by
reading the code and the measurements:

1. **The Shield is limited by its CPU, not by circuits.** It spends about one
   core for every 10 Mbit/s that crosses Tor (2026-11-22 and 2026-11-23
   measurements agree), duplicates included. Four cores are the ceiling.
2. **Duplicates are large.** At 6.2 Mbit/s on the Shield, duplicate and
   cancelled downloads were 0.4 to 1.6 times the video itself. In the long
   playback test they were 2.6 times the whole film (337 MiB for a 129 MB
   film). Every wasted byte costs the same CPU as a useful one.
3. **Why duplicates are large.** Three causes, all in the scheduler:
   - *Copies up front.* When fewer than 10 s are buffered, every block of
     the next pieces is asked for twice at once (three times under 4 s),
     whether or not the first request is going well.
   - *"Buffered" is counted from the read position.* A real player reads far
     ahead into its own buffer. While it does, nothing is "buffered" behind
     the read position, so the scheduler believes the stream is about to run
     dry and keeps the copies on for as long as the player is filling up.
   - *Work thrown away.* Pieces further ahead are fetched whole, one peer
     per piece. When such a piece comes within 10 s of the read position it
     switches to block-by-block fetching, and what had arrived of it is
     discarded and fetched again.
4. **Blocks are dealt without regard to speed.** Any peer that asks is given
   work, up to 128 blocks (2 MiB) at a time. A slow peer holds its share of
   the next piece until a copy elsewhere or the 5 s timeout rescues it. The
   copies exist to repair this.
5. **The window is fixed.** 30 s of the *average* bitrate. With no runtime
   known it assumes 8 Mbit/s, so a 40 Mbit/s film gets 6 s. Above about
   32 Mbit/s the default 256 MiB cache cannot hold 30 s ahead and 30 s
   behind, so rewind is dropped entirely and "low storage" is shown although
   storage is fine.

## Goals

- Play bitrates well above 8 Mbit/s through the pool, as far as the device's
  CPU and the swarm allow, without more stalls than today.
- Cut duplicate downloads to a small, bounded share of the video.
- The fastest tunnels do the work that is needed soonest.
- A read-ahead that grows when delivery proves bursty and that is sized from
  what the player really reads.
- Start-up no worse than the gates already passed (ready within 60 s in at
  least 80 % of runs on healthy swarms).

## Non-goals

- Making Tor cheaper per megabit on the Shield (where its CPU goes has not
  been profiled; noted under Open).
- Changing the pool's rules the owner set on 2026-11-24 (size, at least four
  tunnels on the next pieces, eject and rotate, shrink toward four).
- Cache duty, Veilid, the cache server.

## Anti-goals

- Buying speed with more duplicate traffic through Tor's volunteer relays.
- Anything leaving the device outside Tor (unchanged).

## Approaches considered

1. **Tune the numbers** (fewer copies, later thresholds). Small change, but
   the copies are a repair for rate-blind dealing; with fewer copies the
   slow peers stall the next piece again. Rejected.
2. **Keep two ways of fetching (whole pieces far ahead, blocks near the
   player) and carry partial pieces across the switch.** Removes the
   thrown-away work, keeps two mechanisms and the switch between them.
3. **One block scheduler for the whole read-ahead, in playback order, that
   gives each peer what it can deliver soon and repeats only blocks that are
   late** *(chosen)*. One mechanism, no switch, and the method established
   torrent clients use for time-critical pieces. More change to the engine
   fork than 2.

## Design

### One scheduler, in playback order

- Every piece from the read position to the end of the read-ahead is fetched
  block by block (16 KiB), earliest first. The pinned head and tail of the
  file are fetched the same way: nothing in a stream's window is fetched
  any other way. *(Changed 2026-11-25. The pinned pieces were left to the
  engine's whole-piece picker, in which one peer takes a piece over from
  another, and the answers to the requests that cancels still arrive. That
  was all of the work thrown away as cancelled at a start.)*
- **The pinned pieces come right after the near zone**, and are fetched
  with what peers have to spare (below), whatever the urgency. A player
  reads the end of a file when it opens it: the index of the container is
  at one end or the other. So the tail has to be on its way while the
  stream is still starting, which is while it is starving. This is what
  the engine's own picker did by accident: peers with nothing to do for
  the near zone took the tail. The tail is fetched from the end of the
  file backwards: the index ends where the file ends, so the last piece is
  the one a player cannot do without. *(The pinned pieces were first put
  after the whole read-ahead, so that a stream with little to spare would
  build its read-ahead first. On a Fire TV the player's first read at the
  end of the file was then a seek: the first picture came 5.6 s after the
  player started, and 3 MiB being fetched for the read-ahead were
  cancelled and thrown away. With the tail after the near zone it was
  3.8 s and 0.03 MiB; fetched from the end backwards, 1.4 s and 0.09 MiB.
  One start of each. The price is the one the first order avoided: on a
  connection that carries a third more than the film, the read-ahead
  starts to grow twelve seconds later.)*
- **What a reader only looks at does not move the window.** *(Added
  2026-11-25.)* A player reads the index at the end of a file when it opens
  it, and comes straight back. When the window followed it there, the
  read-ahead being fetched at the start was cancelled, its answers arrived
  for nothing, and it was all asked for again a moment later: on a Fire TV
  5 MiB were thrown away in the six seconds after the player opened, and
  the stream went from calm to starving. So a jump out of the read-ahead
  moves nothing when it lands on pieces that are held (until the reader
  has read on for 4 MiB there, or needs a piece that is not held), and
  nothing when it lands in the pinned tail, held or not: those pieces are
  in the window whatever is played, and the index is there. Pieces of the
  tail the reader is at and that are not held yet go to the head of the
  schedule, as part of the near zone. The stream is planned from where it
  was; only the reader's own position moved.
- **A look that the reader does not come back from was a seek**, and is
  treated as one from the moment that shows: what was known of the
  player's buffer is forgotten, as at any seek. What a player reads while
  it looks is not counted as film in its hand. A jump into the pinned
  head gets no more than any held place does: a jump to the start of a
  file is the start of playback. *(Corrected after a review, 2026-11-25:
  the pinned head was first treated like the tail, with no limit; sent
  back to the start from the middle of a film, the stream then went on
  counting what the player had held in the middle, up to half a minute of
  it, and stayed calm while the player had five seconds.)*
- The pieces covering the next 10 s are the **near zone**; the rest of the
  read-ahead is the **far zone**.
- **Focus** (owner, 2026-11-23). The near zone comes first. A stream that is
  starving works on it alone: nothing of the far zone is asked for (the
  pinned pieces are the one exception, above). A first
  trial without this spread a 37 Mbit/s start over the whole read-ahead:
  50 Mbit/s arrived, a third of it at the front, and the stream took 54 s to
  be ready instead of about 30.
- A stream that is short goes on past the near zone only with what a peer
  has to spare (a queue under 1.5 s, or under one and a half times the time
  the peer is away). *(Changed 2026-11-25, and accepted by the owner the
  same day; the
  rule of 2026-11-23 had it work on the near zone alone, like a starving
  one.)* Ten seconds are
  the near zone and ten seconds are where short ends, so a short stream that
  asked for nothing else could never hold more than ten seconds: with a
  reader that keeps no buffer of its own, one measured stream stayed short
  for its whole two minutes with capacity to spare, racing ten blocks a
  second (24 % of what it played was thrown away). Where capacity is scarce,
  as in the 37 Mbit/s start, the near zone is never all asked for and
  nothing changes.
- Nothing "becomes urgent" any more, so nothing is discarded on the way.

### Each peer gets what it can deliver soon

- The scheduler measures each peer's speed: bytes per second while it has
  requests outstanding, every byte counting for less the longer ago it
  arrived (about two seconds of memory). Blocks that arrive in a burst,
  after a circuit stalled or this device was busy, are spread over the wait
  before them. Averaging short samples read such a burst as a moment of
  great speed: a peer of 256 KiB/s measured at 24 MiB/s, and was then given
  eight seconds of its real speed to hold.
- It also measures each peer's **round trip**: the shortest time the peer
  has taken to answer a request. *(Added 2026-11-25.)* Speed alone is blind
  to it. A peer that is asked for little delivers what it was asked per
  round trip, and that is the speed it shows: asked for two blocks, a peer
  1.5 s away showed two blocks per 1.5 s, was held to 1.5 s of that speed
  while the stream was starving, and so was never asked for more than two
  blocks at a time, whatever its circuit could carry. Over 24 starts (399
  peers) the round trip had a median of 0.42 s; one peer in ten was 0.75 s
  or more away, and those carried 2 % of the blocks. So on these circuits
  the trap held back few peers. What the round trip buys is that nothing
  has to be fetched whole to show a peer's speed, and that no request is
  judged before its answer could be there.
- **How far away a peer is** is its round trip less the time it takes to
  send one block at its speed. For a slow peer most of the round trip is
  that sending, and it is no further away for it.
- A peer may hold outstanding requests worth at most **3 s** of its own
  speed, counting everything it has been asked for. Near-zone blocks need
  **1.5 s** when the stream is starving, or twice the time the peer is away
  where that is longer (inside the 3 s): holding what it delivers in twice
  that time, a peer shows nearly twice as much a round trip later, until it
  shows what it can really send. A peer has room to spare while it holds
  under 1.5 s, or under one and a half times the time it is away.
- **On trial.** A peer whose speed is not known yet gets 2 blocks to show
  it. Once other peers have shown theirs and are delivering, those 2 are
  the blocks the player needs last of what is being worked on, so a peer
  that never delivers holds up nothing. A peer that went silent and had
  everything taken away from it is on trial again; its old speed says
  nothing about it now.
- So fast tunnels carry the load in proportion to their speed, they are the
  ones that get the earliest blocks, and a slow or dead peer never holds more
  than a few blocks.
- The rule that the next pieces are shared across at least four tunnels
  (owner, 2026-11-24) stays: until four tunnels have taken part in a
  near-zone piece, no tunnel may take more than a quarter of it. A tunnel
  at its quarter moves on to the following piece instead of idling. The
  others get a quarter of a second to join in; after that the fastest take
  what is left. (Waiting the full 5 s, as before, forced a slow tunnel into
  every piece: a test with one tunnel at 64 KiB/s took 6.6 s for 16 MiB.)
- A peer that chokes us is asked for nothing more, and what it was asked
  counts as lost after a second (below). The engine used to leave it all to
  time out.

### Late blocks are asked again; nothing is duplicated up front

- A request is **late** when its peer has gone quiet: nothing has arrived
  from that peer for several times its usual gap between blocks (4× when
  calm, 3× when short, 2× when starving; never less than 1 s, 500 ms and
  300 ms; for a peer of unknown speed 2 s, 1.5 s and 1 s), or, while the
  stream is behind, when it is 5 s old. *(Changed 2026-11-25: 5 s made a
  request late at any urgency. A player that fills its own buffer reads at
  the far end of what is held, so everything it waits for is in the near
  zone while the stream is calm; a peer may hold 3 s of work, and the last
  of it was 5 s old whenever the peer slowed a little. In six starts 836
  such copies were asked for, and in 571 of them the first request
  delivered, two thirds of a second later. A calm stream now waits until
  such a request has taken four times as long as it should have, as it
  does past the near zone.)*
- Silence counts from the moment an answer was due. *(Changed 2026-11-25.)*
  Until a request is as old as the time its peer is away, its answer cannot
  be the next thing to arrive, and the peer's silence says nothing about
  it. While it is that request's own answer that is awaited (the peer has
  delivered nothing since it was due), the peer is quiet only after half
  its round trip, since round trips run long: at shallow depth an answer
  took a median of 1.6 times the peer's shortest. Before this, a request to
  a peer further away than its quiet limit was late before it could have
  been answered.
- It is also late when it has taken that many times as long as it should
  have, although the peer still delivers: a circuit that has collapsed
  without dying. How long it should take: one block after the answer to
  the request before it, and never less than the round trip or than its
  place in the peer's queue. Blocks asked for together are due one after
  another, not all one round trip later.
- A late near-zone block is asked for again on a different tunnel, **before
  any first request**, by any peer of known speed that has room for a
  near-zone block. At most 2 copies of a block, 3 when starving. The first
  copy to arrive wins and the others are cancelled, as today.
- The first version asked only a peer with a short queue (1.5 s), and a
  peer that is being fed never has one: with every peer busy, a dead
  tunnel's blocks waited for the 5 s rule. In a test with four tunnels at
  1 MiB/s, one of which dies, nothing could be played for 6.9 s; it is now
  3.0 s when calm and 2.8 s when short (a second to notice, and the queue
  of whoever takes the block).
- A block whose requests are lost is asked again on another tunnel at
  once, and on the tunnel it was lost on when the others have left it lying
  for a second (their peers may not have the piece).
- At most 64 lost requests a second are given up for nothing; beyond that a
  lost request is asked again like a late one, from the budget. All of a
  device's circuits go through the same few guards and can stall together:
  in one measured run 803 blocks were given up at once, asked again of
  peers that were just as stalled, and both copies arrived when the stall
  ended.
- A request that is lost is not a copy on its way: it does not count
  toward the 2 or 3.
- A peer that chokes us should drop what it was asked; after a second its
  requests count as lost. Many peers do not drop anything: they choke,
  serve again a moment later, and go on answering. So when a peer serves us
  again, what it was asked before stays asked of it, and counted as work it
  owes, for two seconds. What is unanswered then is given up, cancelled at
  the peer, and free to be asked for again; an answer that comes even later
  is kept if its block is still missing. *(The first
  version voided everything at the unchoke and handed the blocks out again
  at once, to the same peer first: each came in twice. One slow film threw
  away 6.9 MiB in eight seconds that way, and the tail of a film was fetched
  twice at the start of about one stream in three.)*
- **Racing, when nothing is left to ask for.** A stream that is behind
  has the near zone to itself. Once every block of it has been asked for,
  a peer with room races requests whose peer is still delivering. A block
  nobody has been asked for always comes before a race. What is raced
  depends on how far behind the stream is:
  - **Starving** (every start and every seek is): the piece the player is
    waiting for is raced once its requests are 300 ms old; the rest of the
    near zone in playback order, each request once its answer is due (it
    has been out for as long as it should have taken). This is the owner's
    racing rule, held to the moments when the alternative is an idle
    tunnel.
  - **Short**: only the piece the player is waiting for, and a request
    only when a copy should be there well before it: in under half the
    time the request still has, and at least 500 ms sooner. One that is
    due is not raced; its answer mostly comes a moment later, and when it
    does not, the request turns late.

  *(Changed 2026-11-25, twice. Every near-zone request of a starving stream
  used to be raced at 300 ms. A peer may hold a second and a half of work,
  so most of what was raced was half as old as it should have been: in a
  probe of eight starts, 667 of 733 such copies lost to the first request,
  which arrived a quarter of a second after the copy was asked for. The
  piece the player waits for kept the old rule: a review showed that
  without it a fast tunnel sits idle while a slow peer works through the
  one piece playback is stopped on. With that, the same eight starts raced
  34 blocks. Then, with six times as many peers connected at a start (see
  "start-up" below), some always had nothing to ask for and raced every
  block of the piece the player waited for; the rule that a copy must beat
  the first request stopped that, and applied to a starving stream it cost
  a start one and a half to three seconds. So it is the rule for a stream
  that is short, and a starving one overlaps as before.)*
- A far-zone block is asked again only when its request is 5 s old and has
  taken several times as long as it should have (4× when calm). *(Changed
  2026-11-25: it was 5 s alone. A peer may hold 3 s of work, so the last of
  it was 5 s old whenever the peer slowed to three fifths of its speed;
  in the same probe 559 of 903 such copies lost to the first request.)*
  A peer that has sent nothing at all for 5 s has lost its requests, as
  before, and a far block that comes into the near zone falls under the
  near zone's rules.
- **A budget bounds it.** Repeats may be at most a share of what is being
  requested: 10 % when calm, 25 % when short, 50 % when starving, and at
  most 64, 128 and 256 blocks can be saved up, so that the blocks of a fast
  peer that dies can be asked again at once when it matters. A request
  whose peer has sent nothing at all for 5 s is lost and costs nothing; a
  request that is overdue on a peer that still delivers costs budget.
- This replaces "2 copies under 10 s, 3 under 4 s", a call in the first
  design. The owner's rule (2026-11-23) is kept: when the stream is behind,
  the same missing block is asked for on several tunnels and each piece is
  built from blocks that arrived on different circuits.

### Waking peers

- A peer with nothing to ask for used to be woken by every block any peer
  received. With a peer held to what it can deliver soon, most peers are in
  that state most of the time, and at 37 Mbit/s that was over a hundred
  thousand wake-ups a second. A peer now wakes when one of its own requests
  is answered, when a piece completes, when the schedule changes, and ten
  times a second to notice a request turning late.
- A player's every read hands the engine its schedule again. While the
  read position stays inside one piece nothing in it has changed: it is not
  rebuilt and nobody is woken, unless how short the stream is has changed.
- When the window moves, the window and the schedule change in one step. Set
  one after the other, the piece that came into the window was for a moment
  not yet in the schedule; a peer with nothing to do took it whole, and
  those requests were cancelled when the schedule caught up. Through Tor
  that was a steady trickle of answers thrown away, most of a slow film's
  waste, before this work and after its first version.
- Late blocks are looked for at most every 50 ms when the last look found
  none for anyone. A look that found some, but none the peer that asked
  could take, holds back only that peer.

### How short the stream is, seen from the player

- **Buffer** = seconds ready ahead of the read position **plus the player's
  lead**: how much more video it has taken since it opened than real time
  has passed (capped at 30 s, reset at each open or seek).
- No lead is counted until the film's bitrate is known from its runtime or
  measured from the player's reading. Counted at the 8 Mbit/s assumed for a
  film of unknown runtime, a film at five times that looked half a minute
  ahead while its player held nothing.
- **Starving** under 4 s, **short** under 10 s, **calm** otherwise.
- The level sets the lateness rule, the budget, and whether the pool counts
  as behind.
- The scheduler is told the level on every tick, not only when the window
  is refreshed: a read that waits for a piece shuts the refresh out, and
  that is when the level matters most. The status reports the level the
  scheduler works by.
- Known limit: a player running faster than normal speed has less buffer
  than the lead says. The lateness rule still applies at every level, so
  this costs reaction time, not correctness.
- A reader that waits for a pinned piece it is looking at (above) has
  nothing, whatever is ready where it will play: the stream is starving
  until that piece is held. *(Added 2026-11-25.)*

### When a stream is ready

- With **ten seconds** buffered, or all that is left of the file. The ten
  seconds are there to carry a player through a dip in delivery.
- With **five seconds** when the stream is filling fast: over the last two
  seconds its read-ahead grew by at least twice what the film plays,
  counting the pieces of the read-ahead that are held, wherever they are
  in it. Such a stream has five more seconds in hand five seconds later.
  Only for a film whose bitrate is known (a running time was given, or
  the player's reading has been measured): one of unknown length is sized
  for an assumed 8 Mbit/s and may play several times that. *(Corrected
  after a review, 2026-11-25: the rule first counted everything that
  arrived, the end of the file with it, and applied to an assumed
  bitrate, which made a 20 Mbit/s film of unknown length ready with two
  seconds of video. Growth of the film held without a gap, which the
  review suggested, gave up nearly all the rule buys when replayed on
  the logged starts: the front moves in jumps as holes fill.)* *(Added 2026-11-25 for the
  owner's goal of a start under ten seconds. Replayed on eighteen logged
  starts of the 6 Mbit/s film, five seconds were held a median of one
  second before ten were, up to 4.2 s, and played from there none ran dry; of 44
  logged starts of all kinds one would have, for 0.4 s, on an older build
  with five peers and a hole that stayed for seven seconds.)*
- The status says which bar applies (`needed_s`). What arrives is measured
  whenever the status is read.
- A stream that has been ready stays ready, and so does one that is being
  read: a host may open a stream as soon as its file is known and let the
  player decide when it has enough. Reads wait for what is not there yet.

### An adaptive read-ahead

- The read-ahead target starts at **30 s**. When it was full and then falls
  under a third, delivery has proved bursty: the target grows by half, up to
  **120 s** or what the cache budget holds. After 3 minutes without such a
  dip it shrinks by 15 %, back toward 30 s.
- It is sized in bytes from the larger of the average bitrate and what the
  player really reads: the typical (median) ten seconds of the last minute,
  counting spans in which the player read in every second and had to wait
  for the engine in at most two of them. It takes 24 seconds of such reading
  before a rate is believed, and with a known runtime it counts for three
  times the average at most: ten or fifteen seconds of a player filling its
  own buffer are not the film. A film with no known runtime no longer gets
  a window for 8 Mbit/s once it is playing: it is sized by what the player
  reads.
- What the read-ahead already reaches is not given back while the reader is
  inside it. When the estimate of the bitrate falls, or the target shrinks,
  its far end waits; planned afresh it ended sooner, and what had been
  asked for beyond that was cancelled and thrown away as it arrived, up to
  ten megabytes at a time.
- What is kept behind the player shrinks smoothly to fit the budget instead
  of all at once. "Low storage" is shown only when the budget cuts into the
  thirty seconds every stream starts with, or is under 256 MiB; a budget
  that only stops the read-ahead from growing is not low storage.
- The cache budget rule does not change.

### The pool

- A tunnel holds at most 6 peers, and tries up to 32 addresses at a time
  beside the peers it holds. *(Changed 2026-11-25: the addresses it was
  still trying counted toward the 6. Most addresses a tracker names never
  answer, and a start had two to six peers connected ten seconds after it
  knew hundreds of addresses.)* A connection that completes when the
  tunnel is full is closed again.
- Its other rules stand. One input changes: a tunnel is rated against the others
  only while the stream wants more than it gets (the read-ahead is not
  full). When the read-ahead is full, the scheduler hands the little there
  is to the fastest peers, so a tunnel that received nothing was not asked,
  not weak.
- "Behind" uses the buffer as seen from the player.

### What is counted

- Duplicates are reported by cause: repeats that lost the race, requests
  cancelled because the window moved, and timeouts. The total keeps its
  place in the status.

## Measuring

- The CLI gets a **player model**: a reader with its own buffer that reads
  as fast as it can until the buffer is full, then at playback speed, and
  counts a stall when its playback clock catches up with what it has
  received. The paced reader stays for comparison with earlier numbers.
- **High bitrate without a new fixture.** No freely licensed film with a
  healthy swarm above 8 Mbit/s was found. The transport does not care what
  is inside the file, so a film is played at a multiple of its speed: the
  CLI is told a third or a sixth of the real runtime, and the engine sizes
  everything for three or six times the bitrate (about 19 and 37 Mbit/s for
  the larger test film). This tests the transport, not decoding.
- Before and after, on the desktop: both test films at their own bitrate
  with both readers, and the larger one at 3× and 6×. On the Shield only
  when it is awake and idle; it is never woken or sent input.
- **Gates.** Start-up: no worse than before (at least 80 % ready within
  60 s; since 2026-11-25 the owner's goal is a start under ten seconds,
  see "Changed on 2026-11-25: start-up"). At the films' own bitrate: no stall over 1 s on the desktop, and
  duplicates under 15 % of the video with either reader. At 3×: plays on
  the desktop without a stall over 1 s.

## Fail closed: proving that peers are only reached through Tor

*(Owner, 2026-11-24: the IP and UDP leak checks are not enough; they do not
test that torrent traffic to peers stays inside the tunnel.)*

The audit so far proves that the companion opens no UDP socket and that
every TCP connection it makes goes to a Tor relay. It never looks at who the
swarm's peers are, it watches 40 s of start-up and no playback, it attributes
packets by sockets sampled twice a second, and a name looked up through the
system's resolver service would not show in it at all. It gains four checks,
all run over real playback with the pool rotating:

1. **Trap peers.** The auditor listens, on TCP and UDP, on addresses that
   Tor cannot reach: this machine's loopback and LAN addresses. It hands
   them to the companion as peers, as a tracker would. The companion must
   report that it tried them through its transport, and the trap must
   receive nothing. Anything that arrives went around Tor.
2. **The real peers, on the wire.** The companion writes every peer address
   its transport was asked to dial to a private file. The auditor checks
   the whole packet capture, not only packets from sampled sockets: no
   packet in either direction between this machine and any of those
   addresses, and no connect call to one.
3. **Names.** No read of the system's resolver files and no connection to
   its resolver service: a tracker's name is looked up by a Tor exit or not
   at all.
4. **Playback, not just start-up.** The audited run plays through the
   player model for long enough that tunnels are ejected and replaced. A
   run that died, timed out or was stopped before it had played what was
   asked fails the audit; how many tunnels were ejected is reported.

The traps are set only on addresses a Tor exit cannot reach (loopback, and
the capture interface's private IPv4 and unique-local IPv6 addresses): a
listener on a public address would see Tor's own traffic, and would name
this machine to an exit. Not being able to list the interface's addresses
is a failure, and so is a capture that dropped packets.

Offline, a test gives the engine a trap peer beside a real local seeder and
a transport that refuses the trap: the stream must play, the transport must
have been asked for the trap, and the trap must see nothing.

On a device there is no packet capture without root. The trap works there
all the same: the audit puts the CLI on the device, plays the film there,
and names this computer's addresses on the network both share as peers
(`leakcheck.py --device-trap`). The device first connects to each trap
directly, to show that it could; after that, one connection from it is a
leak. *(Built 2026-11-25, when a device was at hand, and run on a Fire TV.)*

What this does not show: what a peer on the internet sees. A listener on a
public host that records where connections come from would show Tor exits
and never the home address. It needs a port opened on the owner's server,
so it is offered, not done.

## Calls made here (open to change)

- One block scheduler for the whole read-ahead.
- The numbers: 3 s and 1.5 s of queue, 2 blocks for an unknown peer, the
  lateness multiples and floors, 2 and 3 copies, the 10/25/50 % budget, the
  30 s lead cap, 4 s and 10 s levels, 30 to 120 s read-ahead, the dip and
  calm rules, two seconds of memory for a peer's speed, one second before a
  lost block goes back to its own tunnel, 64 lost requests a second, 24
  seconds of reading for a rate and three times the average at most.
- Softening focus for a stream that is short (above): accepted by the
  owner on 2026-11-25.
- The numbers of the round trip: what a peer delivers in twice the time it
  is away, for the near zone of a starving stream; one and a half times
  for room to spare; half a round trip before a peer whose answer is
  awaited is quiet; that a peer's round trip is the shortest answer it has
  ever given; and that how far away it is is that less one block at its
  speed.
- Racing only what is due, except in the piece the player is waiting for,
  while starving; while short, only a copy that should beat the first
  request.
- A far block is asked again at 5 s only when it is also several times as
  old as it should have been.
- The pinned head and tail right after the near zone, fetched with what
  peers have to spare also while the stream is starving.
- The budget is not lifted for a dead tunnel: what it held beyond 64, 128
  or 256 blocks waits for budget or for the 5 s rule. It is what bounds the
  waste when a stalled circuit comes back.
- Ready with five seconds when the stream took in twice its bitrate over
  two seconds.
- 32 addresses tried at a time per tunnel beside its 6 peers, and 20 s for
  each as before.
- A look lasts for 4 MiB on pieces that are held, and for as long as the
  reader stays there in the pinned head or tail.
- Rating tunnels only while the stream wants more.
- Scaled playback as the stand-in for a high-bitrate fixture.

## Changed after review (2026-11-25)

A review of the first build found that copies were not made while every peer
was being fed, that the scheduler was not told how short the player was
while a read waited, that the lead was counted at an assumed bitrate, that a
burst inflated a peer's speed, that a peer that never delivers was handed
the first blocks again, and that the audit could pass a run that never
played. Reading the measurements second by second then showed where the
remaining waste came from: the window and the schedule set in two steps, a
read-ahead given back when an estimate fell, a short stream that could not
get past ten seconds, and everything given up at once when all circuits
stalled together. A second review caught one correction that was wrong (a
clock that ran only while the swarm was heard from, which could stand
still); it was withdrawn. The rules above are the corrected ones; each
correction has a test that failed before it.

## Changed on 2026-11-25: the round trip

The owner accepted the softened focus rule and asked for the work to be
finished. Two points were open: a peer's speed was measured over its round
trip, and the pinned pieces were fetched outside the scheduler; the second
could not be closed without the first. Both are closed above.

With the round trip in the scheduler, a probe build printed every answer
and every copy for eight starts of the larger test film through Tor (45 s
played each, 267 MiB read in all). It showed two rules that still measured
a request against a fixed time and not against how long its answer should
take: what a starving stream races, and when a far block is asked again.
Of 2237 copies, 1636 were those two, and 1226 of them lost to the first
request. Both rules now go by how long the answer should take.

A review of that build found three things, all about the piece the player
is waiting for when a stream is behind. Blocks asked for together were all
taken to be due one round trip later, so a peer that delivered a burst on
time had it raced. Racing only what is due left a fast tunnel idle beside a
slow peer holding that piece. And a slow peer, most of whose round trip is
the sending of one block, was treated as far away and given two to three
times the near work of a starving stream. All three are corrected above;
each correction has a test that failed before it.

The same eight starts, on each build:

| build | thrown away | copies asked for | of which the copy delivered |
|---|---|---|---|
| the round trip, the two rules as they were | 30.0 MiB, 11.2 % | 2237 | 685, 31 % |
| the two rules by how long an answer should take | 5.5 MiB, 2.1 % | 527 | 419, 80 % |
| after the review (the build measured) | 3.8 MiB, 1.4 % | 489 | 344, 70 % |

None of the 24 starts stalled, none asked for anything outside the
schedule, and at most 0.03 MiB a start was thrown away as cancelled. The
three sets ran one after another, not side by side: the circuits of each
were different, and a peer's round trip had a median of 0.50, 0.39 and
0.39 s.

The probes read a file from its start and never look at its end. A real
player does: the same day the companion app played the smaller test film
on a Fire TV, and its player's first read was at the end of the file. That
is what moved the pinned pieces from the end of the schedule to just after
the near zone (see "One scheduler" above, and
`rvah-tor/docs/measurements/2026-11-firetv.md`).

The numbers of record are in
`rvah-tor/docs/measurements/2026-11-high-bitrate.md`.

## Changed on 2026-11-25: start-up

The owner set a new goal the same day: a start, from Play to picture, in
under ten seconds. The gate of this design was 60 s, and a start took 15
to 31 s on a Fire TV and a median of 29 s on the desktop that afternoon.
Five things changed, in the order the measurements pointed to them.

1. **A tunnel tries more addresses than it may hold peers.** A tunnel
   holds at most 6 peers, and the addresses it was still trying counted
   toward the 6: 48 addresses were in flight for a pool of 8. Most
   addresses a tracker names never answer (they are behind home routers)
   and hold their place for 10 to 20 s. A start knew hundreds of addresses
   after five seconds and had two to six peers connected ten seconds
   later. A tunnel now tries up to 32 addresses at a time beside the peers
   it holds; a connection that completes when its tunnel is full is closed
   again. On the desktop the median start went from 24.4 s to 12.4 s (six
   starts each, in rotation on one Tor state).
2. **Racing depends on how far behind the stream is** (above): with many
   peers connected, the rule that suits a short stream cost a starving one
   one and a half to three seconds a start (the medians of six starts each
   differ by 1.4 s, those of the first five by 2.8 s).
3. **While calm, five seconds alone do not make a near request late**
   (above), and **a look does not move the window** (above): together they
   took what a Fire TV threw away in the first half minute of the 6 Mbit/s
   film from 12.7 MiB to 0.4 MiB (one start of each).
4. **Ready with five seconds when the stream fills fast** (above). In
   twenty starts on the desktop, alternating the two bars on one Tor
   state, the median start went from 9.6 s to 8.7 s; nine of ten were
   ready in under ten seconds, where seven of ten had been.
5. **The end of the file comes first when the player looks there before
   it is held** (above). A stream that is ready with five seconds is
   opened before its tail has been fetched.

Where a start stands after that, and where the rest of it goes, is in
`rvah-tor/docs/measurements/2026-11-high-bitrate.md` and
`rvah-tor/docs/measurements/2026-11-firetv.md`. In short, on the final
build: on the desktop a start from a cold process is ready in a median of
8.1 s, eight of ten in under ten. On the Fire TV, with Tor already running, the smaller film plays
5.5 to 6.9 s after the request; the 6 Mbit/s film after 6.3 to 9.9 s
when the player opens the stream as soon as the file is known (a median
of 7.0 s), and after 8.2 to 12.8 s when it waits for "ready" (five of six
under ten). Starting Tor adds 4 to 6 s on the stick.

What a start is still made of, on the desktop, from the first peer address
a tracker names: 1.2 to 1.7 s until the file list is there (a connection,
the handshakes, the list); then every peer is connected a second time for
the film, and a peer's first block arrives a median of 1.8 s after it was
dialled (connecting 0.46 s, the handshakes 0.49 s, the first block
0.55 s; more than half the peers unchoke with their handshake). Then the
film's first seconds: in six probed starts the bytes for five seconds of
the 6 Mbit/s film had arrived 2.2 to 8.7 s after the first request (median
3.0 s) and were held without a gap after 2.7 to 9.4 s (median 4.8 s).

## Open

- **The connections made for the file list are thrown away.** While the
  list is fetched, every known address is being connected and many have
  finished their handshakes; when the first of them delivers the list, all
  are dropped and dialled again for the film. Keeping those that are
  through their handshake would bring the first blocks about a second
  earlier and from many peers at once. It reaches into how the engine
  hands a connection from one stage to the next, and was not started.
- **The front of the film trails what has arrived.** At a start the bytes
  for five seconds are there half a second to four and a half seconds
  before they are held without a gap (six starts, median 1.0 s): blocks at
  the front sit in the queue of a peer
  that slowed down after it was given them, or of a slow one that holds a
  second and a half of its own speed. How long an answer should take is
  overestimated while a peer's speed is still rising (a median of 1.7 s
  predicted where answers took 0.7 s), so a request that has stalled is
  noticed after 3.5 s where about 2 s would do. Two changes would address
  it:
  giving a peer the block that fits when its answer will come, not the
  first free one, and predicting from the best speed a peer has shown
  lately. Neither was built; both need probes like the ones above.
- **A connection that completes when its tunnel is full is not let go
  cleanly.** It is closed only once the peer's handshake has arrived,
  ends as an error, and its address is then backed off (10 to 20 s, then
  minutes) each time it loses the race for a place, although it is one
  that answers. Nothing loops and the counters stay right; over a long
  session good addresses are kept waiting. Found by the review, left.
- **Up to 256 addresses are tried at once through a pool of 8**, 32 on
  each circuit. To an exit relay that may look like scanning. No circuit
  was closed for it in the starts measured here; if exits throttle it,
  starts get slower again and the number has to come down. What it asks
  of volunteer relays is the owner's to weigh.
- **A seek into the last 4 MiB of a film** plays from the pinned pieces
  and leaves the stream planned at the old place until it stops: the
  status, cache duty and the order of hand-off describe that place
  meanwhile.
- **Small things the second review named and that were left:** while
  short, a look for something to race that finds nothing for a slow peer
  holds every peer back for 50 ms; a lost request counts as due and keeps
  its block from being raced while short; lost or overdue pinned blocks
  are asked again before first requests for near blocks; the status
  changes its "needed" between 5 and 10 from one reading to the next, and
  readiness is only noticed when the status is read.
- **A peer is told it is wanted only after its handshake has arrived.**
  One peer in four unchokes a round trip later for it (0.35 s and more).
  Saying so with our own handshake would save that. Not built: the test
  seeder unchokes everyone at once, so no test here fails without it.
- **A peer far away shows its speed in steps short of doubling at first.**
  Asked two blocks, it reads as a peer that takes a while to send a block,
  which is not distance: in the model it is asked 2, 3, 5 and 9 blocks in
  its first four round trips, and doubles after that. Telling "far" from
  "slow" at two blocks needs the gap between them, and Tor delivers in
  bursts that make it unreliable. One peer in ten was 0.75 s or more away;
  nearer than that the rule is not in play.
- **On a connection with little to spare the read-ahead waits for the
  pinned pieces.** They are 4 to 8 MiB, once per stream. With a third of a
  megabyte a second beyond what is played, that is twelve seconds before
  the read-ahead starts to grow (the local test); on the circuits measured
  here it is a second or two.
- **"Ready" does not wait for the pinned pieces.** A player that opens
  the moment the stream is ready with five seconds waits for the last
  pieces of the file, which then come first: on the Fire TV 0.6 to 2.4 s
  passed between "ready" and playback (twenty starts). A player that
  opens as soon as the file is known does that waiting while the first
  seconds arrive.
- **Starting Tor is outside the ten seconds.** With a warm state it takes
  3 s on the Fire TV and 1 to 2 s on the desktop, with a fresh one 7 to
  10 s. A start in under ten seconds needs Tor to be running already when
  Play is pressed: the host's business, in the next phase.
- **A round trip is the shortest answer a peer has ever given.** A circuit
  that becomes slower to answer keeps its old round trip, and its answers
  then count as late sooner than they should. (A shortest answer of the
  last ten seconds would follow that, and would read the queue of a peer
  that is always busy as distance.)
- **Copies asked for because a peer went quiet while the stream is
  starving** still lose to the first request often: 107 of 149, 51 of 151
  and 45 of 83 in the three probes of eight starts. They are the fast
  rescue when a peer dies, and cost 0.2 to 0.3 MiB a start. Left as they
  are.
- **The piece the player waits for is raced whether or not its requests
  are due.** At a start those copies lose (33 of 34 in the last probe);
  they are few. A stream that falls behind in the middle of a film is
  where the rule earns its keep, and no measurement here isolates that.
- **Small things the review named and that were left:** after the only
  proven peer dies, a new peer stays on trial for up to two of the dead
  one's round trips (it was one second); a peer more than 2 s away counts
  as having room to spare for all it may hold; and after a seek, a peer
  without a round trip yet learns none for 5 s.
- **What the pool cannot rotate away.** All circuits of a pool leave
  through the same guard relay (Tor's default), and the pool replaces a
  tunnel only when it is weak next to the others. When everything is slow
  together there is nothing to rotate to. At 37 Mbit/s some runs on the
  same build had what they needed from the first second and three in a row
  did not (see the measurements); what separated them was not found.
  Whether a pool should spread over more than one guard is a question of
  anonymity as much as of speed, and is the owner's.
- **Where the Shield's CPU goes.** About one core per 10 Mbit/s is the
  ceiling on what it can play through Tor. A profile on the device would say
  whether that is Tor's cell encryption, TLS, hashing or copying, and
  whether a 64-bit build or hardware AES would move it. Not done here.
- **Start-up ejection.** On small films 5 to 7 of 8 tunnels are replaced at
  start because the first buffer was ready before they had been asked for
  anything. The rule is the owner's and is unchanged; it costs circuits and
  tracker requests, not playback.
- **The automatic cache budget** could grow with the bitrate where storage
  allows. On the Shield (1.5 GiB free) the 20 % rule caps it near 300 MiB
  either way.
