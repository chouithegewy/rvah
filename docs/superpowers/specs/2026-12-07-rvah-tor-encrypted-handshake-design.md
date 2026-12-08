# rvah-tor speaks the encrypted peer handshake

**Status:** asked for by the owner on 2026-12-07 ("3", then "build and test
silently"), after an evening of releases that stalled or never started.

## Why

Through Tor the engine can only dial out. Of the addresses a swarm names,
only those that accept a connection count, and of the streams that did open
on a well-seeded release that evening, about a third answered no handshake
(98 opened, 64 answered). Peers set to require an encrypted connection do
exactly that to a plain handshake: they close. The engine spoke only the
plain one.

## What is built

1. **The handshake itself** (`vendor/librqbit/src/mse.rs`): message stream
   encryption as the other clients speak it. A Diffie-Hellman exchange over
   the protocol's 768-bit prime, the torrent's info hash as the shared key,
   RC4 with the first 1024 bytes of each key stream thrown away. The dialling
   side offers both ways of carrying on (RC4 and plain text) and takes what
   the peer selects; it sends no initial payload.
2. **Dialling** (`Encryption::Preferred`, what the engine sets): encrypted
   first. A peer that does not complete it within ten seconds, or closes, is
   dialled once more and spoken to in plain text, in the same try. So a peer
   that only speaks plain text costs a second dial, and none is lost.
3. **Answering** (for the engine's own seeders in its tests; nobody can dial
   the engine through Tor): an incoming connection that does not begin with
   the plain handshake is answered as an encrypted one, for any torrent the
   session holds. `Encryption::Required` turns plain-text peers away;
   `Encryption::Off` is the engine as it was.
4. **A figure**: handshakes answered over an encrypted connection, beside
   the dials, in the status and in the log's line.

## Approaches

- **A, built: encrypted first, plain text as the second dial.** One dial for
  nearly every peer (clients that speak only plain text are rare), and the
  peers that require encryption are reached at once. What the other large
  client does by default.
- **B: plain first, encrypted for those that closed.** No change for peers
  that answer today, but every peer gained costs two dials through Tor, and
  a peer that closed for another reason is dialled twice for nothing.
- **C: encrypted only.** Simplest, and loses the few plain-text clients.

## Calls made here

- RC4 and the key exchange are written out in the engine (some forty lines
  and one `modpow`); the big-number crate is one the build already has.
- A write is reported done only when its encrypted bytes are with the
  stream below: the engine writes a message and then waits for the answer.
- The engine's status counts encrypted answers; it does not say which peer.
- Not built: the initial payload (the plain handshake sent inside the
  encrypted one would save a round trip), and a preference for RC4 over
  plain text after the handshake.

## How it is checked

- The cipher against published vectors; both sides against each other in
  memory, for either way of carrying on.
- The engine against a seeder of its own that requires encryption, one that
  only speaks plain text, and the file list fetched from the former.
- By hand, on loopback, against two other clients set to require
  encryption (`core/tests/interop.rs`, marked `ignore`): `transmission-cli`
  4.1.1 and `aria2c` 1.37.0 each took the handshake, selected RC4 and
  served the film whole (2026-12-07). Transmission's daemon is confined to
  its own folders on this distribution, so its command-line client is used,
  in a folder named by `RVAH_INTEROP_DIR`.
- On a real swarm: the share of opened streams that answer, before and
  after, from the log's `dials:` lines.

## Found on the way

The engine's own torrent files had one piece hash too many when the content
ended exactly on a piece's boundary (a hash of nothing). The engine read
them; `aria2c` refuses such a torrent. Fixed in `create_torrent_file.rs`;
only tests make torrent files.
