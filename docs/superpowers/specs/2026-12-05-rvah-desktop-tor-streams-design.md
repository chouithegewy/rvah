# RVAH on the Linux desktop plays through the companion

**Status:** asked for by the owner on 2026-12-05 ("run it like how I would
on the Shield as a standalone app with the companion running in the
background"). Built on `rvah-tor-debug`, in the order under "What is built".

## Why

On the TV, RVAH finds a title's sources, hands a release to a debrid
add-on, and plays what the companion app streams through Tor. The desktop
app can do none of that: it has no link to a companion and no screen from a
title to its sources. The owner wants the same on his Linux machines.

## What is built

1. **The companion in the background.** `rvah-tor-desktop serve` answers
   the Android companion's control calls (`prepare`, `status`, `stop`,
   `list`, `warm`) on a socket in the person's runtime folder, serves its
   streams on a loopback address, and adds two calls of its own: `address`
   (where a player reads a stream) and `panel` (the debug display's lines).
2. **The desktop app's link to it.** A `Companion` for the host that asks
   over that socket, and starts the companion when it is not running and
   its program can be found. Add-ons with the companion permission reach it
   exactly as on the TV.
3. **Playing a companion stream.** A release whose answer is a companion
   stream is waited for until its file is known, then played in the app's
   own mpv from the loopback address, and stopped at the companion when
   playback ends. Its details are shown beside the player.
4. **From a title to its sources.** With a sources add-on and a debrid
   add-on enabled, choosing a title opens its sources: the releases as the
   sources add-on finds them, those refused before last. Choosing one plays
   it, or the next that will play, by the TV app's rules: a release that is
   unavailable is marked and the next one tried, a busy service is waited
   for, and no more than 41 are tried for one choice.

## Approaches

- **A, built:** the desktop app talks to a companion process over a private
  socket, as the TV app talks to the companion app. The engine and Tor stay
  out of the app's process and its dependency tree, and the add-ons see one
  interface on both platforms.
- **B:** link the engine into the desktop app. One process, but the root
  workspace would take on Tor and the torrent engine and their toolchain.
- **C:** run the Android apps in an emulator. Nothing to build, and not a
  native app.

## Calls made here

- The app waits for the file as the TV app does (a minute); after that the
  player decides when it has enough. There is no second minute to the first
  picture: that rule is what large releases fail on, and it is not copied.
- The sources search runs on a thread of its own, so the app stays usable.
- A title's query (IMDb id, title, year, season, episode) comes from the
  add-on's details for it; a title without them is searched by its name.
- Trailers, the web player, preparing ahead, subtitles from online and
  scrobbling are not ported in this step.
- The companion's program is looked for beside the app's own, then in
  `RVAH_TOR_DESKTOP`, then on the path.

## Added by the review of 2026-12-06

- **Leaving is counted, not flagged.** The app counts every way out of the
  Sources screen that does not lead to the player; a choice carries the
  count it was made under, and the core, busy with a wait, reads the count
  and ends the wait when it has grown. A choice read after a leave is not
  taken up, one release is tried at a time, nothing is started after a
  leave, and nothing is shown to somebody who has left. The core hears of
  every leave, so the list of a title that was left is not shown again.
- **A stream ends with what watched it:** when the film ends or fails, on
  Stop, when another title plays (directly too), and when the app closes;
  the core's thread ends with the app.
- **The companion's own refusal ends the choice.** The app carries the
  add-ons' calls, so it knows when a `prepare` was not taken for the
  companion's own reason (missing, silent, no Tor, low storage, busy),
  whatever the add-on answers: the choice ends with that reason and no
  release is marked, as on the TV. A `bad_request` is the add-on's to judge.
- **Only `prepare` and `warm` start the companion.** A look at a stream
  (`status`, `panel`, `address`, `stop`, `list`) does not, and waits five
  seconds at most; the details of a stream are read once a second, and not
  again once the companion gave no answer for it.
- **The companion's idle exit counts running streams only:** one that died
  stays listed until a host stops it, and must not keep the process.

## Open with the owner

Add-on packages and their keys on the second machine: the packages are
copied and installed with the publisher's key; API keys are his to set or
to have copied.
