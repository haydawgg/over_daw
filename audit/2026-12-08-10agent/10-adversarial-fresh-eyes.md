# OverDAW Deep Analysis — 2026-12-08 — A10 Adversarial / Fresh Eyes

- **Mode / scope:** `full` (checklists 1–9) with an adversarial, cross-cutting lens (lifecycle state machines, concurrency, data safety, untrusted input, numerics) and an independent `verify` of every prior P0/P1. Read-only: no source or config changed.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"), branch `polish/m3-ui-followups`. Working tree dirty only with untracked `.opencode/`, the root `DEEP_ANALYSIS-2026-12-08*.md` files, and `audit/` (pre-existing; other agents' in-progress files in `audit/2026-12-08-10agent/` were not used as evidence).
- **Commands run:** none — the parent owns `cargo` and the shared `target/`. I did not run `fmt`, `clippy`, `test`, or a build. All conclusions are static reads plus the egui/clack-host dependency source where the repo's behaviour depends on their contracts. The prior synthesis' parent-run gate (215 passed, 1 ignored; fmt/clippy clean) is recorded there, not re-run here.
- **Metrics:** `scripts/metrics.ps1` is Windows-only and was not run. A bash inventory is in the appendix; all 60 `.rs` files, six `Cargo.toml`s, CI, scripts, manifests and root docs were read.

## Executive summary

The first-party audio callback and the core timing/PDC arithmetic are still the strongest parts of this branch; the project/export write cores are genuinely staged and atomic. The risks remain in lifecycles the atomic core does not cover: an in-progress take is invisible to every project/undo/save guard and lives RAM-only until Stop (P0-1/P0-2), a freeze can panic a clip-process completion on the UI thread (P1-1), and load still silently truncates then marks the result clean (P1-2). Two prior P1s were omitted from the synthesis and are still open at `9dbdb8e`: CLAP nodes are torn down by dropping the engine on the UI thread during a device switch (P1-5), and held Space/Ctrl+Z repeat because global shortcuts use `consume_key` (P1-6). I also found a real automation timing error under mixed plugin latencies (P1-8) and confirmed the known focus-routing defect (P1-7). **Single most important next fix:** put `recording.session.is_some()` into `request_project_action`, the window-close guard, and `perform_undo`/`perform_redo`/`jump_history`, and make a successful guard-Save finish the take before saving.

## Findings

Ordering: P0 → P3. One block per issue. A prior-reported issue is explicitly marked **still open** rather than presented as new; anything absent from this tree is in the verdict table, not in Findings.

