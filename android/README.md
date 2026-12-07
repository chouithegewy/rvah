# RVAH Android TV

The Android app is a native Kotlin/Compose TV shell. Rust owns add-on trust,
Wasmi sandboxing, permissions, networking, settings, secrets policy, source
selection, and watch history. Media3 owns the activity-scoped player, surface,
media session, lifecycle, and remote controls.

Requirements: JDK 17, Android SDK/API 36, NDK, Gradle 8.11+, and `cargo-ndk`.

```sh
sh android/build-rust.sh
cd android
./gradlew :app:assembleDebug -Prvah.trustedKeys=$(cat ../keys/verify.pub)
```

`build-rust.sh` packages `arm64-v8a`, `armeabi-v7a`, and `x86_64` native
libraries and generates the UniFFI Kotlin sources (both gitignored). All
exported Rust calls are blocking; the app makes them on `Dispatchers.IO`,
including opening the core at startup.

## Trusted keys and installing add-ons

A build installs only `.rvah` packages signed by one of its trusted Ed25519
keys, given as hex (comma-separated for several) through the
`rvah.trustedKeys` Gradle property — on the command line as above, or once in
`~/.gradle/gradle.properties`. A build without keys can install nothing and
says so on the Install screen.

Copy a package and its detached signature into the app's add-on folder (no
storage permission needed; the Install screen shows the exact path):

```sh
adb push real-debrid.rvah real-debrid.rvah.sig \
  /sdcard/Android/data/com.rvah.tv.debug/files/addons/
```

Some devices keep the shell out of that folder (a Fire TV stick does). A
debug build also looks in its own files folder, which `run-as` can fill:

```sh
adb push real-debrid.rvah real-debrid.rvah.sig /data/local/tmp/
adb shell run-as com.rvah.tv.debug sh -c \
  'mkdir -p files/packages && cp /data/local/tmp/real-debrid.rvah* files/packages/'
```

Install add-on → pick the package → review the consent screen (signer
fingerprint, capabilities, network hosts, storage, secrets) → Approve. The
core re-verifies the signature on approval and refuses the install if the
package's permissions no longer match what was shown.

For Real-Debrid: Settings → Real-Debrid Downloads → **Link account**. The TV
shows a code; open `real-debrid.com/device` on a phone or computer, sign in
there, and enter it. The TV notices within a few seconds and shows the linked
account. The tokens go straight to the Keystore-backed vault, and the host
refreshes the access token when it expires, so linking is a one-time step.
Typing your private `api_token` (real-debrid.com/apitoken) on the same
screen still works. Version 0.2.0 of the add-on is needed for linking.

Settings → Portable profile creates or imports a profile recovery key and
protects it with an Android Keystore AES-256-GCM key. Use the document picker
to export/import an encrypted `.rvah-profile` and its recovery-key text file as
separate documents. Import the key first on a new device. Imported settings and
credentials are overlaid, but add-on packages and permissions are never
silently installed or granted; use the native CLI's signed `profile-restore`
flow when exact package reconstruction is required.

An add-on that failed three times in a row is quarantined; the same screen
re-enables it once its credentials are fixed. Diagnostics lists recent core
events, including add-ons whose runtime failed to load.

## Remote

D-pad moves between controls and Select activates them. In the player, the
play/pause button has focus first; media keys (play/pause, fast-forward,
rewind) work regardless of focus; Back stops playback and returns to the
catalog.

