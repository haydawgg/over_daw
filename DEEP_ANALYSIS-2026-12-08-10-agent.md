# OverDAW Deep Analysis — 2026-12-08 (10-agent parallel pass)

- **Mode / scope:** `full` — all five crates, scripts, packaging and CI; checklists 1–9. Ten independent read-only auditors, one per subsystem. Each read its primary files in full and followed every cited call path into neighbouring modules; the cross-cutting auditor inventoried all 70 Rust files, every manifest, CI and the scripts, and read the hot files in depth. This pass is separate from, and does not overwrite, `DEEP_ANALYSIS-2026-12-08.md` or `DEEP_ANALYSIS-2026-12-08-codex.md`.
- **Tree:** Code snapshot `f8258ab` ("Fixup 5: consolidated 4-pass audit fixup") in the detached read-only worktree `/tmp/opencode/overdaw-main`. `origin/main` is `d3d8df1`, which differs only by the two prior audit reports; code is identical. The active checkout `/home/haydend/over_daw` is `polish/m3-ui-followups` at `9dbdb8e`, **38 commits behind** `origin/main`, and was deliberately not audited. Tree was clean at audit time.
- **Commands run (this pass, at `f8258ab`):**
  - `cargo fmt --all -- --check` → exit 0
  - `cargo clippy --workspace --all-targets -- -D warnings` → exit 0
  - `cargo test --workspace` → exit 0 (**379 passed, 1 ignored**: daw-core 87, daw-engine 135 + 1 ignored, daw-plugins 26, daw-ui 131, overdaw-clap 0)
- **Method:** every P0 and P1 below was personally re-read by the coordinator against the cited lines; P2s are auditor-traced static findings, spot-checked where two auditors overlap. Confidence is marked on each item. Counts and file-size metrics are leads, never findings.
- **Metrics:** the skill's `metrics.ps1` aborts on Linux (null `Path` for a crate file set); the equivalent bash inventory is in Appendix B.

## Executive summary

Overall health is **materially better than the prior reports imply in the steady-state engine**, but the loop/clip model and the take-safety edges are still the weak points. The build gate is fully green, the CPAL callback is free of allocation, locks, logging and host panics on traced paths, core tick↔sample math round-trips exactly, normal PDC is correct, and the built-in DSP kernels sanitize non-finite input. **Three P0s** remain: Save Take As can irreversibly overwrite project media; freezing a track while an offline Process Audio job is pending panics the UI; and a crafted looped clip expands without bound at project open until the app OOMs. The top P1 cluster is loop semantics: move/paste/BPM changes collapse looped audio, section edits erase repetitions, piano-roll edits past the cycle are silent while MIDI export disagrees, and section edits leave the live tempo map stale. The single most important next fix is to protect project media in Save Take As and add the freeze/loop guards, then define one cycle-aware loop model and make compile, trim/split, section ops and SMF export share it.

## Findings

Severity: **P0** loss/crash/RT violation · **P1** wrong audio/timing/recording or lost edits · **P2** confusing UX, perf cliff, untested risky area · **P3** polish/tech-debt.

### P0 — Save Take As can overwrite project media (and a file created after the picker)