### P0-1 — Live take is invisible to project/close/save/undo guards; ordinary clicks lose it

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` checks only `is_dirty || gesture_in_progress`), `:325-340` (close poll checks dirty/gesture/export only), `:253` (`replace_project` sets `recording.session = None`), `:275-323` (`finish_save` never finishes a take); `crates/daw-ui/src/main.rs:881-936` (undo/redo/history jump, no session check), `:1282-1294` and `:1895-1912` (record/stop paths); `crates/daw-ui/src/recording.rs:391-477` (`finish_recording` consumes the session), `:617-721`.
- **Confidence:** Verified — static trace of the guard predicates, every project action, and both finish paths. The prior synthesis lists this as P1-1/P1-2; under the template's severity guide (data loss) it is P0.
- **Reachable path:** save a project clean → Record (MIDI or audio; take lives only in `RecordSession`, never marks dirty) → Ctrl+S (`keyboard_input.rs:56`) or File ▸ Save, **or** File ▸ New/Open/Demo, a dropped `.json`, the window X, or Undo/Redo/History. The guard sees a clean project and applies the action immediately. If the project was dirty, the guard's Save writes the pre-take `self.project` clone, sets `saved_project`/`is_dirty=false` (`project_files.rs:303-308`), and then applies the action; every choice except Cancel loses the take.
- **Impact:** unrecoverable loss of a just-performed take through the exact dialogs that exist to protect unsaved work; no status message when the eventual `add_clip`/`add_audio_clip` fails (MIDI `recording.rs:452-476` returns `false`; audio `:690-698` returns `false` after the WAV was written).
- **Fix direction:** include `self.recording.session.is_some()` in `request_project_action` and the close predicate; guard-Save must `finish_recording(true)` through the normal before-snapshot wrapper (`main.rs:1282-1294`); refuse undo/redo/jump-with-session with a status (reuse the track-delete guard at `main.rs:2126-2129`); always set a status when finish-insert fails. Test: clean project + live session → New prompts and leaves the session/take intact; Ctrl+S mid-take is either blocked or commits the take.

### P0-2 — Takes are RAM-only and written non-atomically; disk-full/kill at Stop loses the performance

- **Where:** `crates/daw-ui/src/recording.rs:40-48` (`AudioTake.samples: Vec<f32>`), `:662-680` (name chosen by `!exists()` scan, then `write_recording_wav` to the final path), `crates/daw-engine/src/audio_input.rs:388-407` (`hound::WavWriter::create(path, spec)` directly on the destination, per-sample writes, no staging), `crates/daw-ui/src/recording.rs:391-394` (`session.take()` before the write).
- **Confidence:** Verified — static read; the existing `file_io` core is staged (`daw-core/src/file_io.rs:29-37`) and is not used on this path.
- **Reachable path:** record a long take → disk full/quota/permission change/process kill during Stop, or crash during the take. `WavWriter::create` truncates the final name; on write error `finish_audio_take` returns `false` and drops `samples` with no retry. A crash during recording loses the entire RAM buffer; recovery snapshots serialize only `Project` and only while dirty (`project_files.rs:379-391`), so they cannot contain a take.
- **Impact:** lost performance and a plausible-looking truncated WAV; long takes also consume RAM unbounded (~1.4 GB/hour at 48 kHz stereo f32).
- **Fix direction:** stage through `AtomicFile` with no-clobber commit and a `BufWriter`; park failed PCM for retry; stream long takes to a staging WAV. Prove with fault injection: destination remains byte-identical after a forced failure, and the parked take can be retried.

### P1-1 — Clip processing panics if its track is frozen during the render (still open)

- **Where:** `crates/daw-ui/src/clip_process.rs:199-214` — staleness uses `Project::audio_clip` (which does **not** filter frozen tracks, `model.rs:1658-1663`), then `audio_clip_mut(...).expect("checked clip")` (which does filter frozen, `model.rs:1666-1672`); `crates/daw-ui/src/track_render.rs:73-136` starts a freeze without checking `clip_process`.
- **Confidence:** Verified — the two accessors differ by exactly the frozen filter; the freeze path leaves the original `audio_clips` retained under `track.frozen` (`model.rs:514-516`), so the first check succeeds and the second returns `None`.
- **Reachable path:** select an audio clip → Process Audio ▸ Reverse/Normalize/Pitch (worker runs seconds) → freeze that track from the track menu before the worker completes → next `poll_clip_process` panics on the UI thread.
- **Impact:** application crash; unsaved edits since the last save/recovery can be lost, and the processed temp file is orphaned.
- **Fix direction:** treat `None` as stale (drop temp, count it) or block freeze while `clip_process.is_some()`. Test: start a process job, freeze between request and poll, assert no panic and the original clip is unchanged.

### P1-2 — Opening a project silently truncates it and marks the truncated result clean (still open)

- **Where:** `crates/daw-core/src/model.rs:830-850` (`Project` has no schema `version`); `:970-1196` (`sanitized` truncates tracks at `:971`, effects at `:1115-1119`, param lanes at `:1138`, clears return clips/audio/frozen/instrument/sends at `:1145-1153`, demotes excess returns *after* clearing at `:1155-1164`); `crates/daw-ui/src/project_files.rs:216-224` (load), `:232-265` (`replace_project`), `:249-251` (`saved_project = project.clone()`, `is_dirty=false`).
- **Confidence:** Verified — code path and post-load clean-state assignment.
- **Reachable path:** open a project saved by a build with a higher ceiling (the sibling `f8258ab` line) or hand-edit/import JSON over the limits (17+ tracks, >4 inserts, >4 returns, >8 lanes). `sanitized` drops data with no report; `replace_project` treats the result as the clean saved state, so the next save makes the loss permanent. Unknown enum variants fail the whole load instead; unknown fields are silently dropped by serde.
- **Impact:** silent, permanent arrangement loss on a routine Open.
- **Fix direction:** `sanitized` returns a drop report; surface counts in the Open status and mark a repaired load dirty; add a `version` field (default 1, warn when newer than supported). Test: a 17-track JSON loads with a warning, is dirty, and a second Save preserves the report.

### P1-3 — Hardware All-Notes-Off/CC123 leaves CLAP sustain latched; built-ins ignore CC64 (still open)

- **Where:** `crates/daw-engine/src/graph.rs:1199-1212` (hardware `LiveMidiEvent::AllNotesOff` clears the built-in damper and sends note-offs only for still-held `midi_held_track` pitches; no CLAP choke/CC64), contrast the UI panic at `:1231-1234` → `clap_host.rs:1398-1418` (choke + CC64-up); hardware CC64-down is sent to the armed track only at `graph.rs:1178-1189`, while note-offs are routed to `midi_held_track` at `:1167-1176`; `daw-plugins/src/framework.rs:528-569` has no CC64 case (only CC120/CC123), so a built-in CLAP instrument ignores pedal even when the host sends it.
- **Confidence:** Verified for the routing and missing CC64 handling; audible outcome Likely.
- **Reachable path:** hold a sustain-pedal note on a CLAP instrument → release the key (the plugin latches it) → hardware CC123/CC120/0xFF. The synth damper clears and live held keys are released, but the plugin has already latched the released note and receives no pedal-up/choke; it rings until the pedal is lifted or the UI panic is used. Arm-switch between note-on and pedal-down misroutes sustain because CC64-down follows `armed_id`.
- **Impact:** the emergency stop fails for precisely the stuck-note case; mounting FM Keys breaks a working sustain workflow.
- **Fix direction:** on hardware All-Notes-Off, send per-instrument latched note-offs + CC64=0 without choke (sequencer notes must survive; cf. `graph.rs:2479-2519`); broadcast CC64-down to tracks owning live pitches; add a damper latch in the framework. Test CC64 + key-up + hardware CC123 → silence, sequenced drone untouched.

### P1-4 — Live third-party CLAP runs in-process on the audio thread with no panic isolation (still open)

- **Where:** `crates/daw-engine/src/clap_host.rs:752` (`unsafe { PluginEntry::load(&path) }` in the UI process), `:1525-1545` (`ensure_processing_started`/`process` on the callback, reached from `graph.rs:687-705` / `host.rs:279`), `:1529` (`start_failed` latched and never reset), `:493` (`log_issue_count` has no callers); `crates/daw-engine/src/graph.rs:1415-1481` (CLAP command drain); no `catch_unwind` anywhere in the workspace (grep: zero hits). Scan (`plugin_worker.rs:202-219`) and export are subprocess-isolated; live load/process is not.
- **Confidence:** Verified mechanism; crash/hang likelihood depends on the plug-in.
- **Reachable path:** mount any external `.clap` / open a project that references one; native `start_processing`/`process`/`stop_processing`, state load, parameter enumeration and the native GUI all execute in the DAW process. A segfault/hang kills or wedges the app; a panic unwinds through the callback. A returned start error leaves the node silent until remount (`start_failed`), with no UI badge.
- **Impact:** one buggy plug-in can lose unsaved edits (recovery bounds, not prevents) or freeze playback.
- **Fix direction:** interim `catch_unwind` around load/process/start/stop and UI state calls, node silent + rack badge on failure, surface `start_failed`/log counter, retry on reactivation; long-term out-of-process hosting. Test with a test plug-in that panics in `process` and one that returns start failure.

### P1-5 — Device switch/teardown drops mounted CLAP nodes on the UI thread without an audio-thread stop (prior A1 P1; omitted from synthesis)

- **Where:** `crates/daw-ui/src/main.rs:615-630` — `start_audio_device` sets `self.audio_host = None` (drops the CPAL stream and callback-owned `AudioEngine` with every still-mounted `ClapAudioNode`), then `self.channels = None`, `self.clap.mounted.clear()`, `self.clap.instances.clear()`; contrast the correct retirement path `crates/daw-ui/src/clap_sync.rs:16-43` + `clap_host.rs:1577-1591` (`stop_processing` then `deactivate_node`), which only handles nodes already returned through `clap_garbage_rx`. Same sequence in `Drop for DawApp` (`main.rs:242-255`).
- **Confidence:** Verified for the code sequence and clack-host 0.2.0 contract (read `~/.cargo/registry/.../clack-host-0.2.0/src/plugin/instance.rs:232-249` and `plugin.rs:392-400`): a started processor is dropped without `stop_processing`; `PluginInstanceInner::drop` auto-deactivates only when it is the sole Arc owner, and `deactivate_with` then calls the plug-in's `stop_processing` on the UI thread. If the engine/stream is dropped asynchronously and still holds an Arc, the instance is deliberately leaked instead. Unknown whether a given third-party plug-in crashes on the main-thread call.
- **Reachable path:** Audio & MIDI Settings → change backend/output, or Reconnect (`audio_settings.rs:51-53,81-83,95-98`), or quit, with external CLAP plug-ins mounted. Nodes already in `clap_garbage_rx` are correct; still-mounted nodes are not.
- **Impact:** thread-rule violation, possible crash/undefined native state, or a leaked plug-in instance on device switch/quit.
- **Fix direction:** before `audio_host = None`, enqueue `SetNode{None}` for every mounted slot, pump the engine until each node arrives in `clap_garbage_rx` (where `retire_clap_garbage` calls `stop_processing` on the audio thread), then drop the stream and deactivate the instances. Test with the existing lifecycle test plug-in asserting `start_processing`/`stop_processing`/`deactivate` order and thread, plus a manual device switch with an editor open.

### P1-6 — Held Space/Ctrl+Z/Ctrl+T repeat: playback flickers and history/tracks flood (prior A6/A7 P1; omitted from synthesis)

- **Where:** `crates/daw-ui/src/keyboard_input.rs:48-65` — global redo/undo/save and Space use `input.consume_key(...)`, which egui 0.38 documents as including key-repeat events (`egui-0.38.0/src/input_state/mod.rs:743-754`); `:36` and `timeline.rs:2637` likewise use `consume_key` for Ctrl+T/Ctrl+Shift+D. The repeat-safe helper `main.rs:2663-2670` (`key_pressed_once`) filters `repeat: false` but is not used for these global shortcuts.
- **Confidence:** Verified — API behaviour read from the exact egui version in `Cargo.lock`; the repo's own helper demonstrates the intended filter.
- **Reachable path:** hold Space → after the OS repeat delay, each repeat toggles play/pause (transport flicker); hold Ctrl+Z → one undo per repeat, flooding the 100-entry history; hold Ctrl+T → adds tracks up to `MAX_TRACKS`. Ctrl+S repeats saves. All occur while the UI is focused and no dialog/text edit is open.
- **Impact:** wrong transport state and lost edit granularity from ordinary key holds; track spam is undoable but surprising.
- **Fix direction:** one `consume_key_once` helper that ignores `repeat` for all global shortcuts (Space, undo/redo, save, track add/duplicate); keep repeat for sliders/arrow nudges where continuous input is intended. Test a frame containing a repeat Space event and assert exactly one toggle.

### P1-7 — Editor shortcuts ignore a focused non-editor control; timeline raw scans bypass consumption (still open)

- **Where:** `crates/daw-ui/src/timeline.rs:2632-2634` (`owns_shortcuts` is only editor focus + `clip_has_focus || !text_edit_focused()`), `:2869-2886` (`navigate_clips` uses `key_pressed_once`), `:2651-2660` (Delete/Backspace/M/F2 also via the raw helper); `crates/daw-ui/src/main.rs:2663-2671` scans `input.events` and never consults consumed keys; `crates/daw-ui/src/theme.rs:2148-2171` consumes arrows only while a slider `has_focus()`; draw order `main.rs:1921` (inspector) → `:2387-2437` (piano roll) → `:2496` (CLAP editor); `piano_roll.rs:875-900` uses `consume_key` (so it does not double-handle arrows) and `clap_ui.rs:643-658` draws CLAP parameter sliders after the piano roll.
- **Confidence:** Verified for the timeline raw-event bypass; Likely for the CLAP-window ordering consequence (requires a focused CLAP parameter slider and the piano roll block to run first). The prior synthesis' P1-8 covers the slider arrows; this is the current, more precise mechanism.
- **Reachable path:** focus an inspector volume/pan slider → ArrowLeft/Right: the slider consumes the arrow for its own nudge, **and** the timeline's raw scan also moves clip selection (and Alt+arrows move the clip). Focus a CLAP parameter slider in the floating window → ArrowLeft/Right: the piano roll's earlier `consume_key` moves selected notes, so the apparently focused CLAP slider does not move. Press Delete/Backspace while any focused non-text control (slider/button/DragValue) is active and a clip/note is selected → the raw scan deletes the selection.
- **Impact:** accidental clip/note edits while keyboard-adjusting controls; a focused plug-in control that ignores arrows; violates checklist 7 (“shortcuts go to the focused editor/control”).
- **Fix direction:** one consume-based dispatcher; editors require that no non-editor widget owns egui focus (or dispatch to the focused widget first); replace raw scans with consumed-key checks and stop deciding ownership from `text_edit_focused()` alone. Tests per surface: slider focused + ArrowRight ⇒ value changes, selection unchanged; CLAP slider focused + ArrowRight ⇒ slider changes, notes unchanged; button focused + Delete ⇒ nothing deleted.

### P1-8 — Fader automation is read at the longest chain latency for every track, shifting automation on shorter-latency tracks (new)

- **Where:** `crates/daw-engine/src/graph.rs:390-451` — `latencies()` gives `(track_latency, return_latency)` maxima (`:243-283`), then every instrument track uses `fader_delay = track_latency` (`:405-409`) and every return uses `track_latency + return_latency`, regardless of that track's own chain; the fader is applied after the track chain but before `track_compensation` (`:709-760`), so its input content is at `S - own_chain`. The existing test `automation_is_read_at_the_latency_of_each_stage` (`graph.rs:1761-1836`) uses a single track whose chain **is** the maximum and a return whose chain is the maximum, so it cannot see the discrepancy.
- **Confidence:** Likely — deterministic arithmetic; audibility depends on a latent plug-in and the automation shape. The mechanism is Verified by tracing the render stage order.
- **Reachable path:** mount any external plug-in that reports latency (lookahead limiter, linear-phase EQ, CLAP PDC) on one track; leave another track with no/short inserts. Put a volume or pan fade on the short-latency track. With a 65,536-frame reported latency, the short track's fader reads the lane 65,536 frames (1.37 s at 48 kHz) earlier than its content, so the fade starts/completes 1.37 s late relative to its audio; a return fader is offset by `return_latency - its own effects`. The error also applies to stems/freeze renders and grows with the chain cap (`MAX_CHAIN_LATENCY` 131,072; total track+return up to 262,144).
- **Impact:** volume/pan automation is visibly and audibly out of time with the audio on every track whose chain is shorter than the longest one; the worse the first latent plug-in, the worse every other track's automation.
- **Fix direction:** compute the fader delay from the same track's own `track_latencies` (`instrument + effects` for instrument tracks; `effects` for returns) instead of the global maxima; keep the param-stage delays for inserts as they are. Test with the existing latency test plug-in: two tracks, one with 37-sample latency and one with none, assert the no-chain track's requested delay is 0 (or render a ramp and compare it to a no-plugin project). Add the analogous return case.

## P2 findings

### P2-1 — Recorded take integrity: input-ring overflow splices silently and input stream death is never surfaced (prior 04 P1-2, re-rated P2)

- **Where:** `crates/daw-engine/src/audio_input.rs:157-185` (`Capture::push`: when the 4-second ring has < 2 slots, the frame is skipped and `dropped` incremented), `:109-117` (`drain_into` just appends), `:136-138` (`error_count` never read by the UI); `crates/daw-ui/src/recording.rs:568-614` (drains into the take), `:630-635` (`finish_audio_take` only reports the total dropped count in a status string; it does not pad/align).
- **Confidence:** Verified for the mechanism; the impact needs a UI stall >4 s or a device error (Likely).
- **Reachable path:** record audio while the UI stalls (large project save/serialization, debugger, system sleep) for >4 s → frames are dropped rather than replaced with silence → the take is shorter and every later sample is early relative to the timeline; the status says frames were lost only at Stop. If the input stream errors/stops, `drain_into` simply returns nothing and recording continues; `error_count` has no caller.
- **Impact:** a splice/desync baked into the clip with no opportunity to correct it; silent input death can produce a mostly silent take that is still accepted.
- **Fix direction:** record sample-frame positions with the ring data and fill gaps with silence (or stop the take on overflow), surface `dropped_frames`/`error_count` live and on the take; add a test that pushes a gap into a mock capture and checks total duration and alignment.

### P2-2 — Export/bounce/freeze has no deadline; freeze/bounce has no cancel or progress (prior 04 P1-3, synthesis P2-1)

- **Where:** `crates/daw-ui/src/plugin_worker.rs:175-186` (`run_render` launches with `timeout: None`), `:153-172` (`render_track` passes `cancel: None`), `:33,212` (scan alone has a 15 s deadline); `crates/daw-ui/src/track_render.rs:90-93` (job slot held) and `main.rs:1310-1313` (poll only every 100 ms); full-song export has a manual Cancel (`project_files.rs:925-941`) but no deadline/progress.
- **Confidence:** Verified; a hanging plug-in in `process()` wedges the render until app restart.
- **Reachable path:** bounce/freeze or export a project with a plug-in that hangs in `process`/`start_processing` (or a subprocess that never exits); the worker child is only killed on manual Cancel (export) and never for freeze/bounce.
- **Impact:** the UI remains responsive but the job slot and temp file are held forever; export cannot be completed; no progress indication.
- **Fix direction:** pass a launch deadline and idle/no-heartbeat timeout for every render, add Cancel to freeze/bounce, and report frame progress through `result.json`/heartbeats. Test a test plug-in that sleeps past a short deadline.

### P2-3 — Project-relative media resolution can bind the launch directory; recovery identity is not shown; saved bundles fail the load trust gate (prior 04 P1-4 / synthesis P2-18)

- **Where:** `crates/daw-ui/src/project_files.rs:1122-1151` (`resolve`: if the project-relative path is missing and the same relative path exists under CWD, the CWD file wins and is absolutised into the project); `:148-184` (recovery chooses the newest snapshot across all projects), `:100-104` (snapshot stores only `origin`, no time), `:545-575` (dialog shows neither origin nor snapshot time); `:278-298` (save relativises CLAP bundle paths under the project folder) vs `crates/daw-engine/src/clap_host.rs:742-751` (load only trusts bundles inside CLAP search paths).
- **Confidence:** Verified — lexical/`absolute` logic and the trust-gate comparison.
- **Reachable path:** open a project whose relative sample is missing but the same name exists in the process CWD → the wrong audio is bound and then saved into the project; have two projects with recovery snapshots → the newest snapshot from the other project is offered without identifying it; save a project with an external plug-in next to the project file → reopening silently refuses to mount it (“Install the plugin in a configured CLAP directory…”).
- **Impact:** wrong audio in the project, recovering the wrong project, and apparently missing plug-ins after moving a project.
- **Fix direction:** resolve only against the project folder (missing stays missing and is surfaced); store `origin` + timestamp + project name and show them in the Recovery dialog; store bundle paths unrelativised (or accept a project-local bundle only with an explicit user-approved path). Tests for all three.

### P2-4 — Async audio import can land on a different track after Undo reuses its ID (new)

- **Where:** `crates/daw-ui/src/media.rs:12-17` (`MediaUse::Import { track_id, tick }`), `:160-162` (request captures only the ID), `:220-258` (reply checks only `track.accepts_clips()`), `:69-74` (`MediaLoader::reset` is called only by project replacement); `crates/daw-ui/src/main.rs:881-936` (undo/redo/jump never reset the loader); `crates/daw-core/src/history.rs:101-114` (undo restores the project's `next_id`).
- **Confidence:** Verified by trace; reachability needs a slow decode plus an ID-reusing Undo/New track.
- **Reachable path:** import a large audio file onto track B (worker decodes it) → Undo the edit that created B (or undo back to before B) → create track C, which reuses B's ID because Undo restored `next_id` → the completed import adds its clip to C. The reply has no project generation or track-identity check.
- **Impact:** audio appears on the wrong track, with the wrong name/color, after an ordinary Undo/create sequence; undoable but confusing.
- **Fix direction:** tag requests with a project revision and the track's creation generation (or cancel imports on any project mutation); validate the target's identity, not only `accepts_clips`. Test with a mock loader that completes after an undo and track recreation.

### P2-5 — Saving mid-gesture leaves an orphaned history gesture (still open)

- **Where:** `crates/daw-ui/src/project_files.rs:303-308` (`finish_save` sets `gesture_in_progress = false` without `history.end_gesture`); `crates/daw-core/src/history.rs:76-98` (`begin_gesture` ignores a new start while `gesture_start` is `Some`; `end_gesture` is the only consumer); `crates/daw-ui/src/main.rs:2481-2493`/`2734-2766` (frame commit).
- **Confidence:** Verified logic trace.
- **Reachable path:** start dragging a fader/slider → Ctrl+S/ File Save before releasing → `gesture_in_progress` is cleared but `UndoHistory::gesture_start` remains the pre-drag snapshot; the release and the next gesture are then coalesced against the stale start, so the drag is effectively un-undoable and the following edit can be swallowed into one mislabelled step.
- **Impact:** lost undo granularity; a later gesture may undo more than intended.
- **Fix direction:** in `finish_save` (and any path clearing the flag), call `history.end_gesture(&self.project)` before clearing; or make `commit_frame_undo` reconcile an active history gesture whenever the app flag is false. Test save-during-drag then release.

### P2-6 — Plugin tail is stored but never honoured; freeze length includes the default export tail

- **Where:** `crates/daw-engine/src/clap_host.rs:457,505,635-647` (`PluginTail` obtained; `tail_changed` set and never read); `crates/daw-engine/src/export.rs:286-291` (tail is only the user value, clamped 0–10 s); `crates/daw-ui/src/track_render.rs:115-122` (`ExportConfig::default()` tail 1.5 s for freeze/bounce) and `:193-218` (frozen clip length uses the rendered duration including the tail).
- **Confidence:** Verified absence of any `PluginTail::get` caller; audible consequence Likely.
- **Reachable path:** export a project with a long-tail reverb/delay where the tail exceeds the user tail (or set tail 0): the rendered file cuts the tail; freeze an 8.0 s song at 120 BPM → the frozen clip is 9.5 s (18,240 ticks, +0.75 bar) and every later FullSong export runs 1.5 s past the song.
- **Impact:** truncated reverb/delay tails in deliverables; frozen/padded arrangement length and exports.
- **Fix direction:** query `PluginTail` for every mounted node during export and use max(user tail, reported tail); for freeze/bounce use a tail policy that does not extend the musical clip (or trim to the source end), and report the tail. Test a test plug-in reporting a long tail and a freeze length check.

### P2-7 — Stateless CLAP state, native-GUI edits and redo bypass history; save errors are swallowed

- **Where:** `crates/daw-engine/src/clap_host.rs:850-863` (no `state` extension → `Ok(Vec::new())`; host-side parameter values are never persisted), `crates/daw-core/src/model.rs:452-467` (config stores only a blob); `crates/daw-ui/src/clap_sync.rs:45-57` (`state_dirty` → snapshot + dirty, no history), `:116-165` (save errors ignored via `let Ok(blob)`), `crates/daw-ui/src/main.rs:895-905` (`perform_redo` does not snapshot live state; `perform_undo` does at `:883`).
- **Confidence:** Verified for the code paths; GUI-edit timing Likely.
- **Reachable path:** mount a plug-in without the CLAP `state` extension, edit a parameter (UI or native GUI), save/reload or Undo/Redo → parameter values return to defaults or the pre-edit blob; Undo → tweak in the native GUI → Redo loses the tweak; Save with a failing `save_state` still reports success.
- **Impact:** lost plug-in edits, silent non-persistence on reload, and a History that lies.
- **Fix direction:** persist host-side parameter values for stateless plug-ins; route native GUI state changes through a history snapshot; surface `save_state` errors and mark the save dirty/blocked; snapshot before redo/jump. Add a stateless test plug-in and a GUI-edit→undo→redo test.

### P2-8 — Untrusted ingestion is unbounded; truncated audio and SMF content are silently accepted/lost

- **Where:** `crates/daw-core/src/model.rs:1223-1226` (`read_to_string` whole project), `crates/daw-core/src/midi.rs:180-183` (whole SMF), `crates/daw-ui/src/clipboard.rs:52-55` (raw `serde_json::from_str`) and `:338-360` (`end.div_ceil(bar) * bar` can overflow; `resize_clip` happens before the checked note inserts, and `place_notes` returns on empty IDs without marking the resize), `crates/daw-engine/src/audio_file.rs:129-138` (`DecodeError` → `continue`, `IoError` → `break`) and `:212-222` (any nonempty prefix returns `Ok`), `:150-155` (512 MiB per clip), `:286-395` (cache has no aggregate byte budget).
- **Confidence:** Verified static paths; OOM/overflow requires crafted input (P2, not ordinary).
- **Reachable path:** open/drop a huge or crafted project JSON/SMF, paste a crafted clipboard, or import a truncated MP3/FLAC; a crafted note with `start_tick` near `u64::MAX` can resize a clip before failing its checked insert, with no history step (the `place_notes` early return). Decoded media can multiply by clip count; takes and tempo renders add more copies.
- **Impact:** UI freeze/OOM, debug overflow panic, silent shortened audio, or a clip-length edit with no undo step.
- **Fix direction:** size/count caps before parse, `try_reserve`/streamed reads, saturating checked arithmetic in clipboard paste, reject any decode with a truncation flag, aggregate cache byte budget, and a drop-report for sanitized loads. Fuzz project JSON/SMF/clipboard and fault-inject a cut WAV.

### P2-9 — RT command/MIDI/CLAP drains and per-event sequencer splits are unbounded per callback

- **Where:** `crates/daw-engine/src/graph.rs:1217-1413` (command drain to empty), `:1415-1481` (CLAP drain, each `SetNode` can call `stop_processing`), `:1147-1215` (MIDI drain), `:1504-1517` (`retire_clap_garbage` calls `stop_processing` per node), `crates/daw-engine/src/sequencer.rs:438-491` (render chunk per event), `crates/daw-ui/src/engine_commands.rs:21-41` (unbounded UI backlog, only adjacent coalescing).
- **Confidence:** Verified mechanism; deadline impact unmeasured.
- **Reachable path:** project load/undo/device restart queues up to 16 upserts + routing + tempo/loop/master + sequence/audio swaps + up to ~80 CLAP detach/mount commands; one callback drains all of them. Dense MIDI or a 256-frame automation block splits rendering at every note/automation boundary, re-running the metronome, solo/latency scans, and CLAP calls per tiny chunk. A UI slider flood can keep the ring full.
- **Impact:** callback overruns/dropouts exactly when switching projects/devices or editing under load; tiny-buffer devices are worse.
- **Fix direction:** per-callback budgets for command/MIDI/lifecycle ops with a fixed deferral queue, coalesce non-adjacent commands UI-side, and measure dense-event callbacks with `record_dsp_load`; consider merging sub-N-frame sequencer gaps using CLAP event offsets. Test with a burst queue and a dense MIDI fixture.

### P2-10 — CI never compiles declared backends, macOS or the standalone bundle

- **Where:** `.github/workflows/ci.yml:17,30-32` (Ubuntu/Windows, default features); `crates/daw-engine/Cargo.toml:7-13` (`asio`, `jack`, `pipewire`, `realtime*`); `crates/daw-ui/Cargo.toml:19-26` (forwarded features); `overdaw-clap` release packaging only in scripts.
- **Confidence:** Verified workflow; feature breakage Likely.
- **Reachable path:** merge a change that only compiles under a feature or on macOS; green CI does not see it.
- **Impact:** advertised configs can break silently; no packaging smoke test for `OverDAW.clap`.
- **Fix direction:** add a Linux feature check (`jack`, `pipewire`, `realtime`, `realtime-dbus` with headers), a macOS check, and a release `overdaw-clap` build/clap-validator smoke job; `--locked` and a pinned toolchain.

## P3 backlog (grouped; verified where noted)

- **Recording peaks survive a take/project switch:** `recording.rs:284-389` (start) and `:568-613` (capture) never clear `timeline.recording_peaks`; `project_files.rs:232-265`/`timeline.rs:332-346` do not reset it, so a new take draws the previous take's waveform prefix. New, Verified.
- **`clip_process` job survives project replacement:** `project_files.rs:232-265` clears `track_render` but not `clip_process`; a stale output applies only if the new project has an exactly equal `(track_id, clip_id, AudioClip)` (`clip_process.rs:199-214`), so this is a low-probability lifecycle gap (new, Unknown reachability).
- **Automation “Clear”/“Remove” leaves Read enabled with zero points:** `timeline.rs:3865-3875` clears points but not `lane.enabled`, so the UI shows Read over a silent/no-op lane (prior P3, still open).
- **Index-keyed automation lanes drift:** `AutoParam::Plugin(u8)` indexes `param_automation` (`timeline.rs:49-120`); removing an earlier plug-in/lane shifts which parameter the open lane edits (prior P3).
- **ID exhaustion/collision on hand-edited JSON:** `Project::allocate_id` saturates (`model.rs:1228-1233`), `sanitized`’s `repair_unique_id` can assign `u64::MAX` to multiple entities when `max_id == u64::MAX` (`:2158-2165`), and an Undo restores `next_id`, so an import request can reuse a deleted track ID (see P2-4). P3.
- **Built-in edge DSP:** Chorus recirculates unclamped input (`chorus.rs:95-99`), Compressor integrates `reduction` from non-finite/huge input (`compressor.rs:83-95`), `Svf::set` panics for a foreign host activating below ~20.4 Hz (`dsp.rs:81-83`; `Delay::new` reaches it at `delay.rs:68-69`), and Drums’ clap `is_multiple_of(burst)` can divide by zero at SR < ~91 (`drums.rs:245-249`). In-app rates are ≥8 kHz; standalone/`.clap` hosts can hit these. Prior P1-1/P3, still open; no in-app ordinary path.
- **FmKeys same-pitch overlap:** `note_off` releases every voice with the key, and `pick_voice` reuses an already-held same-key voice (`keys.rs:84-110,161-169`), so overlapping same-pitch notes cut each other; prior P3.
- **Atomic-file durability:** `AtomicFile::commit` syncs the file but not the parent directory, and staging files keep 0600 permissions (`file_io.rs:29-37`); prior P3.
- **Installer/build scripts:** `install-free-clap-plugins.ps1:77-78` deletes the working bundle before copying and `:92` ignores installer exit codes; `build-overdaw-clap.sh:11-14` / `.ps1:13` hardcode `target/release` and overwrite in place. Prior P2-23, still open.
- **Cancelled export can still leave a complete file while the UI says “nothing is written”:** `project_files.rs:925-941` sets the cancel flag; `plugin_worker.rs:54-61` kills the child, but a child that committed just before the kill leaves the destination (the tooltip is only a label). Low-impact race; P3.
- **`metrics.ps1` is Windows-only** (backslash regexes/paths) and `clack-extensions` is not workspace-pinned in `daw-plugins/Cargo.toml:10`; both prior P3, still open.
- **Frozen track output errors are silent:** `AudioHost::error_count` is shown only under Engine Diagnostics (`audio_settings.rs:242-246`); a dead output stream is not surfaced in normal UI. P3.

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | At risk | First-party callback is alloc/lock-free by trace and `assert_no_alloc` tests; unbounded drains (P2-9) and in-process CLAP (P1-4) remain. |
| Timing & tempo | Healthy core, edges | `daw-core` conversions/tempo tests are strong; count-in tempo (prior P2-5), `tick_delayed_by` loop-end (P3), fader automation latency (P1-8). |
| CLAP & built-in plugins / PDC | At risk | PDC math is single-counted and tested; pedal (P1-3), in-process (P1-4), teardown (P1-5), tail (P2-6), stateless/GUI state (P2-7). |
| Recording, export & file safety | At risk | Project/export writes are atomic; take lifecycle (P0-1/P0-2), input integrity (P2-1), and render watchdog (P2-2) are the gaps. |
| Persistence & formats | At risk | Sanitized load and atomic JSON are real; silent truncation (P1-2), SMF/decode fidelity (P2-8), untrusted sizes (P2-8). |
| DSP correctness | Healthy in-app | Finite/clamp discipline on engine paths and plugin tests; standalone/foreign-host edges and non-finite permanence are P3. |
| UI focus, shortcuts & DPI | At risk | Slider/raw-scan focus (P1-7), key repeat (P1-6), stale `EditorFocus::Mixer` after replace (prior P2-17); DPI feel Unknown. |
| Undo / clipboard / automation | At risk | CoW snapshot core is sound; recording guards (P0-1), save-mid-gesture (P2-5), stateless/GUI state (P2-7), automation latency (P1-8). |
| Perf & scalability | At risk | Per-frame whole-project work (prior P2-20), unbounded cache/takes (P2-8), RT drains (P2-9); magnitudes unmeasured. |
| Tests & CI | At risk | Prior parent run: 215 passed + 1 ignored; no fmt/clippy/test re-run here; CI feature/macOS/bundle blind spots (P2-10). |

## Checklist coverage (what was actually examined)

1. **RT thread:** Traced `host.rs:266-288` → `graph.rs:991-1115` → `sequencer.rs` / `synth.rs` / `fx.rs` / `clap_host.rs:1455-1575`; checked allocation/locking/panic paths and existing `assert_no_alloc` tests. No new first-party alloc/lock on the callback; P2-9/P1-4 are the concerns. Checked, OK for the first-party path only.
2. **Timing/tempo:** Read `time.rs`, `tempo.rs`, `intervals.rs`, `sequencer.rs`, `metronome.rs`, `tempo_clip.rs`; round-trip and boundary tests read; count-in/tempo and `tick_delayed_by` edges; automation latency P1-8. Checked.
3. **CLAP:** Read `clap_host.rs`, `clap_sync.rs`, `clap_ui.rs`, `framework.rs`, scan/worker paths. P1-3/4/5, P2-6/7/10. Checked.
4. **Recording/export/file safety:** Read `audio_input.rs`, `recording.rs`, `export.rs`, `audio_edit.rs`, `file_io.rs`, `project_files.rs`, `media.rs`, `clip_process.rs`, `track_render.rs`, `plugin_worker.rs`. P0-1/2, P1-1, P2-1/2/3/4/5. Checked.
5. **Persistence/formats:** Read `model.rs`, `midi.rs`, `audio_file.rs`, `file_io.rs`, `app_settings.rs`, project load/save; P1-2, P2-8. Checked.
6. **DSP:** Read all nine `daw-plugins` files and `fx.rs`/`synth.rs`; kernel bounds/sanitization/denormals/params; no listening pass. Checked statically.
7. **UI:** Read all 26 `daw-ui` files; focus/shortcut routing, Escape, dialogs, hit-testing, undo signals, key repeat; P1-6/P1-7, P2-5, P3. DPI/small-window visual feel not run. Checked statically.
8. **Undo/clipboard/automation:** Read `history.rs`, `clipboard.rs`, `clip_edit.rs`, `command_palette.rs`, `keyboard_input.rs`, `track_inspector.rs`, `timeline.rs`, `piano_roll.rs`; P0-1, P1-8, P2-5/7/8, P3. Checked.
9. **Perf/tests/CI:** Read `.github/workflows/ci.yml`, Cargo feature tables, scripts, test inventory; prior test counts only; P2-9/P2-10; no measurement. Checked statically.

## Prior-audit verdict table (every P0/P1 in the prior artifacts)

`f8258ab` is the snapshot audited by the root DEEP_ANALYSIS files and the external report; this checkout is `9dbdb8e`, 36+ commits behind it. “Obsolete” means the feature/file does not exist here and is not re-reported as new. Grouped rows still name every prior ID.

| Prior item(s) | Verdict at 9dbdb8e | Evidence |
| --- | --- | --- |
| DEEP-A P1-1; P1-2; codex P0-2, P1-1, P1-2, P1-4; external #1, #3, #4 | **Obsolete** (looped/warped clips, section ops, Note FX absent) | `AudioClip` has no `looped`/`loop_length_ticks` (`model.rs:355-378`); no `warp`, `note_fx`, `insert_time`, `delete_time`, `duplicate_time`, `source_secs_between` anywhere (`grep` zero); `split_*` are clip-local only. |
| DEEP-A P1-3; P1-4; codex P1-3; external #5 | **Obsolete** (return stems / group / pre-fader stem export absent) | `export_tracks_to_wav` retains instrument tracks and clears sends (`export.rs:225-257`); no return-stem selection or `ExportRange::Stems`; no groups. |
| DEEP-A P1-5; P1-6; P1-7; codex P1-4; external #6 | **Obsolete** (Note FX/arp/chord) | No `note_fx.rs`, no `NoteFx` type; grep zero. |
| DEEP-A P1-8; external #7 | **Still open — P0-1** (different mechanism: guard Save no longer calls `finish_recording`; it saves then replaces) | `project_files.rs:197-204,253,275-323,325-340`; `main.rs:881-936`. |
| DEEP-A P1-9; codex P1-12; external #9 | **Still open — P1-3** | `graph.rs:1199-1212`; `framework.rs:528-569`; `clap_host.rs:1398-1418`. |
| Codex P0-1; external #2 | **Obsolete** (no parked takes / Save Take As / `commit_unsaved_take_to`) | `grep` zero; recording writes directly (`recording.rs:617-721`). |
| Codex P1-5; P1-6; external #6/#8 | **Obsolete** (sidechain, EnvFollower, Touch/Latch, device chain absent) | `grep -r sidechain|EnvFollower|auto_write|device_chain` zero; no `note_fx`. |
| Codex P1-7 | **Obsolete** (source automation / pre-drag source lane) | No Touch/Latch/auto-write files; clip parameter drag snapshot exists only in `clap_ui.rs:727-732` (different feature). |
| Codex P1-8 | **Done (equivalents)** for rejecting non-recordable targets and relinking all media references | `recording.rs:304-329` rejects return/frozen; `media.rs:260-292` rewrites every clip referencing the old path. Inactive take lanes do not exist. |
| Codex P1-9 | **Obsolete / not applicable** (no inline Mixer CLAP insert rack; no master CLAP effects) | Mixer shows only name slots (`mixer.rs:373-404`); inspector short-circuits frozen (`track_inspector.rs:67-79`); master FX are built-in delay/reverb. |
| Codex P1-10 | **Obsolete** (loop export/time scaling absent) | No loop fields; no `scale_notes_time`. |
| Codex P1-11 | **Obsolete** (Sampler/slice-to-sampler absent) | No `sampler.rs`; `sampler` appears only as a descriptor feature string in `clap_host.rs`. |
| Codex P1-13 | **Still open — P1-4** (in-process native CLAP) | `clap_host.rs:752,1525-1545`; no `catch_unwind`. |
| 01 P1-1 | **Still open — P1-5** (prior mechanism was partly wrong: clack-host auto-deactivates on Drop, but calls `stop_processing` on the UI thread; it can also leak if the Arc is not sole) | `main.rs:623-630`; `clack_host::tests` path not used; clack-host 0.2.0 Drop read. |
| 01 P1-2 | **Still open — P2-9** | `graph.rs:1217-1481`; `engine_commands.rs:21-41`. |
| 01 P1-3 | **Still open mechanism; re-rated P2** (dense-event callback splits; unmeasured) | `sequencer.rs:438-491`; `graph.rs:569-583`. |
| 03 P1-1; P1-2; P1-3; P1-5 | **Still open — P2-6/P2-7** (tail, auxiliary ports, latency restart, stateless state) | `clap_host.rs:457/505/635-647`; `:1608-1663`; `fx.rs:31-48`; `clap_host.rs:850-863`. |
| 03 P1-4 | **Still open — P1-4** | `clap_host.rs:752,1525-1545`. |
| 04 P0-1; P0-2; P1-1 | **Still open — P0-1/P0-2** | `project_files.rs:197-204,253,325-340`; `recording.rs:40-48,391-477,617-721`; `audio_input.rs:388-407`. |
| 04 P1-2 | **Still open — P2-1** (re-rated from P1: 4 s ring; stream death silent) | `audio_input.rs:157-185,136`; `recording.rs:568-614,630-635`. |
| 04 P1-3 | **Still open — P2-2** | `plugin_worker.rs:153-186`; `track_render.rs:90-93`. |
| 04 P1-4 | **Still open — P2-3** | `project_files.rs:1122-1151`. |
| 05 P1-1; P1-2 | **Still open — P1-2** (no version, silent truncation, clean-on-load) | `model.rs:830-850,970-1196`; `project_files.rs:216-251`. |
| 05 P1-3; P1-4; P1-5 | **Still open — P2-8** (truncated decode, SMF CC/meter loss, no caps) | `audio_file.rs:129-138,212-222`; `midi.rs:90-137`; `model.rs:1223-1226`; `clipboard.rs:52-55`. |
| 06 P1-1; P1-2 | **Still open, re-rated P3/P2** (standalone/foreign-host non-finite permanence; resampling has no anti-alias low-pass) | `chorus.rs:95-99`; `compressor.rs:83-95`; `graph.rs:1724-1738`; `audio_input.rs:283-327`. In-app ingress is narrow (decode ±16, capture ±1, CLAP non-finite→0). |
| 07 P1-1 | **Still open — P1-6** | `keyboard_input.rs:48-65`; egui 0.38 `consume_key` includes repeats. |
| 07 P1-2 | **Still open — P0-1** | same guards. |
| 08 P1-1; P1-2 | **Still open — P2-7** (stateless plug-in params; native GUI edits bypass history) | `clap_host.rs:850-863`; `clap_sync.rs:45-57,116-165`. |
| 08 P1-3 | **Still open — P1-6** | `keyboard_input.rs:48-65`. |
| 08 P1-4 | **Still open — P2-8** (crafted paste can resize without undo; overflow arithmetic) | `clipboard.rs:52-55,338-360`; `piano_roll.rs:1440-1459`. |
| 09 P1 | **Still open — P3** (sanitize divergence: decoded ±16 vs CLAP finite-unbounded; master soft clip only) | `audio_file.rs:225-232`; `clap_host.rs:1664-1667`; `graph.rs:1555-1568`. |
| 10 P1-1 | **Still open — P2-8** | same ingestion/cache paths. |
| 10 P1-2 | **Still open — P0-2** | `recording.rs:391-394,662-680`; `audio_input.rs:388-407`. |
| Synthesis P1-1/P1-2 | **Still open — P0-1** | `project_files.rs:197-204,253,325-340`; `main.rs:881-936`. |
| Synthesis P1-3 | **Still open — P0-2** | take RAM/atomic path. |
| Synthesis P1-4 | **Still open — P1-1** | `clip_process.rs:199-214`; `model.rs:1658-1672`. |
| Synthesis P1-5 | **Still open — P1-2** | `model.rs:970-1196`; `project_files.rs:216-251`. |
| Synthesis P1-6 | **Still open — P1-3** | hardware panic/CC64 paths. |
| Synthesis P1-7 | **Still open — P1-4** | in-process CLAP. |
| Synthesis P1-8 | **Still open — P1-7** (refined: timeline raw scan definitely; piano-roll arrows are consumed, so the CLAP-window slider is the dead one, not double-handled) | `timeline.rs:2632-2634,2869-2886`; `theme.rs:2148-2171`; draw order `main.rs:1921/2387/2496`. |
| External High #1–#10 | **Obsolete** for #1–#6, #8; **Still open** for #7 (P0-1), #9 (P1-3), #10 (P1-4) | same evidence as above; medium #12 (`Svf::set` low-rate panic) still present as P3 (`dsp.rs:81-83`). |
| Prior “Done/mitigated” groups (chase indexing, frozen mixer rack, slot-0 modulators, non-recordable arm, inactive-take relink, 379/380 test count) | **Chase indexing Done here**; frozen-rack/slot-0/inactive-take **Obsolete** (features absent); test-count claim **wrong for this tree** (parent-run 215+1 ignored, not re-run here) | `sequencer.rs:570-575` (indexed chase); `track_inspector.rs:67-79`; `recording.rs:304-329`; `media.rs:260-292`. |
| **Regressed items** | **None found** | — |

## Recommended sequence

1. **Take safety first (P0-1/P0-2):** one session predicate in `request_project_action`, the close poll and the three history entry points; guard-Save finishes the take; stage takes through `AtomicFile` and park failures. This is the only ordinary-click path to silent data loss.
2. **Freeze/clip-process and load repair (P1-1/P1-2):** treat a frozen mutation as stale or block freeze while processing; return a drop report from `sanitized` and mark repaired loads dirty. Both are small.
3. **CLAP lifecycle (P1-3/P1-4/P1-5):** stop-and-deactivate mounted nodes on the audio thread before device switch/quit, add `catch_unwind`, and make panic panic-safe (CC64/choke without cutting sequencer notes).
4. **Input dispatch (P1-6/P1-7):** repeat-proof global shortcuts and one consume-based focus dispatcher; then the automation-latency fix (P1-8), which can ship independently.
5. **P2 engineering:** render deadlines, CWD/recovery identity, stale import generation, save-mid-gesture, plugin state persistence/tail, ingestion caps, RT drain budgets, CI feature/macOS jobs. Measure dense-event and drain-burst callback time before/after.

## Not checked

- **No cargo/build/test/fmt/clippy run** (parent owns the shared target); the prior synthesis' parent-run result (215 passed + 1 ignored, fmt/clippy clean) is not independently reproduced here.
- No listening/ear verification of the pedal, automation shift, count-in, zipper/tails, freeze lengths, or plug-in output; no manual device switch, plug-in GUI, 125–150% DPI, or 960×600 window pass. Those are marked Likely/Unknown above.
- Feature-gated builds (`asio`, `jack`, `pipewire`, `realtime*`), macOS/Windows binaries, and the standalone `OverDAW.clap` were read/inventoried, not compiled. `cargo audit`/dependency-vulnerability assessment was not run.
- No fuzzing of project JSON, SMF, clipboard or audio decode; no disk-full/kill fault injection; no third-party `.clap` crash/hang testing; no callback profiling or measured frame-time numbers.
- `Cargo.lock` was inventoried structurally (5567 lines, workspace dependency versions read) but not semantically audited; the four `.ttf` font binaries were not decoded.
- `AUDIT_FINDINGS.md` is absent from this tree, so it could not be verified. The other untracked `DEEP_ANALYSIS-2026-12-08-*` files from parallel agents were not used as evidence.

## Appendix — metrics / inventory

```
HEAD 9dbdb8e59594c3325d314dfade41f69d63285ca0 (polish/m3-ui-followups)
60 .rs files under crates/, 47,419 lines (source + inline tests)

