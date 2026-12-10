# OverDAW architecture remediation — review brief

Reviewing: branch `arch-remediation` against `main` (base `e1d3a36`).
Scope: 27 commits, 61 files, +7,420/−2,037 lines. Attached separately:
the compact diff (docs and golden fingerprints excluded) and, optionally,
`audit/ARCHITECTURE_IMPLEMENTATION_PLAN.md` / `IMPLEMENTATION_STATUS.md`.

## What this work does

Phase 0–6.1 of `audit/ARCHITECTURE_IMPLEMENTATION_PLAN.md`:

- Dirty-gated CLAP state snapshots; pad edits without plug-in restart.
- Splitmix note-instance ids and an allocation-free CLAP voice map.
- Bounded/high-priority CLAP event buffer and keyed `param_sent`.
- Fixed 128-frame control grid; table-driven resampler; checkpointed MIDI
  chase; telemetry/seqlock, command-size and threading fixes.
- One edit funnel for undo/dirty/engine sync; MIDI split and fade math moved
  to `daw-core`.
- Stable plug-in uids, cross-machine relink, clip-relative warp markers,
  unambiguous source windows, one active take, per-track CLAP MIDI channel.
- Sample references (`SampleRef`) instead of embedded PCM, background decode.
- Live delay-line growth, one-pass sidechain taps, nested bus routing, stem
  export through engine taps.
- Curated `daw_plugins::host_api` (named ids, EQ response, sampler peaks,
  drum codec).

## Review focus

1. **Audio-thread safety**: no allocation/lock/panic added to `graph.rs`,
   `clap_host.rs`, `note_fx.rs`, `sequencer.rs`; new FIFO/garbage paths.
2. **Latency/PDC**: nested bus ordering, compensation line growth, stem tap
   alignment; 5.1 is intentionally incomplete (see gaps).
3. **Persistence**: format bumps/migrations for warp markers, source windows,
   plugin uids, sample refs; old projects must still open.
4. **Undo/edit funnel**: no direct `record_snapshot`/engine sync escapes;
   gesture and auto-write semantics.
5. **Stem parity**: tap output must equal the old clone/rewrite path; only
   audible closure mounts media/plug-ins.
6. **Model integrity**: routing cycle rejection, take invariants, sanitization.

## Verification already run

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`: 549 tests pass (142 core, 199 engine + 2 golden,
  37 plugins, 169 UI). Goldens unchanged; intentional audio changes are
  called out in their commits.
- `overdaw-review-patch.txt` reverse-applies against the branch.

## Known gaps / non-goals

- **5.1 compiled routing plan** is not implemented; the engine still computes
  its topological order per block and uses stage-based latency. Design note:
  `audit/DESIGN-routing-plan.md`.
- 6.2 metering extension, 6.3 master DSP migration, 6.4 UI decomposition,
  6.5 off-frame plug-in loading, and all Phase 7 I/O epics remain.
- 3.6 track enum split remains deferred; 4.5 cache budget was skipped because
  project-media retention already bounds the cache.

## Output wanted

Concrete findings with file:line, severity, reachable path and user impact.
Do not restate the plan. Flag intentional behaviour changes separately from
regressions. Ask for a specific file's full contents if the diff context is
insufficient.
