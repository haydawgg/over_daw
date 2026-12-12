# OverDAW — project context for Gemini

This is the orientation document for the source packs. It explains what the
application is, how the crates fit together, which invariants must not be
broken, what is already implemented, and where the current work is heading.
Read it before the source packs. The audit documents in
`02-AUDIT-AND-DESIGN-NOTES.md` contain the detailed history and design notes.

Snapshot: `main` @ `1fd465d`, 2026-12-11. Repository:
https://github.com/haydawgg/over_daw

---

## 1. What OverDAW is

OverDAW is a native desktop digital audio workstation written in Rust:

- **UI:** `egui` / `eframe` (immediate-mode), one native window.
- **Audio:** CPAL output and input, a lock-free real-time engine, 64 tracks,
  8 groups, 8 returns, master inserts, sends, sidechains, automation,
  modulators, note FX, and a built-in subtractive synth.
- **Plug-ins:** CLAP hosting for third-party plug-ins, plus a large set of
  built-in CLAP instruments and effects loaded in-process.
- **MIDI:** Standard MIDI File import/export, live MIDI input, hardware MIDI
  output, MIDI Learn, retrospective capture.
- **Audio:** WAV/FLAC/MP3/OGG import, clip editing, warping, stretching,
  recording with a crash-safe take journal, freeze/bounce, stem export.
- **Audio-to-MIDI:** stem separation, polyphonic transcription, drum
  transcription, SoundFont playback, with optional ONNX Runtime backends and
  pure-Rust DSP fallbacks.
- **Persistence:** JSON project files with versioned migrations, project-owned
  media, recovery snapshots, and crash-safe recording journals.

Platforms: Windows is the primary development platform; CI also builds Linux
and macOS. The crate code is cross-platform.

---

## 2. Workspace layout and dependency direction

| Crate | Role | Depends on |
|---|---|---|
| `daw-core` | Pure model and timing layer: `Project`, commands, undo history, tempo/time math, MIDI codec, track templates, note IDs, shared telemetry types | serde, midly, tempfile, same-file |
| `daw-plugins` | Built-in CLAP instruments/effects, plugin framework, presets, host API, GM player, sampler, drum rack | clack, rustysynth |
| `daw-engine` | Real-time audio engine, mixer graph, sequencer, synth, FX, CLAP host, opt-in child-process plugin host, export, audio file I/O, recording input, audio-to-MIDI, routing plan compiler | `daw-core`, `daw-plugins`, CPAL, clack-host, symphonia, midir, optional ONNX |
| `daw-ui` | Desktop application: app shell, timeline, piano roll, mixer, device chain, project files, recording UI, CLAP UI, settings | `daw-core`, `daw-engine`, `daw-plugins`, eframe/egui, rfd |
| `overdaw-clap` | `cdylib` that exports the built-in plugins as a standalone `OverDAW.clap` bundle | `daw-plugins`, clack-plugin |

Rough size at this snapshot: about 125,500 lines of Rust across the four main
crates (`daw-core` ~18.1k, `daw-engine` ~42.5k, `daw-plugins` ~7.7k,
`daw-ui` ~57.3k). The UI is the largest crate and is split across four context
packs.

The dependency direction is deliberate:

```text
daw-core <── daw-engine <── daw-ui
                ^              ^
                │              │
           daw-plugins <───────┘
```

`daw-plugins` is independent of `daw-core`; both `daw-engine` and `daw-ui` depend on it.

`daw-core` has no audio-driver, UI, or plugin dependency, so timing, model,
serialization, and history tests stay fast and deterministic. `daw-engine`
owns the real-time thread and platform audio. `daw-ui` is the only crate that
knows about windowing and UI input. `daw-plugins` is independent of `daw-core`;
its CLAP state is opaque bytes to the host.

---

## 3. Runtime architecture

### 3.1 Threads and rings

- **UI thread:** `DawApp` owns the `Project`, `UndoHistory`, view state, CLAP
  records, and engine handles. It runs `eframe`'s `update`.
- **Audio callback:** `daw_engine::AudioEngine` runs on the CPAL callback. It
  is the only owner of the live mixer graph and sequencer state.
