# OverDAW Architecture Remediation — Implementation Plan

- **Source:** the architectural audit from 2026-12-10, covering 9 root causes in all five crates.
- **Baseline:** `main` @ `e1d3a36` ("Review fixes Batch 3").
- **Relationship to `AUDIT_FINDINGS.md`:** that file tracks individual bugs. This plan removes the *structural causes* behind many of them. When a batch here closes an audit finding, cite the finding ID in the commit message.

## 0. Verification of the source analysis

I checked the analysis's key claims against the current tree before planning:

| Claim | Status | Evidence |
|---|---|---|
| `save_state()` runs for every mounted plugin on every input frame | **Confirmed** | `daw-ui/src/main.rs:1667-1672` calls `snapshot_clap_states_into_project()` whenever `may_edit`. `clap_sync.rs:273-330` calls `loaded.save_state()` unconditionally, then byte-compares. |
| A changed `extra` section forces a plugin restart | **Confirmed** | `daw-plugins/src/framework.rs:566-572` → `host.request_restart()`. A drum pad meta edit goes through `device_chain.rs:1645-1661` → `update_pad_in_state` → full blob reload. |
| 3-layer `note_id` packing collides | **Confirmed, and worse** | `model.rs:6603` (bits 44–63), `note_fx.rs:86-88` (XOR into bits 60–62, which **overlaps** the loop-iteration field, so u64 IDs can collide before truncation), `clap_host.rs:1530,1573` (mask to 30 bits). |
| Overflow wipes the CLAP event buffer | **Confirmed (when saturated)** | `clap_host.rs:1555-1557` → `queue_all_notes_off` → `input_events.clear()` at `:1651-1653`. `param_sent` is a positional `Vec` (`graph.rs:383`). |
| Chunk size depends on whether any automation exists | **Confirmed** | `graph.rs:2471-2476`. |
| Hardcoded 3-pass mixer and eager delay lines | **Confirmed** | `graph.rs:1566` (`for pass in 0..3`), `graph.rs:226-232` (5 `CompensationDelay`s per slot, `MAX_CHAIN_LATENCY = 32_768`). |
| `RefCell` chase scratch with O(N) scan | **Confirmed** | `sequencer.rs:84,651-743`. |
| Telemetry published outside the seqlock window | **Confirmed** | `graph.rs:2605-2630`: `publish()` runs, then `publish_output_latency()` separately. |
| MIDI-out busy-sleeps at 2 kHz | **Confirmed** | `midi_out.rs:154-156`. |
| `midi_tx` is discarded | **Confirmed** | `daw-ui/src/main.rs:825`. |
| Sync decode on the UI thread | **Confirmed** | `project_files.rs:1198`, `device_chain.rs:1688`, `main.rs:581`. |
| The UI hand-parses plugin state | **Confirmed** | `device_chain.rs:2012` (`eq_response_db`), `:2077` (`decode_sampler_peaks`). The engine also does this: `clap_host::update_pad_in_state`. |
| Promoting DrumRack pad meta to CLAP params | **Needs redesign** | `MAX_PARAMS = 24` (`framework.rs:34`). 16 pads × 6 fields doesn't fit. See 1.2 for the alternative. |

## 1. Ground rules (every batch)

1. **Gate:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must all pass. This is the same gate as `AUDIT_FINDINGS.md`.
2. **RT invariants are non-negotiable.** No allocation, lock, log, or panic on the audio callback. New heap payloads reach the RT thread only through `rtrb` plus the existing garbage-retirement path.
3. **Persistence:** any model/schema change bumps `CURRENT_FORMAT_VERSION` (`model.rs:2032`) and ships a migration in `sanitized_with_report`. Old files must load. Newer-version files keep being rejected as they are today.
4. **One concern per commit**, titled `Arch Phase N batch M: <summary>`. Batches inside a phase are ordered. Phases list their dependencies.
5. **Behaviour changes are explicit.** If a batch intentionally changes rendered audio (1.5, 1.6, Phase 5), update the golden renders in the same commit and record the tolerance in the commit body.
6. **Manual UI check:** test with OverDAW maximized/fullscreen and use in-app screenshots, not computer-use (see memory notes).

