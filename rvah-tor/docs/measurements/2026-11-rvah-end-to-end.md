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
  hosts" and "start streams through the RVAH Tor app". After the review
  its corrected version was installed the same way, as an update.
- **Films:** the two open test films of the other measurements, 1.2 and
  6 Mbit/s, each asked for by its info hash on the command line through
  the debug build's play intent (`android/README.md`), with its runtime.
  No catalogue was involved. Most runs named one release, with no next
  one; the walk named two.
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

### On the final build

After the review's corrections, with the corrected add-on: twelve starts
in a row, the two films in turn, RVAH at its home screen and Tor running.
The two apps on the stick were byte for byte the ones the whole-tree
check built from the commit.

| film | the file known after s | first picture after s |
|---|---|---|
| 1.2 Mbit/s | 2.8, 2.8, 2.8, 2.7, 2.7, 3.7 | 6.0, 5.9, 5.7, 6.4, 5.3, 8.0 |
| 6 Mbit/s | 3.2, 3.1, 3.0, 3.2, 3.3, 3.0 | 7.4, 6.8, 6.3, 7.8, 7.0, 6.2 |

- **All twelve under ten seconds**, 5.3 to 8.0 s; the medians are 6.0 s
  and 6.9 s. That is one to two seconds faster than the first table and
  as fast as the companion's own test player had been. Why was not looked
  into: the corrections were not aimed at speed, and the hour and the
  swarms differ.
- **Not every start makes it.** Seven more starts of that build were made
  singly, during other checks in the same hour: 5.6, 6.0, 6.2, 7.4, 9.1,
  10.6 and 14.4 s. For the slowest, the first start after the add-on was
  updated and RVAH restarted, the file was known after 4.3 s and the
  picture came ten seconds later; the lines in between were not kept, for
  either of the two. Of nineteen starts on this build with Tor running,
  seventeen showed a picture in under ten seconds.
- One more was asked for while Tor was still connecting (at 92 %):
  11.4 s.

## While it plays

- **Six minutes of the smaller film with no key pressed** (seven from the
  request): the position went from 39.7 s to 408.7 s, 369 s of film, in
  367 s of wall clock; the player kept its full read-ahead of two minutes
  throughout, and the stick stayed awake. Its screensaver is due five
  minutes after the last key.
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
  later RVAH's log said `play: start failed "The stream stopped"`, and the
  try ended: there was no next release in that run.

## A release that cannot play, and the next one

After the review of this work the debug build's intent took a list, and
the walk was run: two releases, the first an info hash that no swarm has.

- The companion was named some peers for it, none of which had it, and
  went on to wait for a file list that never came. After 61.3 s RVAH
  stopped it and said "That release can't play; trying another (2 of 2)…".
- The second release, the larger film, had its file known 2.9 s later and
  its first picture 8.5 s after its own try began, 69.8 s after Play.
- Before the review's correction the second release would have been
  failed on RVAH's first look at it: its minute was counted from Play,
  and the first release had used it up. That was found by the reviewer
  and by reading, not on the device, where every earlier run had named
  one release.

## A film paused for eleven minutes

The larger film, paused 14 s in, with the player's read-ahead full (two
minutes). The stick's screensaver came up after five minutes, as it may
over a paused film. The companion's notification went from "Streaming" to
"Ready" between the tenth and the eleventh minute: it stops a stream
nobody has read for ten.

- **As first built** (the stream was only looked at when the player gave
  up): Play went on at once, from the buffer. Two minutes later, at
  134.6 s of film, the buffer ran dry; RVAH said the stream was gone, had
  the file known again 2.3 s later and a picture 11.6 s later, and played
  on. The film played, with a break of twelve seconds in the middle of a
  scene, two minutes after Play.
- **After the review's correction** (the stream is also looked at when
  the player plays again after a pause): the stream was prepared again
  as Play was pressed. Ten seconds after Play the film was playing from
  where it had been paused (15.5 s) and the companion was streaming
  again. The exact time of the picture is not known: the device had
  dropped the app's log lines of that minute by the time they were read.

## The companion stopped again, on the final build

