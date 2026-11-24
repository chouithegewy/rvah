# Vendored crates

Two crates from crates.io are vendored here so that the torrent engine can be
patched. The workspace points at them through `[patch.crates-io]` in
`../Cargo.toml`.

| Crate | Version | Licence | crates.io checksum (sha256 of the `.crate` file) |
|---|---|---|---|
| `librqbit` | 9.1.0 | Apache-2.0 | `4e35a06e481e854f69141928d067406397b3ad7a47bfdc095bc31325f44f5d13` |
| `librqbit-tracker-comms` | 9.1.0 | Apache-2.0 | `3753f7f7a0dd00cf9fb088d2ba203c7e4df93028f922b5da5ac42e14cdf9b2e7` |

Upstream: <https://github.com/ikatson/rqbit>. The other `librqbit-*` crates
(core, bencode, dht, peer-protocol and so on) are still taken from crates.io.
The Apache-2.0 licence text is in upstream's repository; the published crates
do not include a copy.

## Pristine at the first commit

The commit titled `rvah-tor: workspace and pristine vendored librqbit 9.1.0`
holds both crates exactly as published, apart from the files listed below.
Every later change to a vendored crate is its own commit whose subject starts
with `engine:`, so the fork is a reviewable patch series:

```sh
git log --oneline -- rvah-tor/vendor
git diff <pristine commit> HEAD -- rvah-tor/vendor
```

## Left out of the copies

- `librqbit/webui/`: the web UI sources and `node_modules` (about 260 MB).
  They are only used when the `webui` feature is on, which this project never
  enables. `build.rs` is unchanged: it does nothing without that feature.
- `.cargo-ok` (both crates): a marker cargo writes when it unpacks a crate; it
  is not part of the published crate.

Everything else in the published crates is kept as is, including the
normalized `Cargo.toml` (later patched for the fork), `Cargo.toml.orig`,
`.cargo_vcs_info.json` and the crates' own `Cargo.lock` (cargo ignores that
lock file inside a dependency).
