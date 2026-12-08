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
   the peer selects. Its plain handshake travels inside the encrypted one
   (the "initial payload"), as the other clients send it: a round trip less.
2. **Dialling** (`Encryption::WhenRefused`, what the engine sets): in plain
   text first. A peer that hangs up on the plain handshake, as one set to
   require encryption does, is dialled once more in the same try and spoken
   to encrypted, the plain handshake inside the encrypted one. A peer that
   stays silent or answers something else is not dialled again: it would do
   no better encrypted.
3. **Answering** (for the engine's own seeders in its tests; nobody can dial
   the engine through Tor): an incoming connection that does not begin with
   the plain handshake is answered as an encrypted one, for any torrent the
   session holds. `Encryption::Required` turns plain-text peers away;
   `Encryption::Off` is the engine as it was.
4. **A figure**: handshakes answered over an encrypted connection, beside
   the dials, in the status and in the log's line.

## Approaches

- **A, built first: encrypted first, plain text as the second dial.** What
  the other large client does. Measured on the free test film through Tor
  (16 circuits, two runs each, 2026-12-07): no more answers than plain
  dialling (84–87 % of opened streams against 81–87 %), and the stream ready
  1 to 5 s later: through Tor the key exchange is a round trip more for
  every peer, and nearly every peer in that swarm answered plain text.
- **B, built: plain first, encrypted for those that hang up.** No change for
  peers that answer today; a peer that requires encryption costs one more
  dial. Chosen from that measurement.
- **C: encrypted only.** Loses the plain-text clients.

## Calls made here

- RC4 and the key exchange are written out in the engine (some forty lines
  and one `modpow`); the big-number crate is one the build already has.
- A write is reported done only when its encrypted bytes are with the
  stream below: the engine writes a message and then waits for the answer.
- The engine's status counts encrypted answers; it does not say which peer.
- `RVAH_TOR_PLAIN_HANDSHAKE` in the environment makes the engine dial in
  plain text as before: to measure one against the other on the same swarm.
- Not built: a preference for RC4 over plain text after the handshake.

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
