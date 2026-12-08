# RVAH Add-on Developer Guide

RVAH add-ons are signed packages that implement a narrow, typed provider
interface. The host mediates everything else: network, storage, secrets,
settings, and playback.

## The provider model

An add-on implements up to seven operations (`rvah-addon-sdk::AddonProvider`):

| Operation | Capability required | Purpose |
|---|---|---|
| `list(path, cursor)` | `catalog` | Directory-style browsing; returns a `Page` of items |
| `search(query, filters, cursor)` | `search` | Normalized search results |
| `resolve(item_id, source_id)` | `resolve` | Turn an item into playable sources (or `AuthRequired`/`Unavailable`) |
| `account_status()` | `account_status` | Signed-in state for the UI |
| `auth_begin()` | `auth` | Start a device-code sign-in: user code, verification URL, poll interval |
| `auth_poll(device_code)` | `auth` | `Pending`, `Denied`, or `Authorized(credentials)` |
| `auth_refresh()` | `auth` | Trade stored refresh material for fresh credentials |

Pages contain `DirectoryItem`s (navigation) and `MediaItem`s (playable).
Pagination is cursor-based: return `cursor_next` until the last page.

`resolve_release(release, season, episode)` plays a release another add-on
found (capability `debrid`). The operation also carries `runtime_secs`, the
title's running time, when the host knows it: a release's size means
little without it. A wasm add-on reads it from `Op::ResolveRelease`; a
native provider overrides `resolve_release_timed`. It is left out when not
known, and add-ons built before it existed are unaffected.

`Unavailable` carries a `reason` written for the user. Answer
`ResolveResult::unavailable(reason)` when the item may play later (a
release not cached yet), and `ResolveResult::refused(reason)` when the
service will not serve it at all (Real-Debrid's error code 35,
`infringing_file`, for a blocked release). For `resolve_release`, hosts
remember refused releases for 30 days, list them last, and skip them when
moving on to another release; the TV tries up to 41 releases per choice,
one try a second at most. A release that was prepared, played and then
did not start is walked past as well, and does not count toward the 41.

When the service says it is asked too often (HTTP 429), fail with
`AddonErrorCode::Quota`. That is not the add-on's fault: it never counts
toward quarantine, and the TV waits and asks again for the same release.