- **Communication:** bounded `rtrb` SPSC rings created by
  `AudioEngine::new` and returned in `EngineChannels` (`graph.rs`):
  - `cmd_tx` / `cmd_rx`: `daw_core::Command` edits and transport changes.
  - `midi_in_txs` / `midi_in_rxs`: tagged live MIDI for up to 8 ports.
  - `midi_out_rx`: hardware MIDI packets for the UI's output host.
  - `clap_cmd_tx`: `ClapTrackCommand` for plugin mount/parameter/state work.
  - `garbage_rx`: objects retired from the audio thread, dropped off-thread.
  - `clap_garbage_rx`: retired CLAP nodes and plugin garbage.
  - `monitor_garbage_rx`: replaced input monitor feeds, dropped off-thread.
  - `delay_grow_rx`: `DelayGrowRequest`s for live compensation lines.
  - `telemetry`: `Arc<SharedTelemetry>` with atomics/seqlock snapshots.
- **Telemetry:** `SharedTelemetry` in `daw-core/src/command.rs` publishes
  transport position, peaks, scope samples, selected track, triggered pitches,
  loudness, and latency. The UI reads `TelemetrySnapshot`s, never engine
  internals.

### 3.2 Audio render path

1. Drain commands, MIDI, and CLAP commands at the top of the callback.
2. Advance the sequencer in a fixed **128-frame control grid**
   (`CONTROL_BLOCK_FRAMES`) regardless of the device buffer size.
3. Render tracks, note FX, instruments, inserts, sends, groups, returns, and
   master in routing order.
4. Apply per-node and per-send latency compensation (`CompensationDelay`).
5. Run master inserts, master fader, mono check, soft clip, metering.
6. Publish telemetry inside the seqlock window and return garbage.

The engine handles arbitrary host buffer sizes up to `MAX_BLOCK_FRAMES`
(8192), but internal control-rate work is quantized to 128 frames so live and
offline renders agree.

### 3.3 Project model and edits

- `Project` (`daw-core/src/model.rs`) is the single source of truth:
  transport, tempo points, tracks (`Vec<Shared<Track>>`), master rack,
  markers, loop/punch, MIDI mappings, etc.
- Tracks are copy-on-write via `Shared<Track>`, so undo snapshots only clone
  the tracks that changed.
- Every UI edit goes through `DawApp::edit(sync, f)` or a gesture variant in
  `daw-ui/src/edit.rs`. That funnel snapshots the project, runs the edit,
  updates dirty state, emits the right engine `Command`s (`Sync::SEQUENCE`,
  `AUDIO`, `TEMPO`, `CLAP`, `TRACKS`, `MODULATION`, ...), and commits one undo
  entry.
- Do not call `record_snapshot`, mutate `Project` fields directly from a view,
  or send engine commands by hand unless you are inside that funnel. Escaping
  it causes undo/engine desync.

### 3.4 Persistence

- Project files are JSON with the `.overdaw.json` extension. `format_version`
  is `CURRENT_FORMAT_VERSION` (`model.rs`, currently **3**).
- Loading runs `Project::sanitized_with_report`, which repairs out-of-range
  values, migrates older formats, and reports repairs. Newer versions are
  rejected.
- Any model/schema change must bump `CURRENT_FORMAT_VERSION` and ship a
  migration; old projects must still open.
- Media lives in a `Media/` directory next to the project. Sample references
  (`SampleRef`) are stored in the project instead of raw PCM. `retain_project_media`
  keeps project media alive in the decode cache.
- Recording writes a crash-safe journal under the app data directory; a writer
  thread patches the WAV header and fsyncs at most one second behind. Recovery
  moves orphaned journals to `Recovered Takes`.
- Save is atomic (temp file + rename), with a recovery snapshot and lock file
  for crash recovery.

### 3.5 CLAP hosting

- `OverDawClapHost` scans CLAP search paths and loads bundles.
- Each track has a `ClapPluginRack`; each instance is a `ClapAudioNode`.
- The host supports parameters, state, latency, tail, GUI, note ports, audio
  ports, and per-track MIDI channels.
