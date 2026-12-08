# RVAH host changes for the companion (phase 2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** RVAH can play a release that an add-on had prepared by the companion app (rvah-tor): an add-on asks the companion through the host, returns an opaque reference, and the TV app waits, plays, seeks and stops that stream, with a start under ten seconds when Tor is already running.

**Architecture:** Everything an add-on sees stays JSON over the one host-call import. A new manifest permission (`companion`) gates a new host function (`companion_call`) and a new `Protocol` value (`companion`), whose url is `rvah+companion://stream/<id>`. The Rust host reaches the companion through a platform channel: on Android a UniFFI callback into the app, which calls the companion's content provider; elsewhere there is none. The TV app polls the companion itself while a start is awaited, opens the stream as soon as its file is known, and tells the companion to stop when playback ends.

**Tech Stack:** Rust (crates `rvah-addon-sdk`, `rvah-addon-host`, `rvah-player`, `rvah-core`, `rvah-android`, `rvah-testkit`), UniFFI 0.32 proc-macros, Kotlin/Compose for TV with Media3 (`android/`), and the companion app (`rvah-tor/android`) for one new control method.

**Spec:** `docs/superpowers/specs/2026-11-23-companion-tor-streaming-design.md`, sections "Flow", "RVAH host changes (public repo, generic)" and "What the person sees". The companion's contract as built: `rvah-tor/android/app/src/main/java/com/rvah/tor/StreamProvider.kt`, `StreamUri.kt`, `rvah-tor/core/src/api.rs`.

## Global Constraints

- The repository is public: no hostnames, IP addresses, keys, personal names, site names or info hashes in code, tests, fixtures, logs, docs or commit messages. Test info hashes are made-up patterns (`"a".repeat(40)`).
- The add-on never gets an address: not the provider authority, not a `content://` URL, not a peer or tracker address beyond what it sends.
- Add-ons may call the companion methods `prepare` and `status` only. The host itself may also call `stop`, `list` and `warm`.
- Without the `companion` permission, and without the companion installed, the host call fails with a clear error; nothing else changes for such add-ons, and an add-on without the permission keeps its permission hash.
- Additive on the wire: a new optional field is left out when empty; old add-ons and old packages keep working unchanged.
- The check that add-ons cannot reach local or private addresses is not touched.
- Companion identity (do not invent others): authority `com.rvah.tor.stream`, permission `com.rvah.tor.permission.STREAM` (signature), package `com.rvah.tor`, stream URI `content://com.rvah.tor.stream/stream/<16 lowercase hex>`, control methods through `ContentResolver.call` answering a `Bundle` with key `"json"`.
- The reference an add-on returns: `rvah+companion://stream/<id>`, `<id>` exactly 16 characters of `[0-9a-f]`, nothing after it.
- Waiting: status is read four times a second while a start is awaited; the player opens the stream as soon as the status names the file (`file_bytes` not null); a stream that is `dead`, or has no file after 60 s, is a failed release: the next one is tried and the release is not remembered as refused.
- Commands (from the repository root unless said otherwise): `cargo fmt --all -- --check`; `cargo clippy --workspace -- -D warnings`; `cargo test --workspace`; `cargo test --workspace --all-features`; per example add-on `cargo test --locked --manifest-path examples/addons/<name>/Cargo.toml`; Android: `sh android/build-rust.sh` then, in `android/`, `./gradlew :app:testDebugUnitTest :app:assembleDebug` (JDK 17 and the SDK as in the memory note on the build environment).

## Review Focus

- An add-on **without** the permission returns a `companion` source, or calls `companion_call`: rejected with a message that names the missing permission, and the companion is never reached.
- An add-on **with** the permission asks for `stop`, `list`, `warm` or an unknown method: refused, the companion is never reached.
- A reference that is not exactly `rvah+companion://stream/<16 hex>` (uppercase, 15 or 17 characters, a query, a path after the id, another host part): rejected before any player sees it.
- The companion is not installed, or installed with a different signature: the add-on gets a clear error, the TV app shows it and tries the next release; nothing crashes and nothing is remembered as refused.
- The person leaves the waiting screen, or picks another release, while a stream is being prepared: that stream is stopped at the companion; a stream is never left running with nobody watching.

---

### Task 1: The add-on interface (SDK)

**Files:**
- Modify: `crates/rvah-addon-sdk/src/types.rs` (`Protocol` at 96, `impl Protocol` at 148, `Release` at 407, tests from 463)
- Modify: `crates/rvah-addon-sdk/src/provider.rs` (`HostApi` at 62)
- Modify: `crates/rvah-addon-sdk/src/guest.rs` (helpers near 276, `ScriptedHost` match at 448)
- Modify: `crates/rvah-addon-sdk/tests/prop.rs:13` (exhaustive `Protocol` match)
- Modify, to keep the workspace compiling: every exhaustive `match` on `Protocol` and every `Release { .. }` literal: `crates/rvah-player/src/validate.rs:118`, `crates/rvah-core/src/playback.rs:60`, `crates/rvah-android/src/lib.rs:330` and `:511`, `crates/rvah-addon-host/src/runtime.rs:504` and `:622`, `crates/rvah-core/tests/flows.rs:989`, `examples/addons/prowlarr/src/prowlarr.rs:213`, `examples/addons/real-debrid/src/lib.rs:588`. In this task a `Companion` source is treated everywhere exactly as `Veilid` is today (unsupported); Tasks 3 and 4 change that.

