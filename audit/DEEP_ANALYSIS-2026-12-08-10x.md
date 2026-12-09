# OverDAW Deep Analysis — 2026-12-08 — Independent 10-Agent Audit

> **Consolidated 2026-12-09:** Part II reproduces the ten subagent reports in full; the original per-agent files were removed after merging. Git history retains the pre-consolidation copies.

- **Mode / scope:** `full` (checklists 1–9), all five crates, workspace manifests, CI, scripts, packaging. Ten delegates were spawned with disjoint lanes covering every tracked source file; the parent re-read every P0/P1 path and ran the build gate.
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` — “Review fixes: contain status pill width, viewport-based dialog scroll heights”, branch `polish/m3-ui-followups`. No tracked modifications; untracked at start: `.opencode/`, three older `DEEP_ANALYSIS-2026-12-08*.md`, plus this audit's artifacts.
- **Commands run (parent):**
  - `cargo fmt --all -- --check` → exit 0.
  - `cargo clippy --workspace --all-targets --locked -- -D warnings` → exit 0.
  - `cargo test --workspace --locked` → exit 0: **215 passed, 1 ignored** (daw-core 56; daw-engine 80 + 1 ignored device test `audio_input.rs:465`; daw-plugins 12; daw-ui 67; overdaw-clap 0).
  - `cargo check -p daw-engine --all-features --locked` → exit 0; `cargo clippy -p daw-engine --all-features --all-targets --locked -- -D warnings` → exit 0.
  - `metrics.ps1` → failed on Linux (`Path` null at the per-crate size step); a read-only bash equivalent was used and is appended.
- **Metrics:** appended; counts are leads, not findings.

## Coverage and method

Ten delegates were spawned with disjoint lanes; each read every file in its lane from the first line to the last, and cross-read call-path files where reachability required it. The lanes together cover all 60 tracked `.rs` files, the six manifests, CI, scripts and packaging assets; high-risk files (`graph.rs`, `clap_host.rs`, `model.rs`, `main.rs`, `recording.rs`, `project_files.rs`, `timeline.rs`, `piano_roll.rs`) were read by two or more agents. This is not ten independent full-tree reads (47k lines do not fit one context); it is one full read per file plus overlapping verification of every risky path. The parent re-read every P0/P1 cited below.

| Agent | Lane | Primary files read in full | Reported headings (P0/P1/P2/P3) |
|---|---|---|---|
| A1 | core model / persistence / undo | `model.rs` 3166, `history.rs`, `file_io.rs`, `lib.rs`, core manifest | 0/1/5/3 |
| A2 | core timing / tempo / SMF / commands | `time.rs`, `tempo.rs`, `intervals.rs`, `midi.rs`, `command.rs`, `shared.rs`, manifest | 0/0/3/7 |
| A3 | engine RT callback / graph / sequencer | `host.rs`, `graph.rs` 3287, `sequencer.rs` 1278, `lib.rs`, manifest | 0/2/7/7 |
| A4 | engine CLAP host / tempo render | `clap_host.rs` 3028, `tempo_clip.rs`, manifest | 0/0/5/11 |
| A5 | engine DSP / recording / audio files / export | `synth.rs`, `fx.rs`, `audio_input.rs`, `audio_file.rs`, `audio_edit.rs`, `export.rs`, `metronome.rs`, `midi_in.rs`, manifest | 0/1/5/7 |
| A6 | built-in plugins / standalone CLAP | all nine `daw-plugins` sources + manifest, `overdaw-clap` | 0/0/3/7 |
| A7 | UI arrangement / timeline / clip ops | `timeline.rs` 5650, `clip_edit.rs`, `clip_process.rs`, `capture.rs`, `media.rs`, `tempo_lane.rs`, `track_render.rs` | 1/1/6/8 |
| A8 | UI piano roll / clipboard / inspector / mixer | `piano_roll.rs` 3441, `clipboard.rs`, `track_inspector.rs`, `mixer.rs` 1682 | 0/0/6/8 |
| A9 | UI app lifecycle / recording / project files | `main.rs` 3024, `project_files.rs`, `recording.rs`, `transport.rs` + 7 small modules | 0/1/5/4 |
| A10 | presentation / build / CI + prior-audit verification | `theme.rs` 2835, `clap_ui.rs`, `clap_sync.rs`, `plugin_worker.rs`, manifests, CI, scripts, assets | 0/0/10/4 |

The concurrent `audit/2026-12-08/` ten-lens artifact set and its `DEEP_ANALYSIS-2026-12-08-10agents.md` synthesis appeared in the working tree during this audit; they were used only as a cross-check, and their findings were re-read against source where cited, not accepted as primary evidence. Neither file was overwritten. Per-agent reports for this audit are reproduced in full in Part II of this file.

## Executive summary

The first-party audio callback is allocation/lock-free, the core tick/tempo/PDC math is tested and numerically sound, and project/export writes are atomic. The risk is concentrated in **the live take**, **CLAP lifecycle/trust**, and **untrusted-input/persistence boundaries**.

Top 3 risks: (1) an in-progress recording is invisible to every project guard, the close path and undo/redo, and the take is RAM-only and written non-atomically — ordinary clicks or a disk-full Stop can destroy a performance; (2) project/audio/MIDI load paths silently truncate or partially decode content, with no schema version or drop report; (3) live third-party CLAP runs in-process, its GUI/parameter calls have no unwinding barrier, and teardown stops/deactivates nodes on the UI thread.

**Single most important next fix:** make `recording.session.is_some()` part of every project-replacement/close/undo guard and stage the take through `AtomicFile` with retry. One predicate family plus one write path removes the only silent full-performance loss reachable by ordinary clicks.

Confidence key: **Verified** = the parent re-read the full cited path; **Likely** = deterministic static path but audible/device outcome unmeasured; **Unknown** = needs a listen, a device, or a manual DAW run.

---

## P0 findings

### P0-1 — A live take is invisible to every project guard, the window-close path and undo/redo; guard-Save discards it

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards only `is_dirty || gesture_in_progress`), `:325-340` (window-close guard: same plus export), `:253` (`replace_project` sets `recording.session = None`), `:275-323` (`finish_save` never finishes the take); `crates/daw-ui/src/main.rs:881-936` (undo/redo/history-jump have no session check); `crates/daw-ui/src/recording.rs:32-48` (the take exists only in `RecordSession`), `:288-300` (record-time auto-arm does not mark dirty).
- **Confidence:** Verified — full static trace; every File ▸ New/Open/Demo/Close, palette Open, dropped `.json` and window-X path funnels through these guards (`project_files.rs:449-461`, `main.rs:1425-1453`, `command_palette.rs:228`).
- **Reachable path:** Press Record on a clean project (the default track is already armed, so nothing marks the project dirty) → File ▸ New/Open/Demo, palette Open, drop a `.json`, click the window X, or Ctrl+Z while the take runs. No prompt appears. On a dirty project the guard does prompt, but **Save** writes the pre-take project and then applies the action, dropping the session anyway.
- **Impact:** Unrecoverable loss of the entire performance — minutes of audio, every captured MIDI note — through the exact dialogs meant to protect unsaved work. Audio may leave an orphan WAV only if the take happens to finish after the swap; MIDI is simply gone.
- **Severity note:** A5, A9 and A10 rate this P1; retained as P0 under the skill's data-loss definition.
- **Fix direction:** Add `recording.session.is_some()` to both guard predicates. Guard-Save must finish-and-snapshot the take first through the existing `main.rs:1282-1294` pattern; Discard must call `finish_recording(ui_time, false)` explicitly. Refuse undo/redo/jump while a session is live (status message) or finish it first. Prove with tests: clean project + fake session → New/Close prompts and Cancel leaves the session intact; guard-Save produces a saved clip containing the take.

### P0-2 — Clip processing panics if its track is frozen while the worker runs

- **Where:** `crates/daw-ui/src/clip_process.rs:199-214` — the staleness check `project.audio_clip(...)` passes for a frozen track (freeze retains the original `audio_clips`, `model.rs:516/582-588`), then `audio_clip_mut(...).expect("checked clip")` returns `None` because `audio_clip_mut` filters frozen tracks (`model.rs:1665-1672`). Freeze is not blocked by a running clip-process job (`clip_process` appears only in `clip_process.rs`, `main.rs`, `timeline.rs`; not `track_render.rs`).
- **Confidence:** Verified — static trace; `track_render.rs:202-218` sets `track.frozen = Some(...)` without clearing `audio_clips`.
- **Reachable path:** Reverse/Normalize/Pitch a long clip (worker runs seconds) → freeze its track before `poll_clip_process` runs → UI thread panic.
- **Impact:** Application crash; unsaved edits since the last save/recovery are at risk.
- **Fix direction:** Treat `audio_clip_mut` returning `None` as stale (drop the temp, count it) or block Freeze while `clip_process.is_some()`. Test by freezing between request and poll.

---

## P1 findings

### P1-1 — Takes live only in RAM and are written non-atomically; a failed write loses the performance with no retry

- **Where:** `crates/daw-ui/src/recording.rs:392` (`session.take()` consumes the take before any write), `:617-721` (`finish_audio_take`), `:660-672` (racy `!path.exists()` scan feeding a truncating create), `:673-680` (write error → status + `return false`, `samples` dropped), `:690-698`/`:452-476` (finish-insert failure returns `false` with no status); `crates/daw-engine/src/audio_input.rs:388-407` (`WavWriter::create(path)` directly on the destination, no `BufWriter`, finalize only on success); `crates/daw-core/src/file_io.rs:29-37` (the correct `AtomicFile` pattern is available and used by project/export writes).
- **Confidence:** Verified — code trace; failure modes are disk-full/quota/permission loss, crash/kill during recording or during the Stop write. No fault injection was run.
- **Reachable path:** Record → Stop with a full disk or a recordings directory made read-only mid-take; or kill/crash/power loss at any point before Stop. A partial WAV with an unpatched header remains at a plausible take name. Crash *during* recording loses the RAM buffer entirely; recovery snapshots serialize only `Project` and only when dirty (`project_files.rs:379-397`), so they can never contain a take.
- **Impact:** 100% loss of the take. A long stereo take also costs ~1.38 GB/hour in the `Vec`, plus a second de-interleaved copy at commit (`audio_input.rs:350-356`).
- **Severity note:** A5 and A9 rate this P2 in isolation; retained as P1 because the consequence is total loss of a performance.
- **Fix direction:** Stage through `AtomicFile` with `overwrite=false` under a `BufWriter`; on failure park the PCM + destination in `RecordingState` with Retry/Save-As instead of dropping it. Stream long takes to a staging WAV once parked-retry exists. Prove with fault injection: pre-existing destination byte-identical, no partial file at the take name, retry after freeing space succeeds with identical samples.

### P1-2 — Loading a project silently truncates it and records the truncated result as clean; no schema version

- **Where:** `crates/daw-core/src/model.rs:970-1196` — `sanitized()` truncates tracks to `MAX_TRACKS` (`:971`), effects to 4 (`:1115-1119`), param lanes to 8 (`:1138`), drops invalid CLAP configs (`:1108-1118`), clears return clips/audio/frozen/instrument/sends (`:1140-1165`), and returns no report. `Project` has no schema-version field (`model.rs:829-850`); fields added across this tree's known history do have `#[serde(default)]` (A1), but a future rename/type change will be a hard load failure and unknown fields are silently dropped on save. `replace_project` records the loaded result as clean (`project_files.rs:249-251`).
- **Confidence:** Verified (A10/prior; parent re-read the truncation and clean-state path).
- **Reachable path:** Open a project saved by a higher-ceiling build, a foreign/hand-edited JSON, or any project over the current limits. Content disappears with no warning; the next save makes it permanent. Unknown enum variants fail the whole load; unknown fields are silently dropped.
- **Impact:** Silent, permanent arrangement loss on a routine Open. If over-limit/foreign projects are in the supported migration path, treat this as P0.
- **Severity note:** A1 rates the truncation path P3 and A10 rates it P1; retained as P1 while forward-version projects are supported.
- **Fix direction:** `sanitized()` returns a drop report; surface counts in the Open status and mark the loaded project dirty; add a `version` field (default 1, warn when newer) and complete serde defaults. Test: 17-track JSON loads with warning + dirty flag.

### P1-3 — Hardware All-Notes-Off and sustain never reach CLAP instruments correctly; built-ins ignore CC64

- **Where:** `crates/daw-engine/src/graph.rs:1199-1212` (hardware `AllNotesOff` only clears the built-in synth damper and held *live* notes — no CLAP choke/CC64), contrast UI panic `graph.rs:1231-1234` → `queue_all_notes_off` (`clap_host.rs:1398-1418`, choke + CC64-up, MIDI dialect only). CC64-down is forwarded to the **armed** track only (`graph.rs:1178-1189`) while note-offs route to the originating track (`graph.rs:1167-1176`). The built-in framework handles only CC120/123 (`framework.rs:553-566`), while the built-in synth sustains via its own damper.
- **Confidence:** Verified code; audible outcome Likely.
- **Reachable path:** Pedal-latched note in a third-party instrument → hardware CC120/CC123/System Reset (`midi_in.rs:58/82`) → latched voices ring until pedal-up. Arm-switch between note-on and pedal-down misroutes sustain. On FM Keys/Drums, sustain simply does nothing.
- **Impact:** The emergency stop fails for exactly the stuck-note cases users panic about; mounting FM Keys breaks a working sustain workflow.
- **Fix direction:** On hardware All-Notes-Off, send per-instrument latched note-offs + CC64=0 *without* choke (sequencer notes must survive); broadcast CC64-down to tracks holding live notes; add a framework damper latch. Test: CC64 + key-up + hardware CC123 → silence, sequenced drone unaffected.

### P1-4 — Live third-party CLAP is trusted on both threads: in-process load/process, no unwinding barrier, teardown on the UI thread, silent process failure

- **Where:** `crates/daw-engine/src/clap_host.rs:752` (`unsafe { PluginEntry::load(&path) }`), `:1525-1545` (`ensure_processing_started()`/`process()` from the callback via `graph.rs:991` ← `host.rs:279`); no `catch_unwind` anywhere in the workspace; `start_failed` latches at `:1529` and is never reset or surfaced; `log_issue_count` (`:493`) has no callers. GUI/param calls run directly on the UI thread (`clap_ui.rs:451-461/517-525`, `clap_host.rs:950-967/1034-1050/1093-1096`). On device switch/quit, `main.rs:623-632` drops `audio_host` and the callback-owned nodes; clack-host's `PluginInstanceInner::drop` calls `deactivate_with` → `stop_processing` on whichever thread drops the instance (UI), violating CLAP's audio-thread requirement (`clap_host.rs:1582-1596`).
- **Confidence:** Verified mechanism; crash/hang likelihood depends on the plug-in.
- **Reachable path:** Mount any external `.clap` → start/process/stop execute on the CPAL thread; a native C/C++ segfault/hang kills or wedges the DAW. A Rust panic in a `clack-plugin`-built plug-in is caught by clack-plugin and returned as `CLAP_PROCESS_ERROR`, then `.ok()`ed away, leaving a permanent dry passthrough or silent instrument (and a wrong export). Clicking Parameters/Window calls third-party GUI/param code with no unwind barrier. Switching device or quitting stops/deactivates live nodes on the UI thread.
- **Impact:** One buggy plug-in can lose unsaved edits, freeze playback, crash the UI thread, or render a silently wrong export; built-ins tolerate the teardown path, so manual testing can look clean.
- **Severity note:** A4 rates the silent-failure path P2 and teardown P3; A3 and A10 rate the lifecycle P1. Retained as P1.
- **Fix direction:** Interim: `catch_unwind` around process/start/stop and GUI/param entry points → node silent + rack badge; surface `start_failed`/`log_issue_count`; make export fail with a clear error if a mounted node faulted; before dropping the stream, retire every node through the audio thread (`SetNode{None}` + drain `clap_garbage_rx`) and only then deactivate on the UI thread. Long-term out-of-process hosting is a separate project (scan/export already isolate).

### P1-5 — Clip-processing jobs survive project replacement and can edit the newly opened project
- **Where:** `crates/daw-ui/src/clip_process.rs:119-170` (job captures `origin`, starts a thread), `:173-235` (poll has only clip-equality staleness); `project_files.rs:232-265` resets `media_loader`/`track_render` but not `clip_process`. `main.rs:212/1309`.
- **Confidence:** Verified missing cancellation; wrong-project apply is deterministic when the reopened project has the same clip id/fields.
- **Reachable path:** Start Reverse/Normalize/Pitch on an audio clip → File ▸ Open the same project (or a copy saved before the edit). `replace_project` swaps the project but leaves `clip_process = Some`; when the worker finishes, `poll_clip_process` sees the matching clip in the *new* project and assigns the old project's new WAV path, resets offset/duration, records an undo snapshot in the new project and marks it dirty. The WAV was reserved under the old project's recordings folder.
- **Impact:** An abandoned edit silently lands on a freshly opened project; new audio edits are blocked with “An audio edit is already running” until it finishes. Undoable but completely unexpected.
- **Severity note:** A7 rates this P1.
- **Fix direction:** Add a project-generation/session guard like `MediaLoader`'s (`media.rs:31/69-74`), or set `clip_process = None` in `replace_project`; carry the generation into the job and compare on completion. Test: start a job, replace the project, send a matching output, assert the new project is untouched.

### P1-6 — CLAP channel layout mishandled: mono/two-mono-port plug-ins collapse stereo or lose a channel; sidechain is silent
- **Where:** `crates/daw-engine/src/clap_host.rs:1489-1498` fills only the first input port; `:1552-1564` reads only the first output port and duplicates a single channel to both outputs; `:1608-1637` accepts any 1–8-channel layout without a main-port map. Built-ins use one stereo port, so the default app hides it.
- **Confidence:** Verified construction; how many installed third-party plug-ins use mono/multi-mono layouts is Unknown.
- **Reachable path:** Mount a valid CLAP effect whose main audio is a mono port, or stereo exposed as two 1-channel ports. A mono effect gets L on its only input and its output is copied to L/R — the right input is lost; two mono ports never fill port 1 and port 0 is duplicated; a sidechain input port is permanently zero.
- **Impact:** Wrong audio with no warning — stereo material becomes mono/left-only, mono effects collapse the image, sidechain never ducks. The output is finite and plausible, so meters don't reveal it.
- **Severity note:** A3 rates this P1.
- **Fix direction:** Build an explicit channel map at activation: flatten main input ports to L/R (one 2-channel port, or two 1-channel ports), flatten main output ports to L/R, fill/read all mapped channels; route auxiliary ports explicitly or reject unsupported layouts with a clear mount-time error. Add test plug-ins with 1ch, 2×1ch, 1×2ch and 4ch mains.

---

## P2 findings (grouped by subsystem)

### P2-1 — CLAP tail is collected but never used; export cuts reverb/delay tails
`clap_host.rs:457/505` stores `PluginTail`, `:635-647` sets an unread `tail_changed`; export uses only `tail_secs`, clamped 0–10 s (`export.rs:286-291`). Built-in Reverb/Delay register no `PluginTail` at all (`framework.rs:233-241`). Numeric: a 100 %-wet reverb at Size 0.9 has RT60 ≈ 5.15 s; the default 1.5 s export tail cuts it at ≈ −17.5 dB (Size 1.0 ≈ −7.2 dB). Freeze includes the default 1.5 s tail in its clip length (`track_render.rs:115-122/193-218`). Fix: consume `PluginTail` as `max(config.tail_secs, reported)`, implement it in Reverb/Delay, and exclude export tail from freeze length. *Confidence: Verified; audibility Likely.*

### P2-2 — CLAP event/held-note caps drop notes and automation silently; dropped params stick
`CLAP_EVENT_CAPACITY = 256` (`clap_host.rs:42`), `held_seq_notes: [..; 64]` (`:1139`); `push_param_event` failure is discarded (`:1284-1291`) while `graph.rs:438-448` marks the automation value “sent” before queuing, so a dropped value sticks until it changes again. Fix: mark sent only after a successful queue; add drop counters/telemetry; coalesce/replace param events or reserve note-off slots. *Confidence: mechanism Verified; audibility Likely.*

### P2-3 — CLAP parameter moves serialise the whole plug-in state every frame; instantiation/state restore runs on the UI thread
`clap_host.rs:1271-1276` sets `param_pending`, `:1420-1425` sets `params_applied`, `clap_sync.rs:50-56/116-152` snapshots the full `save_state()` on the next UI frame and once per frame during a knob drag. A 2 MB state at 60 fps is ~120 MB/s of serialisation + allocation. Separately, `load_from_path`/`state.load` run synchronously on the UI thread with no timeout (`clap_sync.rs:254-262/230-235`), so a slow/licence-dialog plug-in freezes the app. Fix: throttle state snapshots (250 ms + drag end/save/undo) and instantiate on a dedicated CLAP main thread with a watchdog. *Confidence: Verified code; impact Likely.*

### P2-4 — BPM drag re-renders follow-tempo clips per frame; failed tempo renders cache forever; PDC changes/seek blank delay lines
`main.rs:1879-1883` calls `retime_audio_for_tempo` + `sync_audio_clips_to_engine` every frame of a BPM drag; `media.rs:111-131` requests a full-clip spectral stretch after every reply, so a 4-minute stereo clip (~11.5 M frames) can queue 14 s renders back-to-back and play a stale/mistimed buffer for seconds after the drag. A failed render is cached as `Err` forever (`audio_file.rs:294-304/316-323/469-489`), so the clip silently disappears from playback. Any latency change/seek resets `CompensationDelay` to silence for up to the new delay (`fx.rs:26-48`, `graph.rs:328-335`); with a 4096-sample (85 ms) plug-in that is an audible gap on every seek. Fix: debounce tempo renders to drag end, make failed renders retryable, crossfade/short-prime compensation on change/seek. *Confidence: Verified code; magnitudes Likely.*

### P2-5 — Built-in Delay ping-pong omits the left channel from the right delay line
`delay.rs:108-109`: `input_r = dry_r * (1 - cross*0.5)` lacks `+ dry_l * cross*0.5`. For a centred mono source at the default cross=0.5 the right line writes 0.75 vs left 1.0 (−2.5 dB); at cross=1.0 it is 0.5 vs 1.0 (−6 dB), and a hard-left source writes 0 into the right line. Fix: add the cross term; test centred and hard-left impulses at cross 0/0.5/1. *Confidence: Verified arithmetic.*

### P2-6 — GM drum map silently drops keys 54, 58, 60–87
`drums.rs:64-83` maps only 12 pieces and returns `None` for the rest; `note_on` ignores unmapped keys (`:333-337`). Tambourine, vibraslap, bongos, congas, timbales, agogo, cabasa, woodblocks, cuica, maracas, shaker, jingle bell, bell tree, castanets and triangles are silent, while the test claims full GM coverage (it iterates 20 keys). Fix: map the missing keys or document/expose the supported set; test 35..=87. *Confidence: Verified.*

### P2-7 — SMF import/export is note-only and re-bars non-4/4 content; tempo adoption is state-dependent
`midi.rs:108-136` drops CC (including sustain), pitch-bend, program, aftertouch and channel identity; export emits only notes/name and the project meter (`:193-209`). Import ignores `TimeSignature`, so a 3/4 bar (2,880 ticks) is rounded to a 4/4 3,840-tick clip, adding 960 ticks of silence per bar. Tempo adoption (`model.rs:1550-1563`) only checks `track.clips` notes, not audio clips: importing a 140 BPM file into an audio-only 90 BPM project retimes the audio and jumps the grid, while adding one MIDI note blocks the same adoption. Fix: persist CC/bend/program/channel, parse and adopt meter under the same rule, define one tempo-adoption policy, and round-trip test 3/4/6/8 plus CC/bend. *Confidence: Verified.*

### P2-8 — Export has no watchdog/progress and stale overwrite consent
`plugin_worker.rs:130-151` passes `timeout: None`; `:153-172` `render_track` passes `cancel: None`; `project_files.rs:331-339` cancels window close while exporting, and `:925-941` shows only an indeterminate spinner. A hung plug-in makes export never finish and the app refuse to close. The export destination/overwrite consent is captured at pick time and can go stale after the path is adjusted (`project_files.rs:349-354`). Fix: scan-style deadline + heartbeat/progress and an explicit “cancel export and close” path. *Confidence: Verified code; hang Likely.*

### P2-9 — Recovery, scan blacklist, installer and CI safety gaps
Recovery dialog shows no project name/origin/time and only offers the newest snapshot (`project_files.rs:100-104/152-168/545-575`); Discard deletes it permanently. A single transient scan failure blacklists a plug-in by `(path, mtime)` with no UI/clear/rescan path (`plugin_worker.rs:196-213`). Scan seeds built-ins then appends disk entries with no ID dedup (`:188-220`), so installing the repo's own `OverDAW.clap` duplicates every built-in. `install-free-clap-plugins.ps1:77-78` deletes the destination before copying and `:90-92` runs downloaded installers without an exit-code check or checksum. CI builds only default features on Ubuntu/Windows; ASIO/JACK/pipewire/realtime, macOS and the release `.clap` bundle are never compiled (`ci.yml:16-32`). Fix: identify/prune recovery snapshots, add rescan-all/clear-failures, dedup by ID, stage copies and verify checksums/exit codes, add feature/macOS/bundle CI jobs. *Confidence: Verified config/code; DPI/CI runtime Unknown.*

### P2-10 — UI focus/DPI: stale Mixer focus, CLAP arrow double-dispatch, Shortcuts window overflow, positional automation lanes
`replace_project` sets `bottom_tab` but not `editor_focus` (`project_files.rs:232-264`), and the in-frame fix (`main.rs:2006-2012`) misses picker/drop/guard replacements, so editor shortcuts stay dead until a pane is clicked. The timeline raw-scans arrows (`timeline.rs:2879-2888`) while a keyboard-focused, late-drawn CLAP parameter window consumes them (`main.rs:2496`), so with Arrangement focus a clip selection moves while the plug-in slider nudges; with Piano Roll focus the slider is starved. The Shortcuts window is centered/non-resizable with a 3-column grid and no horizontal scroll (`main.rs:1192-1228`), likely wider than a 960×600 viewport at 125–150%. `AutoParam::Plugin(index)` is positional (`timeline.rs:49-53`), so removing/reordering an insert makes a visible lane point at a different parameter (`clap_ui.rs:404-447`, `model.rs:646-654`). Fix: reset focus on replace, replace raw scans with consume/focus-ownership checks, make Shortcuts responsive, store `(slot,param_id)` not an index. *Confidence: Verified static; DPI Likely.*

### P2-11 — Unbounded callback drains and per-event sub-chunking; per-frame whole-project work
`graph.rs:1149/1218/1416` drains command/MIDI/CLAP rings with `while pop()` (512 slots) and `sequencer.rs:438-491` splits rendering at every note event, re-running fixed graph/CLAP costs per tiny chunk; a project/device switch or dense MIDI can overrun small buffers. On the UI thread, the inspector rack drains/rebuilds every frame (`clap_ui.rs:92/138/395`; `Arc::make_mut` deep-clones shared tracks), undo/redo labels are rebuilt twice per frame (`main.rs:1611-1640`), the track inspector clones the entire discovered CLAP plug-in list every frame (A8 P3-6), every frame of a MIDI note/velocity drag rebuilds the entire project sequence and swaps a new `PreparedSequence` (`piano_roll.rs:1811/1828/1890`, `main.rs:717-720`), and large note selections are quadratic per frame in paint, status summary and edit application (`Vec::contains` patterns). History keeps 100 snapshots with no byte budget; decoded/tempo caches have no total budget. Fix: budget drains/lifecycle ops per block, coalesce event gaps, cache project-derived labels/racks, batch note edits, add byte budgets. *Confidence: mechanisms Verified; magnitudes unmeasured.*

### P2-12 — DSP hygiene and `sanitize_sample` divergence
Built-in Chorus never sanitises/clamps and recirculates feedback (`chorus.rs:95-99`); Compressor's `gain_to_db` uses `gain.max(1e-9)`, so a NaN sample does not poison its detector (`compressor.rs:83-95`); Reverb can blow up on huge finite input; Drums Level/Drive, Chorus Width, Reverb Pre-delay are unsmoothed (zipper/click); no FTZ/DAZ anywhere, so Delay/FmKeys/Chorus tails run denormal arithmetic. In-app ingress is narrow (decoded audio clamps ±16 `audio_file.rs:226-232`, capture ±1, CLAP non-finite zeroed), so this is **P2 for the standalone `.clap`** and P3 in-app. Separately, CLAP output only zeros non-finite samples but passes huge finite values (`clap_host.rs:1665-1666`), while decoded audio clamps ±16; the master soft clip is after downstream effects, so a huge finite plug-in output can poison later delays/reverbs. Fix: sanitise/clamp at every plug-in boundary, unify the clamp, smooth the three controls, flush denormals. *Confidence: Verified code; audibility Likely.*

### P2-13 — Automation, save-mid-gesture, missing media and project-path seams
A manual CLAP param edit on a Read lane is re-applied within one chunk and the lane is never switched Off (`graph.rs:1455-1466`, `clap_ui.rs:727-746`); there is no Touch/Write. `finish_save` clears `gesture_in_progress` without `history.end_gesture` (`project_files.rs:308`), so the next drag merges two gestures; undo/redo during a drag also drops `gesture_start` (`history.rs:101-114`), making a committed value unreachable. Clipboard decode is raw serde (`clipboard.rs:52-55`); `paste_clips` does unchecked `top + entry.track_offset` (`:209`, debug panic/release wrap), pushes clips that bypass every model clamp (`:218-233`), and `paste_notes` can overflow `end.div_ceil(bar) * bar` (`:356`); a zero-duration pasted note underflows `trim_left` (`model.rs:317`). Missing-media/decode failures are cached and not revalidated; a settings tweak can reset the actionable MissingMedia state. `finish_save` relativises CLAP bundle paths under the project folder (`project_files.rs:278-298`), but the loader requires bundles inside CLAP search paths (`clap_host.rs:742-751`), so reopened projects silently fail to mount. The input-device list is latched forever after a backend switch (`audio_settings.rs:112-116`; `main.rs:658` refreshes outputs only). Fix: switch the lane Off on manual edit or add Touch/Write; end the gesture on save and fold it into undo/redo; validate/sanitize clipboard data with checked arithmetic; revalidate/relocate missing media; keep bundles absolute or extend the trust gate; reset the input list on backend change. *Confidence: Verified code.*

### P2-14 — Audio clip playback and input monitoring decimate without an anti-alias filter
`graph.rs:1624-1657` advances the source by `ratio = buffer.sample_rate / eng_sr` and reads with Hermite interpolation but no prefilter; `audio_input.rs:305-326` (MonitorFeed) does linear interpolation with no low-pass. A 96 kHz source tone at 30 kHz played at 48 kHz folds to |30−48| = **18 kHz at full level**; a 48 kHz clip in a 44.1 kHz export folds 23 kHz to ~21.1 kHz. 96 kHz recordings and monitoring are a common configuration, so this is audible grit/whistle, not a theoretical edge. Fix: low-pass before decimation (polyphase/half-band SRC, or at least a 2-pole Butterworth at 0.45 × output Nyquist), or store a rate-converted copy at the engine rate on import. Test a 30 kHz tone in 96 kHz media at 48 kHz engine. *Confidence: Verified mechanism; audibility certain from sampling theory, ear check pending.*

### P2-15 — Recording alignment is anchored to a wall-clock heuristic; the default take sits late by block + PDC
`recording.rs:920-934` subtracts `block_frames` and `output_latency_frames` from the heard tick, but the take is anchored at `start_tick = transport.playhead_tick` (`:364/374`) and the count-in transition happens one or more UI frames after the engine starts. With a 512-frame block (10.7 ms) and a 1024-frame PDC plug-in (21.3 ms), L ≈ 32 ms; a 60 fps transition adds 0–16.7 ms of jitter that the constant `offset_ms` cannot remove. An uncalibrated default take is ~30–50 ms late against the click/grid. Fix: anchor input frames with an absolute captured-frame counter and the telemetry playback-start sample, subtract the known engine latency automatically, leave `offset_ms` for ADC/DAC round-trip; add a loopback test. *Confidence: Likely (static derivation; needs loopback).*

### P2-16 — The “at least one instrument track” invariant is not enforced
`delete_track` only checks `tracks.len() <= 1` (`model.rs:1530-1545`) and `sanitized` only repairs an empty list (`:970-997`), so deleting the last instrument while a return exists (2 tracks, delete enabled) leaves a project containing only a return bus; it can be saved and reopened, and no track accepts clips. Fix: refuse deleting the last non-return track, insert a default instrument when all tracks are returns, and change the UI delete-enabled condition to “at least one instrument remains.” *Confidence: Verified.*

### P2-17 — Freeze is not tempo-safe: any tempo/BPM edit retimes the frozen render and desynchronises it from the MIDI arrangement
`track_render.rs:202-218` stores the render as `AudioClip { follow_tempo: false, duration_secs: Some(duration), .. }`; `retime_audio_for_tempo` includes `track.frozen` (`model.rs:879-894`) and `AudioClip::retime` preserves the seconds, so freezing 4 bars at 120 BPM (8.000 s, 15,360 ticks) and dragging BPM to 60 shrinks the frozen clip to 7,680 ticks (2 bars) while the MIDI stays 4 bars; the frozen track falls silent from bar 3. At 240 BPM it stretches to 8 bars. Fix: set `follow_tempo: true` on the frozen clip or mark the frozen track stale on tempo changes and require re-render/unfreeze. Test frozen vs unfrozen playback at two BPMs. *Confidence: Verified arithmetic; audible drift Likely.*

### P2-18 — A non-finite CLAP parameter range can make every save unloadable
`clap_ui.rs:611-617` builds `ParamLane.min/max` from `p.min_value/p.max_value`; `clap_host.rs:1034-1071` copies plugin-reported ranges with no finite check. `serde_json` serialises NaN/±Infinity as `null`, and the loader rejects `null` for `f64` before `sanitized()` can drop the lane. A buggy/malicious plugin reporting `NaN` for an automated parameter therefore makes the next project save and recovery snapshot unreadable. Fix: validate `min/max` (`is_finite`, `max >= min`, sane magnitude) when creating the lane and before serialisation; test a save→load round-trip with NaN/Inf lanes. *Confidence: Likely (serialization behaviour verified; needs a plugin reporting a non-finite range).*

### P2-19 — Architecture/test boundary debt
`daw-engine` exposes every module and the UI reaches internals directly (`lib.rs:5-17`); `clack-extensions` is version-pinned locally instead of via the workspace (`daw-plugins/Cargo.toml:10`); `metrics.ps1` is Windows-path-only and fails on Linux. Zero tests in `host.rs`, `plugin_worker.rs`, `clap_sync.rs`, `keyboard_input.rs`, `audio_settings.rs`, `media.rs`, `tempo_lane.rs`, `track_inspector.rs`, `status_bar.rs`, `capture.rs`, `command_palette.rs`, `midi_input.rs`, `overdaw-clap`. Fix: add a facade, pin the workspace dep, port metrics to portable paths, and add the named tests. *Confidence: Verified.*

---

### P2-20 — The PDC cap warning is backwards: an over-long chain plays late, not early, and export stays misaligned
`MAX_PLUGIN_LATENCY = 65_536` (`clap_host.rs:45`), `MAX_CHAIN_LATENCY = 131_072` (`graph.rs:49`); `latencies()` clamps the max, but an instrument + 4 effects can legally total 327,680 samples. The over-long track's output arrives at its true 180,000-sample latency while every other track is padded to 131,072 — so it plays **48,928 samples late** (1.019 s at 48 kHz), not early. `main.rs:1267-1278` warns “that track plays early”; export uses the clamped 131,072 and silently misaligns. Fix: size the cap for the worst legal chain, or refuse/report an uncompensable chain and refuse export; correct the message direction. *Confidence: Verified math; occurrence Unknown.*

### P2-21 — A lost/erroring output stream is not detected; the DAW looks “playing” but is silent
`host.rs:282-284` only increments `error_count`; the UI shows it inside collapsed Engine Diagnostics (`audio_settings.rs:242-246`). `transport.rs:116-129` keeps overwriting `playing` from the last telemetry snapshot, so after a device unplug/driver stop the transport/meters freeze in the playing state and `SetPlayingAcknowledged` goes into a ring nobody drains. Fix: detect non-advancing `published_at_ns`/`sample_position` or a rising error count, stop the transport locally, show a persistent “Audio device lost” banner with Reconnect, and store the last `cpal::StreamError` string. *Confidence: Likely (code path + cpal source; needs unplug test).*

### P2-22 — “Normalize” ignores clip gain, so the audible peak is not 0 dBFS and can still clip
`clip_process.rs:29-32/210-218` normalizes the source window and updates only `file_path`/`offset_secs`/`duration_secs`; `clip.gain` is preserved. With gain 0.5 the audible peak is −6.02 dBFS, not 0; with gain 2.0 the normalized file clips at +6 dBFS. Fix: bake the clip gain into the rendered window, or set `gain = 1.0` in the same undo step, or change the menu text to “normalize the source (clip gain still applies)”. Test effective peak for gain 0.5/1.0/2.0. *Confidence: Verified.*

### P2-23 — Track-header controls overflow the fixed gutter at narrow widths / high UI zoom
`timeline.rs:627` clamps the gutter to 144–190 px; the R/In/M/S/A row needs ~171 px, so at the 800×480 minimum or ~640 logical points (960×600 at 150%) the last `A`/part of `S` is pushed into the lane and covered by the lane background. The existing regression test only covers compact rows at 960 width. Fix: make the button row adaptive/icon-only below a measured width, or compute `compact_rows` from width as well as height; add a layout test at 800×480 and 640 logical points. *Confidence: Likely (width arithmetic; no GUI run).*


### P2-24 — Stateless CLAP plug-ins lose parameter edits on reload/undo; GUI edits bypass history; save errors are swallowed

- **Where:** `crates/daw-engine/src/clap_host.rs:850-863` (`save_state` returns `Ok(empty)` when the plug-in has no `state` extension); `crates/daw-core/src/model.rs:451-467` (config stores only the opaque blob); `crates/daw-ui/src/clap_ui.rs:727-746` (param edits record a project snapshot; native GUI edits are invisible); `crates/daw-ui/src/clap_sync.rs:142-152` (`let Ok(blob)` ignores `save_state` errors).
- **Confidence:** Verified static paths; built-in plug-ins implement state and are clean (A6/A4), so this is third-party scope.
- **Reachable path:** Mount a plug-in without CLAP state → edit parameters → save/reload, or Undo/Redo: the blob is empty, so the host cannot restore the sound. Edit in the plug-in's native window: no history entry is recorded. Save with a failing `save_state`: the project reports success with a stale blob.
- **Impact:** Silent loss of sound design and undo correctness; user sees “saved” but the plug-in reloads at defaults.
- **Fix direction:** Persist parameter values host-side when the state extension is absent; route native-GUI edits through a snapshot/gesture; surface `save_state` errors at Save time. Test with a mock stateless plug-in: edit → save → reload → values match; edit → undo → values revert.


### P2-25 — Relative media can silently bind the wrong file from the launch directory

- **Where:** `crates/daw-ui/src/project_files.rs:1122-1136` — if the project-relative path is missing but the same relative path exists under the current working directory, the CWD file wins and is absolutized into the project.
- **Confidence:** Verified.
- **Reachable path:** Open a project whose relative media is missing; launch from a directory containing a same-named relative path (common with `recordings/…` or `media/…`) → wrong file binds silently; the next save persists it.
- **Impact:** Wrong audio in the project, saved as if correct; the real media remains missing.
- **Fix direction:** Resolve only against the project folder; if absent, mark `MissingMedia` and offer Locate. Never fall back to CWD. Test with two same-named files.


### P2-26 — Untrusted ingestion has no size/count caps; decoded-audio and take memory are unbounded

- **Where:** `crates/daw-core/src/model.rs:1222-1226` (`read_to_string` whole project), `crates/daw-core/src/midi.rs:180-183` (whole SMF), `crates/daw-ui/src/project_files.rs:581-583` (whole recovery), `crates/daw-ui/src/clipboard.rs:52-55` (raw `serde_json::from_str`); `crates/daw-engine/src/audio_file.rs:150-155` (per-clip 512 MiB cap only), `:286-290/377-395` (cache prunes by project reference, no byte budget); recording takes are RAM-only (P1-1). A crafted SMF with a low PPQ can also overflow the imported clip-length multiplication (`model.rs:1576-1577`).
- **Confidence:** Verified statically; OOM threshold depends on machine/input.
- **Reachable path:** Open/paste a huge JSON/MIDI/clipboard, or load many referenced audio files; the UI thread parses/serializes with no cap. A crafted clipboard can push raw clip fields past model limits.
- **Impact:** Multi-second freezes or OOM with unsaved edits at risk; cache growth is unbounded across a session.
- **Fix direction:** File-size and count caps at every read boundary; a total cache byte budget; clamp clipboard paste through the same sanitizer. Test with oversized fixtures rejected before allocation.


### P2-27 — Truncated/corrupt audio decodes as a silently shortened clip

- **Where:** `crates/daw-engine/src/audio_file.rs:129-138` — packet `DecodeError` → `continue`, `IoError` → `break`; any non-empty prefix returns `Ok` at `:212-222` with no truncation flag.
- **Confidence:** Verified.
- **Reachable path:** Import a cut MP3/FLAC/WAV → decodes to a shorter clip with no warning; export/bounce writes the hole.
- **Impact:** Missing audio in the arrangement, mistaken for a short file; no actionable error.
- **Fix direction:** Track `truncated`/`decode_errors` in `DecodedAudio`, surface in status/MissingMedia, and refuse or warn at import. Test with a file cut at 50%.


### P2-28 — Recording drops input frames without padding and never surfaces stream errors; long takes drift

- **Where:** `crates/daw-engine/src/audio_input.rs:16/63` (4 s ring), `:155-185` (`Capture::push` drops frames when full, no silence inserted), `:211-216` (stream errors increment a counter), `:136-138` (`error_count` has no UI caller); `crates/daw-ui/src/recording.rs:635/707-712` reports dropped frames only at the end.
- **Confidence:** Verified for the splice and unread error counter; drift magnitude Likely (needs a device).
- **Reachable path:** UI stall >4 s mid-take (save/undo/render) → frames vanish and the rest of the take shifts earlier; device unplug/driver error → silent short take; long take on two independent clocks → linear drift vs the click/backing.
- **Impact:** Missing segments become timing shifts; silent short takes; audible drift on long takes.
- **Fix direction:** Pad dropped frames with silence to preserve timeline position; surface `error_count` deltas and abort/warn; anchor the recorded copy to the engine clock (or measure and warn). Test with an undrained ring and a fake clock.


### P2-29 — Holding Space, Ctrl+Z, Ctrl+T or an arrow on a focused slider triggers OS key-repeat: transport flicker, undo flooding, track spam

- **Where:** `crates/daw-ui/src/keyboard_input.rs:36` (Ctrl+T), `:48-66` (Ctrl+Z/Ctrl+Y/Ctrl+S/Space) use `consume_key`, which includes key-repeat (egui 0.38 `input_state/mod.rs:712-745`); `theme.rs:2148-2171` (focused slider arrows) and `piano_roll.rs:900` (note nudge) also use repeat-inclusive `consume_key`. The Delete/timeline paths already use repeat-proof `key_pressed_once`.
- **Confidence:** Verified mechanism.
- **Reachable path:** Hold Space → play/pause toggles at the repeat rate. Hold Ctrl+Z → multiple undos, potentially past the intended step. Hold Ctrl+T in Mixer → tracks multiply up to `MAX_TRACKS`. Hold an arrow on a focused fader/piano note → dozens of discrete undo steps, evicting real edits from the 100-entry stack.
- **Impact:** Accidental multi-step edits/history loss and a flickering transport from a common key habit.
- **Fix direction:** Central repeat-proof key API (`repeat: false` or consume once per press) for toggles/undo/nudges; treat focused-slider arrow holds as a gesture. Test: held Space produces one toggle, held Ctrl+Z one undo, held ArrowRight one undo entry.

### P2-30 — Count-in clicks ignore tempo changes ahead of the playhead
`metronome.rs:83-92` computes one `beat_samples` from the current BPM and renders fixed spacing (`:145-166`); the caller passes only `sequencer.bpm()` (`graph.rs:1255-1259`). Playback clicks correctly use per-beat `tick_to_sample` (`metronome.rs:176-187`). Numeric: 120 BPM → 24,000 frames/beat at 48 kHz; a tempo point at beat 2 to 60 BPM should put beats 3/4 at 1.5/2.5 s, actual 1.0/1.5 s. Fix: schedule count-in clicks through the tempo map like playback clicks; test a tempo point inside the count-in span. *Confidence: Verified code; audible mismatch Likely.*

### P2-31 — Loop can be re-enabled mid-take; `heard_tick` misplaces notes at the wrap
Recording start disables the engine loop (`recording.rs:349`) and transport Loop/seeks are gated, but ruler loop drags (`timeline.rs:2328-2411`, `piano_roll.rs:1948-1971`) and Ctrl+L (`timeline.rs:3167-3181`) are not. `heard_tick` (`recording.rs:922-934`) extrapolates linearly with no loop handling, so notes after a wrap land a full loop late and second-pass notes overlay first-pass ticks. Numeric: loop 0..15,360 ticks at 120 BPM/48 kHz = 0..384,000 samples; an event 200 frames after a publish at 383,900 sounds at wrapped sample 100 (tick 4), but `heard_tick` returns tick 15,364 — a 2.0 s error. Fix: gate `loop_changed` while a session is live, and/or wrap the extrapolated sample. *Confidence: Likely (needs a runtime ordering pass).*

### P2-32 — Non-history mutations leave a stale redo stack
Redo is cleared only by `record_snapshot`/`end_gesture` (`history.rs:72,96`). Bypasses: native CLAP GUI state snapshot (`clap_sync.rs:116-119`), recording auto-arm (`recording.rs:294-300`), and `ensure_valid_next_id()` inside `sync_project_to_engine` (`main.rs:796`). Edit → Undo → turn a GUI knob or press Record → Redo silently overwrites that change without a new undo step. Fix: call `discard_redo()` (or record a step) at every such site; auto-arm should set dirty/discrete like every other arm path. *Confidence: Verified code; reachability of each bypass is deterministic.*

## P3 backlog (brief)

- **SMF edge codec:** malformed/truncated SMF is partially imported because midly is built without `strict` (`midi.rs:68-73`); u28 delta truncation shifts later events (`:211-222/265-283`); tempo-only files are rejected with a misleading “empty” message; `Project::tempo_map()` rebuilds/sorts per UI frame (`tempo.rs:68-90`); `Command::SetBpm` no-ops on non-constant maps (`sequencer.rs:126-136`); non-power-of-two meters are truncated.
- **Built-in plug-in polish:** state loader applies entries incrementally and accepts empty/wrong-plugin blobs (`framework.rs:386-409`); FmKeys steals a held voice with a hard cut (`keys.rs:95-109`); NoteChoke ignores the key (`framework.rs:549`); Drums params lag one event span (`drums.rs:149-151`); only four of six plugins are checked for param IDs, and `dedup()` runs without `sort()` (`lib.rs:184-207`); macOS standalone helper is a hard error.
- **Presentation:** theme palette drift and dead M3 dialog kit (`theme.rs:1572-1618/1845`); CLAP param editor lacks double-click reset, filter survives reopen, display text lags the slider; Shortcuts window DPI (P2-10).
- **File hygiene:** `AtomicFile` does not fsync the parent directory; staging files keep 0600 permissions; orphaned render/take/staging files are never garbage-collected; bounced/processed WAVs are not GC’d.
- **Recording/MIDI edges:** pitch bend survives All Notes Off (`synth.rs:347-368`, `graph.rs:1199-1212`), so every subsequent live note stays detuned until another bend message; recorded MIDI drops CC/pitch bend (`recording.rs:774-801`); waveform peaks sum L+R and draw a flat line for anti-phase stereo (`audio_file.rs:250-257`); absurd sample-rate headers (1 Hz or 4 GHz) import as silent/tiny clips because only `== 0` is rejected (`audio_file.rs:209-211`); export loads/validates CLAP plug-ins on tracks outside the rendered range (`export.rs:328-375`).
- **Arrangement async/job hygiene:** freeze/bounce has no timeout/cancel and can orphan the child process (`track_render.rs:90-135`, `plugin_worker.rs:153-186`); rendered WAVs from undone edits are never cleaned (`clip_process.rs:203-218`, `track_render.rs:177-198`); freeze discards a render when unrelated `Track` fields (arm/CLAP blob) differ (`track_render.rs:157-172`); non-UTF-8 media paths are stored lossily (`media.rs:244/285`); return/frozen tracks leave “Clip”/“Audio…” enabled but silently fail; right-edge trim inflates clips shorter than the 60-tick minimum; F2 rename does nothing when a clip is selected; record-arm buttons stay live during a take and can move the red indicator; the recording preview is clipped at the static canvas end.
- **Engine memory/perf:** ~42 MiB of compensation/metronome buffers preallocated per engine (`graph.rs:106-108/218-236`), a 1 MiB metronome delay-line fill inside every stop/seek (`metronome.rs:95-97`), quadratic legacy `SwapSequence`/chase paths (public API only today), unbounded UI command backlogs when the engine stops draining (`engine_commands.rs`), and no device buffer-size choice.
- **CLAP/automation edges:** lane ranges are a snapshot kept across `Params::rescan`, so a plug-in update that shrinks a range leaves lanes sending out-of-spec values (built-ins self-clamp; third-party undefined); live pitch-bend/sustain are forwarded only as MIDI bytes, so CLAP-dialect-only instruments never receive them; `params.clear` is a no-op and `request_flush` is honoured only for bypassed nodes.
- **Real-time polish:** no RT thread priority in the default build (opt-in `realtime` features); `assert_no_alloc` gaps in Metronome, MonitorFeed, Capture, Compressor, framework param events, automation-active path and an oversize callback; telemetry seqlock spins without backoff; `monotonic_ns` is called 3×/callback.
- **Editor/mixer polish:** piano-roll auto-fit shrinks rows below legibility with no lower clamp; typed value boxes apply every keystroke (audible jumps, one undo per keystroke) and mixer/inspector coalescing differs; inspector track-name rename ignores Escape and can commit a blank/raw name if the track changes mid-edit; automation-aware fader plumbing exists but is unused, so mixer/inspector faders show the fallback value while a Read lane drives the audible level; small wiring/doc gaps.
- **UI consistency:** six divergent rename implementations; Inspector Escape commits while others cancel; advertised Ctrl+Shift+D dead outside Timeline; palette “Toggle volume automation” doesn’t reveal the lane; tips hidden by default; stale master clip light/meters after project replace; history is count-bounded (100) but not byte-bounded (a 16-track × 100-clip × 200-note project is ~1 GB of note data across snapshots).

## Subsystem health

| Area | Verdict | One-line basis |
|---|---|---|
| Real-time thread & engine | **At risk** | First-party callback alloc/lock-free; unbounded drains, per-event subchunks, in-process CLAP |
| Timing & tempo | **Healthy** | A2 found no P1; round-trip/loop/tempo-boundary/BPM-clamp evidence strong; SMF edge issues only |
| CLAP & built-in plugins / PDC | **At risk** | PDC single-counted + numeric tests; tail, multi-port, GUI panic, teardown, stateless state |
| Recording, export & file safety | **Broken** | P0-1/P1-1 take loss; export has no deadline; input splice/drift |
| Persistence & formats | **At risk** | Silent truncation, no version, SMF/decode fidelity, unbounded inputs |
| DSP correctness | **Healthy in-app / At risk standalone** | Kernels allocation-free and stable in-app; Delay ping-pong, GM map, NaN/denormal in standalone |
| UI focus, shortcuts & DPI | **At risk** | Key-repeat, stale focus, CLAP arrow dispatch, Shortcuts DPI; DPI Unknown |
| Undo / clipboard / automation | **At risk** | CoW history core sound; recording guard, stateless plugin undo, save mid-gesture, Read/Off |
| Perf & scalability | **At risk** | Per-frame whole-project work, BPM-drag re-renders, unbounded caches; magnitudes unmeasured |
| Tests & CI | **At risk** | 215 pass + clippy/fmt clean; feature/macOS/bundle blind spots, zero-test modules |

## Prior audit re-verification

`AUDIT_FINDINGS.md` does not exist in this tree. The three root `DEEP_ANALYSIS-2026-12-08*.md` files were checked:

- The two non-synthesis files audit `f8258ab` (36+ commits ahead). Their looped/warped clips, section ops, Note FX, Sampler/EQ/Limiter, Groups/EnvFollower, sidechain, Touch/Latch, stem export and Save-Take-As findings are **Obsolete at `9dbdb8e` (feature absent)**, not Done.
- The same-commit synthesis's P1s are **Still open**: P1-1/P1-2/P1-3 → **P0-1/P1-1** here; P1-4 → **P0-2**; P1-5 → **P1-2**; P1-6 → **P1-3**; P1-7 → **P1-4**; P1-8 → **P2-10, scope corrected** — the inspector-slider claim is not reproducible because the inspector draws before the editors and consumes the arrow; the real double-dispatch is the late-drawn CLAP parameter window.
- Its P2-1…P2-24 were re-checked: all remain open where cited above; none was found regressed relative to this branch. Notably P2-2 tail, P2-7 decode, P2-9 ports, P2-14 state, P2-16 Escape, P2-17 focus, P2-18 project identity, P2-19 ingestion, P2-20 per-frame work, P2-21 scan, P2-22 CI, P2-23 installer, P2-24 input list.
- A10 independently verified the same table and separately cleared the installer credential/redirect claim: PowerShell strips `Authorization` by default, so the remaining installer issues are delete-before-copy, unchecked executables and no checksums.

## Recommended sequence

1. **P0-1 + P1-1 — protect the take.** One session predicate family in both guards, close and undo/redo/jump; guard-Save finishes the take; `AtomicFile` + retry for take writes. Smallest diff, removes the only silent full-performance loss chain.
2. **P0-2 — clip-process freeze guard.** Treat `None` as stale or block Freeze while `clip_process` is active. One-line fix, prevents a UI crash.
3. **P1-2 + P2-26 + P2-27 — load/ingestion trust.** Drop report + dirty-on-truncate + schema version; size/count caps; decode truncation flag.
4. **P1-4 + P1-6 + P2-1 + P2-24 — CLAP lifecycle.** `catch_unwind` + surfaced failures at process/start/GUI/param; stop/deactivate on the audio thread; channel-map the main ports; stateless param persistence; honour tail.
5. **P1-3 — hardware panic/sustain broadcast** (latched note-offs + CC64 without choke; framework damper).
6. **P2-29 + P2-10 — keyboard/UI routing.** Repeat-proof toggles, one Escape router, reset focus on project replace, fix CLAP arrow ownership, wire advertised shortcuts.
7. **P2-25 + P2-28 + P2-7/8 — media/recording/export fidelity.** No CWD fallback, input padding/error surface, SMF round-trip, export deadline/progress.
8. **P2 perf/DSP/CI backlog** in checklist order (drains P2-11, Delay/GM P2-5/6, DSP P2-12, CI P2-9), with CI feature jobs landed early so fixes are gated.

## Not checked

- No listening, device, or DPI pass: pedal/count-in/zipper audibility, callback deadlines, plug-in GUI scale, 125–150% layouts and small windows remain **Unknown**.
- No fault injection (disk full, kill mid-take) and no fuzzing (project JSON, SMF, clipboard, audio decode); P1-1/P0-2/P2-26/P2-27 are static traces.
- No frame-time/callback profiling; P2-4/P2-11 magnitudes are unmeasured.
- No third-party plug-in crash/hang/latch testing (P1-4/P1-6 are code-path verdicts).
- Feature-gated code: `daw-engine --all-features` check/clippy pass on Linux; Windows/ASIO, macOS and runtime backend behaviour was not compiled or run. `cargo audit`/dependency vulnerabilities not run.
- `.ttf` glyph contents and `Cargo.lock` semantics were not audited; `metrics.ps1` was not usable on Linux.
- The concurrent `audit/2026-12-08/` artifact set (now consolidated in `DEEP_ANALYSIS-2026-12-08-10agents.md`) was read only as a cross-check; its findings were re-read against source where cited above, not accepted as evidence.

## Appendix — metrics

Read-only bash equivalent of `metrics.ps1` (the PowerShell script fails on Linux at the per-crate size step):

```text
=== OverDAW metrics (bash equivalent) ===
Root: /home/haydend/over_daw
Date: 2026-12-08 23:34

--- Git ---
9dbdb8e Review fixes: contain status pill width, viewport-based dialog scroll heights
92727ab Polish M3 UI: themed sliders/dropdowns, transport capsule, inspector and mixer cleanup
1cec442 Finish Material 3 port pass: gutters, dialogs metadata and capture sizing
896f405 Port Material 3 inspector, transport readouts and piano-roll toolbar
98e326a Port Material 3 header layout onto current main
4d15b0d Port Material 3 theme onto current main
eb199bf Split DawApp state and logic into focused modules
9256a32 Share unchanged tracks between project copies
e8f7ca3 Open plug-in editors as native Wayland windows when supported
679f8e2 Monitor input at any sample rate and follow clock drift
f534323 Read automation at each processing stage's latency
aff52fd Warn when a plug-in chain's latency is capped
8b2c669 Export cancel, latency-aware recording timing, Ctrl+T undo guard
a9fbf58 Add CI, forward audio backend features, and document all built-ins
5c3fdb0 Run cargo fmt across the workspace
Status:
?? .opencode/
?? DEEP_ANALYSIS-2026-12-08-codex.md
?? DEEP_ANALYSIS-2026-12-08-synthesis.md
?? DEEP_ANALYSIS-2026-12-08.md
?? audit/

--- Size & tests per crate ---
daw-core       files=10   LOC=6209    #[test]=56
daw-engine     files=14   LOC=13019   #[test]=81
daw-plugins    files=9    LOC=2260    #[test]=12
daw-ui         files=26   LOC=25925   #[test]=67
overdaw-clap   files=1    LOC=6       #[test]=0

--- Largest files (top 15) ---
   5650 crates/daw-ui/src/timeline.rs
   3441 crates/daw-ui/src/piano_roll.rs
   3287 crates/daw-engine/src/graph.rs
   3166 crates/daw-core/src/model.rs
   3028 crates/daw-engine/src/clap_host.rs
   3024 crates/daw-ui/src/main.rs
   2835 crates/daw-ui/src/theme.rs
   1682 crates/daw-ui/src/mixer.rs
   1278 crates/daw-engine/src/sequencer.rs
   1264 crates/daw-ui/src/project_files.rs
   1212 crates/daw-ui/src/transport.rs
   1094 crates/daw-engine/src/export.rs
    986 crates/daw-ui/src/recording.rs
    818 crates/daw-core/src/command.rs
    816 crates/daw-engine/src/fx.rs

--- Pattern counts: ALL crates ---
unsafe blocks                10
lock() calls                 4
Mutex/RwLock mentions        5
alloc-shaped calls           713
unwrap()                     497
expect()                     42
panic/todo/unimplemented     10
TODO/FIXME/XXX/HACK          0

--- Pattern counts: RT crates (daw-engine + daw-plugins) ---
unsafe blocks                10
lock() calls                 4
Mutex/RwLock mentions        5
alloc-shaped calls           134
unwrap()                     235
expect()                     9
panic/todo/unimplemented     2
TODO/FIXME/XXX/HACK          0

--- Lead sites in RT crates (unsafe / lock / panic-todo) ---
crates/daw-engine/src/graph.rs:1891:            panic!("expected retired tempo map");
crates/daw-engine/src/midi_in.rs:126:            .or_else(|| self.handoff.lock().ok().and_then(|mut g| g.take()));
crates/daw-engine/src/midi_in.rs:130:            .or_else(|| self.record_handoff.lock().ok().and_then(|mut g| g.take()));
crates/daw-engine/src/midi_in.rs:282:                self.producer = handoff.lock().ok().and_then(|mut g| g.take());
crates/daw-engine/src/midi_in.rs:283:                self.record_producer = record_handoff.lock().ok().and_then(|mut g| g.take());
crates/daw-engine/src/clap_host.rs:317:        let Ok(entry) = (unsafe { PluginEntry::load(&bundle_path) }) else {
crates/daw-engine/src/clap_host.rs:752:        let entry = unsafe { PluginEntry::load(&path) }
crates/daw-engine/src/clap_host.rs:2592:        unsafe { PluginEntry::load_from_raw(&LONG_LATENCY_ENTRY, c"/virtual/long-latency.clap") }
crates/daw-engine/src/clap_host.rs:2597:        unsafe { PluginEntry::load_from_raw(&LATENCY_ENTRY, c"/virtual/latency.clap") }.unwrap()
crates/daw-engine/src/clap_host.rs:2602:            unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2604:            unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2771:            unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2773:            unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2865:            unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2867:            unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2939:                .unwrap_or_else(|| panic!("{id} missing"))

--- TODO/FIXME sites (all crates, case-sensitive) ---
```

---

# Part II — Full agent reports

The ten subagent reports below were produced for this audit and are reproduced in full, with headings shifted one level for nesting. Original per-agent paths are named in the provenance notes inside each report.

## Agent A1 — Core model, persistence & undo

- **Agent:** A1
- **Lane:** `daw-core` model / history / file_io / lib / Cargo
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (branch `polish/m3-ui-followups`)
- **Date:** 2026-12-08
- **Mode:** read-only. No cargo/rustc/rustfmt/clippy/build/test/format or git write commands were run; the parent runs the build gate in a clean target dir.
- **Working tree note:** only untracked audit/skill files (`audit/`, `DEEP_ANALYSIS-*`) were present; no source file was modified by this audit.

### Files read

Full reads (first line to last line):

1. `crates/daw-core/src/model.rs` — 3166 lines (chunks 1–700, 701–1400, 1401–2100, 2101–2800, 2801–3166)
2. `crates/daw-core/src/history.rs` — 457 lines
3. `crates/daw-core/src/file_io.rs` — 76 lines
4. `crates/daw-core/src/lib.rs` — 43 lines
5. `crates/daw-core/Cargo.toml`

Supporting reads needed to trace call paths or data flow (not primary lane): `crates/daw-core/src/shared.rs` (full), `crates/daw-core/src/time.rs` (full), `crates/daw-core/src/tempo.rs` (full), `crates/daw-core/src/midi.rs` (full, 407 lines), root `Cargo.toml`, `Cargo.lock` (tempfile/serde_json versions). UI/engine excerpts read for reachability: `daw-ui/src/main.rs` (undo/redo, frame undo, delete-track, BPM retime, save), `keyboard_input.rs`, `project_files.rs` (open/save/recovery/guard/path resolution), `recording.rs` (start/finish/arm/input target), `timeline.rs` (delete guard, clip trim/split/fades, tempo lane, automation clear, add track), `mixer.rs` (continuous undo, fader/pan maths), `clipboard.rs` (full, 542 lines), `clip_edit.rs` (split/trim), `track_render.rs` (freeze/bounce), `clap_ui.rs`, `clap_sync.rs`; `daw-engine/src/graph.rs` (mixer/frozen gating/sanitizers, audio clip rendering), `export.rs` (track render bounds/options), `audio_file.rs` (schedule/missing media), `tempo_clip.rs`, `audio_edit.rs`, `clap_host.rs` (param info). Excerpts only; they are context, not primary scope.

### Coverage

#### Checklist 5 — persistence & file formats

- **Serde schema evolution / old projects.** `#[serde(default)]` is used on every field added across the version history that this tree knows about: `AudioClip.duration_secs/follow_tempo/offset_secs/gain/fades` (`model.rs:364-377`), `Track.armed/monitor_input/filter/audio_clips/frozen/clap_*/kind/sends/color/automation` (`model.rs:504-543`), `Project.tempo_points/next_id/master_delay/master_reverb/markers` (`model.rs:835-849`), `AutomationPoint.curve`, `ParamLane.stepped`, `MasterReverbParams`. `legacy_clap_effect` is renamed on read and skipped on write (`model.rs:522-524`, migration at `model.rs:1115-1117`). Tests cover the legacy audio/no-audio-clips payload (`model.rs:2909-2954`), the single-effect payload (`model.rs:3073-3094`), armed/monitor defaults (`model.rs:3143-3154`) and master-reverb absence (`model.rs:2342-2365`). **Clean.**
- **Unknown fields.** Serde's derived behaviour ignores unknown fields; this is good for forward compatibility but means a typo such as `"follow_temp"` is silently dropped. There is no schema/version field. P3 note, not a blocker.
- **Limits on load.** `sanitized()` truncates `tracks` to `MAX_TRACKS` (`model.rs:971`), preserves/creates one track (`model.rs:972-997`), caps returns to `MAX_RETURNS` by converting extras to instrument tracks (`model.rs:1156-1164`), retains/clamps effects to `MAX_TRACK_EFFECTS` (`model.rs:1118-1119`), retains/truncates param lanes to `MAX_PARAM_LANES` (`model.rs:1123-1138`). Duplicate/zero IDs are repaired globally (`model.rs:1031-1094`, `2158-2165`). The all-returns case and silent truncation are findings F3/F7.
- **Torn / hand-edited JSON.** `Project::from_json` (`model.rs:1204-1207`) returns a `serde_json::Error` with line/column; `load_from_file` maps it to `InvalidData` (`model.rs:1223-1226`). The UI only calls `replace_project` on `Ok` and keeps the current project on error (`project_files.rs:216-224`). `AtomicFile` stages in the destination directory, `sync_all`s the staged file, then `persist`/`persist_noclobber` (`file_io.rs:14-43`); the test proves a cancelled write preserves the destination and no-clobber returns AlreadyExists while leaving the old bytes intact (`file_io.rs:61-75`). **Clean**, with durability caveat P3/F8.
- **Load trust boundary.** The only project entry points from disk are `Project::from_json`/`load_from_file` (`sanitized()` always called) and recovery restore, which calls `snapshot.project.sanitized()` (`project_files.rs:586-588`). IDs, volumes, pans, NaNs, filter/ADSR/master values, audio gain/offset/fades/duration, effect validity, param lanes and sends are sanitized (`model.rs:1009-1195`). What is *not* validated: the ≥1 instrument invariant, finite values on **save** (F5), and a formal schema version. F3/F5/F7.
- **Paths.** Save relativizes media/plugin paths that live under the project folder (`project_files.rs:278-298`); open resolves relative media against the project folder, falling back to CWD for old projects (`project_files.rs:1122-1151`). `media_clips()` deliberately includes the frozen render plus original audio clips (`model.rs:591-594`), so the missing-media path covers both. **Clean at model level**; Collect-All/relink UX belongs to the UI lane.
- **Atomicity.** Every source write in this lane goes through `AtomicFile`/`write_atomically` (`model.rs:1215-1220`, `midi.rs:305-308`). The missing parent-directory fsync, 0600 resulting permissions and temp-file leftovers on SIGKILL are P3/F8. Overwrite is enforced at commit (`persist_noclobber`), not by a pre-check (`file_io.rs:29-37`). **Clean for ordinary failures.**
- **MIDI import model side.** `import_midi` (`model.rs:1550-1594`) checks `MAX_TRACKS` before each `add_track`, creates one bar-rounded MIDI clip and adds notes through clamped `add_note`. Tempo adoption only happens when the project has no MIDI notes and no tempo points; existing audio (including frozen renders) is retimed through `retime_audio_for_tempo` (`model.rs:1551-1564`). Imported tempo points are already normalized/clamped in `midi.rs:91-100,168`; BPM goes through `clamp_bpm`. The UI reports partial import (`project_files.rs:757-781`). **Clean.** `has_existing_notes` intentionally ignores audio, and the audio is retimed rather than left silently stale.

#### Checklist 8 — undo, clipboard, automation

- **Undo mechanism.** Coalesced whole-project snapshots: discrete `record_snapshot`, `begin_gesture`/`end_gesture`, transport normalization (`history.rs:65-114`, `298-310`). The UI applies one snapshot per frame through `commit_frame_undo` (`main.rs:2731-2767`) and snapshots CLAP state before undo (`main.rs:881-884`). Undo/redo restore through `sync_project_to_engine` (`main.rs:888-902`). The CoW design is real: `Shared<Track>` clones are reference-count bumps and `DerefMut` uses `Arc::make_mut` (`shared.rs:32-58`); the test proves untouched tracks are pointer-shared (`model.rs:3156-3165`). **Mechanism clean.**
- **Redo safety.** Any recorded edit clears the redo stack (`history.rs:66-73`, `85-97`), duplicate pre-edit snapshots are ignored against the top of the stack (`history.rs:67-70`), and undo itself pushes the current normalised state onto redo (`history.rs:101-114`). Capacity is bounded for undo (`history.rs:150-155`). Gaps: gesture snapshots across undo/save (F6), undo/redo during recording (F1).
- **Every mutation covered.** Most discrete edits use the frame snapshot or an explicit `before` clone; I checked every `record_snapshot` call in the UI (keyboard track add, track render, media import/relink, recording finish, command palette, CLAP UI, clip process, MIDI import, project title). They capture *before* the mutation and record only on success. Exceptions found: project replacement while recording (F1) and mid-gesture undo/save (F6). `normalize_armed_tracks`, `ensure_valid_next_id` and `snapshot_clap_states_into_project` are non-user-edit maintenance mutations; they are not separately undoable, which is acceptable except that CLAP GUI edits have no explicit history step until the next undo snapshots them (they still become the redo state; noted, not a finding).
- **Clipboard model side.** Normal in-app copy/paste is ID-safe (`reassign_note_ids`, fresh clip IDs; `clipboard.rs:218-233`) and respects frozen/return targets (`clipboard.rs:198-215`). The *decoded* clipboard, however, is treated as trusted (F2). I initially suspected `Clip::trim_left` could underflow on a pasted zero-duration note, but `MidiNote::end_tick` is `start.saturating_add(duration)`, so `note_end.min(offset) - note.start_tick` cannot go negative; the trim algorithm is safe even for zero-duration input. Dropped from the finding.
- **Automation.** Automation lanes live on tracks (absolute song ticks); there is no clip automation to follow, so "automation follows clips" is N/A here. `is_active` requires enabled *and* non-empty (`model.rs:688-691`), and `compile_sequence` emits only active lanes (`model.rs:2110-2145`); the engine falls back to the fader when no lane is sent (`graph.rs:390-416`, `158-180`). `sanitize` sorts/dedups/clamps points and curves (`model.rs:720-733`). Clearing points does not clear `enabled` in the timeline UI (`timeline.rs:3865-3875`), so the lane stays "Read" with no points; cross-lane P3 note.
- **History restore of invalid state.** Because undo stores whole snapshots, redo can reintroduce any invalid state that was committed. Today that means the zero-instrument state (F3) and clipboard-injected clip values (F2); load-time invalid states are not in history because `replace_project` clears it (`project_files.rs:241`). No sanitization on restore is intentional (would change user data), but the mutation sites must enforce invariants — F2/F3 are those holes.
- **History memory.** 100 snapshots (`history.rs:11,29-38`). Cost is per *changed* track because of `Shared`, but `Track::clone` (triggered by `make_mut`) deep-copies all clips/notes. A 10 000-note track is ~320 KB of `MidiNote` (32 B each, ignoring Vec overhead), so 100 edits to that track is ~32 MB; a 100 000-note track gives ~320 MB. Real but P3-lead, not measured.

#### Model invariants

- **≥1 track.** Enforced by `delete_track` refusing at `len <= 1` (`model.rs:1530-1534`) and by `sanitized` inserting a default track when empty (`model.rs:972-997`). **Clean.**
- **≥1 instrument (non-return) track.** Not enforced anywhere. `delete_track` only checks total count; the timeline enables Delete when total `track_count > 1` (`timeline.rs:883-886`, `1004-1009`), so one instrument + one return allows deleting the instrument. `sanitized` only repairs an *empty* track list, not an all-return list (`model.rs:971-997`, returns block `1145-1164`). **Finding F3.**
- **MAX_TRACKS / MAX_RETURNS / MAX_TRACK_EFFECTS / MAX_PARAM_LANES.** Create sites: `add_track` (`model.rs:1393-1396`), `add_return_track` (`1433-1443`), `duplicate_track` (`1506-1513`), `import_midi` (`1570-1575`), bounce pre-check (`track_render.rs:173-176`); load truncation (`model.rs:971,1119,1138`); undo snapshots were validated before being stored. `MAX_GROUPS` does not exist in this codebase (only `MAX_RETURNS` return buses; `grep MAX_GROUPS` only hits the checklist) — N/A. **Clean at every reachable construction site**, with the silent-truncation caveat F7.
- **Track/clip move/trim/split/join/legato/humanize.** `Clip::trim_left` (`model.rs:282-333`) is non-destructive and its tests cover inward, outward, past-note, detach and restore cases (`model.rs:2367-2469`). `join_clips` preserves audible content and is tested against `compile_sequence` equality (`model.rs:2232-2275`). `legato_notes`/`humanize_notes` are bounded and tested (`model.rs:2277-2340`). UI split (`clip_edit.rs:66-108`) keeps IDs/offsets/fades coherent; cross-track moves validate `accepts_clips`. **Clean**, except `trim_left` can underflow on a zero-duration note that bypassed sanitize (F2).
- **Frozen semantics.** `accepts_clips` rejects frozen (`model.rs:586-589`); `clip_mut`/`audio_clip_mut`/delete helpers filter frozen (`model.rs:1384-1390`, `1647-1653`, `1666-1672`, `1744-1750`); `compile_sequence` excludes frozen tracks (`model.rs:2061-2065`, `2113-2114`); `playback_audio_clips` returns only the frozen render (`model.rs:597-601`); `media_clips` includes both for missing-media (`model.rs:591-594`). The engine gate is deliberate: `target_gains` returns `(gate, gate)` for a frozen slot (`graph.rs:158-167`), bypassing the fader and pan, because the render already contains them; exports disable master effects and exclude sends (`export.rs:240-247`) and add a 1.5 s tail (`export.rs:95-101`). I initially suspected double-fader/pan on freeze, but the `frozen` unity path disproves it. **Clean**, except the tempo-edit desync F4.
- **Shared/CoW clone semantics (commit 9256a32).** `Project::clone` shares tracks; `track_mut`/`sanitized` mutate through `make_mut`; snapshots only copy the edited track. Verified by the code and by `project_copies_share_every_track_they_do_not_change`. **Clean.**
- **Audio clip loop/tempo fields.** There is no `loop_cycle_ticks` field anywhere (grep), and no per-clip loop cycle; loop playback is transport-level. `duration_secs`, `length_ticks`, `follow_tempo`, `offset_secs`, fades are the tempo fields. The retime maths is careful: a clip at 120 BPM, 15360 ticks, `duration_secs = 8.0` moved to a 60 BPM span keeps 8.0 s and becomes 7680 ticks; fades are converted through seconds so they keep their wall-clock length (`model.rs:414-440`). Follow-tempo resize scales the source window by the length ratio, which keeps the stretch ratio constant (a crop, not a silent speed change); toggling follow pins/derives `duration_secs` (`model.rs:391-412`). **Clean**, with F4 for frozen renders.
- **Missing-media bookkeeping.** Model exposes `media_clips()` including `frozen`; schedule uses `playback_audio_clips()` so only the audible clip is decoded (`audio_file.rs:452-500`), while relink includes `media_clips` (`media.rs:270-287`). **Clean at model level.**
- **Import MIDI.** Covered above; track/clip limits, note clamping and tempo adoption are correct. **Clean.**
- **`daw-core` dependency rule.** `Cargo.toml` has only serde/serde_json/midly/tempfile/same-file; no audio/UI dependency. **Clean.**

### Findings (P0 → P3)

#### F1 — P1 — Undo/redo/jump-history replace the project during an active recording; the take can be silently lost or attached to the wrong track

- **Where:** `crates/daw-ui/src/main.rs:881-905` (`perform_undo`/`perform_redo`), `crates/daw-ui/src/main.rs:907-936` (`jump_history`), `crates/daw-ui/src/keyboard_input.rs:46-58,132-138`, `crates/daw-ui/src/command_palette.rs:231-235`, `crates/daw-ui/src/status_bar.rs:136`. Finish path: `crates/daw-ui/src/recording.rs:391-421` (MIDI), `452-476` (silent `false`), `616-700` (WAV is written before `add_audio_clip`; `696-698` silently returns `false`).
- **Confidence:** Verified (start and finish paths read end-to-end; no recording guard exists in `handle_keyboard_input`, `perform_undo`, `perform_redo`, `jump_history`, the status-bar undo button or the palette).
- **Reachable path:** Add a track (this records the pre-add snapshot) → arm it → start recording → press Ctrl+Z (or Edit > History) while recording → `perform_undo` calls `history.undo`, sets `self.project` to the pre-track snapshot, then syncs the engine. The recording session still holds the old `track_id`. On stop, MIDI `add_clip(track_id, …)` returns `None` and `finish_recording` returns `false` with no status; for audio, `write_recording_wav` has already written the WAV and `add_audio_clip` returns `None` at line 696, leaving an orphan file and no clip. If the old ID has since been reused by a new edit (IDs are reused after undo because `next_id` goes back too), the take is added to that unrelated track.
- **Impact:** Irreplaceable recorded audio/MIDI can disappear or land on the wrong track without an error. Even when the track survives, undoing a tempo edit mid-take changes the tempo map used to convert the take's frame count to ticks (`recording.rs:682-695`), so the take is misaligned with the grid. This is a data-loss path that bypasses the recording guard the checklist requires for every project-replacing action.
- **Fix direction:** Refuse `perform_undo`, `perform_redo`, `jump_history` and palette history actions while `recording.session.is_some()` (status: "Stop recording before undoing"), or finish/cancel the take first. In `finish_audio_take`/MIDI finish, report when the target track is missing/frozen and either keep the WAV reachable as a recoverable take or remove it. Add an integration test that starts a recording, removes/undoes the track, stops, and asserts either a take or an explicit error.
- **Verification:** manual DAW run with a short MIDI take and an audio take; no build was run per audit rules.

#### F2 — P2 — Clipboard paste trusts foreign tagged JSON: unchecked `track_offset` and round-up lengths can overflow, and pasted clips bypass all model clamps

- **Where:** `crates/daw-ui/src/clipboard.rs:192-239` (`paste_clips`), especially `209` `(top + entry.track_offset)`; `crates/daw-ui/src/clipboard.rs:338-376` (`paste_notes`, `356` `end.div_ceil(bar) * bar`); direct field insertion at `218-233` (`project.tracks[index].clips.push`, `audio_clips.push`).
- **Confidence:** Verified for the trust boundary and the unchecked arithmetic; debug-build panic is a language guarantee (overflow checks on), **Likely** for release (wrapping produces a wrong track/length rather than a crash). Normal in-app copy/paste produces valid values; the risk is foreign/corrupt clipboard text or a different build's JSON.
- **Reachable path:** Copy text containing the `OverDAW clipboard v2\n` header and a `Clips`/`Notes` payload (from another app, or hand-edited system clipboard) → Ctrl+V in the arrangement/piano roll. `ClipboardItem::decode` only checks the header and `serde_json` shape (`clipboard.rs:44-55`), then:
  - `paste_clips` adds `top + entry.track_offset` without `checked_add`/saturating; `track_offset = usize::MAX` panics in debug or wraps to a wrong track in release (`clipboard.rs:209`);
  - `paste_clips` pushes `Clip`/`AudioClip` values unchanged: out-of-range `gain`, negative/zero `length_ticks`, `follow_tempo` with an invalid duration, note `duration_ticks == 0`, pitch/velocity out of range, arbitrary `offset_secs`. `Project::sanitized` is only run on load (`model.rs:1204-1206`), never here. Most of these are clamped by `compile_sequence` for playback, but the invalid values survive in the model, in undo snapshots, in save/recovery JSON, and in the piano-roll/edit helpers until a reload;
  - `paste_notes` can overflow the round-up `end.div_ceil(bar) * bar` for a hostile note with a huge start/duration (`clipboard.rs:354-357`): debug panic, or a wrapped small clip length in release while the notes keep huge starts;
  - `move_clips` casts `earliest as i64` and `(start as i64 + ticks)` (`clipboard.rs:292,302`); a huge tick from a hostile paste can wrap, though this needs a subsequent group move.
- **Impact:** A paste can crash the app (debug/overflow-checked builds), place content on the wrong track, or inject an invalid project state that is then covered by undo snapshots and only partially repaired on the next load. A pasted audio clip with a huge finite `gain` is used directly by the engine (`graph.rs:1594-1693`) until a reload, producing an extreme level; invalid clip/note fields also distort the waveform/editor until sanitized. Low-probability but a genuine untrusted-input boundary.
- **Fix direction:** Treat decoded clipboard data as untrusted: `checked_add`/`saturating_add` for `track_offset` and note ticks; reconstruct via `Project::add_clip`/`add_note`/`add_audio_clip` or expose and call an `AudioClip::sanitized()`/`Clip::sanitized()` before insertion; reject non-finite/out-of-range gain and zero-length notes; cap the decoded collection length. Add a hostile-clipboard unit test.
- **Verification:** a crafted clipboard string pasted in a debug build; no repository test/build was run.

#### F3 — P2 — The “at least one instrument track” invariant is not enforced on delete or load; a project can end up with only return buses

- **Where:** `crates/daw-core/src/model.rs:1530-1545` (`delete_track` checks only `tracks.len() <= 1`), `crates/daw-core/src/model.rs:970-997` (`sanitized` repairs only an empty list), `crates/daw-core/src/model.rs:1145-1164` (returns are cleared/converted but no instrument is inserted). UI guard: `crates/daw-ui/src/timeline.rs:883-886` and `1004-1009` (`track_count > 1`). Return creation: `crates/daw-ui/src/main.rs:753-789`.
- **Confidence:** Verified (static full path).
- **Reachable path:** Add a reverb/delay return (two tracks: one instrument, one return) → hover the instrument header → Delete Track (enabled because total count is 2) → `Project::delete_track` removes it (len 2 > 1). The project now contains only a `TrackKind::Return`. It can be saved and reopened; `sanitized()` does not add an instrument because `tracks` is non-empty. The same state is reachable by loading a hand-edited/forward-version file whose tracks are all returns (≤ `MAX_RETURNS`).
- **Impact:** The arrangement has no track that accepts clips (`accepts_clips()` false for every track), so the user cannot record MIDI/audio or create a MIDI clip; recording falls back to the selected return and rejects it (`recording.rs:304-318`), and the engine’s initial armed-track fallback points at a return id (`graph.rs:845`) until the UI syncs 0. The documented invariant “project always keeps ≥1 instrument (non-return) track” is broken, and the state is persisted.
- **Fix direction:** Make `delete_track` refuse when the target is the last non-return track (or delete the whole project only through New/Close); make `sanitized()` insert a default instrument when `tracks.iter().all(Track::is_return)`; change the UI delete-enabled condition to “at least one instrument remains”. Add a model test for delete-last-instrument-with-return and an all-return JSON load test.
- **Verification:** model/UI path read; no manual run.

#### F4 — P2 — Freeze is not tempo-safe: any tempo/BPM edit silently retimes the frozen audio like ordinary audio, so it drifts out of sync with the MIDI arrangement

- **Where:** `crates/daw-ui/src/track_render.rs:202-218` stores the rendered file as `AudioClip { start_tick: 0, length_ticks: length, duration_secs: Some(duration), follow_tempo: false }`; `crates/daw-core/src/model.rs:879-894` (`retime_audio_for_tempo` includes `track.frozen` at line 890); `crates/daw-core/src/model.rs:414-440` (`AudioClip::retime` preserves `duration_secs` and recomputes `length_ticks`). The transport BPM editor and tempo lane have no frozen-track guard (`transport.rs:528-544`, `tempo_lane.rs:220-236`).
- **Confidence:** Verified for the model/UI behaviour; musical impact is arithmetic, no ear needed. Whether this is acceptable product semantics is the part that needs a product decision.
- **Reachable path:** Freeze a 4-bar track at 120 BPM. The render is 8.000 s and the frozen clip is 15 360 ticks. Drag the transport BPM 120 → 60 (or edit a tempo point). `retime_audio_for_tempo` calls `retime` on the frozen clip: 8.000 s at 60 BPM is 7 680 ticks, so the clip shrinks to 2 bars while the MIDI clips on other tracks stay 15 360 ticks / 4 bars. The frozen audio plays at its original sample rate (follow_tempo is false), so from bar 3 onward the frozen track is silent while the rest of the arrangement continues; at 240 BPM it would stretch to 8 bars and no longer line up either. There is no status message, no stale marker, and undo is the only indication.
- **Impact:** A frozen track, whose purpose is to sound exactly like the unfrozen track, silently desynchronises after any BPM/tempo-map edit; freezing during a tempo edit is especially likely to be discovered only by listening. The model retime itself is correct audio behaviour; the freeze contract is what is missing.
- **Fix direction:** Either set the frozen clip’s `follow_tempo: true` (the engine already time-stretches such clips via `TempoClipRender`, `tempo_clip.rs:20-69`), or record the render tempo and, on a tempo-map change, mark the frozen track stale and require re-render/unfreeze (optionally block tempo edits while frozen). Add a regression test asserting frozen and unfrozen playback differ by less than a tolerance at two BPMs.
- **Verification:** arithmetic above; a DAW run with a click/metronome should confirm the audible drift.

#### F5 — P2 — A non-finite CLAP parameter range can make a saved project unloadable: `ParamLane.min/max` is copied raw from the plugin, and serde_json serializes non-finite floats as `null`

- **Where:** `crates/daw-ui/src/clap_ui.rs:611-617` builds `ParamLane { min: p.min_value, max: p.max_value, … }` with no finite check; `crates/daw-engine/src/clap_host.rs:1034-1071` copies `info.min_value`/`max_value` from the plugin with no finite check; `crates/daw-core/src/model.rs:1198-1226` (`to_json_pretty`/`save_to_file*`) serializes the live project directly; the loader rejects `null` for `f64` before `sanitized()` can drop the lane (`model.rs:1204-1206,1123-1138`).
- **Confidence:** Likely. The serialization behaviour is verified in the vendored `serde_json 1.0.154` source (`serialize_f64` writes `null` for NaN/±Infinity); the remaining condition is a real plugin reporting a non-finite range. The host has no validation, so a malicious or buggy third-party plugin is enough.
- **Reachable path:** Mount a CLAP instrument/effect that reports `min_value = NaN` or `±∞` for one parameter → open its parameters and click “Automate” for that parameter (`clap_ui.rs:688-725`) → the lane with the non-finite range is added to `Track.param_automation`. Edit anything and save (or let the 10 s recovery snapshot run, `project_files.rs:379-405`). `serde_json` writes `"min": null`; the next open fails with `invalid type: null, expected f64 at line …`. The atomic save has already replaced the previous project file; the recovery snapshot has the same defect.
- **Impact:** One plugin with a hostile/degenerate parameter range can turn every subsequent save (and recovery snapshot) into a file that cannot be reopened, losing access to unsaved work. `Project::sanitized` would have dropped the lane, but it cannot run because deserialization fails first. Rarer than ordinary failures, but the failure is severe and silent.
- **Fix direction:** Validate `p.min_value`/`p.max_value` (`is_finite`, `max >= min`, sensible magnitude) when creating `ParamLane`; additionally validate a clone before serialization (`self.clone().sanitized().to_json_pretty()` or an explicit non-finite check returning an error) so save never writes values the loader cannot read. Add a save→load round-trip test with `f64::NAN`/`INFINITY` param lanes.
- **Verification:** source inspection; needs a test plugin/manual run to trigger.

#### F6 — P2 — Undo/redo during a drag discards the gesture’s start snapshot; saving mid-drag leaves a stale gesture start

- **Where:** `crates/daw-core/src/history.rs:101-114` (`undo`/`redo` set `gesture_start = None` and pop the previous entry instead of committing the gesture start); `crates/daw-ui/src/main.rs:881-905` (no `end_gesture` before replacing the project); `crates/daw-ui/src/keyboard_input.rs:46-58,132-138`; `crates/daw-ui/src/project_files.rs:303-309` (`finish_save` sets `self.gesture_in_progress = false` without `history.end_gesture`). Gesture capture/commit: `history.rs:75-98`, `main.rs:2731-2767`; a slider marks a gesture at `mixer.rs:97-107` / `main.rs:2717-2729`.
- **Confidence:** Verified (full reachable path; integer/state trace below).
- **Reachable path / numeric example:** Mixer volume at 0.8 → drag to 0.9 and release: one undo entry stores 0.8. Start a new drag 0.9 → 0.95 and, while the mouse is still down, press Ctrl+Z. `perform_undo` calls `UndoHistory::undo`; `gesture_start` (the 0.9 state captured by `begin_gesture`) is dropped, the 0.8 entry is popped, 0.95 is pushed to redo, and the project becomes 0.8. The 0.9 state is now in neither stack: undo goes to 0.8, redo goes to 0.95. For the save variant, Cmd+S during the drag sets the UI flag false and writes the 0.95 project, but `history.gesture_start` remains 0.9; the next `begin_gesture` refuses to replace it and a later gesture can commit the wrong pre-edit state.
- **Impact:** Undo can jump one edit too far and make a committed value unreachable; the history menu can show a misleading step. It requires a keyboard shortcut during a pointer drag (plausible: Ctrl+Z/Ctrl+S while auditioning a fader), but there is no guard or status.
- **Fix direction:** Commit an active gesture before undo/redo/save (`if let Some(start) = history.take_gesture() { push if valid }`), or make `UndoHistory::undo`/`redo` fold `gesture_start` into the undo stack when it differs from the stack top. In `finish_save`, call `history.end_gesture(&self.project)` before clearing the UI flag. Add tests for undo/redo/save mid-gesture.
- **Verification:** state trace; manual keyboard-during-drag run recommended.

#### F7 — P3 — Hand-edited/forward-version load robustness bundle: silent track truncation, silent return→instrument conversion, param-slot misalignment, ID saturation and invalid loop repair

All are low-frequency (normal UI/`sanitized` output never reaches them) but the checklist explicitly covers hand-edited JSON and load trust:
- **Silent track loss:** `tracks.truncate(MAX_TRACKS)` at `model.rs:971` drops tracks 17+ with no error; the UI opens the truncated project as clean (`saved_project = clone`, dirty false, `project_files.rs:250-251`), and a later save overwrites the file without the dropped tracks. A 20-track hand-edited/forward-version file silently becomes 16. Fix: refuse to open or show an explicit “only 16 of N tracks loaded” warning; never mark the truncated project clean.
- **Silent return conversion:** >`MAX_RETURNS` returns become `TrackKind::Instrument` after their clips/frozen were already cleared (`model.rs:1145-1164`), yielding empty instrument tracks with `monitor_input=false` and `armed=false`; sends to them were pruned. Fix: warn/report, or drop the extra returns as a whole with an explicit count.
- **Param-slot misalignment:** `clap_effects.retain(ClapPluginConfig::is_valid)` and `truncate` (`model.rs:1118-1119`) remove invalid/extra effects *without* remapping `ParamLane.slot`; `remap_param_slots` (`model.rs:646-654`) exists but is only used by the UI when it removes an effect (`clap_ui.rs`). A project with `[valid A, invalid B, valid C]` and a lane for C (slot 3) now has C at slot 2; the lane is dropped (`slot <= effects` at `model.rs:1127`) or, if IDs coincide, can address the wrong plugin. Fix: compute an old→new slot map and call `remap_param_slots`.
- **Return slot-0 lanes:** `has_instrument` is computed before return tracks clear `clap_instrument` (`model.rs:1121-1126` vs `1150`), so a corrupted return with an instrument keeps slot-0 automation lanes that no longer have an instrument. Fix: clear return param automation or move the instrument clear before validation.
- **ID saturation:** `next_fresh = max_id.saturating_add(1)` and `repair_unique_id` (`model.rs:1047-1048,2158-2165`), plus `allocate_id` (`model.rs:1229-1233`) and `ensure_valid_next_id` (`model.rs:915`), all saturate at `u64::MAX`. If any entity has id `u64::MAX-1`, two IDs needing repair both receive `u64::MAX`, and every subsequent `allocate_id` returns `u64::MAX` (no uniqueness). A single hand-edited field triggers duplicate IDs and broken selection/edit targeting. Fix: reject IDs ≥ `u64::MAX - N` on load, or use `checked_add` and surface an error.
- **Loop repair:** when `loop_region.end <= start`, `sanitized` sets `end = start + ticks_per_bar` (`model.rs:1016-1021`); if `start` is near `u64::MAX` the saturating add leaves `end == start`, so the invalid loop survives. Fix: clamp `start` first or fall back to `[0, bars]`.
- **Confidence:** Verified for each expression/order; P3 because only hand-edited/forward-version files reach them.
- **Fix direction:** fold these into `sanitized` with explicit warnings/errors; add focused unit tests.

#### F8 — P3 — `AtomicFile` is torn-write safe but not crash-durable enough for project saves, and changes permissions

- **Where:** `crates/daw-core/src/file_io.rs:14-43`. `commit` syncs the staged file but never fsyncs the parent directory after `persist` (`file_io.rs:29-37`). `NamedTempFile::new_in` creates the staging file with 0600 permissions; `persist` carries those permissions to the destination, so an existing group-readable/ACL project is replaced by an owner-only file. On SIGKILL between create and revert, a `.tmpXXXX` file remains in the project directory.
- **Confidence:** Verified for the code/0600 behaviour; the post-rename power-loss window is filesystem-dependent (**Unknown** on the user’s FS). The previous file remains intact if the rename is lost, so this is “latest save lost”, not torn project data.
- **Impact:** A crash/power loss immediately after “Saved” can leave the old project on disk while the UI reports success; shared/multi-user projects lose group access; stray temp files accumulate. Low severity compared with the atomicity that *is* present.
- **Fix direction:** after `persist`, open the parent directory and `fsync` it (Unix; `FlushFileBuffers` equivalent on Windows where applicable); set the staged file’s permissions from the existing destination (or a sane umask) before commit; clean stale `.tmp*` files on open. Add a test using a temp dir and checking the destination permissions/identity.

#### F9 — P3 — History labels and history-memory polish

- **Where:** `crates/daw-core/src/history.rs:158-296` (`describe_change`/`describe_track_change`), `crates/daw-core/src/history.rs:11,29-38`; UI automation clear `crates/daw-ui/src/timeline.rs:3865-3875`.
- **Details:** (a) `describe_track_change` never compares `Track.frozen`, `armed`, `monitor_input`, `kind` or `AudioClip.follow_tempo/offset_secs`, and `describe_change` never compares `Project.name`; freeze/unfreeze therefore shows as “Edit <name>”, a follow-tempo toggle as “Resize Clip”, and a project rename as “Edit Project”. (b) When several clips changed, only the first changed clip is described and `changes.dedup()` only removes adjacent equal labels, so the History menu under-reports “Edit Several Tracks”. (c) History is capped at 100 deep snapshots; cost is one clone of the *changed* track per edit, but that clone includes all its clips and notes. Numeric bound: 100 × a 10 000-note track (~320 KB) ≈ 32 MB, and a 100 000-note track ≈ 320 MB. Not measured; no project-size cap on notes. (d) “Clear Automation” clears points but leaves `lane.enabled = true` (`timeline.rs:3872`), so the lane header still says “Read” with no points; the engine correctly falls back to the fader (`graph.rs:158-180`) but the UI state is ambiguous until a point is added (which then immediately drives the parameter). This last item is cross-lane (timeline owner).
- **Confidence:** Verified for labels/memory code; (d) Verified UI code, cross-lane.
- **Fix direction:** add frozen/armed/kind/name/follow-tempo cases to the label functions and test them; clear `lane.enabled` when clearing points (or show “Read (empty)”); consider an approximate byte budget or coalescing for history.

### Leads not yet traced (hypotheses, not findings)

- `Project::set_send_level` returns `true` after `Track::set_send` even when the send was unchanged/removed/NaN-clamped (`model.rs:1447-1456`, `615-634`). If any UI path starts using it (only a scenario/test today, `main.rs:358`), it would create no-op undo entries.
- `Project::join_clips` uses `track_mut` rather than `clip_mut`/`accepts_clips` (`model.rs:1914-1915`); a frozen track could theoretically be mutated if a stale selection reached it. The timeline clears selection when freezing (`track_render.rs:219`) and bounds returns `None` for frozen tracks (`clip_edit.rs:6-9`), so I could not reach it; still worth hardening.
- `paste_notes` round-up overflow and `move_clips` i64 casts are called out in F2 but only the paste path was fully traced; a malicious group move would need a hostile project state, not just clipboard text.
- Follow-tempo clips can be resized beyond the decoded source: `set_length_ticks` scales `duration_secs` upward (`model.rs:403-412`), and `TempoClipRender` declares a source window longer than the buffer (`tempo_clip.rs:29-33`); `process_audio_window` clamps the readable range and `StereoWindow::sample` returns 0 past the end (`audio_edit.rs:84-104,185-203`), so the tail is silent rather than a panic. No UI/engine clamp to the decoded length was found; mark **Unknown** (needs a manual resize/ear test).
- `Project::sanitized` truncation/return conversion and ID saturation are in F7; the same code also silently drops `armed` from frozen tracks and `monitor_input` stays true on a converted return — cosmetic until a return/recording flow exercises it.
- No explicit schema version; a future field rename/type change will be a hard load failure rather than a migration. Unknown fields are silently ignored (typo → silent loss).
- `Project::to_json_pretty` serializes the CLAP `state_blob` as a JSON byte array, roughly 3–4× the binary size; a multi-MB preset makes project and recovery snapshots large and slow. Performance lead only.
- The UI's `finish_save` sets `gesture_in_progress = false` even when `history.gesture_start` is Some (F6); if the save happens on the exact release frame, the stale start can survive until the next gesture.
- `Project::sanitized` converts a return that had a built-in return effect into an instrument that still has that reverb/delay insert; harmless but surprising.

### Unknowns needing a device, ear, or manual DAW run

- F1: an actual recording interrupted by Ctrl+Z, both MIDI and audio, to confirm the take-loss path and the status/UX.
- F4: audible freeze/tempo drift with a metronome or a click-heavy track; confirm whether the intended product behaviour is stretch, stale marker or blocked tempo edit.
- F5: a test CLAP plugin with `NaN`/infinite `min_value`/`max_value`; confirm `ParamLane` creation and the save/load failure. I could not execute without a build/plugin.
- F2: a crafted clipboard string in a debug build to confirm the `track_offset` panic and the zero-duration trim underflow; release behaviour is wrap-around by language rules.
- Missing-media/relink UX for frozen renders and relative paths after moving a project (UI lane; model side checked).
- Export/collect-all path rewriting and the recovery dialog's project/time identification (UI/files lane; not fully audited here).
- Performance of the 100-snapshot history on a genuinely dense project (no measurement allowed in this read-only run).

### Top 3 risks in this lane

1. **P1 recording/undo:** undo/redo/history menu replace the project while a recording session is live; the finish path silently fails or attaches the take to the wrong track (F1).
2. **P2 untrusted clipboard:** foreign tagged JSON is inserted directly into the model and can panic on `track_offset`, inject invalid clip values, and underflow `trim_left` (F2).
3. **P2 freeze/tempo desync:** a frozen render is retimed as ordinary audio, so any BPM/tempo-map edit silently moves it out of alignment with the MIDI arrangement (F4).

**Verdict:** the core model is carefully built — CoW snapshots, whole-project sanitisation, non-destructive trim, atomic saves, and correct frozen fader gating are all real — but the undo integration has unguarded recording/gesture edges, the clipboard is a model bypass, and the ≥1-instrument invariant is not enforced. Persistence is torn-write safe but not fully crash-durable or finite-value safe on save.

## Agent A2 — Core timing, tempo & MIDI

- **Agent:** A2
- **Lane:** `daw-core` timing, tempo, intervals, SMF codec, lock-free command/telemetry types
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (branch `polish/m3-ui-followups`)
- **Date:** 2026-12-08
- **Method:** read-only static audit; no cargo/rustc/rustfmt/clippy/git-write commands run. Findings labelled **Verified** are full read-throughs of the reachable path; **Likely** means strong static evidence not executed. The working tree also contains untracked audit documents (`.opencode/`, `audit/`, `DEEP_ANALYSIS-*.md`); nothing in them was read until after my own findings were formed (see §7).

### 1. Files read (lane, end-to-end)

| File | Lines |
| --- | --- |
| `crates/daw-core/src/time.rs` | 568 |
| `crates/daw-core/src/tempo.rs` | 471 |
| `crates/daw-core/src/intervals.rs` | 87 |
| `crates/daw-core/src/midi.rs` | 407 |
| `crates/daw-core/src/command.rs` | 818 |
| `crates/daw-core/src/shared.rs` | 116 |
| `crates/daw-core/Cargo.toml` | 12 |

### 2. Supporting reads (outside lane; used only to trace call paths / data flow)

- `crates/daw-core/src/lib.rs` (full), `crates/daw-core/src/file_io.rs` (full)
- `crates/daw-core/src/model.rs` — `AudioClip`/`Clip` 260–454, `TransportState`/`Project`/`sanitized` 780–1119, `track`/`track_mut`/`add_clip` 1360–1419, 1540–1834, `compile_sequence` 2040–2168, trim tests 2160–2450, `add_audio_clip` 1660–1744
- `crates/daw-engine/src/sequencer.rs` (full, 1278), `graph.rs` (1–120, 280–513, 840–1519), `metronome.rs` (60–249), `tempo_clip.rs` (full), `clap_host.rs` (1660–1709)
- `crates/daw-ui/src/main.rs` (transport/engine-sync/tempo paths ~500–560, 640–720, 815–865, 1235–1264, 1840–1930, 2020–2170), `engine_commands.rs` (full), `tempo_lane.rs` (full), `project_files.rs` (715–781), `timeline.rs` (330–380, 2195–2224, 2330–2410), `recording.rs` (190–269, 905–935), `transport.rs` (500–589), `track_render.rs` (180–219)
- Root `Cargo.toml` (full), midly 0.5.3 dependency source (`~/.cargo/registry/.../midly-0.5.3/src/smf.rs`, relevant parse/collect sections) to verify malformed-file behaviour
- Tests in lane files and `sequencer.rs` were read to establish documented behaviour; **no test was executed**.

### 3. Coverage — checklist 2 (timing & tempo)

#### 2.1 Tick↔sample round-trip at multiple BPM/rates/PPQ
**Clean.** `time.rs:201-227` uses nearest rounding in both directions; `TempoMap` does the same with per-segment anchors (`tempo.rs:174-208`, `254-290`). The truncation/rounding guards are correct (`samples <= 0.0 || !finite → 0`).

Analytic check of worst realistic case: PPQ is fixed at 960 (`time.rs:7`); at the slowest supported rate (8 kHz) and `MAX_BPM=300` the step is `8000·60/(300·960) = 1.6667 samples/tick`. A tick→sample→tick round trip can then err by at most `0.5/1.6667 ≈ 0.30 tick`, so nearest rounding always recovers the same tick. At 44.1 kHz/123 BPM the step is `44_100·60/(123·960) = 22.4076 samples/tick`; max round-trip error `0.022 tick`. Exactness would only fail below ~4.8 kHz at 300 BPM, below every real device rate. Tests assert round trips at 44.1/48 kHz and 8/44.1/48/192 kHz maps (`time.rs:377-395`, `tempo.rs:428-457`), including a `tick > 2^53` anchor (`tempo.rs:459-470`). No mismatch found by inspection.

#### 2.2 Floor vs round used consistently
**Clean.**
- Scheduling uses round: `tick_to_sample` (`time.rs:201-212`, `tempo.rs:174-180`); `Sequencer::resync_event_idx` deliberately treats `sample == playhead` as pending via `partition_point(< playhead)` (`sequencer.rs:540-545`).
- Display uses floor: `playhead_tick_display` (`sequencer.rs:327-332`), `sample_to_musical_position` (`time.rs:275-283`), metronome beat lookup (`metronome.rs:213-221`).
- Chase compensates rounding by scanning `[tick-1, tick+2)` from `sample_to_tick_floor` (`sequencer.rs:570-575`), then filters precisely with `position(start) < target && position(end) > target` (`553-568`).
- `snap_tick` is nearest, `snap_tick_floor` is floor (`time.rs:151-172`); UI drags use floor and quantize uses nearest, which matches their semantics.
No place was found where a floor conversion is used for event scheduling without the ±1 window (or vice versa).

#### 2.3 Tempo-map insert/move rescaling
**Clean as arithmetic; adoption policy has a P2 (see P2-3).**
- `normalize_tempo_points` drops tick 0, sorts, last-duplicate-wins, then clamps (`tempo.rs:15-30`). Order of clamp-after-dedup matches the test (`tempo.rs:310-348`).
- `TempoMap::new` computes each segment's elapsed time from the previous stored change (`tempo.rs:68-90`) and `tick_to_seconds`/`tick_to_sample` add the pre-first-change time at the base tempo (`tempo.rs:136-143`, `174-180`). I checked continuity at the first change: at `tick = changes[0].tick` the map path `first_change_time(rate) + 0` uses the same arithmetic as `time::tick_to_sample` (`tempo.rs:240-244`, `293-295`), so there is no half-sample jump.
- UI edits remove the old point, push the new one, re-normalize, and call `Project::retime_audio_for_tempo` (`tempo_lane.rs:220-237`); audio seconds are preserved by `AudioClip::retime` (`model.rs:415-440`, test 2172–2200). MIDI is tick-based so no rescale is needed.
- Numeric example of the retime path: audio clip at tick 480, length 1920 at 120 BPM, `duration_secs = None`. Insert 60 BPM at tick 960. Old duration = 1.0 s; new end = 960 + 0.75 s at 60 BPM = 1680 ticks; `duration_secs = Some(1.0)` (`model.rs:2172-2185`). Correct.

#### 2.4 Loop wrap at exact end, zero-length, cursor past end
**Clean.** `next_loop_segment` (`time.rs:324-371`):
- `remaining_frames == 0` returns a zero step (guarded).
- `!loop_enabled || end <= start` renders linearly (zero-length/nested-invalid loop guard).
- cursor `>= end` wraps via `wrap_sample_in_loop` before computing the span.
- a buffer ending exactly on `loop_end` reports `hit_loop_end = true` and `next_cursor = loop_start` (test `time.rs:498-526`); multiple wraps in one buffer converge (`time.rs:506-525`).
- `Sequencer::process_block` splits at `next_change_sample` inside the span (`sequencer.rs:410-419`), so a tempo change inside a loop iteration is sample-split without a spurious wrap.
- the loop-end drain only forwards NoteOffs at `ev_sample <= loop_end_sample` and then releases/revives spanning notes via `release_source` + chase (`sequencer.rs:493-512`, `553-591`). Since `compile_sequence` guarantees start < end for every note (`model.rs:2066-2095`) and clips are clamped to `clip_end`, no stuck-note path was found.

One latent caveat (not a finding): `wrap_tick_in_loop`/`wrap_sample_in_loop` return the input unchanged for positions **before** the loop start (`time.rs:287-303`); they are not used by the engine (engine uses `next_loop_segment`), so this is only an API footgun.

#### 2.5 Snap / swing / grid / triplets
**Clean for what exists; no swing or triplet feature exists in the tree.** `GridDivision` has Bar/Beat/Eighth/Sixteenth/ThirtySecond/Off only (`time.rs:110-149`); grep across `crates/` for `swing`/`triplet` returns nothing. Snap arithmetic itself is overflow-safe: `snap_tick` computes in `u128` and clamps (`time.rs:153-163`); `snap_tick_floor` cannot overflow (`167-172`). The piano roll's "snap off + quantize" fallback to 1/16 exists at `piano_roll.rs:1311-1315`. Not a defect unless triplets/swing are advertised; I found no advertisement.

#### 2.6 Overflow in tick/sample arithmetic
**Core conversions safe; one cross-lane import path is not (P3-2).** All core conversions cast through `f64` and then `as u64`, which saturates in Rust; `tick as f64` loses precision only beyond ~10,000 years of musical time. `time.rs` guards zero sample rate. `snap_tick` uses `u128`. The only checked overflow is `model.rs:1576-1577` (`bars * bar_ticks`) fed by the SMF importer; see P3-2.

#### 2.7 BPM clamped at every entry
**Clean.**
- UI BPM drag: `DragValue::range(MIN_BPM..=MAX_BPM)` (`transport.rs:531-536`); tap tempo clamps (`transport.rs:109`, `562-564`).
- Tempo-lane editor: range + `normalize_tempo_points` (`tempo_lane.rs:198-205`, `231-234`).
- Load/import: `Project::sanitized` clamps `transport.bpm` (`model.rs:1009-1011`); tempo points are normalized/clamped (1011); MIDI import clamps both `bpm` from µs/beat and each point (`midi.rs:91-99`).
- Conversion entry points: `clamp_bpm` in `samples_per_beat`, `tick_to_sample`, `sample_to_tick`, `sample_to_tick_floor` (`time.rs:176-242`), and `TempoMap::constant`/`new` (`tempo.rs:68-99`). Non-finite falls back to 120.
No unclamped production path found. (Clamping *changes* extreme imported tempos; see P3-7 note.)

#### 2.8 Sample-accurate automation / MIDI chasing across loop and tempo changes
**Clean in the core/sequencer data structures.** `SequenceNoteIndex` precomputes spans and indexes NoteOns by `(track_id, note_id)` (`command.rs:116-156`); `swap_prepared_sequence` keeps only voices whose span actually contains the new playhead (`sequencer.rs:278-307`); loop wrap and seek both release, resync and chase (`sequencer.rs:425-432`, `493-512`). Automation is evaluated per 256-frame chunk when any lane is active (`graph.rs:1020-1025`), i.e. ~5.3 ms at 48 kHz, not sample-accurate — a deliberate cost/accuracy trade; no defect found in the interpolation or loop remapping (`automation_value` clamps and flat-holds, `model.rs:772-788`). Pitch-bend/CC state is not sequence data at all (see P2-1), so "chase bend after a jump" is currently not applicable.

### 4. Coverage — checklist 5 (persistence & SMF)

- **Round-trip of notes/tempo/name:** verified by read-through of `midi.rs:68-177` and `186-302` and the round-trip test (`midi.rs:322-359`). Notes are re-created at absolute ticks, velocity/pitch preserved, track names preserved. Tempo points that are exactly representable in MIDI µs/beat (e.g. 125, 150) round-trip exactly; arbitrary BPM is quantised to µs by the format (`midi.rs:192`, `216`) — inherent, P3 note.
- **Bend/CC/program/channel:** **not persisted** (P2-1).
- **Meter:** written on export, **ignored on import** (P2-2).
- **Malformed/truncated:** no panic path in `midi.rs` (no production `unwrap`/`expect`/`panic!`; `Smf::parse` returns `Result`), but malformed data is silently *accepted partially* because midly is compiled without `strict` (P3-1), and a crafted large file can OOM/overflow (P3-2).
- **Tempo adoption:** inconsistent guard (P2-3).
- **SMPTE timing:** correctly rejected with an actionable error (`midi.rs:70-73`, `43-48`). **Clean.**
- **PPQ rescale:** absolute ticks are rescaled, not deltas, so no accumulated drift (`midi.rs:86-88`, `311-316`); test 480→960 PPQ (`midi.rs:361-406`). **Clean.**
- **Atomic write:** MIDI export goes through `write_atomically` (`midi.rs:304-309` → `file_io.rs:40-44`). **Clean.**

### 5. Coverage — checklist 1 for `command.rs` / `shared.rs`

- **No locks on the RT path:** `command.rs` and `shared.rs` contain no `Mutex`/`RwLock`/`Condvar`/channel. All shared state is atomics (`command.rs:451-706`) or `rtrb` queues owned by `graph.rs` (`graph.rs:30-31`, `897-902`).
- **Bounded queues:** command/midi/garbage/CLAP rings are 512 slots; garbage has a further 16 fixed overflow slots (`graph.rs:30-31`). `Garbage` is moved by value, no allocation in `retire_garbage` (`graph.rs:1491-1516`).
- **Allocation-free construction/publish:** `SharedTelemetry::publish` takes slices and does atomic stores/CAS only (`command.rs:544-600`); `PreparedSequence`/`PreparedAudioClips` are built UI-side (`command.rs:106-113`, `209-224`); the audio side only swaps/replaces them (`sequencer.rs:255-307`, `graph.rs:1384-1410`). `atomic_max_f32` is a CAS loop over `AtomicU32` (`command.rs:683-706`), no allocation.
- **Telemetry consistency:** writer seqlock pattern `odd → fence(Release) → payload Relaxed → sample_position Release → even Release` (`command.rs:562-599`); reader uses `Acquire` generation, Relaxed payload, `Acquire` fence, re-check (`647-679`). This is the standard reader-side fence pattern; no torn-snapshot or wrap concern in practice. Peak reset (`swap(0)`) is racy with publish by design (meter maximum, not exact accounting) and re-checks the slot's `track_id` to discard a reassigned slot (`625-644`).
- **Overflow/backpressure semantics:** `record_dsp_load` max-merges and counts `>1.0` overruns (`command.rs:533-542`); leaked garbage is counted, not freed on the audio thread (`graph.rs:1491-1516`). UI-side `EngineCommands` retries pushes each frame (`engine_commands.rs:21-41`); `drain_engine_queues` calls `flush()` every frame (`main.rs:1235-1244`).
- **Checklist 1 print-level cleanliness:** production code in `command.rs`/`shared.rs`/`intervals.rs` has no `unwrap`/`expect`/`panic!`/`unsafe` (only tests and `unwrap_or*` methods). **Clean.**

**Verdict for checklist 1:** the types and their RT contract are sound. Adjacent back-pressure policy (unbounded UI pending deque; per-block drain bounded only by ring capacity) is listed as a lead, not a core-type defect.

### 6. Findings

#### P2-1 — SMF import/export drops every channel-voice datum except notes (CC, pitch bend, program, aftertouch, channel identity)

- **Where:** `crates/daw-core/src/midi.rs:108-136` — only `NoteOn`/`NoteOff` are matched; `MidiMessage::ControlChange`, `PitchBend`, `ProgramChange`, `ChannelAftertouch`, `PolyAftertouch` fall into `_ => {}` (`:133`), and all non-Midi/known meta events fall into `_ => {}` (`:136`). `ImportedMidiTrack` has only `name/notes/length_ticks` (`:15-20`). Export emits only `TrackName`, `NoteOn`, `NoteOff`, `EndOfTrack` (`:230-296`), one channel per project-track index (`:231`).
- **Confidence:** Verified (full read of importer/exporter; `model.rs` has no CC/bend lane for MIDI clips, so there is no downstream sink either).
- **Reachable path:** `File → Import MIDI` → `project_files.rs:757-780` → `import_midi_file` (`midi.rs:180-183`) → `import_midi_bytes`; `Export MIDI` → `project_files.rs:725-743` → `export_project_to_midi_bytes`.
- **Impact:** a performance that uses sustain (CC64), modulation (CC1), volume (CC7) or pitch bend imports as bare note on/offs. Re-exporting the project permanently destroys the controller data. Program changes are dropped, so every imported instrument track plays the project's default synth patch; channel identity is dropped on import and reassigned as `track_index % 16` on export, so a GM file's channel-10 drums become a melodic track (and move channel) on re-export. This is silent: the status bar only reports "Imported N of M MIDI tracks".
- **Fix direction:** add per-track MIDI controller data to `ImportedMidiTrack` (at minimum `(tick, channel, kind, value)` plus program/channel), define a clip-level CC/pitch-bend representation (or a project-level "MIDI passthrough" lane), and emit those events in `export_project_to_midi_bytes`. If preserving CC is out of scope, emit a prominent import warning listing the dropped event classes and document the loss. Test: import a file containing CC64-down/CC64-up, a pitch bend and a program change, then re-export; compare the event set (or at least assert warning text).

#### P2-2 — SMF time signature is written on export but ignored on import; non-4/4 content lands on the wrong bar grid

- **Where:** import has no `MetaMessage::TimeSignature` arm (`midi.rs:90-137`, fallthrough at `:136`); export writes the project meter (`midi.rs:193-209`). Import then rounds clip length with the **project's** bar, not the file's (`model.rs:1566-1577`).
- **Confidence:** Verified.
- **Reachable path:** import a 3/4 or 6/8 `.mid` into a fresh 4/4 project (or re-import OverDAW's own 3/4 export into a 4/4 project) via `project_files.rs:757-780`.
- **Impact (numeric):** a 3/4 bar is `3 × 960 = 2,880` ticks; a 4/4 project bar is `4 × 960 = 3,840`. `import_midi` computes `bars = ceil(2880/3840) = 1`, `clip_len = 3840`. The imported 3/4 bar therefore occupies ticks 0–2,880 of a 3,840-tick clip: a 960-tick silent tail, bar lines 960 ticks late relative to the music, and every subsequent 3/4 bar accumulates the same 960-tick offset (two 3/4 bars = 5,760 ticks, i.e. 1.5 project bars; four = 11,520 = 3 project bars). Looping the clip inserts 960 ticks of silence per loop. For 6/8 the same arithmetic applies (`ticks_per_bar = 2,880`).
- **Fix direction:** parse the first `TimeSignature` meta (conductor track preferred, else first track) into `ImportedMidi { time_signature: Option<TimeSignature> }`; adopt it under the same empty-project guard as tempo, and round clip length with the imported signature when adopted. Test 3/4 and 6/8 export→import→export.

#### P2-3 — MIDI tempo adoption is asymmetric: MIDI notes block it, audio clips do not

- **Where:** `crates/daw-core/src/model.rs:1550-1563`. `has_existing_notes` only scans `track.clips[..].notes` (`:1551-1555`); the guard is `!has_existing_notes && self.tempo_points.is_empty() && let Some(bpm) = imported.bpm`, then `transport.bpm` is overwritten and `retime_audio_for_tempo` runs (`:1558-1563`). Audio clips live in `track.audio_clips`/`track.frozen` and are never consulted.
- **Confidence:** Verified (call path read; `retime_audio_for_tempo` at `model.rs:880-894`).
- **Reachable path:** an audio-only project (recorded WAV, no MIDI notes, no tempo points) → `File → Import MIDI` at a different BPM (`project_files.rs:757-780` → `import_midi`).
- **Impact (numeric):** a 4-bar 4/4 drum loop at 90 BPM is `16 beats × 60/90 = 10.6667 s = 15,360` ticks. Import a MIDI file at 140 BPM: the project tempo jumps to 140 and `retime` preserves the clip's 10.6667 s, so its tick length becomes `10.6667 × 140 × 960/60 = 23,893` ticks ≈ **6.22 bars** at 3,840 ticks/bar. The loop no longer ends on a bar line, and the grid/metronome jump from 90 to 140 without a prompt. Conversely, adding a single MIDI note to the project blocks adoption, so the same file then plays at the project's 90 BPM. Behaviour depends on which kind of content the project happens to contain.
- **Fix direction:** define one adoption rule and apply it to both content kinds (count non-empty `audio_clips`/`frozen` as musical content, or always ask: "Use file tempo (140) / Keep project tempo (90)"). Test both audio-only and note-containing projects.
- **Note:** this is the only finding in my report whose anchor is outside the lane list (`model.rs`); it is nonetheless the tempo-adoption rule my checklist explicitly asks to verify. Cross-check with the model/persistence lane.

#### P3-1 — Malformed/truncated SMF is silently partially imported (midly built without `strict`)

- **Where:** `crates/daw-core/src/midi.rs:68-73` (`Smf::parse(bytes)?`); `crates/daw-core/Cargo.toml:10` and root `Cargo.toml:25` (`midly = "0.5"`) leave midly's default features on. `strict` is **not** enabled.
- **Confidence:** Verified against midly 0.5.3 source: in non-strict mode `EventIter::into_vec` stops reading a track at the first malformed event (`smf.rs:757-776`), `Chunk::read` substitutes the remainder of the file when a declared chunk length runs past EOF (`smf.rs:450-466`), invalid chunks/duplicate headers are ignored, and `validate_smf` only rejects wrong track counts under `strict` (`smf.rs:242-254`). Therefore a truncated file returns `Ok` with a shortened last track.
- **Reachable path:** `File → Import MIDI` on a truncated/corrupt `.mid` → `import_midi_bytes` returns `Ok` → status reports "Imported N of M MIDI tracks" with no error.
- **Impact:** silent note loss and silent tempo-point loss; the user believes the import is complete, then saves over the only copy.
- **Fix direction:** enable `midly`'s `strict` feature (`midly = { workspace = true, features = ["strict"] }` in `daw-core`, or add `features = ["strict"]` to the workspace entry) so parse errors surface; alternatively pre-validate chunk lengths against EOF and treat any short read as an error. Add tests with a truncated header, a truncated track chunk, and an invalid running-status byte.

#### P3-2 — Crafted SMF can exhaust memory and overflow the imported clip-length multiplication

- **Where:** whole-file read `midi.rs:180-183`; `Smf::parse` `midi.rs:69`; `rescale_tick` `midi.rs:311-316`; `bars * bar_ticks` `model.rs:1576-1577`.
- **Confidence:** Likely (arithmetic verified; needs a crafted file and enough RAM for midly's event Vec to be reached before the overflow).
- **Mechanism / numbers:** with source `PPQ = 1` (`Timing::Metrical(1)`, legal in the header) `rescale_tick` multiplies source ticks by 960. `abs_src_tick` accumulates `u28` deltas (max 268,435,455). About **71.6M maximum deltas** reach `u64::MAX/960 ≈ 1.92e16` source ticks; at a minimum of 4 bytes/event (4-byte delta + running status + 2 data bytes is actually 6–7) that is still ≥ ~290 MB of file, ~430–500 MB realistically. `rescale_tick` then saturates/approaches `u64::MAX`, `bars = length_ticks.div_ceil(3840)` ≈ 4.8e15 and `bars * 3840` overflows `u64` — debug panic at `model.rs:1577`, release wrap to a tiny clip. Independently, midly reserves `raw.len()/3` `TrackEvent`s (dependency `smf.rs:753-760`) with ~24–32 bytes each, so the same file drives a ~2 GB parse allocation on the UI thread.
- **Impact:** debug builds panic on import; release builds silently create a wrong-length clip and then allocate several times the file size (UI freeze/OOM) before any validation.
- **Fix direction:** cap SMF file size, event count and maximum track length on import (a project already has `MAX_TRACKS`); use `checked_mul` and reject `length_ticks` above a sane limit (e.g. 24 h of ticks) with an actionable error; parse with a bounded reader or `SmfBytemap` if possible. Test `rescale_tick`/`bars` boundary directly and a fuzz corpus of truncated/huge-delta headers.

#### P3-3 — u28 delta truncation shifts every later exported event earlier

- **Where:** tempo deltas `midi.rs:211-222`; note deltas `midi.rs:265-283`.
- **Confidence:** Verified static.
- **Mechanism:** `delta = delta.min(0x0FFF_FFFF)` but `last_tick = point.tick` / `prev_tick = tick` stores the **unclamped** tick. Every subsequent delta is therefore relative to a tick that was never emitted.
- **Impact (numeric):** `0x0FFF_FFFF × 1/960 beat / (120/60) = 139,810 s ≈ 38.8 h` at 120 BPM. A project with a gap larger than that exports later events `(gap − 268,435,455)` ticks early. Pathological but a real correctness bug in the codec.
- **Fix direction:** split long gaps with harmless meta events, or return a typed `MidiFileError` when a delta exceeds u28; add a test with a gap just above the limit.

#### P3-4 — Tempo-map-only MIDI files cannot be imported, with a misleading error

- **Where:** `midi.rs:156-165` only pushes tracks with notes (`if !notes.is_empty()`); `project_files.rs:757-780` restores the pre-import project when `imported.tracks` is empty and reports "No MIDI tracks imported. The file is empty or the track limit was reached."
- **Confidence:** Verified.
- **Reachable path:** import a `.mid` containing only `Tempo`/`TimeSignature` meta (a common way to share a tempo map) into an empty project.
- **Impact:** the tempo adoption is applied inside `Project::import_midi` and then thrown away by the rollback; the user gets a false "file is empty" message even though the file parsed and had tempo events.
- **Fix direction:** allow a tempo-only result to apply `bpm`/`tempo_points` under the adoption rule and report "Imported tempo map (N changes)"; distinguish "no notes" from "track limit reached" in the status. Test a tempo-only SMF.

#### P3-5 — `TempoMap` is cloned, normalized and re-sorted on every call; `Project::tempo_map()` runs per UI frame

- **Where:** `tempo.rs:68-90` (`points.to_vec()`, `normalize_tempo_points`, push per change), exposed by `Project::tempo_map` (`model.rs:875-877`). Per-frame call sites: `main.rs:1853` (transport row) and `timeline.rs:367` (timeline draw), plus recording/tempo paths.
- **Confidence:** Likely (mechanism verified; frame-time impact unmeasured).
- **Impact (numeric):** 5,000 imported tempo events = 80 KB copy + ~5,000·log₂(5,000) ≈ 61k comparisons per call; ≥2 calls/frame at 60 fps ≈ 7.3M comparisons/s and ~9.6 MB/s of allocation churn. Default projects (0–5 points) are negligible; rubato-heavy MIDI imports would add avoidable frame time and allocator pressure on the UI thread.
- **Fix direction:** cache the `TempoMap` on `Project` with a tempo revision bump on `tempo_points`/`transport.bpm` edits, or accept a pre-sorted `&[TempoPoint]` fast path that skips `to_vec`+sort when the points are already normalized. Pair with a profile on a 5k-point project before changing the architecture.

#### P3-6 — `Command::SetBpm` silently does nothing for any project with tempo points

- **Where:** `command.rs:292-293` documents "Update tempo in BPM"; `graph.rs:1274-1276` forwards to `Sequencer::set_bpm`; `sequencer.rs:126-136` returns early when `!self.tempo_map.is_constant()`.
- **Confidence:** Verified. UI currently uses `SwapTempoMap` (`main.rs:713-715`, `1879-1883`), and `Command::SetBpm` is only sent by `engine_commands.rs` tests, so this is not user-reachable today.
- **Impact:** the lock-free API has a public command with surprising semantics; a future UI path or external embedder that sets only BPM will keep playing at the old tempo while the caller believes it changed it. The test at `sequencer.rs:917-989` only covers the constant-map path.
- **Fix direction:** either remove `SetBpm` (and its coalescing arm) in favour of `SwapTempoMap`, or implement it as "rebuild a map with the new base BPM at the same playhead" and document the tempo-point behaviour; add a non-constant-map test.

#### P3-7 — Non-power-of-two time signatures are accepted but truncated/misrepresented

- **Where:** `time.rs:43-52` uses integer division `(PPQ*4)/denominator`; `time.rs:50-52` then multiplies by the numerator. `midi.rs:194` writes `denominator.trailing_zeros().min(7)` as the SMF denom power. `Project::sanitized` only enforces `denominator >= 1` (`model.rs:1013-1015`).
- **Confidence:** Verified (arithmetic); reachable only via hand-edited/corrupt project JSON (the UI meter dropdown offers standard power-of-two values, and SMF import ignores meter entirely — P2-2).
- **Impact:** denominator 7 → `3840/7 = 548` ticks/beat instead of 548.57, so a 7-beat bar is 3,836 ticks rather than 3,840 (−4 ticks/bar, 0.10%); denominator 3/6/12 exports as 1/4/8. Denominator 0 is silently treated as 1 (a 3,840-tick "beat"). Any of these makes bar lines drift for a malformed project.
- **Fix direction:** validate `TimeSignature` against a supported set in `Project::sanitized` and on import (reject with an actionable error or snap to the nearest supported meter); use a rational/f64 tick calculation if arbitrary denominators are intended. Test denominator 3, 7, 0.

### 7. Leads not yet traced (hypotheses, not findings)

1. **`tick_delayed_by` exact-multiple-of-loop-length edge** (`sequencer.rs:344-362`): when `(delay − (playhead − loop_start)) % loop_len == 0`, `sample = end − 0 = end`, and `sample_to_tick(end)` returns the loop-end tick rather than the loop-start tick. Automation/fader values for the frame heard at the wrap could then use the end-of-loop automation value for one chunk. Requires a PDC latency that is an exact multiple of the loop length. Cross-lane (sequencer), impact Unknown.
2. **Per-block command drain budget** (`graph.rs:1217-1218`, ring capacity 512 at `graph.rs:30`; UI backlog `engine_commands.rs:8-41` is an uncapped `VecDeque`): if the audio callback stalls, the UI backlog can grow without bound, and when the callback recovers up to 512 commands (some expensive, e.g. sequence/CLAP node swaps) are applied in one block, risking a deadline overrun. I did not measure a realistic flood; the UI does coalesce common commands and flushes every frame. Cross-lane.
3. **`Shared<Track>` copy-on-write deep clone** (`shared.rs:54-58`): any `track_mut()`/`&mut **track` forces `Arc::make_mut`, cloning the whole `Track` (clips, notes, audio-clip Vecs) whenever a history/saved snapshot still shares it. Not a core-lane defect and the COW design is sound, but it is a footgun for per-frame mutable access; the prior synthesis records such a path in `clap_ui.rs` (other lane). Worth a profile on a 100k-note track before relying on COW for undo memory.
4. **Nondeterministic note IDs for notes left open at EOF**: `midi.rs:142-154` iterates a `HashMap` when closing open notes, so IDs/order for those notes vary between runs (events are later sorted by start/pitch, so playback is unaffected). Cosmetic reproducibility issue; not worth a finding.
5. **`TempoMap` tick-0 points are silently dropped** (`tempo.rs:18`), including a point whose BPM differs from `transport.bpm`. Documented ("base tempo at tick zero"), but a programmatic caller that passes a tick-0 change gets no warning. Consider a debug assert or an `Option<f64>` base parameter.
6. **SMF Format 2 (Sequential) is not rejected:** `import_midi_bytes` never inspects `smf.header.format` (`midi.rs:68-73`); each pattern is merged as a parallel track at tick 0. Format-2 files are rare; unverified whether any user-facing tooling produces them. If confirmed, reject with the existing `UnsupportedTimecodeTiming`-style error or import each sequence separately.

### 8. Unknowns needing a device, ear or manual DAW run

- **Audible loop-seam click:** `process_block` calls `release_source(Sequencer)` on every loop wrap (`sequencer.rs:509`); the synth's release envelope should hide it, but I could not listen. Manual: loop a sustained/legato note across the boundary at high BPM and listen for a click.
- **Truncated-file UX:** exact behaviour of midly on the user's real corrupt files (my P3-1 is from dependency source, not an executed import).
- **Rubato MIDI import:** whether a 5k-tempo-point file actually causes UI frame drops (P3-5 is unmeasured).
- **PDC/loop exact-multiple case:** needs a host with a known plugin latency and a loop whose sample length equals that latency (lead 1).
- **Third-party SMF quirks:** files with duplicate headers, unexpected chunk IDs or running-status resets; non-strict midly silently ignores these (P3-1).
- **GM playback expectations:** whether users expect channel-10 drums/GM programs; that determines whether P2-1 is a data-loss bug or a documented scope limit.

### 9. Top 3 risks in this lane

1. **SMF fidelity is note-only (P2-1 + P2-2):** controller/pitch-bend/program/channel data and the time signature are silently lost on import, and the meter loss shifts every non-4/4 bar. This is the largest user-visible correctness gap in the subsystem.
2. **Tempo adoption is state-dependent (P2-3):** importing MIDI into an audio-only project silently replaces the project tempo and re-bars the audio; importing into a project with one note does not. Users cannot predict the result and are not warned.
3. **Malformed/oversized SMF handling (P3-1/P3-2):** corrupt files are partially imported with a success message, and a crafted file can OOM the UI or overflow the clip-length multiplication. A trust boundary with no size/event cap.

**Subsystem verdict:** the core timing/tempo math in this lane is **healthy** — round-trip, loop-boundary, tempo-boundary and BPM-clamping evidence is strong, and the lock-free command/telemetry types are sound. The weaknesses are at the **SMF trust boundary and in tempo-adoption policy**, not in the tick/sample arithmetic.

### 10. Brief comparison with prior audit (formed after the findings above)

The untracked `DEEP_ANALYSIS-2026-12-08-synthesis.md` independently lists a P2-6 "SMF import/export drops meter, controllers, pitch-bend and channel identity… tempo adopted only into a note-less, tempo-point-less project" — same mechanisms I found, with the same `midi.rs:90-137`/`engine_commands` anchors, so that item is corroborated. Its timing verdict ("Core conversions/boundaries tested; 0 round-trip mismatches") matches my independent clean result. My additional items beyond that summary are the strict-mode truncation mechanism (P3-1), the crafted-file clip-length multiplication (P3-2), the `SetBpm` no-op (P3-6), the per-frame `TempoMap` rebuild (P3-5), and the tempo-only import rollback (P3-4). I did not read the other two audit files in detail.

## Agent A3 — Engine RT callback, graph & sequencer

- **Agent:** A3 (independent subagent, read-only)
- **Lane:** `crates/daw-engine/src/host.rs`, `graph.rs`, `sequencer.rs`, `lib.rs`, `Cargo.toml` — checklists 1 (RT callback), 3 (PDC/routing/freeze/sidechain), 9 (per-callback scaling/backpressure)
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` — “Review fixes: contain status pill width, viewport-based dialog scroll heights”, branch `polish/m3-ui-followups`. `git status` shows only untracked audit/skill files; the lane sources were not modified.
- **Date:** 2026-12-09
- **Commands run:** none that write. Read-only `git rev-parse`/`git status`; no cargo/rustc/clippy/fmt/build/test. All claims below are static, source-anchored; any “pass” claim from another agent’s run is not repeated as mine.
- **Method:** read the five lane files end-to-end (4,898 lines), then followed every callback callee and data flow into `fx.rs`, `metronome.rs`, `synth.rs`, `audio_input.rs`, `clap_host.rs`, `export.rs`, `daw-core` (`command.rs`, `tempo.rs`, `time.rs`, `intervals.rs`, `model.rs`), and the UI producers/consumers (`main.rs`, `engine_commands.rs`, `track_render.rs`, `media.rs`, `recording.rs`, `audio_settings.rs`, `transport.rs`). I also read the installed `clack-host 0.2.0` and `cpal 0.18.2` sources where the engine relies on their contracts. I formed my findings before briefly comparing the prior `audit/2026-12-08/01` report; every finding below is re-derived from source and cited independently.

### 1. Files read

Lane files, fully read (including tests):

1. `crates/daw-engine/src/host.rs` (288 lines)
2. `crates/daw-engine/src/graph.rs` (3,287 lines)
3. `crates/daw-engine/src/sequencer.rs` (1,278 lines)
4. `crates/daw-engine/src/lib.rs` (45 lines)
5. `crates/daw-engine/Cargo.toml` (31 lines)

Supporting files read (full or targeted; the exact sections used are cited in the findings):

- `crates/daw-engine/src/fx.rs` (1-130, 230-389, 440-559; remaining sections located via grep), `metronome.rs` (all 359), `audio_input.rs` (30-419), `synth.rs` (150-514), `clap_host.rs` (process/rack/latency/port/teardown sections, ~40-52, 1080-1592, 1594-1661, 1669-1748, 1820-2170; plus existing test scaffolding), `export.rs` (216-570), `midi_in.rs` (100-306)
- `crates/daw-core/src/command.rs` (20–818), `tempo.rs` (1–369), `time.rs` (170–371), `intervals.rs` (all 87), `model.rs` (385–1189, 2058–2147), `shared.rs` (all 116)
- `crates/daw-ui/src/engine_commands.rs` (all 212), `main.rs` (615–874, 1240–1299), `track_render.rs` (120–368), `media.rs` (99–131), `recording.rs` (470–549, 905–934), `audio_settings.rs` (60–254), `transport.rs` (108–215), `mixer.rs` (350–599)
- Root `Cargo.toml`, `crates/daw-ui/Cargo.toml`
- External (contract evidence): `~/.cargo/registry/.../clack-host-0.2.0/src/{plugin.rs,plugin/instance.rs,process.rs}`; `cpal-0.18.2/src/host/{alsa/mod.rs,wasapi/device.rs}`

### 2. Coverage — checklist questions worked

#### 2.1 Callback call graph (verified from source)

```
CPAL output callback  host.rs:279-281  (language: engine.render_interleaved_with(data, channels, T::from_sample))
└─ AudioEngine::render_interleaved_with            graph.rs:991-1116
   ├─ monotonic_ns()                               graph.rs:997
   ├─ flush_garbage_overflow                        graph.rs:998 / 1519-1536   (32 slots, break on full)
   ├─ drain_commands                                graph.rs:999 / 1217-1413   (while-pop, ≤512 ring entries)
   │  ├─ mixer upsert/remove/routing, synth/filter/master param setters
   │  ├─ sequencer.swap_sequence / swap_prepared_sequence / swap_tempo_map
   │  └─ retire_garbage / retire_clap_garbage       graph.rs:1491-1517 → node.stop_processing() 1506
   ├─ drain_clap_commands                           graph.rs:1000 / 1415-1481  (while-pop, ≤512)
   │  ├─ swap_node / take_track                     clap_host.rs:1901-1942
   │  ├─ refresh_instrument_notes → chase_at        graph.rs:1483-1489
   │  ├─ SetBypassed → node.reset()                  clap_host.rs:1945-1954
   │  └─ SetMonitor Box swap + monitor garbage ring  graph.rs:1467-1475
   ├─ drain_midi_events                             graph.rs:1001 / 1147-1215  (≤512)
   ├─ mixer.reset_block_peaks                       graph.rs:1002
   └─ while remaining: chunk = min(remaining, 8192 or 256)   graph.rs:1021-1025
      ├─ apply_automation                           graph.rs:1029-1032 / 390-451
      ├─ metronome.begin_block                      graph.rs:1035
      ├─ count-in split loop → sequencer.process_block  graph.rs:1039-1056 / sequencer.rs:375-518
      │  └─ per inter-event gap: TrackMixer::render_chunk  graph.rs:569-774
      │     ├─ metronome.render                     graph.rs:583
      │     ├─ any_solo + latencies                 graph.rs:585-588
      │     ├─ bind/clear return inputs             graph.rs:591-607
      │     ├─ per in-use track (instruments then returns)
      │     │  ├─ synth.render_add + audio clips + monitor  graph.rs:661-680
      │     │  ├─ dry_compensation + CLAP instrument + filter + CLAP effects  graph.rs:682-706
      │     │  ├─ track_compensation                graph.rs:709-718
      │     │  ├─ per-sample fader/pan, send taps, peaks     graph.rs:734-768
      │     │  └─ (instrument tracks) return_alignment      graph.rs:755-760
      │     └─ monitor discard if unheard           graph.rs:771-773
      ├─ master_delay.process_block                 graph.rs:1058-1062
      ├─ master_reverb.process_block                graph.rs:1063-1067
      ├─ metronome.mix_into(total_latency)          graph.rs:1068-1074
      ├─ master gain smoothing + soft clip + interleave     graph.rs:1079-1104
      └─ sample_position / dsp load
   └─ publish_telemetry                             graph.rs:1118-1145
```

Adjacent threads: MIDI input (`midi_in.rs:246-273`, `try_lock` handoff only), input capture (`audio_input.rs:157-185`, rtrb producers), UI command producers (`engine_commands.rs`), UI telemetry/garbage consumers. None touch engine state except through `rtrb`/atomics.

#### 2.2 Checklist 1 — allocation, locks, panics, unbounded work, formats, inversion

- **Allocations on the render path: clean.** The pre-test render code uses only slices, preallocated scratch (8192 f32 pairs: `graph.rs:232-233`, CLAP scratch `clap_host.rs:1842-1843`), fixed arrays, and moves. `vec!`/`Box::new` in the lane are construction-only (`TrackMixer::new` 216-241, `TrackChannel::new` 100-124, `create_empty` 891-949, `from_project_with_audio` 861-862); the only heap traffic during render is moving `Box`es/`Vec`s into the garbage ring (no allocation), and `std::mem::forget` on overflow (deliberate leak, 1499-1500/1514-1515). No `format!`/`to_string`/`println!` under the callback. `monotonic_ns` is a `OnceLock<Instant>` initialized by the app at `main.rs:147`, then a vDSO read.
- **Locks/blocking: clean in my lane.** No `Mutex`/`RwLock`/channel waits/file IO in `graph.rs`, `sequencer.rs`, `host.rs`; UI↔engine uses `rtrb` (512-entry rings, `graph.rs:897-902`). Telemetry is atomics (`daw-core/src/command.rs:474-680`). MIDI handoff uses `try_lock` only on the MIDI thread. The remaining blocking risk is third-party CLAP `process()`/`stop_processing()` inside the callback — plugin-controlled, inherent (leads).
- **Panics: no reachable panic found in the lane.** No `unwrap`/`expect` in production code in `host.rs`, `graph.rs`, `sequencer.rs` (grep hits are tests; the only `expect` near the path is `clap_host.rs:1919,1922`, provably `Some`). I traced every index/arithmetic site: `output[frame_offset*channels..]` is bounded by `total_frames = len/channels` (1009,1076-1077); `scratch[..chunk]` ≤8192 (1027,1033); `CompensationDelay` cursor ∈[0,delay) (fx.rs:31-49); `hermite_at` uses `get()` (graph.rs:1725-1737); clip env subtraction is guarded by `s < clip_end` (1644-1695); sequencer slices are bounded by `remaining`/`seg_frames` (sequencer.rs:402-517); `next_change_sample` returns a boundary *strictly after* the sample (daw-core/tempo.rs:223-233), so `boundary - seg_start` is ≥1 (sequencer.rs:410-419); `next_loop_segment` never returns 0 frames while remaining>0 (daw-core/time.rs:324-371); `clamp_playhead_below_loop_end` subtracts 1 only from a validated `end>start` (sequencer.rs:534-538); MIDI pitch is clamped before the 128-entry table (graph.rs:1151-1175). Float→int casts saturate.
- **Unbounded work:** the render itself is bounded by fixed caps (16 tracks, 4 returns, 4 effects/track, 16 voices/track, 8 param lanes, 256 CLAP events/node, 64 held notes/node, 16+16 garbage overflow slots). The real scaling costs found are the event-split multiplier (P2-6), the sync burst (P2-7), the library-only legacy paths (P3-3), and per-track overlapping clips (lead). `drain_commands`/`drain_clap_commands` are capped by the 512-entry ring but drain the whole ring in one callback.
- **Format assumptions:** any callback size is chunked at `MAX_BLOCK_FRAMES=8192` (`graph.rs:26,1025-1027`) and CLAP nodes clamp to their activation `max_frames` (8192; `clap_host.rs:1464-1467`). Mono is down-mixed at the output (`graph.rs:1095-1096`); >2 channels are zero-filled (1100-1102). Every handled sample format is mapped (`host.rs:187-246`). There is no mid-stream rate change: the engine is constructed at the device rate and a device switch recreates it (`host.rs:217`, `main.rs:615-689`); `Sequencer/Synth/Filter::set_sample_rate` exist but have no callers.
- **Panic/format gaps:** the device default config is used as-is, so a mono default config stays mono even if stereo is supported (P3-6); a hardware callback length not divisible by `channels` drops the remainder (cosmetic; CPAL always delivers whole frames).
- **Priority inversion:** no in-tree RT priority request in the default build (P2-4); UI workers (decode/render/scan) are normal priority; the CPAL stream drop is a UI-thread join (safe for the callback, relevant to P1-1); telemetry seqlock reading spins on the UI thread (P3, not RT).

#### 2.3 Checklist 3 — PDC, routing, freeze, sidechain

- **PDC math within the cap is correct and tested.** Chain latencies: `uncapped_latencies` takes the max instrument+effect chain over non-return tracks and the max effect chain over returns (`graph.rs:261-277`). Per track: dry is delayed by instrument latency (`graph.rs:682-686`), effects run, then `track_compensation = track_latency - (instrument+effects)` (709-718); sends are tapped after that, and the dry path is delayed by `return_latency` (`return_alignment`, 755-760). Returns apply `return_compensation = return_latency - effect_latency` (709-713). Total output latency = track+return (280-283), and the metronome is delayed by exactly that (1068-1074). The tests assert dry+wet land on the same frame (`graph.rs:3077-3156`), cross-track alignment (`3202-3286`), and per-stage automation delays (1761-1836). Master rack has no CLAP nodes (only zero-latency built-in delay/reverb), so no additional PDC term.
- **Routing gains/pans verified:** equal-power pan (`graph.rs:168-179`), clamped volume/pan (1539-1553), 10 ms gain/send smoothing (`compute_gain_smooth_coeff` 1570-1573, per-sample 734-754), mute/solo gate (`target_gains` 158-180), returns solo-safe (`any_solo` excludes returns 301-305), sends are post-fader and post-mute (734-754), and muted return = silent. Tests assert post-fader sends/solo-safe returns (`2437-2476`) and mute/solo isolation (`1897-1965`).
- **Freeze is consistent:** the freeze render is produced by `export_tracks_to_wav`, which explicitly includes the track's inserts, faders, pan, automation (`export.rs:216-221,233-247`); frozen playback bypasses synth/filter/CLAP and uses `(gate,gate)` unity gain (`graph.rs:165-167,663-706`), so fader/pan are not applied twice. Bounce sets the new track volume to `sqrt(2)` to cancel the equal-power center law (`track_render.rs:238-240`). PDC treats frozen tracks as zero-latency sources, and the frozen file is a song-start-aligned render, so alignment is right.
- **Sidechain / groups:** not implemented anywhere (`grep` over `crates/` finds no sidechain; `TrackKind` is Instrument/Return only, no group type). No claim to verify; aux input ports are nonetheless silently zero-filled (P1-2).
- **Interesting gap:** a seek/stop resets the engine’s compensation delays but not plugin-internal latency state, and an effective-latency change re-primes the engine’s delays under the mix (P2-2/P2-3). Capped chains are not compensated and the warning direction is wrong (P2-1).

#### 2.4 Checklist 9 — per-callback cost and back-pressure

- **Fixed cost:** ~16 “empty” tracks still run per-sample gain/peak loops and per-track filter calls; automation forces 256-frame chunks (5.33 ms at 48 kHz) so master FX and all plugins are called 32× per 8192-frame block; with automation, metronome/master FX per-chunk setup repeats. This is bounded and small (verified by inspection; no benchmark).
- **Event-density cost:** the sequencer emits one `render_chunk` per inter-event gap; each pass re-runs the whole mixer and all CLAP nodes (P2-6). Numeric example in the finding.
- **Command queue:** rings are 512 (`graph.rs:30`); `EngineCommands`/`ClapCommands` keep a UI-side `VecDeque` and coalesce only the back entry (engine_commands.rs:21-41,100-120); one callback drains the entire ring. A project-sync burst can enqueue ~120 commands, up to ~80 third-party `stop_processing` calls (P2-7). If the engine stops entirely, the UI-side `pending` queues grow without bound (P3-5).
- **Tests/CI map:** `host.rs` has no tests at all; `graph.rs` has strong PDC/graph tests; `assert_no_alloc` exists at graph.rs:1879,2003,2375,2451,2505,2532,2551,2833,2995,3056,3135,3267 and clap_host.rs:2829,2844,2908,2989, fx.rs:611, but the production “prepared” swap paths and the oversized-callback/count-in/monitor/metronome paths are not covered (P3-4). CI runs default features only (repo `.github`), so `realtime`/`jack`/`asio`/`pipewire` are never compiled (P2-4 related). No dense-MIDI benchmark exists.

#### 2.5 Explicitly clean areas

- The main callback path is allocation-free, lock-free and log-free by inspection; scratch/state is preallocated at construction. (The covered `assert_no_alloc` paths pass in the repo’s tests per the test code; I did not run them.)
- No reachable panic/index overflow in `host.rs`/`graph.rs`/`sequencer.rs` render code that I could construct from valid or sanitized project state.
- Block-size chunking, sample-format dispatch, mono downmix, and fixed-cap enforcement are correct.
- Routing gain/pan/mute/solo/send/return math and PDC alignment (within the cap) are correct and covered by graph tests.
- Count-in splicing (exact frame where playback starts), loop-wrap release/chase, tempo-boundary splitting, and seek resync are correct (sequencer tests 715-1277).
- Metronome/freeze/bounce PDC alignment is correct; freeze playback does not double-apply fader/pan.
- Tempo lookups are binary searches; prepared sequence/audio snapshots use immutable interval/HashMap indexes with no per-block allocation.

### 3. Findings (P0 → P3)

**No P0 was found in this lane.** Severity guide used: P0 = data loss/crash/RT violation; P1 = wrong audio/timing or lost edits; P2 = perf cliff/confusing UX/untested risky area; P3 = polish/tech debt. All “Where” line numbers refer to tree `9dbdb8e`.

#### P1-1 — Engine teardown / device switch destroys started CLAP nodes without stopping processing on the audio thread

- **Where:** `crates/daw-engine/src/host.rs:138-145` (`AudioHost` owns the `cpal::Stream`, whose callback closure owns the `AudioEngine`); `crates/daw-ui/src/main.rs:615-631` (`audio_host = None`, then `clap.mounted.clear()/instances.clear()`); `crates/daw-engine/src/graph.rs:184-200` (`ClapPluginRack` is a mixer field, no `Drop`); `crates/daw-engine/src/clap_host.rs:1116-1130` (`ClapAudioNode` owns a `PluginAudioProcessor`, no `Drop`); contrast the correct stop path `clap_host.rs:1577-1591` (`into_stopped`) and `clap_sync.rs:16-43`/`clap_host.rs:1092-1096` (`deactivate_node`). Contract evidence: installed `clack-host-0.2.0` `plugin/instance.rs:159-183` calls `stop_processing` if `is_started`, and `plugin/instance.rs:232-254` invokes `deactivate_with` from `PluginInstanceInner::drop`; `plugin.rs:392-403` deliberately leaks the inner instance when the Arc is not sole-owned.
- **Confidence:** **Verified** for the missing stop/deactivate sequence and for clack’s main-thread `stop_processing` fallback; **Unknown** whether a specific third-party plugin crashes/asserts (needs a strict plugin + a device-switch run).
- **Reachable path:** Audio & MIDI Settings → change Input/Output device, Reconnect, or quit the app with any CLAP plugin mounted (`audio_settings.rs:81-98`, `main.rs:615-631`). `AudioHost` drop joins/stops the CPAL worker and then drops the `AudioEngine` **on the UI thread**; the rack’s `StartedPluginAudioProcessor` is dropped without `stop_processing`. Later, `LoadedClapPlugin`/`PluginInstance` are dropped on the UI thread; clack sees `is_started == true` and calls the plugin’s `stop_processing` from the main thread (CLAP’s audio-thread callback), then deactivates. Nodes that were explicitly detached earlier are retired correctly through the garbage ring (`graph.rs:1491-1517`); only still-mounted nodes are affected.
- **Impact:** plugin-dependent crash/hang, a plugin state/GUI left wedged, or leaked plugin instances/file handles on every device switch or exit; built-ins likely tolerate it, so manual testing with built-ins can look clean. A crash here loses unsaved edits.
- **Fix direction:** before `audio_host = None`, enqueue `ClapTrackCommand::SetNode{role, node: None}` for every mounted `(track, role)`, pump empty `render_interleaved_f32(&mut [], 2)` calls until `clap_garbage_rx` has returned them, and `deactivate_node` each on the UI thread; only then drop the stream/instances. Add a test plugin that records `(thread, call)` for `stop_processing`/`deactivate` and assert all stops happen on the audio callback and deactivates on UI; add a device-switch manual run with a third-party editor open. (Cross-lane: `clap_host.rs` is another agent’s primary file, but the drop path is owned by `host.rs`.)

#### P1-2 — CLAP channel layout mishandled: only the first input port and first output port are used; mono collapses stereo

- **Where:** `crates/daw-engine/src/clap_host.rs:1489-1498` (fills only `self.in_bufs.first_mut()`, zipping `[in_l, in_r]` into that one port’s channels); `1552-1564` (reads only `self.out_bufs.first()`; if it has one channel, duplicates it to both outputs); `1594-1661`/`1608-1637` (`inspect_plugin_capabilities` accepts any 1–8-channel port layout, collects per-port counts, never validates “one stereo port” or maps channels across ports).
- **Confidence:** **Verified** by construction (code + clack `AudioPorts::with_*_buffers` semantics); **Unknown** how many installed third-party plugins use mono or multi-mono-port layouts. Built-in plugins use a stereo port, so the default app is unaffected.
- **Reachable path:** mount a third-party CLAP effect/instrument whose main audio is a mono port, or stereo exposed as two 1-channel ports (a valid CLAP audio-ports layout; the host accepts it). `TrackMixer` always processes stereo (`graph.rs:687-705`). For a mono effect: the plugin gets L on its only input channel, and its single output is copied to both L and R (`clap_host.rs:1553-1558`) — the right input is lost and the right output becomes L’. For two mono ports: port 0 gets L, port 1 is never written (stays zero); the output of port 0 is duplicated to L/R. For a compressor with a sidechain input port, the second port is permanently silence (same root cause).
- **Impact:** wrong audio with no warning: stereo material becomes mono/left-only, mono effects collapse the image, sidechain processing never ducks. This is the worst failure mode for a host and is invisible in meters (the output is finite and plausible).
- **Fix direction:** build an explicit channel map at activation: flatten main input ports to L/R (accept one 2-channel port, or two 1-channel ports), flatten main output ports to L/R, and fill/read all channels of the mapped ports; treat auxiliary/sidechain ports explicitly (route silence or a configured source). Alternatively, reject layouts that are not exactly “one main input port with 2 channels + one main output port with 2 channels” with a clear mount-time error. Add test plugins with 1ch, 2×1ch, 1×2ch, and 4ch main ports and assert L/R content. (Cross-lane: `clap_host.rs` primary owner is another agent; this is on my callback path.)

#### P2-1 — PDC cap (>131,072 samples) silently makes the long chain play *late*, and the user warning says the opposite

- **Where:** `crates/daw-engine/src/graph.rs:49` (`MAX_CHAIN_LATENCY = MAX_PLUGIN_LATENCY * 2`), `:245-259` (`latencies()` clamps; `uncapped_latencies` detects), `:709-718` (compensation is `saturating_sub`, so an over-long chain gets 0 compensation), `:1139-1144` (telemetry reports the clamped value and a `capped` flag); `main.rs:1267-1278` warns “that track plays early”. `MAX_PLUGIN_LATENCY = 65_536` (`clap_host.rs:45`), so a legal chain of instrument + 4 effects can be up to 327,680 samples.
- **Confidence:** **Verified** math/code; impact is **Likely** audible, occurrence **Unknown** (needs a project with >131,072 samples of total latency on one track; e.g., several linear-phase/lookahead plugins).
- **Reachable path:** mount plugins whose summed latency exceeds 131,072 on one track (or return). Example: three plugins at 60,000 samples = 180,000; the chain is clamped to 131,072. That track’s output arrives 180,000 samples after its input, while every other track is padded to 131,072 and the metronome to 131,072+return. The over-long track is therefore **48,928 samples late** (1.019 s at 48 kHz), not early; telemetry/`output_latency_frames` and export use 131,072 only (`export.rs:383-404`), so an export silently misaligns that track by 48,928 samples. The warning direction is exactly backwards.
- **Impact:** audible multi-second/phase-wrong timing for latency-heavy chains; a wrong single-shot warning; export/bounce/freeze of such a project is misaligned and cannot be detected by the existing `LatencyChanged` check.
- **Fix direction:** either make the cap cover the worst legal chain (`MAX_PLUGIN_LATENCY * (1 + MAX_TRACK_EFFECTS)`), or refuse the mount/bus routing that would exceed the cap with a clear error, or report the track as “cannot compensate — will play late by N ms” and refuse export while capped. Fix the message (“late”, not “early”). Add a test with the existing long-latency test plugin (graph.rs:3159-3200) that asserts per-track lateness and export behavior, and correct the comment at graph.rs:247-248.

#### P2-2 — Seek/stop resets engine compensation but not plug-in internal latency, producing a pre-seek ghost and staggered silence

- **Where:** `crates/daw-engine/src/graph.rs:1265-1273` (`Command::StopAndRewind`/`SeekTick` call `mixer.reset_compensation()`), `:328-335` (`reset_compensation` resets the three `CompensationDelay`s and the metronome delay), `fx.rs:26-49` (reset = cursor/primed, outputs zeros until primed); no `ClapPluginRack` reset/reset command exists (`clap_host.rs:1826-2170`; `ClapTrackCommand` 1714-1742 has no Reset). `sequencer.rs:219-225` only releases sequencer voices.
- **Confidence:** **Verified** mechanism; **Likely** audible for tracks with non-trivial latency (needs a listen; exact ghost duration equals the plugin latency).
- **Reachable path:** while playing with a latency plugin mounted (e.g., 2,048 samples = 42.7 ms at 48 kHz), click the ruler/seek or hit Stop then Play. On `SeekTick`, the plugin’s internal delay line still holds the last 2,048 samples of the **old** playhead position; the engine resets `track_compensation` for other tracks (they output zeros until primed) and clears the metronome delay. The first ~42.7 ms after the seek is therefore the old location’s audio from the latency track (a ghost), with the compensated tracks silent/staggered; then the new location arrives. With a 65,536-sample plugin the ghost is 1.365 s.
- **Impact:** wrong audio after every seek/undo-with-seek when latency plugins are mounted: a burst of the old position followed by a partial dropout; loop wraps are unaffected (continuous material), so this is specific to discontinuous jumps.
- **Fix direction:** on seek (not necessarily stop, where tails are wanted), send a new `ClapTrackCommand::ResetAll`/per-node reset that calls `ClapAudioNode::reset()` on the audio thread before the first post-seek block, in the same drain as `reset_compensation`; or pre-roll the engine by `total_latency` at the target and discard the pre-roll (preserves tails and avoids the ghost). Add a latency test plugin that emits an impulse; seek across it and assert no sample from before the seek appears after `output_latency`.

#### P2-3 — Mounting a latency plugin (or increasing latency) re-primes compensation to a nonzero delay, dropping the rest of the mix for the new latency length

- **Where:** `crates/daw-engine/src/graph.rs:328-335`/`1418-1454` (mount/replace/restart change the rack latencies; nothing primes the new lengths), `fx.rs:31-49` (`delay != frames` → `reset()` → for a nonzero delay, zeros until `primed`; a change to 0 returns immediately), `graph.rs:245-283` recomputes the max on the next block.
- **Confidence:** **Verified** mechanism; **Likely** audible; duration is exactly the new max latency (needs a listen/measure).
- **Reachable path:** while playing, mount a latency plugin, un-bypass one, or let a plugin restart after its latency increases (`clap_host.rs:885-893`). Example: with track A’s plugin increasing the global `track_latency` from 0 to 2,048, every other track’s `track_compensation` changes to 2,048 and its delay line resets, emitting zeros for 2,048 samples (42.7 ms) while track A’s own plugin output is also still in its internal latency, so the mix is effectively silent for ~42.7 ms. Mounting a 65,536-sample linear-phase EQ yields ~1.365 s of silence. **Bypassing** a latency plugin is the opposite case: the others’ compensation changes to 0 (no silence), but the formerly delayed tracks jump forward by the old latency and the bypassed plugin’s internal delay still emits a ghost (P2-2), so it is a discontinuity rather than a dropout. There is no crossfade in either direction.
- **Impact:** audible hole on a routine add/un-bypass while playing; a jump/ghost on bypass; longer chains make both worse. Combined with P2-2 it makes latency-heavy sessions feel broken around edits.
- **Fix direction:** ramp the compensation length instead of resetting (keep old and new delay taps and crossfade over a few ms), or keep a fixed worst-case delay line and move only the read pointer with a short ramp; at minimum add a short dry crossfade around the re-prime. Prove with a test that renders across a mount/un-bypass and asserts the output never has more than a bounded (e.g., 2 ms) discontinuity, plus a manual add/bypass-while-playing listen.

#### P2-4 — Default build never asks for real-time thread priority

- **Where:** `crates/daw-engine/Cargo.toml:7-13` (`realtime`, `realtime-dbus` forward to cpal but are not default), `crates/daw-ui/Cargo.toml:19-25` (`default = []`), `crates/daw-engine/src/host.rs:266-288` (stream built with no priority/thread configuration of its own). Contract evidence: `cpal-0.18.2/src/host/alsa/mod.rs:973-981` promotes the worker only under `#[cfg(feature = "realtime")]`; without it the ALSA callback thread runs at normal priority.
- **Confidence:** **Verified** that nothing in-tree requests priority unless built with the features; **Unknown** the actual dropout rate (platform/backend/load dependent; needs a loaded-machine run).
- **Reachable path:** `cargo run -p daw-ui` (default features) on Linux/ALSA (the CI/default configuration), then trigger UI-thread workers (clip render/bounce `track_render.rs:131`, media decode `media.rs:45`, recovery serialize, CLAP scan) or run a dense project. The CPAL callback competes at normal priority; cpal’s xrun recovery (`alsa/mod.rs:948-954`) only reports the xrun to `error_count`.
- **Impact:** dropouts/clicks under load that are invisible to the allocation/lock audit and easy to misattribute to the engine; the Engine Diagnostics `overruns` counter will rise.
- **Fix direction:** enable cpal `realtime` (and `realtime-dbus` for RTKit) by default on Linux, or call `audio_thread_priority`/platform equivalent explicitly for the stream thread; document the choice per platform. Prove with a loaded-machine run (export/scan while playing dense MIDI) watching `dsp_load`/`overruns` (`audio_settings.rs:242-246`), and a CI build that compiles the feature set (`cargo check -p daw-engine --features realtime,realtime-dbus`).

#### P2-5 — A lost/erroring output stream is not detected; transport and telemetry go stale and the DAW looks “playing” but silent

- **Where:** `crates/daw-engine/src/host.rs:282-284` (error callback only increments `error_count`), `crates/daw-ui/src/audio_settings.rs:242-246` (count shown only inside the collapsed “Engine Diagnostics”), `crates/daw-ui/src/transport.rs:116-129` (`transport.playing` is overwritten from the last telemetry snapshot every frame), `main.rs:1252-1271` (UI reads telemetry unconditionally). Contract evidence: cpal ALSA returns from the output worker on `ErrorKind::DeviceNotAvailable` (`alsa/mod.rs:956-959`), so callbacks stop permanently.
- **Confidence:** **Likely** (code path verified; backend behavior from cpal source; needs an unplug/reconnect manual run on ALSA/WASAPI).
- **Reachable path:** play, then unplug the USB interface (or let the backend report device-not-available). Callbacks stop; `error_count` rises; the last published snapshot (playing=true) keeps being read by the UI, so the transport/meters freeze in the playing state. Pressing Space sends `SetPlayingAcknowledged` into a ring nobody drains; `requested_playing` never gets acknowledged, so the UI can appear stopped/playing inconsistently and no sound returns until the user finds Reconnect in settings.
- **Impact:** silent DAW with a frozen/stuck transport, no actionable message; a user may keep editing and wondering why there is no sound. Recording (input) may be unrelated but the monitoring feed is dead.
- **Fix direction:** in the UI frame service, track `latest_telemetry.published_at_ns`/`sample_position`; if they do not advance for >N× the buffer duration while `audio_host` is present, or `error_count` increases past a threshold, stop the transport locally, show a persistent “Audio device lost” banner with a Reconnect button, and log the backend error string (extend the callback to store the last `cpal::StreamError` in a shared slot rather than only a count). Add a host-level test with a fake stream/error sink if possible, plus a manual unplug/replug run.

#### P2-6 — Sequencer splits at every event; each split re-runs the whole mixer and every CLAP `process()` for tiny frames

- **Where:** `crates/daw-engine/src/sequencer.rs:438-491` (render up to the next event sample, dispatch, repeat), landing in `graph.rs:569-583` (metronome render, `any_solo`, `latencies`, return binding per chunk) and `611-769` (per track synth/clips/filter/CLAP), `clap_host.rs:2087-2169` (one process call per node per chunk); `graph.rs:1021-1025` adds 256-frame splits when automation exists.
- **Confidence:** **Verified** mechanism; severity at real event densities is **Unmeasured** (no dense-MIDI benchmark/test exists).
- **Reachable path:** playback of dense/staggered MIDI (16 tracks with note onsets at different offsets in the same callback, fast arpeggios, imported MIDI). Numeric example: a 512-frame callback at 48 kHz (10.67 ms), 16 tracks each having one onset at a distinct sample → up to 17 `render_chunk` passes. Each pass scans 16 tracks and, with a CLAP instrument + 4 effects on each (80 nodes), makes up to 80 plugin `process()` calls: 1,360 calls per callback instead of 80. With 64-frame device buffers the same fixed per-chunk setup (metronome, solo/latency scans, return binding, per-track loops) is paid 8× more often per second, and plugins see 1–16-frame blocks, which many handle poorly.
- **Impact:** callback CPU grows with event density rather than frames; small buffers + dense MIDI can overrun while average-load telemetry looks moderate. This is a perf cliff, not a correctness bug.
- **Fix direction:** measure first with a test/benchmark that renders a 16-track chord/arpeggio and asserts `record_dsp_load` stays below budget with a test CLAP plugin. Then avoid full-mixer splits: batch note events with CLAP sample offsets (the `sample_offset` parameter already exists but is always 0, `clap_host.rs:1294-1332`), render instrument/effect tracks that have no event in the gap across the full chunk, and cache `any_solo`/latency/return binding once per callback rather than per sub-chunk.

#### P2-7 — Project-sync bursts are drained in one callback, including up to ~80 third-party `stop_processing` calls

- **Where:** `crates/daw-engine/src/graph.rs:1217-1218` and `1415-1416` (drain the entire ring), `1491-1517` (retire → `stop_processing` per node), `1431-1441` (`refresh_instrument_notes` per instrument set); producer `crates/daw-ui/src/main.rs:795-858` (16 upserts + 16 routings + ~9 globals + sequence/audio swaps + CLAP detach/mount), whose CLAP part is rate-limited only by free ring slots (`crates/daw-ui/src/clap_sync.rs:194-199`). Ring sizes 512 (`graph.rs:30`).
- **Confidence:** **Verified** counts/sequence; impact **Likely** (plugin-dependent cost of `stop_processing`; needs a benchmark with a slow/real plugin).
- **Reachable path:** load a project, undo/redo, or switch devices while playing with many CLAP plugins. `sync_project_to_engine` enqueues up to ~120 non-CLAP commands; `sync_clap_plugins_to_engine` adds one command per mounted and desired slot (up to 160 at 16 tracks × 5 slots), and only defers if the 512-slot ring cannot fit `mounted.len()+desired.len()` — otherwise all of them fit and are drained in the first drain of one callback. Removals call `retire_clap_garbage` → the plugin’s `stop_processing` synchronously on the audio thread; instrument detaches also chase notes. All are popped in that one callback (10.7 ms at 512 frames, 1.33 ms at 64 frames).
- **Impact:** a click/gap/dropout exactly when loading/undoing/switching while playing, proportional to mounted plugin count and plugin lifecycle cost; on small buffers it can miss the deadline outright.
- **Fix direction:** budget the drains (e.g., max N commands and max K CLAP lifecycle ops per callback, leaving the rest in the ring), and prioritize transport/seek commands over bulk project sync; or spread the UI sync over several frames. Add a test plugin whose `stop_processing` counts per block and assert a full 80-slot sync never exceeds the budget, plus an `assert_no_alloc` around the burst.

#### P3-1 — ~42 MB preallocated per engine instance (even for a 1-track project)

- **Where:** `graph.rs:106-108` (per channel: `dry_compensation` 65,536 frames + `track_compensation`/`return_alignment` 131,072 frames, each `[f32;2]`) × 16 channels (`graph.rs:218-220`), plus `metronome` delay 262,145 f32 (`graph.rs:236`, 1.0 MiB), returns 4×2×8192 f32, scratch. Numeric: 16 × (65,536+131,072+131,072) × 8 B = 41,943,040 B ≈ 40 MiB; total ≈ 42 MiB at 48 kHz (master delay adds ~0.77 MiB; at 192 kHz ~3.1 MiB).
- **Confidence:** **Verified** sizes/code; impact is memory footprint/startup/teardown cost, not RT safety.
- **Reachable path:** every `AudioHost::start` (device switch, Reconnect, export in-process) allocates this on the UI thread and drops it on the next switch; peak transiently doubles during a device change because the new engine is built while the old stream may still be alive until `audio_host = None` (the UI drops old first, so no double in practice, but export constructs a second engine).
- **Impact:** ~42 MB baseline + ~42 MB per export engine; not a correctness issue, but a large fixed cost for small projects and a noticeable UI-thread deallocation on device switch.
- **Fix direction:** size compensation buffers from the actual mounted chain at engine creation/mount (still preallocated, but the UI can pass `max_chain` from the project’s plugin configs), or allocate lazily per track on the UI thread when a plugin with latency is mounted (audio-thread swap of a prebuilt buffer). Prove with a memory metric/test that a 2-track project with no plugins stays under a few MB.

#### P3-2 — Stop/seek performs a 1 MiB metronome delay-line fill inside the callback; scrubbing repeats it

- **Where:** `crates/daw-engine/src/graph.rs:328-335` (`reset_compensation` → `metronome.clear_delay()`), `metronome.rs:95-97` (`delay_line.fill(0.0)`), buffer length `MAX_CHAIN_LATENCY*2+1 = 262,145` f32 (`graph.rs:236`) ≈ 1.0 MiB; `graph.rs:1265-1273` calls it on every Stop and Seek.
- **Confidence:** **Verified** size/sequence; impact is a one-off cache/memset spike (~20–50 µs on typical memory bandwidth) per seek/stop, larger relative to a 64–128-frame callback budget.
- **Reachable path:** click/drag the ruler (each drag step sends `SeekTick`, `transport.rs:142-157`), press Stop, or stop-and-rewind during undo. Each event clears 1 MiB inside the drain phase.
- **Impact:** scrub/seek latency and possible xruns on small buffers; not a correctness bug.
- **Fix direction:** generation-counter the metronome delay (treat contents as stale until overwritten, like `CompensationDelay::reset`) or clear a bounded slice per block; add a test that reset no longer touches the whole buffer in one call.

#### P3-3 — Legacy sequence/clip swap paths are quadratic on the audio thread (public API only today)

- **Where:** `sequencer.rs:255-276` (`swap_sequence`: per active voice, linear scan of `new_sequence.events[next_idx..]`), `:576-591` (`chase_at` non-indexed: for each future NoteOff, reverse scan of all prior events), `graph.rs:1699-1705` (Legacy clip schedule: every track filters all clips per chunk).
- **Confidence:** **Verified** complexity; **app-unreachable today** — grep shows the UI sends only `SwapPreparedSequence` (`main.rs:719`) and `SwapPreparedAudioClips` (`media.rs:128`); the legacy commands are used only by graph tests (1984, 2084, 2839) and library callers.
- **Reachable path:** an embedder (or a future UI change) sends `Command::SwapSequence`/`SwapAudioClips`; with V active voices and E remaining events the swap is O(V×E), and the following seek/play with `notes_indexed=false` is O(E²/4). 256 voices × 100k events is ~25.6M comparisons in one callback.
- **Impact:** multi-tens-of-ms audio-thread stall for library users; a trap for maintainers; not user-visible in the app today.
- **Fix direction:** delete the legacy commands/paths or route them through `PreparedSequence`/`PreparedAudioClips` (the prepared chase uses the interval/HashMap index and is O(log n + k)); add a test that a 100k-event swap completes in bounded operations or assert the legacy variants are gone.

#### P3-4 — Test coverage misses the production “prepared” swap paths and several callback blocks

- **Where:** `assert_no_alloc` coverage exists at `graph.rs:1879,2003,2375,2451,2505,2532,2551,2833,2995,3056,3135,3267`, `clap_host.rs:2829,2844,2908,2989`, `fx.rs:611`, but the only swap tests under `assert_no_alloc` use `SwapSequence`/`SwapAudioClips` (graph.rs:1984,2084,2839) while production uses `SwapPreparedSequence`/`SwapPreparedAudioClips`; count-in (`graph.rs:2158-2211`), monitor (`2387-2434`), metronome enabled, and any single callback >8192 frames are not wrapped. `host.rs` has no tests at all.
- **Confidence:** **Verified** (grep/read); no allocation was found by inspection in the uncovered blocks, so this is a regression-coverage gap, not a known allocation.
- **Reachable path:** any future edit to `swap_prepared_sequence` (HashMap/Interval index), the prepared clip visitor, the count-in splice, or `MonitorFeed` can reintroduce an allocation/lock/panic on the callback with no test failure; a device delivering >8192 frames is untested in the engine.
- **Impact:** silent RT regressions; first symptom is user-reported crackle, and CI stays green.
- **Fix direction:** add `assert_no_alloc` tests for prepared sequence/clip swaps, count-in, monitor and an oversize (e.g. 20,000-frame) stereo+mono callback; add a host smoke test for format/config selection; add a dense-MIDI benchmark (P2-6). This is the cheapest way to keep the otherwise strong RT guarantees.

#### P3-5 — UI-side command backlogs are unbounded when the engine stops draining

- **Where:** `crates/daw-ui/src/engine_commands.rs:21-41` (`VecDeque pending`, flush until full, no cap/backpressure signal) and `:100-120` (`ClapCommands` same, `rposition` scan per send). Rings are 512 (`graph.rs:30`); `send_command` (`main.rs:698-711`) never reports failure.
- **Confidence:** **Verified** code; reachability requires a stalled/absent engine (device loss P2-5, a hung plugin, or a long UI stall) while the user keeps editing.
- **Reachable path:** unplug the interface, then edit notes/automation; `SwapPreparedSequence`/`SwapPreparedAudioClips`/`SetParam` commands accumulate in `pending` (a prepared sequence can be many MB), with no limit and no user feedback.
- **Impact:** UI memory growth/OOM during an audio outage; coalescing only the back entry does not bound distinct command types.
- **Fix direction:** cap the backlog (e.g., 256 entries / a byte budget) and surface “engine not responding”; keep only the newest value per coalescible key (a small map) and drop stale bulk snapshots when the engine is known dead; never queue a full `PreparedSequence` behind an already-queued one.

#### P3-6 — Host device selection edge cases: synthetic “Default Output” name, mono default config, no buffer-size choice

- **Where:** `host.rs:178-181` (`resolved_name` falls back to `"Default Output"` if `description()` fails), `main.rs:657` (UI stores that name and uses it on the next `start_audio_device`), `host.rs:157-176` (restart resolves strictly by that name); `host.rs:183-215` (the default config is accepted as-is; the format fallback only runs for unsupported sample formats, not for a mono default), `host.rs:266-288` (no `BufferSize` request).
- **Confidence:** **Verified** code; reachability of the name fallback is backend-specific (ALSA’s `description()` always returns `Ok` — `cpal/alsa/mod.rs:440-455`; WASAPI can fail — `cpal/wasapi/device.rs:412-415`), mono defaults are uncommon.
- **Reachable path:** on a backend/device where `description()` fails, start once (`start(None)`, resolves to a default device) → UI stores `"Default Output"` → next Reconnect/device change calls `start(Some("Default Output"))` → `DeviceNotFound` until the user manually selects “System default” again. On a device whose default config is mono, the app plays mono even if stereo is supported; users cannot choose a buffer size, so device latency is whatever CPAL/ALSA picks.
- **Impact:** confusing reconnect failure (recoverable but not obvious); silent mono playback; no control over monitoring/recording latency.
- **Fix direction:** store the selection as `(host, None)` for the default device or store the CPAL `DeviceId` rather than a display name; on restart, fall back to the default device if the named one is missing; prefer a stereo config when the default is mono; expose a buffer-size preference (validate against `SupportedBufferSize`) or document the fixed policy.

#### P3-7 — Latent invariant guards: silent truncation/early-return if an unsanitized project or automation table reaches the engine

- **Where:** `graph.rs:864` (`tracks.iter().take(MAX_TRACKS)`), `:601-607`/`:624` (only the first `MAX_RETURNS` returns get input buffers; later returns are skipped), `:419-421` (`apply_automation` returns when the flattened param count exceeds 128), `:343-382` (`upsert_track` silently does nothing when all 16 slots are full).
- **Confidence:** **Verified** code; **unreachable today** because `Project::sanitized()` truncates tracks/returns/param lanes on load (`daw-core/model.rs:970-971,1138,1155-1184`) and the UI enforces the caps.
- **Reachable path:** a library caller constructs `Project` directly without `sanitized()`, or a future load path skips sanitize; a 17th track/5th return silently plays nothing, and a 129th param lane silently disables fader automation for later tracks (the `return` exits the whole function after clearing auto values).
- **Impact:** silent missing tracks/returns/automation with no diagnostic; a future regression would be hard to spot.
- **Fix direction:** enforce the caps in `from_project`/`upsert` with a telemetry/status error (or debug-assert), and make `apply_automation` `continue` past excess params instead of returning; add tests for an unsanitized project.

### 4. Leads not yet traced (hypotheses, not findings)

- **Third-party CLAP `process()`/`stop_processing()` may allocate, lock or block.** The host calls them directly on the audio thread (`clap_host.rs:1533-1544`, `1578-1580`); no in-tree guard exists. A hostile/buggy plugin can miss every deadline; this is inherent to hosting and needs a soak test with real plugins.
- **CLAP event buffer growth.** `EventBuffer` capacity 256 (`clap_host.rs:42,1227`) is documented by clack as best-effort; the host’s input events are capped, but a plugin-side flood/large event could cause an internal reallocation. Not observed.
- **Bypassed CLAP instruments leak held-note slots.** `queue_note_off` returns before clearing `held_seq_notes` when `bypassed` (`clap_host.rs:1335-1343`), and `set_bypassed` resets the node but not the host’s held-note table; after repeated bypass while notes are held, the 64-slot table can fill and `queue_note_on` refuses new notes (`1304-1306`). `release_source` on stop/seek clears it. Cross-lane (clap_host) but reachable from `TrackMixer::note_on/off` (`graph.rs:516-567`). Needs a test.
- **`start_failed` is latched silently.** If a plugin’s `start_processing` fails once, `process_instrument_add` returns false forever and the track can be silent (notes are routed exclusively to the CLAP node when `has_active_instrument`, `graph.rs:532-537`; `clap_host.rs:1525-1532`). Cross-lane.
- **Overlapping audio clips on one track are uncapped.** `render_track_audio_clips` mixes every overlapping clip per sample (`graph.rs:1580-1718`); a hand-edited project/paste with 100 stacked clips on one track multiplies cost. No load-time cap (`daw-core/model.rs` truncates tracks/effects/param lanes but not `audio_clips`/`clips`). Needs a pathological-project benchmark.
- **`CompensationDelay` re-priming on `drop_compensation`/latency changes** and the exact audible result of P2-2/P2-3 need an ear; the mechanism is certain.
- **`AudioHost`/backend hotplug beyond ALSA**: WASAPI/CoreAudio error semantics and device-name enumeration may differ from the ALSA source I read; the P2-5 behavior is verified for ALSA only.
- **UI sync load**: whether a whole-project `sync_project_to_engine` can be triggered per frame during a drag (and thus multiply P2-7) needs tracing in the UI lanes; I only verified the single-sync burst.

### 5. Unknowns needing a device, an ear, or a manual DAW run

- Audibility/duration of the seek ghost and latency-change dropouts (P2-2/P2-3), with a real lookahead/linear-phase plugin at 44.1/48/96 kHz.
- Whether any installed third-party CLAP plugin uses mono or multiple mono audio ports (P1-2); the built-ins do not.
- Whether a specific third-party plugin crashes/asserts when `stop_processing` is called from the UI thread (P1-1); built-ins likely pass.
- Actual thread priority and dropout rate on Linux/ALSA, Windows/WASAPI, macOS/CoreAudio, including xrun recovery (P2-4) and device unplug (P2-5).
- CPU headroom for dense MIDI and the 256-frame automation chunk (P2-6); no benchmark exists.
- Export/bounce/freeze alignment with capped latency (P2-1) and with plugin latency changes mid-render; needs a project with >131,072 samples of latency.
- Buffer-size defaults/round-trip latency per backend and the effect of the missing buffer-size preference (P3-6).
- `error_count` semantics on each backend (does an xrun count, does the stream recover?) and whether the UI’s Reconnect always succeeds after a name-based failure.

### 6. Top 3 risks and subsystem verdict

1. **P1-1 — CLAP lifecycle on teardown/device switch.** The only finding with crash/data-loss potential; every device switch or quit with a third-party plugin mounted violates the CLAP stop/deactivate thread contract (and can leak the instance). Fix before shipping multi-plugin sessions; it needs a test plugin and a manual device-switch run.
2. **P1-2 — wrong audio for valid mono/multi-port CLAP layouts.** Silent channel loss/sidechain silence is the worst failure mode for a host; the fix is a channel map at activation, or a clear rejection. Built-ins hide it, so a user with third-party plugins discovers it late.
3. **P2-6 + P2-7 — the callback’s per-event and per-sync cost multipliers.** The engine is allocation/lock clean, but the sequencer’s per-event full-mixer passes and the one-callback sync burst are the two places where a normal project can miss a deadline; both are measurable and fixable with batching/budgeting.

**Subsystem verdict:** the graph/sequencer/host render core is **healthy at the sample level** — allocation-free, lock-free, panic-free by inspection, with correct equal-power pan, post-fader sends, solo-safe returns, freeze unity, and PDC alignment within the cap, and good targeted tests. It is **at risk at the boundaries**: CLAP lifecycle/channel layouts (cross-lane), latency changes/seeks, lost streams, default thread priority, and the event-density/sync-burst cost multipliers. No P0 found in this lane.

---

#### Appendix A — numeric reference used above

- 48 kHz: 256 frames = 5.33 ms; 512 = 10.67 ms; 8,192 = 170.7 ms; 1,024 = 21.3 ms.
- 65,536 samples = 1.365 s at 48 kHz; 131,072 = 2.731 s; 2,048 = 42.7 ms; 60,000 = 1.25 s; 48,928 = 1.019 s.
- Compensation memory: 16 × (65,536 + 131,072 + 131,072) × 8 B = 41,943,040 B ≈ 40 MiB; + metronome 262,145 × 4 = 1,048,580 B; + returns 4 × 2 × 8,192 × 4 = 262,144 B.
- Sequencer split example: 16 tracks × (1 instrument + 4 effects) = 80 nodes; 17 mixer passes → 1,360 `process()` calls per 512-frame callback vs 80.
- Sync burst: 16 upserts + 16 routings + ~9 globals + 1 sequence + 1 clip schedule + up to 160 CLAP slot commands (≤80 detaches, ≤80 mounts), all fitting in the 512-slot ring and drained in one `drain_commands`/`drain_clap_commands` pass; each detach calls third-party `stop_processing`.

#### Appendix B — severity rationale

- P1: verified wrong-audio/crash-risk on a normal user action or a valid plugin layout (P1-1, P1-2).
- P2: verified mechanism with a perf/transient-audio/UX cliff, or a plugin-dependent wrong-audio case that needs a device/ear/plugin to confirm (P2-1…P2-7).
- P3: verified tech debt/polish, invariant-only guards, and coverage gaps (P3-1…P3-7); grouped because the mechanism is clear but the user impact is small or needs a pathological project.

## Agent A4 — Engine CLAP host & tempo render

- **Agent:** A4 of 10
- **Lane:** `crates/daw-engine/src/clap_host.rs`, `crates/daw-engine/src/tempo_clip.rs`, `crates/daw-engine/Cargo.toml`
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (branch `polish/m3-ui-followups`, tree `26dce23be41848a5195e1cf464aa091d9c9acbc4`)
- **Date:** 2026-12-08
- **Mode:** read-only; no build/test/cargo/git-write was run. Findings are static unless marked otherwise.

### 1. Files read

Repo files, full or stated range:

| File | Extent |
| --- | --- |
| `.opencode/skills/daw-deep-analysis/references/architecture-map.md` | full |
| `.opencode/skills/daw-deep-analysis/references/checklists.md` | full |
| `crates/daw-engine/Cargo.toml` | full |
| `crates/daw-engine/src/clap_host.rs` | **1–3028 (all)** |
| `crates/daw-engine/src/tempo_clip.rs` | **1–184 (all)** |
| `crates/daw-engine/src/audio_edit.rs` | 1–447 (all) |
| `crates/daw-engine/src/audio_file.rs` | 200–529 (cache / schedule / tempo hook) |
| `crates/daw-engine/src/graph.rs` | 1–2000, 3090–3287 (routing, PDC, automation, clip render, latency tests) |
| `crates/daw-engine/src/fx.rs` | 1–80 (`CompensationDelay`) |
| `crates/daw-engine/src/sequencer.rs` | 1–700 (event chunking, loop, chase, `tick_delayed_by`) |
| `crates/daw-engine/src/metronome.rs` | 1–120 (latency delay line) |
| `crates/daw-engine/src/export.rs` | 340–538 (plugin mount, PDC skip, tail) |
| `crates/daw-engine/src/lib.rs` | full |
| `crates/daw-core/src/tempo.rs` | 1–471 (all) |
| `crates/daw-core/src/time.rs` | 1–240 |
| `crates/daw-core/src/model.rs` | 340–470, 610–800, 1085–1155, 2050–2175 |
| `crates/daw-core/src/command.rs` | 60–235 |
| `crates/daw-core/src/shared.rs` | full |
| `crates/daw-ui/src/clap_sync.rs` | **1–308 (all)** |
| `crates/daw-ui/src/clap_ui.rs` | 420–768 |
| `crates/daw-ui/src/track_inspector.rs` | 635–674 |
| `crates/daw-ui/src/plugin_worker.rs` | **1–231 (all)** |
| `crates/daw-ui/src/media.rs` | **1–310 (all)** |
| `crates/daw-ui/src/engine_commands.rs` | 69–140 |
| `crates/daw-ui/src/main.rs` | 230–300, 610–729, 795–948, 1215–1334, 1870–1900, 2058–2078, 2460–2509, 2735–2800 |
| `crates/daw-ui/src/recording.rs` | 135–214, 230–510, 580–699, 855–984 |
| `crates/daw-ui/src/transport.rs` | 520–580 |

Dependency source read (to verify claims about the host/plugin boundary, not audited as project code):

- `clack-host-0.2.0/src/process.rs` (`AudioPorts::with_*`, `StartedPluginAudioProcessor::process` — direct `clap_plugin::process` FFI, no `catch_unwind`)
- `clack-host-0.2.0/src/plugin/instance.rs` (`start/stop_processing`, `PluginInstanceInner::drop`)
- `clack-host-0.2.0/src/plugin.rs` (`PluginInstance::drop` leak-avoidance)
- `clack-plugin-0.2.0/src/extensions/wrapper.rs`, `plugin/instance.rs` (`PluginWrapper::handle` wraps plugin callbacks in `catch_unwind`, returning `CLAP_PROCESS_ERROR`)
- `audio-stretch-0.1.0/src/stretch.rs` (`exact`/`output_seek` semantics used by `audio_edit.rs`)

### 2. Coverage

#### Checklist 3 — CLAP hosting

**Latency/PDC (reported once, compensated once, master rack).**
Checked `activate_from_instance` (clap_host.rs:1156–1231), `ClapAudioNode::latency` (1258–1264), `ClapPluginRack::{effect_input_latency,track_latencies}` (1863–1883), `TrackMixer::{latencies,uncapped_latencies}` (graph.rs:245–283), `render_chunk` (graph.rs:651–761), `apply_automation` (graph.rs:390–451), export (export.rs:377–416), metronome alignment (graph.rs:1068–1074).

Verdict: **clean**. Per-track delay is `instrument + effects + (track_latency − instrument − effects) = track_latency` exactly once; return input is tapped after track compensation and delayed by `return_latency`; dry is aligned by `return_alignment(return_latency)`; automation is read at each stage's true latency (`0`, `effect_input_latency`, `track_latency`, `track_latency+return_latency`) and the test at graph.rs:1833 pins `[74, 0, 37, 111, 74]`. Total = `track+return`. `MAX_CHAIN_LATENCY = 131072` (graph.rs:49) caps each side independently; the clamp is reported via `latency_capped` and surfaced once in the UI (main.rs:1267–1278). Export skips `start_sample + output_latency` and appends `tail+output_latency`, so the written length is exactly `end−start+tail` (export.rs:389–415). There is **no master-bus CLAP rack** (only built-in, latency-free master delay/reverb), so no PDC source is missed there. PDC is not double-counted in recording: MIDI uses `heard_tick` (recording.rs:920–934) and the audio take's first-buffer alignment uses the same PDC-adjusted tick (recording.rs:594–603); `apply_record_offset` is only the interface-latency calibration. No finding.

**Tail.**
`PluginTail` is registered (clap_host.rs:457, 505, 643–647, 678) but `tail.get(...)` is never called anywhere in the workspace (grep: only these sites). `OverDawAudioProcessorHandler::tail_changed` (636–647) is written and never read. Export uses only `ExportConfig::tail_secs` (`Default 1.5`, clamped `0..=10`, export.rs:101, 286–291). → Finding P2-2.

**Param enumeration / clamping.**
`list_params` skips hidden params and reads value/range/text (clap_host.rs:1034–1075); `format_param_value` (1079–1090). The UI slider is constructed with `(min_value..=max_value)` (clap_ui.rs:643–651) and stepped params step by 1. Automation values are stored normalised `0..=1` and `ParamAutomation::value_at` clamps + denormalises to `[min,max]` and rounds stepped values (command.rs:90–98); `ParamLane::denormalize` clamps too (model.rs:752–769). So out-of-range values cannot reach the plugin from either path. The only gap is stale lane id/range after a plugin update (`Params::rescan` only clears the cache; lanes keep old `param_id`/`min`/`max`) → P3-3.

**State save / restore and param-cache invalidation.**
`save_state`/`load_state` (clap_host.rs:850–868, 1099–1112); `sync_clap_plugins_to_engine` reloads state only when blobs differ, falls back to the default state captured at load (`initial_state`), and clears `param_cache` on any successful state load and on `params.rescan` (clap_sync.rs:53–56, 224–241, 296–298). Undo/redo calls `snapshot_clap_states_into_project` before mutating and the resulting state load invalidates the cache; engine automation caches are also reset by `SwapPreparedSequence` (graph.rs:1384–1396). No stale-value bug found. The **cost** of the snapshot path is a finding (P2-3), and `params.clear` being a no-op is P3-3.

**Automation override.**
Param edits go `SetParam` → `queue_param_value` → `param_pending` (clap_host.rs:1271–1276, 1420–1425); every `SetParam` also `forget_sent_params` on the track (graph.rs:1455–1466), and `apply_automation` re-sends the lane value on the next 256-frame chunk. So a knob edit on a Read lane is applied for at most one chunk (~5.3 ms at 48 kHz) and then silently reverted; the lane is never switched to Off. This is a conscious design (comment at graph.rs:1464) but contradicts the checklist's "editing a param switches its lane Off" and makes knob editing of automated params impossible. → P3-4. The refresh-from-engine path does not stomp an in-progress drag (`param_gesture`, clap_ui.rs:506–525).

**Sidechain / multi-port routing.**
Only input/output port **0** is filled/drained: `in_bufs.first_mut()` (clap_host.rs:1489–1495), `out_bufs.first()` (1552–1564). Other input ports stay zeroed forever (audible sidechain is always silence); other output ports are zeroed and discarded; `AudioPortFlags::IS_MAIN` is never consulted (1616–1634), so a plugin whose main port is not index 0 plays silence on the wrong port. Any port with 1..=8 channels is accepted; a port outside that range, or >64 ports, fails the whole load ("Unsupported CLAP channel layout"). → P3-2.

**Scan / load failure isolation.**
Scan is subprocess-isolated per bundle with a 15 s timeout and an mtime-keyed blacklist (plugin_worker.rs:33, 202–219; worker entry at 81–128), so a crashing/hanging scanner only loses that bundle. Load failures are reported (`ClapHostError` + status, clap_sync.rs:282–303) and the project keeps its config so a retry is possible. GUI open failure is reported and leaves `gui_open == false` only on `create` failure (clap_host.rs:950–969), the editor is destroyed on `Drop` (695–700) and on plugin-close notification (990–1017). Gaps: no UI to clear the scan blacklist (a plugin that once timed out is invisible until its mtime changes) → P3-6; in-process load has no timeout → P2-5.

**Plugin panic / crash containment.**
A Rust panic inside a `clack-plugin`-built plugin (including `daw-plugins`, which are also loaded through `builtin:overdaw`) is caught by `clack-plugin`'s `PluginWrapper::handle` and returned to the host as `CLAP_PROCESS_ERROR`; the host then converts it to `Err` and `.ok()`s it away (clap_host.rs:1533–1545). So a panic does **not** abort the DAW, but it is silently degraded into a permanent dry passthrough / silent instrument (P2-1). A native (C/C++) plugin that segfaults still kills the process — unavoidable for in-process hosting; not counted as a defect, listed as an Unknown/limitation.

**GUI open failure.** Clean (see above); one cosmetic note: if `create` succeeds but `show` fails, `gui_open` stays true and the error is shown; the next toggle hides/destroys. Not a finding.

**RT-safety of host callbacks and plugin process.**
`HostLogImpl::log` only bumps an atomic (clap_host.rs:522–530); `request_flush`/`request_restart`/`request_callback`/`request_process` are atomic stores (509–519, 555–559); `HostTailImpl::changed` is a bool (643–647); no mutex, no allocation, no logging on the callback path. `process_block` only uses pre-allocated `in_bufs`/`out_bufs`/`EventBuffer`, and `AudioPorts::with_input_buffers` only grows to a capacity reserved at activation (verified in clack-host source, `resize_buffer_configs` grows only, `buffer_lists` capacity is `Σchannels + 1`). The `assert_no_alloc` test at clap_host.rs:2829–2850 runs under the crate-wide `#[global_allocator]` declared at graph.rs:1756–1758, so it is a real check in debug builds. One untested RT path: `flush_bypassed` → `params.flush_active` (1427–1442) is exercised only by a plugin with a params extension, and the test plugins have none. No allocation found in that path in clack-host. Clean.

**Held-note / event caps.**
`held_seq_notes: [Option<(u64,u8)>; 64]` (1139) with an early `return` when full (1304–1306) and a 256-event cap per node per block (42, 1301–1303, 1340–1352). Notes beyond 64 simultaneously held on one track are silently never sent; when the event buffer is full a note-off escalates to a full choke (1339–1342, 1398–1418) so no stuck notes. Param events share the 256 cap and are silently dropped when full (`push` result ignored, 1285–1290). → P3-1.

**Sample-accurate event offsets.**
`NoteSink::note_on/off` carry no offset; the sequencer splits the render at every event tick and renders the pre-event span before dispatching, so the event is consumed at offset 0 of a chunk that begins exactly at the event's sample (sequencer.rs:438–491). `queue_note_on/off` are only ever called with `sample_offset = 0` from `TrackMixer` (graph.rs:533–545). Verified with the tempo-change splitting in `Sequencer::process_block` (410–419). Clean.

**Plugin lifecycle threading.** Engine teardown drops `ClapAudioNode`s without `stop_processing`; the plugin is later deactivated from `PluginInstanceInner::drop` (clack-host), which calls `stop_processing` on whichever thread drops the instance (UI thread on device change/quit — main.rs:623–630). `LoadedClapPlugin::deactivate_node`'s documented UI-thread fallback (clap_host.rs:1582–1596) has the same effect. CLAP requires `stop_processing` on the audio thread. → P3-5.

#### Tempo clip / loop render path

**Source-window vs arranged-duration semantics.** `TempoClipRender::new` (tempo_clip.rs:20–70) computes everything at the **source** sample rate (`rate = source.sample_rate`, 28): `start/end = tempo.tick_to_sample(tick, source_rate)`, `source_start = offset_secs*rate`, `source_frames = duration_secs*rate`. That makes the "no stretch needed" test (`input == output`, 61–63) unit-consistent across mismatched file/engine rates — I initially suspected a source-rate/engine-rate mix-up here and it is **not** a bug. `duration_secs` is the fixed source window (model.rs:385–389), independent of the arranged beat length, so a tempo edit changes only the target frame counts, not the source window. Trimming a follow clip rescales `duration_secs` proportionally (model.rs:403–412), which preserves the speed and crops the window (verified by the ratio algebra), so trim = crop.

**Loop-cycle phase.** Tempo render is position-independent (`matches` at 72–77 compares only clip id, source Arc, `source_start`, `spans`), so a clip moved in the timeline reuses its render; the engine maps the clip's ticks through the current map and loops by `next_loop_segment`. No phase bug in this file. The graph's 2 ms loop-edge de-click dip is `graph.rs`'s lane and is not counted here.

**Split offsets / numeric check.** For 4 beats at 120 BPM → 2 s (96 000 frames @48k) with a tempo point at tick 1920 → 60 BPM: `start=0`, `end=3 s=144 000`, source 96 000; the change at 48 000 gives `fraction = 1920/3840 = 0.5`, `source_boundary = 48 000`, spans `[(48 000, 48 000), (48 000, 96 000)]`, total output 144 000. Correct; the in-repo 1 kHz test pins `[(1_000, 1_000), (1_000, 2_000)]` (tempo_clip.rs:176). The split loop cannot spin at a change exactly on `start` because `next_change_sample` is strictly after the sample (`boundary.round() <= sample` in `change_index_at_sample`, tempo.rs:220–252), and `sample_to_tick` returns the change tick at a rounded boundary (tempo.rs:182–194). Skips of `source_boundary == 0` or `>= source_frames` fall through to a single remaining span, still summing to `end−start`. No off-by-one found.

**Tempo-change cache correctness.** `matches` includes source identity, offset and all frame counts; two different tempo maps that produce the same span pairs produce identical audio (the render only depends on those fields), so cache reuse is sound. Stale buffers are used only in the `decode == false` (UI) path while a re-render is in flight and are replaced as soon as the reply lands (audio_file.rs:476–485). Failed renders are cached as `Err` and never retried (P3-7). One real gap: each tempo segment is stretched by an independent `AudioStretch` instance with no crossfade at the seam (P3-8, ear-verify).

**Resampling endpoints.** `process_audio_window` clamps source ranges to the buffer, treats out-of-range as silence, sanitises non-finite samples, and applies `MAX_CLIP_FRAMES`/`MAX_WAVEFORM_FRAMES` checks before allocation (audio_edit.rs:64–133); the padded short-window path scales both lengths by `padding_factor` so `exact` never fails for lack of pre-roll (135–171, verified against `audio-stretch`'s `output_seek_length = analysis_latency + playback_rate*synthesis_latency` and `input_frames ≥ 2*block` algebra). No OOB/panic path found.

**Tempo render scheduling.** UI never renders synchronously: `sync_audio_clips_to_engine` enqueues a `MediaUse::Tempo` job and uses the cached/stale buffer in the meantime (media.rs:111–131). Good. But a BPM drag calls `sync_audio_clips_to_engine` every frame AND keeps issuing a new full-clip render after every reply → P2-4.

### 3. Findings

#### P2-1 — Plugin `start_processing`/`process` failure is silently converted into a permanent dry passthrough or silent instrument; never reported, including in exports

- **Where:** `crates/daw-engine/src/clap_host.rs:1525–1545` (`ensure_processing_started` failure sets `start_failed`; `processor.process(...).ok()` discards the error), `:1565–1574` (effect fallback copies input to output, instrument outputs silence), `:1132` (`start_failed`), `:77`/`:97–99` (`ClapHostError::StartProcessingFailed` is never constructed anywhere), `:491–495`/`:522–530` (`log_issue_count` counts plugin warnings/errors and is never read by any caller — verified by workspace-wide grep).
- **Confidence:** Verified for the code path; Likely for how often plugins hit it (any plugin returning `CLAP_PROCESS_ERROR`/failing `start_processing`).
- **Reachable path:** load any `.clap` → `sync_clap_plugins_to_engine` → `SetNode` → first audio callback → `ClapPluginRack::process_instrument_add`/`process_effect_in_place` → `ClapAudioNode::process_block`. `ensure_processing_started()` returns `Err` or `process()` returns `Err`, `status_ok = false`. A Rust panic in a `clack-plugin`-built plugin (including every built-in `daw-plugins` kernel, loaded via `builtin:overdaw`) is converted by `clack-plugin`'s `catch_unwind` into `CLAP_PROCESS_ERROR` and lands in exactly this branch.
- **Impact:** from that block on, an insert effect passes the unprocessed input through at unity; an instrument outputs silence. `latency()` still reports the plugin's latency so PDC stays aligned — the track simply sounds wrong. There is no status line, no error badge, no telemetry field, no retry, and no way for the user to know. Export takes the same node path (`poll_offline_plugins` only services restarts, export.rs:433–493) and produces a WAV with the track silently unprocessed/silent.
- **Numeric:** a plugin reporting 37 samples of latency that errors on its first block: the output remains time-aligned at +37 (compensation unchanged) but contains `out = in` for an effect, i.e. 0 % processing; a 4-bar render is 8 s of dry audio with no marker.
- **Fix direction:** surface a per-node failure flag (atomic in `ClapAudioNode` → `SharedTelemetry`/a UI event) and show it on the track/insert; on `start_failed` report `ClapHostError::StartProcessingFailed` and offer retry/restart; at minimum make `export` fail with `ExportError::Clap` when a mounted node's `status_ok` has been false (add a `failed_blocks` counter), so an export is never silently wrong. Also read `log_issue_count` in the inspector.

#### P2-2 — CLAP `tail` is never read; export truncates plugin reverb/delay tails at the fixed `tail_secs` setting

- **Where:** `crates/daw-engine/src/clap_host.rs:457` (`tail: OnceLock<Option<PluginTail>>`), `:505` (queried), `:643–647` (`HostTailImpl::changed` sets an unread bool), `:678` (registered); no `PluginTail::get` call exists in the workspace. `crates/daw-engine/src/export.rs:101` (`tail_secs: 1.5`), `:286–291` (clamp 0..10), `:391` (`tail_frames + output_latency`).
- **Confidence:** Verified (grep across `crates/` finds no consumer of `PluginTail`).
- **Reachable path:** project with a reverb/delay CLAP insert → File > Export → `render_project_to_wav` → tail phase renders exactly `tail_secs`.
- **Impact:** exported audio is cut mid-decay. Default 1.5 s truncates anything longer; even the maximum 10 s truncates long ambient tails, and the UI gives no indication that a plugin's reported tail is ignored. Playback is unaffected (the stream keeps running after stop), so the defect is export-only — which is where it is least noticed and most damaging.
- **Numeric:** 4 bars at 120 BPM = 8 s; a reverb with a 4 s decay + default 1.5 s tail → the last 2.5 s of tail are dropped from the WAV.
- **Fix direction:** read `tail.get()` at mount/state change (and on `tail_changed`, which requires plumbing the flag out of the audio handler), keep `max(plugin_tail)` per project, and export `max(config.tail_secs, plugin_tail)` (plus a UI hint when the plugin tail is longer than the setting). Add an export test with a fake plugin exposing `PluginTail`.

#### P2-3 — Every CLAP parameter move serialises the entire plugin state on the next UI frame, and a knob drag does it once per frame

- **Where:** `crates/daw-engine/src/clap_host.rs:1271–1276` (`queue_param_value` sets `param_pending`), `:1420–1425` (`acknowledge_params` sets `params_applied`), `:895–901` (`take_state_dirty` ORs it); `crates/daw-ui/src/clap_sync.rs:50–56` (per-frame `service_clap_instances`), `:116–119` (`state_dirty` → snapshot), `:122–152` (`snapshot_clap_states_into_project` → `LoadedClapPlugin::save_state`), `:146–152` (compare + `Arc` replace).
- **Confidence:** Verified code path; impact Likely (scales with plugin state size).
- **Reachable path:** open the CLAP editor window (clap_ui.rs:733–745 sends `SetParam` on every slider change) → audio thread applies the event and sets `params_applied` → next frame `drain_engine_queues` → `service_clap_instances` → `save_state()`.
- **Impact:** while dragging any CLAP knob, each UI frame performs a full plugin state serialisation into a fresh `Vec<u8>`, then a memcmp against the project blob. For a sampler/organ with a multi-megabyte state this is a multi-MB alloc + serialise per 16.7 ms frame, i.e. UI stalls and allocator churn on a path the user triggers constantly. The state blob also replaces the project blob each frame, so undo snapshots taken during the drag are larger than necessary.
- **Numeric:** a 2 MB plugin state at 60 fps = 120 MB/s serialised and ~60 × 2 MB allocations/s; a 16.7 ms frame budget is consumed by `save_state` alone.
- **Fix direction:** throttle the state snapshot (e.g. at most every 250 ms and once on drag end / editor close / save / undo), or have `acknowledge_params` expose a generation counter the UI debounces. The param value is already delivered as an event, so per-frame state saves are redundant for correctness. Add a test that a burst of `SetParam` results in at most one snapshot per throttle window.

#### P2-4 — Dragging the project BPM with follow-tempo clips loops full-clip spectral stretches and swaps the whole audio schedule every frame

- **Where:** `crates/daw-ui/src/main.rs:1879–1883` (`previous_tempo.base_bpm() != project.transport.bpm` → `retime_audio_for_tempo` + `sync_tempo_to_engine` + `sync_audio_clips_to_engine` **per frame** while the BPM `DragValue` is dragged, transport.rs:528–544); `crates/daw-ui/src/media.rs:111–131` (per-clip `pending_tempo_render` + `SwapPreparedAudioClips` every call); `crates/daw-engine/src/audio_file.rs:294–304, 469–489` (`TempoClipRender::new` + request + stale-buffer fallback); `crates/daw-engine/src/tempo_clip.rs:20–70, 80–121` (per-segment `AudioStretch` over the whole window).
- **Confidence:** Verified call chain; impact Likely (depends on clip length / count).
- **Reachable path:** import a 1–5 minute audio file, enable Follow Tempo on the clip, then drag the transport BPM value.
- **Impact:** each frame re-requests a render for every follow-tempo clip; when a reply arrives, `pending_tempo` is cleared and the next frame requests again with the newer tempo, so the single `MediaLoader` thread renders the entire clip back-to-back for the duration of the drag. Meanwhile the engine plays the previous stretch against the new tempo map (`render_track_audio_clips` maps ticks with the new map while the buffer is the old stretch), so the material is mistimed/silent until the final render lands. The schedule is also rebuilt (`PreparedAudioClips::new`, HashMap + interval index) and swapped through the ring every frame.
- **Numeric:** 4-minute stereo 48 kHz clip = 11.52 M frames; a phase-vocoder stretch at ~20× real time is ~14 s of CPU per render. A 2 s BPM drag queues 2–4 such renders; the correct render can land 15–60 s after the drag ends, during which the clip plays the old stretch (wrong length) or silence.
- **Fix direction:** debounce tempo-driven re-renders (only request on drag end, or after 150–250 ms of no tempo change); keep the stale buffer but do not re-request per reply while a drag is active; and avoid `SwapPreparedAudioClips` when the schedule content is unchanged. Time-box the render (render in bounded chunks with cancellation) so a superseded request can abort.

#### P2-5 — Plugin instantiation and state restore run synchronously on the UI thread with no timeout

- **Where:** `crates/daw-ui/src/clap_sync.rs:254–262` (`load_from_path` on the UI thread from `sync_clap_plugins_to_engine`), `:230–235` (`instance.load_state` on the UI thread), `:167–172` (called from project open / every model change); `crates/daw-engine/src/clap_host.rs:717–841` (`PluginEntry::load`, `PluginInstance::new`, `state.load`). Contrast `crates/daw-ui/src/plugin_worker.rs:33, 202–219` where scanning *does* have a 15 s subprocess timeout.
- **Confidence:** Verified (no timeout/cancellation anywhere in the load path); Likely that some real plugins hang (licence dialogs, slow sample mounts).
- **Reachable path:** File > Open a project that references an installed plugin whose `instantiate`/`state.load` blocks (or that shows a modal). The whole `logic` frame and thus the UI stop; the audio thread keeps playing the old project until the app is killed.
- **Impact:** the application appears frozen; there is no "loading plugin…" progress or cancel; force-quit loses unsaved changes (recovery snapshot is only written at UI cadence). Because the scan blacklist only covers the scan subprocess, an already-installed plugin that hangs on load is never blacklisted.
- **Fix direction:** instantiate plugins on a dedicated CLAP main thread with a watchdog + cancel (CLAP requires one consistent main thread, not necessarily the UI thread), or fall back to a modal dialog with a timeout and a "disable this plugin and continue" path that removes the slot from the in-memory project. At minimum, load plugins after the first frame with a visible spinner so the window does not look dead.

#### P3-1 — Held-note (64) and event (256) caps silently drop notes/param events

- **Where:** `clap_host.rs:1139` (`held_seq_notes: [..; 64]`), `:1304–1306` (drop a note-on when all slots are held), `:42`, `:1301–1303`, `:1340–1352`, `:1285–1290` (`ParamValueEvent` push result ignored).
- **Confidence:** Verified.
- **Reachable path:** MIDI import/paste of a dense cluster (>64 notes overlapping at the playhead on one track) or a drum patch with long open mics; or automation on 8 lanes plus a chord in the same 256-frame chunk (unlikely because lanes are ≤8, so the cap is really only the 64 held notes).
- **Impact:** the 65th+ simultaneously held note on a track never reaches the plugin (its note-off is still sent, which plugins ignore for unknown ids). No status, no count. More than 256 events in one chunk silently drop the overflow (param edits or notes).
- **Fix direction:** size the held array from the project's actual concurrent-note maximum or report overflow via telemetry/status; return a bool from `queue_note_on` so `TrackMixer` can fall back or warn. Add a test with 65 overlapping notes.

#### P3-2 — Multi-port plugins: only port 0 in/out, `IS_MAIN` ignored, sidechain always silent, extra outputs discarded

- **Where:** `clap_host.rs:1489–1495` (only `in_bufs[0]` filled; other ports remain zeroed for the lifetime of the node), `:1552–1564` (only `out_bufs[0]` channels 0/1 read), `:1608–1635` (`IS_MAIN` never inspected; >8 channels or >64 ports rejects the whole load with "Unsupported CLAP channel layout").
- **Confidence:** Verified.
- **Reachable path:** load a multi-out drum sampler (8 stereo outs), a vocoder with a sidechain input, or a plugin whose main port is not index 0.
- **Impact:** sidechain inputs are permanently silent; secondary outputs vanish; a surround/multi-channel plugin cannot be loaded at all even though its main stereo pair is usable; a plugin with `IS_MAIN` on a non-zero port plays the wrong pair (likely silence).
- **Fix direction:** select the `IS_MAIN` port for the track feed and the main output for the return; allow loading when the main port is 1–2 channels and ignore/zero the rest; document sidechain as unsupported (or route the previous track's output into port 1).

#### P3-3 — `params.clear` is a no-op and `request_flush` is only honoured for bypassed nodes

- **Where:** `clap_host.rs:632` (`clear` empty), `:556–559` (`request_flush` sets a flag), `:1427–1442` (`take_flush_requested` only called from `flush_bypassed`).
- **Confidence:** Verified.
- **Reachable path:** a plugin calls `params->clear()` (common after a preset load) or `params->request_flush()` while active and not bypassed.
- **Impact:** the host keeps its cached value/lane and re-sends it, so the plugin's request to forget a value is defeated; the flush is deferred until the plugin is bypassed (possibly never). With the "lane wins" behaviour this can make a preset load appear not to apply to automated params.
- **Fix direction:** implement `clear` (drop the lane/cached value or switch the lane Off), and call `params.flush` at the next block whenever `flush_requested` is set, regardless of bypass.

#### P3-4 — Editing a knob on a Read-automated CLAP parameter is reverted within one chunk with no "Off/Write" transition

- **Where:** `graph.rs:1455–1466` (every `SetParam` calls `forget_sent_params`), `:390–451` (the lane re-sends), `daw-core/src/model.rs:2109–2136` (only active lanes are compiled).
- **Confidence:** Verified.
- **Impact:** a user drags a parameter that has a Read lane; the audio follows the lane within ≤256 frames (~5.3 ms @48 kHz), the slider snaps back on the next 250 ms refresh, and nothing indicates why. The only workaround is to disable the lane, which the UI does not offer from the knob.
- **Fix direction:** on a manual param edit, switch that lane to Off (and optionally arm Write) instead of re-asserting it; or show a "lane is reading" badge and require an explicit override.

#### P3-5 — Plugins are stopped/deactivated on the UI thread during engine teardown

- **Where:** `clap_host.rs:1582–1596` (`into_stopped` fallback), `:1092–1096` (`deactivate_node`), `daw-ui/src/main.rs:623–630` (`audio_host = None; channels = None; instances.clear()`), clack-host `PluginInstanceInner::drop` calling `deactivate_with` → `stop_processing`.
- **Confidence:** Verified (code + clack-host source).
- **Reachable path:** switch output device / sample rate / backend, or quit while a CLAP plugin is playing.
- **Impact:** CLAP specifies `stop_processing` as audio-thread-only; plugins that assert thread identity or touch thread-local audio state may misbehave or crash on device switch. Nodes retired through the normal garbage ring are stopped correctly on the audio thread, so this only affects the engine-drop path.
- **Fix direction:** on engine teardown, hand every mounted node back through the engine (drain `clap_garbage`) and call `stop_processing` before the engine is dropped, e.g. a final `AudioEngine::shutdown()` that stops the stream, stops nodes on the (now quiescent) audio thread, then hands them to the UI.

#### P3-6 — Scan blacklist has no clear/rescan-all action; one timeout hides a plugin until its file mtime changes

- **Where:** `crates/daw-ui/src/plugin_worker.rs:196–213` (blacklist read, skip on mtime match, write back), no UI caller to delete it (grep: only this file mentions `clap-scan-failures`).
- **Confidence:** Verified.
- **Impact:** a plugin that legitimately took >15 s once (cold cache, slow network home, antivirus) never appears in the plugin list again, with no message explaining why; the only fix is to find and delete `data_dir/clap-scan-failures.json`.
- **Fix direction:** add "Rescan all / clear failures" to the plugin browser and show blacklisted bundles greyed with the failure time.

#### P3-7 — A failed tempo render is cached forever; the clip silently disappears from playback

- **Where:** `crates/daw-engine/src/audio_file.rs:294–304` (`cached_tempo_audio` match gates a new request), `:316–323` (caches `Err`), `:469–489` (uses `Err` as a missing-media warning); `crates/daw-ui/src/media.rs:127` (`build_cached_schedule` warnings discarded).
- **Confidence:** Verified.
- **Reachable path:** a follow-tempo clip whose window exceeds `MAX_CLIP_FRAMES` (64 M frames ≈ 22 min @ 48 kHz; `TooManyFrames`), or a transient `AllocationFailed`/`StretchFailed`.
- **Impact:** the one-time status message (media.rs:184–190) is the only signal; afterwards the clip is absent from every schedule (silent) and `pending_tempo_render` never retries because the cached request "matches". Export reports it as missing media only if the user exports.
- **Fix direction:** do not cache terminal failures against the same request (or mark them retryable), retry on the next schedule build, and surface a per-clip missing-media badge.

#### P3-8 — Follow-tempo clips are stretched per tempo segment by independent stretchers with no crossfade at the seam

- **Where:** `tempo_clip.rs:104–113` (one `process_audio_window` per span), `audio_edit.rs:135–170` (a fresh `AudioStretch::with_seed(1)` per call); a 1:1 segment is a plain copy (`audio_edit.rs:95–105`) while its neighbour is phase-vocoded.
- **Confidence:** Unknown/Likely — needs an ear check on a sustained tone across a tempo change.
- **Reachable path:** a follow-tempo clip that spans a tempo point where the tempo actually changes (the only case that produces >1 span).
- **Impact:** the two sides are independently analysed/flushed; the output may exhibit a phase/level discontinuity at the seam, and the seam is not sample-aligned to the tempo change in the *stretched* domain. Worst case is a click on a pad across a tempo change.
- **Fix direction:** render each clip with one stretcher and time-varying rate (or crossfade a few ms around each `output_offset` seam). Verification: render a 220 Hz sine across a 120→60 BPM change and inspect the seam for a discontinuity.

#### P3-9 — Tempo render bookkeeping allocates per frame and the render cache is unbounded

- **Where:** `tempo_clip.rs:34–56` (`spans: Vec` per `new()`), `audio_file.rs:294–304` (`new()` called from `pending_tempo_render`, then again in `build_schedule_for`), `:289` (`tempo_audio: HashMap<u64, CachedTempoAudio>` retains a full stretched copy per follow-tempo clip, evicted only when the clip id leaves the project), `:377–395`.
- **Confidence:** Verified.
- **Impact:** 60 fps × N follow clips ⇒ 120 small Vec allocs/s and 2× tempo math per clip per frame while a clip is being dragged/edited; for long follow-tempo clips the cache holds both the decoded source and a full stretched copy (a 5-min stereo 48 kHz pair ≈ 115 MB each).
- **Fix direction:** cache the computed `spans`/request on the clip (or compare cheap fields first), and bound the render cache by total frames (e.g. LRU) rather than by clip lifetime.

#### P3-10 — Bypassing a latency plugin changes total PDC instantly; seeks/stop reset all delay lines

- **Where:** `clap_host.rs:1258–1264` (`latency()` returns 0 when bypassed), `graph.rs:651–718` (compensation recomputed per block), `fx.rs:31–38` (`CompensationDelay` resets whenever the delay changes), `graph.rs:1265–1273` (`StopAndRewind`/`SeekTick` → `reset_compensation`).
- **Confidence:** Verified.
- **Impact:** toggling bypass on a plugin with meaningful latency makes the whole mix jump forward/back by that latency and blanks the delay lines; after every seek the output is silent for up to `track_latency+return_latency` while the lines prime (no pre-roll is rendered). With 37 samples (0.8 ms) this is inaudible; with a 4096-sample linear-phase EQ (85 ms) it is an audible gap/jump on every seek and bypass.
- **Fix direction:** keep a bypassed plugin's latency in the PDC total (the common DAW choice) or crossfade/short-prime the delay lines on change; render `total_latency` frames of pre-roll on seek and discard them so playback starts immediately.

#### P3-11 — Test coverage gaps in this lane

- **Where:** `tempo_clip.rs:124–184` has 2 tests (constant tempo, one mid-clip change); `clap_host.rs:2608–3027` has scan, transport, GUI, rack render/allocation, effect order, builtins.
- **Missing (each with the regression it would catch):** multi-change spans + clip starting mid-segment (proportional split); `offset_secs` + `duration_secs` + source shorter than the window (silence padding); a sub-100 ms segment (`StretchFailed`); a source rate ≠ engine rate (unit consistency); `process()`/`start_processing()` failure (P2-1); a latency-change restart actually updating compensation (only static latency is tested); >2-channel/multi-port (P3-2); 65 held notes (P3-1); tail (P2-2); a `SetParam` burst → one snapshot (P2-3).
- **Fix direction:** add the above to the existing modules; reuse `clap_host::tests`' fake entry pattern for a latency-changing and a tail-reporting plugin.

### 4. Leads not yet traced (hypotheses — not findings)

- `clack-host`'s `PluginInstance::activate` is called with `min_frames_count: 1`; a plugin that requires a minimum block >1 would be activated with an impossible contract. No evidence any real plugin does this; no test.
- `HostParamsImplMainThread::rescan` flags are collapsed to one bool per instance (`take_params_rescan`, clap_host.rs:880–883), so the UI cannot distinguish "values changed" from "info changed" and always drops the whole cache. Correctness is fine; a per-flag rescan would avoid refetching ranges.
- `default_clap_search_paths()` is computed twice in `load_from_path` (739–751) and once per `pending_tempo_render` caller — cheap, but 2 file-system-independent Vec allocs per load. Not worth a finding.
- `ClapPluginRack::ensure_slot_mut` rejects a mount when all 16 slot ids are live (e.g. a mount racing a `Command::RemoveTrack` on the other ring). The UI removes its `mounted` record on failure but does not re-sync until the next model change, so the plugin could stay unmounted until an unrelated edit. Low probability; not traced to a concrete user repro.
- Export and live mount bypassed plugins differently (export skips them entirely, live mounts them bypassed). Latency is 0 in both, and output should match; the only divergence is a bypassed *instrument*, which falls back to the internal synth in both paths. Not traced further.
- `ClapAudioNode::process_block` clears `input_events` even when `status_ok == false`; a plugin that recovers after an error could miss a note-off and leave a voice ringing. Depends on the plugin recovering; not traced.

### 5. Unknowns needing a device, ear, or manual DAW run

- **P3-8 seam quality** at a tempo change inside a sustained follow-tempo clip (need to listen; the analysis above says `audio-stretch::exact` pre-rolls correctly, so it may be clean).
- **P2-5 hang likelihood**: which installed plugins block in `instantiate`/`state.load`. Needs a manual project-open test with a known slow/licence-dialog plugin.
- **P2-2 audible truncation**: verify with a long-tail reverb that the exported WAV ends before the decay (objective, but needs a render).
- **P2-1 frequency**: which plugins return `CLAP_PROCESS_ERROR` in normal use; the consequence is clear, the trigger rate is not.
- **P3-5 thread compliance**: whether any installed plugin actually asserts on the thread of `stop_processing` during device switch/quit.
- **Native plugin crash containment**: a segfaulting C/C++ `.clap` will kill the process; untestable in this lane.
- **P3-10 seek gap**: whether a 4096-sample lookahead plugin produces an audible gap on play-from-seek in practice (needs a plugin + ears).
- **PDC + recording**: I traced audio-take alignment as PDC-correct (recording.rs:594–603 + 920–934). Confirm with a loopback test that a click recorded on a track with a 100 ms-latency plugin lands on the grid. (If it does not, P2-1-class finding in recording.rs.)

### 6. Top 3 risks in this lane

1. **Silent plugin failure** (P2-1): a plugin that fails `start_processing`/`process` — including any panic in OverDAW's own built-in plugins — turns into a permanent unprocessed/silent track with no error, and exports the wrong audio. This is the highest-impact correctness hole because the user cannot see it.
2. **Per-frame whole-state snapshots on param edits** (P2-3): every CLAP knob drag serialises the plugin state each frame; with a large-state plugin this stalls the UI, and it is on a very common path.
3. **BPM drag × follow-tempo clips** (P2-4): the drag loops full-clip spectral stretches in a single background thread and swaps the whole schedule every frame, so tempo editing with long audio clips becomes CPU-bound and plays mistimed audio for seconds after the drag.

**Subsystem verdict:** the CLAP **realtime path and PDC math are sound** — pre-allocated buffers, atomics-only host callbacks, a genuine `assert_no_alloc` test, and a latencies-reported-once/compensated-once chain that is pinned by tests (37 samples, dry and wet on the same frame). The **tempo render math is correct** (units, splits, cache identity, resampling endpoints all verified), and the weak points are not in the DSP: they are in **failure visibility** (silent plugin errors, ignored plugin tail, unretried render failures), **main-thread work** (unbounded `save_state` per frame, untimed plugin load), and **tempo-drag scheduling**. No P0/P1 found; five P2s, all fixable without architectural change except the plugin-load timeout (needs a dedicated CLAP main thread).

## Agent A5 — Engine DSP, recording, audio files & export

**Agent:** A5 (independent)
**Lane:** `crates/daw-engine/src/synth.rs`, `fx.rs`, `audio_input.rs`, `audio_file.rs`, `audio_edit.rs`, `export.rs`, `metronome.rs`, `midi_in.rs`, `crates/daw-engine/Cargo.toml`
**Repository:** `/home/haydend/over_daw`
**HEAD:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (branch `polish/m3-ui-followups`)
**Tree:** `26dce23be41848a5195e1cf464aa091d9c9acbc4`
**Date:** 2026-12-08
**Method:** read every lane file end-to-end (line counts below), then followed every call path that consumes them. Read-only; no cargo/git writes, no builds/tests were run. Prior `DEEP_ANALYSIS-*.md` files were deliberately not opened before forming these findings.

### Files read

Lane files (all read in full):

| File | Lines |
| --- | --- |
| `crates/daw-engine/src/synth.rs` | 646 |
| `crates/daw-engine/src/fx.rs` | 816 |
| `crates/daw-engine/src/audio_input.rs` | 483 |
| `crates/daw-engine/src/audio_file.rs` | 700 |
| `crates/daw-engine/src/audio_edit.rs` | 447 |
| `crates/daw-engine/src/export.rs` | 1094 |
| `crates/daw-engine/src/metronome.rs` | 359 |
| `crates/daw-engine/src/midi_in.rs` | 364 |
| `crates/daw-engine/Cargo.toml` | 31 |

Skill references (read in full): `.opencode/skills/daw-deep-analysis/references/architecture-map.md`, `.../checklists.md`.

Supporting files read because a lane call path required them:

- Full: `crates/daw-core/src/file_io.rs` (76), `crates/daw-core/src/shared.rs` (116), `crates/daw-core/src/time.rs` (568), `crates/daw-core/src/tempo.rs` (471), `crates/daw-core/src/intervals.rs` (87), `crates/daw-engine/src/host.rs` (288), `crates/daw-engine/src/tempo_clip.rs` (184), `crates/daw-engine/src/lib.rs` (45), `crates/daw-ui/src/recording.rs` (986), `crates/daw-ui/src/plugin_worker.rs` (231), `crates/daw-ui/src/track_render.rs` (368), `crates/daw-ui/src/media.rs` (310), `crates/daw-ui/src/midi_input.rs` (65), `crates/daw-ui/src/command_palette.rs` (relevant region 100–240).
- Partial, traced regions: `crates/daw-engine/src/graph.rs` (1–300, 300–779, 778–1257, 1258–1541, 1560–1799, selected tests 1740–2080, 2330–2440, 2940–3287), `crates/daw-engine/src/sequencer.rs` (1–220, 344–545), `crates/daw-core/src/model.rs` (26–450, 540–760, 960–1150, 1330–1350), `crates/daw-core/src/command.rs` (60–340, 695–760), `crates/daw-ui/src/project_files.rs` (60–190, 197–470, 686–760, 783–1012, 1050–1181), `crates/daw-ui/src/main.rs` (235–340, 590–670, 795–905, 1240–1310, 1385–1540, 1840–1920, 2100–2175, 2480–2515), `crates/daw-ui/src/transport.rs` (100–300), `crates/daw-ui/src/audio_settings.rs` (150–179), `crates/daw-ui/src/keyboard_input.rs` (55–220).
- Dependency source consulted only to check panic/alloc behaviour: `symphonia-core-0.5.5/src/audio.rs` (`SampleBuffer`), `symphonia-format-riff-0.5.5/src/wave/*`, `hound` writer notes.

### Coverage — checklist answers

#### Checklist 1 — real-time audio thread (my lane surfaces)

- **`Synth` (synth.rs) — clean.** `render_add` (390–514) is allocation-free, lock-free, and uses only fixed-size arrays; note-on/off paths (190–381) are allocation-free (`unwrap_or_else` only). Voice stealing snapshots `active_indices` in a stack array. Panic paths are guarded (`.min(127)`, `.max(1)` sample rate, clamped velocity, `Option` handling). Denormal tails are flushed at 1e-6 for the de-click tail (500–502) and the envelope reaches exact zero (464–468). `assert_no_alloc` is exercised through `graph.rs:2003` and the synth tests at 531–645. **Evidence checked:** the full file plus the graph call site at `graph.rs:663–666`.
- **`fx` (fx.rs) — clean.** `CompensationDelay::process` (31–49), `StereoSvfFilter::process_block` (128–197), `StereoDelay::process_block` (272–348), `StereoReverb::process_block` (494–543) are all allocation-free and lock-free; buffers are pre-allocated in constructors. Reverb has an `assert_no_alloc` test (`fx.rs:601–625`). Non-finite samples are sanitised at every input (`sanitize_f32`, 546–549); the SVF flushes its integrators (200–208); the reverb flushes comb/all-pass state (379–411). The only un-flushed feedback path is `StereoDelay` — it decays through `tanh` and clears on bypass, but there is no explicit denormal flush while enabled; this is a lead, not a proven defect (see Leads).
- **`Metronome` (metronome.rs) — clean.** All buffers allocated in `new` (51–72); `begin_block`/`render`/`mix_into` (124–206) only index pre-allocated buffers with bounds clamped; no allocation/lock/panic. Count-in and song clicks are sample-accurate (`first_beat_at_or_after`, 208–223) and the delay line aligns the click with PDC (192–206). Tests at 272–358.
- **`midi_in` (midi_in.rs) — clean for RT/alloc.** The OS MIDI callback (246–273) uses SPSC `rtrb` pushes and `Mutex::try_lock` only; never blocks and never allocates. `parse_midi_bytes` (50–89) is allocation-free and masks data bytes. `disconnect`/`connect` locks run on the UI thread (116–133, 232–289). Drop counters are surfaced to the status bar (`daw-ui/src/midi_input.rs:49–63`).
- **`audio_input` capture callback (audio_input.rs:155–217) — clean.** No allocation, no locks; samples are sanitised/clamped; peaks are collected in an atomic; monitoring ring drops instead of blocking. `MonitorFeed::add_into` (283–327) is allocation-free.
- **Overall callback path (`graph.rs`) — clean on the parts I traced.** `render_interleaved_with` (991–1116), `render_chunk` (569–774), `apply_automation` (390–451), `drain_commands` (1217–1413), `drain_clap_commands` (1415–1481) use pre-allocated scratch and fixed-capacity rings; the `assert_no_alloc` headless test covers synth/filter/delay/commands (`graph.rs:1968–2080`). I found no mutex, no logging, no file IO, and no per-block unbounded loop on the callback path. Existing test gap: no dedicated `assert_no_alloc` test for `MonitorFeed::add_into` (it is exercised only by `input_monitor_plays_through_the_chosen_track_only`, `graph.rs:2387–2434`).

#### Checklist 4 — recording, export & file safety

- **Atomicity of ordinary writes:** project save (`daw-core/src/model.rs:1219`), recovery (`daw-ui/src/project_files.rs:404`), MIDI export (`project_files.rs:732`), and **WAV export** (`export.rs:377–378`, `423–424`) all stage with `AtomicFile`; `AtomicFile::commit` enforces no-clobber at rename time (`file_io.rs:29–37`), so the `try_exists` check in `export.rs:268–270` is only an early error and the overwrite policy is authoritative at commit. **PASS.**
- **Atomicity of takes:** **FAIL** — `write_recording_wav` writes directly to the final take path (finding A5-2).
- **Count-in / cancel creates no clip and no WAV:** `finish_recording` takes the session, sends `CancelCountIn` for `RecordPhase::CountIn`, and returns before any take write (`recording.rs:391–419`); `capture_audio_input` discards input while in CountIn (`recording.rs:588–593`). **PASS.**
- **Export length and tail:** traced end-to-end and mathematically correct: the playing pass writes `end − (start + PDC)` frames, the stopped tail pass writes `tail + PDC` frames, so total = `(end − start) + tail` with the whole song latency-flushed; plugin/reverb/delay tails continue after `SetPlaying(false)` because the master FX process the compensation-delay flush (`export.rs:389–416`, `graph.rs:1058–1074`). Verified against the length assertions in `export.rs:948–1007` and `1064–1093`. **PASS** (test gap: no export test with a nonzero CLAP latency; the skip path is only exercised with `output_latency == 0`).
- **Export range:** FullSong uses the last clip end (falls back to loop end for an empty song), LoopRegion uses the loop bounds; `end <= start` is `EmptyRange`; the 4 GiB WAV guard covers song+tail (`export.rs:274–306`). **PASS.**
- **Stem export routing/gain/pan:** `export_tracks_to_wav` clones the project, drops return tracks, clears sends/mute/solo, sets master unity and disables master delay/reverb (`export.rs:225–257`). The mixer applies track bidirectional pan law, fader and automation before the stem tap (`graph.rs:734–760`); returns are compensated to the same total latency. Cross-checked by `selected_track_export_across_a_tempo_change_matches_neutral_master_dry_solo` (`export.rs:620–729`) which byte-compares a stem against a neutral master dry solo. **PASS.** Caveat: 16-bit PCM stems keep the master soft-clipper, so only Float32 stems preserve headroom (documented in the function docs; `preserve_headroom` is `config.format == Float32`).
- **Overwrite policy at commit for export:** **PASS** (see above).
- **Watchdog at launch:** **FAIL** — no render watchdog (finding A5-6).
- **Progress truth:** **FAIL (polish)** — export is an indeterminate spinner (finding A5-7).
- **Missing media:** range- and mute/solo-filtered (`audio_file.rs:410–432`), deduplicated by path, cached so builds don't re-stat every frame (`audio_file.rs:406–466`), errors retained as `ExportError::MissingMedia` and relinkable from the dialog (`project_files.rs:952–990`). **PASS.** Minor: a tempo-stretch failure is surfaced through the same “missing media” wording.
- **Recording timing end-to-end:** partially covered — the take head is not auto-aligned and the count-in transition has a variable frame (finding A5-10).
- **Guards around project replacement:** **FAIL** — active recordings are dropped by New/Open/Demo/drag-drop/Close/undo (finding A5-1).

#### Checklist 5 — untrusted audio decode

- **Huge headers / gigantic frame counts:** bounded. The decoder stops at 64 Mi frames (512 MiB stereo) per file before reserving (`audio_file.rs:150–155`); packet frames come from the decoder, not the header chunk size; the interleaved `SampleBuffer` is sized from the packet capacity and assert-checked by symphonia. **PASS.**
- **Zero channels / zero frames:** explicitly skipped (`audio_file.rs:144–148`); zero sample rate and empty output are rejected (`209–214`). **PASS.**
- **None-finite / hot samples:** `sanitize_sample` clamps to ±16 and maps NaN/Inf to 0 (`225–232`). **PASS.**
- **Decode cache bounds:** **FAIL (polish)** — no global cap/eviction (finding A5-8).
- **Missing-media bookkeeping:** `MissingMedia { path, reason }` retained, relink via `retry_path`, failures cleared on retry/open (`audio_file.rs:268–400`; `daw-ui/src/media.rs:164–293`). **PASS.**
- **Path handling:** the UI resolves relative project paths against the project folder and the engine stores absolute paths (`project_files.rs:1122–1151`); the engine API assumes resolved paths (the `project_path` option only protects the export destination). Acceptable for the app; a lead for direct engine consumers.

#### Checklist 6 — DSP correctness

- **Non-finite propagation — clean.** Every fx input is sanitised (`fx.rs:173–174, 312–313, 520–521`); SVF state is flushed (200–208); synth accepts only sanitised ADSR/patch/gain (`model.rs:65–145, 1023–1071`); decode and capture sanitise. A NaN from a third-party CLAP plugin is killed at the master soft clip (`graph.rs:1089–1093, 1556–1568`) or by the export guard (`export.rs:545–553`). **PASS.**
- **Denormals — mostly clean.** SVF, reverb and synth tails flush; master delay decays through `tanh` but has no explicit flush while enabled (lead). **PASS with a lead.**
- **Clipping — clean.** Master `soft_clip` bounds to ≤1.0 with a NaN guard; PCM16 conversion rounds within [-32767, 32767]; Float32 stems skip the clipper. Metronome click peak = `ACCENT_LEVEL * gain` ≤ 1.0, then soft-clipped.
- **Param clamping/smoothing — clean on the built-in path.** Every synth/filter/delay/reverb setter calls `sanitized` (`model.rs:65–239`); volume/pan clamps at every engine entry (`graph.rs:1539–1553`); automation values go through `sanitize_volume/pan` (`graph.rs:414–415`) and CLAP parameter lanes are normalised 0..1 and denormalised against the lane range (`command.rs:90–97`). A hand-edited project can still supply an unbounded (but finite) lane min/max — lead, not a proven in-app defect.
- **Sample-rate independence — partial.** All built-ins use the engine sample rate and the engine is rebuilt on device change (`host.rs:217`); the gap is band-limited resampling of audio clips and monitoring (finding A5-5).
- **Metering placement — clean enough.** Track peaks are post-fader pre-send-alignment (`graph.rs:762–768`); master peaks are post-master-gain and pre-soft-clip (`1080–1087`). The clip LED therefore reports a pre-limiter over (tooltip says “Master output clipped”); defensible as a limiter-active indicator, but the wording is slightly loose.
- **Tail handling — clean** (see checklist 4 export length).
- **Loudness metering:** there is no `loudness.rs` in the current tree (the architecture map is stale); out of this lane.

#### Checklist 2/3/7/8/9 — outside-lane touchpoints

I did not audit tempo-map edit correctness, CLAP PDC itself, UI focus/DPI, or undo coverage as primary scope. I did verify the pieces they depend on here: `TempoMap::tick_to_sample` is monotone/rounding-stable (`tempo.rs:174–208`, tests 427–457), the export uses it consistently, and `AtomicFile`/`paths_refer_to_same_file` behave as the export code assumes.

### Findings

No P0 was found in this lane: I found no reachable audio-callback panic/UB, no lock or allocation on the output callback path, and no data corruption in the export file itself.

---

#### A5-1 — P1 — Active recording is silently discarded by project open/new/demo/close/drag-drop and by undo/redo

**Where**
- `crates/daw-ui/src/project_files.rs:197–204` (`request_project_action`: guards only `is_dirty`/gesture)
- `crates/daw-ui/src/project_files.rs:232–253` (`replace_project`; `self.recording.session = None;` at 253)
- `crates/daw-ui/src/project_files.rs:225–228` (`ProjectAction::Close` sets `closing` only)
- `crates/daw-ui/src/project_files.rs:325–339` (window-close guard checks dirty/gesture/export, not recording)
- `crates/daw-ui/src/project_files.rs:458–462` (dropped `.json` → `request_project_action(Open)`)
- `crates/daw-ui/src/main.rs:1422–1453` (File → New/Open Recent/Demo while recording)
- `crates/daw-ui/src/command_palette.rs:228` (“Open demo”)
- `crates/daw-ui/src/main.rs:881–905` (`perform_undo`/`perform_redo`; no recording guard) and `main.rs:1522–1530` (History jump)
- `crates/daw-ui/src/main.rs:2126–2132` (track delete *is* guarded; recording-track freeze is guarded at `track_render.rs:94–102`) — showing the intended pattern
- `crates/daw-ui/src/recording.rs:202–227` (`end_recording_for_engine_restart` exists but is called only from the audio-device restart at `main.rs:615–616`)

**Confidence:** Verified (full UI → model → engine path read).

**Reachable path**
1. Arm an empty/armed track, press Record (count-in 0 or >0). `recording.session` holds the take; the project is *not* marked dirty by recording (`recording.rs:284–389`; dirty tracks project mutations only, `main.rs:870–878`).
2. While recording, choose File → New Project, Open Project…, a recent project, the demo, drop a `.overdaw.json` on the window, or press Ctrl+Z after having added the armed track.
3. `request_project_action` sees `is_dirty == false` (fresh session) and applies immediately; `replace_project` sets `recording.session = None` and rebuilds the engine. The in-memory take (audio `Vec` or MIDI note map) is dropped with no prompt and no “recording cancelled” status.
4. Closing the window follows the same path: the close is blocked only for dirty/gesture/export, so `Close` sets `closing` and `Drop for DawApp` (`main.rs:242–255`) drops the session without writing the take.
5. Undo/redo during a take replaces `self.project` with a snapshot. If that snapshot does not contain the recording track (very common: undo the “add track” step), `finish_audio_take` writes the WAV first and then `project.add_audio_clip(...)` returns `None` (`recording.rs:690–698`), or `add_clip` returns `None` for MIDI (`452–476`) — both return `false` with **no status message**; the audio file is orphaned.

**Impact:** An entire take (performance) is lost with no warning; the “Save” path before closing is worse — the project saves without the take, then exits. Undo leaves an unreferenced WAV in the recordings folder. This directly violates checklist 4's “every path that replaces/closes a project routes through the same recording/save guard”.

**Fix direction:** Add a single `recording.session.is_some()` guard in `request_project_action` and the window-close path (offer Finish / Discard / Cancel, reusing `finish_recording(ui_time, true)` before replacing); disable undo/redo/history-jump (or commit the take first) while a session is live; make `finish_audio_take` return a status for a missing track and delete the just-written file if the clip cannot be added; add regression tests for New/Open/Close/undo during a simulated session.

---

#### A5-2 — P2 — Recorded takes are written directly to the final path, not staged/committed

**Where**
- `crates/daw-engine/src/audio_input.rs:366–407` (`write_recording_wav` → `write_stereo_wav` → `hound::WavWriter::create(path, spec)` at 402)
- `crates/daw-ui/src/recording.rs:660–680` (path chosen with `!path.exists()`, then `write_recording_wav(&path, ...)` at 673)
- Contrast: `crates/daw-engine/src/export.rs:377–378, 423–424` and `crates/daw-core/src/file_io.rs:29–37`
- Other generated audio uses a `TempPath` (`recording.rs:895–918`, `track_render.rs:279–283`, `clip_process.rs:99`); takes do not.

**Confidence:** Verified.

**Reachable path:** Finish any audio take → `finish_audio_take` → `write_recording_wav`. `hound::WavWriter::create` truncates/creates the destination immediately and patches the RIFF/data lengths only in `finalize()`. If `write_sample`/`finalize` fails (disk full, quota, I/O error) or the process is killed mid-write, a partial `<Track> <stamp>.wav` remains in `recordings_dir` with a zero/incorrect data length. No clip is added because the function returns before `add_audio_clip`; the take's samples are dropped (the session was already taken at `recording.rs:392`). The next take picks the next suffix because `path.exists()` is true, so the orphan is never cleaned or referenced.

Also note the path is chosen by a seconds-resolution timestamp + track name, so two app instances can resolve the same path; the second `create` truncates the first take.

**Impact:** Violates the “recorded takes are written atomically; a failed write leaves destination intact and the take retryable” invariant. On disk-full a completed performance is permanently lost, leaving an unplayable file; on a kill, a corrupt WAV looks like a take in Finder/Explorer; orphans accumulate.

**Fix direction:** Write to `AtomicFile`/`tempfile::NamedTempFile` inside `recordings_dir`, finalize + `sync_all`, then `persist_noclobber` to the chosen name; on any error delete the staging file and offer “Save take to…” (the samples are still in memory); reserve the name with `tempfile::Builder`/`O_EXCL` instead of `exists()`.

---

#### A5-3 — P2 — Input-stream errors are counted but never surfaced or acted on

**Where**
- `crates/daw-engine/src/audio_input.rs:29, 64–66, 134–138, 207–216` (error callback increments `AtomicU64 errors`; `error_count()` is public)
- `crates/daw-ui/src/recording.rs:568–614` (`capture_audio_input`: reads peak and dropped frames, never `error_count()`)
- `crates/daw-ui/src/recording.rs:630–636` (only `dropped_frames()` is reported at finish)
- No consumer of `AudioInput::error_count()` anywhere in the tree (grep)

**Confidence:** Verified (accessor has no call site).

**Reachable path:** Record audio. The input stream calls its error callback (`build` at `audio_input.rs:207–216`) on a device error (unplug, xrun, backend failure). The counter increments; the UI never reads it. The take continues with whatever the API delivered, or stops receiving frames. At finish the clip is shorter/silent, and the status is “Recorded N s” (or “no audio captured” if < 50 ms) with no mention of a device error. `dropped_frames` does not increase for device errors, so the existing warning at `recording.rs:707–712` does not fire.

**Impact:** Silent truncated takes and confusing “no audio captured” reports after an interface failure; the user blames latency/settings. The MIDI side already demonstrates the intended pattern (`midi_input.rs:49–63` surfaces dropped events).

**Fix direction:** Poll `error_count()` during a take (and while testing/monitoring); on increase, set a persistent error status, route it to Audio & MIDI Settings, and either abort the take with a clear message or mark the take as “device error” in the clip name/status. Add a test with a mocked counter.

---

#### A5-4 — P2 — Long takes are buffered entirely in RAM and duplicated at finish on the UI thread

**Where**
- `crates/daw-ui/src/recording.rs:40–48` (`AudioTake.samples: Vec<f32>`)
- `crates/daw-ui/src/recording.rs:590, 601, 633` (append every drained frame; no cap)
- `crates/daw-ui/src/recording.rs:637–721` (offset drain/splice, WAV write, `recording_to_decoded`)
- `crates/daw-engine/src/audio_input.rs:350–364` (`recording_to_decoded` unzips the interleaved take into two new `Vec`s and computes 1024 peaks)
- Transport never stops at the song end (loop disabled at record start, `recording.rs:349`), so a forgotten recording grows without bound.

**Confidence:** Verified mechanism; magnitude is arithmetic (long-take manual run in Unknowns).

**Reachable path:** Record audio for a long rehearsal/session → press Stop. All samples live in `AudioTake.samples`; `finish_audio_take` then writes the WAV, builds a second copy (`left`/`right` from `as_chunks::<2>()`), computes peaks, and inserts the decoded buffer — all synchronously on the egui UI thread. `apply_record_offset` also drains/splices that Vec up front.

**Numeric example:** 48 kHz × 2 ch × 4 B = 384 kB/s. 10 min = 230 MB; 1 h = 1.38 GB; at finish the take + decoded copy peak at ≈ 2.76 GB; 2 h ≈ 5.5 GB. On a 8 GB laptop with the project/caches loaded this can abort the process (losing the take). Even a 10-min take means a multi-hundred-MB copy plus disk write on the UI thread (visible freeze at Stop).

**Fix direction:** Stream captured frames to a staging WAV from the drain path (the UI already drains every ~16 ms), or add a bounded take buffer with a clear “max take length reached” stop; at minimum avoid the second full copy (`recording_to_decoded` could consume/reuse the interleaved buffer or decode lazily) and move write/peak generation to the media worker. Add a long-take memory/freeze test.

---

#### A5-5 — P2 — Audio clip playback and input monitoring decimate without an anti-alias filter

**Where**
- `crates/daw-engine/src/graph.rs:1624–1626` (`ratio = buffer.sample_rate / eng_sr`)
- `crates/daw-engine/src/graph.rs:1644–1657` (`src_pos` advances by `ratio` per output frame; `hermite_at` at 1725–1738)
- `crates/daw-engine/src/audio_input.rs:305–326` (`MonitorFeed::add_into`: `step = input_rate/output_rate`, linear interpolation, no low-pass)
- `crates/daw-engine/src/audio_edit.rs`/`tempo_clip.rs` return audio at the source rate, so the same path applies to stretched clips.

**Confidence:** Verified mechanism (code is unambiguous); audibility is certain from sampling theory (ear check listed in Unknowns).

**Reachable path:** Import/record a 96 kHz file while the engine runs at 48 kHz (common: a 96 kHz interface recording, or 96 kHz media in a 48 kHz project), or export a 48 kHz media project at 44.1 kHz. The clip renderer reads source sample `2k` for output frame `k` (or advances by 1.088) with cubic interpolation and no prefilter.

**Numeric example:** source 96 kHz containing a 30 kHz component, engine 48 kHz, ratio = 2.0. Output frame `k` reads source sample `2k`, so the component appears at |30 kHz − 48 kHz| = **18 kHz** at full level. A 48 kHz clip in a 44.1 kHz export (ratio 1.088) folds 23 kHz to ~21.1 kHz. A 30 kHz test tone is trivial to hear as an 18 kHz whistle; cymbal/air content turns into grit.

**Impact:** Audible aliasing/distortion whenever media rate ≠ engine rate, which is exactly the case for 96 kHz recordings played in a 48 kHz session (and for monitoring a 96 kHz input at 48 kHz — the monitor path has the same defect). Tempo-stretched clips inherit it.

**Fix direction:** When `ratio > 1`, low-pass before decimation (a polyphase/half-band SRC, or at least a 2-pole Butterworth at 0.45 × output Nyquist applied in the read path; the clip cache could store a rate-converted copy at the engine rate on import/load). Add a test that a 30 kHz tone in a 96 kHz buffer does not fold to 18 kHz.

---

#### A5-6 — P2 — Export has no watchdog and its close guard can trap the app when a plugin hangs

**Where**
- `crates/daw-ui/src/plugin_worker.rs:175–181` (`run_render` calls `child(..., None, cancel)`; no timeout)
- `crates/daw-ui/src/plugin_worker.rs:49–70` (the loop only has a deadline when `timeout` is `Some`; only `SCAN_TIMEOUT = 15 s` is used, line 33/212)
- `crates/daw-ui/src/project_files.rs:325–339` (window close is cancelled while `export.is_running()`)
- `crates/daw-ui/src/project_files.rs:788, 997` (the export window can be closed via X while rendering) and `923–941` (the only Cancel button lives inside that window)

**Confidence:** Verified.

**Reachable path:** Export a project containing a third-party CLAP plugin that hangs in `process()`/load/state restore. The child runs `export_project_to_wav` forever; the parent’s `child` loop polls only the cancel flag. If the user closes the export dialog (allowed), the only Cancel control disappears; clicking the window X is refused with “Wait for the WAV export to finish before closing”. The user must know to reopen File → Export WAV and press Cancel (or force-kill).

**Impact:** A hung plugin can make export appear stuck indefinitely and prevent a normal app close; the architecture-map invariant “export cannot hang forever” is only satisfied by a manual, easily hidden control.

**Fix direction:** Add an idle/overall watchdog with progress heartbeats from the renderer (e.g., the child appends `{frames_written,total}` to a sidecar file every N chunks; parent kills after e.g. 30 s of no progress), and keep a Cancel action reachable from the status bar / window-close prompt. At minimum, make the close guard offer “Cancel export and quit”.

---

#### A5-7 — P3 — Export progress is an indeterminate spinner and failures are silent once the dialog is closed

**Where**
- `crates/daw-ui/src/project_files.rs:923–941` (only `Spinner` + “Rendering audio…”)
- `crates/daw-ui/src/project_files.rs:341–362` (`Finished(Ok)` sets a status; `Finished(Err(..))` does not)
- `crates/daw-engine/src/export.rs:426–430` (`ExportSummary.frames_written` exists but is only shown as total duration after completion)
- `crates/daw-ui/src/project_files.rs:788, 997` (dialog can be closed during render)

**Confidence:** Verified.

**Reachable path:** Start a long export, close the dialog. On a missing-media/disk-full/plugin failure the state becomes `Finished(Err)` with no status-bar message; the user sees nothing unless they reopen File → Export WAV. While rendering there is no frame progress, so a legitimate multi-minute export is indistinguishable from a hang (see A5-6).

**Impact:** Checklist 4 “progress heartbeat carries real frame counts / progress is truthful” is not met; failures are easy to miss, which matters more because the export can outlive the dialog.

**Fix direction:** Report progress from the render loop (the child already knows `frames_written`; expose a `progress` sidecar/IPC or a coarse percentage) and always `set_status` on `Finished(Err)` (with the first line of the error), plus a persistent “export failed” badge.

---

#### A5-8 — P3 — The decode cache has no global memory bound

**Where**
- `crates/daw-engine/src/audio_file.rs:285–290` (`entries`, `failed`, `tempo_audio` HashMaps)
- `crates/daw-engine/src/audio_file.rs:150–155` (per-clip 64 Mi-frame / 512 MiB cap only)
- `crates/daw-engine/src/audio_file.rs:377–395` (`retain_project_media` prunes only paths absent from the current project)
- `crates/daw-engine/src/tempo_clip.rs:90–113` (each follow-tempo render can allocate up to another 64 Mi frames)

**Confidence:** Verified (no cap/eviction code).

**Reachable path:** Import/open a project with many long audio clips. Every unique path is decoded and kept as `Arc<DecodedAudio>` (stereo f32) until it disappears from the project; follow-tempo clips also keep a stretched buffer per clip; the export cache does the same in the worker.

**Numeric example:** a 25-minute 44.1 kHz stereo clip is ≈ 66 M frames × 2 × 4 B = **512 MiB** (the cap). Ten such clips = **5 GiB** resident; ten 5-minute clips = 1.15 GiB. A follow-tempo clip adds up to another 512 MiB. There is no “evict least-recently-used” path, so deleting a clip is the only way to release it.

**Impact:** Large projects can exhaust RAM with no warning; memory is retained even while a clip is not audible. Tech debt/polish rather than a correctness bug.

**Fix direction:** Introduce a budgeted cache (LRU by bytes, e.g. 1–2 GiB) with re-decode on miss, or a streaming clip reader; for export, bound tempo-render memory (render spans on demand rather than concatenating whole clips).

---

#### A5-9 — P3 — Untrusted sample-rate headers are only checked for zero; absurd rates import as silent/tiny clips

**Where**
- `crates/daw-engine/src/audio_file.rs:99` (`sample_rate` from codec params, defaults 0)
- `crates/daw-engine/src/audio_file.rs:140–143` (adopted from the spec without validation)
- `crates/daw-engine/src/audio_file.rs:209–211` (only `sample_rate == 0` is an error)
- `crates/daw-engine/src/graph.rs:1624–1625` (`ratio = buffer.sample_rate / engine rate`)

**Confidence:** Verified (no upper/lower bound).

**Reachable path:** Import a WAV/FLAC whose header declares e.g. 4,000,000,000 Hz (or 1 Hz). `decode_audio_file` returns `Ok` with that rate. Import computes `duration_secs = frames/rate`, so a corrupt high rate yields a 1-tick clip; playback uses `ratio ≈ 83,333`, so after the first source sample `idx0 >= buf_frames` and every output sample is skipped → silence (the first sample may click). At rate 1, each source sample is stretched over a second. No error, no warning.

**Impact:** A corrupt/hostile header produces a silent, nearly zero-length clip that looks like a media bug; not a crash or OOM (the existing frame cap still holds), so it is polish/robustness.

**Fix direction:** Reject rates outside a sane range (e.g. 1 kHz..768 kHz) with `UnsupportedSampleRate`, and validate the decoded spec rate against the codec-params rate; show the decode error in the import status.

---

#### A5-10 — P3 — Recording alignment is anchored to a wall-clock heuristic; the default take sits late by the engine’s block + PDC

**Where**
- `crates/daw-ui/src/recording.rs:190–198` (`tick_at_ns` → `heard_tick`)
- `crates/daw-ui/src/recording.rs:920–934` (`heard_tick` subtracts `block_frames` and `output_latency_frames`)
- `crates/daw-ui/src/recording.rs:364/374` (`start_tick = transport.playhead_tick`, the *rendered* playhead)
- `crates/daw-ui/src/recording.rs:588–604` (`capture_audio_input`: input is discarded through the count-in; the first recording drain uses `elapsed = heard_now − start_tick` and keeps the last `elapsed` samples)
- `crates/daw-ui/src/recording.rs:861–873` (`apply_record_offset`, manual)

**Confidence:** Likely (static derivation; needs a loopback measurement — Unknown).

**Reachable path:** Start a take with the count-in and play on the beat. During CountIn every frame calls `input.discard()`; the phase flips to Recording only when telemetry reports `playing`, one or more UI frames after the engine boundary. The first recording drain then compares `now_tick` (heard = playhead − block − PDC) with `start_tick` (playhead). Because `now_tick < start_tick`, `elapsed = 0` and `keep = 0`: the pre-start tail of the captured buffer is kept as take sample 0 and anchored at `start_tick`, and the take head is late by roughly the output block + PDC; the transition adds a variable one-UI-frame component (up to ~16.7 ms at 60 fps) that the constant `offset_ms` cannot remove.

**Numeric example:** 48 kHz engine, 512-frame block (10.7 ms) and a 1,024-frame PDC plug-in (21.3 ms): L ≈ 32 ms; a 60 fps transition adds 0–16.7 ms. The UI offset defaults to 0 ms and is described as interface round-trip calibration, so an uncalibrated user’s recordings are ~30–50 ms late by default. (If the input device also has ADC latency, the manual value must cover it too.)

**Impact:** Takes sound late against the grid/click until the user discovers and calibrates the offset; the count-in transition adds jitter that no constant can null. Not a data-loss bug; a recording-quality/polish issue worth a loopback test.

**Fix direction:** Anchor input frames with an absolute captured-frame counter (`AtomicU64` incremented in `AudioCapture::push`) and the telemetry’s playback-start sample/time, rather than the UI frame and the *heard* tick; subtract the engine’s known `output_latency_frames` automatically and leave `offset_ms` only for ADC/DAC round-trip. Add an automated loopback test (metronome through a cable) or a synthetic timestamp test.

---

#### A5-11 — P3 — Waveform peaks cancel anti-phase stereo and cannot represent two channels

**Where**
- `crates/daw-engine/src/audio_file.rs:250–257` (`mono = 0.5 * (left[i] + right[i])`)
- Used for every decoded clip (`audio_file.rs:216`) and for takes (`audio_input.rs:357`)

**Confidence:** Verified.

**Reachable path:** Import/record a stereo file with L = −R (out-of-phase guitar/synth, some stereo wideners, or a mis-wired cable). The mono sum is zero, so every peak bin is `(0,0)`; the timeline draws a flat line although the clip is loud. Import/normalization/playback are unaffected; only the drawing (and any peak-based hit detection) is wrong.

**Impact:** A loud clip looks empty; users may delete or re-import it. Cosmetic but on a very visible surface.

**Fix direction:** Store per-channel peaks (`Vec<[(f32,f32);2]>`) or at least use `max(|L|,|R|)` with the dominant sign for the mono view; add a test with L=-R.

---

#### A5-12 — P3 — Export validates/loads CLAP plugins on tracks outside the rendered range

**Where**
- `crates/daw-engine/src/export.rs:310–318` (audio schedule is range-filtered to `end_tick`)
- `crates/daw-engine/src/export.rs:328–375` (plugin loop over every non-muted, non-frozen, solo-audible track; no clip/range test; `load_from_path` error → `ExportError::Clap` at 355–364)

**Confidence:** Verified.

**Reachable path:** A project has an uninstalled/malformed CLAP insert on a track whose only clips are at bar 40. Export a 1-bar loop at bar 1. `build_export_schedule` correctly omits the out-of-range audio, but the plugin loop still tries to load the track’s plugins and aborts the export with a CLAP error, even though that track contributes nothing to the selected range. (Muted tracks are skipped; the range is not considered.)

**Impact:** An unrelated plugin can block a short range export with a confusing error; the user must bypass/mute/remove the track or change the range. Low severity but a real UX/logic mismatch with the range-filtered media policy.

**Fix direction:** Compute the range’s active track set from clips/notes (or at least skip tracks with no clip overlapping `[start_tick,end_tick)`), and defer/handle plugin errors for tracks that would be silent; alternatively make the error explicitly name that the plugin is outside the range.

---

#### A5-13 — P3 — MIDI pitch bend survives All Notes Off; recorded MIDI drops CC and pitch bend

**Where**
- `crates/daw-engine/src/synth.rs:347–355` (`set_live_bend`)
- `crates/daw-engine/src/synth.rs:358–368` (`all_notes_off` clears damper/sustain but not `bend_ratio`)
- `crates/daw-engine/src/graph.rs:1190–1198` (pitch bend is applied to the synth and forwarded to CLAP; `AllNotesOff` at 1199–1212 does not reset it)
- `crates/daw-ui/src/recording.rs:774–801` (recorder handles NoteOn/NoteOff/AllNotesOff; `ControlChange`/`PitchBend` are explicitly ignored)

**Confidence:** Verified (code paths); impact is MIDI polish.

**Reachable path:** Hold a pitch-bend wheel off-centre and press Escape (“Release All Notes”), or unplug the controller while bent. `all_notes_off` releases voices but leaves `bend_ratio` where it was, so every subsequent live note on that track is detuned until another bend message arrives (the CLAP instrument is likewise left at the last bend). Separately, recording a performance with the mod wheel/pitch bend captures only the notes (`recording.rs:780`), so playback of the take is static.

**Impact:** Stuck bend after panic/unplug; recorded MIDI does not reproduce expression. The project model has no CC/pitch-bend lane, so the second half is a feature gap rather than a regression; the stuck bend is a real bug.

**Fix direction:** Set `bend_ratio = 1.0` in `all_notes_off` and queue a centre pitch-bend event to active CLAP instruments; for recording, at least capture bend/CC into a per-clip lane (model change) or document that only notes are recorded.

---

### Leads not yet traced (hypotheses, not findings)

1. **`StereoDelay` denormals while enabled.** The delay line has no explicit flush; with feedback 0.35 and silent input, buffer values can remain subnormal for tens of seconds before underflow, costing CPU on x86 without FTZ/DAZ. Worth a `perf` measurement with a silent delayed tail. (`fx.rs:272–348`.)
2. **Unbounded CLAP parameter lane ranges from a hand-edited project.** `Project::sanitized` enforces only finite/ordered `min`/`max` (`model.rs:1123–1141`); `ParamAutomation::value_at` denormalises against them (`command.rs:90–97`), so a JSON `max: 1e308` sends huge values to a plugin. Plugins should clamp, but the host could bound lane ranges to the introspected spec.
3. **Nested return sends are silently ignored.** `send_targets` are built only for `!returns_pass` (`graph.rs:720–732`); if the model permits `set_send_level(return, return, x)`, the send has no effect. Check the model guard; if it permits it, this is a P3.
4. **Freeze/bounce tail extends the arrangement.** `render_track` uses `ExportConfig::default()` (tail 1.5 s) and derives the new clip length from the rendered duration (`track_render.rs:115–122, 193–197, 279–283`), so freezing a track adds ~1.5 s to the song end and the next FullSong export. Outside my lane but fed by export defaults.
5. **`MediaLoader` worker panic leaves `jobs` stuck.** If `decode_audio_file` or `AudioStretch::exact` panicked on a pathological file, the reply is never sent, `jobs > 0` forever, and `is_loading()` stays true (`media.rs:45–57, 76–95`). I found no reachable panic in `audio_file`/`audio_edit` under the caps, but a panic guard/`catch_unwind` would make this robust.
6. **Truncated/corrupt files decode partially instead of failing.** `Err(SymphoniaError::IoError(_)) => break` and `DecodeError => continue` (`audio_file.rs:110–138`) return the frames decoded so far; a truncated recording is accepted as a shorter clip with no warning. Consider surfacing “decoded N of M frames”.
7. **32-bit `usize` casts in `TempoClipRender`.** `end.saturating_sub(output_offset) as usize` (`tempo_clip.rs:59`) truncates on 32-bit targets; the overflow guard later catches the total, but the span vector could be wrong before that. Not a target platform.
8. **Two app instances recording the same track/second share a take filename.** Same root as A5-2; `O_EXCL`/tempfile naming fixes it.
9. **Blocking file dialogs during a take.** The input ring holds 4 s (`audio_input.rs:16`); a native picker or a long UI stall > 4 s drops frames (counted and reported at finish). A lead for a guard “stop/finish the take before opening a modal picker”.
10. **`RangeTooLarge` excludes PDC.** The 4 GiB guard covers song+tail but not the extra `output_latency` frames written by the tail pass (`export.rs:303–306, 391`); at the limit the final data length could overflow by up to 131,072 frames. Purely theoretical (6+ hour exports).

### Unknowns needing a device, ear, or manual DAW run

- Loopback measurement of take head alignment (A5-10): record the metronome through a cable at 48 kHz/96 kHz, with and without a latency-reporting plugin, and measure the offset with `offset_ms = 0`; quantify the count-in transition jitter at 60 fps and under a UI hitch.
- Audibility of 96k→48k aliasing (A5-5): import a 30 kHz/20 kHz test tone at 96 kHz into a 48 kHz project; confirm the 18 kHz fold; check monitoring as well as playback.
- Device-error behaviour (A5-3): unplug the interface mid-take on ALSA/WASAPI; confirm whether CPAL keeps the callback alive and what the take length/status becomes.
- Long-take memory/time (A5-4): 30–60 min take at 48 kHz, measure RSS before/after Stop and the UI freeze duration.
- Hung-plugin trap (A5-6): simulate a CLAP plugin that sleeps in `process`; confirm the close guard/export dialog behavior and the manual cancel path.
- Master reverb level at high `size`/`mix` with sustained low-frequency input (fx.rs:513–541): check whether the soft clip is driven hard enough to be audible as distortion; no blow-up is possible, but the gain could be excessive.
- Denormal CPU creep on the master delay (lead 1): measure DSP load on a silent tail with a debug build/FTZ off.
- Whether a frozen track's reverb send still sounds correct after `export_tracks_to_wav` excludes sends (design expectation; listen to a freeze vs the live track).

### Top 3 risks in this lane

1. **Take loss around project lifecycle/undo (A5-1).** A recording is not part of the dirty check or the save/close guard; New/Open/Demo/drag-drop/close and Ctrl+Z can drop an entire performance with no prompt.
2. **Take durability and long-take memory (A5-2, A5-4).** Takes are written straight to the final WAV and the whole performance lives in RAM (1.38 GB/h) and is copied again on Stop; disk-full or a long take can lose the recording or freeze/crash the UI.
3. **Non-band-limited sample-rate conversion (A5-5).** 96 kHz media/monitoring in a 48 kHz engine folds high frequencies into the audible band (30 kHz → 18 kHz), an audible quality defect in a common configuration.

Runner-up: the missing export watchdog/close trap (A5-6), which can make a hung third-party plugin wedge the app.

### Subsystem verdict

**DSP kernels (synth/filter/delay/reverb/metronome) are RT-safe and well-defended against NaN/denormals; export length, tail, stem gain/pan and atomic destination handling are correct and in places rigorously tested. The weak area is the recording take lifecycle (project guards, atomic write, RAM growth) plus a real sample-rate-conversion quality gap; export robustness lacks a watchdog and progress truth.**

## Agent A6 — Built-in plugins & standalone CLAP

- **Agent:** A6 (independent audit)
- **Lane:** `crates/daw-plugins/*`, `crates/overdaw-clap/*`
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`polish/m3-ui-followups`), working tree has only untracked audit files
- **Date:** 2026-12-08
- **Mode:** read-only; nothing built or run against the repo. Numeric checks were done with throwaway `python3 -c` arithmetic only.

### Files read (lane, complete read from line 1)

| File | Lines |
| --- | --- |
| `crates/daw-plugins/src/lib.rs` | 396 |
| `crates/daw-plugins/src/framework.rs` | 600 |
| `crates/daw-plugins/src/dsp.rs` | 164 |
| `crates/daw-plugins/src/drums.rs` | 357 |
| `crates/daw-plugins/src/keys.rs` | 234 |
| `crates/daw-plugins/src/chorus.rs` | 107 |
| `crates/daw-plugins/src/compressor.rs` | 112 |
| `crates/daw-plugins/src/delay.rs` | 118 |
| `crates/daw-plugins/src/reverb.rs` | 172 |
| `crates/daw-plugins/Cargo.toml` | 13 |
| `crates/overdaw-clap/src/lib.rs` | 6 |
| `crates/overdaw-clap/Cargo.toml` | 14 |

Cross-lane reads needed for reachability (not primary scope): `crates/daw-engine/src/clap_host.rs` (process/state/param/tail plumbing, lines 240–360, 430–690, 1000–1100, 1260–1310, 1425–1600, 1950–2170, 2960–3028), `crates/daw-engine/src/export.rs` (40–120, 210–440), `crates/daw-engine/src/graph.rs` (1425–1475, 1530–1580), `crates/daw-ui/src/clap_sync.rs` (30–300), plus greps of `audio_file.rs`, `synth.rs`, root `Cargo.toml`, `.github/workflows/ci.yml`, `scripts/build-overdaw-clap.{sh,ps1}`, and the vendored `clack-plugin-0.2.0` entry macro.

---

### 1. Coverage (checklist 3 and 6)

#### Param specs: ids unique, defaults in range — **clean by inspection, test is weak**
All six `PluginInfo` tables were checked param by param: ids are contiguous `0..N-1` per plugin (Drums 0–7, FmKeys 0–9, Chorus 0–5, Compressor 0–6, Delay 0–4 with `MIX_ID=4`, Reverb 0–4 with `MIX_ID=4`); every default lies inside `min..=max`; the only stepped param is FmKeys Ratio (1..8, default 1). The unit test (`lib.rs:173-207`) only checks **four of the six** plugins and uses `param_ids.dedup()` **without sorting**, so it cannot detect a non-adjacent duplicate id. No live defect, but see P3-6.

#### `render` must not allocate — **clean**
Every kernel allocates only in `Kernel::new` (activation): Chorus/Delay `Box<[f32]>` lines/delay buffers (`chorus.rs:59-71`, `delay.rs:58-72`), Reverb comb/allpass/predelay (`reverb.rs:87-118`), Drums/FmKeys fixed arrays. `render` uses no `Vec`, `format!`, locks or IO. Tests wrap Drums (`lib.rs:220-234`), FmKeys (`lib.rs:262-268`), Chorus wet (`lib.rs:299`), Reverb/Delay (`lib.rs:312-330`) in `assert_no_alloc`; the engine also wraps a Drums→Compressor block (`clap_host.rs:2989-2998`). The shared `BuiltinProcessor::process` path is allocation-free (atomic loads, `port_pair`, slice ops, `Default::default()` for empty slices).

#### NaN/Inf in → out — **not clean; inconsistent guards**
Delay and Reverb explicitly map non-finite dry input to 0 (`delay.rs:106-107`, `reverb.rs:141-142`) and clamp their state. Chorus has no guard: a non-finite sample is written into `buffer_l/r` (`chorus.rs:97-98`) and, with Feedback > 0, is read back forever. Compressor passes NaN through to its output (its detector's `max` ignores NaN, but `*l *= wet` does not). In-app reachability is low because the engine sanitizes decoded audio (`audio_file.rs:174-190`) and every plugin output (`clap_host.rs:1552-1564`), and the master `soft_clip` maps NaN to 0 (`graph.rs:1556-1567`); the standalone `.clap` in another host can see arbitrary input. See P3-3. No test feeds a NaN.

#### Denormal tails — **reverb clean, others not**
Reverb flushes its comb `store` and allpass `delayed` below `1e-20` (`reverb.rs:41-44,60`), so silent tails reach exact zero. Delay's feedback buffer and its tone SVF, Chorus's feedback line, and FmKeys' `tine` do not flush; the workspace sets no FTZ/DAZ (`grep` for `ftz|setcsr|flush_to_zero` finds only the engine's f64 master-FX helper). See P3-3 for the numeric subnormal windows. `Drums` is safe because voices deactivate once envelopes are below `1e-4` (`drums.rs:301-303`).

#### Zipper noise from unsmoothed params — **partly clean, three gaps**
Smoothed: FmKeys bend/level (`keys.rs:79-80,129-130`), Chorus delay/depth/mix (`chorus.rs:67-69`), Compressor makeup/mix (`compressor.rs:68-69`), Delay time/mix (`delay.rs:66-67`), Reverb mix/width (`reverb.rs:115-116`). Not smoothed: **Drums Level and Drive** (`drums.rs:342-343`, applied per sample at 353-354), **Chorus Spread** (phase offset, `chorus.rs:85` — a jump moves the right wet delay by up to 8 ms), **Reverb Pre-delay** (integer read-position jump, `reverb.rs:137,144`), and FmKeys Brightness (timbre step, not a click). The engine queues all UI/automation param events at time 0 of the next block (`clap_host.rs:1288`), so these step at block rate. See P3-2.

#### Stereo image — **one definite bug**
Delay ping-pong: see P2-1. Otherwise: Chorus uses an equal-power dry/wet crossfade and opposite LFO phases for width (`chorus.rs:93-104`); Reverb width blends toward mid (`reverb.rs:161-165`); Drums pan is a two-sided constant-gain law (`drums.rs:89-99,350-351`); FmKeys pans by key (`keys.rs:226-228`). All finite and bounded at default params. The only stereo arithmetic error found is the Delay term.

#### GM drum map completeness — **incomplete**
`Piece::for_key` (`drums.rs:64-83`) covers 35–53 and 56–59 with a subset of GM pieces; keys 54, 58, 60–81 (bongos, congas, timbales, agogo, woodblocks, cuica, maracas, etc.) and 82–87 (shaker, jingle bell, bell tree, castanets, triangles) return `None`, and `note_on` silently does nothing. The unit test named `every_drum_on_the_gm_map_sounds…` (`lib.rs:210-237`) iterates only 20 keys and even omits the implemented 52 (China), 53 (ride bell) and 55 (splash). See P2-3.

#### Latency/tail reporting — **latency correct, tail missing**
None of the kernels has lookahead or oversampling, so zero latency and no `PluginLatency` registration is correct; the host's PDC tests use external latency plugins, not these. **No `PluginTail` is registered** (`framework.rs:233-241`), and the host stores the extension but never reads it (`clap_host.rs:457,505`; `HostTailImpl::changed` sets a field nobody checks, 638–645). Full-song export uses a fixed `tail_secs` (default 1.5 s, clamped 0–10 s) (`export.rs:95-104,286-291,391`). See P2-2.

#### State/preset round-trip — **symmetric for valid finite state; loader not atomic**
`save` writes magic + count + `(id, value)` (`framework.rs:376-384`); `load` checks magic, caps count at 1024, skips unknown ids, clamps every value and requests a host param rescan (`framework.rs:386-409`). `preset_state`/`fully_wet_state` write the same layout and clamp overrides (`lib.rs:40-74`), and the engine's `builtin_return_effect` uses it (`clap_host.rs:274-294`). Entry points are all clamped: param events (`framework.rs:94-100,266-284`), state load, preset creation, text parsing. The loader applies each entry as it reads and can fail halfway; a zero-count blob is accepted; no plugin identity is stored. See P3-4. The engine test round-trips a Drums state at defaults only (`clap_host.rs:3004-3014`).

#### Sample-rate change — **clean by construction**
Every time constant is in seconds/ms and converted with the activation `sample_rate` (Chorus/Delay ms→samples, Reverb comb/allpass lengths scaled by `sr/44100`, predelay sized from 0.1 s, envelopes/decays in seconds, SVF cutoffs in Hz clamped to `0.49*sr`). `BuiltinProcessor::activate` builds a fresh kernel for each activation (`framework.rs:415-428`), so a device/rate change resets buffers at the new rate. No kernel assumes 48 kHz internally. Tests only instantiate at 48 kHz (test gap, P3-6).

#### DSP correctness beyond the checklists
- Reverb is a faithful Freeverb: tunings 1116/1188/…/1617 and 556/441/341/225, stereo spread 23, input gain 0.015, wet scale 3.0, `feedback = size*0.28+0.7`, `damp = damping*0.4` (`reverb.rs:24-29,134-135`). Stable for size ≤ 1.
- Compressor knee is continuous at `±knee/2`, ratio clamped ≥ 1, attack/release one-pole, stereo-linked max detector (`compressor.rs:35-45,79-97`). The `wet = 1-mix+mix*gain` blend is a gain blend rather than a true parallel dry+wet sum — a design choice, not a bug.
- SVF is a stable TPT topology; Drums/FmKeys envelopes and voice logic are finite and bounded (`tanh` output). No reachable panic (all indexing is modulo buffer length; parameter slices are framework-controlled).
- The drum map uses one voice per piece (`drums.rs:223`), so two simultaneous hits of the same GM key cut each other — normal drum-machine behaviour.
- `overdaw-clap` correctly re-exports the in-process entry through `clack_export_entry!` (`overdaw-clap/src/lib.rs:6`); the macro exists in `clack-plugin 0.2` and the crate is compiled by clippy/tests in CI.

---

### 2. Findings

No **P0** or **P1** findings: every kernel allocates only in `new`, the audio path has no locks, no reachable panics (all indexing is modulo buffer length; parameter slices are framework-sized), and the plugins never touch project files. The highest-severity issues are three P2 defects below.

#### P2-1 — Delay ping-pong omits the left channel from the right delay line
**Where:** `crates/daw-plugins/src/delay.rs:108-111`
**Confidence:** Verified (arithmetic read end to end; numeric example below)
**Reachable path:** Any track using the built-in `org.overdaw.delay` as an insert or return → `BuiltinProcessor::process` → `Delay::render` (`delay.rs:83-117`). The Ping-pong parameter is exposed, defaults to 0.5 and goes to 1.0 (`delay.rs:19`). A centered mono source or any left-panned material is the common case.
**Behaviour:** the stereo feed is
```rust
let input_l = dry_l * (1.0 - cross * 0.5) + dry_r * cross * 0.5;
let input_r = dry_r * (1.0 - cross * 0.5);              // missing + dry_l * cross * 0.5
```
The left line receives the crossfed mono sum; the right line only its own channel. For a centered mono impulse (L=R=1):
| Ping-pong | left line write | right line write | right vs left |
| --- | --- | --- | --- |
| 0.0 | 1.000 | 1.000 | 0.0 dB |
| 0.5 (default) | 1.000 | 0.750 | −2.5 dB |
| 1.0 | 1.000 | 0.500 | −6.0 dB |

A hard-left source at cross=1.0 writes 0.5 into the left line and **0** into the right line, so the first repeat is entirely left; the ping-pong then alternates with that offset instead of starting balanced.
**Impact:** A stock stereo effect is audibly lopsided on the first echo (up to 6 dB) and shifts the stereo image left for centered/left-panned material. No crash or state corruption, but it is a wrong stereo render of a normal control setting.
**Fix direction:** `let input_r = dry_r * (1.0 - cross * 0.5) + dry_l * cross * 0.5;`. Add a regression test that feeds a centered impulse, renders past one delay time, and asserts the L/R echo peaks match within 0.1 dB at cross = 0, 0.5 and 1.0; add a hard-left case.

#### P2-2 — Built-in Reverb/Delay report no CLAP tail; export truncates the tail
**Where:** `crates/daw-plugins/src/framework.rs:233-241` (only audio ports, params, state and, for instruments, note ports are registered — no `PluginTail`); `crates/daw-engine/src/clap_host.rs:457,505` (extension stored, never used), `638-645` (`HostTailImpl::changed` writes a dead flag); `crates/daw-engine/src/export.rs:95-104` (default `tail_secs: 1.5`), `286-291` (clamped 0–10 s), `391` (tail section).
**Confidence:** Verified for the missing extension, the dead host plumbing and the length arithmetic; **Likely** for the audible cut (needs one listen/export to confirm loudness).
**Reachable path:** New project → add a return track (it gets the built-in Reverb or Delay at 100 % wet via `builtin_return_effect`/`fully_wet_state`, `main.rs:755-773`, `clap_host.rs:274-294`) or insert the built-in Delay → File → Export → full-song WAV with the default config. `render_to_wav` renders `end_sample` frames then exactly `tail_frames + output_latency` more with transport stopped (`export.rs:389-416`); the graph keeps processing the return/reverb during that section. The plugin has no way to contribute a tail length, and the host ignores the extension if a third-party plugin does report one.
**Numeric:** Reverb feedback is `size*0.28+0.7`; the longest comb is 1617 samples at 44.1 kHz (36.7 ms). RT60 = `ln(0.001)/ln(fb) * comb_seconds`:
- Size 0.7 (default): fb 0.896, RT60 **2.31 s**; at the 1.5 s default cut the tail is ≈ **−39 dB**.
- Size 0.9: fb 0.952, RT60 **5.15 s**; cut at ≈ **−17.5 dB**.
- Size 1.0: fb 0.980, RT60 **12.54 s**; cut at ≈ **−7.2 dB** — an audible chop. Even the maximum 10 s export tail cuts this at ≈ −48 dB.

Delay: at Time 375 ms / Feedback 0.35 echoes continue past 1.5 s; at Time 2 s, a note ending at the song end has its first echo at +2 s, entirely outside the default 1.5 s tail. At Feedback 0.95 the tail needs ~50 s to reach −60 dB.
**Impact:** Exported WAVs end with a hard cut of the reverb/delay tail, worst on long reverbs — the default return-track use case. In the standalone `.clap`, hosts that use the CLAP tail extension to size offline renders get 0 and may cut even earlier. The dead `HostTail` plumbing means this cannot be fixed only in the plugins.
**Fix direction:** Implement `PluginTail` for `Reverb` and `Delay` (reverb: `ceil(ln(0.001)/ln(fb) * comb_len/sr)` seconds, capped and converted to samples; delay: `time * ln(0.001)/ln(feedback)` for feedback > 0, plus one delay time; both with a sane cap). Consume it in `render_to_wav` as `max(config.tail_secs, max reported tail)` and wire the existing `HostTail` handler. Add an export test: a 100 % wet reverb at Size 0.9, one note, assert non-zero output ~2.5 s after the note and a decay to silence before the file ends.

#### P2-3 — GM drum map silently drops keys 54, 58, 60–87
**Where:** `crates/daw-plugins/src/drums.rs:64-83` (`_ => return None`), `333-337` (`note_on` ignores unmapped keys); test coverage `crates/daw-plugins/src/lib.rs:210-237`.
**Confidence:** Verified.
**Reachable path:** Assign `OverDAW Drums` to a track; import/create notes at GM percussion keys. `handle_event` passes any key 0–127 (`framework.rs:536-547`); `Drums::note_on` calls `Piece::for_key`, gets `None`, and returns. Keys 54 (tambourine), 58 (vibraslap), 60/61 (bongos), 62–65 (congas/timbales), 66–69 (agogo/cabasa), 70–81 (woodblocks/cuica/maracas) and 82–87 (shaker/jingle bell/bell tree/castanets/triangles) produce silence with no log or UI indication. `PIECES` has only 12 entries (`drums.rs:47-60`).
**Impact:** A GM MIDI drum part loses those percussion lines; the piano roll shows notes that never sound, which reads as a broken plugin. The test named "every drum on the GM map sounds and decays" actually iterates 20 keys, so CI certifies a map it does not cover; the implemented keys 52, 53 and 55 are not tested at all.
**Fix direction:** Map the missing GM keys (adding pieces or reusing toms/rim/hats is fine), or explicitly document and expose a supported-key list and make the test iterate `35..=87`, asserting each key either sounds or is on the documented unsupported list. Add 52/53/55 to the existing level/decay loop.

#### P3-1 — FmKeys voice stealing hard-cuts the oldest held voice
**Where:** `crates/daw-plugins/src/keys.rs:95-109` (steal oldest held), `141-158` (`env: if retrigger { previous.env } else { 0.0 }`, phases reset), `192-231`.
**Confidence:** Verified static (click audibility is the usual synth-steal result).
**Reachable path:** Play nine simultaneous notes (the synth has 8 voices, `keys.rs:34`). The ninth `note_on` finds no idle voice and no released voice, takes `min_by_key(age)`, and resets that voice's envelope to 0 and its phases to 0/0.25. The stolen note's current sample (up to ~0.19 at the default Level) is followed by silence/the new note's phase, i.e. a step. The test at `lib.rs:262-268` plays 9 notes but only checks the peak.
**Impact:** Audible click/pop when the 9th note steals a held chord tone; because the oldest note is stolen, a sustained bass note can vanish mid-phrase.
**Fix direction:** Add a short `Steal`/fade stage (2–5 ms gain ramp to 0) before reusing a held voice, or steal a released voice with a fade; add a test measuring the maximum sample-to-sample delta around a 9th note and asserting it stays below a click threshold.

#### P3-2 — Parameter smoothing gaps (zipper/click on Level, Width, Pre-delay)
**Where:** `crates/daw-plugins/src/drums.rs:342-343,353-354` (Level/Drive), `crates/daw-plugins/src/chorus.rs:84-96` (Spread → right delay jump up to Depth = 8 ms), `crates/daw-plugins/src/reverb.rs:137,144` (Pre-delay read index jump up to 100 ms).
**Confidence:** Verified mechanism; **Likely** audible (needs a listen).
**Reachable path:** Drag the Level knob on Drums during a crash/open-hat tail, the Width knob on Chorus, or the Pre-delay knob on Reverb; or automate them. The engine queues UI/automation parameter events at time 0 of the next block (`clap_host.rs:1271-1290`), so values step at block boundaries (≈93 Hz at 512 frames/48 kHz). `Drums::render` recomputes `drive`/`level` per render call and applies them per sample with no `Smoothed`; the Chorus Spread term is recomputed per sample and instantly changes `delay_r`; Reverb's pre-delay changes the integer read index instantly. Compare the smoothed Mix/Width/Time/Delay/Depth/Makeup params above.
**Impact:** Drums Level/Drive produce a stepped gain (audible zipper on sustained cymbals, a click on a double-click reset from −24 to 0 dB); Chorus Width clicks on the right channel (up to 8 ms delay jump); Reverb Pre-delay clicks when moved over a sustained source. This is exactly the checklist's zipper case and the three controls are normal UI knobs.
**Fix direction:** Wrap Drums Level (and the Drive-derived gain) in `Smoothed` (≈20 ms); smooth the Chorus LFO phase offset and Reverb pre-delay in samples (and interpolate the pre-delay read, or crossfade two taps while ramping); add an automation-ramp test on a sustained tone asserting no sample-to-sample step above a threshold.

#### P3-3 — Non-finite and denormal hygiene is inconsistent
**Where:** guards: `delay.rs:106-107`, `reverb.rs:141-142`; missing guards: `chorus.rs:88-104` (buffer write at 97-98), `compressor.rs:82-96`. Denormals: `reverb.rs:39-44,60` flush; `delay.rs:95-105`, `chorus.rs:95-99`, `keys.rs:217` do not.
**Confidence:** Verified static; in-app reachability low (engine sanitizes decoded audio `audio_file.rs:174-190` and all plugin outputs `clap_host.rs:1552-1564`; master `soft_clip` maps NaN to 0 `graph.rs:1556-1567`). Reachable in another host via the standalone bundle, or after any future engine path that stops sanitizing.
**Impact:** One non-finite sample into Chorus with Feedback > 0 is stored in the delay line and read back permanently; the track then renders NaN/silence until the plugin is reset/removed (the master soft clip hides the NaN as 0, so the user hears the track disappear while other tracks continue). Compressor only passes NaN while its input is NaN (no state poison). Denormals: at Feedback 0.95 / Time 375 ms, after the −60 dB point the delay buffer spends ≈118 s decaying through 1e-38…1e-45 (`ln(1e-7)/ln(0.95)` echoes ≈ 314 × 0.375 s); FmKeys' `tine` is subnormal for ≈1.6 s per held voice after ~8.9 s (`ln(1e-7)/ln(0.9997944)` ≈ 78k samples); Chorus's line for ≈0.5 s. Reverb is the only kernel that flushes, and the workspace does not enable FTZ/DAZ.
**Fix direction:** Mirror Delay/Reverb's `is_finite` handling in Chorus (input and buffer write) and Compressor's output; add `if value.abs() < 1e-20 { 0.0 }` to the Chorus/Delay feedback stores and the FmKeys tine (or enable FTZ on the audio thread once, centrally). Add a test that feeds one NaN/Inf sample then silence and asserts finite output and a decay to exact zero.

#### P3-4 — State loader applies entries incrementally and accepts empty states
**Where:** `crates/daw-plugins/src/framework.rs:386-409` (read and apply in the same loop; `count.min(1024)` at 394; apply at 400-403).
**Confidence:** Verified.
**Reachable path:** Load a project whose built-in plugin state blob is truncated/corrupt (or a preset via the host). `PluginState::load` reads the magic, then each `(id, value)`; if `read_exact` fails on entry *k*, entries 0..k−1 have already been written into `SharedParams`, so the host reports "Could not load …" while the plugin is left partly changed. A blob with valid magic and count 0 returns `Ok` and does nothing. The format has no plugin id/version, so all built-ins with ids 0..N can accept each other's blobs (values clamped, semantics wrong).
**Impact:** After a failed preset/project state load the instrument/effect can sound wrong until the project is reopened or the plugin recreated; the error dialog says the load failed, so this is surprising. No project-file corruption (the loader never writes the project).
**Fix direction:** Parse all entries into a fixed `[(u32, f64); MAX]` first, validate magic/count/plugin identity, then apply in a second pass; reject `count == 0` and `count > params.len()` for this plugin; add tests for truncated, wrong-magic, zero-count, duplicate-id and out-of-range blobs.

#### P3-5 — Framework note handling: NoteChoke ignores the key; Drums params lag one event span
**Where:** `crates/daw-plugins/src/framework.rs:549` (`NoteChoke(_) => kernel.choke()`); `framework.rs:470-489` + `drums.rs:149-224,339-343`.
**Confidence:** Verified static.
**Reachable path:** (a) In any CLAP host using the standalone bundle, a `NoteChoke` for one key (e.g., hi-hat choke) calls `kernel.choke()` and silences **every** voice, including kick/bass. The OverDAW host happens to send `Pckn::match_all()` (`clap_host.rs:1397-1408`), so it is correct there. (b) In OverDAW, a note at the same sample as a parameter event (both at time 0, including the first note after loading a project with a non-default state) reaches `Drums::trigger` before any `render` copies the framework `params` into `self.params`; the trigger uses the kernel's stale copy (defaults on the first block). `Drums` is the only kernel that caches params (`drums.rs:340`).
**Impact:** (a) Over-choking only in other hosts. (b) The first kick of a loaded project can use default Kick Tune/Decay instead of the saved values, and drum notes exactly on an automation step use the previous step's values (one event span late, inaudible otherwise). Small, real, hard to notice.
**Fix direction:** (a) Match the choke key and add `Kernel::choke_key(u8)` (fall back to `choke()` for `Match::All`). (b) Add a `Kernel::set_params(&[f32])` hook called after applying param events and before `handle_event`; have Drums copy there (or pass the param slice into `note_on`).

#### P3-6 — Test gaps and preset/factory drift
**Where:** `crates/daw-plugins/src/lib.rs:184-207` (only Drums/FmKeys/Chorus/Compressor checked; `param_ids.dedup()` without `sort()` at 195-197), `210-237` (GM key list of 20, missing implemented 52/53/55), `334-348` (impulse test only at 48 kHz), `281-305` (Chorus no-alloc only wraps the wet path), `351-371` (state test decodes bytes but never exercises `load`), `40-48` vs `88-99` (plugin list duplicated between `preset_state` and the factory), `294-304` (shared state layout duplicated in `preset_state` and `save`).
**Confidence:** Verified.
**Impact:** Regressions CI would miss: non-adjacent duplicate param ids; a 17th parameter (would panic on the audio thread — `SharedParams` is `[AtomicU64; 16]`, `BuiltinProcessor::params` is `[f32; 16]`); state clamp/truncation; kernel construction at 44.1/96 kHz; the mono `process` branch (`framework.rs:451-495`); NaN input; and three implemented drum keys. Adding a seventh plugin to one list but not the other silently changes `fully_wet_state`/factory behaviour. Today all six plugins fit (max 10 params), so this is latent, not live.
**Fix direction:** `param_ids.sort_unstable(); param_ids.dedup();` and iterate all six `INFO` tables; generate the `preset_state` list from `OverDawFactory` (or assert equality); add a direct `PluginInstance` test that renders stereo, mono (1-channel buffers) and NaN input; add state round-trips with non-default, out-of-range, truncated and zero-count blobs; add 44.1/96 kHz construction + impulse tests; extend the GM test to 35..=87.

#### P3-7 — Standalone bundle: macOS helper is a hard error; no load smoke test
**Where:** `scripts/build-overdaw-clap.sh:9-11` (`Darwin) echo "macOS needs a .clap bundle directory; this helper only handles Linux" >&2; exit 1`), `crates/overdaw-clap/src/lib.rs:6`, `crates/overdaw-clap/Cargo.toml:9-10`.
**Confidence:** Verified.
**Impact:** Mac users cannot produce a `.clap` bundle with the shipped helper (a raw `.dylib` renamed `.clap` is not the standard macOS bundle layout). CI compiles `overdaw-clap` (clippy `--workspace --all-targets` and `cargo test --workspace`), so the macro/symbol is compile-checked, but no test ever loads the built bundle in a host, so a missing `clap_entry` export or a bad bundle name would first show at runtime.
**Fix direction:** Add a macOS `OverDAW.clap/Contents/MacOS/OverDAW` layout to the script (and maybe `Info.plist`), or document the manual copy; add a CI smoke test that `dlopen`s the built `.so` and checks the `clap_entry` symbol (or at least `nm -D`), or a tiny `clack-host` load test against the built bundle.

---

### 3. Leads not yet traced (hypotheses, not findings)

1. **Aliasing in naive oscillators.** Drums hats/crash/cowbell use hard square partials (`drums.rs:262-275,282-293`) and FmKeys allows Ratio 8 × key 127 with 2-semitone bend (`keys.rs:177-185,219-223`), well past Nyquist with no band-limiting/oversampling. Likely audible as harshness on cymbals/extreme keys; sound-design, not a correctness failure. Would need a spectral measurement.
2. **Delay internal hard clamp ±4.0** (`delay.rs:110-111`) is a hard clip, not a soft one; only reachable with very loud feedback tails and then the master soft clip also acts. Could distort rather than gracefully limit.
3. **`Compressor::reduction_db`** (`compressor.rs:47-52`) is used only by the unit test; the UI has no gain-reduction meter for the built-in compressor (grep of `daw-ui`/`daw-engine` finds no caller). If a GR meter was intended, this is dead API; if not, it is test-only surface.
4. **Host tail plumbing is entirely dead** (`clap_host.rs:457,505,638-645`): `take_tail_changed`-like consumers do not exist. If the export/host lane implements tail consumption, built-ins still need P2-2's extension.
5. **Mono `process` path** (`framework.rs:451-495`) is unreachable in OverDAW (both ports are stereo) and untested; if a host gives a 1-channel port, the code copies the input into `scratch` and averages at the end. I traced the arithmetic and found no bug, but it has no test.
6. **`preset_state`/`STATE_MAGIC` duplication** (P3-6) is a drift hazard rather than a current defect.
7. **No FTZ/DAZ** anywhere in the workspace; the reverb's explicit flush suggests the project knows about denormals, but the cost of the Delay/FmKeys subnormal windows (P3-3) is unmeasured on the target CPU.

---

### 4. Unknowns needing a device, ear, or manual DAW run

- **Zipper/click severity** for Drums Level/Drive, Chorus Width and Reverb Pre-delay (P3-2) — requires dragging/automating each while a sustained crash/hat/tone plays and listening.
- **Audible tail truncation** (P2-2) — export a 100 % wet reverb at Size 0.9 and 1.0 with the default 1.5 s tail and inspect the waveform/file end; also try the maximum 10 s tail at Size 1.0.
- **GM MIDI import behaviour** — whether the DAW auto-assigns Drums to a channel-10 part; if it does, P2-3 is immediately user-visible. I found no GM/channel-10 remapping in `daw-core`/`daw-engine`, but did not run an import.
- **Other-host tail semantics** — whether Bitwig/Reaper/Bitwig-style offline renders cut the built-in reverb when `PluginTail` is absent (likely host-dependent).
- **FmKeys steal click** (P3-1) — needs a 9-note chord and a listen/scope; the test only checks peak.
- **CPU cost of the subnormal tails** (P3-3) — measure on the target machine with a long feedback delay; modern x86 may make this negligible.
- **True peak at maximum params** — Drums Level +6 dB yields up to ≈1.2 linear after `tanh`, Keys saturates at 1.0; check whether the intended headroom is acceptable when the user maxes Level.

---

### 5. Top 3 risks in this lane

1. **Delay ping-pong stereo arithmetic bug** — `crates/daw-plugins/src/delay.rs:108-109`: up to 6 dB lopsided first echo; trivially reachable with the default Ping-pong knob.
2. **No tail authority for the built-in reverb/delay** — `crates/daw-plugins/src/framework.rs:233-241` + `crates/daw-engine/src/export.rs:95-104`: exported files cut a 2.3–12.5 s reverb tail at 1.5 s (down to only −7 dB at max Size); the host's `PluginTail` plumbing is dead.
3. **Incomplete GM drum map with silent notes** — `crates/daw-plugins/src/drums.rs:64-83`: keys 54, 58, 60–87 silently do nothing while the unit test claims full GM coverage.

**Subsystem verdict:** The kernel set is small, allocation-free, numerically stable and well-structured; clamping and sample-rate handling are consistently correct. The defects that matter are one arithmetic stereo bug in Delay, the missing tail contract for the two time-based effects, and an incomplete GM map; the rest is genuine but lower-severity polish (voice stealing, three unsmoothed controls, state-loader atomicity, NaN/denormal parity, and test gaps).

## Agent A7 — UI arrangement, timeline & clip ops

- **Agent:** A7 (independent)
- **Lane:** `crates/daw-ui/src/timeline.rs`, `clip_edit.rs`, `clip_process.rs`, `capture.rs`, `media.rs`, `tempo_lane.rs`, `track_render.rs`
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`polish/m3-ui-followups`, HEAD 9dbdb8e). Working tree dirty only with untracked `.opencode/`, prior `DEEP_ANALYSIS-*.md`, and `audit/`.
- **Date:** 2026-12-08
- **Mode:** read-only; no repository writes, no cargo/rustc/git writes. The parent runs fmt/clippy/test separately.
- **Method:** every lane file read first line to last line (timeline.rs in 8 chunks, all 5650 lines). Supporting call paths read where needed (listed below). Findings formed before looking at any prior `DEEP_ANALYSIS-*.md`; those were not used.

### Files read

Fully read (lane, including Cargo manifest):

| File | Lines |
| --- | --- |
| `crates/daw-ui/src/timeline.rs` | 1–5650 |
| `crates/daw-ui/src/clip_edit.rs` | 1–251 |
| `crates/daw-ui/src/clip_process.rs` | 1–303 |
| `crates/daw-ui/src/capture.rs` | 1–120 |
| `crates/daw-ui/src/media.rs` | 1–310 |
| `crates/daw-ui/src/tempo_lane.rs` | 1–265 |
| `crates/daw-ui/src/track_render.rs` | 1–368 |
| `crates/daw-ui/Cargo.toml` | 1–25 |

Supporting files read (whole or relevant ranges) to trace call paths and model/engine contracts:

- `crates/daw-core/src/history.rs` (whole), `model.rs` (AudioClip/Clip/automation/track/clip CRUD, `retime_audio_for_tempo`, `join_clips`, `add_track`, `delete_track`), `time.rs` (`GridDivision`, snap, BPM bounds), `tempo.rs` (`normalize_tempo_points`, `TempoMap` conversions), `command.rs` (automation payload), `undo` labels via `describe_change`.
- `crates/daw-ui/src/clipboard.rs` (whole), `main.rs` (poll/undo/focus/shortcut/toolbar flow: 515–591, 698–868, 881–979, 1297–1392, 1370–1513, 1600–1660, 2000–2514, 2595–2798, 2812–2833), `recording.rs` (reserve path, arm, preview, finish), `project_files.rs` (replace_project, handle_dropped_files, guard), `plugin_worker.rs` (render paths, child watchdog), `track_inspector.rs` (param lane removal), `command_palette.rs` (palette actions), `theme.rs` (Button/Slider sizing, focus), `engine_commands.rs` (queue/coalescing), `keyboard_input.rs` (Escape/global shortcuts).
- `crates/daw-engine/src/audio_edit.rs` (`process_audio_window` bounds), `audio_file.rs` (`AudioBufferCache`, schedule/tempo fallback), `tempo_clip.rs` (`TempoClipRender::matches/render`), `export.rs` (`export_tracks_to_wav` mute/solo/fader contract), `graph.rs` (`target_gains` frozen bypass, insert/synth bypass).
- egui 0.38.0 sources for focus semantics (`Memory::request_focus`, `end_pass` dead-man switch, `painter_at` clipping) to confirm reachability claims.

### Coverage — checklist 7 (focus, shortcuts, hover, hit-testing, DPI)

| Question | Answer / evidence |
| --- | --- |
| Shortcuts dispatch to the focused editor/control first | **Not fully. F3 and F4 below.** Stale `EditorFocus` after project open/import (main.rs:1376, 2006–2008; project_files.rs:263; media.rs:257); arrangement shortcuts are read with a non-consuming `key_pressed_once` (main.rs:2663–2671) and `owns_shortcuts` (timeline.rs:2632–2634) never checks popup/focused-widget ownership. |
| Opening a clip focuses the Piano Roll | **Clean.** Double-click body and Enter set `out.open_clip_editor`; main sets `editor_focus = PianoRoll` and stops text input (timeline.rs:1363, 2710–2712; main.rs:2075–2078). |
| New/Open/Demo reset stale Mixer focus | **Broken on the picker/save-guard path** (F3). In-frame menu actions are rescued by the `previous_tab != bottom_tab` check at main.rs:2006–2008; actions that finish in `show_file_workflows` (main.rs:2513) or `logic()` (media import) change `bottom_tab` before the next frame's `previous_tab` snapshot and never reset `editor_focus`. |
| Arrow keys on a focused slider must not also move clip selection | **Broken (F4).** `theme::Slider` consumes arrows only when it has focus and is drawn after the timeline (theme.rs:2148–2170; audio inspector at main.rs:2219–2253); the timeline already ran `navigate_clips` (timeline.rs:2709–2721, 2869–2998). The same non-consuming read makes the ruler handler (timeline.rs:2236–2244) and `navigate_clips` both act on ArrowLeft/Right. Predictable with Tab focus; clicking does not grant focus in egui 0.38 (verified in egui `Memory`/`create_widget`). |
| Escape order | **Clean for text edits/dialogs.** `handle_keyboard_input` returns early on `ctx.text_edit_focused()` (keyboard_input.rs:9–17) and `editor_shortcuts_allowed` is false while `dialog_keyboard_id` is set (main.rs:2655–2661; palette sets it at command_palette.rs:61). Cross-lane P3: Escape with a *context menu/popover* open still reaches `panic_all` (keyboard_input.rs:68) because popups do not set that flag. |
| Hover/layout stability (no hover-only controls shifting neighbours) | **Mostly clean.** R/In/M/S/A are always drawn for clip-accepting tracks; frozen/return replace them with a label (timeline.rs:1034–1073). The delete button is hover-only but is appended after the name is laid out, so it does not reflow the name; it can overlay a long truncated name. The level meter is painted at the row edge (timeline.rs:925–934). |
| Small windows and 125–150% DPI | **F5 below.** Header controls can exceed the fixed 144–190 px gutter because row height, not window width, selects compact mode (timeline.rs:626–627). |
| Every advertised shortcut/command wired | Clip menu shortcuts verified wired: Edit/Enter, Rename/F2, Copy/Cut/Paste, Duplicate/Ctrl+D, Loop/Ctrl+L, Split/Ctrl+E, Join/Ctrl+J, Delete. **Advertised but misleading: track “Rename Track F2” (F10).** Cross-lane: palette “Toggle volume automation” only flips Read, does not reveal the lane (F15). |
| Modal correctness | Out of lane; dialogs are blocked via `dialog_keyboard_id` (main.rs:1366–1372). Non-modal timeline windows (Tempo Change, timeline.rs:183–215) do **not** block arrangement keys (F4). |

### Coverage — checklist 8 (undo, clipboard, automation)

| Question | Answer / evidence |
| --- | --- |
| Every timeline drag/move/trim/split/duplicate/delete/import undoable and described | **Yes for normal paths.** I traced every direct model mutation in `timeline.rs` to a dirty/gesture signal and through `commit_frame_undo` (main.rs:2734–2767): rename (967), monitor/arm (1058/1071), mute/solo (1080/1089), color (879), track reorder/drag (1148), add track (3512), add clip (450/1380), move single/group (2038/2048), trim (2112), fade (2139/2161), marker add/delete/move/rename (2307/2315/2425/2647/2790), loop edge/new/selection (2383/2410/3173), automation insert/toggle/delete/clear/bend (3677/3759/3843/3873/3900), tempo apply (2210), follow-tempo/process (3226/3237), split/join/paste/duplicate (3194/3206/3165/3188). `describe_change` produces usable labels, though a trim reports “Move Clip” (history.rs:237–241). Import/relink/clip-process/track-render record their own snapshots (media.rs:253/288; clip_process.rs:221–225; track_render.rs:261). **Exceptions: F1 (crash) and F2 (uninvited job).** |
| Clipboard paste clamping and cross-track targets | Normal copy/duplicate keeps group shape and gives fresh clip/note ids; return tracks are skipped to the nearest clip-accepting track; below-last rows clamp (clipboard.rs:192–239, tests 490–541). **Gap — untrusted clipboard data is not clamped/sanitized** (P3 block below). |
| Automation follows clips on move/trim/delete | **N/A by design:** arrangement automation lanes are track-absolute (`volume_automation`/`pan_automation`/`param_automation` on `Track`); there is no clip-relative automation to move. Read/Off is a single `enabled` flag per lane; lane click on an empty lane enables it (timeline.rs:3736–3758); clearing points leaves `enabled` true but `is_active()` requires points, so the lane is inert (model.rs:689–691) — verified consistent. **Remaining issue:** plugin-lane identity is a positional index (P3 block below). |
| History memory bounds | **Gap:** 100 full `Project` snapshots, count-bounded only (P3 cross-lane block below). |

### Coverage — checklist 4 where recording/export UI is reached from the timeline

- Record arm `R`, monitor `In`, M/S/A buttons: `timeline.rs:1047–1111`; arm routes through `recording::set_track_armed` (one armed track) and `sync_armed_track` (recording.rs:95–105). **F11:** arming is not disabled during a take.
- Recording preview: `recording_preview()` (recording.rs:229–239) draws on `session.track_id`; **F12:** canvas length ignores the growing take.
- Freeze/bounce from the track menu: guards for recording and existing render (track_render.rs:90–109); level correctness is **clean** — `TargetGains::target_gains` returns unity for frozen tracks (graph.rs:158–167) and frozen tracks skip synth/inserts (graph.rs:651–706), so the fader/pan/automation baked into the render are not applied twice. Bounce compensates the equal-power center with `SQRT_2` (track_render.rs:240) and does not copy automation, avoiding double application. **F6:** no timeout/cancel.
- Delete-track during recording is guarded (main.rs:2126–2129); freeze/bounce while recording that track is guarded (track_render.rs:94–102). Clip edits during a take are allowed; that is normal DAW behaviour.

---

### Findings

#### P0 — Freezing (or undoing an unfreeze of) a track while an offline clip edit is running panics the UI thread

- **Where:** `crates/daw-ui/src/clip_process.rs:199` (staleness check uses `Project::audio_clip`, which does not filter frozen tracks) vs `clip_process.rs:211–214` (`audio_clip_mut(...).expect("checked clip")`, where `audio_clip_mut` does filter frozen tracks). Model: `crates/daw-core/src/model.rs:1656–1671`.
- **Confidence:** **Verified** — read both accessors and the whole freeze/unfreeze/undo path.
- **Reachable path:** (a) Right-click an audio clip → Process Audio → Pitch Up an Octave (starts a worker). Right-click the same track header → Freeze Track and let the render complete before the pitch shift. Freezing sets `track.frozen` but leaves `track.audio_clips` intact (track_render.rs:201–224). When the edit finishes, `poll_clip_process` sees `self.project.audio_clip(track, id) == Some(&output.clip)` (unchanged clip) and then `.expect("checked clip")` on `audio_clip_mut`, which returns `None` because `track.is_frozen()`. Panic. (b) Fully deterministic variant: freeze a track, unfreeze it (records a history step), start any audio clip process, then press Ctrl+Z to undo the unfreeze while the job runs. `perform_undo` (main.rs:881–893) does not cancel `clip_process`; the restored project is frozen and the clip fields are identical, so the next `poll_clip_process` panics. `project_files.rs:232–265` also does not cancel the job.
- **Impact:** application panic/abort on a normal action sequence; the just-kept processed WAV is left on disk, and any unsaved project changes are at the mercy of crash recovery.
- **Fix direction:** never trust the immutable lookup for mutability. In `poll_clip_process`, do `let Some(clip) = self.project.audio_clip_mut(...) else { stale += 1; continue; }` **before** `output.file.keep()`; treat frozen/deleted as stale. Also cancel `self.clip_process` (drop the receiver) in `replace_project` and on freeze/unfreeze, or refuse freeze while `clip_process.is_some()`. Regression test: build a project, set `track.frozen = Some(...)`, start a `ClipProcessJob` with a matching `ClipInput`, poll once, assert no panic and no applied edit.

#### P1 — Clip-processing jobs survive project replacement and can edit the newly opened project

- **Where:** `crates/daw-ui/src/clip_process.rs:119–170` (job captures `origin` and starts a thread), `clip_process.rs:173–235` (`poll_clip_process` has only the clip-equality staleness check); `crates/daw-ui/src/project_files.rs:232–265` resets `media_loader` (259) and `track_render` (260) but **not** `clip_process`; `crates/daw-ui/src/main.rs:212, 1309`.
- **Confidence:** **Verified** for the missing cancellation and the reachable path; the wrong-project apply is deterministic whenever the reopened project has the same clip id and fields (a reopen of the same file, or a copy saved before the edit).
- **Reachable path:** Start Reverse/Normalize/Pitch on an audio clip, then File → Open (invoking the save guard or the picker), choose the same project file. `replace_project` clears history/cache, sets the new project, but `self.clip_process` is still `Some`. The worker finishes against the old snapshot; `poll_clip_process` runs in the new project and, if the clip matches exactly (same id, name, file path, start/length, gain, fades), assigns the old project’s new WAV path to the new project’s clip, sets `offset_secs = 0`, `duration_secs`, records a snapshot in the new project’s history, and marks the new project dirty. The WAV was reserved under the old project’s `<name> Recordings` directory (`recording.rs:895–918`). Until it finishes, new audio edits are rejected with “An audio edit is already running” (clip_process.rs:125–128).
- **Impact:** an edit the user abandoned by switching projects is silently applied to the newly opened project (and the file lands in the old project’s media folder); the “Processing audio…” status leaks into the new project. Undo can revert it, but the user has no reason to expect the edit.
- **Fix direction:** add a project-generation/session guard (the `MediaLoader` already has one via `session: Arc<AtomicU64>`, media.rs:31/69–74) or simply `self.clip_process = None` in `replace_project`; `poll_clip_process` should then ignore a disconnected receiver. Also carry the generation into the job and compare at completion. Test: start a job with a deferred channel, call `replace_project`, send a matching output, assert the project is untouched.

#### P2 — Opening a project from the picker/save guard (and importing audio from the Mixer) leaves a stale `EditorFocus`

- **Where:** `crates/daw-ui/src/main.rs:1376` captures `previous_tab` before the UI; `main.rs:2006–2008` resets focus only when `previous_tab != bottom_tab`; `crates/daw-ui/src/project_files.rs:263` sets `bottom_tab = PianoRoll` without touching `editor_focus`; `crates/daw-ui/src/media.rs:257` does the same after an import. The picker/guard run in `show_file_workflows` at the end of `ui()` (main.rs:2513), after the reset check.
- **Confidence:** **Verified.**
- **Reachable path:** Switch to the Mixer tab (`editor_focus = Mixer`), File → Open Project… (or New/Demo with unsaved changes so the guard defers the action), choose a project. `replace_project` runs at the end of the frame and sets `bottom_tab = PianoRoll`; next frame `previous_tab` already equals `PianoRoll`, so focus stays `Mixer`. Same for File → Import Audio… while on the Mixer tab: the decode reply sets `bottom_tab = PianoRoll` in `logic()` (media.rs:257) with focus still `Mixer`.
- **Impact:** the arrangement is shown but `EditorFocus` is Mixer: the pane focus frame is absent, all arrangement shortcuts (Delete, Ctrl+C/X/V/D/L/E/J, F2, M, Enter, arrow navigation) are disabled, and the status bar reports no selection (`status_bar.rs:237`) until the user clicks the timeline. For a mixer user this is the first interaction after opening every project.
- **Fix direction:** set `self.editor_focus = EditorFocus::Timeline` inside `replace_project` (project_files.rs:263) and when media import forces `bottom_tab = PianoRoll` (media.rs:257), or derive editor focus from `bottom_tab` whenever the tab changes outside the UI pass. Test: set `bottom_tab = Mixer`, call `replace_project`, assert `editor_focus == Timeline`; also simulate an import reply.

#### P2 — Arrangement shortcuts run while a popup/menu or another focused control owns the keyboard; arrows are double-handled

- **Where:** `crates/daw-ui/src/timeline.rs:2632–2634` (`owns_shortcuts` checks only `EditorFocus` and `text_edit_focused`), `2636–2696` (Delete/Ctrl+…/F2/M), `2709–2721` + `2869–2998` (`navigate_clips`); `timeline.rs:2236–2244` (ruler arrow seek); `crates/daw-ui/src/main.rs:2663–2671` (`key_pressed_once` reads events without consuming); `crates/daw-ui/src/theme.rs:2148–2170` (a focused slider consumes arrows later).
- **Confidence:** **Verified** for the code paths; the popup/focus part needs a manual keyboard run to confirm egui does not consume the keys first (egui menus do not handle Delete/Backspace, so the risk is concrete).
- **Reachable path:** With a clip selected, right-click it to open the clip context menu, then press Delete or F2: the timeline handles it in the same frame (deletes the clip / starts rename) while the menu stays open. Same with the Tempo Change window (timeline.rs:183–215, not modal, no `dialog_keyboard_id`): Delete removes the selected clip behind the window. Keyboard users who Tab-focus the ruler and press ArrowRight get **both** a playhead seek (ruler handler) and a selection change/scroll (`navigate_clips`); Tab-focusing the audio Clip Gain slider and pressing ArrowRight changes gain **and** the selected clip. The Ctrl+Left/Right marker shortcuts do consume (`consume_key`), which shows the intended pattern.
- **Impact:** unintended clip deletion/rename/selection while navigating a menu, and an unexpected piano-roll clip switch while scrubbing or adjusting gain. All model edits are undoable, but the user did not request them.
- **Fix direction:** gate `owns_shortcuts` on `!ui.ctx().memory(|m| m.any_popup_open())` and on focus not being on a non-timeline widget (`ctx.memory(|m| m.focused()).is_none_or(|id| id == clip_widget_id(...))` or similar), and consume the keys actually handled (`input_mut.consume_key`). Make the ruler handle arrows only when it is the focused control and ensure `navigate_clips` skips when the ruler owns focus; consume arrows in whichever handler wins. Test: open a popup, press Delete, assert the clip survives; Tab-focus the ruler, press ArrowRight, assert the playhead moves and the selection/piano-roll clip does not change.

#### P2 — Track-header controls overflow the fixed gutter at narrow widths / high UI zoom

- **Where:** `crates/daw-ui/src/timeline.rs:627` (`gutter_width = (width*0.22).clamp(144,190)`), `936–941` (inner rect = gutter − 20 px), `1018–1119` (R/In/M/S/A row; `min_width(26)` at 1028, `add_space(4)` at 1074, item spacing 4 at 1019), `1114–1118`; sizing formula `crates/daw-ui/src/theme.rs:745–770` with Medium `pad = 12` (`theme.rs:342–347`).
- **Confidence:** **Likely** — width arithmetic from the widget code; no GUI run (the parent build gate cannot show pixels).
- **Reachable path:** Resize the window to its 800×480 minimum (main.rs:123) with default Medium rows (`compact_rows` is height-only, timeline.rs:624–626). Available width ≈ 784 → gutter ≈ 172 → inner 152. The row needs roughly `26 + 26 + (9+24)×3 + 4×4 + 4 ≈ 171 px`: the last `A` button is pushed into the 12 px right margin and then into the lane. At ~640 logical points (960×600 window at 150% scaling, or 960 points at 1.5 app zoom) the gutter floors at 144 → inner 124 and ~47 px spills into the lane, where the lane background is painted afterwards (timeline.rs:1495–1503) and covers it. The existing regression test only covers compact rows at 960 width (timeline.rs:5613–5649).
- **Impact:** the Automation `A` toggle (and part of `S`) is visually clipped/covered and its overflow hit area is stolen by the lane at small windows/high DPI, defeating the header’s “stable controls” guarantee. Core automation access still exists via the track context menu, so this is not a dead end, but the header is broken at the documented small size.
- **Fix direction:** make the button row adapt: reserve the measured width (or use icon-only/small buttons when `gutter_width - 20 < buttons_width`), or compute `compact_rows` from available width as well as height; raise the gutter clamp or wrap the row. Add a layout test at 800×480 and at 640 logical points with `row_height_index = 1` asserting every button’s `x1 <= gutter_right`.

#### P2 — Freeze/Bounce have no timeout and no cancel; a hung render wedges the feature and orphans the child process

- **Where:** `crates/daw-ui/src/track_render.rs:90–93` (single-job guard), `123–135` (spawn), `138–172` (poll); `crates/daw-ui/src/plugin_worker.rs:153–186` (`render_track` → `run_render` → `child("--render-wav", …, None, None)`), `plugin_worker.rs:35–79` (`child` only exits on process exit, a timeout, or a cancel flag; both are `None` for track renders).
- **Confidence:** **Verified** for the missing timeout/cancel; the wedge needs a hanging third-party CLAP (or a pathologically long render), hence Likely in practice.
- **Reachable path:** Any track with a CLAP insert/instrument whose offline `process()` hangs (or a huge freeze) → the subprocess never exits, the worker thread blocks in `child`, `track_render` stays `Some`. Every later Freeze/Bounce (timeline and mixer) shows “A track render is already running” (track_render.rs:90–93) with no cancel button; the child is a separate executable and is not killed when the app exits. Export uses a cancel flag (plugin_worker.rs:130–151) but track render passes none.
- **Impact:** freeze/bounce becomes permanently unavailable for the session, and a stuck render keeps consuming CPU / stays as an orphan process after quit. It is a feature-local wedge, not a whole-app freeze, because rendering is out of process.
- **Fix direction:** pass a cancel `AtomicBool` (and a generous timeout) into `render_track`, expose Cancel in the status/context menu, and kill the child from `replace_project`/app close. Mirror the export dialog’s cancel path. Manual test with a deliberately hanging test plugin; unit-test `child` with `timeout = Some(50ms)`.

#### P2 — “Normalize” ignores the clip gain, so the audible peak is not 0 dBFS (and can still clip)

- **Where:** `crates/daw-ui/src/clip_process.rs:29–32` (normalize edit), `210–218` (completion updates only `file_path`, `offset_secs`, `duration_secs`); `clip.gain` is preserved; menu promise `crates/daw-ui/src/timeline.rs:4408–4413` (“Raise the level so the loudest peak reaches 0 dBFS”).
- **Confidence:** **Verified.**
- **Reachable path:** Select an audio clip with Clip Gain 0.5 (set in the audio inspector, main.rs:2232–2253) and run Process Audio → Normalize. The worker normalizes the source window to peak 1.0 and writes it, but playback multiplies by the unchanged 0.5 gain: audible peak 0.5 (−6.02 dBFS), not 0. With gain 2.0 the normalized file is multiplied by 2 and clips at +6 dBFS. Fades also reduce the audible peak.
- **Impact:** the destructive edit does not do what its label says; the user has to adjust gain manually, and at gain > 1 the normalized result clips despite the promise.
- **Fix direction:** either bake the clip gain into the rendered window (scale by `clip.gain`), or set `clip.gain = 1.0` in the same undo step (which also changes other uses of the clip’s gain), or change the hint to “normalize the source file (clip gain still applies)”. Add a test asserting the post-edit effective peak for `gain = 0.5`, `1.0`, `2.0`. Numeric acceptance: source peak 0.25, gain 0.5 → expected audible peak after Normalize 0 dBFS, current 0.5.

#### P3 — Return/frozen tracks: create-clip and audio-import controls are enabled but fail silently

- **Where:** `crates/daw-ui/src/timeline.rs:431–452` (Clip button enabled for any selected track), `454–466` (Audio… enabled for any), `1372–1382` (double-click empty lane calls `add_clip` and ignores `None`); `crates/daw-ui/src/media.rs:147–162` (only frozen is warned about), `220–229` (the reply silently `continue`s when `!accepts_clips`); `crates/daw-core/src/model.rs:587–589` (`accepts_clips = !return && !frozen`).
- **Confidence:** **Verified.**
- **Reachable path:** Select a return track, click “Audio…”, pick a WAV: it decodes, then `poll_media` drops the result with no status. Select a return track and click “Clip” or double-click its lane: `add_clip` returns `None`, no status. A frozen track: the import path warns, but the Clip button and lane double-click are silent.
- **Impact:** dead-end controls with no explanation; the user cannot tell whether the click registered, and the import decode is wasted.
- **Fix direction:** disable the buttons / double-click creation when `!track.accepts_clips()`, with a tooltip (“Return tracks take no clips”, “Unfreeze to edit”), and give `poll_media` a status for the `!accepts_clips` reply. Test the return-track import path.

#### P3 — Trim clamps the result to a whole snap division, inflating short/off-grid clips and blocking left trim

- **Where:** `crates/daw-ui/src/timeline.rs:2079–2087` (`min_len = snap_step.max(60)`; right `next_length = tick - old_start` then `.max(min_len)`; left limit `end - min_len.min(length)`).
- **Confidence:** **Verified.**
- **Reachable path:** The clamp is one full grid division, not one tick: with the default Snap = Beat at 960 PPQ, `min_len = 960`; with Snap = Bar it is 3840; only Snap = Off falls back to the fixed 60. Split near a clip edge to create a 1-tick clip (split only requires `cut > 0 && cut < length`) and grab its right edge: `next_length = max(tick_delta, 960)` grows the clip to 960 ticks (a 960× jump) even before the pointer reaches the old end; at Snap Off the same jump is 60×. On a clip shorter than `min_len` the left limit reduces to `end - length = start`, so the left edge cannot be moved at all. Off-grid starts (moved with Snap Off, or imported) can also be forced to grow by almost a full division.
- **Impact:** surprising length jump on an ordinary resize; some short clips cannot be trimmed from the left; the snap setting silently changes the minimum editable length.
- **Fix direction:** clamp the *edge* to the grid but allow the resulting length to be as small as 1 tick (`min_len = snap_step.max(1).min(length)` for the right edge, and use the current length in the left limit); only enforce a minimum against the result. Test with 1-, 30-, 480-, and 960-tick clips at Snap Off/Beat/Bar.

#### P3 — “Rename Track F2” does not rename the track when a clip is selected

- **Where:** `crates/daw-ui/src/timeline.rs:816` (menu label and shortcut), `986–991` (track-name tooltip “press F2 to rename”), `2680–2688` (F2 prefers a single selected clip).
- **Confidence:** **Verified.**
- **Reachable path:** Select a clip (the normal state), right-click its track header → “Rename Track (F2)” or hover the track name and press F2: the single-clip branch wins and opens the clip rename field. The track is only renamed when the selection is empty or has more than one clip.
- **Impact:** the advertised track-rename command renames a different object; the user then types into the clip name by mistake (undoable but confusing).
- **Fix direction:** either rename the track when the pointer/F2 originates from the track header/menu (pass a target), or change the advertised key to something unclaimed (e.g. Shift+F2) and make the menu invoke the track rename directly.

#### P3 — Record-arm buttons stay live during a take and can move the red arm indicator off the recording track

- **Where:** `crates/daw-ui/src/timeline.rs:1047–1059` (R toggle has no recording guard), `crates/daw-ui/src/recording.rs:831–848` (`set_track_armed` disarms every other track), `recording.rs:229–239` (preview follows `session.track_id`).
- **Confidence:** **Verified.**
- **Reachable path:** Start a take on track A; click `R` on track B. `set_track_armed` disarms A and arms B, so the header shows B armed while the session, preview, and eventual take remain on A. `finish_audio_take` uses the captured `session.track_id` (recording.rs:617–704), so the take still lands on A.
- **Impact:** the arm indicator lies about where the audio is going; a second record press may surprise the user. No take is lost.
- **Fix direction:** disable arm/monitor toggles while `recording.session.is_some()` (or route the click to “stop/retarget the take” with a confirmation), and keep the record track visibly armed until the take ends.

#### P3 — The recording preview is clipped at the static canvas end

- **Where:** `crates/daw-ui/src/main.rs:2812–2833` (`project_total_bars` ignores the recording preview and markers), `crates/daw-ui/src/timeline.rs:629–642` (canvas ticks fixed for the frame), `1842–1893` (preview rect clipped by `lp = painter_at(lane_rect)`), `733–742` (follow-playhead scroll clamped to the canvas).
- **Confidence:** **Verified.**
- **Reachable path:** A 4-bar song (canvas = 6 bars), record starting at bar 4. After ~2 bars the red “● Recording…” block reaches the canvas edge; a 3-bar take’s last bar is not painted, and Follow cannot scroll further because the content width does not include the live take.
- **Impact:** the visible take appears to stop growing while recording continues; the user cannot see the end of a long take until it is committed and the canvas grows.
- **Fix direction:** include the live recording end in `total_display_bars` (pass `recording_preview`/session end into the bar calculation or add a per-frame canvas extension for the take), and let follow-playhead extend the scroll range while recording.

#### P3 — Clipboard paste trusts deserialized clip data (overflow panic in debug, unbounded geometry in release)

- **Where:** `crates/daw-ui/src/clipboard.rs:192–239`; specifically `top + entry.track_offset` at 209 (usize overflow → debug panic), `tick.saturating_add` at 216, no clamp of `length_ticks`, `start_tick`, `fade_*`, or `gain`; `crates/daw-ui/src/timeline.rs:3566–3578` (`length_ticks as f32` → `inf` rect); entry `timeline.rs:3149–3166` (`ClipAction::Paste`).
- **Confidence:** **Verified** for the missing sanitization; the crash needs a crafted clipboard.
- **Reachable path:** Any process can set the OS clipboard to `OverDAW clipboard v2\n{…}`. Ctrl+V in the arrangement decodes it (`edit_shortcuts` → `ClipboardItem::decode`), and `paste_clips` pushes the clip into `track.clips`/`audio_clips` without sanitizing. A `track_offset` near `usize::MAX` overflows the addition; a `length_ticks` of `u64::MAX` becomes an infinite `clip_rect` width and a truncated bar count.
- **Impact:** debug-build panic or an unusable/unselectable clip/scroll geometry from untrusted text; low likelihood, but this is the one place the timeline consumes foreign data.
- **Fix direction:** clamp/reject pasted geometry (`track_offset <= MAX_TRACKS`, `start_tick/offset` to a sane max, `length_ticks` to `MAX_CLIP_*`, finite non-negative gain/fades), and use `checked_add`/`saturating_add` for the track offset. Fuzz `ClipboardItem::decode` + `paste_clips` with huge fields.

#### P3 — Automation plugin-lane identity is a positional index; swapping the instrument can silently retarget an open lane

- **Where:** `crates/daw-ui/src/timeline.rs:52, 64, 70–77, 107–121` (`AutoParam::Plugin(u8)` indexes `track.param_automation`); `crates/daw-ui/src/track_inspector.rs:389–393` removes all `slot == 0` lanes on instrument swap; `crates/daw-ui/src/clap_ui.rs:695–697` appends lanes.
- **Confidence:** **Verified** for the index model; the exact multi-lane scenario was traced statically.
- **Reachable path:** Have three param lanes: instrument A (slot 0, index 0), effect A (index 1), effect B (index 2); open the timeline’s index-1 lane. Swap the track’s instrument. `retain(|p| p.slot != 0)` removes index 0, so index 1 now points at effect B; `automation_view` retains `Plugin(1)` because `exists` only checks bounds, and the chip/points silently belong to a different parameter.
- **Impact:** the user edits/reads automation for the wrong plug-in parameter after an instrument swap (undoable, but silent). The same class applies to any future reorder/removal of `param_automation`.
- **Fix direction:** key the open lane by `(slot, param_id)` or a stable lane id, not the vector index, and re-resolve on every frame; clear `automation_view` for a track when its lane list is rebuilt. Add a test that removes an earlier lane and asserts the open lane still addresses the same `param_id`.

#### P3 (cross-lane, brief) — other real issues found while tracing

- **Palette “Toggle volume automation” does not reveal the lane** (`crates/daw-ui/src/command_palette.rs:200–204` only flips `enabled`; the timeline’s A button inserts `automation_view` at timeline.rs:1102–1110). Advertised command half-wired; fix by inserting `(track_id, AutoParam::Volume)` as the A button does.
- **Escape with a context menu/popover open** still reaches `panic_all` (`crates/daw-ui/src/keyboard_input.rs:68` reads Escape with no popup/type check); the menu also closes, but all live notes panic. Route Escape through innermost-first (`any_popup_open`/focused widget) before the global handler.
- **History memory is count-bounded, not byte-bounded** (`crates/daw-core/src/history.rs:11, 66–73, 150–155`): 100 full `Project` clones. A 16-track × 100-clip × 200-note project is ≈ 320 k notes × 32 B ≈ 10 MB of note data per snapshot before strings/clips, so 100 snapshots ≈ 1 GB. Every timeline edit feeds this. Add a byte budget or structural sharing.
- **Tempo-lane drag resolution is coarse** (`crates/daw-ui/src/tempo_lane.rs:40–47, 105–107`): 280 BPM over the 44 px plot ≈ 6.4 BPM/px, rounded to 0.1, so the dialog is required for precise values. Also the editor has no Escape-to-cancel (only the window X), and dragging the lane zooms the timeline if the pointer is over the floating Tempo window (zoom is applied before the window is drawn, timeline.rs:3001–3043).
- **Temporary WAVs from undone edits are never cleaned** (`clip_process.rs:203–218`, `track_render.rs:177–198`): undo restores the old path but leaves the rendered file in `<project> Recordings`; repeated normalize/reverse/freeze grows the media folder. Consider a GC on save/undo or a “Discard rendered media” path.
- **Freeze discards the render if the user only arms/disarms the track or a CLAP state snapshot differs** (`track_render.rs:157–172` compares the whole `Track`), even though the audio would be unchanged; it reports “The track changed during rendering”. Compare only the fields the render depends on (clips, instrument/effects, automation, tempo) to avoid wasted renders.
- **One-frame header/lane mismatch when adding a track from the “+ Add Track” row** (`timeline.rs:1193–1201` mutates the project inside the gutter closure after the header loop; the lanes loop then draws `len+1` rows while the gutter drew `len` headers). Cosmetic.
- **`project_total_bars` ignores markers** (main.rs:2812–2831), so a marker added while playing past the song end via M can be outside the canvas and unreachable by scrolling (Ctrl+→ can still seek to it).
- **Non-UTF-8 media paths are stored lossily** (`media.rs:244, 285`, `clip_process.rs:215`, `track_render.rs:198`): importing/relinking a file with a non-UTF-8 name stores `to_string_lossy()` and later decode fails. Use `PathBuf` in the model or reject with a clear status.

---

### Leads not yet traced (hypotheses, not findings)

1. **Large-project frame cost.** Every visible clip gets a `ui.interact` widget (timeline.rs:4255), hover hit-testing scans all clips per lane per frame (`find_any_clip_hit`, 3580–3602), and marker labels are re-laid-out every frame (2264–2274). No profiling was run; 1–2 k clips likely measurably raise frame time.
2. **Automation drag recompiles the whole sequence each frame.** `out.sequence_dirty` on every drag frame (timeline.rs:3825) → `sync_sequence_to_engine` (main.rs:717–720, 2431) → `Project::compile_sequence` over every clip/note. Complexity O(total notes)/frame; needs measurement on a 320 k-note project.
3. **`paint_fades` draws one rect per 3 px of fade** (timeline.rs:4152–4162) and `draw_waveform` up to 512 columns per clip per frame (3444–3488). A zoomed-in long-fade project may spend most of the frame in these loops.
4. **`frame_before` no-input edit fallback** (`main.rs:2754–2763`) marks dirty but records no undo entry in release builds (and `debug_assert!(false)` in debug). I found no reachable trigger today, but any new background edit that sets `discrete_edited` without a frame input would silently lose undo.
5. **Undo/redo during an active recording take** is not guarded (`keyboard_input.rs:132–137` → `perform_undo`); a restored project can delete the take track while `recording.session` survives. This is the recording lane’s call path, but the timeline exposes the shortcut.
6. **`param_automation` writers beyond the instrument swap** (undo/redo, `clap_ui.rs` append, project load) can also shift the positional index held in `automation_view`; only the instrument-swap case was traced end-to-end.

### Unknowns needing a device, ear, or manual DAW run

- Whether the track-header row actually clips/overlaps at 960×600 @125–150% or only at the 800-point minimum (F5 is arithmetic + paint-order reasoning; a screen capture at `OVERDAW_CAPTURE_SIZE=960x600` with `OVERDAW_CAPTURE_SCALE=1.5` and a frozen/return track would settle it).
- Whether egui's popup/menu layer consumes Delete/F2/arrows before the timeline reads them in the packaged build (F4); a keyboard-only manual run is needed to confirm the exact season.
- Audible confirmation that freeze playback is unity (the code path is clear: graph.rs:158–167 returns `(gate, gate)` and skips inserts/synth), and that bounce center compensation is level-exact for a panned source — no listening was possible.
- Whether a hanging third-party CLAP render occurs in practice (F6); requires a deliberately hung plugin.
- Real-world frequency of the P1 stale-project apply (it depends on the reopened project having an identical clip id/fields).
- The perceptual impact of the tempo-lane drag resolution / BPM jitter; needs a hand-on-mouse run.
- The actual large-project frame times behind leads 1–3; needs a profiler and a big session.

### Top 3 risks in this lane

1. **P0 crash:** freezing/unfreezing+undo a track while an offline clip edit runs hits `expect("checked clip")` on a frozen track (`clip_process.rs:199` vs `211–214`; `model.rs:1656–1671`). A deterministic undo sequence exists.
2. **P1 wrong-project edit:** `clip_process` is not cancelled by `replace_project` (`project_files.rs:232–265`), so an abandoned Reverse/Pitch can land on a freshly opened identical project and write its file into the old project’s recordings folder.
3. **P2 focus/shortcut ownership:** project open/import leaves `EditorFocus` on Mixer while the arrangement is shown (`project_files.rs:263`, `media.rs:257`, `main.rs:1376/2006`), and arrangement shortcuts/arrow handlers run while a popup or a non-timeline control owns the keyboard (`timeline.rs:2632–2634`, `main.rs:2663–2671`). Both are common user paths with unexpected edits/selection changes.

**Subsystem verdict:** the arrangement edit model (move/trim/split/duplicate/paste/join/automation/tempo and their undo coverage) is fundamentally sound and unusually well tested for its size; the weak seams are the *asynchronous job lifecycle* (clip process/track render — one P0 crash and two stale/hang paths) and *focus/shortcut ownership*, not the musical edit math. Fix the clip-process frozen `expect` first, then cancel jobs on project switch, then consolidate shortcut routing.

## Agent A8 — UI piano roll, clipboard, inspector & mixer

- **Agent id:** A8
- **Lane:** `crates/daw-ui/src/piano_roll.rs`, `clipboard.rs`, `track_inspector.rs`, `mixer.rs`
- **Tree SHA:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`polish/m3-ui-followups`)
- **Date:** 2026-12-09 (audit started 2026-12-08)
- **Mode:** read-only static audit. No cargo/rustc/rustfmt/clippy/test run by this agent; the parent's gate results are separate.

### Files read

Lane files, first line to last line:

- `crates/daw-ui/src/piano_roll.rs` (3,441 lines, whole)
- `crates/daw-ui/src/clipboard.rs` (542 lines, whole)
- `crates/daw-ui/src/track_inspector.rs` (674 lines, whole)
- `crates/daw-ui/src/mixer.rs` (1,682 lines, whole)
- `crates/daw-ui/Cargo.toml` (whole)

Out-of-lane call-path/data-flow reads (sections unless noted):

- `crates/daw-ui/src/main.rs` — 336-365, 535-574, 585-614, 690-720, 795-934, 1100-1180, 1225-1313, 1340-1510, 1630-1689, 1790-1819, 1960-2203, 2360-2515, 2580-2779
- `crates/daw-ui/src/keyboard_input.rs` (whole, 339 lines)
- `crates/daw-ui/src/command_palette.rs` — 1-90, 160-242
- `crates/daw-ui/src/project_files.rs` — 30-79, 180-265, 300-374, 520-604
- `crates/daw-ui/src/timeline.rs` — 80-230, 310-340, 392-431, 1030-1150, 1255-1304, 1840-2000, 2610-2769, 3600-4020
- `crates/daw-ui/src/status_bar.rs` — 195-264
- `crates/daw-ui/src/recording.rs` — 85-124, 330-359, 800-829
- `crates/daw-ui/src/clap_ui.rs` — 500-749
- `crates/daw-ui/src/theme.rs` — 1745-1854, 1923-1952, 1960-2278
- `crates/daw-core/src/model.rs` — 248-297, 466-603, 640-760, 955-1090, 1370-1400, 1531-1555, 1620-2050, 2090-2159
- `crates/daw-core/src/history.rs` (whole, 357 lines + tests)
- `crates/daw-core/src/command.rs` — 50-180
- `crates/daw-core/src/time.rs` — 100-189
- `crates/daw-engine/src/graph.rs` — 400-469, 1335-1374
- root `Cargo.toml`, `Cargo.lock` (egui 0.38.0 pin)
- egui 0.38.0 crate sources for focus/key/drag-value semantics: `src/widgets/drag_value.rs`, `src/widgets/value_format.rs`, `src/input_state/mod.rs`, `src/context.rs`, `src/memory/mod.rs`

No prior `DEEP_ANALYSIS-*.md` / `AUDIT_FINDINGS.md` was read before the findings below were formed. I checked `DEEP_ANALYSIS-2026-12-08*` only after drafting, to cross-check duplicate coverage (noted at the end).

---

### 1. Coverage — checklist questions worked

#### Checklist 7 — focus, Escape, advertised commands, small windows

**7.1 Focus ownership and shortcut dispatch.** Traced `handle_keyboard_input` (`keyboard_input.rs:9-140`) → `editor_shortcuts_allowed`/`dialog_keyboard_id` (`main.rs:2655-2661`, set at `main.rs:1366-1373`) → each editor's ownership guard (`piano_roll.rs:875-877`, `timeline.rs:2631-2634`) → `EditorFocus` transitions (`main.rs:2006-2012`, `2367`, `2076`). Opening a MIDI clip by double-click/Enter sets `EditorFocus::PianoRoll` in `timeline.rs` output → `main.rs:2075-2078`. Clean for that path. **Not clean** for project replacement: `replace_project` sets `bottom_tab` but never `editor_focus` (`project_files.rs:232-265`), and deferred replacements happen *after* the central panel (`main.rs:2513`), so the next frame cannot detect the tab change (`main.rs:1376`, `2006-2012`). Finding P2-3.

**7.2 Escape order.** There is no `route_escape`; Escape is a global panic-all in `keyboard_input.rs:68-70` → `panic_all_notes` (`recording.rs:823-828`) → `Command::AllNotesOff`. Dialogs are protected because `files.blocks_editor_keys()` / audio settings / compact inspector set `dialog_keyboard_id` (`project_files.rs:62-73`, `main.rs:1366-1373`), and text edits early-return (`keyboard_input.rs:10-17`, `piano_roll.rs:877`). The innermost-dialog rule is therefore effectively satisfied for blocking dialogs; non-blocking popups/menus do not consume Escape first, so Escape closes a menu and also sends AllNotesOff (P3 note, no data impact). The inspector's inline track-name rename is the one place Escape cannot cancel the edit (P3-5). Mixer rename and timeline renames do handle Escape (`mixer.rs:358-369`, `timeline.rs:2780/2841`).

**7.3 Focused-slider arrow keys.** `theme::Slider` only adjusts on arrows when `response.has_focus()` and consumes the key (`theme.rs:2148-2171`); `DragValue` consumes ArrowUp/Down only while it has focus and is in edit mode (`egui-0.38.0/src/widgets/drag_value.rs:454-489`). In the Piano Roll tab the inspector is drawn before the central panel (`main.rs:1925` vs `2001`), so a focused inspector slider consumes arrows before the piano roll's nudge handler. Clean for that path. The hole is **late-drawn** focusable controls (CLAP parameter window is drawn at `main.rs:2495-2497`, after the editors): the piano roll nudge/Delete/Q handler runs first and only excludes text edits, not a focused slider. P3-4. (Clicking `theme::Slider` does not itself request keyboard focus — only DragValue/TextEdit do — so the scenario requires Tab focus; see the egui source note.)

**7.4 DPI / small-window layout.** Piano-roll toolbar wraps (`piano_roll.rs:374-377`); note editor wraps (`piano_roll.rs:1008-1164`); grid gets a 48 px floor (`piano_roll.rs:670`); velocity lane 20-64 px (`658`). Mixer uses per-strip measured overhead and clamps faders to 64-560 (`mixer.rs:193-210`, `741-745`, `859-865`), scrolls both axes (`mixer.rs:240-243`), and gives the master strip its own scroll (`mixer.rs:888-892`); compact master width 156 fits at 960×600 logical. Track inspector in compact mode is a scrollable window capped to viewport height (`track_inspector.rs:21-32`). One real layout defect: auto-fit row height has no lower clamp (P3-1). No other hover-only layout shifts found in these files: mixer strips reserve the R/In slots for returns (`mixer.rs:485-516`) and the Effects toggle is a persistent button, not a hover control.

**7.5 Advertised commands actually wired.** Checked every tooltip/shortcut in the four files. Wired and verified: Ctrl+T add track in the mixer (`keyboard_input.rs:33-44`) and arrangement (`timeline.rs:401-420`); all piano-roll tool/snap/scale/zoom/ghosts/note-editor controls; Ctrl+A/C/X/V/D, Delete, Q, 1/2/3 in the piano roll (`piano_roll.rs:937-970`); double-click resets for volume/pan/sends (`mixer.rs:1100-1115`, `mixer.rs:706-730`; `track_inspector.rs:215-230`, `262-303`); meter click clear and Clear Clip Lights (`mixer.rs:1264-1266`, `174-187`). **Not wired:** Mixer's Ctrl+Shift+D duplicate (P2-4); palette "Toggle volume automation" does not reveal its lane (P2-5); piano-roll Help output is a dead field (P3-7); the shortcuts window labels Q under "Editing (both editors)" although the arrangement has no Q handler (P3-7, doc only).

**7.6 Modal correctness (border).** `files.blocks_editor_keys` includes export, picker, pending project action, missing-media and recovery (`project_files.rs:62-73`), so editor shortcuts cannot bypass those. The shortcuts window is intentionally non-modal. No bypass found in these files.

#### Checklist 8 — undo, clipboard, automation, mixer duplicate, metering

**8.1 Undo coverage of editor mutations.** Yes, every piano-roll mutation sets either a live gesture or a discrete snapshot in the same frame, and the frame-level committer records/ends exactly one entry:

| Mutation | Evidence | Undo signal |
|---|---|---|
| Add note by click | `piano_roll.rs:1777-1787` | `sequence_dirty` + `discrete_edited` |
| Add note by drag / drag length | `1707-1731`, resize `1804-1812` | `gesture_active` (Creating) at `973-980` |
| Move selected notes | `1884-1891` | `gesture_active` (Moving) |
| Resize selected notes | `1824-1829` | `gesture_active` (Resizing) |
| Velocity stem click/drag | `2442-2490` | discrete on click, gesture while dragging |
| Shift+drag velocity ramp | `2416-2440` | discrete on release |
| Note editor fields/add/delete | `1149-1204` | `gesture_active` while dragging, `discrete_edited` on change |
| Notes menu cut/delete/quantize/legato/humanize/duplicate/paste | `1286-1426` | `discrete_edited` |
| Transpose selected/whole clip | `512-563` | `discrete_edited` |
| Clear clip | `624-633` | `discrete_edited` |
| Ruler loop draw | `1948-1981` | `discrete_edited` + `loop_changed` |
| Erase tool | `1579-1603` + release `320` | gesture, one entry per stroke |

Committer: `main.rs:2734-2767` (`commit_frame_undo`), gesture start/end `history.rs:76-98`. Drag frames correctly avoid a second snapshot on release (`2734-2763`). Mixer/inspector sliders and faders use `track_continuous_undo` (`mixer.rs:97-107`) and `track_slider_undo` (`main.rs:2717-2729`); all mixer/inspector value/edit paths call one of them (`mixer.rs:442-446, 476-480, 576-580, 624-628, 668-690, 726-730, 929-933, 957-961, 996-1028, 1063-1067`; `track_inspector.rs:230, 254, 279, 303, 515-532, 576-579, 614`). Undo reassigns `self.project` and re-syncs the engine (`main.rs:881-904`, `795-858`), so restored volume/pan/filter/master/automation reach the engine. **Clean**, except undo granularity (P3-2/3) and selection not being part of history (minor, normal).

**8.2 Descriptions.** `describe_change`/`describe_track_change` (`history.rs:160-296`): notes → "Add/Delete Notes" or "Edit Notes"; volume → "Volume: name"; automation → "Volume/Pan/Plug-in Automation: name"; master → "Master Volume/Delay/Reverb"; sends → "Send: name". Accurate but generic; a paste that extends the clip is labelled "Add Notes", not "Paste/Extend Clip" (`piano_roll.rs:1444-1458`, `history.rs:230-234`). P3-7.

**8.3 Clipboard paste clamping and cross-track targets.** Cross-track placement deliberately avoids return/frozen tracks (`clipboard.rs:201-215`, `paste_clips`), prefers the nearest earlier acceptable track on ties, and is covered by `clips_never_land_on_return_tracks` and `clip_groups_keep_their_shape...` tests (`clipboard.rs:469-541`). MIDI paste grows the clip to the next bar and never loses notes when it can grow (`clipboard.rs:336-376`, test `417-446`); fresh note IDs are allocated (`361-374`). **Clean on targets.** Not clean on arithmetic: P2-6 (`end.div_ceil(bar) * bar`, `top + track_offset`). Copy/duplicate also does O(notes×selection) `Vec::contains` work (`clipboard.rs:102-113`, `piano_roll.rs:1393-1400`), one-shot P3-2 context.

**8.4 Automation Read/Off consistency.** Lane chip toggles `enabled` and records an undo step (`timeline.rs:3674-3678`); the header A button and inspector/mixer auto styling gate on `is_active() = enabled && !points.is_empty()` (`timeline.rs:1092-1111`, `track_inspector.rs:209/262`, `mixer.rs:410/544`). The lane context menu's "Clear … Automation" clears points but leaves `enabled == true` (`timeline.rs:3865-3875`), so the lane chip can keep saying "Read" while inspector/mixer show no automation. The palette toggles only `enabled` and never reveals the lane (`command_palette.rs:200-204`), and with an empty lane this is invisible in every pane. P2-5. Undo of lane enable/points is covered and recompiles the sequence (`timeline.rs:3676-3678`, `3674-3678`; `compile_sequence` includes only `is_active` lanes, `model.rs:2110-2145`). There are no touch/latch write modes in this build, so "identical across write modes" is N/A; volume/pan automation is track-level, so "follow clips on move/trim/delete" is N/A by design. Param-edit-vs-Read: for volume/pan the fader remains enabled while Read and only changes the fallback (`graph.rs:410-416`, `1344-1347`); the UI labels it "(Auto)" and the tooltip says "fallback". Audible no-op while dragging; P3-6. The CLAP parameter editor does not switch an active lane Off on edit — cross-lane lead, see §4.

**8.5 Mixer duplicate command.** Not wired; P2-4.

**8.6 Metering.** Decay/hold/clip math is consistent: peak decay τ=0.12 s, hold 1.2 s then τ=0.45 s (`mixer.rs:12-13, 41-78`), clip latch at ≥0.999 with click-to-clear and a global Clear Clip Lights (`1264-1266`, `174-187`). Track meters are fed per `telemetry.track_peaks` and pruned to live tracks (`123-139`, `153-154`); master is fed post-master peaks. `dt` is clamped 0-0.1 s (`main.rs:1299`), so a tab-away pause decays instead of sticking. Minor: clips latch at 0.999 while the transport LED latches at 1.0 (`main.rs:1261`), and meters for tracks deleted while the Mixer tab is hidden keep their latch until the mixer next draws; both polish-only. **Clean overall.**

**8.7 History memory.** 100 entries (`history.rs:11`); `Track` is copy-on-write (`model.rs:837`, test `history.rs` / model test at 3162), so each snapshot is cheap until an edited track is copied. A 100k-note edited clip at ~40 B/note is ~4 MB, ×100 = ~400 MB worst case; key-repeat (P3-3) accelerates filling. Realistic 5k-note clips (~200 KB) are fine. Reported as a scale risk, not a present bug.

#### Checklist 9 — per-frame work scaling with notes/tracks

- **Whole-project `compile_sequence` on every edit frame.** P2-1.
- **Quadratic selection work per frame.** P2-2.
- **Track inspector clones the entire discovered-plugin list every frame.** P3-6 (small but unbounded by plugin count).
- **Ghost notes** iterate every note of every overlapping clip when enabled (`piano_roll.rs:2584-2638`); default off; P3 note.
- **Mixer** per-frame work is O(tracks) (meter decay/push, any_solo, overhead measurement); no note-dependent work. Clean.
- **Status bar** recomputes the piano-roll selection string every frame (`status_bar.rs:220`, `piano_roll.rs:230-247`); part of P2-2.
- **Tests:** piano_roll 13 tests, mixer 3, clipboard 5, track_inspector 0. No test asserts the undo transaction for a note drag (only `Out.gesture_active/discrete_edited` booleans), no clipboard-overflow test, no mixer-shortcut/focus test, no inspector test. Gaps listed in §4/§5.

---

### 2. Findings (P0 → P3)

No P0 or P1 findings were substantiated in this lane. The findings below are P2/P3.

#### P2-1 — Every frame of a MIDI note/velocity drag rebuilds the entire project's sequence and swaps it into the engine

- **Where:** `crates/daw-ui/src/piano_roll.rs:1804-1812, 1824-1829, 1884-1891, 2434-2438`; `crates/daw-ui/src/main.rs:2431-2432`; `main.rs:717-720`; `crates/daw-core/src/model.rs:2058-2146`; `crates/daw-core/src/command.rs:106-145`.
- **Confidence:** Likely (complexity and call path are exact; no timing run, per read-only rules).
- **Reachable path:** drag a note (Moving/Resizing) or a velocity stem in the open clip → the drag branch calls `Project::move_note`/`resize_note`/`set_note_velocity` and sets `PianoRollOutput.sequence_dirty = true` → `main.rs:2431-2432` calls `sync_sequence_to_engine` → `Project::compile_sequence()` walks *every* track/clip/note, builds and sorts the event list, clones active automation point vectors, then `PreparedSequence::new` builds two `HashMap`s and an interval index (`command.rs:123-145`) and sends `Command::SwapPreparedSequence`.
- **Impact:** cost scales with the entire project, not the edited clip, and is paid on every snapped position/velocity change (with snap Off, essentially every pointer frame). For 16 tracks × 2,000 notes = 32,000 notes → 64,000 `NoteEvent`s (~2.5 MB) copied and sorted plus two hash maps and the interval index per drag frame. At 100k notes it is ~200k events (~8 MB)/frame. This is UI-thread work while the user is dragging; it competes with painting and can turn a large-session note edit into a slideshow, and it floods the UI→engine command ring with full sequence swaps.
- **Fix direction:** make drag-time note edits incremental. Options: (a) compile once at gesture start and on release, with a lightweight per-clip `UpdateClipNotes` command for the live drag; (b) coalesce/throttle `sync_sequence_to_engine` to e.g. 20-30 Hz during an active gesture and always flush on release; (c) at minimum skip the `SequenceNoteIndex` rebuild on drag-time swaps by reusing the index when only note starts/velocities changed in one clip. Verification: instrument `sync_sequence_to_engine` duration with a 5k/50k-note fixture and assert <4 ms/frame at 60 fps.

#### P2-2 — Large note selections are quadratic per frame in painting, selection summary and edit application

- **Where:**
  - Paint membership: `piano_roll.rs:2151` (`selected_notes.contains(&note.id)` inside the per-note paint loop) and `2507` (same in the velocity lane).
  - Status bar: `piano_roll.rs:230-247` (per-note `contains`, new `Vec<u8>` every frame), called every frame at `status_bar.rs:220/234-236`.
  - Edit application: `piano_roll.rs:1824-1829` and `1884-1891` call `Project::resize_note`/`move_note` once per selected note per drag frame; each call linearly scans the clip for the ID (`model.rs:1788-1789`, `1811-1812`). `delete_notes`/`transpose_notes`/legato/humanize/clipboard copy also use `Vec::contains` over the selection (`model.rs:1852, 1898, 1971, 2015`; `clipboard.rs:106`).
- **Confidence:** Likely (static complexity; no measurement).
- **Reachable path:** Ctrl+A on a long MIDI clip (or marquee-select thousands of notes), then play or drag. Every repaint runs the paint loops; every drag frame runs K `move_note`/`resize_note` calls.
- **Impact:** with a 5,000-note clip and all notes selected: paint grid 25M `u64` comparisons, velocity lane another 25M, status summary another 25M → ~75M comparisons per frame plus ~5,000 `format!` strings for AccessKit labels; conservatively tens of milliseconds per frame at 60 fps. Dragging adds 5,000 × 5,000 = 25M ID-scan comparisons per frame. With 20k notes it is unusable. A single-note selection is fine (linear), so this is a select-all/large-selection bug, not an everyday cost.
- **Fix direction:** maintain `selected_notes` as an ordered `HashSet<u64>` (plus a `Vec` for order), or build a membership map once per frame and pass it to paint/velocity/status. For drags, snapshot `(note_id, index)` pairs at gesture start and edit by index (or add a bulk `move_notes(&[(id, tick, pitch)])` API that does one pass). Cache the status summary string and rebuild it only when the selection/project changes.

#### P2-3 — New/Open/Demo/Recovery performed while the Mixer tab is active leaves `EditorFocus::Mixer` stale, disabling editor shortcuts

- **Where:** `crates/daw-ui/src/project_files.rs:232-265` (`replace_project` sets `bottom_tab` at 263, never `editor_focus`); `crates/daw-ui/src/main.rs:1376` (`previous_tab` captured at frame start), `2006-2012` (focus reset only when `previous_tab != bottom_tab`), `2513` (`show_file_workflows` runs after the central panel).
- **Confidence:** Verified (full call order read; no run).
- **Reachable path:** switch to the Mixer tab (editor_focus = Mixer), use File ▸ Open Project (or a New/Demo from a dirty project, or a recovery restore) from `project_files.rs:206-229/532-542/576-592`. The file picker/guard resolves at the end of a frame, so `replace_project` changes `bottom_tab` to `PianoRoll` *after* that frame's tab-change check. The next frame's `previous_tab` is already PianoRoll, so line 2006 sees no change and `editor_focus` stays `Mixer`.
- **Impact:** the app is on the Piano Roll tab but no editor owns shortcuts: Delete/Ctrl+A/Ctrl+C/X/V, Q, 1/2/3, note arrow nudges and the Arrangement's clip shortcuts all do nothing (`piano_roll.rs:875`, `timeline.rs:2632`), and the status bar shows no piano-roll selection summary. The Mixer itself is not even drawn. The user must click the Arrangement or Piano Roll to recover; until then it looks like the keyboard is dead.
- **Fix direction:** in `replace_project`, explicitly set `self.editor_focus = EditorFocus::Timeline` (or PianoRoll if a note editor should open) before/with `bottom_tab`. Add a regression test that replaces a project from the Mixer tab and asserts the focus is not `Mixer`. Also consider owning "the tab each editor belongs to" rather than comparing a one-frame-late `previous_tab`.

#### P2-4 — The mixer's context menu advertises Ctrl+Shift+D for Duplicate Track, but the chord is only handled when the Arrangement owns focus

- **Where:** `crates/daw-ui/src/mixer.rs:315-319` (menu item with `duplicate_track_shortcut` text); `crates/daw-ui/src/keyboard_input.rs:33-44` (only Ctrl+T is handled in the Mixer tab); `crates/daw-ui/src/timeline.rs:2635-2644` (`Ctrl+Shift+D` consumed only inside `owns_shortcuts = EditorFocus::Timeline`); `main.rs:1135` / `command_palette.rs:25` list it as a global shortcut.
- **Confidence:** Verified (no other consumer of the chord; grep shows only the timeline handler).
- **Reachable path:** Mixer tab → right-click a track title (the menu itself works) → read "Duplicate Track Ctrl+Shift+D" → press the advertised chord. Nothing happens; `bottom_tab == Mixer` means the timeline is not drawn and `handle_keyboard_input` has no Ctrl+Shift+D branch.
- **Impact:** an advertised command is dead exactly where it is advertised. Users conclude keyboard shortcuts are broken; they must use the menu or the palette.
- **Fix direction:** handle `(COMMAND|SHIFT, D)` in `handle_keyboard_input` when `bottom_tab == Mixer` (and ideally in the Piano Roll too), mirroring the Ctrl+T path: guard `!gesture_in_progress`, snapshot history, call `duplicate_track(selected_track_id, ui_time)`. Alternatively remove the shortcut text from the mixer menu and the palette. Test both tabs.

#### P2-5 — "Toggle volume automation" in the palette does not reveal its lane, and Read/Off state is defined differently by the lane chip and the inspector/mixer

- **Where:** `crates/daw-ui/src/command_palette.rs:30, 175, 200-204` (toggles `volume_automation.enabled` only); `crates/daw-ui/src/timeline.rs:1092-1111` (header A button uses `is_active` for `reading`, `automation_view` for `shown`), `3674-3678` (chip toggles `enabled`), `3865-3875` ("Clear … Automation" clears points but not `enabled`); `mixer.rs:544`, `track_inspector.rs:209` (`is_active`); `theme.rs:2043-2053` (`Slider::automation`/`live_value` exist but have no callers).
- **Confidence:** Verified.
- **Reachable path:** Palette (Ctrl+K) ▸ "Toggle volume automation" on a track whose Volume lane has no points (the initial state). `enabled` becomes true; `compile_sequence` treats the lane as inactive because `points.is_empty()` (`model.rs:2115-2120`); the inspector label stays "Volume", the mixer fader gets no (Auto) outline, the timeline A button stays unlit, and no lane opens. The command has no visible or audible effect. On a lane with points, Read toggles audibly, but the lane is still not revealed; if the user later uses the lane menu's "Clear Volume Automation", `enabled` stays true, so the lane chip still reads "Read" while inspector/mixer report no automation (`is_active` false).
- **Impact:** an advertised command appears broken on the default lane; the two UIs disagree about whether the track is in Read, so a user can believe automation is off while the lane chip says on (and the next drawn point immediately drives the track). This is the checklist's "Toggle volume automation revealing its lane" gap.
- **Fix direction:** route all Read/enable changes through one helper that (a) sets `enabled`, (b) inserts `(track_id, AutoParam::Volume)` into `timeline.automation_view` so the lane is visible, and (c) syncs the sequence. Use a single predicate (`enabled`, not `enabled && !points.is_empty()`) for the "(Auto)" indicators, or insert a first point at the playhead when enabling an empty lane. "Clear Volume Automation" should clear `enabled` too. Then wire `theme::Slider::automation/live_value` so the fader shows the automated level instead of a stale fallback.

#### P2-6 — Paste/duplicate arithmetic on untrusted tick values can overflow: panic in dev builds, clip shrink + out-of-bounds notes in release

- **Where:** `crates/daw-ui/src/clipboard.rs:336-360` (`end = tick.saturating_add(note.end_tick())` then `end.div_ceil(bar) * bar` at 356); `clipboard.rs:209` (`top + entry.track_offset`); `piano_roll.rs:1404` (duplicate offset `(end - start).div_ceil(step) * step`); `clipboard.rs:52-55` (decodes any clipboard text with the header; no value validation).
- **Confidence:** Verified for the arithmetic/call path; reachability requires crafted clipboard JSON or a hand-edited/imported project with extreme note ticks (not a normal OverDAW copy).
- **Reachable path:** copy a crafted `"OverDAW clipboard v2\n{...Notes...}"` string in another app (or have a project with a note start near `u64::MAX`), focus the piano roll, Ctrl+V. `paste_notes` computes `end` (saturating to `u64::MAX`), then `u64::MAX.div_ceil(3840) * 3840` exceeds `u64::MAX` by 3,584: debug build panics (dev profile has overflow checks); release wraps `new_length` to 3,584 ticks, so `resize_clip` shrinks a 3,840-tick (one 4/4 bar) clip to 3,584 instead of growing it; subsequent `add_note`s store starts near `u64::MAX`, which `compile_sequence` skips as out of bounds (`model.rs:2067-2069`). Result: the clip looks emptied and can be saved that way. A crafted `track_offset = usize::MAX` at `clipboard.rs:209` similarly panics in dev and wraps to an arbitrary track in release.
- **Impact:** remote-ish data (clipboard/JSON) can crash a debug build or silently corrupt the open project's clip lengths and note placement in release. Undo can recover, but saving first makes it persistent.
- **Fix direction:** validate decoded clipboard values (tick bounds, duration bounds, `track_offset < MAX_TRACKS`) at `decode`, and use `checked_*` on the length computation, e.g. `end.checked_add(bar - 1).map(|v| v / bar * bar)` with a `MAX_CLIP_TICKS` cap and a status error when out of range; use `saturating_add` for `top + track_offset` plus an explicit bound. Add a paste test with `start_tick = u64::MAX` and one with `track_offset = usize::MAX`.

---

#### P3-1 — Piano-roll auto-fit shrinks rows below legibility with no lower clamp

- **Where:** `piano_roll.rs:695-706` (line 703 `self.row_height = 15.0_f32.min(grid_viewport_h / padded_rows)`), manual zoom clamps at `1224` (10-26 px), and note rectangles derive from row height at `2791-2804`.
- **Confidence:** Verified by arithmetic.
- **Reachable path:** open/import a clip with a wide pitch range (or resize the window small / use 150% UI scaling with the keyboard panel open). Example: `grid_viewport_h = 150 px`, notes C1-C7 = 72 semitones, `padded_rows = 75` → `row_height = 2.0 px`; note rects are `max(row-1, row*0.8) = 1.6 px` tall and take the `< 5 px` solid-fill branch (`piano_roll.rs:2182-2185`), so pitches/velocities are unreadable and adjacent rows overlap for hit testing (`find_note_hit`, 2806-2825).
- **Impact:** on a small window or a wide-range MIDI clip, the piano roll opens with near-invisible rows; users must find the "Fit" button (which resets to 15 px) or Ctrl+Shift+wheel (clamped 10-26) to recover. Layout polish, not data loss.
- **Fix direction:** clamp auto-fit to `10.0..=15.0` (same as manual row zoom) and let the vertical scroll area show the overflow; or only auto-fit when `high-low <= ~40` semitones. Add a test at 150 px grid height asserting `row_height >= 10.0`.

#### P3-2 — Typed value boxes apply every keystroke (audible jumps, one undo step per keystroke), and the mixer disagrees with the inspector on coalescing

- **Where:** `piano_roll.rs:1058-1148` (bare `DragValue`s for pitch/start/length/bar/beat/tick/velocity) and `1165-1181`; `mixer.rs:590-628` (dB box), `448-480` (pan), `1391-1403` (`db_drag_value`), `1418-1424` (`pan_drag_value`), `97-107` (`track_continuous_undo`); `track_inspector.rs:230-254` + `main.rs:2717-2729` (`track_slider_undo` coalesces while a text edit is focused).
- **Confidence:** Verified (egui 0.38 `DragValue` default `update_while_editing = true`: `egui-0.38.0/src/widgets/value_format.rs:42-56`, applied at `drag_value.rs:578-595`).
- **Reachable path:** click a value box (e.g., velocity), select the text, type `120`. The valid prefixes update the model as you type: velocity becomes 1, then 12, then 120; each frame has a Key/Text event so `frame_before` is cloned and `discrete_edited` records a separate undo entry, and the piano roll sends a sequence swap each time (`piano_roll.rs:1179-1180`). In the mixer, typing `-12.5` dB produces up to four `Command::SetTrackVolume` sends and four undo entries; the inspector's volume field produces one coalesced entry because `track_slider_undo` sees `text_edit_focused()`.
- **Impact:** audible level/velocity jumps while typing during playback; Ctrl+Z walks back one digit at a time in the mixer/piano roll but one value in the inspector. A 100-entry history can be consumed by a few typed values.
- **Fix direction:** call `.update_while_editing(false)` on these value boxes (apply on Enter/blur), and/or give the mixer/inspector/piano-roll a shared text-entry gesture helper so the whole typing session is one undo step and one engine command per committed value. Add a test that types a multi-character value and asserts one undo entry and one command.

#### P3-3 — Key-repeat on note nudges/sliders records one undo entry per repeat and can flush the 100-step history

- **Where:** `piano_roll.rs:890-936` (arrow nudge uses `input_mut(consume_key)`); `theme.rs:2148-2171` (focused slider uses `consume_key`); `main.rs:2734-2767`; `history.rs:11` (capacity 100).
- **Confidence:** Verified (egui `consume_key` "Includes key-repeat events": `egui-0.38.0/src/input_state/mod.rs:734-744`).
- **Reachable path:** select notes and hold ArrowUp/Right for ~2 s at the OS repeat rate; or Tab-focus a fader and hold Shift+Arrow. Every repeat frame is a new `frame_before` snapshot + `discrete_edited`, so ~30-60 entries are pushed. Holding Ctrl+Z likewise repeats app undo (the global handler also uses `consume_key`), compounding it.
- **Impact:** holding an arrow for a few seconds evicts earlier edits from the 100-entry history (data-loss-adjacent annoyance); undo labels become a wall of tiny steps.
- **Fix direction:** coalesce repeated nudges while the key is down: start a gesture on the first press, update values on repeats, end the gesture on the first frame with no arrow key down (or use `count_and_consume_key` with a step multiplier and one snapshot per frame but a `gesture_active` flag). Ignore `repeat: true` for discrete commands like tool selection/delete; for nudges, treat a repeat burst as one entry.

#### P3-4 — Piano-roll shortcuts are taken before a keyboard-focused late-drawn CLAP parameter slider can use arrows (and Delete/Q can hit notes while the slider is focused)

- **Where:** `piano_roll.rs:875-971` (the guard only excludes `text_edit_focused`, not a focused non-text widget; arrows at 900, Delete at 938, Q at 950); `main.rs:2495-2497` (CLAP editor window is drawn after the central panel); `clap_ui.rs:643-658` (parameter sliders).
- **Confidence:** Verified for call order/guards; reachability requires Tab-focusing a CLAP slider (clicking a `theme::Slider` does not request keyboard focus — only DragValue/TextEdit do; see `egui-0.38.0/src/widgets/drag_value.rs:647`, `text_edit/builder.rs:897/942`, and `theme::Slider`'s `allocate_exact_size` with no focus request).
- **Reachable path:** open a CLAP instrument's Parameters window from the inspector, Tab to a slider, press ArrowUp. Because the piano roll drew earlier in the frame and consumes ArrowUp whenever `EditorFocus::PianoRoll` and a note selection exists (`piano_roll.rs:891-900`), the slider never receives the key and the selected notes move instead. Delete/Q behave the same way (note deletion/quantize instead of the focused widget's action). A focused *text edit* in the CLAP window is protected, so this is specifically the non-text slider case.
- **Impact:** keyboard parameter editing is dead while a piano-roll selection exists, and the keys silently edit the wrong thing (notes) — confusing and destructive-ish, though undoable. This is checklist 7's "focused control first" requirement.
- **Fix direction:** gate pane shortcuts on there being no other keyboard-focused widget (e.g., check `ctx.memory(|m| m.focused())` is none/this pane's widgets), or dispatch editor shortcuts after all windows have had a chance to consume keys, or centralize key routing in a single focused-control-first `route_keys` (the skill's intended `route_escape` pattern). At minimum, skip the piano-roll nudge/delete/Q branch when a CLAP window is open and has keyboard focus.

#### P3-5 — Inspector track-name rename ignores Escape and can commit a blank/raw name if the track changes mid-edit

- **Where:** `track_inspector.rs:151-168` (TextEdit binds `track.name` directly; only `lost_focus` trims/normalizes, no Escape check); contrast `mixer.rs:347-370` (draft + explicit Escape cancel) and `timeline.rs:2780-2841` (draft + Escape).
- **Confidence:** Verified by code; escape behavior cross-checked against egui TextEdit, which does not itself cancel on Escape (`egui-0.38.0/src/widgets/text_edit/builder.rs` has no Escape handler; egui's DragValue does check Escape at `drag_value.rs:545-560`, TextEdit does not).
- **Reachable path:** click the track name in the inspector, clear it (or edit it), press Escape. `handle_keyboard_input` early-returns because a text edit is focused, so no global action; the inspector has no Escape branch, so the field keeps focus and nothing is cancelled. Alternatively, clear the name and click a different track header: the old TextEdit disappears, `lost_focus()` never runs for that widget, and the empty/raw name stays in `project` (undoable, but visible). Normal blur paths do normalize (`159-167`).
- **Impact:** Escape does not behave like the other rename surfaces, and a track can end up with an empty name for the session (the saved project keeps it; only a reload sanitizes? `sanitized` does not fix names). Low-frequency polish.
- **Fix direction:** edit a local `draft` string, apply on Enter/blur, restore on Escape (mirror the mixer's inline rename), and/or handle Escape explicitly. Add a test for empty-name blur and Escape cancel.

#### P3-6 — Automation-aware fader plumbing exists but is unused; mixer/inspector faders show the fallback value while Read drives the audible level

- **Where:** `theme.rs:2043-2053` (`Slider::automation`, `Slider::live_value`), `theme.rs:2115-2278` (rendering supports tint + live marker); no callers in `mixer.rs`/`track_inspector.rs` (grep `\.automation(`/`\.live_value(` returns none); `mixer.rs:544-559`, `track_inspector.rs:209-249` paint their own outlines instead.
- **Confidence:** Verified (dead API + state math).
- **Reachable path:** enable a Volume lane with points in Read and play. `graph.rs:410-416` applies `lane.volume` at the delayed playhead tick every block; the mixer fader and inspector slider still show `track.volume` (the fallback), so the fader sits still while the level changes. Dragging it changes only the fallback (`graph.rs:1344-1347`) and has no audible effect; the tooltip says so but only on hover.
- **Impact:** users cannot see where automation has the fader, and a drag feels broken during playback. This is the "param edit vs Read lane" answer for volume/pan.
- **Fix direction:** either use `Slider::automation(Some(...)).live_value(Some(lane.value_at(playhead)))` with a marker/locked style while Read is active, or disable the fader (or label it loudly as fallback). Remove the dead API if the design is to keep faders manual.

#### P3-7 — Small wiring/doc/tech-debt items in this lane

- **Where:** `piano_roll.rs:38` (`open_shortcuts` is never assigned; only read at `main.rs:2413`); `main.rs:1156-1166` lists Q under "Editing (both editors)" but `timeline.rs` has no Q handler; `piano_roll.rs:1444-1458` paste-extension undo label is "Add Notes" (not "Paste/Extend Clip"); notes menu/paste status is fine otherwise.
- **Confidence:** Verified.
- **Impact:** dead field and a misleading shortcut list line; no functional damage. Low-value cleanup.
- **Fix direction:** remove or wire the Help output (a toolbar Help button that sets `open_shortcuts = true`), change the shortcut heading to "Piano Roll editing" or add arrangement Q behavior, and extend `describe_change` to name paste/extension if labels matter.

---

### 3. Clean areas (explicitly checked)

- **Piano-roll undo transactions:** every note/velocity/quantize/transpose/legato/humanize/duplicate/paste/cut/delete/clear path sets `gesture_active` or `discrete_edited` in the same frame, and `commit_frame_undo` records/ends exactly one entry; release frames do not double-record (`main.rs:2734-2763`). Tested arithmetic/velocity helpers are clean (`piano_roll.rs:2987-3018`).
- **Velocity lane math:** 0..1 normalized → 1..127 (`piano_roll.rs:2450`, `2576`), selection preference in `velocity_ramp` is correct and unit-tested; out-of-bounds stems render gray.
- **Clipboard target logic:** paste/duplicate/move avoid return and frozen tracks, clamp group starts at zero, keep group shape, and are covered by tests (`clipboard.rs:192-312`, `469-541`).
- **Mixer fader/pan/send undo gestures:** all use the shared continuous/discrete helper; double-click reset paths also mark a discrete edit (`mixer.rs:442-480, 556-580, 618-628, 706-730, 918-961, 996-1067`).
- **Inspector per-control undo:** volume/pan/gain/ADSR/filter/sends all call `track_slider_undo`; Frozen tracks bail out before any editor is shown (`track_inspector.rs:67-80`); instrument swap drops only slot-0 param lanes and syncs both CLAP and sequence (`385-397`, `659-662`).
- **Mixer metering:** decay/hold/latch/clear logic is coherent and cheap; `dt` is clamped (`main.rs:1299`). No per-note/per-frame work in the mixer.
- **Mixer layout:** measured per-strip overhead prevents clipped bottom controls; master strip scrolls; compact mode keeps M/S aligned on returns; no hover-only neighbour shifts in this file.
- **Panic surfaces:** no reachable `unwrap`/`expect` outside tests in these four files; the two `clip.notes[index]` sites are guarded by non-empty checks and a fixed index within the same closure (`piano_roll.rs:1002-1049`); clipboard indexes are derived from valid positions.
- **Focus on open/double-click:** `open_clip_editor` → `EditorFocus::PianoRoll` (`main.rs:2075-2078`); heading clicks set focus; new/opened demo projects reset tab to PianoRoll (the stale-focus case is only the Mixer-tab deferred-replace path, P2-3).
- **Frozen-track edit guards:** freeze clears the selected clip if it belongs to the frozen track (`track_render.rs:219-222`), so the piano roll cannot be left editing a frozen clip through the normal path.

### 4. Leads not yet traced (hypotheses)

1. **CLAP param edit vs an active Read lane** (clap_ui/graph, outside this lane): the CLAP parameter slider is not disabled or switched Off when its lane is active (`clap_ui.rs:596-663`); `graph.rs:418-448` re-sends automation on change. Because `param_sent` skips an unchanged automation value (`439-441`), a UI edit during a flat segment may persist until the curve moves, then be overwritten. Needs a manual/CLAP-plugin run; could be a P2 for the clap lane.
2. **Arrangement paste into a frozen/return selected track**: `clipboard.rs:198-203` returns empty for a frozen top track; I did not trace the timeline's status feedback for that empty result. Likely a silent no-op; low.
3. **Huge pasted clip lengths vs egui canvas**: `piano_roll.rs:650-654` computes `canvas_width` from `display_ticks`; a corrupted clip length near `u64` would saturate the f32 and allocate an extreme scroll content. Secondary to P2-6; needs a manual run.
4. **MIDI import creating extreme note starts**: I did not read `midi.rs`; if deltas can produce `u64`-scale starts, P2-6's duplicate path is reachable without a crafted clipboard.
5. **Stale meter latches** for tracks deleted while the Mixer tab is hidden: `mixer.rs:153-158` prunes only when `ui` is called; `any_clipped` may show a Clear row for a dead track next time. Cosmetic.
6. **Undo snapshot budget**: `Shared<Track>` COW keeps idle snapshots cheap, but a single huge edited track is copied per snapshot (`model.rs:837`, history capacity 100). A 100k-note track ≈ 400 MB worst case; measure with a generated fixture before treating it as a finding.
7. **Selection ids after undo**: `selected_notes` is not part of history; after undoing an add, a stale id can make Copy/Delete no-ops or a menu report "already on the grid". No alias to a different live note found; low.
8. **`track_inspector.rs` per-frame plugin clone** is P3-6 above (discovered-plugin list cloned at line 98-104); if the CLAP scanner ever returns thousands of entries this becomes measurable.

### 5. Unknowns needing a device, ear, or manual DAW run

- Whether per-frame full-sequence swaps during a drag cause an audible glitch/dropout on a real device; static analysis only shows the UI cost and queue traffic (P2-1).
- Actual frame time for 5k/50k-note clips with a large selection (P2-2) — no build/run permitted here.
- Debug-vs-release behavior of the clipboard overflow; I proved the arithmetic but did not execute it (P2-6).
- Whether a Tab-focused CLAP slider can be reached in practice (focus order/window layer) and whether arrows are visibly stolen (P3-4).
- 125%/150% DPI and ~960×600 visual checks for the auto-fit row collapse, mixer strip widths, and inspector compact window (P3-1 and layout claims).
- Audible per-keystroke value jumps and meter/peak-hold feel (P3-2, metering).
- Fader taper/unity-mark accuracy and meter ballistics by ear (not measured).
- OS key-repeat rate and whether holding an arrow for a realistic time actually exhausts the 100-entry history quickly enough to matter (P3-3).

### 6. Top 3 risks in this lane

1. **P2-1** — Full-project `compile_sequence` + `PreparedSequence` rebuild per drag frame: the dominant scaling risk for large MIDI sessions and the hardest to notice in small tests.
2. **P2-2** — Quadratic selection work in paint/status/edit: select-all on a long clip turns the piano roll into a slideshow, and the same `Vec::contains` pattern is reused in core note APIs.
3. **P2-3** — Stale `EditorFocus::Mixer` after Open/Demo/Recovery from the Mixer tab: the keyboard silently loses its editor and several shortcuts stop working until the user clicks a pane.

**Subsystem verdict:** the editors' undo/clipboard-target logic is genuinely solid (every mutation path is covered and engine state is re-synced after undo), and the mixer's layout/metering is careful. The remaining work is scale (P2-1/2), a couple of focus/wiring gaps (P2-3/4/5), and clipboard input hardening (P2-6); no P0/P1 was found in these four files.

---

#### Post-draft cross-check against the other audit artifacts

Read after the findings above were formed. The parent notes independently list the dead Ctrl+Shift+D and the palette-lane gap, and the stale `EditorFocus::Mixer` after `replace_project`; those three agree with P2-3/4/5. The parent's "piano_roll per-frame all-note paint" corresponds to P2-2; its "arrow keys on a focused slider" is narrowed here to the late-drawn CLAP window (P3-4) because clicking `theme::Slider` does not itself focus it. The clipboard overflow (P2-6) and the per-keystroke undo granularity (P3-2) were not in the parent notes; both are read directly from this tree.

## Agent A9 — UI app lifecycle, recording & project files

- **Agent:** A9
- **Lane:** `crates/daw-ui/src/{main,project_files,recording,transport,engine_commands,app_settings,audio_settings,command_palette,keyboard_input,status_bar,midi_input}.rs`
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`polish/m3-ui-followups`; lane files match HEAD — the working tree only has untracked audit/skill files)
- **Date:** 2026-12-08
- **Method:** Independent read of the source from line 1 to the last line for every lane file. No prior `DEEP_ANALYSIS-*.md` was opened before the findings below were formed. Every finding was traced through the actual call path; supporting reads into `daw-core` and `daw-engine` are listed below.

### Files read

Lane files, read in full:

| File | Lines |
| --- | ---: |
| `crates/daw-ui/src/main.rs` | 3024 |
| `crates/daw-ui/src/project_files.rs` | 1264 |
| `crates/daw-ui/src/recording.rs` | 986 |
| `crates/daw-ui/src/transport.rs` | 1212 |
| `crates/daw-ui/src/engine_commands.rs` | 212 |
| `crates/daw-ui/src/app_settings.rs` | 167 |
| `crates/daw-ui/src/audio_settings.rs` | 254 |
| `crates/daw-ui/src/command_palette.rs` | 242 |
| `crates/daw-ui/src/keyboard_input.rs` | 339 |
| `crates/daw-ui/src/status_bar.rs` | 367 |
| `crates/daw-ui/src/midi_input.rs` | 65 |

Config: `crates/daw-ui/Cargo.toml`, root `Cargo.toml`.

Supporting call-path reads (ranges, not primary scope): `daw-core/src/{model,file_io,history,time,command}.rs`, `daw-engine/src/{audio_input,export,host,graph,metronome}.rs`, `daw-ui/src/{media,clap_sync,clap_ui,track_render,clip_process,plugin_worker,mixer,timeline,piano_roll,clipboard}.rs`, and `eframe-0.38.0/src/{epi,native/epi_integration,native/run}.rs`, `egui-0.38.0/src/context.rs` (to confirm `logic`/`ui` pass semantics and multi-pass behavior).

---

### 1. Coverage against the checklists

#### Checklist 4 — recording, export, file safety

**4.1 Atomicity of user-data writes — PARTIAL.**
- Project save, MIDI export, WAV export, recovery snapshot and settings all stage-then-commit:
  `project_files.rs:301` → `Project::save_to_file_with_overwrite` (`model.rs:1215`) → `write_atomically`; MIDI at `project_files.rs:726-732`; WAV at `export.rs:377`/`:423-424` (`AtomicFile`, destination re-validated immediately before `commit`); recovery at `project_files.rs:404`; settings at `app_settings.rs:122-123`. `AtomicFile::commit` uses `persist_noclobber` when overwrite is false (`file_io.rs:29-37`), so the overwrite decision is enforced at rename time, not only by the earlier `path.exists()` check. **Clean.**
- Recorded takes are the exception: `write_recording_wav` is `hound::WavWriter::create` in place (`audio_input.rs:388-407`), i.e. truncate-then-write, not atomic, and a failed take is not retryable (finding **A9-2**).

**4.2 Take lifecycle — count-in, cancel, failed take — PARTIAL.**
- Starting a take: `recording.rs:284-389`. Audio input is opened and drained before the session starts; the take is stereo f32 in memory.
- Count-in cancel via the Record button, Stop button, Space, or the palette all route through `finish_recording` and hit the `CountIn` branch: `Command::CancelCountIn` + status + `return false` (`recording.rs:406-415`), with the `AudioTake` dropped and never written. Verified no clip/WAV is created on these paths. **Clean for those paths.** Escape does *not* cancel a count-in (Escape is “Release all notes”, `keyboard_input.rs:68-70`); that is a polish gap only, since Record/Stop/Space are available.
- Failed-take discard: there is no user-facing “discard take” path at all (`finish_recording` is only ever called with `commit = true`; grep of all callers). The `commit = false` branch is dead code. N/A for “clears only the take”.
- Failed *write*: the captured audio is dropped and there is no retry (finding **A9-2**).

**4.3 Guards on every project-replacing/close path — FAIL for live recordings.**
All replacement paths are centralized in `request_project_action` (`project_files.rs:197-204`): File > New (`main.rs:1425-1429`), Open Recent (`main.rs:1439-1444`), Open Demo (`main.rs:1451-1455`, empty-state button `main.rs:2374-2377`, palette `command_palette.rs:228`), drag-drop JSON (`project_files.rs:459-461`), native Open (`project_files.rs:720`), and window close (`project_files.rs:326-340`). The guard correctly covers `is_dirty` and `gesture_in_progress`, and the Save-then-continue flow is atomic-ish (`project_files.rs:311-313`; test at `:1234`). **It never checks `recording.session`** (finding **A9-1**). The only place that considers the recording session is track deletion (`main.rs:2126-2129`) and track render (`track_render.rs:94-102`).

**4.4 Project-media identity — CLEAN.**
Save/export destinations are compared by real file identity (`file_io.rs:47-55`) and media are protected at both start and commit (`project_files.rs:1153-1181`, `export.rs:267`, `:423`). Relink replaces every clip whose `file_path` equals the previous path (`media.rs:270-290`) and drops stale decode failures via `clear_missing_export_error` (`project_files.rs:188-195`). Imported/recorded media paths are absolute in memory; relative paths are only used on disk.

**4.5 Export watchdog / progress — FAIL.**
The render worker is spawned with `timeout = None` (`plugin_worker.rs:180`) and the parent only checks `cancel`; there is no idle/deadline watchdog and no heartbeat. The UI shows only a spinner (`project_files.rs:925-941`), no frame/percentage progress. While the export is running, the window-close path is *blocked every frame* and tells the user to wait (`project_files.rs:331-339`) — combined, a plugin that hangs in the render subprocess makes the export never finish and the app's X button do nothing until the user finds the dialog's Cancel. Finding **A9-5**.

**4.6 Backend honesty / device invalidation — MOSTLY CLEAN, two P3 issues.**
`AudioHost::start` does not silently fall back: a missing device is `DeviceNotFound` (`host.rs:157-176`), and on success the app stores the *actual* host id and device name (`main.rs:656-658`); the status bar and settings window show them (`status_bar.rs:164-174`, `audio_settings.rs:106-108`). Output device lists are refreshed when the backend opens (`main.rs:658`). Device/backend changes route through `start_audio_device` → `end_recording_for_engine_restart` (`recording.rs:202-227`), so a live take is committed before the stream is replaced (but see A9-1 for close/replace). Gaps: the input-device list is not invalidated on backend change (`inputs_listed` latch, `audio_settings.rs:112-116`), closing the window with the toolbar toggle leaves `input_testing` on (`main.rs:1774-1777` vs `audio_settings.rs:249-252`), and Escape does not close the window (finding **A9-7**).

#### Checklist 5 — persistence and file formats

**5.1 Schema evolution / limits on load — CLEAN.** `Project::from_json` → `sanitized()` (`model.rs:1204-1226`, `:970-1195`) truncates to `MAX_TRACKS`/`MAX_TRACK_EFFECTS`/`MAX_PARAM_LANES`/`MAX_RETURNS`, clamps BPM (`clamp_bpm`), normalizes tempo points, repairs duplicate ids, clamps audio clip fields, prunes sends/automation. New fields use `#[serde(default)]` on `Project`/`Track`; serde ignores unknown fields (no `deny_unknown_fields`). Old-project tests exist (`model.rs:3144`, `:499`).

**5.2 Torn/hand-edited JSON — CLEAN.** `load_from_file` returns an error; `apply_project_action` sets `Open failed: …` and never replaces the current project (`project_files.rs:216-224`). No half-loaded state.

**5.3 Recovery snapshots — PARTIAL.** Discovery, locking and atomic writing are well done (`project_files.rs:119-185`, `:379-447`): only lock-free session snapshots are offered, the snapshot is written off-thread atomically, and `clear_recovery` joins the writer. Gaps: the dialog does not identify the project or snapshot time (`project_files.rs:555-575`), only the *newest* snapshot is offered (`:152-168`), and older snapshots are never cleaned up (finding **A9-4**); a corrupt snapshot is left on disk and re-offered forever (`:580-609`).

**5.4 Relative vs absolute media paths — CLEAN with one caveat.** Saves relativize media/plugin paths that live under the save folder (`project_files.rs:278-299`); opens resolve them against the project folder (`:1122-1151`), with a cwd fallback if the project-relative file is absent (`:1128-1132`) — see lead L4. Save-As to a different folder keeps absolute references (no media collection); that is a stated design limitation, not a bug.

**5.5 Missing media — CLEAN.** Decode failures are cached per path (`audio_cache.cached_failure`) and surfaced in the clip inspector (`main.rs:2261-2286`), File > Missing Media (`project_files.rs:1013-1052`), and the export error’s per-item Locate buttons (`project_files.rs:952-990`). Relink is undoable (`media.rs:269-289`). The error is not surfaced until an attempt fails, which is expected.

#### Checklist 7 — UI behaviour

**7.1 Focus ownership — ONE BUG.** Tab switching sets `editor_focus` only when the tab actually changes within a frame (`main.rs:2006-2012`), and `replace_project` does not set `editor_focus` (`project_files.rs:232-265`). Replacements that happen *after* the central panel (native Open, drag-drop JSON, guard “Don’t Save”, recovery restore) therefore leave the focus on `Mixer` while the UI shows the Arrangement/Piano Roll. Both editors gate their keyboard handling on focus (`timeline.rs:2631-2634`, `piano_roll.rs:875-878`), so Delete/arrows/clipboard/split are dead until the user clicks a pane. Finding **A9-3**. `sync_selection_bounds` handles selection; focus is the missing piece.

**7.2 Escape order — MOSTLY CLEAN, one gap.** The save guard and recovery dialog are `egui::Modal`s and `blocks_editor_keys()` prevents editor handlers from running (`project_files.rs:62-73`; `keyboard_input.rs:10-17`; `draw_command_palette` sets the same block). The palette closes via `modal.should_close()`. The shortcuts window explicitly handles Escape (`main.rs:1230-1232`). The Audio & MIDI Settings and Export windows do not close on Escape, and while they are open Escape is swallowed by the “dialog open” gate (finding **A9-7**/A9-6). Escape during a count-in does not cancel it (minor).

**7.3 Hover/layout stability — OUT OF LANE (timeline/mixer owners), transport clean.** The transport’s record/options geometry is pinned by an accesskit test for count-in/recording states at 800×480 (`transport.rs:1080-1155`); the master row wraps rather than overlapping (`transport.rs:704-710`). I did not re-audit the track header hover behavior.

**7.4 Small-window dialogs — CLEAN.** All floating windows in my lane use a vertical `ScrollArea` with a `max_height` tied to `content_rect()` and fit at the 800×480 minimum: Export (`project_files.rs:792-800`), Audio & MIDI Settings (`audio_settings.rs:19-29`), Shortcuts (`main.rs:1192-1201`), Command Palette (`command_palette.rs:63-96`), Missing Media (`project_files.rs:1027-1051`), guard (`project_files.rs:507-531`), recovery (`project_files.rs:555-575`).

**7.5 Advertised shortcuts / palette parity — SEVERAL GAPS.**
Wired and verified: Space, Ctrl+Z/Ctrl+Shift+Z/Ctrl+Y, Ctrl+S, Esc, F1, Ctrl+K, Ctrl+T (Arrangement `timeline.rs:402-406`; Mixer `keyboard_input.rs:33-44`), Ctrl+Shift+D in the Arrangement when `editor_focus == Timeline` (`timeline.rs:2636-2643`). Gaps: Ctrl+Shift+D is advertised by the Mixer’s own track context menu (`mixer.rs:316-319`) but no handler exists in the Mixer tab (timeline isn’t drawn there and `keyboard_input.rs` doesn’t handle it); the palette has no New Project, Save As, Open Recent, or Missing Media; the palette/transport still say “Record MIDI” when Audio In is selected; “Toggle volume automation” flips Read/Off without revealing the lane. Finding **A9-8**.

**7.6 Modal correctness — CLEAN for the guard; over-broad elsewhere.** The save-changes modal cannot be bypassed by the editor shortcuts (the same `blocks_editor_keys` gate), and the palette/recovery modals set the same flag. F1 is a raw key read in the menu bar and can still open the Shortcuts window behind a modal (cosmetic). Conversely, non-modal windows (Export, Missing Media) block *all* editor keys while open — finding **A9-6**.

#### Checklist 8 — undo, clipboard, automation

**8.1 Undo/redo during recording — FAIL.** `perform_undo`/`perform_redo`/`jump_history` do not consider `recording.session` (`main.rs:881-936`). Undo can restore a project in which the recording track no longer exists (or is frozen, or the ids were reused); the take then fails to commit silently (finding **A9-3b** below, numbered **A9-2b**). The rest of undo routing (engine sync, plugin state snapshots, dirty state) is sound: `perform_undo` snapshots plugin state before undo (`main.rs:883`), `history.undo` restores the live transport (`history.rs:100-114`), and `sync_project_to_engine` re-syncs tracks/sequence/audio/CLAP (`main.rs:795-868`).

**8.2 Save mid-gesture — ONE BUG.** `finish_save` sets `gesture_in_progress = false` without calling `history.end_gesture` (`project_files.rs:303-309`). If Ctrl+S lands on the frame a drag is released, `gesture_start` stays set; the next drag’s `begin_gesture` is a no-op and its `end_gesture` commits the older snapshot, merging two drags into one undo step (finding **A9-9**).

**8.3 Every mutation through history — MOSTLY CLEAN.** Timeline/mixer/inspector/transport/clipboard edits set `gesture_active`/`discrete_edited` and flow through `commit_frame_undo` (`main.rs:2734-2767`); imports, renders, clip processing, and CLAP edits record their own snapshots (`media.rs:253/288`, `track_render.rs:261`, `clip_process.rs:222`, `clap_ui.rs:749-752`). One small exception: `start_recording` auto-arms the active track (`recording.rs:294-300`) without marking dirty or recording a step; it is picked up only if a later take finishes or another edit updates dirty state.

**8.4 History bounds — CLEAN by construction.** 100 snapshots (`history.rs:11`), `Project` clones share `Arc<Track>` and `Arc<[u8]>` plugin state, so snapshots are cheap until a track is mutated. No measured perf issue at realistic sizes; no finding.

---

### 2. Findings (P0 → P3)

P0: **none found in this lane.** There is no reachable panic in these files (the few `unwrap`s are guarded: `main.rs:2702` is protected by all three `MAX_TRACKS` checks; `project_files.rs:682` is guarded by the `Some(picker)` branch), all durable writes except the take are atomic, and no real-time code lives here.

#### A9-1 — P1 — A live recording is invisible to every close/replace guard, so the take is silently discarded

**Where:** `project_files.rs:197-204` (`request_project_action`), `:225-228` (`ProjectAction::Close`), `:232-265` (`replace_project`, `recording.session = None` at `:253`), `:326-340` (window-close guard); `main.rs:242-256` (`Drop`); `recording.rs:32-37`, `:391-421`.

**Confidence:** Verified (every path read end-to-end).

**Reachable path:** Start a take on a clean project (the default track is already armed — `model.rs:1326` — so `start_recording` does not even change project state). During the take:
1. **Window X**: `poll_file_jobs` cancels close only when `is_dirty || gesture_in_progress || export.is_running()` (`project_files.rs:328`). A live take is none of those, so eframe closes; `Drop` stops the host and drops `recording.session`, whose `AudioTake.samples`/MIDI notes are the only copy. No prompt, no WAV.
2. **File > New / Open / Open Recent / Open Demo / drag-drop JSON** (`main.rs:1425-1455`, `:2374-2377`, `project_files.rs:459-461`): `request_project_action` sees a clean project and calls `replace_project`, which sets `recording.session = None` and drops the take. No status message.
3. **Dirty project**: the guard appears, but “Save” saves `self.project` — which never contains the take — and then `apply_project_action` replaces the project. The user is told “Saved …”, then the take disappears.
4. **Count-in** is also abandoned this way (no take yet, so only the count-in is lost).

The only lifecycle code that checks the recording session is track deletion (`main.rs:2126-2129`) and track rendering (`track_render.rs:94-102`); the device-restart path does the right thing by committing the take first (`recording.rs:202-227`).

**Impact:** The entire performance is lost with no prompt, after an action as ordinary as closing the window or opening another project. For a 30-minute audio take this is the whole recording; for MIDI it is every captured note. The dirty-at-close variant is arguably worse because “Save succeeded” gives false assurance.

**Fix direction:** Make “there is a live take” a first-class guard state: in `request_project_action` and the close check, treat `recording.session.is_some()` like dirty; on close/replace, either commit the take (call `end_recording_for_engine_restart`) or show a “Stop recording and keep/discard the take?” prompt. Never let `replace_project`/`Drop` drop a non-empty `RecordSession` without an explicit decision. Add tests that simulate a session and assert close/New/Open refuse or commit.

#### A9-2 — P2 — Take durability: RAM-only buffer, non-atomic write, no retry

**Where:** `recording.rs:40-48` (`AudioTake { samples: Vec<f32> }`), `:338-343`, `:590` (`drain_into`), `:617-680` (`finish_audio_take`), `:673-680` (write failure); `audio_input.rs:388-407` (`write_stereo_wav` = `WavWriter::create`); `audio_input.rs:14-20` (4-second input ring).

**Confidence:** Verified for the buffering and write path; Likely for the crash/kill consequence (not executed).

**Reachable path:** Record audio. Samples accumulate only in `take.samples`; nothing is written until `finish_audio_take`. A process kill, power loss, panic, or OOM loses the whole take. At 48 kHz stereo f32 the buffer grows 384 KB/s → 23 MB/min → **1.38 GB/hour**, unbounded, on top of a full decoded copy made by `recording_to_decoded` at finish (`:681`). If the write fails (disk full, read-only project folder, permission), `write_recording_wav` has already truncated/created the destination and the function returns `false` after dropping `samples`; there is no retry and the UI only shows “Could not save the recording”. A partial WAV remains in the recordings folder with no clip pointing at it. The same `hound` in-place write is used by clip processing (`clip_process.rs:107`), where the path is a temp file, so the user-data risk is the take path.

**Impact:** A failed save loses the same take twice (audio in RAM and no retry). A crash loses the take entirely. Long takes can exhaust memory. This also explains why A9-1 cannot simply “keep the take” on close.

**Fix direction:** Stream the take to a staging file in `recordings_dir` as it is captured (write chunks from `capture_audio_input`), finalize/rename atomically at finish (`AtomicFile` or temp + `persist`), and only then add the clip. Keep the in-memory copy optional for the waveform. On write error, keep the staging file and offer Retry/Discard. Add a test for write failure leaving any earlier destination intact.

#### A9-3 — P2 — Undo/redo/history-jump during a take can silently destroy the take

**Where:** `main.rs:881-936` (`perform_undo`, `perform_redo`, `jump_history`); `recording.rs:391-421`, `:452-476` (MIDI), `:690-698` (audio); `model.rs:1597-1618`, `:1675-1701`.

**Confidence:** Verified.

**Reachable path:** Two track-level edits are in history (e.g. add track 2, then arm it). Start recording on track 2. Press Ctrl+Z twice (or Edit > History > an older step, or palette “Undo”) while the take runs. The second undo removes track 2. The recording session keeps `track_id = 2`; at Stop/Space/Record, `finish_recording`:
- MIDI: `self.project.add_clip(track_id, …)` returns `None` because the track is gone → `return false` with **no status message** (`recording.rs:452-476`).
- Audio: the WAV is written successfully, then `add_audio_clip` returns `None` → `return false` with no status (`recording.rs:690-698`), leaving an orphan WAV.

A related hazard: undo restores the old `next_id`, so a subsequently created track can reuse the deleted id and a later-finishing take would attach to the wrong track.

**Impact:** Silent loss of a live take (or an orphan file) after a normal undo. The user gets no feedback, and the track deletion guard that exists for the mouse path (`main.rs:2126-2129`) is bypassed because undo doesn’t go through it.

**Fix direction:** Disallow undo/redo/history-jump while `recording.session.is_some()` (status: “Stop recording before undoing”), or cancel the take explicitly with a prompt. Independently, make `finish_recording` verify the target track before writing anything and report a clear error (and delete/finalize the staging WAV) instead of returning `false` silently.

#### A9-4 — P2 — Recovery prompt does not identify the project or snapshot; only the newest snapshot is ever offered

**Where:** `project_files.rs:100-104` (`RecoverySnapshot { origin, project }`), `:152-168` (newest by mtime only), `:555-575` (dialog body), `:576-613` (actions), `:119-133` (only orphaned *locks* are cleaned).

**Confidence:** Verified.

**Reachable path:** Crash with unsaved edits, relaunch. The modal says only “OverDAW closed before your latest edits were saved. A recovery copy is available.” It does not show `snapshot.project.name`, `snapshot.origin`, or the snapshot’s mtime. “Discard” permanently deletes that file (`:610-612`). If two sessions/projects crashed, only the newest `session-*.json` is offered (`:167`); older snapshots remain on disk forever and are never surfaced or cleaned. A corrupt snapshot is also left on disk and re-offered on every launch after the failed Recover (`:580-609` sets `previous = None` without deleting).

**Impact:** The user must choose Recover/Discard blind. Discard is irreversible and can delete the only copy of the project they wanted. Orphaned snapshots silently accumulate in the data directory.

**Fix direction:** Show project name, origin path (or “Unsaved project”), and snapshot timestamp/size in the dialog; list all valid snapshots (newest first) instead of one; delete the chosen snapshot only after a successful recovery, and delete/quarantine unreadable ones; prune snapshots older than N days/size on startup.

#### A9-5 — P2 — Export worker has no watchdog or progress; a hung plugin makes the export never finish and the app refuse to close

**Where:** `plugin_worker.rs:175-186` (`child("--render-wav", …, None, cancel)`), `:35-79` (loop has only cancel), `project_files.rs:331-339` (close is canceled while `export.is_running()`), `:925-941` (spinner only).

**Confidence:** Likely (absence is Verified statically; the hang needs a misbehaving plugin to execute).

**Reachable path:** Start a WAV export on a project with a third-party CLAP plugin whose `process()`/load hangs. The render child never exits; the parent has no deadline or heartbeat, so `run_render` waits forever. The dialog shows an indeterminate spinner; the app’s X is canceled every frame with “Wait for the WAV export to finish before closing”. The only escape is reopening the Export window and pressing Cancel (which does kill the child), or killing the process. Long, healthy exports likewise give no progress or ETA, so “is it stuck?” is unanswerable.

**Impact:** Violates the repository’s own stated invariant (“Export cannot hang forever: the subprocess watchdog’s idle timeout starts at launch”). The user can be trapped in an unclosable app and may force-kill during a dirty project (recovery snapshot is their only protection).

**Fix direction:** Add an idle/deadline watchdog started at launch (e.g. no output-file growth or no heartbeat for N seconds → kill + `TimedOut`), have the child write periodic frame-count heartbeats, and surface progress/ETA; on app close while rendering, offer “Cancel export and close”.

#### A9-6 — P2 — Project replacement via native picker / drag-drop / guard action leaves `editor_focus` on Mixer

**Where:** `project_files.rs:232-265` (`replace_project` sets `bottom_tab` at `:263` but never `editor_focus`); `main.rs:2006-2012` (focus only corrected on a tab change observed inside the central panel); replacement entry points after the central panel: `project_files.rs:496`/`:720` (picker), `main.rs:2512` (`handle_dropped_files`), `project_files.rs:535-537` and `:586-591` (guard “Don’t Save”, recovery restore).

**Confidence:** Verified.

**Reachable path:** Save layout with the Mixer tab open (`restore_layout` sets `editor_focus = Mixer`, `main.rs:599-602`), or click the Mixer workspace tab. While in the Mixer, use File > Open Project… and choose a project (the picker completes at the end of the frame, after the central panel has been drawn and `previous_tab` has already been captured), or drop a project `.json`, or click “Don’t Save” in the save-changes modal, or recover a crashed session. `replace_project` switches `bottom_tab` to `PianoRoll`, but `editor_focus` stays `Mixer`. On the next frame `previous_tab == bottom_tab`, so the correction at `main.rs:2006` never runs. The Arrangement and Piano Roll are visible but neither owns shortcuts: `timeline.rs:2631-2634` and `piano_roll.rs:875-878` both require the matching focus, so Delete/Backspace, arrows, copy/cut/paste, split/join, quantize, and piano-roll tools do nothing. The status bar also suppresses its selection summary (`status_bar.rs:234-239`).

**Impact:** After a very common action (opening a project while in the Mixer), keyboard editing appears broken until the user clicks a pane heading. Easy to misread as data loss (“Delete does nothing”).

**Fix direction:** In `replace_project`, set `editor_focus` explicitly (e.g. `EditorFocus::Timeline` for the newly shown Arrangement, or PianoRoll when a clip is selected). Add a test that replaces a project while the focus is Mixer and asserts the focus is valid for the new tab.

#### A9-7 — P3 — Audio & MIDI Settings cleanup and invalidation gaps

**Where:** `audio_settings.rs:12-14` (early return), `:112-116` (`inputs_listed` latch), `:249-252` (cleanup only on the window’s own X); `main.rs:1774-1777` (toolbar toggle bypasses that cleanup); `main.rs:658` (only output devices refreshed on backend open).

**Confidence:** Verified.

**Reachable path:**
- Click “Test Input”, then close Audio & MIDI Settings with the toolbar “Audio & MIDI” pill (the natural close). `show_audio_settings` becomes false; next frame `draw_audio_settings` returns before the cleanup, so `recording.input_testing` stays true. `update_live_input` keeps the input stream open indefinitely (mic held, input meter in the status bar) with no visible toggle until the window is reopened.
- Press Escape with the window open: it does not close (only the title-bar X does).
- Change the audio backend: `start_audio_device` refreshes `available_devices` (`main.rs:658`) but never clears `recording.inputs_listed`/`available_inputs`, so the input dropdown keeps listing the previous backend’s devices until Refresh.

**Impact:** A microphone/interface can stay open after the settings window is “closed”; the user may believe testing stopped. Backend changes show a stale input-device list.

**Fix direction:** Centralize the close cleanup (run it whenever `show_audio_settings` transitions to false, including the toolbar toggle), handle Escape like the X, and reset `inputs_listed = false` (and the cached input list) whenever `start_audio_device` opens a different host id.

#### A9-8 — P3 — Shortcut/command parity gaps

**Where:** `keyboard_input.rs:9-140` (no Ctrl+Shift+D); `timeline.rs:2636-2643` (only when the Arrangement is drawn and focused); `mixer.rs:316-319` (advertises the shortcut in the Mixer); `command_palette.rs:16-47` (command list), `:133-143` (“Record MIDI”), `:200-203` (“Toggle volume automation”); `transport.rs:301-312` (record label/tooltip).

**Confidence:** Verified.

**Reachable path / impact:**
- In the Mixer tab, the track context menu shows “Duplicate Track Ctrl+Shift+D”, but pressing it does nothing (the timeline handler is not drawn; `keyboard_input` handles only Ctrl+T). The palette command does work, so the shortcut is simply unwired in that view.
- Ctrl+K palette has no “New Project”, “Save As…”, “Open Recent”, or “Missing Media…” even though the File menu does; creating a new project is impossible from the palette.
- With “Audio In” selected, the transport accessible label/tooltip (`transport.rs:304,310-311`) and the palette command still say “Record MIDI”; the palette also has no way to choose the source.
- “Toggle volume automation” flips `volume_automation.enabled` but does not insert the track into `timeline.automation_view`, so on a hidden lane the command has no visible effect (and the checklist expects it to reveal the lane).

**Fix direction:** Wire Ctrl+Shift+D in `handle_keyboard_input` for the Mixer tab (or route it through a shared command dispatcher); add the missing File commands to the palette; derive the record labels from `record_audio`; make the automation toggle also reveal the lane (`automation_view.insert(track_id, AutoParam::Volume)`), matching the A-button behavior.

#### A9-9 — P3 — Saving mid-gesture leaves `UndoHistory.gesture_start` stale

**Where:** `project_files.rs:303-309` (`gesture_in_progress = false`); `main.rs:2734-2767` (`commit_frame_undo`); `history.rs:75-98`.

**Confidence:** Likely (requires Ctrl+S to land on the release frame of a drag; the mechanism is certain from the code).

**Reachable path:** Hold a fader/clip drag and press Ctrl+S exactly on the frame the mouse button is released. `handle_keyboard_input` runs before the frame’s undo bookkeeping; `finish_save` clears `gesture_in_progress` without `end_gesture`. The release frame then sees `ended_gesture == false`, so `history.gesture_start` keeps the pre-drag snapshot. The next drag’s `begin_gesture` is a no-op and its `end_gesture` pushes the older snapshot, merging two drags into a single undo step.

**Impact:** Undo skips one logical edit step (reverts two drags at once). No data loss; a confusing history.

**Fix direction:** In `finish_save`, if `gesture_in_progress`, call `history.end_gesture(&self.project)` before clearing the flag (or leave the flag alone and let the normal release path end it). Add a test mirroring `end_gesture_with_release_frame_edit_records_single_undo_step` but with a save on the release frame.

#### A9-10 — P3 — Grouped polish / tech debt (each Verified unless noted)

1. **Recordings folder name**: `recordings_dir` uses `Path::file_stem` (`recording.rs:879-892`); for the app’s own save name `Song.overdaw.json` (`project_files.rs:694`, default name at `:632`) the stem is `Song.overdaw`, so takes land in `Song.overdaw Recordings`, not `Song Recordings`. The unit test (`recording.rs:955`) uses a path the app never produces, so it doesn’t catch this.
2. **Export dialog keeps a stale destination across a mid-export project switch**: `replace_project` intentionally preserves a running export (`project_files.rs:256-258`); when it finishes, `overwrite` is forced to `true` (`:349-354`). In the new project, the Export window still shows the old destination and an enabled Export button, so one click exports the new project over the previous project’s file without a new confirmation. Narrow (switch while exporting, then export again before another project replace) but a silent overwrite.
3. **Non-modal windows block all editor keys**: `blocks_editor_keys()` includes `export.open` and `show_missing_media` (`project_files.rs:62-73`), so with the Export window open Space, Ctrl+S, Ctrl+K and Delete are dead. These are not modals and the project is exported from a snapshot; only true modals need this gate.
4. **“Save changes before closing this project?”** is shown for New/Open/Demo too (`project_files.rs:509`), and never names the destination project. Cosmetic but misleading.
5. **Tips default hidden**: `AppSettings::default().tips_dismissed = true` (`app_settings.rs:56`) yet the strip is the first-run tip strip; new users never see it until Help > Show Tips.
6. **MIDI activity counters not reset on `attach`** (`midi_input.rs:29-47`): after a device restart the new host’s counters start at zero while `last_activity_count`/`last_dropped_count` retain the old values, so early activity/overflow is not reported until the new counters exceed the old ones.
7. **`auto-arm` not recorded/dirty**: `start_recording` mutates `track.armed` (`recording.rs:294-300`) without a history snapshot or `update_dirty_state`; closing afterwards can lose the arm change with no prompt.
8. **Stale master clip light / meters across project replacement**: `replace_project` doesn’t reset `master_clipped`/`meter_peak_*`; cosmetic.
9. **Recovery temp files**: a killed recovery writer leaves `NamedTempFile` temp files in the Recovery dir; `remove_orphaned_locks` removes only `session-*.lock` (`project_files.rs:119-133`). Disk hygiene only.

---

### 3. Leads not yet traced (hypotheses, not findings)

- **L1 — Queued `FilePicker`/`pending_action` requests survive `replace_project`:** `FileWorkflow` has one `picker` slot plus one `active_picker`; a request assigned while a native dialog is open is queued and later applied to whatever project is current (`project_files.rs:616-755`, `:232-265` does not clear `picker`/`active_picker`). If the platform’s `rfd` dialog is not app-modal (Linux portal), a drop or menu action during the dialog could make the queued save/open apply to the wrong project. Reachability depends on platform modality — needs a manual run on Linux/Windows/macOS.
- **L2 — Dropped input frames compress take timing:** the input ring holds 4 s (`audio_input.rs:14-20`); `Capture::push` increments `dropped` when full, and `drain_into` does not pad silence (`audio_input.rs:109-117`). If the UI thread stalls > 4 s (large project save/load, plugin GUI, OS stall), the take loses the intervening frames and every later sample shifts earlier relative to the timeline by the drop duration; the user is told only at the end (“N frames were lost”, `recording.rs:707-713`). Audibility depends on a stall; needs a manual stress test. Possible fix: append silence for the drained drop delta at the drain boundary (approximate) or abort/flag the take.
- **L3 — Multi-instance races:** there is no project-file lock. Two instances can open/save the same project and can choose the same take filename in the same second (`recording.rs:661-672` checks `exists()` before a non-atomic write). Low likelihood, but the “atomic take” claim is per-instance only.
- **L4 — `resolve_project_paths` cwd fallback can bind the wrong file:** `:1128-1132` uses the process-relative path when the project-relative one does not exist but the same relative name exists under the cwd. A moved project can silently reference an unrelated file. Needs a contrived layout to confirm.
- **L5 — Recovery dialog bypass via drag-drop:** `handle_dropped_files` is not gated by `recovery.previous.is_some()`; a project JSON dropped while the recovery modal is up can load a project and then a subsequent “Recover” replaces it (`project_files.rs:449-462` vs `:545-614`). Modal backdrop blocks menu input, but OS drops are raw input. Low impact; verify interactively.
- **L6 — Export child outlives a force-quit:** `submit` child has no process group/session tie; if the app is force-killed while rendering, the orphan child can still `commit` its atomic destination. Only relevant if the user force-quits during an export; opposite of data loss (unexpected file appears), but worth knowing.
- **L7 — eframe multi-pass side effects:** `App::ui` may run more than once per repaint when `request_discard` is called (egui `run_dyn` loop); `logic()` runs once. This app performs side effects in `ui` (palette/transport/guard). I found no concrete double-execution path (click/key events are consumed on the first pass; drag deltas are zero on the extra pass), but this is an architectural fragility worth a dedicated pass, not a finding.

---

### 4. Unknowns needing a device, ear, or manual DAW run

- Whether losing a live take on window close is considered acceptable by the product; the code path is certain, the UX policy is not.
- Whether a third-party CLAP plugin can actually wedge the render child long enough to reproduce A9-5 (need a deliberately hanging or very slow plugin).
- Whether the input-test stream remaining open after the toolbar close is visible in the OS microphone indicator on Windows/macOS (privacy impact).
- Audibility of the 4 s input-ring drop (L2) under a real UI stall — needs a long project/plugin-GUI stall during a take.
- Platform modality of `rfd::AsyncFileDialog` (L1) on each target OS.
- Audio-device failure mid-take (unplug USB interface): does the take continue and commit with a truncated/extrapolated end? Needs hardware.
- Count-in behavior with a very slow/blocked engine command ring: the UI has no timeout if the engine never starts the count-in (it can be cancelled, but it will sit in count-in indefinitely).
- `AudioHost::start` fallback/device-list behavior on real multi-backend systems (JACK/PipeWire/ASIO).

---

### 5. Top 3 risks in this lane

1. **A9-1 (P1):** a live take is not part of any close/replace guard — closing, New/Open/Demo, drag-drop, or even the “Save” branch of the unsaved-changes prompt silently discards the performance.
2. **A9-2 (P2):** audio takes exist only in an unbounded RAM Vec and are written non-atomically with no retry; a crash, OOM, or disk-full loses the take, and a 1-hour stereo take is ~1.38 GB.
3. **A9-3 (P2):** undo/redo/history-jump during a take can delete the recording track and then drop the finished take without any message (MIDI) or leave an orphan WAV (audio). Runner-up: **A9-5**, the export worker has no watchdog and blocks window close while it runs.

**Subsystem verdict:** The dirty/save/open guard and the on-disk project/recovery/export writes are cleanly factored and genuinely atomic; persistence/load robustness is solid. The weak seam is the live recording session, which is a UI-local structure the lifecycle guards, undo, recovery, and take writer were never taught about.

---

### 6. Test map (what would have caught the above)

| Area | Existing coverage | Gap |
| --- | --- | --- |
| Save guard | `project_files.rs:1234` dirty project + pending action | no recording-session guard test; no close-request test |
| Undo/gesture | `main.rs:2918-3023` | no undo-during-recording; no save-on-release-frame |
| Recording | `recording.rs:941-985` (offset, heard tick) | no take write/retry/failure test; no count-in cancel assertion; no long-take memory guard |
| Recovery | none | no dialog identity/snapshot selection/corrupt-file test |
| Editor focus | none | no replace-while-Mixer-focus test |
| Shortcuts/parity | `transport.rs:1080` layout | no palette/keybind parity test; no mixer duplicate shortcut test |
| Export | `project_files.rs:1188` dialog enablement | no watchdog/hang test; no cross-project destination test |

## Agent A10 — Presentation, build, CI & prior-audit verification

- **Agent:** A10 (independent read-only audit)
- **Lane:** `daw-ui` presentation layer (`theme.rs`, `clap_ui.rs`, `clap_sync.rs`, `plugin_worker.rs`), workspace manifests, CI, CLAP build/install scripts, `overdaw-clap`, UI asset licenses; plus verification of `DEEP_ANALYSIS-2026-12-08-synthesis.md`.
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`polish/m3-ui-followups`), date 2026-12-08. Working tree at audit time: no tracked modifications; untracked `.opencode/`, the three `DEEP_ANALYSIS-2026-12-08*.md` files, and `audit/` (not created or modified by this agent).
- **AUDIT_FINDINGS.md:** does not exist in this tree (verified by `ls`/`git ls-files`); nothing below verifies it.
- **Read-only:** no cargo/rustc/rustfmt/clippy/git write commands were run. All `path:line` references are to this SHA.

### 1. Files read

#### Lane files (full, first line to last)

| File | Extent |
| --- | --- |
| `crates/daw-ui/src/theme.rs` | 2835 lines, read in 5 chunks (1–600, 601–1200, 1201–1800, 1801–2400, 2401–2835) |
| `crates/daw-ui/src/clap_ui.rs` | 813 lines |
| `crates/daw-ui/src/clap_sync.rs` | 308 lines |
| `crates/daw-ui/src/plugin_worker.rs` | 231 lines |
| `crates/overdaw-clap/src/lib.rs` | 6 lines |
| `Cargo.toml` (workspace) | 36 lines |
| `crates/daw-core/Cargo.toml` | 12 lines |
| `crates/daw-engine/Cargo.toml` | 31 lines |
| `crates/daw-plugins/Cargo.toml` | 13 lines |
| `crates/daw-ui/Cargo.toml` | 25 lines |
| `crates/overdaw-clap/Cargo.toml` | 14 lines |
| `.github/workflows/ci.yml` | 32 lines |
| `scripts/build-overdaw-clap.sh` | 15 lines |
| `scripts/build-overdaw-clap.ps1` | 15 lines |
| `scripts/install-free-clap-plugins.ps1` | 141 lines |
| `plugins/free-clap-plugins.json` | 205 lines |
| `plugins/README.md` | 41 lines |
| `crates/daw-ui/assets/inter/LICENSE.txt` | 92 lines (OFL 1.1) |
| `crates/daw-ui/assets/jetbrains-mono/LICENSE.txt` | 93 lines (OFL 1.1) |

Font binaries (`Inter-Regular/Medium/SemiBold.ttf`, `JetBrainsMonoNL-Regular.ttf`) were inventoried by name/size only; glyph contents were not decoded. That is the only binary content in the lane.

#### Additional reads required for call paths / verification (not primary lane)

`crates/daw-engine/src/clap_host.rs` (full relevant regions: 130–338, 406–441, 443–560, 620–649, 670–765, 800–863, 884–903, 900–1039, 1075–1134, 1150–1199, 1225–1332, 1334–1424, 1450–1591, 1594–1679, 2160–2219, 2290–2340); `crates/daw-engine/src/graph.rs` (1–90, 293, 425–459, 980–999, 1140–1264, 1400–1471, 1504–1517); `crates/daw-engine/src/export.rs` (240–430); `crates/daw-engine/src/audio_file.rs` (115–234, 280–399); `crates/daw-engine/src/audio_input.rs` (350–419); `crates/daw-engine/src/metronome.rs` (70–194); `crates/daw-core/src/model.rs` (440–475, 960–1240, 1540–1599, 1640–1679); `crates/daw-core/src/midi.rs` (80–229); `crates/daw-core/src/history.rs` (50–119); `crates/daw-core/src/shared.rs` (40–60); `crates/daw-core/src/file_io.rs` (1–70); `crates/daw-plugins/src/framework.rs` (430–574); `crates/daw-plugins/src/drums.rs` (135–174, 330–357); `crates/daw-plugins/src/delay.rs` (80–91); `crates/daw-plugins/src/reverb.rs` (128–142); `crates/daw-plugins/src/chorus.rs` (78–89); `crates/daw-plugins/src/compressor.rs` (82–97); `crates/daw-ui/src/main.rs` (90–179, 235–274, 410–434, 560–679, 830–949, 1040–1259, 1270–1399, 1510–1720, 1860–2024, 2475–2504, 2650–2674); `crates/daw-ui/src/project_files.rs` (60–439, 490–590, 780–1151); `crates/daw-ui/src/track_render.rs` (1–329); `crates/daw-ui/src/recording.rs` (28–57, 286–325, 440–499, 660–709, 895–918); `crates/daw-ui/src/clip_process.rs` (190–219); `crates/daw-ui/src/timeline.rs` (49–105, 840–879, 1880–1939, 2618–2685, 2860–2929, 3610–3689, 3870–3909); `crates/daw-ui/src/piano_roll.rs` (865–904); `crates/daw-ui/src/engine_commands.rs` (1–140); `crates/daw-ui/src/audio_settings.rs` (1–254); `crates/daw-ui/src/app_settings.rs` (23–164); `crates/daw-ui/src/capture.rs` (60–99); `crates/daw-ui/src/keyboard_input.rs` (40–89); `crates/daw-ui/src/track_inspector.rs` (20–79); `crates/daw-ui/src/media.rs` (240–279); `DEEP_ANALYSIS-2026-12-08-synthesis.md` (1–215, full); headings of both prior `DEEP_ANALYSIS-2026-12-08*.md` files; `daw-engine`/`daw-debug` dependency graph greps.

### 2. Coverage — checklist questions worked

#### Checklist 7 — UI presentation, DPI, floating CLAP editors, focus

**Theme consistency — mostly clean, with real drift (P3).** `theme::install` installs the type scale, Material 3 widgets, and semantic roles once (`theme.rs:204-315`); all primary surfaces use `theme::Button`/`Slider`/`Switch`/`segmented`/`caption_fixed`. Contrast is enforced by unit tests and I independently computed the WCAG ratios from the constants (TEXT_FAINT 4.66:1 on BG3, TEXT_MUTED 8.13:1 on BG1, TEXT 14.57:1 on BG1). However, eight UI files bypass the palette with literal colors, and the palette constants themselves disagree with the timeline/mixer literals (see A10-P3-1). `dialog_frame`/`dialog_header` exist but have **zero call sites** (`grep -rn` across `daw-ui`), so the documented M3 dialog kit is dead code; `pane_focus_frame` is an explicit no-op (`theme.rs:1843-1845`). `#![allow(dead_code)]` at `theme.rs:13` hides the drift from clippy. Not a bug class by itself; recorded as P3.

**DPI / scale factor — clean for egui, broken for the shortcuts window and native CLAP editors.** All UI sizes are points, not pixels; `ui_zoom` is clamped 0.5–2.5 on load (`app_settings.rs:92-96`) and restored with `ctx.set_zoom_factor` (`main.rs:594`). `capture.rs:78-85` sets `pixels_per_point` only for screenshots. Export (410 pt), Audio & MIDI (390 pt), and the CLAP parameter editor (380 pt) fit a 960×600 viewport at 150% (640×400 pt). The Keyboard Shortcuts window does not constrain width, uses three Grid columns whose labels default to `TextWrapMode::Extend` (egui `Grid::wrap_text()` is false with unbounded `max_cell_size.x`), is non-resizable, and has only vertical scrolling (`main.rs:1192-1228`); estimated natural width ~780–900 pt, so at 125–150% it is wider than the 640–768 pt viewport and either clips or loses its right-hand close button (A10-P2-6). Native CLAP editors: see A10-P2-4.

**Floating CLAP editor windows — lifecycle is coherent; scale and panic isolation are not.** `LoadedClapPlugin` owns `gui_open`, `open_editor` creates/shows, `poll_editor` handles show/hide/closed, `close_editor` hides/destroys, and `Drop` closes before the instance dies (`clap_host.rs:695-700, 921-1017`). `open_editor` errors are surfaced into `clap.error` and the status bar (`clap_ui.rs:451-461`). The remaining gaps are the missing `set_scale` (A10-P2-4) and no unwinding barrier around plugin UI/param calls (A10-P2-9). Window close via the X button destroys the GUI and sets `gui_open=false`; the host's own parameter window closes cleanly and clears `editor_slot` (`clap_ui.rs:671-675`). This area is otherwise clean.

**Focus — slider consumption works; CLAP/piano-roll ordering creates a double-dispatch (A10-P2-8).** `theme::Slider` consumes Arrow keys only while `response.has_focus()` (`theme.rs:2148-2171`), and the custom widget is `Sense::click_and_drag()` so it is Tab-focusable. The inspector is drawn before the timeline (`main.rs:1921` vs `2001`), so a focused inspector slider consumes the event before the timeline's raw-event scan. The CLAP editor is drawn **after** the editors (`main.rs:2496`), so a focused CLAP slider cannot stop the timeline's earlier `key_pressed_once` scan (`timeline.rs:2879-2888`), and the piano roll (drawn before the CLAP window) consumes the event first, making the CLAP slider appear dead. This is a narrower and different mechanism than the synthesis's P1-8 inspector claim: I could **not** reproduce an inspector-slider double-action because the inspector runs first and `consume_key` removes the event (egui 0.38 `InputState::count_and_consume_key` does `events.retain`). Escape still has no innermost-first routing (`keyboard_input.rs:68-70` sets `panic_all` unconditionally); that is synthesis P2-16, still open, and is covered in the verification table rather than duplicated.

#### Checklist 9 — architecture, tests/CI, installer/build safety, packaging

**Dependency direction — clean.** `daw-core` depends only on `serde`, `serde_json`, `midly`, `tempfile`, `same-file`; no audio-driver or UI dependency (`daw-core/Cargo.toml:7-12`), matching the architecture invariant. `daw-engine` has no `eframe`/`egui`/`daw-ui` reference; `daw-plugins` has no `daw-engine`/`daw-core` reference. No cycles. `daw-ui` reaches built-ins through `daw_engine::clap_host`, not a direct `daw-plugins` dependency. Only hygiene issue: `daw-plugins/Cargo.toml:10` repeats `clack-extensions = "0.2"` instead of `.workspace` (A10-P3-3).

**God-files / coupling — theme is large but cohesive; only named bug classes are reported.** `theme.rs` is 2835 lines of widgets plus tests; it is the single design system and does not duplicate engine logic. `clap_ui.rs` (813) and `clap_sync.rs` (308) are the only CLAP UI owners. The named consequences I traced are the per-frame `Track` deep clone from `track_mut` + `drain(..)` (A10-P2-5 context), the lane-index drift (A10-P2-5), and missing watchdog/cancel in the worker (A10-P2-1). I did not inflate file size into a finding by itself.

**Test map — theme is well covered; the async/lifecycle modules are not.** `theme.rs` has 10 tests (WCAG contrast, disabled primary tokens, button hover/press contrast, unit formatting round-trip, rendered loop text, switch/dropdown/segmented smoke). `clap_ui.rs` has one test (`drawing_the_rack_keeps_plugin_automation_lanes`). `plugin_worker.rs`, `clap_sync.rs`, `audio_settings.rs`, `keyboard_input.rs`, `status_bar.rs`, `tempo_lane.rs`, `track_inspector.rs`, and `crates/overdaw-clap/src/lib.rs` have **zero** `#[test]`s (`grep -c`); `recording.rs` has 2 helper tests. Workspace total by `grep -c '#[test]'` is 216, matching the synthesis's 215 passed + 1 ignored. The missing worker timeout/blacklist test is directly paired with A10-P2-1/P2-3; the missing restart/reactivate test is paired with P2-4/P2-12.

**CI parity — commands match the checklist, scope does not.** `.github/workflows/ci.yml:16-32` runs Ubuntu+Windows, default features, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`. There is no `--all-features`, no macOS job, no release `overdaw-clap` build, and no execution of either build script (A10-P2-7). The features are pure `cpal` forwarders (`daw-engine/Cargo.toml:7-13`; `grep '#[cfg(feature'` in `daw-engine`/`daw-ui` returns zero), so this is a dependency-build blind spot rather than untested project code; macOS-only code (6 `cfg(target_os = "macos")` sites) is untested. CI uses the committed `Cargo.lock` implicitly for a workspace binary, so the missing `--locked` is not a reproducibility finding.

**Installer/build script safety — real reliability/security gaps (A10-P2-2).** `install-free-clap-plugins.ps1` deletes the destination before copying (`:77-78`), runs `.exe` installers without checking their exit code (`:90-92`), and performs no checksum or Authenticode verification (grep: no `Get-FileHash`/`sha256`/`Signature`). `build-overdaw-clap.sh:11-14` and `.ps1:13` hardcode `target/release`, so `CARGO_TARGET_DIR` makes a successful build fail at the copy step; both overwrite the installed `.clap` in place. The Windows build script does check `$LASTEXITCODE` and quotes paths; the shell script uses `set -eu`; those parts are clean.

**Credentials / redirect handling — no leak found.** The installer adds `Authorization: Bearer $GITHUB_TOKEN` only when the env var is set (`:46-47`) and passes the same `$headers` to `Invoke-WebRequest` for API and asset downloads. PowerShell strips `Authorization` on redirects by default (`-PreserveAuthorizationOnRedirect` is not present; documented in PowerShell 7.6 `Invoke-WebRequest` help and implemented by PowerShell/PowerShell#3885). GitHub asset download URLs redirect from `github.com` to `objects.githubusercontent.com`, so the token is not forwarded to the CDN. This matches the checklist's "no credentials forwarded to redirect targets": checked clean, with a note that adding `-PreserveAuthorizationOnRedirect` would break it. The token is still sent to `api.github.com` and `github.com` (expected).

**Packaging — mechanically correct, narrow.** `crates/overdaw-clap/src/lib.rs:6` exports `daw_plugins::OverDawEntry`; the shell script copies `liboverdaw_clap.so` to `OverDAW.clap` on Linux, the PowerShell script copies `overdaw_clap.dll`; macOS is explicitly refused with an explanatory error (`build-overdaw-clap.sh:10`). `plugins/README.md` is honest that binaries are not in the repo and that freeware cannot be redistributed. Font licenses are present and tracked (OFL 1.1 with copyright notices); the font files are unmodified, so no reserved-name issue. The README's "pass every applicable clap-validator test" is an unverified claim (no validator run/CI job), a P3 documentation note.

**plugin_worker watchdog/timeout.** Scan has a per-bundle 15 s launch deadline (`plugin_worker.rs:33,212`; `child` computes the deadline immediately after spawn and polls `try_wait`, `:49-71`). Render has **no** deadline: full export and bounce/freeze pass `timeout: None` (`:180` and `:175-186`), and bounce/freeze also pass `cancel: None` (`:153-173`). That is A10-P2-1. The scan blacklist (A10-P2-3) is the other worker lifecycle gap.

**clap_ui/clap_sync GUI lifecycle and failure isolation.** Open/close/destroy/reactivate paths are coherent (`clap_sync.rs:16-120`); save failures are silently dropped (`:146-152`, A10-P2-9/P2-10); `service_clap_instances` polls main-thread and editor requests each frame and handles restart requests with reserved ring space (`clap_sync.rs:45-120`). No mutexes or blocking I/O on the UI thread in this path. The plugin ABI calls themselves have no unwinding barrier (A10-P2-9). No `set_scale` host call exists (A10-P2-4).

### 3. Findings

**No new P0 or P1 was found in this lane.** The lane's highest-severity open item remains the previously reported in-process live-CLAP risk (synthesis P1-7), which I re-verified as still open and which is reflected in the verification table. The findings below are P2 (real, user-visible, recoverable or requiring a misbehaving plugin) and P3 (polish/debt).

#### A10-P2-1 — Full renders and bounce/freeze have no watchdog deadline; bounce/freeze also has no cancel
- **Where:** `crates/daw-ui/src/plugin_worker.rs:175-186` (`run_render` calls `child("--render-wav", …, timeout: None, cancel)`), `:153-173` (`render_track` passes `cancel: None`), `:49-71` (poll loop only exits on child exit/cancel/deadline; no deadline when `timeout` is `None`); `crates/daw-ui/src/track_render.rs:90-93` (single job slot), `:131-133` (worker thread), `:138-146` (poll only), `:150-152` (failure status).
- **Confidence:** Verified mechanism (read the whole path). The probability that a real plugin hangs is Unknown.
- **Reachable path:** Select a track containing a third-party CLAP effect/instrument whose `process()` never returns (deadlock, modal dialog, infinite loop) → Track menu ▸ Freeze Track (or Bounce to Audio). `render_track` spawns the child with no timeout and no cancel flag; the UI thread polls `track_render.result` forever, the “Rendering track…” status never clears, and no cancel control exists. A full-song Export has a manual Cancel button (`project_files.rs:925-941`) but still no deadline; if the user does not click it, `poll_file_jobs` refuses window close while `export.is_running()` (`project_files.rs:325-340`) and the app appears permanently busy. Closing during bounce/freeze is *not* guarded (only `files.export` is checked), so the process can exit with the worker mid-write.
- **Impact:** One buggy plug-in wedges bounce/freeze until the app is restarted; an unattended export can hang indefinitely; a killed/closed render can leave an orphaned staging WAV because the child is SIGKILLed before `AtomicFile`/`TempPath` cleanup runs. No user data is overwritten, but the feature is unrecoverable in-session and the temp file is litter. The 15 s scan deadline proves the intended pattern; render is the outlier.
- **Fix direction:** Pass a launch-anchored deadline (the architecture invariant says “idle timeout starts at launch”) or an inactivity deadline to `child` for `--render-wav`; thread an `AtomicBool` cancel into `render_track` and add a Cancel button/status to Freeze/Bounce, mirroring `ExportDialog`. Treat “worker was killed” as a distinct `ExportError` and show it. Add a regression test that spawns a sleeper child and asserts the timeout/kill path (none exists today).

#### A10-P2-2 — The free-plugin installer can delete a working plug-in, runs unverified binaries, and ignores installer failures
- **Where:** `scripts/install-free-clap-plugins.ps1:49-58` (`Find-Asset`), `:60-84` (`Install-FromZip`), `:77-78` (`Remove-Item` destination before `Copy-Item`), `:86-94` (`Install-WithInstaller`), `:90-92` (download + `Start-Process -Wait`, no `-PassThru`/exit-code check); no checksum/`Get-FileHash`/signature check anywhere in the script or `plugins/free-clap-plugins.json`.
- **Confidence:** Verified code; real-world exploit/upstream-compromise likelihood Likely, not proven.
- **Reachable path:** Run `.\scripts\install-free-clap-plugins.ps1` (defaults include Surge XT, Dexed, OB-Xf, Six Sines, Shortcircuit XT, Floe) on a machine where the destination already contains a working version. A transient download/expand/copy failure after line 77 leaves the old plug-in deleted and the new one absent. With `-IncludeInstallers` (or `-Only odin2,chowkick`) the script downloads an `.exe` from a GitHub release and runs it; the exit code is never checked, so a failed installation is still counted in `$installed`. No asset is hash- or signature-verified, so a compromised upstream release (or a replaced asset whose name still matches the regex) executes with the user's privileges. Additionally, `Find-Asset` only reads the newest 15 releases (`?per_page=15`) and does not filter `prerelease`, so a project with frequent nightlies can fail to find a stable asset or install a prerelease.
- **Impact:** A failed update destroys the previously working plug-in; a malicious/compromised release executes arbitrary code; the summary can claim success after an installer failure. The build scripts separately can fail after a successful build under `CARGO_TARGET_DIR` because they hardcode `target/release` (`build-overdaw-clap.sh:11-14`, `.ps1:13`) and overwrite the installed bundle in place.
- **Fix direction:** Download to a temp file, verify a pinned SHA-256 from the manifest (and `Get-AuthenticodeSignature` for `.exe`), copy to a temp directory, then atomically replace the destination with a backup; use `Start-Process -PassThru -Wait` and check `ExitCode`; filter `prerelease` and paginate or use the latest-release endpoint; honor `CARGO_TARGET_DIR` (or use `cargo metadata` to locate the artifact) and stage the `.clap` before replacing.

#### A10-P2-3 — A single transient scan failure permanently hides a plug-in, with no UI or status
- **Where:** `crates/daw-ui/src/plugin_worker.rs:196-229`: blacklist read at `:197-201`, skip when `failed.get(&path) == Some(&modified)` at `:206-208`, insert on any `child(...).is_err()` at `:212-213`, atomic rewrite at `:223-229`. `SCAN_TIMEOUT` is 15 s at `:33`; `scan()` runs one child per bundle sequentially at `:202-220`.
- **Confidence:** Verified.
- **Reachable path:** Click Scan with a large plug-in on a cold/slow disk (or one that crashes/non-zero-exits during descriptor enumeration). The child is killed at 15 s or exits nonzero; `failed` records `(path, mtime)`; all later scans skip that bundle until its mtime changes. There is no “failed plug-ins” list, no Retry, and no way to clear the file from the UI (the only reference to `clap-scan-failures.json` is `plugin_worker.rs:196`). The scan is also strictly sequential and uncancellable: 20 slow bundles = up to 5 minutes with only a spinner.
- **Impact:** A plugin that timed out once (antivirus, cold cache, slow network share) silently disappears from the browser forever; users conclude the plugin is unsupported and have no diagnostics. Installing a new version changes mtime and retries, which masks the problem during upgrades.
- **Fix direction:** Keep the blacklist but surface it: a “Scan issues” list with path/reason/Retry, clear-on-explicit-Scan, and a distinction between timeout, spawn failure, nonzero exit, and malformed output. Consider only blacklisting deterministic failures (nonzero/parse) and retrying timeouts once with a longer deadline; add an overall cancel token and a per-bundle progress count. Add tests for the blacklist read/write/skip/mtime-change logic (currently zero worker tests).

#### A10-P2-4 — Floating CLAP editors never receive a host scale factor; DPI sizing is left to the plug-in
- **Where:** `crates/daw-engine/src/clap_host.rs:921-935` (`floating_gui` forces `is_floating: true`), `:950-967` (`open_editor` only calls `create`/`suggest_title`/`show`), `:532-538` (`request_resize` is a no-op), `:2311` (the only `set_scale` in the tree is a test mock). `clack-extensions` GUI docs (`gui/plugin.rs:135-138`) expose `set_scale` for this; the host never calls it.
- **Confidence:** Verified absence; visual severity Unknown until a 125–150% DPI run. Cocoa is exempt because macOS uses logical pixels (`clack-extensions` `GuiApiType::COCOA` docs); Windows/X11/Wayland use physical pixels.
- **Reachable path:** Mount a third-party plug-in with a GUI on Windows at 150% display scaling (or X11/XWayland with a scaled display) → click Window in the insert rack. The host creates a floating Win32/X11 window without telling the plug-in the scale; `set_scale` remains 1.0 for plug-ins that honor it, so an editor designed for 100% appears at ~2/3 physical size, with small text and potentially clipped controls. `request_resize` also acknowledges but does nothing, so a plug-in that asks for a larger window is ignored.
- **Impact:** Plug-in editors can be unreadable/unusable at common laptop scaling; users may blame OverDAW. No data loss.
- **Fix direction:** Compute `scale = ctx.pixels_per_point()` (or the monitor scale) and call `gui.set_scale(handle, scale)` for Win32/X11/Wayland before/after `create` as the plug-in expects; skip Cocoa. Forward `request_resize` to the host window/egui viewport or at least to the plug-in's `set_size` if supported. Manual verification at 100/125/150/200% with at least one scaling-aware and one scaling-unaware plug-in.

#### A10-P2-5 — Insert-chain edits leave `AutoParam::Plugin(index)` pointing at a different automation lane
- **Where:** `crates/daw-ui/src/clap_ui.rs:404-447` (Remove/MoveUp/MoveDown call `track.remap_param_slots(...)`), `crates/daw-core/src/model.rs:646-654` (`remap_param_slots` retains and renumbers `param_automation`), `crates/daw-ui/src/timeline.rs:49-53` (`Plugin(u8)` is documented as an **index** into `param_automation`), `:68-80` (`exists` only checks `index < len`), `:1894-1905` (draws whichever lane that index now names), `:3890-3896` (lane-menu removal is the only path that resets the view).
- **Confidence:** Verified static trace.
- **Reachable path:** On a track with an instrument plus two insert effects, automate two parameters (e.g. effect 1 “Drive” = lane index 1, effect 2 “Mix” = lane index 2), show the Drive lane in the arrangement, then remove effect 1 (or Move Earlier/Later) from the rack’s Controls menu. `remap_param_slots` deletes/shifts lanes, but `timeline.automation_view` still stores `Plugin(1)`; that index now resolves to the old Mix lane. The lane chip/title and every subsequent point edit target Mix while the user believes they are editing Drive. If the old index falls off the end, `exists` silently clears the view instead.
- **Impact:** Automation is drawn and recorded against the wrong parameter after a routine chain edit; undoable but easy to miss and hard to diagnose. This is a genuine integration bug between the CLAP rack and the automation viewer, not a style issue.
- **Fix direction:** Make `AutoParam::Plugin` store `(slot, param_id)` (or a stable lane id) instead of a positional index, or remap `automation_view` for every affected track after `remap_param_slots` using the old/new slot mapping. Add a test with two effect lanes where removing the first insert keeps the shown lane on its original parameter.

#### A10-P2-6 — Keyboard Shortcuts window cannot fit a 960×600 viewport at 125–150% scaling
- **Where:** `crates/daw-ui/src/main.rs:1192-1197` (`egui::Window::new("Keyboard Shortcuts")`, `.resizable(false)`, `.anchor(CENTER_CENTER)`, `max_height` only), `:1199-1228` (vertical `ScrollArea` only; `ui.columns(3)` and per-group `egui::Grid`).
- **Confidence:** Likely (static layout; no manual run). The width estimate is order-of-magnitude: the longest row (“Ctrl+Shift+wheel” + “Zoom pitch (piano roll)”) is ~260–300 pt; three such columns plus margins are ~780–900 pt. `egui::Grid` defaults to `max_cell_size = INFINITY`, so `Grid::wrap_text()` is false and labels extend rather than wrap. At 150% UI/OS scaling a 960 px window has 640 pt of content width; at 125% it has 768 pt. There is no horizontal scroll.
- **Reachable path:** Press F1 (or Help ▸ Keyboard Shortcuts) on a 960×600 window at 125–150% scaling. The centered, non-resizable window is wider than the viewport; the left/right columns and the title-bar close control can fall outside the screen. Escape still closes it (`main.rs:1230-1232`), and F1 toggles it, so it is not a hard lock, but the reference is partly unreadable/unreachable.
- **Impact:** The advertised “all shortcuts” help is unusable at the exact small-window/high-DPI sizes the checklist calls out; users may not discover the close key.
- **Fix direction:** Set a `default_width`/`max_width` from `ctx.content_rect().width()`, switch to 1–2 columns below a width threshold, or wrap the scroll area in `ScrollArea::both()`. Keep the close button on-screen (e.g., a footer Close button), and add a screenshot/layout test at 960×600 with `zoom_factor = 1.5`.

#### A10-P2-7 — CI never builds the advertised backends, macOS, or the release CLAP bundle; packaging scripts are untested
- **Where:** `.github/workflows/ci.yml:16-17` (Ubuntu/Windows only), `:30-32` (fmt/clippy/test with default features), `crates/daw-engine/Cargo.toml:7-13` (`asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus` forward to `cpal`), `crates/daw-ui/Cargo.toml:19-25` (forwarders), `scripts/build-overdaw-clap.*` (never invoked).
- **Confidence:** Verified configuration; whether each feature combination currently compiles is Unknown (not run).
- **Reachable path:** A PR can pass all three CI commands while `cargo check -p daw-ui --features jack` (or `pipewire`/`realtime`) fails due to a `cpal`/system-header change, while the macOS-only branches (`grep` found 6 `cfg(target_os = "macos")` sites, e.g. the `.clap` bundle-directory rule in `clap_host.rs:406-410`) fail to compile, or while `cargo build --release -p overdaw-clap` produces a bundle that a foreign host cannot load. None of those configurations is exercised. The same applies to `CARGO_TARGET_DIR` in the packaging scripts.
- **Impact:** “Advertised” configurations and the standalone product can break under a green CI; the failure is discovered by users, not the PR. This is the checklist's explicit feature-gated blind spot.
- **Fix direction:** Add CI jobs for Linux `--features jack,pipewire,realtime` (install `libjack-jackd2-dev`/pipewire headers as needed), Windows `--features asio` only where the SDK is available (otherwise mark it a documented blind spot), a macOS `cargo check --workspace`, and a release `overdaw-clap` build plus a `clap-validator` smoke test of the produced bundle. Make the build scripts honor `CARGO_TARGET_DIR` and add a shell/PowerShell syntax check.

#### A10-P2-8 — Arrow keys with a focused CLAP parameter slider also move the arrangement selection (and are dead behind the piano roll)
- **Where:** `crates/daw-ui/src/theme.rs:2148-2171` (consume arrows only while the slider `has_focus()`), `crates/daw-ui/src/timeline.rs:2631-2634` (`owns_shortcuts` gate is `clip_has_focus || !text_edit_focused()`; a focused slider sets neither), `:2879-2888` (`navigate_clips` uses `key_pressed_once`, a raw `input.events` scan), `crates/daw-ui/src/main.rs:1921` (inspector) / `2001` (timeline) / `2496` (CLAP window) draw order, `crates/daw-ui/src/piano_roll.rs:875-900` (piano roll consumes arrows before the CLAP window).
- **Confidence:** Verified for the CLAP/timeline case (draw order + raw scan + consume semantics); Likely for the piano-roll/CLAP ordering. The synthesis's inspector-slider double-action is **not** reproducible: the inspector draws first and the focused slider removes the event from `input.events`, so the later timeline scan sees nothing.
- **Reachable path:** With Arrangement focus, Tab into a CLAP parameter slider in the Parameters window, then press ArrowLeft/Right. The timeline's `navigate_clips` runs first (raw scan), changes the selected clip/track (Alt+arrows can move a clip), then the CLAP slider consumes the same event and nudges the parameter. If the Piano Roll has focus instead, the piano roll consumes the arrow first (transpose/selection), so the CLAP slider appears dead. This is the checklist's “shortcuts go to the focused control first” failure, but narrower than the prior P1.
- **Impact:** Accidental clip selection/move while adjusting a plug-in parameter, or a plug-in slider that ignores arrows; easy to miss, undoable.
- **Fix direction:** Replace the raw `key_pressed_once` scans with consume-based checks, or gate editor shortcuts on “no other widget owns egui focus” using `ctx.memory(|m| m.focused())`. Give the CLAP parameter window the same explicit focus-priority as the editors. Add tests per surface: slider-focused + ArrowRight ⇒ value changes, selection unchanged.

#### A10-P2-9 — CLAP GUI/parameter calls have no unwinding barrier; a buggy editor can crash the UI thread
- **Where:** `crates/daw-ui/src/clap_ui.rs:451-461` (`open_editor`), `:517-525` (`list_params` every 0.25 s), `crates/daw-engine/src/clap_host.rs:950-967` (`gui.create/show/suggest_title`), `:1034-1050` (`params.count`/`get`/`value_to_text`), `:1093-1096` (`deactivate_node`); `grep -rn catch_unwind crates` returns zero hits. Errors are handled; panics/segfaults are not.
- **Confidence:** Verified absence of a barrier; crash likelihood depends on the plug-in (Likely for the class, Unknown for any specific plug-in).
- **Reachable path:** Mount a malformed or buggy third-party CLAP, then click Parameters… or Window. The host calls `list_params`/`gui.create` directly on the egui/UI thread; a Rust `panic!` in the plug-in unwinds across the FFI boundary (abort/UB) and a C segfault kills the process. Unsaved edits survive only up to the last 10 s recovery snapshot (`project_files.rs:379-404`).
- **Impact:** One plug-in can take down the DAW from a routine editor/parameter action, not just from audio processing. This is the same architectural risk as synthesis P1-7 but a distinct reachable path (GUI/params) and belongs to this lane's failure-isolation checklist.
- **Fix direction:** Wrap GUI/param entry points in `catch_unwind` (with `AssertUnwindSafe` where needed) and convert a caught panic into a disabled editor plus a status/rack error; never call a plug-in again after a fault until remount. Long term, host plug-in GUIs/params in the same isolated helper process used for scan/export. At minimum, add a “plug-in faulted” badge and stop the 0.25 s poll for that instance.

#### A10-P3-1 — Theme palette drift and a dead M3 dialog kit
- **Where:** Theme tokens at `crates/daw-ui/src/theme.rs:91` (PLAYHEAD 110,214,255), `:101` (LOOP), `:121` (MARKER 242,154,118), `:123-125` (AUTO_VOLUME 242,192,104, AUTO_PAN 128,206,246, AUTO_PARAM 192,152,246); duplicated literals at `crates/daw-ui/src/timeline.rs:57` (196,150,255), `:101-102` (255,196,96 / 120,214,255), `:2185,2626` (playhead 110,232,255), `:3516` (255,150,110), `crates/daw-ui/src/clap_ui.rs:606` (196,150,255), `crates/daw-ui/src/transport.rs:940-959`, `crates/daw-ui/src/mixer.rs:878,904,1240,1487-1489`. Dead design kit: `theme.rs:1572-1579` (`dialog_frame`), `:1583-1618` (`dialog_header`) have no callers; `:1845` (`pane_focus_frame`) is a no-op; `:13` allows all dead code.
- **Confidence:** Verified by source reads/greps.
- **Reachable path:** Any playhead, marker, volume/pan/param automation lane, or CLAP automation button. The same semantic role can render in two slightly different hues (e.g. the timeline playhead is 110,232,255 while `role::PLAYHEAD` is 110,214,255; the param lane/CLAP icon is 196,150,255 while `role::AUTO_PARAM` is 192,152,246).
- **Impact:** Subtle visual inconsistency, no functional break; the dialog kit is maintenance debt. P3.
- **Fix direction:** Move the timeline/mixer/transport literals into `theme::role`/`palette`, or use the tokens; delete or adopt `dialog_frame`/`dialog_header`; remove `#![allow(dead_code)]` after the unused API is settled.

#### A10-P3-2 — CLAP parameter editor polish: no double-click reset, filter survives reopen, display text lags
- **Where:** `crates/daw-ui/src/clap_ui.rs:643-648` (`theme::Slider::new(...).width(...).label(...)`; no `.reset(p.default_value)` although `ClapParamInfo` exposes `default_value` at `crates/daw-engine/src/clap_host.rs:121`), `:571-572`/`:674` (`param_filter` is never cleared when the editor closes), `:664` (paints `p.display` from the 0.25 s cache while the slider value has already changed).
- **Confidence:** Verified.
- **Reachable path:** Open Parameters…, double-click a knob → nothing resets (checklist 7 expects reset for CLAP params as for built-ins); type a filter, close the window, reopen another plug-in → the old filter still hides parameters; drag a parameter → the numeric label can lag one refresh interval.
- **Impact:** Small usability friction; no data loss. P3.
- **Fix direction:** Pass `.reset(p.default_value as f32)` for writable params; clear `param_filter` when `editor_slot` becomes `None` or when the instance id changes; recompute display text locally (`format_param_value`) or accept the cache interval and show the raw value meanwhile.

#### A10-P3-3 — Build/test hygiene: untested worker/sync modules, unpinned `clack-extensions`, untested release bundle
- **Where:** `crates/daw-plugins/Cargo.toml:10` (`clack-extensions = { version = "0.2", ... }` instead of `.workspace`); zero tests in `plugin_worker.rs`, `clap_sync.rs`, `overdaw-clap/src/lib.rs`; no CI release-bundle job (A10-P2-7).
- **Confidence:** Verified.
- **Reachable path:** A future root bump of `clack-extensions` can compile two versions/feature sets for host and plug-in sides (latent type-split); a regression in the 15 s scan deadline, blacklist, or restart/reactivate path ships without a failing test.
- **Impact:** Latent dependency/ABI drift and an untested high-risk lifecycle. P3.
- **Fix direction:** Inherit `clack-extensions.workspace = true` (keeping the feature list local), add a worker test around a fake hanging child, a `clap_sync` test around restart/GC ordering, and an `overdaw-clap` smoke test that loads the entry and enumerates descriptors.

#### A10-P3-4 — Worker/close lifecycle polish: bounce/freeze not guarded on close; cancelled exports leave staging files
- **Where:** `crates/daw-ui/src/project_files.rs:325-340` (close guard checks `files.export.is_running()` but not `track_render`), `crates/daw-ui/src/track_render.rs:27-33`/`:131-133`, `crates/daw-engine/src/export.rs:377`/`:424` (`AtomicFile` in the destination directory; a SIGKILLed child never drops the staging file), `crates/daw-ui/src/plugin_worker.rs:54-68` (kill path).
- **Confidence:** Verified code paths; orphan-file cleanup on next launch is not implemented in the code I read (no scan for stale staging files).
- **Reachable path:** Start Freeze/Bounce, then close a clean project window; only the export job is considered, so the process exits while the render child is running, leaving `*.tmp`/staging files in the media folder. Cancel a full export during the first seconds: the destination is untouched (good) but the staging file remains.
- **Impact:** Disk litter and a “freeze silently did nothing” surprise; no data corruption. P3.
- **Fix direction:** Include `track_render.is_some()` in the close guard (or cancel it), and add a startup sweep that removes stale `AtomicFile`/`TempPath` staging files older than a threshold in the media/export directories.

### 4. Prior-audit verification — `DEEP_ANALYSIS-2026-12-08-synthesis.md`

Verdicts are against **this** tree (`9dbdb8e`). I re-read the cited code rather than trusting the report. `AUDIT_FINDINGS.md` is absent; the two prior `DEEP_ANALYSIS-2026-12-08*.md` files audit `f8258ab` and are treated only through the synthesis's grouped claims.

#### 4.1 Synthesis P1s

| ID | Verdict | Current evidence |
| --- | --- | --- |
| P1-1 Project guards don't know a recording is in progress | **Still open** | `project_files.rs:197-204` still guards only `is_dirty || gesture_in_progress`; close guard `:325-340` adds export only; `replace_project` still sets `recording.session = None` at `:253`; `finish_save` never finishes a take (`:275-323`). |
| P1-2 Undo/redo/history during recording unguarded; failed finish drops notes | **Still open** | `main.rs:881-936` has no `recording.session` check; `recording.rs:452-476` returns `false` with no status when `add_clip` fails; `:690-698` returns `false` after writing the WAV, orphaning it. |
| P1-3 Takes are RAM-only and written non-atomically | **Still open** | `audio_input.rs:388-407` still `WavWriter::create` on the final path, per-sample writes; `recording.rs:40-48` keeps samples in `Vec<f32>`; `:662-680` still race-scans `!path.exists()` and returns `false` on write failure. |
| P1-4 Clip processing panics if the track is frozen during render | **Still open** | `clip_process.rs:199-214`: immutable `audio_clip` passes for frozen tracks (`model.rs:1656-1663` does not filter frozen), then `.expect("checked clip")` after `audio_clip_mut` filters frozen (`model.rs:1666-1672`); `track_render.rs` still has no `clip_process` guard. |
| P1-5 Load silently truncates and marks the result clean | **Still open** | `model.rs:970-1196` truncates tracks/effects/lanes and clears return content; no return report; `Project` has no schema version; `project_files.rs:249-251` records the sanitized result as clean. |
| P1-6 Hardware All-Notes-Off / sustain never correctly reaches CLAP | **Still open** | `graph.rs:1199-1212` only sets built-in dampers and note-offs held live pitches; no rack CC64/choke; `:1179-1188` sends CC64-down to the armed track only; `clap_host.rs:1398-1418` has choke/CC64-up but is not called from hardware All-Notes-Off; `framework.rs:553-566` has no CC64 case. |
| P1-7 Live third-party CLAP runs in-process; failures silent/permanent | **Still open** | `clap_host.rs:752` unsafe in-process `PluginEntry::load`; process path `:1519-1545`; no `catch_unwind` anywhere; `start_failed` latched at `:1529`; `log_issue_count` (`:493`) has no callers. |
| P1-8 Arrow keys on a focused slider also drive the editors | **Still open, scope corrected** | The slider still consumes arrows only while focused (`theme.rs:2148-2171`) and the timeline still raw-scans (`timeline.rs:2879-2888`, gate `:2631-2634`). But the synthesis's inspector-slider claim is **Not reproducible**: the inspector draws at `main.rs:1921`, before the timeline at `:2001`, and egui `consume_key` removes the event from `input.events`. The remaining double-dispatch is the CLAP parameter window drawn after the editors (`main.rs:2496`); the piano-roll case makes the CLAP slider dead. See A10-P2-8. |

#### 4.2 Synthesis P2s

| ID | Verdict | Current evidence |
| --- | --- | --- |
| P2-1 Renders have no deadline; bounce/freeze also no cancel | **Still open** | `plugin_worker.rs:180` `timeout: None`, `:153-173` `cancel: None`; scan has 15 s at `:33,212`. Full export Cancel at `project_files.rs:925-941`, but no deadline. A10-P2-1. |
| P2-2 Export/truncation ignores plugin tail; freeze length includes export tail | **Still open** | `PluginTail` only stored at `clap_host.rs:457,505`; `tail_changed` set `:638-645`, never read. Export clamps user tail 0–10 s (`export.rs:286-291`); freeze uses `ExportConfig::default()` tail 1.5 s (`track_render.rs:115-122`) and clip length includes it (`:193-218`). Numeric: 8.0 s @120 BPM = 15,360 ticks; +1.5 s = 2,880 ticks → 18,240-tick freeze (9.5 s); a later FullSong export ends 1.5 s late. |
| P2-3 Audio callback drains command/MIDI/CLAP queues unbounded | **Still open** | `graph.rs:1149,1218,1416` `while pop()`; ring capacity 512 at `:30`; `engine_commands.rs:10,20-42,89-108` unbounded `VecDeque` backlogs. |
| P2-4 CLAP event/held-note caps drop silently; dropped params stick | **Still open** | `CLAP_EVENT_CAPACITY=256` (`clap_host.rs:42`), `held_seq_notes: [..; 64]` (`:1139`); `push_param_event` returns false `:1284-1291`; `graph.rs:438-448` marks sent before queueing; `queue_note_on` silently returns `:1301-1306`; note-off saturation escalates to `queue_all_notes_off` `:1339-1342,1398-1418`. |
| P2-5 Count-in clicks ignore tempo changes ahead of the playhead | **Still open** | `metronome.rs:83-92` computes one `beat_samples` from `bpm`; render uses fixed spacing `:145-166`; caller passes `sequencer.bpm()` at `graph.rs:1255-1259`. Numeric: 120 BPM → 24,000 frames/beat @48k; a tempo point at beat 2 to 60 BPM should put beats 3/4 at 1.5/2.5 s, actual 1.0/1.5 s. |
| P2-6 SMF import/export drops meter, CC, bend, channel identity | **Still open** | `midi.rs:90-137` handles only Tempo/TrackName/NoteOn/Off; export writes project meter `:193-209`; import adoption rules `model.rs:1556-1564`; clip length uses existing signature `:1566-1577` (3/4 2,880 ticks into 4/4 → 3,840). |
| P2-7 Truncated/corrupt audio decodes as a silent prefix | **Still open** | `audio_file.rs:129-138` `DecodeError => continue`, `IoError => break`; `:209-222` returns `Ok` on any non-empty prefix with no truncation flag. |
| P2-8 No aggregate memory bound for decoded media or takes | **Still open** | Per-clip 512 MiB cap `audio_file.rs:150-155`; `AudioBufferCache` prune by reference only `:285-395`; second stretched copy per follow-tempo clip `:289,316-323`; RAM-only takes `recording.rs:40-48`; `recording_to_decoded` second copy `audio_input.rs:350-364`. |
| P2-9 Multi-port CLAP plugins silently misrouted | **Still open** | `clap_host.rs:1608-1635` keeps only channel counts; input only port 0 `:1489-1495`; output only port 0 `:1552-1564`; no `IS_MAIN`/flag selection, no warning. |
| P2-10 Latency change forces live restart / generic export abort | **Still open** | Latency read once at activation `clap_host.rs:1177-1184`; change folds into restart `:884-893`; export aborts with `ExportError::LatencyChanged` `export.rs:402-404` naming no plug-in. |
| P2-11 Built-in kernels: tick-0 stale params, unsmoothed steps | **Still open** | `framework.rs:436-481` updates `self.params` then dispatches events; `Drums::trigger` uses `self.params` (`drums.rs:149-151`) before `render` refreshes it (`:339-355`); `delay.rs:84-90`, `reverb.rs:133-142`, `chorus.rs:82-88` read raw params per chunk. |
| P2-12 Floating editors never receive a scale factor | **Still open** | No host `set_scale` (only test mock `clap_host.rs:2311`); `request_resize` no-op `:532-538`; `open_editor` `:950-967`. Cocoa exempt. A10-P2-4. |
| P2-13 Hand-editing an automated CLAP param fights its Read lane | **Still open** | `clap_ui.rs:727-746` sends `SetParam` without touching the lane; `graph.rs:1455-1465` `forget_sent_params` re-queues automation. No UI sets `enabled=false` on manual edit. |
| P2-14 CLAP state lifecycle gaps | **Still open (all four)** | (a) `perform_undo` snapshots `main.rs:883`, positive redo/jump do not `:895-905,908-928`; (b) stateless `save_state` returns `Ok(empty)` `clap_host.rs:850-863`; (c) `clap_sync.rs:146-152` `let Ok(blob)` ignores save errors; (d) incompatible blob fails mount `clap_host.rs:816-820` and aborts export `export.rs:349-364`. |
| P2-15 Saving mid-gesture orphans the history gesture | **Still open** | `project_files.rs:308` clears `gesture_in_progress` without `history.end_gesture`; `history.rs:76-98` leaves `gesture_start` active. |
| P2-16 Escape has no innermost-first routing and cannot cancel recording | **Still open** | `keyboard_input.rs:68-70` unconditional `panic_all`; `blocks_editor_keys` only covers dialogs/pickers (`project_files.rs:62-73`); no `finish_recording(_, false)` caller exists. |
| P2-17 Stale `EditorFocus::Mixer` after project replace/import | **Still open** | `replace_project` sets `bottom_tab = PianoRoll` but not `editor_focus` (`project_files.rs:232-264`); in-frame fix-up `main.rs:2006-2012` misses replacements that happen before `previous_tab` is captured (`poll_file_jobs`/`poll_media` at `:1306-1307`); media import sets only `bottom_tab` (`media.rs:257`). |
| P2-18 Project file identity: CWD shadowing, bundle relativisation, unidentified recovery | **Still open** | `resolve_project_paths` picks CWD when project-relative is missing and CWD-relative exists (`project_files.rs:1122-1137`); save relativizes CLAP paths `:278-298` while load trust gate requires search paths (`clap_host.rs:742-751`); recovery dialog shows no origin/time (`project_files.rs:545-575`). |
| P2-19 Unbounded/unclamped trust boundaries | **Still open** | Whole-file reads: project `model.rs:1223-1227`, SMF `midi.rs:180-183`, recovery `project_files.rs:581-583`; clipboard raw serde `clipboard.rs:52-55`; paste pushes raw clips `:195-240`; `end.div_ceil(bar)*bar` `:356`. |
| P2-20 Per-frame whole-project work defeats CoW | **Still open** | Inspector `clap_ui.rs:92` `track_mut` + `:138` `drain(..)` + `:395-397` put-back; `Shared::deref_mut` `shared.rs:54-58` `Arc::make_mut`; `saved_project`/history keep tracks shared; piano-roll drags set `sequence_dirty` per frame (`piano_roll.rs:1811,1828,1890`); undo/redo labels rebuilt per frame (`main.rs:1611-1640`). Order-of-magnitude: a 10k-note track copies ≥240 KB per frame, ~14 MB/s at 60 fps while the inspector is open (unmeasured). |
| P2-21 Scan duplicates built-ins and is sequential/uncancellable | **Still open** | `plugin_worker.rs:188-220` seeds `builtin_clap_plugins()` then appends scanned entries with no ID dedup; host dedup is per `(path,id)` (`clap_host.rs:351`); scan is sequential, no cancel, 15 s/bundle. Installing the repo's own `OverDAW.clap` duplicates every built-in. |
| P2-22 CI never compiles declared backends, macOS, or standalone bundle; named modules untested | **Still open** | `ci.yml:16-17,30-32`; zero tests in `plugin_worker.rs`, `clap_sync.rs`, `audio_settings.rs`, `keyboard_input.rs`, `status_bar.rs`, `tempo_lane.rs`, `track_inspector.rs`, `overdaw-clap/lib.rs` (verified `grep -c`; workspace total 216). A10-P2-7/A10-P3-3. |
| P2-23 Installer/build scripts can destroy a working install; exit codes unchecked | **Still open** | `install-free-clap-plugins.ps1:77-78` deletes before copy; `:90-92` no installer exit check; no checksums; `build-overdaw-clap.sh:11-14`/`.ps1:13` hardcode `target/release` and overwrite in place. A10-P2-2. |
| P2-24 Audio-backend switch never invalidates input-device list | **Still open** | `recording.rs:70,88` `inputs_listed` latch; set only at `audio_settings.rs:112-116`; `start_audio_device` refreshes outputs at `main.rs:658` but not inputs. |

**Regressed:** none found on this branch. The only correction is that P1-8's inspector-slider half is **Not reproducible** as written; the CLAP-window half remains.

#### 4.3 Prior `f8258ab` P0/P1 claims (grouped)

Both prior reports were written against `f8258ab` (36+ commits ahead). I re-checked feature presence with `grep -rEli` across `crates`:

| Prior claim group | Verdict at `9dbdb8e` | Evidence |
| --- | --- | --- |
| Looped/warped clips, loop-length preservation, warp split mappings, section insert/delete/duplicate, return stems, chord/arpeggiator, Note FX, Sampler, touch/latch automation, groups, EnvFollower, sidechain, take lanes, parked takes, save-take-as | **Obsolete (feature absent)** | `loop_offset|loop_length|looped`, `warp`, `insert_time|duplicate_time|delete_time`, `export_stems|ReturnStem`, `Arpeggiator|Chord`, `Touch|Latch`, `sidechain`, `parked|park_take`, `GroupBus|group_id|groups` all return zero source hits; `section` only matches UI “section” labels (inspector/theme). |
| Codex P0 “protect project media when saving a parked take”, “bound loop preparation before opening a project” | **Obsolete (feature absent)** | No parked-take or looped-clip representation in this tree. |
| Guard-Save/undo-during-recording take loss | **Still open (equivalent, different mechanism)** | Synthesis P1-1/P1-2 above; `f8258ab`-specific mechanism is absent, but the current guard gap is real. |
| Hardware panic leaves CLAP sustaining / CC64 armed-only | **Still open** | Synthesis P1-6 and `graph.rs:1179-1188`. |
| In-process live CLAP isolation | **Still open** | Synthesis P1-7. |
| Codex P1 “reject non-recordable targets and relink inactive takes” | **Done (equivalent)** | Return/frozen recording rejected with status (`recording.rs:304-318`); relink rewrites all referencing clips (`media.rs:260-280`). |
| Codex P1 “defer Mixer removal / freeze insert controls” | **Done (equivalent) where applicable** | Inspector short-circuits frozen tracks (`track_inspector.rs:67-79`) and the rack is not drawn; chain edits snapshot states before mutation (`clap_ui.rs:404-405`). Mixer-specific f8258ab UI does not exist here. |
| Prior “379/380 tests green”, “RT Healthy”, ID exhaustion severity | **Wrong/overstated for this tree** | Workspace has 216 `#[test]`s (215 pass + 1 ignored per synthesis's run); no test run was permitted in this audit. |

### 5. Leads not yet traced (hypotheses, not findings)

- Whether the lane-index drift (A10-P2-5) also breaks `AutoParam::next()` cycling and `automation_view` after an **undo/redo** that restores a different chain order; the same positional assumption likely applies.
- Whether a stale `Automation_view` can make `param.exists` return true for a lane whose `(slot,param_id)` no longer exists but whose index is still < len; the title would be wrong while `lane()` returns the other parameter. Needs a small unit test.
- Whether egui's `Context::memory(|m| m.focused())` can be used as a single focus-priority gate without breaking the timeline's intentional raw scans; needs a prototype and interaction test.
- Whether `set_scale` must be called before `create` for floating windows in major plug-ins (Surge XT, Vital, Dexed); the clack docs only require it for embedded windows, so this is plug-in-dependent.
- Whether killed render/export children leave staging files that a later launch can identify safely (no startup sweep found); needs a filesystem test.
- Whether `Expand-Archive` on Windows PowerShell 5.1 is zip-slip-safe for these manifests; not tested (PowerShell 7/.NET behavior differs).
- Whether `Find-Asset`'s 15-release window actually fails for any manifest entry (depends on each repo's release cadence); needs a live GitHub API run.
- Whether per-frame `Button` text layout and `Slider` `layout_no_wrap` are measurable costs; no profiling was allowed.

### 6. Unknowns needing a device, ear, or manual DAW run

- **CLAP editor DPI:** Windows 125/150/200% and X11/Wayland scale behavior with one scaling-aware and one scaling-unaware plug-in (A10-P2-4).
- **Shortcuts window at 960×600 / 125–150%:** actual clipping and whether the close control is reachable (A10-P2-6).
- **Arrow double-dispatch feel:** Tab into a CLAP slider, press arrows with a clip selected, verify selection + parameter behavior (A10-P2-8).
- **Render hang:** reproduce with a deliberately hanging test plug-in; confirm timeout/cancel semantics and orphan staging files (A10-P2-1).
- **Scan blacklist false positives:** cold/slow disk or antivirus delay >15 s for a large plug-in; confirm the plugin disappears and no status is shown (A10-P2-3).
- **Installer credentials on Windows PowerShell 5.1 vs 7:** documented behavior says Authorization is stripped on redirect; confirm with a proxy/log before changing the script.
- **Font rendering/licensing metadata:** visual comparison at 100/150% and OFL notice placement in a shipped build; no glyph audit was done.

### 7. Top 3 risks in this lane and verdict

1. **Renders can wedge forever with no deadline or cancel (bounce/freeze especially).** `crates/daw-ui/src/plugin_worker.rs:180` (`timeout: None`), `:153-173` (`cancel: None`), `crates/daw-ui/src/track_render.rs:90-93` (single job slot). This is the highest-impact functional gap in the worker; the scan path already proves the 15 s deadline pattern.
2. **A single transient scan failure silently hides a plug-in permanently.** `crates/daw-ui/src/plugin_worker.rs:206-213` skips any bundle whose `(path, mtime)` was recorded after a timeout/crash, with no failed-list UI, status, or clear/retry path.
3. **The installer can delete a working plug-in and executes unverified binaries without checking installer success.** `scripts/install-free-clap-plugins.ps1:77-78` (delete before copy), `:90-92` (run `.exe`, no exit code), and no checksums; the credential/redirect path itself is clean (PowerShell strips `Authorization` by default).

**Subsystem verdict:** The presentation layer is cohesive and the theme's contrast/formatting tests are strong; the build manifests respect the dependency direction. The risk is concentrated in asynchronous plug-in worker lifecycles (render deadline/cancel, scan blacklist), CLAP GUI integration (scale, panic isolation, positional automation lanes), and packaging/CI coverage — not in the theme system itself. No new P0/P1 in this lane; the previously reported in-process live-CLAP risk (synthesis P1-7) remains the highest-severity open item and is unchanged at `9dbdb8e`.

---