- Event capacity is 1024 with reserved note-off headroom; `param_sent` is keyed
  by plugin/parameter identity.
- State snapshots are dirty-gated for live edits, with a snapshot-all path for
  save/export/freeze.
- `plugin_isolation.rs` implements the two-slot isolation transport (fixed
  quantum, bounded rings, state/sequence atomics, crash/hang detection).
  `child_host.rs` plus the `overdaw-plugin-host` binary add **opt-in
  out-of-process hosting**: one child process per isolated third-party
  instance, audio blocks over stdin/stdout, per-plug-in "Isolated" toggle. A
  child crash or hang degrades to silence and a crashed state; remount
  reloads it. The default remains in-process. V1 limits: the child gets no
  transport/tempo position, GUI and saved state read the in-process shadow
  instance, and INIT is blocking. See `DESIGN-plugin-isolation.md` and
  `REMEDIATION-2026-12-12-pass5.md`.
- Built-in plugins are loaded in-process through `daw_plugins::OverDawEntry`
  without a `.clap` file. `overdaw-clap` packages the same plugins for other
  hosts.

### 3.6 Built-in plugins

The built-in set includes: Chorus, Compressor, Delay, Drum Rack, Drums, EQ,
FM Keys, GM Player (SoundFont), Limiter, Reverb, Sampler, Saturator, plus the
track synth in `daw-engine/src/synth.rs`. The plugin framework is
`daw-plugins/src/framework.rs`; the curated host-facing API (named IDs, EQ
response, sampler peaks, drum codec) is `daw-plugins/src/host_api.rs`. Presets
are in `presets.rs`; the drum rack codec is `drum_rack.rs`.

---

## 4. Non-negotiable invariants

These are the rules that AI-generated changes most often violate. Check every
patch against them.

### 4.1 Real-time audio thread

- No heap allocation, no locks, no blocking, no logging, no panics, no
  `println!`, no file I/O, no `Vec` growth on the audio callback.
- New heap-owned payloads reach the audio thread through `rtrb` rings and are
  retired through `Garbage` / `ClapPluginGarbage` / `monitor_garbage_rx` for
  dropping off-thread.
- `assert_no_alloc` is used in tests to catch accidental allocations.
- Live delay lines grow through `DelayGrowRequest` + `grow_delay_line`, not by
  reallocating in the callback.
- The real-time path is `graph.rs`, `clap_host.rs`, `sequencer.rs`,
  `note_fx.rs`, `synth.rs`, `fx.rs`, and the audio-to-MIDI callback-facing
  parts. Treat all of them as RT code unless the function is clearly off-thread.

### 4.2 Project compatibility

- Bump `CURRENT_FORMAT_VERSION` for any persisted model change.
- Add a migration/repair path in `sanitized_with_report`.
- Keep `#[serde(default)]` and `skip_serializing_if` conventions for optional
  fields.
- Old projects must load; newer-version projects must be rejected with a clear
  error.
- Never change field meaning silently. Add a new field or migrate.

### 4.3 Undo and engine sync

- One user action = one undo entry. Gestures (drag, paint, slider) coalesce
  into one entry.
- Use `DawApp::edit` / `commit_edit` / gesture helpers and the `Sync` flags.
- Do not mutate `Project` behind the funnel.
- Do not clear `UndoHistory` except for project replacement/new project.
- Selection restoration and media cleanup must survive undo/redo.

### 4.4 Latency and routing

- `routing_plan.rs` is the off-thread compiler; `graph.rs::path_latencies`
  computes the live path table every block and applies per-node output-edge
  and per-send-edge compensation.
- Stage maxima are gone. Nested buses are supported, including
  Return -> Group. Master-insert sidechain taps are retimed to each insert's
  input.
- The remaining work is the flat precompiled plan walk (Plan 5.1) and a
  sample-level audit of every track/group/return sidechain tap. See
  `DESIGN-routing-plan.md`.
- When changing latency, test flat, nested, send-heavy, sidechain, and master
  insert fixtures. Goldens skip `output_latency_frames`, so they can stay
  bit-identical while reported latency changes; check both.

### 4.5 Limits and budgets