A web source (an add-on's page, opened in the web player) shows only its
video, filling the screen with the sound on, in nested embed frames too. OK
or Play/Pause pauses and resumes; Back leaves. A player that waits for a
click on its own poster or play button is started for you. The rest of the
page takes no space once the video shows, so a part wider than the screen
(a live player's buffer bar) cannot move the video off it. A video that should
play but has had nothing to play for 20 s (a live feed that stopped) reloads
its page, at most three times in a row until it has played a minute again.
The page may come with a cookie from its add-on, set for that page's address
before it loads.
Amazon's WebView (Fire OS) shows a page's video only in the page's own
fullscreen mode: there the player sends itself F12 until the video is in it
(web-player.js answers the key), and keeps nothing opaque behind the WebView.

Home keeps discovery lightweight: search is at the top, then two columns of
Trending & popular, Recently added, Genres, Trakt, Downloads, and any remaining
collections. Opening one loads a poster grid; moving focus updates its synopsis
and ratings pane. A small first batch of artwork and details is prefetched into
bounded Coil caches. A valid YouTube trailer opens in an in-app embed, and the
first trailer starts after four idle seconds on a focused title.

## Playback buffer

Media is never cached to disk; ExoPlayer reads ahead in memory (`BufferPlan.kt`).
The read-ahead stops at 120 s or at a byte budget: half the Java heap
(`largeHeap` is on), at most an eighth of RAM, between 16 and 256 MiB, and
a quarter-size budget on low-RAM devices. On a typical 2 GB TV that is
256 MiB, about 27 s of an 80 Mbps 4K remux and the full 120 s below
about 18 Mbps. ExoPlayer's defaults were 50 s or about 138 MiB.

Playback starts after 1 s of buffer and resumes 5 s after a stall. Nothing
is kept behind the playhead. ExoPlayer would count that against the same
budget, so rewinding re-fetches instead, which takes about a second. Debug
builds show the live read-ahead and budget under the player controls and log
the plan as `buffer plan:` under the tag `rvah`.

The video surface is fitted to Media3's decoded display ratio, including
non-square pixels. Media3 text cues are drawn in a separate Compose overlay;
choosing an online subtitle explicitly enables text, marks that external track
as preferred, and resumes the same playback position.

## Streams from the companion app

An add-on that declared `companion = true` can answer a release with a
stream that RVAH Tor (`rvah-tor/android`) fetches through Tor. RVAH reaches
that app through its content provider, which is guarded by a signature
permission: **both apps must be signed with the same key**, as two debug
builds from one machine are. RVAH checks that too: it talks only to the
package `com.rvah.tor` signed like itself, so that no other app can stand
in for the companion. Without it, or with one signed otherwise, the tries
end with "The RVAH Tor app is not installed"; no other release is tried,
and none is marked.

RVAH is the companion's only host, and keeps its streams accounted for:

- Before an add-on with the permission is asked for something to play,
  every stream the companion still runs is stopped, except the one the
  player holds. That heals what an app that was killed, or a start that
  was abandoned, left behind.
- What was prepared for a player that is left in that moment is stopped,
  and so is a stream begun before Play that the try does not end up
  playing.
- When the companion will not take a stream for its own reasons (missing,
  no Tor, low storage, busy), or Tor is still connecting after a minute,
  the tries end with that reason.
- RVAH holds the companion's provider by unstable references only, for
  control calls and for the stream itself (`CompanionDataSource`).
  Android kills every process that holds a stable reference to a
  provider whose process dies, and Media3's own source for `content://`
  addresses holds one while a file is open: on a Fire TV stick, stopping
  the companion during a film killed RVAH with it. With the source of
  its own, RVAH plays out its buffer and carries on as below.

- Choosing a release waits until the companion knows the stream's file,
  reading its status four times a second. The player then opens the
  stream and shows the companion's progress ("Finding peers · 14 found",
  "Buffering 3 s of 5 s") until the first picture. The start is watched
  to that picture (`superviseStart`, `startVerdict`): a stream that dies
  or is gone, a player that gives up, or a minute without a picture
  fails the release, which is marked, and the next one is tried. The
  minute is each release's own, from when its try began.
- The companion stops a stream nobody has read for ten minutes, which a
  long pause is, and it can crash. RVAH looks at the stream when the
  player gives up and when it plays again after a pause. When it is
  gone, RVAH says "The stream was stopped; starting it again…", has the
  release that was playing prepared again and goes on from where the
  film was; not twice within a minute. After a long pause that wait
  comes when Play is pressed.
- The stream is stopped at the companion when the player is left or plays
  something else.
- While RVAH is in front and such an add-on is enabled, it asks the
  companion every five minutes to keep Tor running, since starting Tor
  takes longer than a start should. The companion holds for ten minutes
  from each call and then idles for five more before it stops Tor.
- Settings shows "Prepare the first source before Play" while such an
  add-on is enabled; it is off until switched on. With it on, the first
  release of a sources list is begun at the companion as soon as the list
  shows it, and stopped when another is played or the list is left
  (`SourcesState.prepareAhead` in `Sources.kt`).

The waiting, the progress lines, the stop rules, the verdict on a start
and the setting's rules are JVM-tested (`CompanionTest`,
`CompanionOwnershipTest`, `StartSupervisionTest`, `ReleaseChoiceTest`,
`StartLoopTest`, `PrepareAheadTest`, `CompanionDataSourceTest`). The
whole was run on a Fire TV stick with an add-on that answers with
companion streams: starts, seeks, leaving the player, a release with no
file list giving way to the next, a failed start, a pause of eleven
minutes, and the companion stopped during a film. What that run did not
cover (a real catalogue and sources list, "Prepare the first source
before Play", a release build) is listed in
`rvah-tor/docs/measurements/2026-11-rvah-end-to-end.md` under "Not
measured here".

### Playing a release from the command line (debug builds)

A debug build plays a release when its activity is started, or reached,
with the release's info hash, through the first enabled `debrid` add-on
and with no list behind it:

```sh
adb shell am start -n com.rvah.tv.debug/com.rvah.tv.MainActivity --activity-single-top \
  --es rvah.play_hash <40 hex digits> --es rvah.play_name <name> --es rvah.play_runtime_s <seconds>
```

`rvah.play_season` and `rvah.play_episode` pick an episode from a pack;
`--ez rvah.silent true` plays without sound. `--es rvah.play_title <name>`
keeps the request's progress under that name: a later request with the
same name goes on where the earlier one stopped, after asking as the app
asks about any title started before (without it, each request is a title
of its own and starts at the beginning). Several hashes with commas
between them are a list: the first is played, and the others are behind
it as the releases of a sources list are, so that a release that cannot
play gives way to the next. Every playback in a debug
build logs its start under the tag `rvah`, with the milliseconds since
Play: `play: requested`, `play: waiting "…"`, `play: prepared after …`,
`play: stream "…"`, `play: first picture after …`, `play: start failed
"…"`, `play: stream gone; preparing it again at …`, `play: failed "…"`.
They are info lines: some devices keep no debug lines.

Each such request is a title of its own, so none resumes where another
stopped. A release build reads none of these extras. In a debug build
any app on the device can send them, the activity being the launcher's:
a debug build is for a device under test, not for daily use with a
debrid account.

## Emulator

`android/tv-emulator.sh` runs the app on an Android TV emulator (API 36,
x86_64, 1080p) for testing and debugging without a TV:

```sh
export ANDROID_HOME=~/Android/Sdk          # needs cmdline-tools/latest
android/tv-emulator.sh setup               # once: emulator, TV image, AVD "rvah-tv"
android/tv-emulator.sh run                 # boot, build + install, push add-ons, launch
android/tv-emulator.sh logs                # the app's log; Rust core lines are tagged rvah
android/tv-emulator.sh key down down ok    # drive it like a remote
android/tv-emulator.sh screenshot shot.png
```

`run` builds only the x86_64 core and installs the debug APK, trusting
`keys/verify.pub` if it exists. `addons` pushes every signed `*.rvah` in the
repository root; install them from the app's Install screen as on a TV. In
the emulator window, the arrow keys and Enter work as the D-pad.

The emulator needs hardware virtualization: `/dev/kvm` must exist and be
writable by you. On AMD, enable "SVM Mode" in the firmware settings (Intel:
VT-x), reboot, and add yourself to the `kvm` group if needed
(`sudo usermod -aG kvm "$USER"`). Without it, `start` stops with that advice.

Debug builds send the Rust core's debug lines (each add-on call with its
outcome and duration, credential refreshes) to logcat under the tag `rvah`,
on a physical TV as well: `adb logcat -s rvah`.