Sizes: **S** ≈ under 300 changed lines, **M** ≈ 300–1,500, **L** ≈ 1,500–4,000, **XL** = an epic that needs its own design note before starting.

---

## Phase 0 — Safety net and baselines (S–M, no dependencies)

Do this first. Phases 1, 2 and 5 are refactors whose correctness depends on being able to prove "no unintended change".

- **0.1 Golden render corpus** (`daw-engine/tests/golden/`). Add 8–10 fixture projects: instrument + FX chain; group bus with a return; sidechain from a group; looped/warped audio; hi-res (96 kHz) clip with repitch; arp + chord Note FX into a CLAP-ID-aware test plugin; automation on one track and LFO on another; Sampler/DrumRack. Render offline and store per-fixture peak/RMS plus a downsampled fingerprint, not raw WAVs. Add a `null_diff(a, b) -> dBFS` helper for bit-exact or tolerance comparisons.
- **0.2 Instrumentation counters** (debug/test builds only): `save_state` calls per frame, `request_restart` count, `AudioEngine::new` allocation bytes (a counting `GlobalAlloc` in tests), recovery-write duration, and project JSON size.
- **0.3 Benchmarks** (`#[ignore]` timing tests, matching the existing test style): `sinc_at` throughput, `chase_at` with 250k control events, render callback time for 8 hi-res stems, and `snapshot_clap_states_into_project` with a 20 MB sampler.
- **0.4 Test plugin:** a minimal built-in test CLAP that logs received note IDs, channels and event counts, used by 1.3, 1.4 and 3.7.

**Exit criteria:** baseline numbers are recorded in this file under a "Baselines" heading, and the golden corpus is green.

---

## Phase 1 — Silent bugs and perf bombs (small blast radius, high value)

No dependencies beyond Phase 0. Batches are independent and can land in any order. The suggested order is below.

### 1.1 Dirty-gated CLAP state snapshots (S) — *root cause #2a*
- Add `state_dirty: AtomicBool` (or a generation counter) per loaded instance in `daw-engine/src/clap_host.rs`. Set it from `HostStateImpl::mark_dirty` (`clap_host.rs:664`), from plugin→host param output events, from GUI param edits, and after `load_state`.
- For built-ins, make `framework.rs` bump a shared generation whenever `SharedParams` or `extra` changes, so `mark_dirty` is reliable.
- `snapshot_clap_states_into_project()` should only call `save_state()` on instances where the flag is set (swap it to false). Keep a `snapshot_all_clap_states()` variant for save, export, freeze and bounce, as a guard against third-party plugins that never call `mark_dirty`.
- **Acceptance:** a click with no plugin edit causes 0 `save_state` calls (counter from 0.2). Existing P1-9 "unrelated undo doesn't revert param edit" tests still pass.

### 1.2 DrumRack pad meta without restart (M) — *root cause #2c*
- Split `extra` into two sections: **PCM** (restart-requiring) and **live meta** (gain/pan/pitch/mute/solo/trim per pad). Store live meta in a fixed `[PadMeta; 16]` of atomics inside `SharedParams`, read by the kernel each block.
- In `framework.rs::load`, decide whether to restart by comparing only the PCM section. A meta-only change updates the atomics and calls `mark_dirty`.
- Move the blob layout (`update_pad_in_state`, `clear_pad_in_state`) out of `daw-engine` and into a public `daw_plugins::drum_rack::state` API, the first step of 6.1.
- **Acceptance:** muting a pad while notes sound causes no `request_restart` and no voice cut (a test asserts the voice count stays the same). Old blobs load, with the migration reading the old combined layout.