Hard limits in `daw-core/src/model.rs` include: 64 tracks, 8 groups, 8 returns,
8 inserts per track, 4 modulators, 4 mod targets, 4 note FX, 16 automation
lanes, 8 MIDI in/out ports, 256 MIDI mappings, 250,000 compiled note events,
250,000 compiled control events, 65,536 scheduled audio clips. The UI's edit
guard rejects ordinary edits that exceed the compiled budgets. Recording can
still cross them; over-budget recovery saving is an open item.

### 4.6 Golden audio corpus

`crates/daw-engine/tests/golden/*.txt` holds peak/RMS/downsampled fingerprints
for nine fixtures: FX chain, group+return, hi-res resample/pitch, LFO and
automation, looped audio, note FX chord/arp, sampler, sidechain from group, and
synth dry. Intentional audio changes must update the relevant fixture and
document the tolerance in the commit. Do not re-bless unrelated fixtures.

---

## 5. Current status (2026-12-11)

Latest source commit: `5464189` (transcription batch 5), followed by `cdc3a8d`
syncing `Cargo.lock`. The packs snapshot `1fd465d`, which adds these context
docs on top of reliability pass 5 (phases 0-5) and the five post-pass fix
batches (audio, editing, io, host, transcription).

Verification recorded in `audit/REMEDIATION-2026-12-12-pass5.md`:

- `cargo fmt --all -- --check`: clean
- `cargo clippy --workspace --all-targets -- -D warnings`: clean
- `cargo test --workspace`: **862 passed, 2 ignored** (the opt-in live input
  device test and a model-download smoke test)

The two ignored tests need real hardware or network model downloads and are
not part of the default gate. The five fix batches landed after that run and
carry their own regression tests; the audit notes and commit messages are the
source of record for their verification.

Some audit notes were written before the pass-5 commit and still say the work
is uncommitted or describe the working tree at that moment. The snapshot here
is the committed tree at `1fd465d`; trust the source packs over those status
lines.

### Landed recently

- Streaming recorder: the journal writer owns takes, `AudioTake.samples` holds
  only the unjournaled tail, RIFF parts roll at 500M frames, and publication
  splices parts from disk with bounded memory.
- Recording transaction manifests reconcile orphans into `Recovered Takes`;
  external-file commits sync the parent directory; a finalization timeout
  detaches a stalled writer and parks the take.
- Disk-streamed mapped playback for clips over 8M frames; mapped cache entries
  count against budgets and stay evictable even when project-pinned.
- Safe-mode save/load round-trips over-budget projects losslessly; the UI
  refuses engine preparation and stays in editing-only mode.
- Per-insert sidechain tap re-timing (`sc_delay`/`sc_main_delay`) and stale
  cross-pass tap accounting via `last_render_frames`.
- Opt-in out-of-process CLAP hosting: `overdaw-plugin-host` child, stdin/stdout
  block protocol, per-plug-in "Isolated" toggle, child crash/hang degrades to
  silence and a crashed state.
- Crash-safe recording journal with a writer thread, header patching, fsync,
  and recovery; asynchronous finalization keeps tempo and loop locked until
  the take is placed.
- Isolation transport rewritten around bounded `rtrb` rings and a fixed
  quantum; no `unsafe` and no sleeps in the isolation tests.
- Per-node/per-send latency compensation; nested bus routing and stem export
  through engine taps.
- Stable plugin UIDs, cross-machine relink, clip-relative warp markers, source
  windows, one active take, per-track CLAP MIDI channel.
- Sample references instead of embedded PCM; background decode; project media
  retention.
- Curated `daw_plugins::host_api`; built-in preset pills; drum choke; synth
  device card; telemetry scope and pitch flash.
- Post-pass fix batches: solo isolation, sustain/release handling, loop/chase
  order, EQ state; trim/warp/sanitize/stretch editing; SoundFont paths, GM
  refs, cache retention; PDC cap parity, stereo config ranking, sample-rate
  fallback, ffmpeg staging; tempo phase, ONNX hashes, drum stitching, kit
  picking, WAV source selection.
- Many UI fixes: tick-axis warp editor, MIDI Learn gesture coalescing, port slot
  mapping, punch-out wrap, journal locks, preset merge, freeze tails, etc.

