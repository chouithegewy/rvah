# Vendored crates

Crates from crates.io are vendored here so that they can be patched: the
torrent engine, two crates of arti (the Tor client), and two RustCrypto crates
that arti's relay crypto uses. The workspace points at
them through `[patch.crates-io]` in `../Cargo.toml`.

| Crate | Version | Licence | crates.io checksum (sha256 of the `.crate` file) |
|---|---|---|---|
| `librqbit` | 9.1.0 | Apache-2.0 | `4e35a06e481e854f69141928d067406397b3ad7a47bfdc095bc31325f44f5d13` |
| `librqbit-tracker-comms` | 9.1.0 | Apache-2.0 | `3753f7f7a0dd00cf9fb088d2ba203c7e4df93028f922b5da5ac42e14cdf9b2e7` |
| `tor-proto` | 0.47.0 | MIT OR Apache-2.0 | `fceb9d4017849440584e541054b6a26517655a3ae48942b6e67476c5376262c3` |
| `tor-rtcompat` | 0.47.0 | MIT OR Apache-2.0 | `99036f7a4fa9735e0beac7f241592da1a072c94a018e4fa702001700f5922291` |
| `aes` | 0.9.4 | MIT OR Apache-2.0 | `fc0fc36d7440d015b45468ba08a21e80e056ebbd014c611c6298bb7503e04bd1` |
| `polyval` | 0.7.3 | MIT OR Apache-2.0 | `f0fa31d631f2b2cb2a544d0aa321ce847a94764d701ca2becc411138b93d49cd` |

Upstream: <https://github.com/ikatson/rqbit>. The other `librqbit-*` crates
(core, bencode, dht, peer-protocol and so on) are still taken from crates.io.
The Apache-2.0 licence text is in upstream's repository; the published crates
do not include a copy.

arti: <https://gitlab.torproject.org/tpo/core/arti>. Only `tor-proto` (the
circuit and channel reactors) and `tor-rtcompat` (the runtime's clocks) are
vendored; every other arti crate is still taken from crates.io, and must stay
at the same version (0.47) as these two. The licence texts are in arti's
repository; the published crates do not include them.

RustCrypto: <https://github.com/RustCrypto/block-ciphers> (`aes`) and
<https://github.com/RustCrypto/universal-hashes> (`polyval`). arti's CGO relay
crypto uses both directly, and `tor-llcrypto` uses `aes`, so a patch to them
reaches every onion layer. Both published crates include their licence texts.

Like librqbit, they are workspace members, so their tests run with `-p`:

```sh
cargo test -p tor-proto --lib
cargo test -p tor-proto --lib --features conflux,circ-padding,hs-common
cargo test -p tor-rtcompat --lib
cargo test -p aes
cargo test -p polyval
```

(`conflux` without `hs-common` does not compile in arti 0.47.0: a closure's
error type is inferred only from an `hs-common` arm.) Their test-only and
optional dependencies are in the lock file because they are members; nothing
here builds them otherwise.

## Pristine at the first commit

The commit titled `rvah-tor: workspace and pristine vendored librqbit 9.1.0`
holds both librqbit crates exactly as published, and the commit titled
`rvah-tor: pristine vendored tor-proto and tor-rtcompat 0.47.0` holds the two
arti crates so, apart from the files listed below. Every later change to a
vendored crate is its own commit, whose subject starts with `engine:` for
librqbit, `arti:` for arti and `crypto:` for the RustCrypto crates (pristine
in the commit titled `rvah-tor: pristine vendored aes 0.9.4 and polyval
0.7.3`), so each fork is a reviewable patch series:

```sh
git log --oneline -- rvah-tor/vendor
git diff <pristine commit> HEAD -- rvah-tor/vendor
```

## Left out of the copies

- `librqbit/webui/`: the web UI sources and `node_modules` (about 260 MB).
  They are only used when the `webui` feature is on, which this project never
  enables. `build.rs` is unchanged: it does nothing without that feature.
- `.cargo-ok` (every crate): a marker cargo writes when it unpacks a crate; it
  is not part of the published crate.

Everything else in the published crates is kept as is, including the
normalized `Cargo.toml` (later patched for the fork), `Cargo.toml.orig`,
`.cargo_vcs_info.json` and the crates' own `Cargo.lock` (cargo ignores that
lock file inside a dependency).
