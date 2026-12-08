#!/bin/sh
set -eu
android_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$android_dir/.."
# Install targets/tooling explicitly beforehand; builds must fail on missing prerequisites.
: "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to the installed Android NDK}"
host_rustflags=${HOST_RUSTFLAGS-${RUSTFLAGS-}}
export RUSTFLAGS="${ANDROID_RUSTFLAGS:-}"
cargo ndk --platform 30 -t armeabi-v7a -t arm64-v8a -o "$android_dir/app/src/main/jniLibs" build --release -p rvah-tor-ffi --lib
# Host library and bindgen share exactly the same API metadata as both Android libraries.
RUSTFLAGS="$host_rustflags" cargo build -p rvah-tor-ffi --lib --bin uniffi-bindgen
target_dir=${CARGO_TARGET_DIR:-target}
"$target_dir/debug/uniffi-bindgen" generate --library "$target_dir/debug/librvah_tor_ffi.so" --language kotlin --out-dir "$android_dir/app/src/main/generated"