15 s into the larger film. RVAH played out its buffer to 25.2 s of film,
said the stream was gone, and had a picture again 18.3 s later; the
companion took eight of those seconds to bring Tor back up. The screen's
contents were then hashed every eight seconds for three minutes and
differed at every look: the film played on. The player's published
position did not: it stops changing once the read-ahead is full, which is
why earlier tables here stop quoting it there.

## From the catalogue to a picture, with real releases

Later that evening the stick's RVAH was given a catalogue add-on and a
sources add-on (the second kept outside this repository), and a freely
licensed short film of fifteen minutes was searched for, opened and
played from its list of sources, with the remote's keys sent over adb.

- **The list and the walk.** The list came back with the largest
  releases first, and thirteen of them were larger than the streaming
  add-on allows for a film of that length. Play on the first release
  walked past them, one a second, each marked in the list with the
  add-on's reason, and started the fourteenth: prepared after 15.4 s,
  first picture 30.0 s after Play. Leaving the player put the remote on
  the release that had played.
- **That release chosen directly, three times:** prepared after 3.0 s
  each time, first picture after 25.2, 24.8 and 23.0 s.
- **Where the time goes.** Two things that the test films do not show:
  - The file is a Matroska file with its index in its last 21 KB. The
    player reads the head and then needs the last piece of the file
    before it shows anything. The companion had the first twelve seconds
    of the film held 7 to 10 s after the stream was opened, and the last
    piece only 5 to 6 s after that: the end of a file is fetched with
    what peers have to spare, and a swarm of two dozen has little to
    spare at a start.
  - A film watched before goes on where it stopped. The companion builds
    its buffer at the beginning, the player then jumps (to between 80 and
    120 s into the film here), and the buffer is built again at the new
    place: 8 to 10 s more. The three starts above were such starts.
- **Without the add-on's size rule** (its owner had it taken out that
  night) Play on the first release tried the large ones instead of
  stepping over them. The list gave them between none and three seeders.
  Three found peers and never a file list, and each gave way after its
  minute; the fourth was prepared after 21 s and showed no picture in the
  rest of its minute. Four and a half minutes after Play there was no
  picture, and nine more such releases stood before the one that plays.
  A release gets its minute whatever the list says of its swarm.
- **So the ten seconds of the tables above are a start of a well-seeded
  file that plays from its head.** This release, from a list, took 23 to
  30 s. One film, one release, one evening.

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
- **Back with the controls showing takes three presses to leave the
  player.** The first only takes the highlight off the button, the second
  hides the controls, the third leaves. The player has been so since
  before this work. It was noticed when two presses meant to leave a film
  left it playing; Home then paused it behind the device's own screen,
  with its stream held, as a pause holds it.
- **Releases the add-on refuses without asking anyone are still tried a
  second apart.** The spacing keeps a run of quick refusals from
  hammering a debrid service; a refusal by size never leaves the device.
  It cost thirteen seconds in the walk above.
- **The title's page says "install or update an add-on that can search
  and play"** whenever no installed add-on searches by itself, although
  "Find sources" is on the same page and works.
- **This device keeps the shell out of the shared add-on folder** and
  **keeps no debug-level log lines.** A debug build now also reads
  packages from its own files folder, and the timing lines are info
  lines.

## Not measured here

- "Prepare the first source before Play" was not exercised on the device,
  and neither was a release that is prepared, played and then does not
  start, with another behind it (the walks that were run failed before
  the player opened anything). The list was run for one film.
- A real remote: every key was sent over adb, which a text field treats
  differently (it lets a remote's arrow keys leave the field, not
  adb's). Typing a search with the remote was therefore not tried.
- A native library that does not match the bindings: the check at
  start-up was added after the crash above and was not tried with a
  wrong library.
- The other install order (RVAH before the companion): it needs the
  companion uninstalled.
- A release build: its code-shrinking step passes on this commit, and
  none was installed or played. A second device, sound (the test plays
  silently), and anything on the Shield, which is never woken for a test.
- A leak audit of RVAH itself. The companion's is in `validation.md`; RVAH
  opens no connection of its own for a companion stream, by construction,
  and that was not put under a capture here.
- One evening, one network, two films with one swarm each: ranges, not
  distributions.
