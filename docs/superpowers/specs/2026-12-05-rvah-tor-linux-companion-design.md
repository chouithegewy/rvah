# rvah-tor: the companion on Linux

**Status:** asked for by the owner on 2026-12-05 ("build native linux
version including companion app"). Built on `rvah-tor-debug` as far as
"What is built" says; the rest is open with him.

## Why

The companion exists for Android only, so nothing plays through Tor on a
Linux machine: the command-line client measures and shows no picture. The
owner wants to run a native version on his Linux machines, to test large
files and to experiment from more than one machine.

## What is built

A program `rvah-tor-desktop` in the rvah-tor workspace:

```
rvah-tor-desktop play 'magnet:?xt=urn:btih:…&tr=…' [--runtime-s N] [--pool N] [--no-osd] [--player PROGRAM]
```

- It runs the same engine as the Android companion, with its Tor state and
  cache under `~/.local/share/rvah-tor` and `~/.cache/rvah-tor`.
- It serves the stream to a player on this machine only: an HTTP server on
  127.0.0.1 with byte ranges, behind a random path. Any player that seeks
  over HTTP can read it.
- It starts mpv on that address as soon as the file is known, and stops the
  stream and empties the cache when the player ends.
- **The debug display** is the same text as on the TV, drawn on mpv's
  screen once a second and printed as one line in the terminal.

## Approaches

- **A, built:** a companion program of its own that hands the player a
  loopback address. It mirrors the Android companion, needs nothing from
  RVAH's desktop app, and is what any larger version would use.
- **B:** build the engine into RVAH's desktop app. That puts Tor and the
  torrent engine into the app's process and its dependency tree.
- **C:** a FUSE file. Seeks well, needs FUSE on the machine.

## Calls made here

- The address is loopback only and carries a random token: another user of
  the machine cannot read the stream by guessing.
- One reader at a time, as in the engine: a new connection takes over from
  the last, which is what a seeking player does.
- No new dependencies: the HTTP server is written on the runtime the engine
  already uses.
- The link's trackers are handed to the engine as they are: it asks those it can
  reach through Tor, tries HTTP(S) in place of UDP ones and adds its own list.
  There is no DHT through Tor.

## Open with the owner

RVAH's desktop app has no screens from a title to its sources and from a
release to a debrid add-on: those exist only in the TV app. So this program
plays a release it is given; it is not yet RVAH's desktop app playing Tor
Streams from its own catalogue. That needs those screens ported, and a way
from the desktop app to this companion (the host already has the hook:
`Companion` in `rvah-addon-host`). His decision whether and when.
