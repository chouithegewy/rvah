# rvah-tor: cache duty for tunnels playback does not need

Status: built and measured (2026-11-25), with a folder as the cache; see
`rvah-tor/docs/measurements/2026-11-cache-duty.md`. Decided 2026-11-24. The owner took the three
recommendations below ("go with your recommendations for cache duty, build
it"). It covers the companion's side of roadmap items 2 and 3 of
`2026-11-23-companion-tor-streaming-design.md`: the hand-off, the fill, and
the interface a cache plugs into, with a cache that is a folder. The cache
server (rvah-debrid) and the Veilid transfer get their own designs.

## Why

The owner's words: tunnels that playback is not using should take on the
duty of writing to the local Veilid node and sending to the external one,
for the rvah-debrid cache that is still to be built.

After the high-bitrate work a stream that is keeping up leaves most of its
pool idle. The scheduler asks slow peers for little, a full read-ahead asks
for nothing, and after a minute the pool shrinks toward four. That idle
capacity could fill the person's own cache, so that a later play starts at
once from the cache instead of from the swarm.

## Two things that can be called cache duty

| | What it does | What it costs |
|---|---|---|
| **Hand-off** | Each verified piece playback fetched is passed to the cache before the TV deletes it. | No download. An upload at the film's bitrate. The cache ends up with what was watched. |
| **Fill** | Spare tunnels fetch pieces playback does not need now, and those go to the cache. | Download through Tor beyond what is watched, and about one Shield core per 10 Mbit/s of it. |

Hand-off is roadmap item 3. Fill is what "unused circuits take on a duty"
describes: only fill gives a tunnel anything to do.

## What stands in the way

1. **"Download only what continuous playback needs"** (owner, 2026-11-24).
   Fill reverses it. The rule is what keeps both the Shield's CPU and the
   load on Tor's volunteer relays down to what is watched.
2. **"Nothing leaves the companion except through Tor."** A Veilid node
   sends its own packets, most of them UDP. Inside the companion's process
   it would make the leak audit unable to tell Veilid from a leak: the audit
   now fails on any UDP socket and on any packet that is not a relay's.
3. **A piece fetched ahead and handed off is fetched twice.** The TV cannot
   keep it (the cache is 256 MiB), so when playback reaches it, it comes
   through Tor again, unless the cache can serve it back. Serving back is
   the cache server's job and does not exist.
4. **The Shield's CPU.** Playback at 20 Mbit/s already takes about two of
   its four cores. Veilid's cost there is not known: it has only run on a
   desktop and in a browser.
5. **Storage.** Pieces waiting to be sent sit in the same 256 MiB.

## Approaches

Where the transfer to the cache travels:

- **A Veilid node inside the companion.** The owner's words, read
  literally, and the least to build. It ends the "only Tor" guarantee as
  something a test can check.
- **A Veilid node beside the companion** *(recommended)*: in the RVAH app,
  which the Veilid design already gives a native Veilid adapter, or in an
  app of its own. The companion hands pieces across a local channel behind
  the same signature permission as the stream. The companion stays
  Tor-only and its audit stays meaningful; Veilid's traffic belongs to
  another process and is audited as Veilid's.
- **Through Tor**, to an onion service on the cache server. Nothing but Tor
  on the TV and no Veilid there at all, at the price of every cached byte
  crossing Tor twice.

What fill fetches:

- **Nothing: hand-off only.** No extra load on Tor. The cache holds what
  was watched; a film stopped halfway is half cached.
- **What this session will not play** *(recommended to start)*: the part
  before the place playback started from, and whatever else the cache asks
  for from the same torrent, such as the next episode of a season pack. No
  piece is fetched twice.
- **Everything ahead.** The whole film reaches the cache in a fraction of
  its running time. Until the cache can serve pieces back, everything ahead
  is downloaded twice.

## Design

### One list, playback first

- The scheduler already works through one list in playback order and asks
  each peer only for what it can deliver soon. Cache pieces are appended
  after the read-ahead. A peer reaches them only when nothing of the
  read-ahead is left to ask for, so cache duty uses exactly the capacity
  playback leaves over, and no tunnel is assigned to one duty or the other.
- Cache pieces are never raced and never hedged; a request is repeated only
  when its peer has been silent for the timeout.
- **Cache duty starts work only while the stream is calm and its read-ahead
  is full**, and the scheduler asks for cache pieces only while the stream
  is calm. Work that has been begun stays on the list when the stream stops
  being calm for a moment: it is asked for no further, and what is on its
  way arrives. *(Changed 2026-11-25. As first built, the cache pieces left
  the list and their requests were cancelled; measured through Tor, that
  threw away 7 to 32 MiB a run and fetched it again five seconds later.)*
  A piece leaves the list when playback needs it (a seek), when the room
  shrinks, and when the cache stops taking what it is given.
- **The pool** does not shrink toward four while cache work is waiting.
  Rating, ejecting and rotating apply to it as they do when playback wants
  more than it gets.

### Hand-off

- Every verified piece of the playing file is offered to the cache once
  before it is deleted. What is kept behind the read position (about 30 s)
  is the time the cache has to take it.
- Order: what lies behind the reader first, oldest first, since it is the
  next to be deleted; then what was fetched for the cache, which holds its
  room; then what lies ahead of the reader.
- Hand-off never holds playback back. If the cache is slower than the film,
  pieces are deleted when their room is needed, and counted as missed.
- **Nothing is fetched for a cache that is not keeping up.** While a played
  piece behind the reader is waiting for the cache, no new piece is fetched
  for it. *(Added 2026-11-25 after review: otherwise what the cache missed
  was wanted, fetched again, handed off ahead of what was being played, and
  that was missed in turn: two thirds of a film came through Tor twice in a
  simulation.)*
- The cache says what it already holds; that is neither sent nor fetched.

### Limits

- **Room:** pieces fetched for the cache and not yet handed off take at most
  32 MiB of the cache budget, and the hard cap inside the engine counts
  them like any other piece.
- **Rate:** a setting, for fill only. Default 4 Mbit/s on devices with four
  cores or fewer (under half a Shield core), no cap elsewhere. The allowance
  is earned with time, from nothing. *(Call: a
  plain rate, not "what leaves one core idle": an Android app cannot read
  how busy the device is, only how busy it is itself.)*
- **Started by playback:** fill begins once a reader has opened and the
  stream has been calm with a full read-ahead for five seconds.
- **Never without a cache attached:** with no cache, nothing in the
  companion changes.

### The interface the companion offers

```rust
pub trait CacheSink: Send + Sync + 'static {
    /// A stream of this torrent has started: its info dictionary (which
    /// holds the piece hashes, so the cache can check every piece itself),
    /// its files, and which of them is being played.
    fn started(&self, _torrent: &Torrent) {}
    /// Pieces of this torrent the cache wants beyond what is being played.
    fn wanted(&self, info_hash: [u8; 20]) -> Vec<Range<u32>>;
    /// Whether the cache already holds this piece.
    fn has(&self, info_hash: [u8; 20], piece: u32) -> bool;
    /// Takes one verified piece; done when the cache has stored it.
    fn put(&self, info_hash: [u8; 20], piece: u32, data: Bytes) -> BoxFuture<'static, anyhow::Result<()>>;
}
```

A sink that writes to a folder comes first, for tests and for measuring what
fill costs through Tor (`core/src/dir_sink.rs`: `<folder>/<info hash>/info`
and `<folder>/<info hash>/pieces/<index>`). The Veilid sender implements the
same trait later.

Two pieces are handed off at a time. A hand-off that fails, or takes over a
minute, rests cache duty for five seconds, and what had been begun for the
cache and has not arrived is given back. While a hand-off hangs, played
pieces soon wait behind the reader, and then nothing more is fetched for
the cache either (at most the 32 MiB of staging before that).

### What it would touch

- Engine: read a verified piece back from storage; cache pieces in the
  scheduler (lowest priority, no racing).
- Core: the sink, the hand-off queue, the fill plan, the room accounting.
- Pool: no shrinking while cache work waits.
- The audit: unchanged for the companion. A Veilid component gets its own.

## Decided by the owner (2026-11-24)

1. **Fill, within limits.** Spare tunnels may fetch for the cache. This
   narrows "download only what continuous playback needs" (2026-11-24) to:
   the TV *keeps* only what playback needs; with a cache attached, spare
   capacity may fetch more for it. It runs only during a stream, never when
   nothing is playing.
2. **The Veilid node lives beside the companion**, not inside it. The
   companion stays Tor-only and its audit stays meaningful.
3. **Fill fetches only what this session will not play:** what lies before
   the read position and is not held, and what the cache asks for from
   other files of the same torrent. Nothing ahead of the player is fetched
   for the cache, so nothing is fetched twice.

## Still open

- **The channel to the Veilid component on Android.** The trait below is
  what it will implement; how pieces cross from the companion to another
  app (a provider behind the signature permission, most likely) is decided
  with that component.

## Not in this design

- The cache server, its storage budget and index, pairing, and playing from
  the cache.
- The Veilid transfer itself. The Veilid design's striped transfer over
  private routes carried 55 Mbit/s between two desktops; nothing is known
  about it on the Shield.
