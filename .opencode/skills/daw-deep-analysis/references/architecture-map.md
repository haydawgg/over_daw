# OverDAW architecture map (re-verify before trusting)

Rust workspace, edition 2024, ~58k LOC at time of writing. Root
`Cargo.toml` holds shared versions; each crate inherits via `.workspace`.

## Crates and dependency rules

| Crate | Role | Must / must-not |
| --- | --- | --- |
| `crates/daw-core` | Pure musical model (`model.rs`), timing (`time.rs`, `tempo.rs`, `intervals.rs`), undo history, SMF codec (`midi.rs`), lock-free command/telemetry types (`command.rs`, `shared.rs`), atomic file helper (`file_io.rs`) | **Zero audio-driver/UI deps** by design (see its `lib.rs` docs) so it unit-tests in isolation. A new driver/UI dep here is a P1 architecture finding. |
| `crates/daw-engine` | Real-time graph (`graph.rs`), sequencer (`sequencer.rs`), synth (`synth.rs`), FX (`fx.rs`), CLAP host (`clap_host.rs`), CPAL host + input recording (`host.rs`, `audio_input.rs`), audio decode/edit (`audio_file.rs`, `audio_edit.rs`), offline export (`export.rs`), loudness, metronome, live MIDI in | Everything reachable from the audio callback must be RT-safe (checklist 1). Features forward CPAL backends: `asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus`. |
| `crates/daw-plugins` | Built-in CLAP plugins (Drums, FmKeys, Chorus, Compressor, Reverb, Delay, Eq, Limiter, Sampler) on a shared `Kernel`/`framework.rs`; `dsp.rs` helpers; `presets.rs` | Plugin `render` must not allocate (existing `assert_no_alloc` tests in `lib.rs` are the pattern to extend). Param specs: ids unique, defaults within min/max. |
| `crates/overdaw-clap` | Re-exports `daw-plugins`' `OverDawEntry` as a standalone `.clap` bundle for other hosts | Tiny; findings here are usually build/packaging (`scripts/build-overdaw-clap.*`). |
| `crates/daw-ui` | egui/eframe app (`main.rs` is the binary/orchestrator), timeline, piano roll, mixer, inspector, transport, recording UI, project files, command palette, plugin worker subprocess, CLAP GUI windows | Owns focus/shortcut routing, dialogs, and every user-facing guard (save prompts, recovery). Must go through `daw-engine`/`daw-core` public APIs, not duplicate engine logic. |

Key libraries: `cpal` (devices), `rtrb` (lock-free ring buffers UI↔engine),
`clack-host`/`clack-plugin` + `clack-extensions` (CLAP), `hound` (WAV write),
`symphonia` (decode wav/flac/mp3/ogg/vorbis/pcm), `midly`/`midir` (SMF/live
MIDI), `eframe`/`egui` 0.38 (UI), `serde`/`serde_json` (project), `rfd`
(file dialogs), `assert_no_alloc` (RT tests).

## Known hotspots (re-measure with `scripts/metrics.ps1`; sizes drift)

Largest files historically: `daw-ui/src/timeline.rs` (~6.5k),
`daw-core/src/model.rs` (~5k), `daw-ui/src/piano_roll.rs` (~4.1k),
`daw-engine/src/graph.rs` (~3.9k), `daw-ui/src/main.rs` (~3k),
`daw-engine/src/clap_host.rs` (~3k), `daw-ui/src/theme.rs`, `mixer.rs`,
`project_files.rs`, `recording.rs`. Treat size as a *pointer* to where
duplicated logic and scattered focus handling accumulate; prove the bug
mechanism before reporting.

## Invariants worth testing an analysis against

- Sample-accurate timing: tick↔sample conversions round-trip; tempo changes
  never silently rescale existing audio clips/fades.
- The project always keeps ≥1 instrument (non-return) track.
- Recorded takes are written atomically; a failed/interrupted write leaves
  any existing destination intact and the take retryable.
- Export cannot hang forever: the subprocess watchdog's idle timeout starts
  at launch, not at the first heartbeat (`daw-ui/src/plugin_worker.rs`).
- Undo covers every mutation; automation Read/Off/lane-enable state stays
  consistent across inspector, lanes, undo/redo, and engine refresh.
- Plugin latency (lookahead limiter, linear-phase EQ, CLAP PDC) is reported
  once and compensated once — never twice, never zero.
- Shortcuts go to the *focused* editor/control (Arrangement / Piano Roll /
  Mixer / a focused slider), and Escape reaches the innermost dialog first.

## Commands (mirror of `.github/workflows/ci.yml`)

```ps1
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p daw-core        # fast, pure — run this first
cargo run -p daw-ui           # manual/ear checks: recording, CLAP GUI, DPI
```

CI runs fmt+clippy(`-D warnings`)+test on Ubuntu and Windows (Linux installs
`libasound2-dev libudev-dev libxkbcommon-dev`). Report the exact command and
scope for every pass/fail claim; a feature-only failure (e.g. `--features
jack`) is a finding CI cannot see.

## Prior audit

`AUDIT_FINDINGS.md` (repo root) is the previous audit — prioritised,
file-anchored, grouped as: engine/file safety, failed takes & crash recovery,
recording polish, MIDI editing/shortcut focus/automation, visual/high-DPI
polish. In `verify` mode every item gets Done / Still open / Regressed /
Obsolete with current `path:line` evidence. Note it may be untracked in git;
treat the working-tree copy as the baseline the user cares about.