### Open / incomplete (do not claim these are finished)

1. **Plan 5.1 compiled RoutingPlan walk (XL):** the latency model is live and
   cross-checked against the compiler, but the mixer still performs a per-block
   topological walk; the flat precompiled `[PlanStep; 64]` walk and a
   sample-level audit of all track/group/return sidechain taps remain.
2. **Out-of-process CLAP hosting is opt-in (v1):** a child crash/hang no
   longer takes the DAW down, but the child gets no transport/tempo position,
   plug-in GUIs and saved state read the in-process shadow instance, and INIT
   is blocking. Default remains in-process until per-instance overhead is
   measured. See `DESIGN-plugin-isolation.md` and
   `REMEDIATION-2026-12-12-pass5.md`.
3. **Streaming export and JSON-lines worker IPC (7.2–7.3):** recording now
   streams into the journal and large clips play from mapped temp files, but
   export still renders through memory and the audio-to-MIDI worker IPC is
   unchanged. See `DESIGN-streaming-io.md`.
4. **Over-budget recovery policy:** safe-mode save/load round-trips over-budget
   projects losslessly, so serialization is no longer the gate; the remaining
   decision is how recovery snapshots present an over-budget state.
5. **Metering extension (6.2):** replace `METER_PARAM_ID` with
   `com.overdaw.meter/1`, keeping the old parameter for one version.
6. **`DawApp` decomposition (6.4):** `ModalStack`/`FocusManager`, split the
   huge `timeline.rs` and `piano_roll.rs`.
7. **Off-frame plugin loading (6.5):** mounts are budgeted across frames, but
   Drum Rack pad-mix edits still rebuild inline PCM on the UI thread; a live
   meta command belongs here.
8. **Track enum split (3.6)** stays deferred.
9. **Real-world transcription validation:** only synthetic harnesses have run;
   no licensed real recordings, six-stem/MuScriptor benchmark, or GPU/CPU
   benchmark. Do not treat synthetic F1 numbers as real-world accuracy.

The product roadmap in `ROADMAP-2026-12-11.md` lists feature work that has not
started: clip context actions (stems/transcribe/slice to drum rack/consolidate),
time-signature map, reference/listen bus, consolidate/bounce in place, step
sequencer, audio-to-MIDI correction workspace, performance diagnostics, and
larger projects (MPE/polyphonic modulation, arranger/section track, session
view, notation, VST3).

---

## 6. Build and test commands

From the repository root:

```powershell
# Debug run
cargo run -p daw-ui

# Release run (recommended for audio work)
cargo run -p daw-ui --release

# Formatting / lints / tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# CLAP bundle
cargo check -p overdaw-clap
cargo build --release -p overdaw-clap

# Optional audio-to-MIDI ML backends
cargo check -p daw-ui --features onnx
cargo test -p daw-engine --features onnx
```

Platform features forwarded from `daw-ui` to `daw-engine`: `asio`, `jack`,
`pipewire`, `realtime`, `realtime-dbus`, and the ONNX execution providers
`cuda`, `directml`, `coreml`, `rocm`, `migraphx`.

CI runs fmt/clippy/test on Ubuntu, Windows, and macOS, plus the CLAP bundle
check, the ONNX compile checks, and Linux JACK/PipeWire checks. See
`.github/workflows/ci.yml` in `B1-MANIFESTS-AND-CI.md`.

---

## 7. Where things live

### `daw-core`

| File | Responsibility |
|---|---|
| `model.rs` | `Project`, `Track`, `Clip`, `AudioClip`, `AudioTake`, automation, modulators, note FX, CLAP config, warp markers, format constants, sanitization/migrations |
| `command.rs` | `Command`, `Garbage`, `SharedTelemetry`, prepared sequences/schedules, telemetry snapshots, RT communication types |
| `history.rs` | `UndoHistory`, change descriptions, coalescing |
| `tempo.rs` | `TempoMap`, tempo points, normalization |
| `time.rs` | Ticks/beats/samples, tempo and time-signature math, loop/punch helpers, snapping |
| `midi.rs` | SMF import/export, CC/bend/channel preservation, meter mapping |
| `file_io.rs` | Atomic file writes, unique destinations, rename/copy helpers |
| `takes.rs` | Take invariants and accessors |
| `plugin_refs.rs` | Stable plugin references/UID helpers |
| `master_fx_migration.rs` | Legacy master delay/reverb migration to master rack |
| `track_template.rs` | Track template format |
| `voice.rs` | Note-instance IDs (`derive_note_id`, splitmix salt) |
| `shared.rs` | Copy-on-write `Shared<T>` |
| `intervals.rs` | Interval helpers |