- **Where:** `crates/daw-ui/src/project_files.rs:1030` computes `overwrite = path.exists()` but `:1093-1095` dispatches `SaveTakeAs` straight to `commit_unsaved_take_to`; `check_destination` at `:1878-1909` is never called. `crates/daw-ui/src/recording.rs:1208-1226` treats every `forced_path` as `overwrite = true`, writes the WAV, and only then adds the clip at `:1258-1266`.
- **Confidence:** **Verified** — coordinator read the whole path; matches the prior codex report's P0.
- **Reachable path:** A take parks (read-only project folder, failed destination, recording to a Group, disk error) → banner **Save Take As…** → choose an existing project WAV (an old take, a loop sample, another clip's source) and confirm the native replace prompt. The recording replaces that file before the clip is created; `audio_cache.insert(path, decoded)` makes every existing reference play the new bytes.
- **Impact:** Irreversible loss of previously recorded/source audio. Undo restores model state only, not file bytes. A file created between picking and commit is also replaced without any project-level consent check.
- **Fix / proof:** call `check_destination(&self.project, &path, self.current_project_path.as_deref())` and carry the picker's real `overwrite` decision into `commit_audio_take`/`write_recording_wav_with_overwrite`, so a newly named path commits with `persist_noclobber`. Test with a parked take and a sentinel WAV used only by an inactive take; assert the sentinel survives, the take stays retryable, and a post-pick creation is not clobbered.

### P0 — Freezing a track during an offline Process Audio job panics on `audio_clip_mut(...).expect("checked clip")`

- **Where:** `crates/daw-ui/src/clip_process.rs:199` checks staleness with `project.audio_clip` (which reads through frozen tracks), then `:211-214` calls `audio_clip_mut(...).expect("checked clip")`; `crates/daw-core/src/model.rs:2953-2966` shows `audio_clip` accepting frozen tracks while `audio_clip_mut` filters `!is_frozen`. Freeze does not check `clip_process` (`crates/daw-ui/src/track_render.rs:90-109`), and `main.rs:1536-1537` polls track render before clip process.
- **Confidence:** **Verified** — accessors and poll order cross-read.
- **Reachable path:** Right-click an audio clip → Process Audio (Reverse/Normalize/Pitch), then while “Processing audio…” is shown freeze the same track. The clip remains in `track.audio_clips`, so the equality check passes; `audio_clip_mut` returns `None`; the `expect` panics the GUI.
- **Impact:** App crash; unsaved edits and the in-flight processed temp file are lost.
- **Fix / proof:** treat `track.is_frozen()` as stale before the equality check, or replace the `expect` with `if let Some(clip) = ... else { stale += 1; continue; }`; block Freeze while `clip_process.is_some()` or cancel the job. Add a test that starts a stub process, freezes the track, then polls.

### P0 — A crafted looped clip expands without bound at project open (OOM/hang)

- **Where:** `crates/daw-core/src/model.rs:1845-1849` and `:1927-1928` only clamp `length_ticks.max(1)` and filter `loop_length_ticks > 0`; `:4575` computes `iterations = length_ticks.div_ceil(cycle)` and then emits events per iteration. Audio does the same into `ScheduledAudioClip`s at `crates/daw-engine/src/audio_file.rs:502-531`. `Project::load_from_file` → `replace_project` (`crates/daw-ui/src/project_files.rs:296-301`, `:368`) immediately calls `sync_project_to_engine`, which compiles at `crates/daw-ui/src/main.rs:834-836`.
- **Confidence:** **Verified** — static trace plus allocation arithmetic; the prior codex P0 is still open. No repetition/event budget exists.
- **Reachable path:** Open/recover a project JSON with one looped clip, `"length_ticks": 1000000000`, `"loop_length_ticks": 1`, one note. Sanitization accepts it; the UI thread then tries to build ~2e9 `NoteEvent`s (tens of GB) or ~1e9 scheduled audio clips before the first block.
- **Impact:** UI freeze/OOM abort when opening a project, with the previous project already replaced in memory. A tiny file can therefore crash the app.
- **Fix / proof:** cap per-clip repetitions and total expanded events in `sanitized()` and again in `compile_sequence`/audio scheduling; reject the load with an actionable error before `replace_project`. Add a `from_json` + `compile_sequence` rejection test with a 1e9-tick/1-tick-cycle fixture, plus a bounded timeline-preview iterator.

### P1 — Looped audio clips are not cycle-aware: move/paste/BPM collapse them; trim/split shifts the source phase

- **Where:** `crates/daw-core/src/model.rs:598-614` (`set_length_ticks` deliberately keeps the one-cycle `duration_secs` while looped), `:639-690` (`retime` treats `duration_secs` as the whole arranged duration and rescales length/cycle), `:3018-3028` (`move_audio_clip`), `crates/daw-ui/src/clipboard.rs:227-233` (paste), `crates/daw-ui/src/tempo_lane.rs:231-240` (BPM edit), `crates/daw-ui/src/clip_edit.rs:174-207` (split audio), `:251-286` (trim start and `source_seconds`).
- **Confidence:** **Verified** — numeric trace; the existing test `model.rs:6828-6861` uses a mismatched `duration_secs`/cycle fixture and masks the production case.
- **Reachable path / numeric example:** import a 0.5 s file (960 ticks at 120 BPM), enable Loop, extend to 3840 ticks (4 cycles), then drag, Ctrl+D/Ctrl+V, or change BPM. `duration_secs = 0.5` is taken as the whole clip; `retime` sets `length_ticks = 960` and `loop_length_ticks = 960 × 960/3840 = 240` — a 4-cycle clip becomes one 240-tick cycle repeated 4×. Trimming left past one cycle computes linear source seconds and can exhaust the source, silencing the rest.
- **Impact:** Wrong audio and arrangement length on the first ordinary drag/paste/tempo edit; saved projects keep the corruption.
- **Fix / proof:** make `duration_secs` one source window for looped clips and keep `length_ticks`/cycle count separate; on same-tempo moves take the position-only branch unconditionally; on tempo changes scale `loop_length_ticks` and `length_ticks` from the cycle, not from total duration; use `loop_cycle_ticks()` and modulo phase in trim/split. Test the real state (`duration = cycle`, `length = 4 cycles`) through move, paste, 120→60 BPM, trim > one cycle, and split at 1.5 cycles.

### P1 — Insert/Delete/Duplicate Time and comp splits destroy looped repetitions

- **Where:** `crates/daw-core/src/model.rs:4004-4036` (`split_midi_at` slices the single stored pattern cycle and clears `looped`), `:4040-4076` (`split_audio_at`), `:4098-4115` (`insert_time`), `:4214-4258` (`delete_time`), `:4395-4446` (`duplicate_time`); comp paths at `:3185-3201`/`:3260-3295`; UI triggers `crates/daw-ui/src/timeline.rs:4763-4772`.
- **Confidence:** **Verified** — two auditors traced the same path.
- **Reachable path / numeric example:** loop a one-bar MIDI clip, extend to three bars, then **Insert Loop Length as Silence** (or Delete/Duplicate Time, or swipe-comp a later cycle). Insert 960 ticks at 1920: `split_midi_at(cut = 1920)` keeps the note in the left half; the right half asks for notes in `1920..11520` from a stored note list that only occupies cycle 1, so it is empty. Three audible repetitions become one; the remainder is silent. Looped audio additionally advances `offset_secs` by the full multi-cycle delta instead of modulo the cycle.
- **Impact:** A routine section edit silently empties/truncates looped MIDI and audio; saving makes it permanent.
- **Fix / proof:** materialize loop repeats (notes, controls, takes, source phase) before section slicing, or keep cycle-aligned pieces looped with cycle-relative offsets; share one unroll helper with playback and SMF export. Test insert/delete/duplicate and comp at a tick in cycle 2 of a three-cycle MIDI and audio clip.

### P1 — Section edits leave the live engine's tempo map stale

- **Where:** `crates/daw-ui/src/timeline.rs:4748-4772` sets only `sequence_dirty`/`audio_clips_dirty`/`discrete_edited` for InsertSilence/DeleteTime/DuplicateTime; `crates/daw-ui/src/main.rs:2358-2362` calls `sync_tempo_to_engine()` only when `tempo_changed`. All three model operations mutate `tempo_points` (`crates/daw-core/src/model.rs:4176-4181`, `:4352-4359`, `:4497-4509`), while the engine keeps the old map until `swap_tempo_map` (`crates/daw-engine/src/sequencer.rs:155-198`).
- **Confidence:** **Verified** — no other sync path runs for these actions; `frame_discrete_edited` only does history/dirty bookkeeping.
- **Reachable path / numeric example:** base 120 BPM with a tempo point at tick 3840→60 and a note at 3840. Insert 3840 ticks at 0: model moves both to 7680 (4.0 s at 120). The live stale map sees 3840 ticks at 120 (2.0 s) then 3840 at 60 (4.0 s), so the note sounds at 6.0 s — 2.0 s late. Export uses the model and plays at 4.0 s.
- **Impact:** Live playback disagrees with exported audio after a normal section edit until any tempo edit, undo, reload or full project sync.
- **Fix / proof:** set `out.tempo_changed = true` for every action that mutates `tempo_points`, or centralize a model “tempo changed” flag and sync once. Add an integration test comparing live sequencer time to a freshly built engine after each section action.

### P1 — Piano-roll edits into a later loop cycle are silent, and SMF export disagrees with playback

- **Where:** `crates/daw-core/src/model.rs:4570-4600` skips notes/controls with `tick >= cycle`; `crates/daw-core/src/midi.rs:274-307` exports every stored note with `start_tick < clip.length_ticks` and never repeats `loop_length_ticks`; `crates/daw-ui/src/piano_roll.rs:2492-2539` builds notes anywhere before `clip.length_ticks` and `:872-876` sizes the editor by clip length.
- **Confidence:** **Verified** — compile, editor and export paths cross-read.
- **Reachable path / numeric example:** one-bar clip, loop enabled, extended to two bars; add a note at local 4800 (cycle = 3840, length = 7680). Playback drops it entirely; SMF export writes it at 4800. A note at local 0 plays twice but exports once.
- **Impact:** “Edits that don’t sound”; exported MIDI contains notes playback never played and loses every repeat, so a round-trip changes the arrangement.
- **Fix / proof:** choose one model — constrain edits to the cycle and shade repeated regions, or materialize repeats in the editor — and make compile/export share one repeat traversal including mute. Test local-4800 and local-0 notes across two cycles and assert playback/export agree.

### P1 — Looped follow-tempo clips use one cycle's stretch for every tempo region, silencing later cycles

- **Where:** `crates/daw-engine/src/tempo_clip.rs:31-43` renders only `[clip.start, start + loop_cycle_ticks)`; `crates/daw-engine/src/audio_file.rs:471-493` calls `TempoClipRender::new` once per clip, and `:499-531` schedules every repeat with the same buffer and offset.
- **Confidence:** **Verified** — static trace; needs a listen to confirm the exact audible gap.
- **Reachable path / numeric example:** 2.0 s clip at 120 BPM, Follow Tempo + Loop, two-bar length, tempo point 120→60 at the cycle boundary. Cycle 1 is 96,000 samples; cycle 2 at 60 BPM spans 192,000 samples but is scheduled with the same 96,000-frame buffer, so its second half is silence (live and export).
- **Impact:** Half of a looped follow-tempo clip is silent after a tempo change; the feature silently produces wrong audio.
- **Fix / proof:** render each iteration against the tempo segment it occupies (cache key includes cycle index/tempo shape), or prepare one whole-arrangement render for follow-tempo loops. Test 120→60 at a cycle boundary and assert both cycles are non-silent and tempo-correct.

### P1 — Return-stem export rewrites feeder gain/pan and drops frozen/group feeds

- **Where:** `crates/daw-engine/src/export.rs:359-384` multiplies every retained feeder send by the fader, forces it pre-fader, clears volume automation, and sets `track.muted = track.is_frozen()`; `:333-353` retains a group but not its members when the return is selected. The pre-fader tap is pre-gain/pre-pan (`crates/daw-engine/src/graph.rs:1677-1698`, `:1722-1729`), and muted tracks are excluded from the export schedule (`crates/daw-engine/src/audio_file.rs:425-432`).
- **Confidence:** **Verified** — static trace and gain math; the existing test uses a unity fader and a post-fader send only.
- **Reachable path:** Return fed by a pre-fader send at a non-unity fader, or a panned post-fader send; export Stems → select the return. A frozen feeder or group-sent return exports silent/dry.
- **Impact:** Common routings produce a wet stem that is louder/quieter than the mix, loses pan/volume automation, or is empty — with no warning.
- **Fix / proof:** preserve `pre_fader`: bake the fader only into post-fader sends; preserve pan (or render the return from original routing with dry paths muted); include frozen feeders and group members. Add tests for pre-fader at 0.25, panned post-fader, frozen feeder, group-sent return, and a muted group member.

### P1 — Guard “Save” commits a take but leaves `is_dirty` false; cancel/failed save loses it on the next New/Close

- **Where:** `crates/daw-ui/src/project_files.rs:786-810` calls `finish_recording(ui_time, true)` directly; `crates/daw-ui/src/recording.rs:609-668` mutates the project on success without a history snapshot or dirty update; the guard predicate at `project_files.rs:271-284` keys off `is_dirty`/session/parked take, and `main.rs:1064-1073` derives dirty from `saved_project`.
- **Confidence:** **Verified** — read both call paths.
- **Reachable path:** clean project → record → window X/File ▸ New → guard → **Save** → no current path, Save picker opens → **Cancel** → **Cancel** on the guard. The take is in the project, the dirty dot is absent, no recovery snapshot exists; the next New/Close applies immediately. Same if the save fails.
- **Impact:** Unrecoverable loss of a just-performed take on the dialog meant to protect it.
- **Fix / proof:** wrap the guard's finish in `before = project.clone(); if finish_recording(...) { history.record_snapshot(&before); update_dirty_state(); }` (or make successful `finish_recording` do it), and re-check before applying the pending action. Test a cancelled picker → cancelled guard → New still prompts.

### P1 — Record auto-arms a selected Group, then silently discards MIDI and parks audio

- **Where:** `crates/daw-ui/src/recording.rs:491-532` selects any armed track, else the active track, and only rejects Returns/Frozen; it sets `t.armed = true` without `accepts_clips()`. `set_track_armed` at `:1715-1730` does check. MIDI finish returns silently when `add_clip` fails (`:876-909`); audio writes the WAV and parks (`:1124-1167`); `add_clip`/`add_audio_clip` return `None` for Groups (`crates/daw-core/src/model.rs:2894-2903`, `:2979-2989`).
- **Confidence:** **Verified** — static trace.
- **Reachable path:** add a group bus, select it, press Record with nothing else armed, play MIDI, Stop. The group is auto-armed, the session records, every note is dropped, and the group stays armed. With Audio In, a WAV is written then the take parks.
- **Impact:** Silent loss of a performance plus an unreferenced WAV/parked take; the Record button is never disabled for a Group.
- **Fix / proof:** check `Track::accepts_clips()` in `start_recording`/`live_input_target` before auto-arming, with a status message; never auto-arm Group/Return. Add refusal tests for both.

### P1 — Escape during a popup or CLAP Parameters window cancels and discards an active take

- **Where:** `crates/daw-ui/src/keyboard_input.rs:94-107` uses `input.key_pressed(Escape)` and `dialog_owns_escape` only covers Shortcuts/title/inline renames; it never checks `egui::Popup::is_any_open` or `self.clap.editor_slot`. `:163-165` then calls `finish_recording(ui_time, false)`. CLAP windows have no Escape-close path (`crates/daw-ui/src/clap_ui.rs:696-702`, `:970-974`); transport/menus use egui popups (`transport.rs:351-378`, `timeline.rs:979`).
- **Confidence:** **Verified** — code path; egui closes the popup on the same Escape but does not stop this non-consuming handler.
- **Reachable path:** start a count-in/take → open record options, a track/clip context menu, or a plugin Parameters window → press Esc to dismiss it. The take is discarded (and the CLAP window stays open).
- **Impact:** Loss of the active take on the ordinary “close this popup” gesture.
- **Fix / proof:** gate the cancel branch on no popup, no CLAP editor, no other modal; add Escape-to-close for the CLAP window when no text edit is focused. Test count-in + popup + Escape keeps the session, and active take + CLAP editor + Escape keeps the take.

### P1 — Chord Note FX collapses every sequencer chord to one synth voice

- **Where:** `crates/daw-engine/src/note_fx.rs:587-599` pushes every chord tone with the same `note_id`; `crates/daw-engine/src/synth.rs:219-239` matches existing Sequencer voices by `note_id` only and retunes that voice. Dispatch is `crates/daw-engine/src/graph.rs:1114-1143`.
- **Confidence:** **Verified** — code trace; the existing test only inspects `FxOut`.
- **Reachable path:** enable Chord FX on a track using the internal synth and play a sequencer note. The first tone allocates a voice; each later tone matches the same `note_id` and retunes it. With the default `[4,7,12]`, only `root+12` remains.
- **Impact:** Chord FX produces no chord; root and lower intervals disappear and the note is pitch-shifted.
- **Fix / proof:** give each chord tone a distinct id, or match Sequencer voices by `(note_id, pitch)`. Add a mixer-level test asserting four active voices with four pitches.

### P1 — Arpeggiator catch-up leaks note-ons and block-quantizes steps

- **Where:** `crates/daw-engine/src/note_fx.rs:350-372` catches up at most four steps per chunk and checks the gate only at `arp_step` entry; `:488-502` releases only when the gate expired; `:568-577` sets `arp_sounding_count = 0` and overwrites slot 0 without emitting an off. `crates/daw-engine/src/graph.rs:644-673` ticks note FX once per render chunk, and `:2085-2089` caps chunks at 256 only when automation lanes exist.
- **Confidence:** **Verified** — code trace and numeric example.
- **Reachable path / numeric example:** 48 kHz, 180 BPM, 1/32 grid → 2,000-frame step; a 4,096-frame chunk calls `arp_step` twice at the same phase. Both note-ons are emitted at chunk sample 0; the second call zeroes the sounding count and overwrites the first, whose note-off is never sent. The first voice sustains until stop/panic; both steps are 2,000 frames early. At 300 BPM/1/32 an 8,192-frame chunk needs 6.8 steps, but the four-step cap drops the rest while `next_step_phase` advances only four.
- **Impact:** Stuck arp notes and audibly wrong rhythm on legitimate buffer/BPM combinations.
- **Fix / proof:** release prior `arp_sounding` at the start of every `arp_step`, carry per-step sample offsets, and replace the fixed cap with `frames/step_samples` bounded catch-up. Test 4,096/8,192 frames at 180/300 BPM and assert every on has an off with correct spacing.

### P1 — Note-FX resync dispatches releases with the wrong source/id; `FxOut` truncates bulk releases

- **Where:** `crates/daw-engine/src/graph.rs:590-617` hardcodes `NoteSource::Sequencer` and passes `None` note ids into `dispatch_fx_out`; `crates/daw-engine/src/note_fx.rs:479-486` releases each held note with its real source/id, and `:24-27`/`:49-67` cap `FxOut` at 20. `crates/daw-engine/src/synth.rs:298-327` filters note-offs by source.
- **Confidence:** **Verified** — cross-read.
- **Reachable path:** hold a Live/QWERTY note through an arp/chord, then edit Note FX (UI sends `SetTrackNoteFx` for every track on sync). `release_all` emits Live offs; dispatch sends them as Sequencer/None, so the synth ignores them and the Live voice rings. `release_all` also runs on unrelated resyncs, cutting Sequencer notes. Five held notes × chord intervals exceed 20 slots and silently drop offs.
- **Impact:** Stuck synth/CLAP voices on routine edits; chord voices cut by unrelated UI actions; truncated releases.
- **Fix / proof:** use `note.source`/`note.note_id` in dispatch, skip `release_all` when configs are unchanged, and size/drain `FxOut` for `held × (1 + max chord intervals)`. Test Live note + FX edit → voice count 0, and a six-note chord release.

### P1 — Hardware All-Notes-Off/System Reset leaves CLAP instruments sustaining under the pedal

- **Where:** `crates/daw-engine/src/graph.rs:2344-2358` clears built-in synth dampers and sends note-offs only for currently held keys; it never calls `clap_rack.queue_all_notes_off()` (contrast the UI panic path at `:1041-1063`). The plugin damper latches note-offs (`crates/daw-plugins/src/framework.rs:903-918`).
- **Confidence:** **Verified** — re-traced hardware event, plugin damper and panic path.
- **Reachable path:** sustain pedal down on a live CLAP instrument → play/release a note (latched) → hardware CC123/CC120 or MIDI System Reset. The released key is no longer in `midi_held_track`; no CC64-up/choke reaches the plugin.
- **Impact:** The emergency panic path does not silence the instrument; notes ring until the pedal is lifted or the UI panic is used.
- **Fix / proof:** call `mixer.all_notes_off()` (which includes `queue_all_notes_off`) or broadcast CC64=0 + choke. Test FM Keys: note-on, pedal down, key-up, CC123 → silence.

### P1 — Group + return alignment delay exceeds `return_alignment` and silently clamps

- **Where:** `crates/daw-engine/src/graph.rs:195` allocates `return_alignment` with `MAX_CHAIN_LATENCY` (32,768); `:405-414` clamps group and return latency **individually** to 32,768; `:1760-1770` processes `group_latency + return_latency`; `crates/daw-engine/src/fx.rs:31-36` silently does `delay.min(buffer.len())`.
- **Confidence:** **Verified** — arithmetic and buffer size.
- **Reachable path / numeric example:** a group insert chain reporting 20,000 samples plus a return chain reporting 20,000 samples → requested 40,000, actual 32,768. The dry path is 7,232 samples (~151 ms at 48 kHz) early relative to its wet return and to group-routed tracks. Two 32,768-sample chains are ~683 ms early. `latency_capped` stays false because each stage is individually within the cap.
- **Impact:** Audible dry/wet and inter-track misalignment in long-latency sessions, with no warning.
- **Fix / proof:** allocate `2 * MAX_CHAIN_LATENCY` (or separate group/return delays), stop silently clamping, and warn/assert when the sum exceeds capacity. Test an impulse through a 20k group insert + 20k return insert and assert dry/wet land on the same frame.

### P1 — Multi-megabyte buffer clears run inside the audio callback

- **Where:** `crates/daw-engine/src/metronome.rs:44,69,95-97` clears a 131,073-float delay line; `crates/daw-engine/src/graph.rs:849-858` calls it from `reset_compensation`, reached from `StopAndRewind`/`SeekTick` (`:2412-2420`); `crates/daw-engine/src/fx.rs:225-243`, `:294-325`, `:480-510` clear 2-second stereo delay/reverb state on bypass/seek.
- **Confidence:** **Verified mechanism; Likely audible** on small buffers — timing depends on memory bandwidth/device buffer.
- **Reachable path:** seek/stop while playing, or disable master delay/reverb while wet. `StereoDelay` clears 2 × 384,004 floats (~3.07 MB at 192 kHz); the metronome clears ~524 KB; reverb ~0.44 MB. A 16-frame buffer at 192 kHz is ~83 µs, so one clear can exceed the block deadline; a seek plus a disable can queue both.
- **Impact:** `dsp_load` spikes/dropouts on high-rate, small-buffer devices; a cache flush on every seek.
- **Fix / proof:** clear in bounded slices across blocks or use a generation/primed scheme; for the metronome invalidate the window instead of wiping it. Add a 16-frame/192 kHz test around seek + effect disable that bounds per-block work.

### P1 — Sampler accepts >4,000,000-frame samples, reports success, then silently plays the fallback; PCM is embedded as JSON numbers

- **Where:** `crates/daw-plugins/src/sampler.rs:49` defines `MAX_SAMPLE_FRAMES = 4_000_000`, `:76-125` pack without a cap, and `:301-313` `load_extra` returns early over the limit. Call sites `crates/daw-ui/src/project_files.rs:1096-1127` and `crates/daw-ui/src/audio_clip_editor.rs:903-911` report “Loaded”; `crates/daw-core/src/model.rs:716` stores `state_blob: Arc<[u8]>`, serialized by `serde_json` as a decimal number array.
- **Confidence:** **Verified** — pack path, limit check and serde shape read.
- **Reachable path:** `Load Sample Audio…` or `Slice to Sampler` with a 90 s file (4.32M frames at 48 kHz). The blob is packed into the project, next activation/restart rejects it, and the sampler keeps its fallback bass. The same blob makes project/recovery JSON ~3× the PCM size (32 MB → ~100 MB), rewritten by recovery while dirty.
- **Impact:** Silent wrong audio; UI-thread copy/pack of hundreds of MB; huge project/recovery/export files and OOM risk on save/load.
- **Fix / proof:** enforce the cap in every packer and return an actionable error; encode state as base64/`serde_bytes` or a binary sidecar; cap blob size on load. Test 4,000,001 frames and a 5M-frame project round-trip.

### P1 — Cross-track clip move drains incompatible plug-in parameter automation from the source

- **Where:** `crates/daw-core/src/model.rs:2437-2438` calls `take_automation_in_span` before validating the destination; `:2540-2556` removes points from the source; `:2603-2625` drops transfers when the destination has a different/no plugin at that slot or is at `MAX_PARAM_LANES`. Batch caller `crates/daw-ui/src/clipboard.rs:353-369`. The test `model.rs:7031-7089` asserts only the destination is empty.
- **Confidence:** **Verified** — static trace.
- **Reachable path:** Track A has an insert param lane under a clip and Auto Follow on (default); drag the clip to Track B with a different/no insert (or 16 lanes). The source is emptied first; every point is rejected; neither track has them.
- **Impact:** Silent loss of the automation curve under the moved clip; undo recovers, but saving after the move loses it permanently.
- **Fix / proof:** validate the destination (plugin identity, lane capacity) before draining, or reinsert rejected staged points into the source. Add a test asserting source points survive a rejected cross-track move.

### P1 — Live third-party CLAP still executes in-process with no failure isolation

- **Where:** `crates/daw-engine/src/clap_host.rs:820` loads, `:875-887` instantiates/loads state, `:1332-1340` activates, `:1813-1833` calls native `process()` inside the callback; `crates/daw-ui/src/clap_sync.rs:452-460` mounts from the UI. There is no `catch_unwind` anywhere; scan/export are subprocess-isolated (`crates/daw-ui/src/plugin_worker.rs`).
- **Confidence:** **Verified** — architecture; known deferred epic from `AUDIT_FINDINGS.md`, still open.
- **Reachable path:** open a project referencing any third-party `.clap`, or add one via Scan. A segfault/abort kills the app (unsaved work lost); a hang in `process()` wedges audio, and a GUI hang blocks the UI.
- **Impact:** One bad plugin can kill the DAW or hang it indefinitely.
- **Fix / proof:** out-of-process hosting for third-party processors (large epic); interim, probe load/instantiate/activate/state/one block in a subprocess with a timeout and blacklist before mounting, and label the in-process trust model. A Rust `catch_unwind` is not sufficient for C/C++ plugins.

### P1 — Offline Process Audio leaves warp markers pointing at the replaced source

- **Where:** `crates/daw-ui/src/clip_process.rs:210-218` rewrites `file_path`, `offset_secs` and `duration_secs` but leaves `warp_markers`; `crates/daw-engine/src/tempo_clip.rs:25-26` selects `from_warp_markers` whenever any marker exists, and `:84-110` interprets marker `source_secs` against the new buffer.
- **Confidence:** **Verified** — read the apply and engine-selection paths; audible severity needs a listen.
- **Reachable path:** add warp markers → Reverse/Normalize/Pitch. Reverse is worst: a marker should map to `new_duration - source_secs`; markers can fall outside the new buffer, producing dropped/overlapping spans.
- **Impact:** The clip silently plays with stale warp timing after any offline processing.
- **Fix / proof:** clear markers for Reverse/Pitch unless remapped, or map them (Reverse mirrors; Normalize preserves) and re-base clip ticks. Test marker tick 960/source 1.0 + Reverse.

### P2 — Recording, export and file safety

- **Input-stream errors are counted but never surfaced.** `crates/daw-engine/src/audio_input.rs:198-202` exposes `error_count()`, `:291-293` increments it, and no caller reads it; Audio & MIDI Settings shows only the output error count (`crates/daw-ui/src/audio_settings.rs:436-441`). An interface unplugged mid-take records silence and looks “on”. Poll it in `update_live_input`/`poll_recording` and end/flag the take. (Verified no caller.)
- **Stem progress totals use a different project than the render.** `crates/daw-ui/src/plugin_worker.rs:242-261` reduces to the selected track; a selected Return has no clips, so totals fall back to the loop region, while the real render retains feeder clips (`crates/daw-engine/src/export.rs:327-356`, `:424`). Bars hit 100% early and stall; compute totals with the same expansion or publish real per-stem totals. (Verified trace.)
- **Relink does not rewrite alternate take paths.** `crates/daw-ui/src/media.rs:328-360` rewrites only `clip.file_path`; `model.rs:1059-1063` says `all_media_paths()` must be used. After relinking a shared WAV, switching takes still points at the old path. Rewrite every take with the matching path and include inactive takes in the missing list. (Verified; two auditors.)
- **Normalized exports buffer the whole render in RAM and publish no progress during the final write.** `crates/daw-engine/src/export.rs:576-594` collects `Vec<f32>` (8 bytes/frame), `:661-690` writes a second pass with no heartbeat; the size guard at `:456-459` counts WAV bytes only. A 2-hour 48 kHz render is ~2.7 GB; the watchdog can kill the child at 100%. Stream to a temp file or chunk the loudness pass, and publish final-write progress. (Verified arithmetic; actual memory cliff Likely.)
- **“Don’t Save” silently drops a parked take.** `crates/daw-ui/src/project_files.rs:760-761` maps to `Discard Changes`; `:812-819` only resolves an active session, and `replace_project` clears `unsaved_take` (`:335-336`). The label refers to project edits, but the only copy of the performance is dropped. Require an explicit discard confirmation or route to the dedicated take choice. (Verified.)
- **Latch/Touch auto-write is invisible to close/New guards until playback stops.** `crates/daw-ui/src/auto_write.rs:42-94` mutates automation without `update_dirty_state`; only `:205-212` records history/dirty at finish; the guards (`project_files.rs:271-284`) do not check `auto_session`. Closing/New during a Latch write loses automation with no prompt. Mark dirty on the first write or include `auto_session` in the guards. (Verified.)
- **Output settings can silently cut an audio take.** Device/rate/buffer changes call `start_audio_device`, which ends the active take via `main.rs:681`; input pickers are disabled while recording but these controls are not (`audio_settings.rs:56-58`, `:86-88`, `:138-143`, `:191-196`). Disable them or warn before restarting. (Verified.)
- **Buffer-size UI shows the requested value, not the device-clamped value.** `audio_settings.rs:154-196` displays the request; `host.rs:295-305` clamps to the device range, and `requested_buffer_size` is never read. A 64 request on a 128-min device shows “64 samples”. Display the actual value. (Verified.)
- **Grouped P3:** `file_io.rs` syncs the file but not the parent directory (power-loss durability); killed/cancelled exports leave `.tmp*` staging files; a successful WAV write followed by a failed clip insert leaves an unreferenced WAV; no media GC after undo/delete/freeze. (Verified/Unknown split as noted.)

### P2 — Persistence and formats

- **SMF import is lenient and unbounded, drops meter, and merges Format 0 channels.** `crates/daw-core/src/midi.rs:69-163` parses without midly `strict` (partial tracks import as success), reads the whole file (`:212-215`) and expands notes before the track cap; `:92-161` ignores `MetaMessage::TimeSignature`; `:181-197` makes one track per SMF track, so Format 0 channels merge. Large/corrupt files can freeze/OOM; 3/4 music is padded to 4/4; drums play as pitched notes. Enable strict parsing, cap bytes/events/notes, apply the first meter to an empty project, and split Format 0 by channel. (Verified code; OOM magnitude Likely.)
- **No project schema version; unknown fields are lost on re-save.** `crates/daw-core/src/model.rs:1444-1472` has no `version`; `from_json` ignores unknown fields, and save writes only known fields. Downgrade/mixed-version round-trips silently drop newer settings; a newer enum variant fails the whole open with a generic error. Add a version + migration and either preserve or explicitly reject unknown fields. (Verified absence.)
- **ID exhaustion collides with `MASTER_BUS_ID` and defeats duplicate repair.** `model.rs:30` reserves `u64::MAX` for the master; `:1520-1548` saturates `next_id`; `:2142-2145` returns `u64::MAX` forever; `:4710-4717` assigns already-seen saturated IDs. A hand-edited project can make every new entity collide with the master pseudo-track. Reserve the value, cap `next_id < MASTER_BUS_ID`, and error at exhaustion. (Verified.)
- **Decoded-audio cache has no global byte budget, and long files cannot be imported.** `crates/daw-engine/src/audio_file.rs:150-155` caps a single clip at 64M frames/512 MiB (≈23 min at 48 kHz), while `:286-292` keeps every referenced full `Arc<DecodedAudio>` and `:376-397` evicts only unreferenced paths. Ten 10-minute stereo files are >2 GB. Add a global budget/LRU or stream long media, and surface the per-file boundary. (Verified limit; memory impact Likely.)
- **Non-UTF-8 media paths are lossy.** `crates/daw-ui/src/media.rs:261-270,305-313` stores `to_string_lossy()`, so a Linux filename with invalid UTF-8 is stored with U+FFFD and no longer matches the decoded cache/file. Use `OsString`/path serialization or reject with a clear error. (Verified code.)
- **Native plug-in GUI edits do not mark the project dirty or reach recovery/close guards.** `crates/daw-ui/src/clap_sync.rs:274-338` snapshots only at explicit save/recovery/export/restart/remove/move; `main.rs:527-544` and `project_files.rs:271-284` gate on `is_dirty`. A third-party editor knob change on a clean project can be lost on Close/crash. Hook parameter/state callbacks or periodically compare state and set dirty. (Likely — needs a real third-party GUI.)
- **Load can return `MAX_TRACKS + 1` and silently truncate extra content.** `model.rs:1604-1616` truncates to `MAX_TRACKS` then may append a fallback instrument, yielding 65; engine paths `.take(MAX_TRACKS)` (`graph.rs:1894`, `audio_file.rs:456`) silently drop it. Clamp before the fallback and warn on dropped tracks/effects. (Verified.)
- **Grouped P3:** SMF Format 2 is accepted and merged as parallel; save does not call `sanitized()` (a future NaN would serialize as `null`); settings do not persist output backend/device or MIDI port, so every launch reverts them (`app_settings.rs:25-67`). (Verified/Likely as noted.)

### P2 — CLAP hosting, PDC and routing

- **Freeze/bounce/stem renders drop sidechain sources and offline restarts lose routing.** `crates/daw-engine/src/export.rs:298-409` retains only selected tracks/group members/return feeders; a sidechain source elsewhere is removed, so the compressor never ducks. `:528-538`/`:706-763` restart plugins with only `SetNode`, losing `SetSidechain`. Freeze bakes the difference permanently. Retain sidechain-only sources or disable freeze with a warning, and re-send sidechain after offline reactivation. (Verified.)
- **Preset/state loads leave the `param_sent` cache stale.** `crates/daw-engine/src/graph.rs:969-983` skips when the lane value equals the last sent value; only `SetNode`/`SetParam` forget entries (`:2621-2622`, `:2645-2646`), and preset apply (`crates/daw-ui/src/clap_ui.rs:976-997`) / live state load (`clap_sync.rs:423-431`) do not. A Read lane stops winning after a preset until its value changes. Add a command to `forget_sent_params` after successful state load. (Verified.)
- **Group→group sidechains can read zero/stale audio depending on order.** `graph.rs:1323-1344` zeroes every slot at the start of pass 1; dependency ordering covers only pass 0 (`:1350-1414`), and the read at `:1548-1580` copies another slot's `out_l/out_r`. A group source later in channel order is zero; changing callback sizes can expose shorter stale tails. Include groups/returns in ordering or make sidechain taps a post-render phase with a valid-length field. (Verified same-pass zero; stale tail Likely.)
- **Dynamic `params.rescan`/`clear` never refreshes the audio-thread spec table.** `clap_host.rs:692-699` makes `clear` a no-op, specs are captured only at activation (`:1225-1280`), and `clap_sync.rs:53-56` clears only UI caches. New IDs are dropped, changed ranges use old min/max, removed params remain automated. Request reactivation or publish a new spec table. (Verified.)
- **CLAP-reported tail is registered but never queried.** `clap_host.rs:523,571,704-712,744` stores the extension but never calls `PluginTail::get`/reads `tail_changed`; export uses a fixed 1.5 s default (`export.rs:438-443`), and freeze/bounce use `ExportConfig::default()` (`track_render.rs:115-122`). 3–5 s reverb/delay tails are truncated and freeze bakes the truncation. Query and use `max(user_tail, plugin_tail)`. (Verified extension unused; impact Likely.)
- **Muted/non-solo tracks with pre-fader sends export without their plugins.** `export.rs:481-491` mounts plugins only for audible tracks; live mounts all non-frozen tracks (`clap_sync.rs:347-365`), and pre-fader sends tap before the mute/solo fader (`graph.rs:1677-1697`). The exported wet return differs in timbre/level from live. Mount plugins for any track with a pre-fader send or gate pre-fader sends consistently. (Verified paths diverge.)
- **CLAP controller state leaks across loops/seeks; live sustain/bend is stomped.** `clap_host.rs:1614-1623` resets only CC64 and pitch bend; a CC1=127 inside a loop with no pre-loop value persists into the first part of every later pass. Conversely, every wrap/seek sends CC64=0/bend=0 to all CLAP instruments, interrupting a live-held pedal/bend. Track sequencer CC state and separate it from live input. (Verified code; live path Likely.)
- **Grouped P3:** master inserts receive chunk-start transport while their input is PDC-delayed (`graph.rs:2100-2102`, `:2138-2144`); bounce loses `output_bus` and duplicates pre-fader sends (`track_render.rs:246-262`); GUI editors stay open across deactivate/reactivate (`clap_sync.rs:28-38`, `:101-122`); drums pad meter decode casts a bit mask to a numeric f32 and always reads 0 (`framework.rs:477-479`, `clap_ui.rs`/`device_chain.rs:1122`); installing `OverDAW.clap` can duplicate built-ins and the scan blacklist has no UI clear (`plugin_worker.rs:491-531`).

### P2 — DSP and built-in plugins

- **24 General MIDI drum keys are silent.** `crates/daw-plugins/src/drums.rs:64-82` returns `None` for 54, 58 and 60–81 (tambourine, vibraslap, congas, timbales, agogo, cabasa, maracas, guiro, claves, woodblocks, cuica, triangle…). The “every GM drum” test at `crates/daw-plugins/src/lib.rs:240-268` covers only 20 keys. Standard GM parts lose those notes. Map the missing keys and test all 35..=81. (Verified.)
- **First arp step after enabling Note FX uses hardcoded 48 kHz/120 BPM.** `note_fx.rs:131-132` initializes `arp_sr: 48_000`, `arp_bpm: 120.0`; `:309-317` uses them before the first `tick` refresh. At 96 kHz the first eighth is 12,000 instead of 24,000 samples (100% early); at 44.1 kHz it is 8.8% early. Initialize from the render context in `set_configs` or always tick. (Verified.)
- **Modulators and Note-FX clocks advance once per render chunk.** `graph.rs:2084-2089` caps chunks at 256 only when automation lanes exist; `:621-742` advances LFO/EnvFollower/arp once per chunk, and `clap_host.rs:1469,1488` queues events at offset 0. A 4,096-frame/48 kHz buffer updates a 4 Hz LFO ~11.7×/s (staircase), and arp steps are up to 85 ms early. Include modulators/note FX in the chunk cap or schedule sample offsets. (Verified mechanism; audible Likely.)
- **Reverb pre-delay is unsmoothed.** `crates/daw-plugins/src/reverb.rs:134-146` uses the raw parameter each render; automating 12→100 ms jumps the read pointer by 4,224 samples at 48 kHz, stepping the wet signal. Smooth/crossfade the read pointer. (Verified mechanism; audible Likely.)
- **Delay ping-pong dry seed is asymmetric; centered sources lean left.** `delay.rs:107-112` sets `input_l = x`, `input_r = 0.75x` at the default 0.5 ping-pong (2.5 dB left on the first echo; 6 dB at 1.0). Add the symmetric term or use a proper ping-pong topology; test centered impulse L/R energy. (Arithmetic Verified; intent Likely.)
- **Sampler one-shot mode swallows note-offs and survives Stop.** `sampler.rs:229-231` caches `one_shot` globally, `:386-401` ignores note-offs while set, `:419-421` updates it in render. Enabling it while a looped voice is held strands the loop; a one-shot keeps playing after transport Stop/seek until it ends (up to ~85 s). Snapshot per voice and force choke on Stop. (Verified mechanism.)
- **Drums clap envelope steps upward at 33 ms.** `drums.rs:244-256`: after three 528-frame bursts the burst amp is ~5.6e-9, but the tail envelope starts at ~0.249, a 0.05–0.25 discontinuity at level 1.0. Use one continuous envelope or crossfade. (Envelope math Verified; audible Likely.)
- **Sampler state is cloned/hashed/serialized on ordinary interactions.** `framework.rs:278-282,524` clones the full extra on save; `clap_sync.rs:294-304,411,418-431,132-135` saves/compares full blobs on state-dirty; `device_chain.rs:1150,1175-1191` hashes the whole blob every frame and re-decodes peaks. A 32 MB sample means tens of MB of copying/hashing per gesture/frame and ~100 MB JSON. Key by `Arc` identity/generation and keep PCM out of the param blob. (Verified code; magnitude Likely.)
- **Grouped P3:** reverb sum and loudness squares can overflow f32 at extreme finite amplitudes (reachability needs a broken/hot plugin); synth phase subtracts 1.0 only once (key 127 below ~12.5 kHz); unsmoothed delay/chorus/drums/sampler/synth/metronome gains can zipper; FmKeys steals voices with no de-click and same-pitch overlaps share a voice; limiter ceiling drops can exceed the new ceiling for up to 5 ms; delay/chorus feedback tails are not denormal-flushed.

### P2 — UI focus, shortcuts, layout and DPI

- **Header right cluster overflows at 960×600 and 125–150% zoom.** `crates/daw-ui/src/main.rs:1593-1594` sets compact below 1000×620; `:1961-1974` reserves 280 pt while the fixed right cluster is ~420+ pt (`:1978-2088`). The workspace tabs overlap the search trigger/title; at 150% the panel toggles also collide. Measure desired widths or collapse the tab switcher below ~1100 pt, and add accesskit-bounds assertions. (Layout arithmetic Likely; needs screenshot.)
- **Compact Track Inspector: View menu is a no-op and the window blocks every editor shortcut.** `main.rs:1595-1601` includes `compact && show_compact_inspector` in `dialog_keyboard_id`, `:1809` toggles `show_synth_panel` while `:2049-2053` toggles `show_compact_inspector`, and `track_inspector.rs:21-32` uses the compact flag. View > Track Inspector does nothing; opening it disables Space/Delete/Ctrl+Z/Ctrl+S. Use one compact-aware flag and stop treating a non-modal tool window as a dialog. (Verified.)
- **Async audio import leaves stale Mixer focus and yanks the user out of Mixer.** `media.rs:282-285,323-326` sets `bottom_tab = PianoRoll` but not `editor_focus`; `main.rs:1605` captures `previous_tab` after `poll_media`, and `:2287-2289` resets focus only on a tab change. Import from Mixer → Clip view with no editor shortcuts; the async completion also switches tabs seconds later. Set focus with the tab and don’t auto-switch if the user changed tabs. (Verified.)
- **Escape in Audio & MIDI Settings closes the whole window when a dropdown is open.** `audio_settings.rs:15-20` checks the window before dropdowns at `:40-54` etc. Esc to dismiss a device/rate/buffer dropdown closes settings and stops input testing. Add `!egui::Popup::is_any_open(ctx)`. (Verified.)
- **CLAP parameter editor: no double-click reset and a stale filter.** `clap_ui.rs:919-928` omits `.reset(default)` despite `default_value`; `param_filter` (`:29,61,844,602-628,970-974`) persists across editor open/close, so a new plugin can show “no parameters”. Add reset and clear the filter on editor change. (Verified.)
- **Focused Arrangement ruler arrows both seek and change clip selection.** `timeline.rs:3476-3484` reads arrows without consuming; `:3969-3981`/`:4203-4222` also navigate clips. After Tab-focusing the ruler, an arrow moves the playhead and the selection, so a following Delete can target a different clip. Consume the keys or skip navigation while the ruler has focus. (Verified via Tab focus.)
- **Undo to a clip-less project leaves `EditorFocus::PianoRoll`, killing shortcuts.** `main.rs:1075-1097` does not normalize focus; `:2287-2289` resets only on tab change. Undo a clip creation → “Start arranging” with PianoRoll focus and no piano-roll UI; Delete/arrows do nothing. Apply the `replace_project` rule after undo/redo. (Verified.)
- **Palette can be armed while a blocking window is open and appears later.** `main.rs:1978-1988`/`:1724-1728` call `palette.open()` directly; the gate is only in `command_palette.rs:56-64`. Open Audio Settings, click the header search, close settings → the palette appears with a blank query and steals focus. Gate the open calls or clear the armed state. (Verified.)
- **`Ctrl+T`/`Ctrl+Shift+D` are dead in Devices and `Ctrl+Shift+D` is dead under PianoRoll focus.** `keyboard_input.rs:34-61` implements them for Mixer only; `timeline.rs:503-507`/`:3886-3898` runs only when the timeline is drawn/focused; `main.rs:2660-2671` does not draw the timeline in Devices. Advertised shortcuts silently do nothing. Move track-level add/duplicate to the global handler. (Verified.)
- **Grouped P3:** track-inspector rename commits on Escape while timeline/mixer cancel (`track_inspector.rs:157-174`); the command palette at 640×400 may exceed its max height; take-switcher height is unclamped for many takes (`timeline.rs:4098-4128`).

### P2 — Undo, clipboard and automation

- **Touch/Latch sessions record stale/out-of-order history, can finish while held, and miss dirty tracking.** `auto_write.rs:62-70` clones `before` after the first delta; `:99-120` ends Touch after 50 ms without a write even while held; `:133-213` pushes `session.before` at finish, so a Latch session’s pre-state can land on top of later unrelated edits. `:80-93` never marks dirty; only `:211` at finish does, and the close guards do not check `auto_session`. Store the pre-gesture snapshot on press, finish on pointer release, mark dirty per write, and include the session in guards. (Verified timing/order; audible ramp Likely.)
- **Plug-in parameter lane Off/Read races the first Touch/Latch frame and is global to all controls.** `device_chain.rs:127-150` and `clap_ui.rs:1080-1117` switch the lane Off when `auto_session.is_some()`, but the session is created later by `note_auto_write` (drained at `main.rs:2850-2852`); the first frame records lane-Off as the undo “before”. While any session exists, nudging a different plugin’s slider is treated as writing, leaving its Read lane on; `SetParam` then invalidates `param_sent` and automation can stomp the hand edit. Boolean/stepped params never queue a live write (`clap_ui.rs:902-957`). Base the decision on the current target/drag and create the session before it. (Verified.)
- **Merely pressing/no-op-dragging a plugin parameter creates a dead undo entry and clears redo.** `clap_ui.rs:929-931` sets `param_held` on pointer-down, `:1080-1084` records a snapshot before any value change; `device_chain.rs:919-925,129-131` does the same at a range limit; `clap_ui.rs:976-998` re-records the active preset, and `keyboard_input.rs:48-59` records before a duplicate that can return `None`. Defer the snapshot to release + actual change. (Verified.)
- **Cut + Paste loses automation.** `timeline.rs:4481-4501` cuts by copying clips then `delete_clips(..., auto_follow)`; the clipboard (`clipboard.rs:58-93`) carries no automation, so Cut removes the source points and Paste restores none. Include lane key/enabled/points/templates in the clipboard and reinsert with the same destination compatibility check. (Verified.)
- **Clipboard paste trusts external JSON: offset overflow and unbounded loop expansion.** `clipboard.rs:52-55` accepts any `OverDAW clipboard v2` text; `:209` does unchecked `top + track_offset` (debug panic/release wrap); `:216-235` pushes clips raw with no sanitize. A looped clip with `length_ticks = u64::MAX`, `loop_length_ticks = 1` expands ~1.8e19 times in `compile_sequence` (`model.rs:4575`), hanging/OOMing the UI. Clamp/reject untrusted fields, use checked math, and cap loop iterations. (Verified static; crafted payload.)
- **Undo cannot restore parameter values for CLAP plugins without the `state` extension.** `clap_host.rs:925-937` returns an empty state when the extension is absent; `clap_sync.rs:408-435` skips `load_state` when both blobs are empty. The undo step is consumed but the live parameter/sound stays edited. Persist per-slot parameter values and re-apply them, or refuse to record parameter undo for state-less plugins. (Verified code; impact depends on plugin.)
- **Automation lane view indices drift when inserts/instruments are removed outside the timeline.** `timeline.rs:61-63,73-135` uses positional `Plugin(i)` indices; `:5208-5211` only bounds-checks. Removing FX0 shifts FX1→0, so an open `Plugin(1)` now edits FX2. `clap_sync.rs:140-171,259-271` and `track_inspector.rs:467-478` do not remap the view. Key lanes by `(slot, param_id)` or remap on every mutation. (Verified path; needs 3+ lanes to be visible.)
- **Grouped P3:** deleting the last automation point leaves Read enabled (`timeline.rs:5302-5308`, `:5444-5448`); `finish_save` clears `gesture_in_progress` without ending/cancelling the gesture (`project_files.rs:419-425`); undo labels are generic (“Edit Several Tracks” for a cross-track move); typing/nudge coalescing is surface-dependent; thinning uses a 0.01 linear epsilon and skips points within 20 ticks of an endpoint; rescan does not refresh `ParamLane` min/max/stepped; instrument swaps leave slot-0 modulator targets; history is count-capped (100) with no byte budget; undo/redo does not cancel in-flight drags; Latch forward seeks can erase points.

### P2 — Performance and scalability

- **Every user CLAP parameter edit re-serializes every mounted plugin's state.** `clap_sync.rs:49-58,132-135,274-306` snapshots all instances and calls `save_state` on each; `clap_host.rs:1430-1435,970-975,1664-1667` marks `params_applied` for any user edit. With a 32 MB sampler state, each frame of a drag copies tens of MB. Track dirty instance IDs and debounce/coalesce. (Verified path; frame cost Likely.)
- **Note drags/resizes recompile the entire project sequence every frame.** `piano_roll.rs:2588-2591,2602-2604,2620-2622` set `sequence_dirty` per drag frame; `main.rs:2652-2654` calls `sync_sequence_to_engine`, which builds `PreparedSequence::new(project.compile_sequence())` (`main.rs:834-837`); `model.rs:4559` walks every track/clip/note. A 50k–100k-note project allocates ~1.6–3.2 MB + indexes per frame. Compile on release/incrementally. (Verified path; impact Likely.)
- **Sample browser renders every file every frame and spawns uncancelled scans.** `sample_browser.rs:146-161,337,386-435` filters/clones and lays out every row with a linear favorite scan (`:398`); `:94-109` starts a new thread per Refresh and never cancels. 10k files → 10k layouts/frame; rapid Refresh runs parallel disk walks. Use virtualized rows, cached filter results, a `HashSet`, and one cancellable worker. (Verified code; impact Likely.)
- **Piano-roll ghosts and automation lanes paint project-wide data without viewport culling.** `piano_roll.rs:3747-3802` loops all tracks/clips/notes and does `visible.iter().position` per note; `timeline.rs:5589-5616` builds a Vec of every automation point plus subdivisions per frame, and `:5225-5229` scans per hover. 100k notes/12k points cause visible stalls. Query interval indexes / binary-search the visible span. (Verified code; impact Likely.)
- **Unbounded engine-command backlog under a stalled callback.** `engine_commands.rs:10-11,34-41` flushes into `rtrb` and retains an unbounded `VecDeque`; continuous values coalesce but `NoteOn`/`NoteOff`/`SetPlaying` do not. A hung device + QWERTY play grows the queue and replays stale notes/transport on resume. Cap it or report/discard safely. (Verified code.)
- **Per-callback command/MIDI/CLAP drains have no budget.** `graph.rs:50` ring capacity 2048; `:2055-2058` drains command/MIDI/CLAP rings fully; `:2282-2284`, `:2364-2366`, `:2592-2594` process every entry. A full ring can retire nine plugin nodes or scan thousands of slots in one block. Add per-callback limits and telemetry for deferred work. (Verified shape; impact Likely.)
- **Grouped P3:** telemetry publishes 64 track slots and walks 64×16 voices per callback (costly at 16-frame buffers); legacy non-prepared sequence paths are quadratic but UI uses prepared paths; muting/skipping leaves `StereoSvfFilter` state; multi-port CLAP feeds only two input channels and zeroes all declared outputs; `clap_host` caps held sequencer notes at 64 and silently drops further note-ons.

### P2 — Tests, CI and packaging

- **The highest-risk UI↔engine orchestration paths have no tests.** `clap_sync.rs` (518 LOC), `media.rs`, `audio_settings.rs`, `keyboard_input.rs`, `track_inspector.rs` and `overdaw-clap` have zero `#[test]`s; `plugin_worker.rs` tests only watchdog/progress parsing, while `export`/`export_stems`/`render_track` spawn `current_exe` and are never exercised. `track_render.rs:316` bypasses `render_track` with a direct engine call. A heartbeat/argument change can break all exports/freeze while CI stays green. Add real subprocess-mode tests, a fake mounted-plugin harness for `clap_sync`, and a `MediaLoader` stale-reply test. (Verified test map.)
- **No performance or stress tests.** None of the sequence-compile, sample-list, ghost-paint, sampler-hash, full-ring, long-export or 10k-file issues would fail CI if doubled. Add criterion-style budgets or bounded integration fixtures.
- **CI never compiles macOS or the feature-gated audio backends.** `.github/workflows/ci.yml:12-32` runs only default features on Ubuntu + Windows; `jack`/`pipewire`/`realtime`/`asio` are feature forwards with no `cfg(feature)` code, and macOS branches are unreachable. No release/`.clap` build or `clap-validator` job; `dtolnay/rust-toolchain@stable` + `-D warnings` means a new compiler can break CI; scripts use `cargo build` without `--locked`.
- **Packaging/installer hazards.** `scripts/install-free-clap-plugins.ps1:79-80` removes the existing bundle before copying (a failed/locked copy leaves nothing); `:97` does not check the installer exit code; downloads have no checksum/signature; `build-overdaw-clap.sh:11-14` and `.ps1:10-13` hard-code `target/release`, ignoring `CARGO_TARGET_DIR`; the shell script refuses macOS. The GitHub token is correctly kept on API headers only (`:46-49`), not CDN downloads.

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | **At risk** | Steady-state callback is alloc/lock/log/host-panic free on traced paths; group+return PDC clamps and multi-MB clears are P1. |
| Timing & tempo | **At risk** | Tick↔sample/tempo-map math round-trips exactly; loop semantics, section-edit tempo sync and cycle edits are wrong. |
| CLAP & built-in plugins / PDC | **At risk** | Normal PDC and built-in kernel guards are correct; alignment cap, tails, state-cache/rescan, panic and isolation gaps remain. |
| Recording, export & file safety | **At risk** | Atomic staging/commit is solid; Save Take As, guard dirty, group auto-arm, Escape and return stems can lose or corrupt work. |
| Persistence & formats | **At risk** | Load is all-or-nothing and defaults are good; loop budget, state-blob amplification, SMF fidelity and relink gaps remain. |
| DSP correctness | **Healthy with caveats** | All kernels sanitize non-finite input; limiter/denormal/loudness tests are real. Note-FX voice management, GM map and smoothing are the gaps. |
| UI focus, shortcuts & DPI | **At risk** | Focus gates and modals are mostly correct; Escape ownership, header overflow, compact inspector and async-import focus are P1/P2. |
| Undo / clipboard / automation | **At risk** | COW history and engine-visible undo refresh are good; cross-track automation loss and Touch/Latch lifecycle are P1/P2. |
| Perf & scalability | **At risk** | COW snapshots and async media are strengths; per-frame project/plugin-state work and unculled painting are P2 cliffs. |
| Tests & CI | **At risk** | 379 tests pass, but orchestration/subprocess paths, features, macOS, packaging and perf are untested. |

## Prior-audit reconciliation

The two earlier reports at this snapshot are independent passes, not ground truth. This pass re-checked their top items:

- **Codex P0 “protect project media when saving a parked take”** — **Still open**, confirmed and personally re-read; now P0 above.
- **Codex P0 “bound loop preparation before opening a project”** — **Still open**, confirmed; now P0 above.
- **Prior P1 looped-audio move/paste/tempo collapse** — **Still open**; independently confirmed with a different numeric fixture.
- **Prior P1 Insert/Delete/Duplicate/comp destroys loops** — **Still open**; confirmed in the model split/section paths.
- **Prior P1 return-stem gain/pan/frozen/group** — **Still open**; confirmed in `export.rs` and the graph's pre/post taps.
- **Prior P1 chord collapse / arp note-off leak / Note-FX wrong-source releases** — **Still open**; three independent auditors converged.
- **Prior P1 guard-Save take bookkeeping** — **Still open**; confirmed at the exact callback.
- **Prior P1 hardware All-Notes-Off leaves CLAP sustaining** — **Still open**; confirmed the missing `clap_rack` panic call.
- **`AUDIT_FINDINGS.md` “isolate live third-party CLAP”** — **Still open**; re-verified in-process load/process/GUI and no `catch_unwind`.
- **`AUDIT_FINDINGS.md` inspector residuals** (section jump, numeric fade fields, end-of-audio marker) — not re-audited in this pass; no new evidence, so they remain *Unknown/Still open*.
- **Resolved claims that still hold:** atomic take writes, watchdog-from-launch, token handling, tempo preservation on MIDI import with audio, single-instrument invariant, palette recording guard, saturated paste length, normal PDC/limiter latency, non-finite ingress guards, denormal flushes and loudness calibration.
- **New this pass (not in the prior reports):** freeze-during-process panic, stale live tempo map after section edits, group+return PDC cap, multi-MB callback clears, cross-track automation loss, Group auto-arm, Escape-through-popup take loss, sampler >4M behavior, and the full 10-auditor P2 inventory.

## Recommended sequence

1. **P0 hotfix batch (do first):** route Save Take As through `check_destination` + real overwrite consent; make `poll_clip_process` treat frozen tracks as stale and block Freeze while a process is pending; add a repeat/event budget to load and compile. Add the three regression tests named above.
2. **Take/recording safety:** make a guard-committed take dirty + undoable; refuse Group/Return auto-arm; fix Escape ownership (`Popup::is_any_open`, CLAP editor) and hardware panic; add the four UI-side tests.
3. **Loop model overhaul:** define one cycle-aware `AudioClip` source window, make `retime`/trim/split cycle-relative, unroll or preserve repeats in section/comp ops, share one repeat traversal with SMF export, and mark `tempo_changed` on every action that mutates the map. This is the batch that removes the largest class of silent arrangement corruption.
4. **Export and automation correctness:** fix return stems (pre/post fader, pan, frozen/group), retain sidechain sources in freeze/stems, and validate the destination before draining automation on cross-track moves.
5. **Note FX and sampler:** distinct chord-tone ids, per-note source/id dispatch, release-before-overwrite arp, `FxOut` sizing, and the sampler frame cap + compact state encoding.
6. **RT/PDC hardening:** size the group+return alignment delay, stop silent clamping, bound in-callback clears, and add per-callback drain budgets.
7. **P2 batches** in the subsystem order above; then the long-deferred out-of-process CLAP hosting epic (sequence last — its blast radius is the whole host boundary).
8. **Human verification:** listening/DPI/device passes listed under *Not checked* before declaring the P1 audio fixes closed.

## Not checked

- **No listening/ear tests:** zipper/thump, loop-phase/content after the fixes, arp timing, chord/voice behavior, reverb pre-delay, delay ping-pong, clap envelope, tail truncation, PDC alignment, Escape/undo feel.
- **No GUI/DPI run:** 960×600, 125%/150%, header/inspector/take-menu reachability; layout findings are static.
- **No real devices:** input unplug mid-take, backend fallback, buffer-size clamping, count-in Escape at the transition frame.
- **No feature-gated builds:** `asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus`; no macOS build. CI only checks default features on Linux/Windows.
- **No adversarial runtime tests:** real crashing/hanging third-party `.clap`, disk-full/kill-mid-write, crafted project/clipboard/SMF/audio corpora, power-loss durability, >23-minute media, 10k-file sample library, 100k-note projects, long normalized exports. Static evidence is marked above.
- **P2 coverage:** P2 items are auditor-traced static findings, spot-checked at the cited lines where two auditors overlap; they were not all re-read line-by-line by the coordinator. P0/P1s were.
- **Excluded:** `AUDIT_FINDINGS.md` inspector residuals, manual installer runs, and third-party plugin/VST validation.

## Appendix A — 10-auditor coverage

| # | Scope | Files read in full / coverage | Verdict |
| --- | --- | --- | --- |
| 1 | RT callback, graph, sequencer, synth, FX, CLAP process, kernels | 30 files (engine callback path + core rings + all plugin kernels) | At risk; no alloc/lock/panic on traced path |
| 2 | Timing/tempo math, loops, section ops, snap, Note-FX clocks | `daw-core` in full + sequencer/note_fx/tempo_clip/export + UI timing sites | At risk; core math exact, higher layers wrong |
| 3 | CLAP hosting, PDC, routing, state, tails, GUI, scripts | clap_host/clap_ui/clap_sync/plugin_worker/device_chain + all plugins + scripts | At risk; normal PDC correct |
| 4 | DSP correctness and built-in kernels | entire `daw-plugins` + engine fx/synth/loudness/metronome/note_fx | Healthy with caveats |
| 5 | Recording, export, recovery, file safety | audio_input/export/audio_file/file_io + recording/project_files/plugin_worker/capture/media/audio_settings | At risk; atomic plumbing solid |
| 6 | Persistence and formats | core model/midi/file_io/history + audio_file/export + project_files/media/sample_browser/app_settings | At risk; load is all-or-nothing |
| 7 | UI focus, shortcuts, modals, layout, DPI | 15 UI files in full + timeline/piano-roll focus sites | At risk; focus gates mostly good |
| 8 | Arrangement and piano-roll editing | timeline/piano_roll/audio_clip_editor/clip_edit/clip_process/clipboard/tempo_lane/track_render/capture/auto_write/status_bar | At risk; one crash, loop corruption |
| 9 | Undo, clipboard, automation | history/command/shared + clipboard/clip_edit/auto_write/tempo_lane/clap_sync + targeted model/UI | At risk; history core good |
| 10 | Architecture, perf, tests, CI, packaging | all 70 `.rs` inventoried; all manifests/lib/main; CI, scripts, plugins | At risk; layering clean, perf cliffs |

Every one of the 70 Rust source files was read or inventoried by at least one auditor; the hotspot files (`graph.rs`, `model.rs`, `timeline.rs`, `clap_host.rs`, `piano_roll.rs`, `export.rs`, `recording.rs`, `project_files.rs`) were read in full by three to five auditors. The 10-agent design deliberately partitions the tree so every path is covered without ten redundant 74k-line reads.

## Appendix B — metrics (bash equivalent; `metrics.ps1` aborts on Linux)

```
=== OverDAW metrics (bash equivalent; metrics.ps1 aborts on Linux: null Path) ===
Root: /tmp/opencode/overdaw-main
Date: 2026-12-08 23:29

--- Git ---
f8258ab Fixup 5: consolidated 4-pass audit fixup (items 1-15, batches 1-5)
3731e26 Fixup 4: post-b0d9887 review pass (17 High/Medium findings)
b0d9887 Fixup 3: polish and regression tests (P2 #1-#5, tests #1-#7)
fe41708 Phase 6: PARAM_MOD host modulators, note FX chain, warp markers + transient slicing
...
Status: (clean)

--- Size & tests per crate ---
daw-core       files=10   LOC=10655   #[test]=87
daw-engine     files=16   LOC=19269   #[test]=136
daw-plugins    files=13   LOC=4756    #[test]=26
daw-ui         files=30   LOC=39534   #[test]=131
overdaw-clap   files=1    LOC=6       #[test]=0

--- Largest files (top 15) ---
  7743  crates/daw-ui/src/timeline.rs
  7164  crates/daw-core/src/model.rs
  5718  crates/daw-engine/src/graph.rs
  4958  crates/daw-ui/src/piano_roll.rs
  3549  crates/daw-engine/src/clap_host.rs
  3392  crates/daw-ui/src/main.rs
  2901  crates/daw-ui/src/theme.rs
  2383  crates/daw-ui/src/recording.rs
  2369  crates/daw-ui/src/mixer.rs
  2116  crates/daw-ui/src/project_files.rs
  1967  crates/daw-engine/src/export.rs
  1659  crates/daw-engine/src/sequencer.rs
  1571  crates/daw-ui/src/device_chain.rs
  1477  crates/daw-ui/src/clap_ui.rs
  1371  crates/daw-ui/src/audio_clip_editor.rs

--- Pattern counts: ALL crates ---
unsafe blocks                10
lock() calls                 6
Mutex/RwLock mentions        7
alloc-shaped calls           1160
unwrap()                     964
expect()                     67
panic/todo/unimplemented     19
TODO/FIXME/XXX/HACK          0

--- Pattern counts: RT crates (daw-engine + daw-plugins) ---
unsafe blocks                10
lock() calls                 6
Mutex/RwLock mentions        7
alloc-shaped calls           196
unwrap()                     413
expect()                     20
panic/todo/unimplemented     4
TODO/FIXME/XXX/HACK          0
```

Lead notes: all 10 `unsafe` sites are the CLAP dynamic-library load/entry calls in `clap_host.rs` (8 in tests); the six `lock()` calls are the sampler's main-thread/activation extra-state mutex and the MIDI handoff mutex, none in `process()`. Raw counts are not findings; every P0/P1 above was traced to a reachable path. The full pattern/site output is in `/tmp/opencode/overdaw-metrics-bash.txt`.
