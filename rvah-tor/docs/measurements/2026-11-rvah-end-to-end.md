# RVAH playing through the companion, end to end (2026-11-25)

The first run of the whole chain on a device: a release asked for in
RVAH's TV app, resolved by a `debrid` add-on that hands it to the
companion, fetched through Tor, and played by RVAH's own player from the
companion's provider.

## What ran

- **Device:** a Fire TV stick (Android 11, 32-bit ARM, four cores), on
  Wi-Fi. The same stick as in `2026-11-firetv.md`.
- **Apps:** RVAH's debug build and the companion's, built from this branch
  and signed with one key. The companion was installed first; RVAH was
  granted its signature permission at install.
- **Add-on:** one that declares `companion = true` and no network, kept
  outside this repository. It was installed through RVAH's install screen,
  whose consent panel read "provide: debrid", "reach the network: no
  hosts" and "start streams through the RVAH Tor app".
- **Films:** the two open test films of the other measurements, 1.2 and
  6 Mbit/s, each asked for by its info hash on the command line through
  the debug build's play intent (`android/README.md`), with its runtime.
  No catalogue and no list were involved: one release, no next one.
- **Times** are RVAH's own log lines, in milliseconds from the request to
  each step; the first picture is Media3's first rendered frame.

## Starts

With Tor running, which RVAH sees to: once the add-on was installed, its
keep-warm call had the companion's notification at "Ready" before anything
was played.

| film | the file known after s | first picture after s |
|---|---|---|
| 1.2 Mbit/s | 4.0, 5.3, 3.7, 4.6 | 8.4, 9.3, 7.4, 8.4 |
| 6 Mbit/s | 3.6, 3.6, 4.0, 3.5, 4.6, 4.0 | 7.1, 8.3, 7.4, 7.3, 8.3, 9.3 |

- **All ten starts showed a picture in under ten seconds**, 7.1 to 9.3 s;
  the medians are 8.4 s and 7.9 s. One of them (8.3 s, the fifth of the
  larger film) was asked for while Tor was still connecting after the
  companion had been stopped. An eleventh start is left out: the stick's
  screensaver came up over it (see below), so no frame was rendered; the
  player reported playing about 12 s after the request.
- A start goes, roughly: about a second to the first status; peers by 2.5
  to 4 s; the file list a quarter of a second after that; the file chosen
  about a second later, which is when the player opens the stream; the
  first buffered seconds two seconds after that; the picture a second or
  so later. The companion's own test player, on the same stick earlier
  that day, had medians of 6.3 s and 7.0 s when it opened the stream as
  soon as the file was known (`2026-11-firetv.md`): RVAH took two seconds
  longer for the smaller film and one for the larger. Where those go was
  not looked into.
- **With RVAH and Tor both cold** (both apps stopped, then RVAH started by
  the play request): 15.1 s to the first picture. The first status line
  came after 5.3 s, which is RVAH starting and opening its core; Tor was
  connected by 7.4 s; the file was known at 11.4 s.

## While it plays

- **Six and a half minutes of the smaller film with no key pressed:** the
  position went from 39.7 s to 408.7 s in 367 s of wall clock, the player
  kept its full read-ahead of two minutes throughout, and the stick stayed
  awake. Its screensaver is due five minutes after the last key.
- At 6 Mbit/s the player's buffer grew by about three seconds for every
  second played until it was full.
- **Seeking** (the larger film): eight presses of fast-forward, four
  minutes, played on about eight seconds after the last press; five
  presses back, fifty seconds, about four seconds after. Pause and play
  worked.
- **Leaving the player** took the companion's notification from
  "Streaming" to "Ready" every time: the stream is stopped there.

## When things go wrong

- **The companion stopped during a film, before RVAH had a data source of
  its own:** Android killed RVAH with it. Its log: "Killing … depends on
  provider … in dying proc". The person would have been thrown back to the
  device's home screen without a word.
- **The same, with the data source** (`CompanionDataSource`): RVAH kept
  running, played out what it had buffered, and the player then failed.
- **The same, with the supervised start and the second prepare:** 15 s
  into the larger film the companion was stopped. RVAH played to 14.2 s of
  film, said "The stream was stopped; starting it again…", had the file
  known again 2.7 s later and a picture 11.4 s later, from the same place.
  The companion had been started again by the call and had to bring Tor
  back up.
- **The companion stopped just as a start's file became known:** 1.4 s
  later RVAH's log said "start failed: The stream stopped", and the try
  ended. With a list behind it the next release would have been tried.

## Found on the way

- **Native libraries older than the Kotlin bindings crash, they are not
  refused.** The first APK carried libraries built before a function
  gained an argument: RVAH started, and died with a segmentation fault at
  the first call of that function. Nothing in the build or at start-up
  noticed the mismatch.
- **The player did not keep the screen on.** With no key pressed for five
  minutes the stick's screensaver came up over the film; RVAH's player had
  never asked for the screen, for any source. It does now, while a film
  starts or plays.
- **A player failure with the controls hidden was a black screen** until a
  key was pressed. The controls now come back.
- **This device keeps the shell out of the shared add-on folder** and
  **keeps no debug-level log lines.** A debug build now also reads
  packages from its own files folder, and the timing lines are info
  lines.

## Not measured here

- A real catalogue and a sources list: the release was named by hand, so
  the walk to the next release and "Prepare the first source before Play"
  were not exercised on the device.
- A pause of more than ten minutes. The companion was stopped instead,
  which leaves the stream unknown where the pause leaves it dead; RVAH
  reads both as gone.
- The other install order (RVAH before the companion): it needs the
  companion uninstalled.
- A release build, a second device, sound (the test plays silently), and
  anything on the Shield, which is never woken for a test.
- A leak audit of RVAH itself. The companion's is in `validation.md`; RVAH
  opens no connection of its own for a companion stream, by construction,
  and that was not put under a capture here.
- One evening, one network, two films with one swarm each: ranges, not
  distributions.