### `daw-engine`

| File | Responsibility |
|---|---|
| `graph.rs` | `AudioEngine`, mixer graph, per-block routing walk, master chain, telemetry, delay growth |
| `routing_plan.rs` | Off-thread routing/latency compiler (Plan 5.1), cross-checked by tests |
| `fx.rs` | `CompensationDelay`, stereo SVF filter, small DSP helpers |
| `sequencer.rs` | Sample-accurate note/control event scheduling, chase, loop handling |
| `synth.rs` | Built-in polyphonic subtractive synth |
| `note_fx.rs` | Arp, chord, and note-processing pipeline |
| `clap_host.rs` | CLAP scanning/loading/rack/node, event queue, state, latency, GUI |
| `plugin_isolation.rs` | Two-slot isolation transport: fixed quantum, bounded rings, crash/hang detection |
| `child_host.rs` | Opt-in out-of-process CLAP host bridge (stdin/stdout protocol, child lifecycle) |
| `bin/overdaw-plugin-host.rs` | `overdaw-plugin-host` child binary, one isolated instance per process |
| `audio_file.rs` | Symphonia decode, `AudioBufferCache`, media retention |
| `audio_input.rs` | CPAL capture, channel mapping, monitor feed, WAV writing |
| `audio_edit.rs` | Waveform edits, transients, window processing |
| `sample_refs.rs` | Project sample references, decode/relink/export |
| `export.rs` | Offline export (WAV/FLAC native; MP3/OGG via ffmpeg), stem taps, auto-tail, range export |
| `tempo_clip.rs` | Tempo-following clip rendering, stretch/warp |
| `host.rs` | CPAL host/device enumeration and configuration |
| `midi_in.rs` / `midi_out.rs` | Live MIDI input/output hosts |
| `metronome.rs` | Metronome click generation |
| `loudness.rs` | Integrated/short-term loudness metering |
| `fft.rs` | FFT helpers for analysis/scope |
| `ext_tools.rs` | Optional external tool detection (ffmpeg) |
| `audio_to_midi/` | Stem separation, transcription, drums, SoundFont, worker pipeline |

### `daw-ui`

| File | Responsibility |
|---|---|
| `main.rs` | `DawApp`, eframe entry, app-level layout, engine wiring, CLAP records |
| `timeline.rs` | Arrangement view, clips, drag/resize, ruler, loop/punch, context menus |
| `piano_roll.rs` | MIDI editor, ghost notes, scale bars, velocity, note FX UI |
| `mixer.rs` | Mixer strips, sends, routing, meters |
| `device_chain.rs` | Insert/device cards, parameter editing, sampler/drum/synth cards |
| `recording.rs` | Recording flow, take management, finalization UI |
| `recording_journal.rs` | Crash-safe take journal integration |
| `project_files.rs` | New/open/save/save-as, recovery, import/export dialogs, media |
| `clap_ui.rs` / `clap_sync.rs` | Plugin GUI hosting and state sync |
| `device_chain.rs` / `plugin_worker.rs` / `plugin_probe.rs` | Plugin probing/loading off the frame |
| `audio_clip_editor.rs` | Audio waveform editor, transients, slice actions |
| `audio_to_midi.rs` | Import/review UI for stems and transcription |
| `edit.rs` | Edit funnel, `Sync` flags, gestures, undo commits |
| `theme.rs` | Colors, spacing, custom painting |
| `transport.rs` | Transport bar, record/undo status, tempo/loop controls |
| `track_inspector.rs` | Track properties, routing, input, instrument |
| `audio_settings.rs`, `app_settings.rs`, `workspace_layout.rs` | Audio device settings, persistent app settings, pane layout |
| `midi_learn.rs`, `midi_input.rs` | MIDI Learn and live input UI |
| `clipboard.rs`, `clip_edit.rs`, `clip_process.rs` | Clip copy/paste, edits, processing jobs |
| `auto_write.rs` | Automation write/read modes |
| `command_palette.rs`, `keyboard_input.rs` | Commands and shortcuts |
| `status_bar.rs`, `spectrum.rs`, `tuner.rs` | Status, spectrum, tuner |
| `media.rs`, `sample_browser.rs` | Media loading and browser |
| `track_render.rs`, `track_templates.rs` | Freeze/bounce and templates |
| `tempo_lane.rs` | Tempo map lane |
| `chord_detect.rs` | Chord detection UI |

