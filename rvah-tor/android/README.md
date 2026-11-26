# RVAH Tor companion

A separate TV application with package `com.rvah.tor`, min SDK 30 and native
`armeabi-v7a` / `arm64-v8a` libraries. It shares the main app's Gradle, AGP,
Kotlin and default debug signing key. Release builds must use the same signing
key as the caller to satisfy the signature permission.

Build with an installed JDK 17+, Android SDK 37, NDK 27.2, the two Rust Android
targets and cargo-ndk. Configure `sdk.dir` in an ignored `local.properties` or
set `ANDROID_HOME`. Set `ANDROID_NDK_HOME` and optionally `CARGO_TARGET_DIR`,
then run:

```sh
./build-rust.sh
./gradlew --offline :app:testDebugUnitTest :app:assembleDebug
```

The first dependency fetch may require an online Gradle run. Generated Kotlin
bindings and `.so` files are build artifacts, excluded from Git; both are built
from the same UniFFI API metadata. The APK build requires `build-rust.sh` first.
There is no socket server or proxy port.

## Reading and control

`content://com.rvah.tor.stream/stream/<16 lowercase hex id>?offset=<bytes>` is
read only. The default offset is zero; malformed or negative offsets also mean
zero. `query` returns `DISPLAY_NAME` and `SIZE` (remaining bytes for an offset
URI). Only exact URI read grants should be handed to external players.
`call(prepare|status|stop|list|warm)` independently enforces the signature permission;
a granted stream URI gives no control access. `warm` starts Tor if it is not
running and keeps it and the service up for ten minutes from the call although
no stream is active; its answer is Tor's status. The service's five idle
minutes follow, so Tor stops fifteen minutes after the last call. A host
repeats it while it is in front of the person, so that Play does not wait
for Tor.

`prepare` refuses with `{"error":{"code","message"}}`. `bad_request` is a
verdict on what was asked (the info hash). The others are the companion's
own state, and a host should not hold them against a release: `tor_down`,
`low_storage`, `stopped`, and `busy` when another stream is still running
or the cache is being cleared.

The implementation deliberately uses `StorageManager.openProxyFileDescriptor`
and `ProxyFileDescriptorCallback`, available at min SDK 30, in place of the
plan's pipe. This lets stock content-URI players obtain file length and perform
real random-access seeks. Callback offsets are relative to the URI's initial
offset; nonsequential reads reopen the core reader. Every close/replacement,
open failure, or cancellation closes its native handle. Native reads are
bounded at 45 seconds so a stalled read cannot indefinitely prevent Android
from delivering the release callback on the same callback thread.

The foreground service keeps CPU and Wi-Fi locks while streams are live,
releases them when streams end, and shuts down the one native owner after five
idle minutes. The screen's status polling does not restart a shut-down owner.

## Debug playback checks

Debug builds alone provide a runtime hash input, exact-URI external player
launch, and an internal Media3 test player. Release builds contain no test
controls, hash extras, or Media3 dependency. The internal player disables audio
tracks and emits no audio; it never changes device volume. It holds the screen
on while playing and clears that flag on stop.

Start `MainActivity`, then send test extras to the debug-only
`DebugControlReceiver`. It requires `android.permission.DUMP`, which adb shell
has; public launcher intent extras cannot control streaming. For example:

```sh
adb -s "$ANDROID_SERIAL" shell am start -n com.rvah.tor/.MainActivity
adb -s "$ANDROID_SERIAL" shell am broadcast \
  -n com.rvah.tor/.DebugControlReceiver --es debug_hash "$HASH" \
  --ei debug_runtime_s 888 --ei debug_pool 8 --el debug_cache_mib 64 \
  --el debug_play_ms 120000
```

`debug_cache_mib` is 0 for automatic or 32–512. The initial settings callbacks
do not overwrite explicit test controls. Optional long extras: `debug_play_ms` (default 120000, range 1000–1800000),
`debug_seek_after_ms`, and `debug_seek_ms`. A subsequent protected broadcast can send `debug_seek_ms` to seek immediately, or `debug_stop=true` to
stop. No hashes belong in saved scripts or committed commands. Playback starts
when the core reports `ready`; the test duration begins when the player starts.
With the boolean extra `debug_open_early` the player opens the stream as soon
as its file is known and decides for itself when it has enough to play: what a
host does that does not wait for `ready`. While a test stream waits to start,
its status is read ten times a second.

Events carry `from_prepare_ms`, the time since the request: `ready` (or
`file_known`), `player_started`, `first_frame` (the first picture, which a
player shows before it plays) and `playing`.

Logcat tag `RVAHTorTest` emits JSON events and one-second samples with elapsed
and playback time, rendered and dropped video frames, unexpected rebuffer count and duration, intentional seek-buffer count, first
frame time, seek-to-rendered-frame latency, cache bytes/cap, tunnel/ejection counts, swaps, duplicate bytes (in all and by
cause), blocks asked again, peers connected, how short the stream is and the player's lead. At the duration
limit it emits a `summary`, releases the player, and stops that test stream.
`player_error` contains only the numeric Media3 error code. No hash, file name,
URI, destination, or exception text is logged. The visible video surface and
metrics support a screen capture of decoded playback without leaving this app.

For a foreground native-CLI measurement, a protected debug broadcast can set
`debug_hold_awake_ms` (1000–1800000) to keep this activity's screen on without
starting a second stream. `debug_stop=true`, activity destruction, or the
bounded duration releases that flag. This does not change system power settings.

A protected debug broadcast may provide `debug_external_package` alongside
`debug_hash` to exercise an installed external player directly, with an exact
URI read grant. This avoids changing the system's preferred-player selection.
Stopping the test clears that package selection. Release builds omit this API.