### 1.3 Single note-instance identity (M) — *root cause #3*
- Add `daw_core::voice::NoteInstanceId` with `fn derive(base: u64, salt: NoteSalt) -> u64`, using a splitmix64-style mix instead of bit-OR/XOR. `NoteSalt` covers `LoopIter(u32)`, `ChordInterval(u8)` and `ArpStep(u32)`. Replace `model.rs:6603` and `note_fx.rs:86` with it.
- In `ClapAudioNode`, replace `id & 0x3FFF_FFFF` with a fixed-size allocation-free **voice map**: a ring of `(u64 note_instance, u8 pitch) → u32 clap_note_id` from a per-node monotonically increasing 30-bit counter. Note-on allocates an entry; note-off looks it up and frees it; a miss falls back to the pitch-match path. Reconcile `held_seq_notes` with the map so it isn't a second copy.
- **Acceptance:** the 0.4 test plugin receives distinct note IDs for every chord voice and every loop repetition, and each note-off matches its note-on. Add a property test that `derive` causes no collisions across 10⁶ realistic `(id, iter, interval)` tuples.

### 1.4 CLAP event buffer overflow and keyed `param_sent` (M) — *root cause #5.4*
- Raise `CLAP_EVENT_CAPACITY` (it's preallocated, so 2,048 costs nothing on the RT path) and **reserve headroom**: note-offs and chokes may use the last 64 slots; note-ons, params and mods may not.
- On saturation, drop the lowest-priority events (param mods, then param values) and **never `clear()`** queued note-ons. Remove the `queue_note_off` → `queue_all_notes_off` escalation (`clap_host.rs:1555-1557`).
- Make `apply_automation` mark `param_sent` only when the push succeeded. Key `param_sent` by `(track_id, plugin_ref, param_id)` through an index map built off-RT with the prepared sequence, instead of by position.
- **Acceptance:** a stress test with 300 automation events plus a chord in one block keeps every note-on/off pair and resends any dropped params in the next block.

### 1.5 Fixed control-rate block (S–M) — *root cause #5.2*
- Replace the automation-dependent `chunk_limit` (`graph.rs:2471-2476`) with a constant `CONTROL_BLOCK_FRAMES` used by both live and offline rendering. Recommendation: **128**, since 64 roughly doubles per-plugin `process()` call overhead. Decide using the 0.3 render benchmark.
- The arp and Note FX should emit events with in-block sample offsets instead of snapping to offset 0.
- **Acceptance:** a golden test shows the LFO/arp render is identical whether or not another track has automation, and identical between live-sized buffers (128/512/2048) and offline export. This changes audio intentionally, so update the goldens.

### 1.6 Polyphase sinc resampler (S) — *root cause #5.1*
- Replace the per-tap `sin`/`cos` in `sinc_at` (`graph.rs:3537`) with a precomputed windowed-sinc table (32 taps × 256 phases with linear phase interpolation; keep the current 32-tap quality). Build it once off-RT (a `OnceLock` populated in `AudioEngine::new`). For downsampling ratios, scale the cutoff by choosing from 2–3 precomputed tables rather than recomputing.
- **Acceptance:** SNR against the old implementation ≥ 100 dB on sweep/noise fixtures, and the benchmark is ≥ 10× faster.

### 1.7 Chase index and `RefCell` removal (M) — *root cause #5.3*
- When building `PreparedSequence` (off-RT), add control-event **checkpoints** every K = 4,096 events. Each checkpoint holds a sparse `(track, controller) → event_index` list containing only keys that appear in the project. `chase_at` should binary-search the checkpoint and then scan forward at most K events.
- Make `restore_track_notes` take `&mut self` (or pass scratch explicitly) and delete `chase_scratch: RefCell` (`sequencer.rs:84`).
- **Acceptance:** chase at 250k events is under 50 µs in the benchmark, and the existing `chase_at_scale_is_linear_and_fires_only_the_latest` test still passes.

### 1.8 Small RT and threading fixes (S, one batch)
- **Telemetry seqlock:** fold output latency and loudness into the single `publish()` generation window (`graph.rs:2605-2630`).
- **`Command` size:** box `SetTrackModulators` and `SetConsumedMidiCcs` payloads, retire them through the garbage path on the RT side, remove `#[allow(clippy::large_enum_variant)]` (`command.rs:304`), and add a `const_assert!(size_of::<Command>() <= 64)`.
- **`EngineCommands`:** coalesce by key across the whole pending queue (not only `back()`), bound it, and surface "engine not consuming" in the status bar when the bound is hit.
- **MIDI out:** while no connections are open, block on `cmd_rx.recv()`. Keep polling only while ports are open (`midi_out.rs:154`).
- **Idle repaint:** don't run `logic` at 10 Hz when stopped with no meters moving. `sample_browser.rs` should use `request_repaint_after(100ms)` while scanning.
- **Dead API:** remove `EngineChannels::midi_tx` and the legacy `MidiInputHost` once `MultiMidiInputHost` covers every caller.
- **Recovery:** skip `write_recovery` when the project generation hasn't changed since the last write.

**Phase 1 exit:** every 0.2/0.3 metric has improved against baseline, the goldens are updated with documented intentional diffs, and `AUDIT_FINDINGS.md` is annotated with what closed.

---

## Phase 2 — Central edit funnel (L) — *root cause #1*

**Depends on:** Phase 1.1 (cheap snapshots make "snapshot before every edit" affordable).

### 2.1 `EditCoordinator` and `DirtyFlags` (M)
- Add a new `daw-ui/src/edit.rs` with these types:
  ```rust
  bitflags! { pub struct Dirty: u16 { SEQUENCE; AUDIO; TEMPO; CLAP; ROUTING; MIXER; MODULATION; NAME } }
  impl DawApp {
      pub(crate) fn edit<R>(&mut self, label: &'static str, dirty: Dirty,
                            f: impl FnOnce(&mut EditCtx) -> R) -> R;
      pub(crate) fn begin_gesture(&mut self, key: GestureKey, label: &'static str);
      pub(crate) fn gesture_edit(&mut self, key: GestureKey, dirty: Dirty, f: impl FnOnce(&mut EditCtx));
      pub(crate) fn end_gesture(&mut self, key: GestureKey);
  }
  ```
- `edit()` owns the invariant order: (1) dirty-gated CLAP snapshot → (2) cheap pre-edit clone (`Shared<Track>`) → (3) mutation → (4) dependent remaps (until Phase 3 makes them unnecessary) → (5) one undo entry → (6) `update_dirty_state` → (7) **targeted** engine sync derived from `Dirty`. Steps 4–7 run once per frame in a `flush_edits()` called at a fixed point in `DawApp::ui`, so several edits in one frame are each recorded and synced once.
- `EditCtx` exposes `&mut Project`, `mark(Dirty)` and `touched_plugin(track, plugin)`. It doesn't expose the engine.

### 2.2 One gesture system (M)
- Replace `gesture_in_progress`/`frame_before`, `clap.param_gesture` (`clap_ui.rs:31`), `device_chain.chain_param_gesture` (`device_chain.rs:41`), and `auto_session`/`auto_write_request` with one `GestureState { key, before: Project, label, auto_write: Option<AutoWriteSession> }`.
- Touch/Latch automation capture becomes a gesture-scoped hook that reads the **pre-mutation** value from `before`. That fixes the post-mutation capture bug by construction.
- Drain auto-write in one place, inside `flush_edits()`. Route `mixer.rs` through it.

### 2.3 Migrate call sites (L, split across 3–4 batches by file group)
1. `device_chain.rs`, `clap_ui.rs`, `clap_sync.rs`
2. `mixer.rs`, `track_inspector.rs`, `auto_write.rs`
3. `timeline.rs`, `piano_roll.rs`, `clip_edit.rs`, `tempo_lane.rs`, `audio_clip_editor.rs`
4. `project_files.rs`, `recording.rs`, `track_render.rs`, `clip_process.rs`, `main.rs`

- Once batch 4 lands, delete `commit_frame_undo`, `skip_frame_undo` and `frame_may_edit`.
- **Lint-like guard test:** a unit test that greps `src/` and fails if `history.record_snapshot`, `sync_*_to_engine`, or `snapshot_clap_states_into_project` appear outside `edit.rs` and the sync module.

### 2.4 Move domain logic down into `daw-core` (S–M)
- Expose `Project::split_midi_clip` from the private `split_midi_at` (`model.rs:5611`) and make `clip_edit.rs::SelectedClip::split` (`:66`) delegate to it. Keep the existing looped-split tests in `clip_edit.rs` and port them to `daw-core`.
- Move `eval_fade_curve` (`graph.rs:3359`) to `daw_core::FadeCurve::eval`. Use it in `timeline.rs::paint_fades`, `audio_clip_editor.rs` and the engine.

**Tests for Phase 2:** a property test that random sequences of N edits followed by N undos return the original project, including CLAP state blobs. Plus a test that two discrete edits in one frame make two undo steps, a test that Touch writes record the pre-gesture value, and a test that an edit changing only `MIXER` sends no `SetSequence`.

---

## Phase 3 — Stable identifiers and model cleanup (L) — *root cause #6*

**Depends on:** Phase 2, because the remaps then live in one place and can be deleted in one place.

### 3.1 Stable plugin IDs (L)
- Add `ClapPluginConfig.id: u64`, assigned in migration and by `Project::allocate_id`. Add `PluginRef { track_id, plugin_id }`.
- Replace `slot: u8` in `ParamLane`, `ModTarget`, `MidiLearnTarget::ClapParam`, `AutoParam::Plugin` and `ClapHosting.editor_slot` with `PluginRef`. The engine compiler (UI→engine sync) translates `PluginRef` to the current slot index, so RT code keeps fast indices.
- Delete `remap_param_slots`/`remap_modulator_slots` and the remap step in `EditCtx`.
- **Migration:** convert slot to ID using the plugin order at load time. Bump the format version.

### 3.2 Cross-machine plugin resolution (S–M)
- On load, if `bundle_path` doesn't exist or fails `is_inside_search_paths` (`clap_host.rs:257`), resolve `plugin_id` against the local scan registry and update the path in memory. Report the substitution in the load report.
- If unresolved, mount a **missing-plugin placeholder** that preserves `state_blob` and params so saving doesn't destroy them.

### 3.3 Clip-relative warp markers (M)
- Change the meaning of `WarpMarker.clip_tick` to clip-relative, and migrate by subtracting `clip.start_tick`. Delete marker shifting in move, paste, insert/delete/duplicate time, retime and split (only split needs to partition and rebase).
- **Tests:** the P1-3 warped split/copy fixtures from `AUDIT_FINDINGS.md`.

### 3.4 Unambiguous audio clip duration (M)
- Replace overloaded `duration_secs` with `source_window_secs` (one cycle of source) plus the existing `length_ticks` as the arrangement length. Migrate using the same heuristic now in `sanitized_with_report`, run once, then delete that repair code.
- Make `retime`, `move_audio_clip` and tempo edits cycle-aware, which closes P1-1.

### 3.5 Single source of truth for takes (M)
- The parent clip stores `active_take: usize`. Notes, path and offset become accessors over `takes[active_take]` (with an implicit single take when `takes` is empty).
- `trim_left` and slip/relink/comp operate on the take. Remove `self.takes.clear()` from `trim_left`.

### 3.6 Track kind typing (L, **optional and deferrable**)
- Introduce typed views first (`track.instrument() -> Option<&InstrumentData>` and similar) and route new code through them. Do the full `TrackContent` enum split only if guard-related bugs keep showing up after Phase 2/3. It touches nearly every file and has the worst churn-to-benefit ratio in this plan.

### 3.7 Multi-channel CLAP MIDI (S–M)
- Carry the MIDI channel through `NoteSink` into `ClapAudioNode` (notes, CC and pitch bend) instead of hardcoding 0 (`0x90`, `0xB0`, `Pckn::new(0, 0, …)`). The source is the SMF channel split and per-track input channel.

---

## Phase 4 — Project asset table; PCM out of `state_blob` (L) — *root cause #2b/#2d, #6.4, #8.2–8.3*

**Depends on:** 1.1 and 1.2, which remove the urgent perf bombs, and Phase 2, so asset edits go through the funnel.

### 4.1 Asset table (M)
- Add `Project.assets: BTreeMap<AssetId, AssetEntry { path, content_hash, frames, sample_rate, channels }>`. Clips and takes store an `AssetId` instead of `file_path: String`. The migration builds the table from existing paths.
- Relink, Collect All & Save, orphan cleanup (freeze/bounce/reverse leftovers) and `check_destination` all operate on the table. Every one of these is currently a deep tree walk.

### 4.2 Sampler/DrumRack reference samples (L)
- Add a public, versioned `daw_plugins::state::SampleRef { path, content_hash, frames }` encode/decode API. Plugin and host share it, so there's no hand-parsing.
- Sampler/DrumRack state stores `SampleRef`s. The plugin decodes on its **own loader thread** and swaps PCM into the kernel through a lock-free handoff, so changing samples needs no restart.
- The host resolves `SampleRef.path` through the asset table before `load_state`, which handles relink and Collect All.
- An **embed mode** keeps today's ODX1 PCM embedding for standalone `overdaw-clap` use in other hosts. It's also the fallback when a referenced file is missing but embedded PCM exists.

### 4.3 Migration of embedded PCM (M)
- On open, extract embedded PCM into `<project>/Media/Samples/<hash>.wav`. For an unsaved project, use the recovery cache directory and move the files on first save. Then rewrite blobs to `SampleRef`. Never delete the source until the save is atomic (`AtomicFile`).

### 4.4 Off-UI-thread I/O (M)
- Route `LoadSampleAudio` (`project_files.rs:1198`), `load_drum_pad_sample` (`device_chain.rs:1688`) and `main.rs:581` through `MediaLoader`, with pending/loaded states in the UI.
- Run Collect All on a background job with progress and cancellation.

### 4.5 `AudioBufferCache` budget (S–M)
- Add a byte budget (default: 25% of RAM, capped at 4 GiB) with LRU eviction of entries whose `Arc` strong count is 1, meaning the engine schedule doesn't hold them. Tempo renders count toward the budget.

**Acceptance:** a project with a 20 MB-sample Sampler serializes to under 100 KB of JSON. Recovery-write time stays flat in sample size. Ten slider tweaks add about 0 MB to undo memory. A project using old ODX1 PCM opens, saves, and reopens without losing audio.

---

## Phase 5 — Compiled routing graph (XL) — *root cause #4*

**Depends on:** Phase 0 goldens (mandatory) and 3.1 (stable IDs simplify node keys). Start with a one-page design note (`audit/DESIGN-routing-plan.md`).

### 5.1 `RoutingPlan` compiled off-RT (L)
- Nodes are tracks, groups, returns and master. Edges are outputs, pre/post sends and sidechain taps.
- Topologically sort with cycle detection. The UI rejects cycle-creating routing with a message. Compute per-node latency and the compensation delays needed. Swap the plan in atomically (the `PreparedSequence` pattern plus retirement).

### 5.2 Allocate on need (M)
- Delay lines live in the plan and are sized to the actual required delay; zero-latency paths get none. `TrackChannel` keeps only the per-block scratch.
- **Target:** `AudioEngine::new` under 2 MiB (0.2 counter), down from about 110 MiB.

### 5.3 Same-block sidechain and a single DSP pass (M)
- Sidechain sources are ordered before consumers in the topo order, so detection reads same-block audio (no 1-chunk lag). Taps are explicit plan nodes.
- Remove the saved/restored smoother double pass (`saved_util_trim` etc., `graph.rs:1845,2028`).

### 5.4 Nested routing (S–M)
- Allow group→group, return→group and return→return in the model and UI. The plan handles them, and validation runs at the model level.

### 5.5 Stem export via taps (M)
- `export_tracks_to_wav` renders the live plan with a tap on the requested node instead of cloning and mutating `muted`/`solo`/`sends`/`output_bus`/`dry_muted_ids`.

**Migration strategy:** run the old and new mixers side by side behind a test-only switch until every golden null-diffs at or below −120 dBFS, except the intentional sidechain-alignment fix (documented). Then delete the 3-pass path in its own commit.

---

## Phase 6 — Crate boundaries and UI structure (L, can run alongside Phase 5)

**Depends on:** Phase 2 for the UI work, and 1.2/4.2 for the plugin state APIs.

- **6.1 Curated `daw_plugins::host_api`:** named param ID constants, `eq::response_db`, `sampler::peaks(state)`, `dynamics::gain_reduction`, and the drum rack and sampler state codecs. Make everything else `pub(crate)`. Delete `device_chain.rs:2012,2077` and `by_id(4, …)`-style literals.
- **6.2 Metering extension:** replace `METER_PARAM_ID` (`framework.rs:38`) with a private CLAP extension (`"com.overdaw.meter/1"`) that exposes a typed meter snapshot (GR dB, a voice mask as `u16`). External hosts using `overdaw-clap` no longer see a fake parameter. Keep reading the old parameter for one version if older saved states depend on it (they shouldn't, since it's read-only).
- **6.3 One DSP implementation:** move the master built-in Delay/Reverb switches onto the CLAP master rack using the `daw-plugins` kernels. The migration converts the flags into `master_effects` entries. Delete `fx.rs`'s duplicate `StereoDelay`/`StereoReverb`/`StereoSvfFilter` once nothing uses them. Review `synth.rs` separately; keep it if it's the fallback instrument.
- **6.4 `DawApp` decomposition** (incremental, no behaviour change):
  - Extract `ModalStack`/`FocusManager`, which owns `popup_open_last_frame`, `dialog_keyboard_id` and escape routing.
  - Split `timeline.rs` into `timeline/{layout, hit_test, drag, paint, commands}.rs`, and `piano_roll.rs` the same way. Drag state machines emit edits through the Phase 2 funnel and never mutate directly.
- **6.5 Plugin loading off the frame:** preload bundles and do discovery off the UI thread where CLAP threading rules allow, and spread instantiate/activate across frames with a "loading" placeholder so inserting a heavy plugin doesn't freeze the window. Verify each step against the CLAP threading spec before moving it.

---

## Phase 7 — Streaming I/O and subprocess isolation (XL epics, long-term)

Each item needs a short design note before starting.

- **7.1 Streaming recording:** RT → `rtrb` → writer thread → WAV on disk, patching the header every N seconds so a crash leaves a recoverable file. Restructure `RecordSession` as `Vec<TrackRecorder>` (which removes the `extra_audio` special-casing and the final-drain bug) and make `unsaved_take` a `Vec`.
- **7.2 Streaming export:** two-pass normalization through a temp f32 WAV, and streaming FLAC encoding with no full-file `Vec<i32>` or in-memory sink.
- **7.3 Worker IPC:**
  - Add a lightweight `overdaw-worker` binary target with no eframe.
  - Replace the `progress.txt`/`cancel.flag` polling with JSON-lines over stdin/stdout. A closed pipe means the parent died, so the worker exits.
  - Stage stem export into a sibling directory and swap it in with a single rename, keeping the old directory until the swap succeeds.
- **7.4 Live plugin crash isolation:** as an interim step, add a pre-mount probe (instantiate, activate and process one block in the worker before the first live mount of an unknown plugin; remember the result per plugin version). The end state is out-of-process hosting with shared-memory audio, which is a separate project.

---

## Dependency summary

```
Phase 0 ──► Phase 1 (1.1…1.8, independent)
              │
              ├─1.1──► Phase 2 (edit funnel) ──► Phase 3 (stable IDs, model) ──► Phase 5 (routing DAG)
              │                     │                                   ▲
              └─1.2──► Phase 4 (assets) ◄──────┘                         Phase 0 goldens
                                    Phase 6 (boundaries/UI) ◄── Phase 2, 1.2/4.2
                                    Phase 7 (I/O epics) — independent, after Phase 2
```

## Open decisions (defaults if nobody objects)

1. **Control block size:** 128 frames, confirmed with benchmark 0.3 (1.5).
2. **Track enum split (3.6):** deferred; typed views only.
3. **Master built-in Delay/Reverb (6.3):** migrate to the CLAP master rack and remove the switches.
4. **Sample storage default (4.2):** reference files in `Media/`, with embed as an opt-in export option for standalone `overdaw-clap` presets.
5. **Phase 5 parity bar:** −120 dBFS null on all goldens except documented intentional fixes.