To test playback on a TV someone is near, launch a debug build silent: its
videos then play with no audio track at all, so even surround sound passed
straight through to the TV stays quiet (turning the volume down does not
help there: the Shield sends full volume over HDMI and leaves volume to the
TV). Any launch without the extra brings sound back, as does force-stopping
the app.

```sh
adb shell am start -S -n com.rvah.tv.debug/com.rvah.tv.MainActivity --ez rvah.silent true
```

## Verification status

Rust side: `cargo test -p rvah-android` covers install preview and consent,
trusted-signer checks, secrets, setting validation, quarantine recovery, page
cursors for browse and search, and device-code sign-in;
the crate cross-compiles for `arm64-v8a` and `armeabi-v7a` with NDK 27.
Kotlin side: `./gradlew :app:testDebugUnitTest` runs the JVM tests;
`assembleDebug`, `assembleDebugAndroidTest`, and the R8-minified
`assembleRelease` build (JNA and UniFFI classes survive shrinking).
`PlaybackMediaInstrumentedTest` needs a device or emulator
(`connectedDebugAndroidTest`), since `MediaItem` uses `android.net.Uri`.
First-frame rendering, D-pad focus, hardware decode, and audio sync still
need a physical Android TV smoke test.

`node --test android/test/web-player.test.mjs` checks the web player's
video-only presentation in Chrome (sound, nested cross-origin frames,
replacement videos, players behind a poster, page parts wider than a TV's
screen, frozen feeds) with local synthetic media; set
`CHROME_BIN` if Chrome is not on `PATH` as `google-chrome`.

Browse and search grids include a "More" tile while the add-on reports another
page. Loaded pages survive a trip to the player or into a subdirectory, and
Back refocuses the poster that was opened. The paging rules are in `Listing.kt`
(JVM-tested in `ListingTest`).
