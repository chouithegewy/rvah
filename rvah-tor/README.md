# rvah-tor

The core of the RVAH Tor companion app for Android TV. It takes a torrent
info hash, fetches one video file through Tor into a capped cache, and lets a
player read it while it arrives. Nothing is stored beyond the cache, and
nothing is uploaded.

This folder is its own Cargo workspace. It is not a member of the repository
root workspace, and the root `Cargo.toml` does not mention it.

| Folder | Package | What |
|---|---|---|
| `core/` | `rvah-tor` | The engine glue: a torrent client plus `arti-client`, with every connection going through Tor |
| `cli/` | `rvah-tor-cli` | Command line front end, for testing on a desktop |
| `ffi/` | `rvah-tor-ffi` | Foreign-function layer for the Android app (`cdylib`) |
| `vendor/` | | Vendored, patched `librqbit` and `librqbit-tracker-comms`; see `vendor/UPSTREAM.md` |

## Fail closed

Nothing may leave the device except through Tor. These are requirements; the
code does not meet them all yet.

Status: none are implemented so far.

- The engine must have no way to open a socket except through the Tor
  connector. UDP must not be used at all, and there must be no listening
  socket.
- If Tor is not ready, nothing else may be attempted: a request must fail, not
  fall back to a direct connection.
- No code path may connect directly "just for this case". Tests that run a
  download with only the Tor client reachable, and that capture the interface
  for any other packet, are part of the project.

## Build

Rust 1.92 or newer is needed (edition 2024). Run these inside this folder.
Keep the build output out of the repository by pointing `CARGO_TARGET_DIR`
somewhere else if you like; `target/` is ignored either way.

```sh
cargo test
cargo clippy --workspace --exclude librqbit --exclude librqbit-tracker-comms --all-targets -- -D warnings
cargo fmt --check -p rvah-tor -p rvah-tor-cli -p rvah-tor-ffi
```

The vendored crates are excluded from clippy and rustfmt: they are kept as
close to upstream as possible.

Android needs `cargo-ndk`, the Rust targets `armv7-linux-androideabi` and
`aarch64-linux-android`, and an NDK (set `ANDROID_NDK_HOME`):

```sh
cargo ndk -t armeabi-v7a -t arm64-v8a build -p rvah-tor
```

The build of `aws-lc-sys` (a crypto dependency) needs `cmake` on the host
besides the NDK's C compiler.