### `daw-plugins`

| File | Responsibility |
|---|---|
| `framework.rs` | `BuiltinPlugin`, `Kernel`, `SharedParams`, parameter/state/GUI framework |
| `host_api.rs` | Curated host API: named IDs, EQ response, sampler peaks, drum codec |
| `presets.rs` | Factory presets and `preset_state` |
| `drum_rack.rs` | 16-pad drum rack, state codec, choke behavior |
| `sampler.rs` | Sampler engine, peaks, slices |
| `gm_player.rs` | SoundFont-based GM player |
| `keys.rs` | FM keys instrument |
| `drums.rs` | Drum synthesis |
| Individual FX | `chorus.rs`, `compressor.rs`, `delay.rs`, `eq.rs`, `limiter.rs`, `reverb.rs`, `saturator.rs` |
| `dsp.rs` | Shared DSP primitives |
| `test_plugins.rs` | Crash/hang/slow test plugins behind `test-plugins` feature |

---

## 8. Conventions and expectations

- **Edition 2024**, stable Rust. No nightly-only features unless the repo
  already uses them.
- Prefer small, focused changes. One concern per commit. The repository's
  convention is `Area: summary` or `fix(area): summary`.
- Error handling: explicit error enums with `Display`/`Error` impls in
  core/engine. Keep `anyhow`-style dynamic errors out of the RT path. UI errors
  become status-bar messages, not panics.
- Tests live next to the code (`#[cfg(test)] mod tests`) or in
  `crates/<crate>/tests/`. Use `tempfile` for file tests. Use
  `assert_no_alloc` around RT code.
- Serialization: serde with explicit defaults; do not reorder fields in ways
  that break fixtures.
- UI: immediate mode; keep per-frame allocation low; use the theme constants;
  avoid modal focus bugs by respecting `modal_focus` and `EditorFocus`.
- Comments: explain *why*, not *what*. Preserve the existing doc-comment style.
- Do not add dependencies casually. The workspace pins versions in
  `Cargo.toml`; prefer existing crates.
- Do not edit golden files to make a failing test pass unless the audio change
  is intentional and documented.
- Do not run `git` commands that rewrite history or discard work.

---

## 9. Glossary

- **CLAP:** Clever Audio Plugin API; the plugin format hosted here. Built-ins
  use the same framework but are loaded in-process.
- **PDC:** plugin delay compensation; aligning paths with different plugin
  latencies.
- **Take:** one recorded pass, with a crash journal and final WAV.
- **Warp marker:** a clip-relative map between source time and project time.
- **Source window:** the portion of an audio source a clip plays, in seconds.
- **SampleRef:** a project-stored reference to a media file, resolved/relinked
  on load; the project does not embed PCM.
- **Freeze/Bounce:** render a track or clip to audio to reduce CPU or commit
  processing.
- **Stem tap:** an engine tap used by stem export to capture a bus exactly as
  heard, including nested routing.
- **Control grid:** the fixed 128-frame internal block used for automation,
  modulation, and note FX so live and offline renders match.
- **Prepared sequence:** the compiled, sorted event list the RT sequencer
  consumes; rebuilt off-thread when the project changes.
- **Telemetry:** atomics/seqlock-published engine state read by the UI.
- **Over-budget edit:** an edit whose compiled notes/controls/schedules exceed
  the fixed limits; the edit guard rejects it.
