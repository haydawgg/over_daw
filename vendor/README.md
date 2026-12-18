# Vendored crates

Copies of crates.io releases that OverDAW patches, wired in through
`[patch.crates-io]` in the workspace `Cargo.toml`. Each folder is the
published crate plus the changes its `OVERDAW.md` lists; every change is
marked `OverDAW:` in the source. On Windows and macOS they behave exactly as
upstream.

To update: copy the new release from `~/.cargo/registry/src/*/`, re-apply
the listed changes, and bump the `=` versions in `crates/daw-engine/Cargo.toml`.
Drop a folder (and its patch entry) once upstream ships the change.