Host services come through the `HostApi` context handed to every call:
`http_fetch` (allowlisted domains only), `setting_get`, `secret_get`
(declared secrets only), `storage_get/set/delete` (quota'd), `log`
(redacted), and `companion_call` for add-ons that declared `companion`
(below). There is no other I/O: no sockets, no filesystem, no processes.

## Signing in (`auth`)

Device-code sign-in is host-managed (UC-04). The host calls `auth_begin`,
shows the user code and verification URL (which must be `https`), and calls
`auth_poll` no faster than the interval you return, until the code expires.
When `auth_poll` returns `Authorized(credentials)`, the host writes each
entry to the vault under its name. Every name must be declared in
`permissions.secrets`, or the whole result is refused. Credentials never
reach the UI. Read them later with `secret_get`.

Refresh is central too. When any operation fails with `AddonErrorCode::Auth`
and your add-on declares `auth`, the host calls `auth_refresh` once, stores
the returned credentials the same way, and retries the operation once. So
map an expired token to an `Auth` error and keep whatever `auth_refresh`
needs (a refresh token, a per-user client) in a declared secret. The
Real-Debrid example stores its access token as `api_token` and its refresh
material as `oauth_client`.

## The manifest (`manifest.toml`)

```toml
[addon]
id = "com.example.myaddon"          # reverse-DNS, lowercase
name = "My Add-on"
version = "1.0.0"                    # semver
sdk = ">=0.1, <0.2"                  # host SDK range
entry = "module.wasm"                # runtime module
capabilities = ["catalog", "search", "resolve"]

[permissions]
network = ["api.example.com", "*.cdn.example.com"]  # bare domains only
storage = "10MiB"
secrets = ["api_token"]

[settings.region]
type = "string"
default = "us"
enum = ["us", "eu", "jp"]
```

Rules enforced at install: valid reverse-DNS id, semver version, SDK range
compatible with the host, bare-domain network entries (no schemes/paths;
`*.` wildcards match subdomains only), and explicit user approval of the
permission block. Updates that change the permission set require
re-approval.

Two more permissions are off unless declared, and the install screen names
each: `web = true` (the add-on may have a page opened full screen in the web
player) and `companion = true` (it may have the companion app start
streams; next section). An add-on that declares neither keeps the
permission set it had before these existed.

## Streaming through the companion app (`companion`)

RVAH Tor (`rvah-tor/` in this repository) is a companion app that streams a
torrent to the player through Tor. A `debrid` add-on can have it play a
release where another would ask a debrid service; an add-on can also
answer a plain `resolve` with such a stream. The add-on hands over an info
hash and gets a stream id back. It never gets an address: not the
companion's, not a peer's, not a tracker's beyond the ones it sends.

```toml
[permissions]
companion = true
```

At install the person reads "start streams through the RVAH Tor app".

The host function is `companion_call(method, arg)`, which passes text to
the companion and returns its JSON answer. An add-on may use two methods:

| Method | `arg` | Answer |
|---|---|---|
| `prepare` | JSON: `info_hash` (40 hex digits), `name`, `season`, `episode`, `runtime_s`, `trackers`; every key written, the unknown ones `null` | `{"stream_id": "<16 hex digits>"}`, or `{"error": {"code", "message"}}` |
| `status` | the stream id | the stream's status: `state` is `starting`, `ready` or `dead`, with `stage`, `peers_found`, `buffered_s`, `needed_s`, `file_name`, `file_bytes`, `dead_reason` |

Any other method is refused. Without the permission the call fails with
`PermissionDenied`, and on a host without the companion app (the desktop
app, or a TV where it is not installed) with `NotFound`.

`prepare` answers as soon as Tor has begun to connect, long before a peer
is found; when Tor was not running that can take five seconds. Its error
codes:

| `code` | Meaning |
|---|---|
| `bad_request` | what was asked cannot be prepared: the info hash is not 40 hex digits |
| `tor_down` | Tor has not begun to connect |
| `low_storage` | too little free storage for a cache |
| `busy` | another stream is still running, or the cache is being cleared |
| `stopped` | the companion is shutting down |

**When the companion will not take the stream, answer `Unavailable`** with
its message, or with the host's when the call itself failed. Do not fail
the call: an error counts toward quarantine, and none of this is the
add-on's fault. The host carried the call and knows which it was. For
every case but `bad_request` it ends the tries there and shows the
companion's reason once, since no other release would do better; for
`bad_request` the add-on's answer stands and the next release is tried.

In a wasm add-on, `rvah_addon_sdk::guest::companion_prepare` writes the
request and reads the id, and `guest::companion_status` reads a status:

```rust
let request = CompanionPrepare {
    info_hash: release.info_hash.clone(),
    name: release.name.clone(),
    season,
    episode,
    // From the operation; the companion sizes the stream by it.
    runtime_s: runtime_secs,
    trackers: release.trackers.clone(),
};
let stream = match guest::companion_prepare(host, &request) {
    Ok(stream) => stream,
    // Missing, or it will not take the stream: not this add-on's failure.
    Err(e) => return Ok(ResolveResult::unavailable(e.message)),
};
let url = Protocol::companion_reference(&stream).ok_or_else(|| /* malformed */)?;
// A source with `protocol: Protocol::Companion` and that url.
```

Answer `resolve_release` with that source and nothing else to wait for:

- **Do not wait for the stream.** `prepare` returns before Tor has found a
  peer. The host reads the status itself, shows the person how far the
  start is, opens the stream as soon as its file is known, and tells the
  companion to stop it when playback is left. A stream that dies, or shows
  no picture within a minute of its try, is a failed release: the host
  tries the next one, and does not remember this one as refused. A stream
  the companion gives up during the film (it stops what nobody has read
  for ten minutes) is prepared again by the host, which asks the add-on
  once more for the release that was playing and goes on from where the
  film was.
- **The info hash must be 40 hex digits.** A `Release` may carry the
  32-character base32 form; the companion takes only hex.
- **The reference is exactly** `rvah+companion://stream/<id>`, the id being
  the 16 lowercase hex digits `prepare` returned. Anything else is
  rejected, and so is a companion source from an add-on that did not
  declare the permission. The host turns the reference into the address
  the player reads; the add-on does not see it.
- **`resolve_release` may be called twice for one release.** With the
  setting "Prepare the first source before Play" on, the TV asks for the
  first release of a list as soon as it is shown, and again when it is
  played. `prepare` answers both with the same stream while it runs, so an
  add-on that only passes the release on needs nothing for this. The
  release asked for early may never be played; the host stops its stream.
- **Trackers.** `Release` has an optional `trackers` list, which a
  `sources` add-on fills when the site names them, and which belongs in
  the `prepare` request. An empty list is left out on the wire, so
  releases from older add-ons read as before.
- **One stream at a time.** The companion refuses `prepare` for a second
  hash while a stream runs (`busy`). Before the host asks an add-on with
  the permission for something to play, it stops whatever else runs at the
  companion; a stream an add-on began and did not answer with is stopped
  the same way.

## Build, sign, package

```sh
rvah validate myaddon/manifest.toml
rvah keygen -o keys
rvah package myaddon -o myaddon.rvah --key keys/signing.key
```

A `.rvah` package is a tar.gz of your add-on directory with a detached
ed25519 signature (`myaddon.rvah.sig`) over its sha256.

## Test against the simulator

```sh
rvah install myaddon.rvah --pubkey keys/verify.pub --data-dir ./dev --approve
rvah browse com.example.myaddon --data-dir ./dev
rvah resolve com.example.myaddon <item-id> --data-dir ./dev
rvah play com.example.myaddon <item-id> --data-dir ./dev
rvah diagnostics --data-dir ./dev
```

The simulator runs your manifest against the host's fixture provider so you
can exercise install, permissions, browsing surfaces, and playback plumbing
end-to-end.

## Run for real in the desktop app

`rvah-app` executes installed **wasm** add-ons in the Wasmtime sandbox
(ABI v0.1: `rvah_alloc`/`rvah_invoke` exports, JSON-serialized ops; the
`env.rvah_host_call` import dispatches the full `HostApi` — `http_fetch`,
`setting_get`, `secret_get`, `storage_*`, `log`, `companion_call`). The bridge enforces the
manifest's allowlist (with DNS pinning), storage quota, declared secrets,
and capability gating; memory, fuel, and wall-clock limits contain the
guest. Each call gets 50 M fuel (`DEFAULT_FUEL`), and a `sources` call
250 M (`SOURCES_FUEL`), since it reads several sites' answers: reading an
HTTP body costs about 250 fuel per byte, crossing and parsing together.
Packages whose `entry` is not a `.wasm` module fall back to the
fixture provider (dev simulator behavior).

Write the add-on as a Rust `cdylib` for `wasm32-unknown-unknown` —
`examples/addons/real-debrid` is a complete, tested reference (catalog +
resolve + account_status against a real HTTP API, with a secret). Typical
loop:

```sh
./examples/addons/real-debrid/build.sh          # dist/ = manifest + module.wasm
rvah package dist -o addon.rvah --key keys/signing.key
rvah install addon.rvah --pubkey keys/verify.pub --data-dir DIR --approve
printf '%s' "$TOKEN" | rvah secret-set <addon-id> <secret-name> --data-dir DIR
rvah-app   # same --data-dir (or XDG default)
```

## Publish to a repository

```sh
rvah repo-index ./packages -o index.json --key keys/signing.key --base-url https://repo.example.com
# serve index.json, index.json.sig, and the .rvah files at the base URL
```

Users then check and install updates:

```sh
rvah repo-check   --index https://repo.example.com/index.json --pubkey repo.pub --data-dir DIR
rvah repo-install com.example.myaddon --index … --pubkey repo.pub --data-dir DIR --approve
```

Channels: entries default to `stable`; pass `--channel <id>=<channel>` at
index time and `--channel <channel>` at check/install time for beta tracks.

## Telemetry

RVAH collects none. The only data that leaves a user's machine is the
diagnostics bundle they explicitly export, and it passes through secret
redaction first. Add-ons must not attempt their own analytics collection;
repository policy treats hidden data collection as grounds for removal.

## Error handling contract

Return structured `AddonError`s with an appropriate code (`Network`, `Auth`,
`NotFound`, `Quota`, `Timeout`, `Internal`, `Malformed`,
`PermissionDenied`). The host maps codes to user-facing error classes;
`retryable` errors get retry affordances in the UI. Panics and hangs are
contained (timeouts, quarantine after 3 consecutive failures) but count
against your add-on — fail fast with an error instead.