**Interfaces:**
- Produces:
  - `Protocol::Companion` (wire value `"companion"`). `Protocol::from_url` never returns it.
  - `impl Protocol { pub const COMPANION_PREFIX: &'static str = "rvah+companion://stream/"; pub fn companion_stream_id(url: &str) -> Option<&str>; pub fn companion_reference(stream_id: &str) -> Option<String>; }`
  - `Release.trackers: Vec<String>` with `#[serde(default, skip_serializing_if = "Vec::is_empty")]`.
  - `pub struct CompanionPrepare { pub info_hash: String, pub name: String, pub season: Option<u32>, pub episode: Option<u32>, pub runtime_s: Option<u32>, pub trackers: Vec<String> }` (Serialize, Deserialize, Clone, Debug, PartialEq; every key always written, an absent option as `null`).
  - `HostApi::companion_call(&self, method: &str, arg: &str) -> Result<String, AddonError>` with a default body that fails: `AddonErrorCode::NotFound`, message `"no companion app on this host"`.
  - Guest: `pub fn companion_call(host: &dyn Host, method: &str, arg: &str) -> Result<String, AddonError>` (request `{"fn":"companion_call","method":…,"arg":…}`, answer `{"value":"<the companion's json>"}`), `pub fn companion_prepare(host: &dyn Host, request: &CompanionPrepare) -> Result<String, AddonError>` (returns the stream id; a companion answer `{"error":{"code","message"}}` becomes an `Err` with code `Internal`, the companion's message, user visible; an answer that is neither is `Malformed`), `pub fn companion_status(host: &dyn Host, stream_id: &str) -> Result<serde_json::Value, AddonError>`.
  - `ScriptedHost::with_companion(self, answers: Vec<(&str, &str)>) -> Self`: scripted `(method, json answer)` pairs, consumed in order; a call with nothing scripted fails as the default host does.

- [ ] **Step 1: Write the failing tests** in `types.rs` tests:

```rust
#[test]
fn a_companion_reference_is_sixteen_hex_characters_and_nothing_else() {
    let id = "0123456789abcdef";
    let url = Protocol::companion_reference(id).unwrap();
    assert_eq!(url, "rvah+companion://stream/0123456789abcdef");
    assert_eq!(Protocol::companion_stream_id(&url), Some(id));
    for bad in [
        "rvah+companion://stream/0123456789abcde",       // 15
        "rvah+companion://stream/0123456789abcdef0",     // 17
        "rvah+companion://stream/0123456789ABCDEF",      // uppercase
        "rvah+companion://stream/0123456789abcdef?offset=1",
        "rvah+companion://stream/0123456789abcdef/x",
        "rvah+companion://other/0123456789abcdef",
        "content://com.rvah.tor.stream/stream/0123456789abcdef",
        "https://example.invalid/0123456789abcdef",
    ] {
        assert_eq!(Protocol::companion_stream_id(bad), None, "{bad}");
    }
    assert_eq!(Protocol::companion_reference("xyz"), None);
    // An add-on has to say so: the protocol is never read off a url.
    assert_eq!(Protocol::from_url(&url), None);
    assert_eq!(serde_json::to_string(&Protocol::Companion).unwrap(), "\"companion\"");
}

#[test]
fn trackers_are_optional_on_the_wire() {
    let bare = Release { name: "n".into(), info_hash: "a".repeat(40), size_bytes: None, seeders: None, origin: None, trackers: vec![] };
    let json = serde_json::to_string(&bare).unwrap();
    assert!(!json.contains("trackers"), "{json}");
    assert_eq!(serde_json::from_str::<Release>(&json).unwrap(), bare);
    let with = Release { trackers: vec!["https://tracker.invalid/announce".into()], ..bare };
    let json = serde_json::to_string(&with).unwrap();
    assert_eq!(serde_json::from_str::<Release>(&json).unwrap(), with);
}

#[test]
fn a_prepare_request_writes_every_key() {
    let request = CompanionPrepare { info_hash: "a".repeat(40), name: "n".into(), season: None, episode: None, runtime_s: None, trackers: vec![] };
    let value: serde_json::Value = serde_json::to_value(&request).unwrap();
    for key in ["info_hash", "name", "season", "episode", "runtime_s", "trackers"] {
        assert!(value.get(key).is_some(), "{key}");
    }
    assert!(value["season"].is_null());
}
```

In `provider.rs` tests: `the_default_host_has_no_companion` (`NullHost.companion_call("prepare", "{}")` is `Err` with code `NotFound`). In `guest.rs` tests: `an_add_on_prepares_a_stream_and_reads_its_status` (a `ScriptedHost::with_companion(vec![("prepare", r#"{"stream_id":"0123456789abcdef"}"#), ("status", r#"{"state":"starting"}"#)])`: `companion_prepare` returns the id, `companion_status` returns an object whose `state` is `"starting"`; a third call fails) and `a_companion_error_reaches_the_add_on_with_its_message` (answer `{"error":{"code":"low_storage","message":"not enough room"}}` → `Err` whose message contains `"not enough room"`).

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p rvah-addon-sdk`
Expected: does not compile (`Companion`, `trackers`, `CompanionPrepare`, `companion_call` unknown).

- [ ] **Step 3: Implement** the items under "Produces", and extend the matches and literals listed under Files (`Companion` beside `Veilid`; `trackers: vec![]` / `Vec::new()` in the literals).

- [ ] **Step 4: Run the tests**

Run: `cargo test -p rvah-addon-sdk && cargo test --workspace && cargo test --locked --manifest-path examples/addons/prowlarr/Cargo.toml && cargo test --locked --manifest-path examples/addons/real-debrid/Cargo.toml`
Expected: all pass; `guest_wire_types_match_the_host` still passes.

- [ ] **Step 5: Commit** (`sdk: a release may carry trackers, and a source may be a companion stream`).

### Task 2: The permission and the host function (add-on host)

**Files:**
- Modify: `crates/rvah-addon-host/src/manifest.rs` (`RawPermissions` 52, `PermissionsSection` 67, `Manifest::parse` 160, tests 285–300)
- Modify: `crates/rvah-addon-host/src/abi.rs` (`HostCall` and its match, tests from 120)
- Modify: `crates/rvah-addon-host/src/host_api.rs` (`BridgedHostApi`, tests from 128)
- Modify: `crates/rvah-addon-host/src/lib.rs` (re-exports)
- Modify: `crates/rvah-core/src/app.rs:61-89` (`ReportingHost` forwards the new method)
- Modify: `crates/rvah-testkit/src/fixtures.rs` (a `write_companion_fixture_package`, beside `write_web_fixture_package` at 98)

**Interfaces:**
- Consumes: `HostApi::companion_call` (Task 1).
- Produces:
  - `[permissions] companion = true` in a manifest; `PermissionsSection.companion: bool` (`#[serde(default, skip_serializing_if = "std::ops::Not::not")]`).
  - `pub trait Companion: Send + Sync { fn call(&self, method: &str, arg: &str) -> Result<String, CompanionError>; }` and `pub enum CompanionError { Missing, Failed(String) }` in `host_api.rs`, re-exported from the crate root.
  - `BridgedHostApi::with_companion(self, companion: std::sync::Arc<dyn Companion>) -> Self`.
  - `BridgedHostApi::companion_call`: in this order: no permission → `PermissionDenied`, message `"this add-on has no companion permission"`; a method other than `prepare` or `status` → `PermissionDenied`, message `"add-ons may only ask the companion to prepare a stream or for its status"`; no channel or `CompanionError::Missing` → `NotFound`, `"the companion app is not installed"`, user visible; `Failed(reason)` → `Internal` with that reason. The channel is not called in the first two cases.
  - `pub const ADDON_COMPANION_METHODS: [&str; 2] = ["prepare", "status"]`.
  - Wire: `{"fn":"companion_call","method":"prepare","arg":"{…}"}` → `{"Ok":{"value":"<json>"}}`.
  - Testkit: `pub fn write_companion_fixture_package(dir, id, caps) -> …` with the same shape as `write_web_fixture_package`, injecting `companion = true`.

- [ ] **Step 1: Write the failing tests**

`manifest.rs`: `companion_permission_defaults_false_and_parses_true` and `permission_hash_unchanged_without_companion` (copy the two `web` tests' shape: the hash of a manifest without the key equals the hash before this change, i.e. equals the hash of the same manifest text; with `companion = true` it differs).

`host_api.rs` (using the existing `bridge()` fixture, extended to take a manifest text and an optional channel; `Recording` is a test `Companion` that records `(method, arg)` and answers a fixed string):

```rust
#[test]
fn an_add_on_without_the_permission_cannot_reach_the_companion() {
    let seen = Recording::answering(r#"{"stream_id":"0123456789abcdef"}"#);
    let host = bridge_with(PLAIN_MANIFEST, Some(seen.clone()));
    let err = host.companion_call("prepare", "{}").unwrap_err();
    assert_eq!(err.code, AddonErrorCode::PermissionDenied);
    assert!(err.message.contains("companion permission"), "{}", err.message);
    assert!(seen.calls().is_empty());
}
#[test]
fn an_add_on_may_prepare_and_ask_for_status_and_nothing_else() {
    let seen = Recording::answering(r#"{"stream_id":"0123456789abcdef"}"#);
    let host = bridge_with(COMPANION_MANIFEST, Some(seen.clone()));
    assert_eq!(host.companion_call("prepare", r#"{"info_hash":"x"}"#).unwrap(), r#"{"stream_id":"0123456789abcdef"}"#);
    host.companion_call("status", "0123456789abcdef").unwrap();
    for method in ["stop", "list", "warm", "anything"] {
        let err = host.companion_call(method, "").unwrap_err();
        assert_eq!(err.code, AddonErrorCode::PermissionDenied, "{method}");
    }
    assert_eq!(seen.calls(), vec![("prepare".to_string(), r#"{"info_hash":"x"}"#.to_string()), ("status".to_string(), "0123456789abcdef".to_string())]);
}
#[test]
fn without_a_companion_the_call_says_so() {
    let host = bridge_with(COMPANION_MANIFEST, None);
    let err = host.companion_call("prepare", "{}").unwrap_err();
    assert_eq!(err.code, AddonErrorCode::NotFound);
    assert!(err.message.contains("not installed"));
    let host = bridge_with(COMPANION_MANIFEST, Some(Recording::missing()));
    assert_eq!(host.companion_call("status", "x").unwrap_err().code, AddonErrorCode::NotFound);
}
```

`abi.rs`: `a_companion_call_reaches_the_host` (a test `HostApi` that answers `companion_call` with `"{\"ok\":1}"`: `dispatch_host_call(&host, br#"{"fn":"companion_call","method":"status","arg":"0123456789abcdef"}"#)` is JSON `{"Ok":{"value":"{\"ok\":1}"}}`).

`rvah-core` (`app.rs` tests or `tests/flows.rs`): `the_reporting_host_forwards_companion_calls` — only if `ReportingHost` is reachable from a test; otherwise the forwarding is covered by Task 3's flow test, and this line says so in the commit.

- [ ] **Step 2: Run and watch them fail**

Run: `cargo test -p rvah-addon-host`
Expected: does not compile (`companion` unknown on `PermissionsSection`, `Companion`, `with_companion`).

- [ ] **Step 3: Implement** the items under "Produces"; `ReportingHost` forwards `companion_call` to the host it wraps.

- [ ] **Step 4: Run** `cargo test -p rvah-addon-host && cargo test -p rvah-addon-host --all-features && cargo test --workspace`
Expected: pass, including `abi_parity` with both sandboxes.

- [ ] **Step 5: Commit** (`host: add-ons with the companion permission can ask the companion to prepare a stream`).

### Task 3: A companion source passes the core only from an add-on that may return it

**Files:**
- Modify: `crates/rvah-player/src/validate.rs` (`SourcePolicy`, `SourceRejection` at 5, `validate_source_with` at 106)
- Modify: `crates/rvah-core/src/playback.rs` (`PlaybackCapabilities` at 23)
- Modify: `crates/rvah-core/src/app.rs` (`prepare_resolved` at 737)
- Test: `crates/rvah-core/tests/flows.rs` (beside the web tests at 1446), `crates/rvah-player/src/validate.rs` tests

**Interfaces:**
- Consumes: `Protocol::Companion`, `Protocol::companion_stream_id`, `PermissionsSection.companion`, `write_companion_fixture_package`.
- Produces:
  - `SourcePolicy.companion: bool`; `PlaybackCapabilities.companion: bool` (`media3()` false, `android_tv()` true, `for_backend` false); `supports(Protocol::Companion) == self.companion`.
  - `SourceRejection::CompanionNotDeclared(String)` (the add-on's id; its message: `"<id> did not declare the companion permission"`) and `SourceRejection::BadCompanionReference`.
  - `validate_source_with` for `Protocol::Companion`: checked **before** `check_network_url`; with `policy.companion` false → `UnsupportedProtocol("companion")`; the url must satisfy `companion_stream_id` → else `BadCompanionReference`; no headers at all (`ForbiddenHeader` with the first one), no DRM, `never_block` empty; subtitles as for any source.
  - `prepare_resolved`: a `Companion` source from an add-on whose installed manifest lacks the permission is skipped with `CompanionNotDeclared`, exactly as `Web` is with `WebNotDeclared`.

- [ ] **Step 1: Write the failing tests**

`validate.rs`: `a_companion_reference_is_accepted_only_where_the_host_has_a_companion` (policy on: `rvah+companion://stream/0123456789abcdef` passes; policy off: `UnsupportedProtocol`; a `content://` url, an `https://` url and a malformed id with `Protocol::Companion`: `BadCompanionReference`; with a `User-Agent` header: `ForbiddenHeader`) and `a_companion_url_under_another_protocol_is_still_refused` (the reference with `Protocol::Https` → `UnsupportedProtocol` or `LocalPathDenied` as `check_network_url` gives today; assert it is an `Err`).

`flows.rs`:

```rust
#[test]
fn a_companion_stream_plays_only_from_an_add_on_that_declared_it() {
    // With the permission: the reference comes out as the prepared source.
    let mut world = World::new();
    let debrid = add_companion_addon(&mut world, "tor", companion_source("0123456789abcdef"));
    let prepared = world.core.prepare_release(&debrid, &release("A film", &"a".repeat(40)), None, None, TITLE, PlaybackCapabilities::android_tv()).unwrap();
    assert_eq!(prepared.source.protocol, Protocol::Companion);
    assert_eq!(prepared.source.url, "rvah+companion://stream/0123456789abcdef");
    // Without it: rejected, and the message names the add-on and the permission.
    let mut world = World::new();
    let debrid = add_debrid_addon(&mut world, "plain", companion_source("0123456789abcdef"));
    let err = world.core.prepare_release(&debrid, &release("A film", &"a".repeat(40)), None, None, TITLE, PlaybackCapabilities::android_tv()).unwrap_err();
    assert!(matches!(err, CoreError::SourceRejected(SourceRejection::CompanionNotDeclared(ref id)) if id == &debrid), "{err:?}");
    // A host without a companion never plays one, permission or not.
    let mut world = World::new();
    let debrid = add_companion_addon(&mut world, "tor", companion_source("0123456789abcdef"));
    let err = world.core.prepare_release(&debrid, &release("A film", &"a".repeat(40)), None, None, TITLE, PlaybackCapabilities::media3()).unwrap_err();
    assert!(matches!(err, CoreError::SourceRejected(SourceRejection::UnsupportedProtocol(_))), "{err:?}");
}
```

(`add_companion_addon` mirrors `add_web_addon` at 1446 with `write_companion_fixture_package` and a `DebridProvider` answering `Playables(vec![source])`; `companion_source(id)` is a `PlayableSource` with that reference and `Protocol::Companion`; `TITLE` is the `(addon id, item id)` pair the neighbouring release tests use. Use the helpers' real names from `flows.rs`.)

- [ ] **Step 2: Run and watch them fail** — `cargo test -p rvah-player -p rvah-core`. Expected: do not compile (`companion` field, the two rejections).

- [ ] **Step 3: Implement** the items under "Produces".

- [ ] **Step 4: Run** `cargo test -p rvah-player -p rvah-core && cargo test --workspace`. Expected: pass.

- [ ] **Step 5: Commit** (`core: a companion stream is played only from an add-on that declared the permission`).

### Task 4: The Android boundary

**Files:**
- Modify: `crates/rvah-android/src/lib.rs` (callback interfaces at 57–70, `ReleaseRecord` 307–338, `NativeProtocol` 449, `NativePreparedPlayback` 495–542, `AndroidCore::open` 653, `load_wasmi_runtime` 1460–1498 and its two call sites 684 and 904, tests from 1500)
- Modify: `crates/rvah-android/tests/*_guest.rs` only where a signature they call changes

**Interfaces:**
- Consumes: `rvah_addon_host::{Companion, CompanionError}`, `BridgedHostApi::with_companion`, `Protocol::companion_stream_id`, `PlaybackCapabilities::android_tv().companion`.
- Produces (UniFFI, Kotlin package `uniffi.rvah_android`):
  - `#[derive(uniffi::Enum)] pub enum CompanionAnswer { Json { json: String }, Missing, Failed { reason: String } }`
  - `#[uniffi::export(callback_interface)] pub trait AndroidCompanion: Send + Sync { fn call(&self, method: String, arg: String) -> CompanionAnswer; }`
  - `AndroidCore::open(data_dir: String, secrets: Box<dyn AndroidSecretStore>, companion: Box<dyn AndroidCompanion>)`; every add-on runtime the core loads gets the channel (`with_companion`).
  - `AndroidCore::wants_companion(&self) -> bool`: some enabled, installed add-on declares the permission.
  - `NativeProtocol::Companion`; for such a playback `NativePreparedPlayback.url` is `content://com.rvah.tor.stream/stream/<id>` and a new field `companion_stream: Option<String>` holds `<id>` (`None` for every other protocol).
  - `pub const COMPANION_STREAM_URI_PREFIX: &str = "content://com.rvah.tor.stream/stream/";`
  - `ReleaseRecord.trackers: Vec<String>`, carried both ways.

- [ ] **Step 1: Write the failing tests** in `lib.rs` `mod tests`:
  - `a_companion_source_becomes_a_content_address` (a `PreparedPlayback` whose source is `rvah+companion://stream/0123456789abcdef` / `Protocol::Companion` converts to `protocol == NativeProtocol::Companion`, `url == "content://com.rvah.tor.stream/stream/0123456789abcdef"`, `companion_stream == Some("0123456789abcdef")`; the existing progressive conversion test gains `assert_eq!(native.companion_stream, None)`).
  - `the_companion_channel_maps_answers` (a test `AndroidCompanion` answering `Json`, `Missing`, `Failed` in turn through the bridge type: `Ok(json)`, `Err(CompanionError::Missing)`, `Err(CompanionError::Failed(reason))`).
  - `trackers_cross_the_boundary` (`ReleaseRecord` → `Release` → `ReleaseRecord` keeps two trackers).
  - In `mod tv_flow_tests` (or beside the wasm runtime tests, wherever a core is opened with fakes): `wants_companion_is_true_only_with_an_enabled_add_on_that_declares_it`.

- [ ] **Step 2: Run and watch them fail** — `cargo test -p rvah-android --lib`. Expected: do not compile.

- [ ] **Step 3: Implement** the items under "Produces". The bridge is a private `struct CompanionBridge(std::sync::Arc<dyn AndroidCompanion>)` implementing `rvah_addon_host::Companion`.

- [ ] **Step 4: Run** `cargo test -p rvah-android --lib && cargo test --workspace && cargo clippy --workspace -- -D warnings`. Expected: pass. Then `sh examples/addons/real-debrid/build.sh && cargo test --locked -p rvah-android --tests -- --ignored` if the guest tests' call sites were touched.

- [ ] **Step 5: Commit** (`android: the core reaches the companion through the app, and hands a companion stream to the player`).

### Task 5: The companion keeps Tor up on request

**Files:**
- Modify: `rvah-tor/android/app/src/main/java/com/rvah/tor/StreamProvider.kt` (`call` at 22)
- Modify: `rvah-tor/android/app/src/main/java/com/rvah/tor/TorService.kt` (the idle rule)
- Create: `rvah-tor/android/app/src/main/java/com/rvah/tor/Warm.kt`
- Test: `rvah-tor/android/app/src/test/java/com/rvah/tor/WarmTest.kt`
- Modify: `rvah-tor/android/README.md`, `docs/superpowers/specs/2026-11-23-companion-tor-streaming-design.md` (the provider's method list)

**Interfaces:**
- Produces: control method `"warm"` (`arg` ignored): starts the service and Tor if they are not running, holds them for ten minutes from the call whether or not a stream is active, and answers the Tor status JSON (`{"ready":bool,"progress":n}`, what `torStatusJson` gives). `object Warm { const val HOLD_MS = 600_000L; fun hold(nowMs: Long); fun held(nowMs: Long): Boolean }` (pure, clock passed in). The service's idle clock does not run while `Warm.held(now)`.

- [ ] **Step 1: Write the failing test** `WarmTest`: `held` is false before any `hold`; true from `hold(1_000)` until `1_000 + HOLD_MS - 1`; false at `1_000 + HOLD_MS`; a second `hold` extends it; an earlier `hold` never shortens it.
- [ ] **Step 2: Run** (in `rvah-tor/android`) `./gradlew --offline :app:testDebugUnitTest --tests '*WarmTest*'`. Expected: fails to compile (`Warm` unknown).
- [ ] **Step 3: Implement** `Warm`, the `"warm"` arm in `StreamProvider.call` (`service(); Warm.hold(SystemClock.elapsedRealtime()); core.torStatusJson()`), and in `TorService` treat `Warm.held(now)` like an active stream for the idle rule only (no wake or Wi-Fi lock is taken for it).
- [ ] **Step 4: Run** `./gradlew --offline :app:testDebugUnitTest :app:assembleDebug`. Expected: pass and an APK.
- [ ] **Step 5: Commit** (`rvah-tor app: a host can ask for Tor to be kept running`).

### Task 6: The TV app waits for, plays and stops a companion stream

**Files:**
- Create: `android/app/src/main/java/com/rvah/tv/Companion.kt` (`CompanionClient`, `CompanionStatus`, `awaitCompanionStream`, `companionProgress`)
- Modify: `android/app/src/main/AndroidManifest.xml` (the permission and a `<queries>` entry)
- Modify: `android/app/src/main/java/com/rvah/tv/MainActivity.kt:26` (pass the client to `AndroidCore.open`; keep Tor warm while resumed)
- Modify: `android/app/src/main/java/com/rvah/tv/PlaybackMedia.kt` (`toSpec`, MIME from the file name)
- Modify: `android/app/src/main/java/com/rvah/tv/Sources.kt` (`prepareFirstPlayable` 179–228)
- Modify: `android/app/src/main/java/com/rvah/tv/RvahPlayerOwner.kt` (`play` 133, `stop` 233, ended 263, error 296, `release` 394)
- Modify: `android/app/src/main/java/com/rvah/tv/RvahTvApp.kt` (`PlayerScreen` 759–932: the waiting line while the player buffers a companion stream for the first time)
- Test: `android/app/src/test/java/com/rvah/tv/CompanionTest.kt`, and additions to `ReleaseChoiceTest.kt`, `PlaybackMediaTest.kt`

**Interfaces:**
- Consumes: `AndroidCompanion`, `CompanionAnswer`, `NativeProtocol.COMPANION`, `NativePreparedPlayback.companionStream`, `AndroidCore.wantsCompanion()`, the companion's control methods and `StreamStatus` fields (`state`, `stage`, `tor_progress`, `peers_found`, `buffered_s`, `needed_s`, `file_name`, `file_bytes`, `dead_reason`).
- Produces:
  - `interface CompanionChannel { fun call(method: String, arg: String): CompanionAnswer }`; `class CompanionClient(context: Context) : CompanionChannel, AndroidCompanion` (one `ContentResolver.call` on `content://com.rvah.tor.stream`; `SecurityException`, `IllegalArgumentException` (unknown authority) or a null bundle → `CompanionAnswer.Missing`; any other failure → `Failed`).
  - `data class CompanionStatus(val state: String, val stage: String?, val torProgress: Int, val peersFound: Int, val bufferedS: Double, val neededS: Double, val fileName: String?, val fileBytes: Long?, val deadReason: String?)` with `companion object { fun parse(json: String): CompanionStatus? }` (null for an `{"error":…}` answer or unparsable text).
  - `fun companionProgress(status: CompanionStatus): String` — exactly: stage `tor` → `"Starting Tor… <n> %"`; `peers` → `"Finding peers · <n> found"`; `metadata` → `"Reading the file list…"`; `buffering`, or state `ready` → `"Buffering <b> s of <n> s"` (whole seconds, rounded down); otherwise `"Starting through Tor…"`.
  - `class CompanionFailed(val reason: String) : Exception(reason)` and `fun awaitCompanionStream(channel: CompanionChannel, streamId: String, progress: (String) -> Unit, wanted: () -> Boolean, pacing: Pacing = RealPacing, limitMs: Long = 60_000, everyMs: Long = 250): CompanionStatus` — polls `status`; returns the first status whose `fileBytes` is not null; throws `CompanionFailed` with a sentence for `dead` (`no_peers` → `"No peers for this release"`, `no_metadata` → `"The release's file list could not be fetched"`, `no_video` → `"This release has no video file"`, anything else → `"The stream stopped"`), for an unknown stream, for the limit (`"This release did not start within a minute"`) and for a missing companion (`"The RVAH Tor app is not installed"`); in every failing case and when `wanted()` turns false it calls `stop` for the stream first.
  - `prepareFirstPlayable`: a prepared playback with `companionStream != null` is awaited with `awaitCompanionStream`; `CompanionFailed` marks the release failed with its reason (not refused) and the next candidate is tried, exactly as `AndroidCoreException.Unavailable` is today; the core's playback session of the failed attempt is stopped (`core.stopPlayback(sessionId)`).
  - `NativePreparedPlayback.toSpec(fileName: String? = null)`: `COMPANION` → `StreamProtocol.Progressive`; the MIME type comes from `fileName`'s extension by the rule `playbackMimeType` already uses for a url.
  - `RvahPlayerOwner`: remembers the companion stream of what it plays; `stop()`, a new `play()`, `STATE_ENDED`, `onPlayerError` and `release()` each call `stop` for it once (on IO), and forget it.
  - `MainActivity`: while resumed and `core.wantsCompanion()`, calls `warm` at once and every five minutes.
  - Manifest: `<uses-permission android:name="com.rvah.tor.permission.STREAM" />` and `<queries><package android:name="com.rvah.tor" /></queries>`.

- [ ] **Step 1: Write the failing tests** (`CompanionTest.kt`, plain JVM, a scripted `CompanionChannel` and the test `Pacing` that `ReleaseChoiceTest` uses):
  - `progress_lines_follow_the_stage` (one status per stage → the five strings above, e.g. `tor` at 40 → `"Starting Tor… 40 %"`, buffering 6.9 of 10 → `"Buffering 6 s of 10 s"`).
  - `the_stream_is_handed_over_as_soon_as_its_file_is_known` (statuses: `tor`, `peers`, `metadata`, then `buffering` with `file_bytes`: returns that status after four `status` calls, `progress` saw four lines, no `stop` was sent, and the pacing waited 250 ms three times).
  - `a_dead_stream_is_stopped_and_fails_with_its_reason` (state `dead`, `dead_reason` `no_peers` → `CompanionFailed("No peers for this release")`, and the channel saw `stop` with the id).
  - `a_stream_without_a_file_after_a_minute_is_stopped` (always `peers`: with the test pacing's clock, fails after 60 000 ms with the limit sentence; `stop` sent).
  - `leaving_stops_the_stream` (`wanted` false on the third poll → `stop` sent, and the function throws `CancellationException`).
  - `a_missing_companion_says_so` (channel answers `Missing` → `CompanionFailed("The RVAH Tor app is not installed")`; no `stop` needed).
  - In `ReleaseChoiceTest.kt`: `a_companion_release_that_dies_gives_way_to_the_next` (first release prepares to a companion stream whose status is `dead`; the second prepares to an https source: the result is the second, the first is marked failed with `"No peers for this release"`, the first session was stopped, and `refused` is unchanged).
  - In `PlaybackMediaTest.kt`: `a_companion_stream_is_progressive_and_typed_by_its_file_name` (`.mkv` → the Matroska MIME the app uses today for an `.mkv` url, `.mp4` → MP4, none → MP4).
- [ ] **Step 2: Run** (in `android/`, after `sh android/build-rust.sh`) `./gradlew :app:testDebugUnitTest --tests '*CompanionTest*' --tests '*ReleaseChoiceTest*' --tests '*PlaybackMediaTest*'`. Expected: fails to compile.
- [ ] **Step 3: Implement** the items under "Produces". In `PlayerScreen`, when the prepared playback is a companion stream, keep showing `companionProgress` of a status read every 250 ms on IO until the player's first rendered frame, then stop reading it.
- [ ] **Step 4: Run** `./gradlew :app:testDebugUnitTest :app:assembleDebug`. Expected: pass and an APK for both ABIs.
- [ ] **Step 5: Commit** (`tv: a companion stream is waited for, opened when its file is known, and stopped when playback ends`).

### Task 7: Prepare before Play (a setting, off)

**Files:**
- Modify: `android/app/src/main/java/com/rvah/tv/Sources.kt` (`SourcesState`, `SourcesScreen` 231–288)
- Modify: wherever the app's settings are kept and shown (find the existing boolean settings; follow their storage and their row in the settings screen)
- Test: `android/app/src/test/java/com/rvah/tv/PrepareAheadTest.kt`

**Interfaces:**
- Consumes: `prepareFirstPlayable`, `awaitCompanionStream`, `RvahPlayerOwner.play`, `core.stopPlayback`.
- Produces:
  - A setting "Prepare the first source before Play" (off by default), shown only while `core.wantsCompanion()`.
  - `class PreparedAhead(val release: ReleaseRecord, val playback: NativePreparedPlayback, val status: CompanionStatus)` and in `SourcesState`: `fun prepareAhead(...)` started when the list is shown, the setting is on, the debrid add-on in use declared the companion permission (a new `AndroidCore.addon_declares_companion(id) -> bool`, added in this task with its Rust test), and the first candidate is not tried or refused; `fun takeAhead(release): PreparedAhead?` hands it to the player when exactly that release is played; `fun dropAhead()` stops the companion stream and the core session when another release is played, the list is left, or the title changes. At most one stream is prepared ahead per list.

- [ ] **Step 1: Write the failing tests** (`PrepareAheadTest.kt`, fakes as in Task 6): `off_by_default_nothing_is_prepared`; `on_the_first_release_is_prepared_once_and_taken_when_played` (one `prepareRelease` call; `takeAhead` returns it; no `stop`); `another_release_played_stops_the_prepared_one` (`stop` for the stream and `stopPlayback` for its session, once each); `leaving_the_list_stops_it`; `a_release_already_tried_or_refused_is_not_prepared`.
- [ ] **Step 2: Run** the three tests; expected: fail to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p rvah-android --lib` (for the new core method) and `./gradlew :app:testDebugUnitTest :app:assembleDebug`. Expected: pass.
- [ ] **Step 5: Commit** (`tv: the first source can be prepared before Play is pressed`).

### Task 8: Documents and the whole-tree check

**Files:**
- Modify: the add-on author documentation that lists manifest permissions and host functions (find it under `docs/`; the `web` permission's entry is the model), `CHANGELOG`/release notes if the repository keeps them, `docs/superpowers/specs/2026-11-23-companion-tor-streaming-design.md` (what was built and how it differs: no custom data source was needed, since the provider's descriptor is seekable; the reference's form; `warm`)

- [ ] **Step 1:** Document `companion = true`, `companion_call` with its two methods, the reference form, `Release.trackers`, and what the install preview shows for the permission (add the line "• start streams through the RVAH Tor app" to the consent panel beside the `web` line in `RvahTvApp.kt:1297-1322`, with `InstallPreview.companion` from `rvah-android`; write its Rust test `install_preview_shows_the_companion_permission` first).
- [ ] **Step 2: Run everything:** `cargo fmt --all -- --check && cargo clippy --workspace -- -D warnings && cargo test --workspace && cargo test --workspace --all-features`; each example add-on's tests; `sh android/build-rust.sh` and `./gradlew :app:testDebugUnitTest :app:assembleDebug` in `android/`; in `rvah-tor/`: the companion's suites and `./gradlew :app:testDebugUnitTest :app:assembleDebug`.
  Expected: all pass.
- [ ] **Step 3: Commit** (`docs: the companion permission, host call and source for add-on authors`).