daw-core       files=10  lines=6209   test attrs=56
  command 818, file_io 76, history 457, intervals 87, lib 43, midi 407,
  model 3166, shared 116, tempo 471, time 568
daw-engine     files=14  lines=13019  test attrs=82
  audio_edit 447, audio_file 700, audio_input 483, clap_host 3028,
  export 1094, fx 816, graph 3287, host 288, lib 45, metronome 359,
  midi_in 364, sequencer 1278, synth 646, tempo_clip 184
daw-plugins    files=9   lines=2260   test attrs=12
  chorus 107, compressor 112, delay 118, drums 357, dsp 164,
  framework 600, keys 234, lib 396, reverb 172
daw-ui         files=26  lines=25925  test attrs=67
  app_settings 167, audio_settings 254, capture 120, clap_sync 308,
  clap_ui 813, clip_edit 251, clip_process 303, clipboard 542,
  command_palette 242, engine_commands 212, keyboard_input 339,
  main 3024, media 310, midi_input 65, mixer 1682, piano_roll 3441,
  plugin_worker 231, project_files 1264, recording 986, status_bar 367,
  tempo_lane 265, theme 2835, timeline 5650, track_inspector 674,
  track_render 368, transport 1212
overdaw-clap   files=1   lines=6      test attrs=0

Manifests / support (read):
  Cargo.toml 36, Cargo.lock 5567 (inventory only),
  daw-core/Cargo.toml 12, daw-engine/Cargo.toml 31,
  daw-plugins/Cargo.toml 13, daw-ui/Cargo.toml 25,
  overdaw-clap/Cargo.toml 14,
  .github/workflows/ci.yml 32,
  scripts/build-overdaw-clap.ps1 15, build-overdaw-clap.sh 15,
  install-free-clap-plugins.ps1 141,
  plugins/free-clap-plugins.json 205, plugins/README.md 41,
  .gitignore 4.
```
