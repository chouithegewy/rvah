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
  file stay with the engine's whole-piece picker.
- The pieces covering the next 10 s are the **near zone**; the rest of the
  read-ahead is the **far zone**.
- **Focus** (owner, 2026-11-23). The near zone comes first. A stream that is
  starving works on it alone: nothing of the far zone is asked for. A first
  trial without this spread a 37 Mbit/s start over the whole read-ahead:
  50 Mbit/s arrived, a third of it at the front, and the stream took 54 s to
  be ready instead of about 30.
- A stream that is short goes on past the near zone only with what a peer
  has to spare (a queue under 1.5 s). *(Changed 2026-11-25; the owner's rule
  had it work on the near zone alone, like a starving one.)* Ten seconds are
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
- A peer may hold outstanding requests worth at most **3 s** of its own
  speed, counting everything it has been asked for. Near-zone blocks need
  **1.5 s** when the stream is starving.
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
  300 ms; for a peer of unknown speed 2 s, 1.5 s and 1 s), or 5 s in any
  case.
- It is also late when it has taken that many times as long as its place
  in the peer's queue said it would, although the peer still delivers: a
  circuit that has collapsed without dying.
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
  is kept if its block is still missing. Requests for pieces fetched whole
  (the pinned head and tail) are never touched by a choke. *(The first
  version voided everything at the unchoke and handed the blocks out again
  at once, to the same peer first: each came in twice. One slow film threw
  away 6.9 MiB in eight seconds that way, and the tail of a film was fetched
  twice at the start of about one stream in three.)*
- **Racing, when nothing is left to ask for.** A stream that is short has
  the near zone to itself. Once every block of it has been asked for, a
  peer with room races requests that are merely old, whether or not their
  peer is still delivering: while starving every near-zone request older
  than 300 ms, in playback order; while short only those of the piece the
  player is waiting for, once they are 500 ms old. A block nobody has been
  asked for always comes before a race. This is the owner's racing rule,
  held to the moments when the alternative is an idle tunnel.
- A far-zone block is asked again only when its request is 5 s old.
- **A budget bounds it.** Repeats may be at most a share of what is being
  requested: 10 % when calm, 25 % when short, 50 % when starving, and at
  most 64, 128 and 256 blocks can be saved up, so that the blocks of a fast
  peer that dies can be asked again at once when it matters. A request
  whose peer has sent nothing at all for 5 s is lost and costs nothing; a
  request that is 5 s old on a peer that still delivers costs budget.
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

- Its rules stand. One input changes: a tunnel is rated against the others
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
  60 s). At the films' own bitrate: no stall over 1 s on the desktop, and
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

On the Shield there is no packet capture without root. The trap works there
all the same (a listener on this computer's LAN address, given to the app's
debug control): one connection from the Shield is a leak.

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
- Softening focus for a stream that is short (above).
- The budget is not lifted for a dead tunnel: what it held beyond 64, 128
  or 256 blocks waits for budget or for the 5 s rule. It is what bounds the
  waste when a stalled circuit comes back.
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

## Open

- **A peer's speed is measured over the round trip.** Speed is bytes over
  the time requests were outstanding. For a peer that is asked little and
  sits a second or more away, that is the round trip, not what the circuit
  carries: asked two blocks, it shows two blocks per round trip, and is
  then asked for what that speed delivers in 3 s (1.5 s for the near zone
  of a starving stream). Under about a second the queue still doubles or
  better with every round trip. At 1.5 s a starving stream never asks such
  a peer for more than two blocks at a time: in a local test with one peer
  1.5 s away and nothing fetched whole, the stream took 32 KiB every 1.5 s
  for the 30 s the test waited. At the start of a stream the pinned
  pieces, fetched whole, show every peer's real speed, which hides this
  there. The round trip of the circuits was not measured in this work, so
  it is not known how often it bites: where circuits are a second or more
  away, it keeps a stream that has fallen behind from catching up. The
  repair is a speed measured over the time a peer was actually sending,
  with the round trip kept as a second number that the lateness rules add
  to what they allow. That changes what every one of those rules is
  measured against, so it was not done at the end of this work.
- **The pinned head and tail are still fetched whole**, by the engine's own
  logic, in which a peer may take a piece over from a slower one; the
  answers to the cancelled requests still arrive and are thrown away. It
  is the one source of waste left outside the scheduler. A probe of eight
  starts found all cancelled work to be this (19 pieces taken over, one of
  them seven times in 29 s, 4 MiB thrown away in all), and one measured
  run in twenty threw away 9.2 MiB in its first 24 s. Giving the pinned
  pieces to the block scheduler removes it, and was tried: it also removes
  what shows the peers' speed at the start (the point above), so the two
  have to be done together.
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
