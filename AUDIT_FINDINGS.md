# OverDAW Audit Findings — Consolidated

- **Audited source:** `f8258ab` “Fixup 5: consolidated 4-pass audit fixup (items 1-15, batches 1-5)”. Repository `main` also contains three audit-only commits (`6d110c2`, `d3d8df1`, `465ddab`) that do not touch `crates/`, `Cargo.*`, `.github/` or `scripts/`.
- **Scope:** Full audit of `daw-core`, `daw-engine`, `daw-plugins`, `daw-ui`, `overdaw-clap`, scripts and CI; checklists 1–9. Consolidated from three independent audits (Windows/orchestrator, Linux subsystem dives, and a second Linux/Codex pass), deduplicated and re-checked against the audited source.
- **Verification:** `cargo fmt --all -- --check` exit 0; `cargo clippy --workspace --all-targets -- -D warnings` exit 0; `cargo test --workspace` exit 0. This Windows run: **378 passed, 1 ignored** (daw-core 87, daw-engine 134 + 1 ignored, daw-plugins 26, daw-ui 131). The independent Linux audit reported **379 passed, 1 ignored** for the same source; the difference is platform/test-gating, not a failure.
- **Read-only:** No source or project files were modified by this audit. Findings marked **Verified** were re-read in source; **Verified by probe** means an independent audit executed a numeric fixture; **Likely** means static evidence is strong but the scenario was not executed.
- **Removed:** The previous working list and the three dated snapshots are superseded by this file. Their contents remain in git history; only current, non-stale findings are kept here.

## Executive summary

The build gate is green and the audio callback remains allocation/lock/log/panic-free on traced paths. No normal-path crash was found. Two P0 data/availability issues remain, both reachable through project/open or take-recovery workflows:

1. **Save Take As can overwrite media already referenced by the project**; the write is direct file I/O that Undo cannot recover.
2. **A crafted/extreme looped project can expand into billions of note/schedule entries on open**, hanging or OOMing the UI before the document can be rejected.

The main P1 cluster is **looped/warped editing**: moves and tempo changes truncate extended clips, section/split/comp/trim operations un-loop or misphase them, and warp-aware endpoints are not used. Next are recording-safety holes (Group recording, guard Save), Note-FX voice identity (chord IDs, arp catch-up, held duplication), live-engine sync after section edits, return-stem routing, and CLAP parameter state surviving unrelated Undo.

## P0 findings

### P0-1 — Save Take As can overwrite a WAV already referenced by the project

- **Where:** `crates/daw-ui/src/project_files.rs:1093-1095` calls `commit_unsaved_take_to` with no destination check; `crates/daw-ui/src/recording.rs:1208-1226` treats every forced path as overwrite-approved and writes before adding the clip. Project save/export use `check_destination` (`project_files.rs:1878-1909`); this path does not.
- **Confidence:** Verified (static) + prior audit. The native dialog’s replace prompt is the only guard.
- **Reachable path:** Park a failed take → “Save Take As…” → choose a `.wav` used by an active or alternate take (including an inactive take). The new recording replaces the previous source bytes; the clip now reads unrelated audio. Project Undo cannot restore the file.
- **Impact:** Permanent corruption of referenced media, not just the parked take.
- **Fix:** Run `check_destination(project, path, current_project_path)` before the forced write (and carry explicit overwrite consent through the picker); on refusal keep the take parked and report why. Test with a sentinel WAV used only by an inactive take; the sentinel must survive and the parked PCM must remain retryable.

### P0-2 — Unbounded loop preparation can hang/OOM on project open

- **Where:** `crates/daw-core/src/model.rs:4575-4577` tiles `length_ticks.div_ceil(loop_cycle_ticks)` with no cap and `sanitized()` does not bound loop length/cycle; `crates/daw-engine/src/audio_file.rs:501-531` builds one schedule entry per repeat. Project replacement compiles eagerly (`crates/daw-ui/src/project_files.rs:296-301,368`; `main.rs:834-836`).
- **Confidence:** Verified (static). A crafted project with `length_ticks = u64::MAX`, `loop_length_ticks = 1` requests ~1.8×10¹⁹ note events; a large user-extended loop can request millions before playback.
- **Reachable path:** Open a project file with an extreme loop, or a heavily extended looped clip. The UI thread expands notes/controls and the audio schedule before replacing the document; no budget rejects it first.
- **Impact:** App hang or OOM; watchdog only applies to export, not project open.
- **Fix:** Represent repeating patterns once or cap tiled events/iterations in `sanitized()`/`compile_sequence`/`build_schedule_for`; reject the load while keeping the previous document and report why. Test a short valid loop and an extreme fixture through the public load path without generating the full expansion.

## P1 findings

### P1-1 — Extended looped audio clips are truncated by move, tempo change, or Follow Tempo toggle

- **Where:** `crates/daw-core/src/model.rs:598-614` preserves `duration_secs` as one loop window; `:639-683` `retime` treats it as the whole clip; `:3018-3027` `move_audio_clip` calls `retime` even at the same tempo; `:1502-1515` tempo edits do the same; `crates/daw-ui/src/media.rs:274-320` sets `duration_secs` on import.
- **Confidence:** Verified by probe (Linux audit) + code read.
- **Reachable path:** Import a 1-bar source (2 s at 120 BPM/960 PPQ) → enable Loop → extend to 4 bars → drag the clip, paste it, change BPM, or toggle Follow Tempo off.
- **Numeric example:** 15 360-tick clip with 2 s window. Move by 240 ticks: `retime` computes a 4 080-tick end and collapses `length_ticks` to 3 840 (one bar). At 60 BPM it collapses to 1 920 ticks with a 480-tick cycle; each cycle plays only the first 0.5 s of the 2 s source. The Linux probe measured a 0.5 s/960-tick source arranged over 3 840 ticks becoming 960 ticks with a 240-tick cycle after a same-tempo move.
- **Impact:** Routine edits alter arrangement length and source playback; saved projects retain the wrong arrangement.
- **Fix:** A pure move must only shift start/markers. For looped clips, derive total length from `repetitions × new_cycle_ticks` (cycle from fixed source-window seconds for non-follow; keep tick length for follow-tempo). Add move/paste/BPM/follow-toggle tests with `duration == one cycle, length == N cycles`.

### P1-2 — Split/section/comp/trim/join destroy looped repetitions

- **Where:** `crates/daw-core/src/model.rs:4004-4036` (`split_midi_at` slices only stored pattern notes, clears looping), `:4047-4075` (`split_audio_at` clears looping and uses full multi-cycle offsets), `:4108-4114, 4215-4255, 4395-4414` (insert/delete/duplicate), `:3186-3295` (comp), `:3862-3865` (join); UI mirror `crates/daw-ui/src/clip_edit.rs:174-203, 246-286`.
- **Confidence:** Verified by probe + code read. Linux probe: insert time halfway through four MIDI repetitions yielded 1 note in the first half and 0 in the second (expected 2/2).
- **Reachable path:** Loop a MIDI/audio clip over multiple cycles, then Insert/Delete/Duplicate Time at a later cycle, Split, Trim, join, or swipe-comp. MIDI halves contain no later-cycle notes. Audio halves are unlooped; later-cycle offsets exceed the source window (silence) or start at the wrong phase. UI Split explicitly asserts `!looped`; for a half longer than one window, repeats are lost.
- **Impact:** Bar-level arrangement edits silently empty/truncate clips; saving makes it permanent.
- **Fix:** Materialise/unroll cycles before slicing, or keep `looped` with per-half cycle/phase and use cycle-aware offsets. Test insert/delete/duplicate/split/trim at cycle 2 of 3–4 and assert cycle count, note/control counts and rendered audio. Join must tile, not just clear `looped`.

### P1-3 — Warped split/copy endpoints ignore the warp curve; take switches keep stale markers

- **Where:** `crates/daw-core/src/model.rs:3994-4000` computes source seconds linearly/tempo-linearly; used at `:4047-4068, 4292-4297, 4435-4436, 3257-3269`. `set_audio_clip_take` (`:3110-3125`) and comp middle-piece assignment (`:3315-3320`) change `file_path`/`offset_secs` but leave `warp_markers`.
- **Confidence:** Verified by probe + code read. Probe: a marker mapping tick 960 → 0.75 s, split at 960, produced a 0.500 s right offset instead of 0.750 s.
- **Reachable path:** Warp a clip, then section-split/delete/duplicate/comp it, or switch to a take with a different file. Markers retained at/after the cut no longer match the linearly computed offset; switching takes applies the old file’s pins to the new file. The audio editor also accepts markers in later loop cycles that the loop renderer ignores (`audio_clip_editor.rs:770-795`; `tempo_clip.rs:94-104`).
- **Impact:** Warped audio jumps/overlaps at cuts; take switching can produce wrong source regions and discontinuities.
- **Fix:** Use the same piecewise-linear warp mapping for all split/copy/trim offsets, keep only interior pins per piece, and clear/remap markers when the take file changes. Add marker/between-marker and take-switch tests.

### P1-4 — Return-track stems do not reproduce the send graph

- **Where:** `crates/daw-engine/src/export.rs:324-393` retains only direct non-return senders, multiplies every send by static fader volume, forces pre-fader, clears volume automation, and mutes frozen feeders; `crates/daw-engine/src/audio_file.rs:425-432` excludes muted tracks from the schedule; `graph.rs:1673-1698` pre-fader taps are pre-pan.
- **Confidence:** Verified by probe + code read. Linux probe: zero-fader track with a pre-fader send produced master peak 0.056569 but Return WAV 0.000000.
- **Reachable path:** Export a Return stem with (a) a zero-fader/pre-fader send (canonical reverb send) → silent; (b) a hard-panned post-fader send → centre-panned and wrong level; (c) volume automation → static value; (d) a frozen feeder → muted and its clip excluded from the schedule; (e) a group feeder → group retained without members, so it sums silence.
- **Impact:** Stems do not match playback; common send-reverb workflows export silence with success status.
- **Fix:** Preserve original pre/post-fader semantics; bake pan/automation only for post-fader sends; use an explicit dry-mute/send-only routing flag rather than `muted`; recursively retain group members. Add zero-fader pre, hard-pan, automated post, frozen, group-fed and exact RMS/stereo tests.

### P1-5 — Note-FX voice identity is broken: chord tones share one ID, source/ID dispatch is dropped, and mount/bypass duplicates held notes

- **Where:** `crates/daw-engine/src/note_fx.rs:587-599` emits every chord interval with the source note ID; `crates/daw-engine/src/synth.rs:219-238` treats a repeated sequencer ID as a retrigger; `graph.rs:602-617` (`SetTrackNoteFx` dispatch) hardcodes Sequencer and `None` IDs; `graph.rs:2677-2683` re-chases notes into `note_on` without dedupe (`note_fx.rs:231-238`); `note_fx.rs:269-285` matches releases by pitch/source before ID.
- **Confidence:** Verified by probe (Linux chord probe) + code read.
- **Reachable path:** Enable Chord on a sequencer clip: root + intervals all carry the same ID, so the built-in synth overwrites one voice — only the last interval sounds. Hold a chord with Arp and toggle instrument bypass/mount: `restore_track_notes` appends duplicate held entries; the real note-off removes only one, so the arp continues. Any `SetTrackNoteFx` resync releases through the wrong source/ID, leaving live or id-aware CLAP notes stuck. Overlapping same-pitch notes release the wrong ID.
- **Impact:** Chord is audibly broken on sequencer tracks; routine structural syncs/mounts leave stuck voices; third-party id-aware plug-ins can stick.
- **Fix:** Derive a distinct note ID per chord interval; dispatch all `FxOut` with `note.source`/`note.note_id`; dedupe held notes by `(source, note_id, pitch)`; prefer exact ID matches on release; keep original input pitch for keep/filter checks. Add chord-through-synth, mount/bypass mid-note, SetTrackNoteFx mid-note and overlapping-ID tests.

### P1-6 — Arpeggiator catch-up drops note-offs

- **Where:** `crates/daw-engine/src/note_fx.rs:363-372` may run up to four `arp_step` calls per chunk; `:488-502` gates only once at tick start; `:569` resets `arp_sounding_count` and overwrites the entry without offs.
- **Confidence:** Verified by code read (RT dive).
- **Reachable path:** 1/32 at 240 BPM (≈31 ms/step) with an 8192-frame block (170 ms at 48 kHz) or 1/16 at 300 BPM with a 4800-frame callback. Multiple steps fire at the same `arp_phase`; only the last is tracked/released, so earlier voices sustain until stop/panic. Backlogs beyond four steps also leave `next_step_phase` permanently behind.
- **Impact:** Stuck arp voices and wrong rhythm; offline export and large host buffers are affected.
- **Fix:** Emit offs for existing `arp_sounding` at the start of every `arp_step` (or process catch-up sample-accurately); re-anchor when behind. Test 2–4 steps in one `tick` and assert every on has an off.

### P1-7 — Guard “Save” commits a take without dirty/history bookkeeping

- **Where:** `crates/daw-ui/src/project_files.rs:786-810` calls `finish_recording` directly; `recording.rs:609-651` commits without `record_snapshot`/`update_dirty_state`; every other caller wraps it (`main.rs:1512-1516, 2171-2181, 2858-2863`). Close guard (`project_files.rs:527-545`) omits `pending_action`.
- **Confidence:** Verified by code read.
- **Reachable path:** Record a take → File ▸ New/Close → guard Save → Save As picker opens → cancel (or save fails). The take is in the project but `is_dirty` remains false and no undo entry exists; the next Close/New does not prompt. MIDI is lost outright; audio becomes an orphan WAV.
- **Impact:** A just-performed take is lost on the dialog intended to protect it.
- **Fix:** Capture `before`; on successful guard `finish_recording`, record a snapshot and update dirty state before saving; include `pending_action` in the close guard. Test a cancelled picker and a failed save, then a second close must prompt.

### P1-8 — Recording can target a Group track and silently lose the take

- **Where:** `crates/daw-ui/src/recording.rs:491-532` auto-arms the selected track with no `accepts_clips()` check; `:876-909` MIDI `add_clip` failure returns false with no status; `:1258-1266` audio add fails after the WAV is written; `model.rs:2887-2905` requires `accepts_clips`.
- **Confidence:** Verified (static; UI/Codex dives).
- **Reachable path:** No armed instrument, select a Group bus, click Record, play, stop. MIDI is captured then dropped without status; audio parks and can never bind to the group, even via Retry/Save Take As.
- **Impact:** Silent MIDI loss; stranded audio take.
- **Fix:** Use `accepts_clips()` for the armed search and fallback; reject Group/Return/frozen with a status; keep data recoverable if a target later becomes invalid. Add group-target start/finish tests.

### P1-9 — CLAP parameter edits are reverted by a later unrelated Undo

- **Where:** `crates/daw-ui/src/clap_ui.rs:1080-1131` and `device_chain.rs:129-151, 360-372` snapshot before the edit, record an undo entry, send `SetParam`, but never write the post-edit `state_blob` back; `main.rs:1087-1094` snapshots the live state then restores the stale target; `clap_sync.rs:274-338, 411-451` reloads the stale blob/defaults.
- **Confidence:** Verified (static; UI-devices dive).
- **Reachable path:** Edit a plug-in parameter, then make an unrelated fader/clip edit and press Ctrl+Z. The unrelated `frame_before` carries the pre-parameter-edit blob; undo restores it and sync reloads the plug-in. The parameter reverts although it was not the edit being undone.
- **Impact:** Silent loss of plug-in edits; sampler blobs can revert to defaults.
- **Fix:** After the parameter gesture drains, refresh that slot’s project state without touching history; keep the pre-edit snapshot for its own undo. Test parameter edit → unrelated edit → undo.

### P1-10 — Section edits can leave live tempo/frozen state stale

- **Where:** `crates/daw-ui/src/timeline.rs:4758-4772` sets only `sequence_dirty`/`audio_clips_dirty`/`discrete_edited`; section ops move tempo points and clear frozen (`model.rs:4143-4181, 4312-4320, 4352-4359, 4497-4509, 4548-4549`). `main.rs:2358-2362` sends the tempo map only on `tempo_changed`; track upserts are not re-sent.
- **Confidence:** Verified (static; Linux/Codex dive).
- **Reachable path:** Insert/Delete/Duplicate Time over a tempo point or a frozen track. The project model updates, sequence/audio schedules refresh, but the engine keeps the old BPM and frozen/instrument state until another full project sync. Deleting a section that contains the last tempo change can leave the preceding BPM in effect incorrectly.
- **Impact:** Live playback uses wrong BPM/freeze/insert state after a section edit; exported/relaunched project may differ.
- **Fix:** Set `tempo_changed` when tempo points move and send coherent tempo/frozen/track/schedule updates together. Test live render vs freshly constructed engine after each section op, including a frozen track crossed by the edit.

### P1-11 — MIDI loop export and looped time transforms disagree with playback

- **Where:** `crates/daw-core/src/midi.rs:274-307` exports only stored pattern notes; `model.rs:4569-4615` playback tiles cycles. `scale_notes_time` extends the arranged length (`:3485-3488`) but for looped clips playback rejects notes beyond the original cycle and clips releases at `cycle_end` (`:4570-4577, 4596-4615`).
- **Confidence:** Verified by probe + code read. Probe: four-cycle MIDI clip exported one note instead of four. A 600-tick note in a 960-tick cycle can become 1,200 ticks in the editor but sounds at most 960.
- **Reachable path:** Export MIDI from a looped clip; or Half Speed a note in a looped clip, then play/export.
- **Impact:** Exported MIDI loses repetitions; transformed notes are silently clipped to the old cycle.
- **Fix:** Share bounded loop traversal between playback and SMF export; define whether time scaling changes the pattern cycle or materialises the clip, and assert compiled note lengths/durations after both.

### P1-12 — Sidechain/EnvFollower timing is still wrong across chunks, PDC and restarts

- **Where:** `crates/daw-engine/src/graph.rs:1323-1344` group sources are previous-chunk; `:1546-1592` taps read the source’s compensated output while the consumer runs pre-compensation; `:1760-1775` `align_delay = group_latency + return_latency` but `return_alignment` is sized for one `MAX_CHAIN_LATENCY` (`:195`; `fx.rs:31-36`), so long chains clamp; `:1788-1792, 2054-2059` `last_chunk_peak` is updated per sub-chunk but block peaks reset only per callback, so the EnvFollower sees a callback-wide running max; `export.rs:723-763` does not re-send `SetSidechain` after an offline restart (which clears it in `clap_host.rs:2247-2272`).
- **Confidence:** Verified by static/RT dives; no alignment test.
- **Reachable path:** Group-sourced ducking is one chunk late (10.7 ms at 512 frames; 170.7 ms at 8192); any unrelated latent plug-in raises `instr_latency`, making zero-latency consumers duck late; a 30k group + 30k return chain needs 60k alignment but is clamped at 32,768; multi-chunk callbacks keep an EnvFollower release high after a single impulse; a restart-requesting export compressor loses sidechain routing.
- **Impact:** Audible/wrong ducking and envelope decay; long-chain stems misalign; exported dynamics differ.
- **Fix:** Snapshot group taps before pass 0 or render dependency groups first; tap pre-compensation or compensate the consumer; size return alignment for `2*MAX_CHAIN_LATENCY` (and include the sum in the cap); track per-chunk and callback peaks separately; re-send sidechain after offline reactivation. Add impulse and restart tests.

### P1-13 — Hardware CC123/CC120/panic leaves built-in CLAP sustain latched

- **Where:** `crates/daw-engine/src/midi_in.rs:56-83` maps 0xFF/CC120/CC123 to `LiveMidiEvent::AllNotesOff`; `graph.rs:2344-2358` clears only the engine synth’s damper and sends note-offs for physically held pitches; `framework.rs:806-918` latches those note-offs while its `damper` is still down. `queue_all_notes_off` (which sends CC64-up/CC123) is only reached by `Command::AllNotesOff`.
- **Confidence:** Verified (static; RT/plugin dives).
- **Reachable path:** Sustain down, play/release notes, then press hardware CC123/CC120/panic instead of pedal-up. The released key is no longer in `midi_held_track`; the CLAP instrument latches the off and never gets CC64-up/CC123, so notes ring forever.
- **Impact:** Emergency panic does not silence built-in instruments.
- **Fix:** On hardware AllNotesOff, broadcast CC64=0/NoteChoke or call `queue_all_notes_off` after the live offs. Test MIDI → graph → FmKeys with pedal-down + key-up + CC123.

### P1-14 — Live third-party CLAP hosting remains in-process (known deferred)

- **Where:** `crates/daw-engine/src/clap_host.rs:820-887` load/instantiate/state, `:1332` activate, `:1821-1832` process, `:1035-1042` GUI; `clap_sync.rs:249-276, 395` state/mount on UI thread. No `catch_unwind`/subprocess probe on the live path.
- **Confidence:** Verified code read; unchanged from prior audit, not a Fixup 5 regression.
- **Reachable path:** Open/insert any third-party plug-in. A bundle that passes the scan but crashes/hangs/panics in instantiate/activate/state/process/GUI kills or wedges the DAW and loses unsaved work.
- **Impact:** One bad plug-in can take down the whole DAW; scan/export are isolated, live hosting is not.
- **Fix:** Long-term out-of-process live hosting; interim subprocess probe with timeout/blacklist before the first in-process mount. Verify with a deliberately crashing/hanging bundle.

## P2 findings

Unless marked **Likely**, the P2 findings below were verified by source read; the two P0/P1 probe results come from the independent Linux harnesses.

### P2-1 — Master Mono and master soft clipping leak into stems and freeze/bounce renders

`export_tracks_to_wav` resets master volume/delay/reverb/effects but not `master_mono` (`export.rs:396-399`; `graph.rs:2164-2173`). With Master Mono enabled, every stem and freeze/bounce is mono-summed; PCM stems also inherit the master soft clipper (only Float32 stems disable it). Fix: reset/disable master stages for track renders and add stereo/hot-Float32 tests.

### P2-2 — Stem normalization is applied independently per stem

`plugin_worker.rs:319-359` reuses the same `ExportConfig` for every stem; peak/LUFS normalization now boosts each quiet stem to the target (`export.rs:823-834`), so the stem set no longer sums to the mix. Fix: disable/aggregate normalization for stem sets (normalize the summed mix and apply one gain) or document the behavior; test stem sum vs master.

### P2-3 — CLAP structural edits still record stale state; master removal is not deferred

`main.rs:1612-1616` captures `frame_before` before any snapshot; deferred track FX (`:2774-2792`), `duplicate_track` (`:841-852`), master removal (`mixer.rs:1656-1659`), AddEffect (`device_chain.rs:1289-1307`), instrument/effect replacement (`track_inspector.rs:467-477`, `clap_ui.rs:441-502`) either snapshot too late or not at all. Undo can restore stale blobs/defaults. Fix: each structural mutation captures `before` after the CLAP snapshot, records its own undo step, and defers master removal through `MixerOutput`; add live-state undo tests.

### P2-4 — Touch/Latch and shared parameter-gesture bookkeeping still produces wrong undo/lane state

`auto_write.rs:56-70` captures `session.before` after the fader was mutated; `:142-159` uses that for an empty-lane ramp target; `:205-211` records then cancels the slider gesture. `mixer.rs:742-760` / `main.rs:2730-2744` mutate before `note_auto_write`. `device_chain.rs:46,127-151,348-349` and `clap_ui.rs:654,1080-1132` share one `param_gesture` flag, so one surface clears the other; first-frame Touch sees `auto_session == None`, switches the lane Off and records an extra undo step. Latch writes are not included in dirty/close/recovery guards. Fix: scope the session to the exact track/parameter, capture pre-widget state, make the gesture flag frame-owned, and include Latch in guards. Add real-frame-order and both-editors-open tests.

### P2-5 — Batch automation moves drain source points before the destination accepts them

`carry_automation_batch` (`model.rs:2447-2458`) calls `take_automation_in_span` for every move, then `insert_automation_points` (`:2598-2666`) rejects cross-track Param points when the destination slot has a different/no plugin or when `MAX_PARAM_LANES` is full. The source points are already gone. Fix: validate destination identity/capacity before draining, or stage/rollback. Test a move to an incompatible plug-in and a full destination.

### P2-6 — Loop recording undercounts wraps, can make the active take empty, and ignores latency in take offsets

`recording.rs:361-384` increments wrap count at most once per event and only on a large raw drop; `:679-771` includes a new empty pass after a wrap and sets it active while `clip.notes` mirror the previous pass; `:1090-1123` computes take offsets from unadjusted pass frames before `apply_record_offset` trims/pads. Fix: count wraps from the playhead every poll, choose the last non-empty pass, apply the offset delta to pass frames; add stop-after-wrap, sparse-multi-wrap and ±offset tests.

### P2-7 — Audio comp/take state and section ops lose or stale alternate-take data

Section split/delete clears `takes`/`trimmed_notes` (`model.rs:4031-4032,4054-4055,4222-4233,4282-4300`); `comp_audio_take_range` slices from `original.takes` (`:3260-3320`) while the visible clip may have been slipped/relinked; take switches keep stale warp markers (P1-3). Fix: slice takes/trimmed heads through section helpers, sync the active take from the clip before slicing, clear/remap markers on file change; add take-survival/comp tests.

### P2-8 — Open parameter automation lanes use vector positions that shift on chain edits

`AutoParam::Plugin(i)` indexes `param_automation` (`timeline.rs:61-63,465-471,5499-5516`); only the lane-menu removal remaps it. Instrument replacement (`track_inspector.rs:467-477`, `command_palette.rs:335-343`), effect replace (`clap_ui.rs:441-502`) and remove/move outside that menu can leave a valid index pointing at a different parameter. Fix: key lanes by stable `(slot,param_id)` or centralize insertion/removal with an index remap applied to every open-lane store; add remove-earlier-lane tests.

### P2-9 — Mixer insert rack remains interactive on frozen tracks

`mixer.rs:476-582` draws bypass/remove/drag controls before `frozen` is computed (`:587`); bypass mutates `track.clap_effects[idx].bypassed` directly (`:504-507`), remove/drop are rejected later with no status. This contradicts the Fixup 5 claim. Fix: compute `frozen` before the rack and wrap/hide it; add a frozen-rack frame test.

### P2-10 — Escape with a context menu open can cancel/discard a live take

`keyboard_input.rs:94-107` does not include timeline/mixer context menus in `dialog_owns_escape`; `:163-165` then calls `finish_recording(false)`. Fix: track any open context menu into Escape ownership; test menu open + recording + Escape → menu closes, session survives; second Escape cancels.

### P2-11 — Sampler accepts oversized loads but silently falls back; one-shot ignores Stop/Undo and can strand loops; slices above 61 share a key

`sampler.rs:49,301-313` rejects `frames > 4_000_000` without error; packers accept any length (`:55-66`), UI reports success and draws peaks. One-shot is a global flag (`:386-401,419-479`): note-offs are ignored for all voices while set, so transport Stop/Pause/seek/Undo cannot release a one-shot; toggling One-Shot on a held loop can swallow its key-up. Slice-to-Sampler packs 92 slices but generates `(36 + idx.min(60))`, so slices 61–91 all trigger key 96 (`audio_clip_editor.rs:879-885,941-953`). Fix: enforce/limit the cap with a visible error, latch one-shot per voice, give Stop/Undo a force-choke path, and use `36 + idx` for all 92 slices; test the 4M boundary, mid-note toggle/stop, and a 92-transient mapping.

### P2-12 — Hardware CC64-down reaches only the armed track

`graph.rs:2313-2336` sends CC64-down to `armed_id` only, while CC64-up broadcasts. Hold a note on A, arm B, press sustain, release the key: the off goes to A, whose plugin never saw pedal-down, so it releases. Fix: broadcast CC64-down like CC64-up or route it to every track owning a held live pitch; test arm-switch.

### P2-13 — Undo after “Load Sample” can keep the sample when the pre-load blob has no `ODX1`

**Confidence:** Likely (code path; needs preset → sample → undo run). `framework.rs:553-575` leaves extra untouched for blobs without an `ODX1` marker; factory sampler presets emit no marker (`daw-plugins/src/lib.rs:59-85`). Preset → load sample → Undo restores the param-only blob but the loaded sample remains in `shared.extra`. Fix: stamp an explicit empty `ODX1` when applying a sampler factory preset, or normalize no-sample snapshots; test preset → sample → Undo.

### P2-14 — Instrument replacement leaves slot-0 modulator targets pointing at the new plug-in

`track_inspector.rs:467-477` and `command_palette.rs:335-343` drop slot-0 param lanes but do not call `remap_modulator_slots`; a surviving target now drives whatever parameter shares that ID. Fix: clear/remap slot-0 targets when the instrument ID/bundle changes; test counter with a slot-0 target.

### P2-15 — Frozen take-lane swipe still comps clips

**Confidence:** Likely. `timeline.rs:2650-2688` take-lane interaction is not guarded by `frozen` (labels/layout are); comp functions have no frozen check. Swiping a frozen track splits/comp changes the model while the frozen render stays unchanged. Fix: skip take-lane interaction when frozen; test freeze-after-expand.

### P2-16 — Stem cancellation/preflight can leave partial output and misleading status

The worker commits each stem separately (`plugin_worker.rs:270-341`); cancellation kills it between stems, and the dialog says nothing was written (`project_files.rs:1505-1507`). Preflight only checks path existence, so a later protected destination can fail after earlier stems commit. Fix: preflight all destinations and stage/report the set atomically; test cancel after stem one and a later protected path.

### P2-17 — Preview decode errors can clear a newer request

`media.rs:230-247` clears `preview_pending` unconditionally on any Preview error; `sample_browser.rs:195-210` may have already selected a newer path. A stale failure for A wipes B, whose successful decode then never auditions. Fix: match completion by request path/ID; test A-fails-after-B-requested.

### P2-18 — SMF import drops meter and later channels share one track/controller stream

`midi.rs:92-161` has no time-signature import; `:224-240` writes only power-of-two denominators; format-0 channels are paired during parse but later share one track/controller stream (`model.rs:2859-2885`). A 3/4 round trip into an empty project and independent bend/sustain on two channels fail. Fix: parse/preserve meter and isolate channels or document the merge; add 3/4 and multi-channel tests.

### P2-19 — Devices tab re-hashes the full sampler blob on every repaint

**Confidence:** Verified complexity; frame time Unknown. `device_chain.rs:1150,1175-1188` hashes embedded state bytes each draw; a 60 s stereo float sample is ~23 MB (~1.38 GB/s at 60 Hz before hash overhead). Fix: key by a state generation/blob identity, not contents; measure frame time.

### P2-20 — CI never compiles declared backends/macOS and the required regression matrix is incomplete

`.github/workflows/ci.yml:17,30-32` runs default features only on Ubuntu/Windows; `crates/daw-engine/Cargo.toml:7-13`/`daw-ui/Cargo.toml:19-26` declare `asio/jack/pipewire/realtime*`. Missing tests include real-frame-order auto-write, guard-Save cancelled picker/audio, frozen mixer/master undo, group-fed/frozen return stems, CC64/CC123 through the processor, chord/arp voice counts, looped TempoClip, >61 slices, and live section tempo/freeze sync. Fix: add feature/macOS checks and the missing regressions.

## P3 grouped backlog

- **Core/data:** max-ID allocator can saturate on `u64::MAX` and repeat it (`model.rs:1725,4710-4717`); extreme delete/scale tick arithmetic can panic/wrap (`:4272,4302,4318,3488`); warp-marker split bounds are inclusive at the piece start, contradicting `[start,end)` (`:4058-4074`); a real comp is labelled “Edit Notes/Controllers” before “Comp Take” (`history.rs:243-248`); section ops drop frozen renders on insert-inside/straddle (`:4143-4152,4312-4321`); project-file rename is not parent-directory fsynced (`file_io.rs:29-36`).
- **UI editors/timeline:** mixed MIDI/audio swipe skips audio once any MIDI comps (`timeline.rs:2838-2868`); fade handles are below the hit-test gate on short canvases (`audio_clip_editor.rs:484-493,642-649`); scale-lock can move FoldUsed/DrumKit notes to hidden pitches (`piano_roll.rs:2690-2697`); stepped sliders discard Shift fine-step (`theme.rs:2179-2185`); a same-frame drum-step click can miss undo/dirty (`piano_roll.rs:587-602,1280-1288,2328-2361`); later-cycle warp markers are accepted but ignored (`audio_clip_editor.rs:770-804`); ghost painting includes frozen/looped ghosts the double-click path ignores (`piano_roll.rs:3761-3802`); `ExpandTakes` reassigns MIDI IDs before `set_midi_clip_take` overwrites them (`timeline.rs:4690-4693`); looped MIDI unrolling clamps at clip end, not cycle end (`clip_edit.rs:306-342`); the loop waveform uses the full-clip span when `duration_secs` is `None`/short cycle (`timeline.rs:4955-4977`); `clip_process` is not cleared on undo/redo/history jump (`main.rs:1084-1105`).
- **Plugins:** CC121 unhandled and `Match::All` NoteOff under a held pedal latches every key (`framework.rs:862-921`); pedal state is lost across processor restarts (`:582-615`); meter param advertises 0..1 while Drum masks reach 4095 (`:443-454`; `drums.rs:347-363`); dropped ODSL slices shift later key mappings (`sampler.rs:331-347`); Hermite interpolation bleeds two frames past a slice end (`:244-261`); oversized/truncated extra silently keeps the old sample (`framework.rs:556-574`); pre-activation state load can leave a spurious restart (`clap_host.rs:884-897`); non-finite ParamMod can poison kernels (`framework.rs:879-888`); rates below ~20.4 Hz can panic in `dsp.rs:81-84`; external-host `flush` writes kernel state from a possibly non-audio thread (`framework.rs:927-933`); standalone `OverDAW.clap` installation can duplicate built-in IDs in the browser (`plugin_worker.rs:489-531`).
- **RT/engine edges:** `FxOut` is 20 notes, so bulk chord release can drop offs (`note_fx.rs:35-67,455-486`); note-FX clocks run for frozen/return/group channels (`graph.rs:642-674`); any structural sync resends `SetTrackNoteFx`, releasing held arp notes (`graph.rs:570-599`; `note_fx.rs:141-151`; `main.rs:1022-1033`); loop-end CC fires then is overridden by the wrap chase (`sequencer.rs:554-585,680-721`); automation is marked sent before the CLAP buffer accepts it (`graph.rs:969-984`; `clap_host.rs:1444-1471`); modulation/arp rate follows 8192-frame chunks when no automation lane exists (`graph.rs:2084-2089,621-631`); `start_failed` latches a silent node with full latency (`clap_host.rs:1689-1693,1813-1824,1418-1424`); `remove_track` queues CLAP offs just before stopping the node (`graph.rs:1033-1038,2486-2490`); master panic paths skip `master_slot` (`clap_host.rs:2392-2413,2476-2485`); master inserts never receive sidechain live/export (`graph.rs:2138-2144`; `export.rs:544-560`).
- **Devices/mixer:** `eq_drag` is keyed only by `(track_id,handle_index)` and not cleared on unmount (`device_chain.rs:27,1015-1047`); modulator picker changes `param_id` but not `slot` (`:525-560`); a removed sole target leaves a modulator with no add affordance (`:561-563`); open CLAP editor follows a slot index across chain edits (`:1309-1311`); `MoveEffect` remaps on a refused end move (`:1255-1282`); sample-browser arrow previews enqueue a full decode per key repeat (`sample_browser.rs:342-368`).
- **Media/export misc:** Float32 master mix is soft-clipped/clamped while only Float32 stems preserve headroom (`export.rs:284,407,870-879`); freeze/unfreeze orphans rendered WAVs (`track_render.rs:205-227`); watchdog can fire during setup/normalized write without a heartbeat (`plugin_worker.rs:39,129-154`); `metrics.ps1` is Windows-only (`scripts/metrics.ps1:36-37,53,86,98`); `clack-extensions` is not workspace-pinned (`daw-plugins/Cargo.toml:10`); UI calls `daw_plugins` DSP/IDs directly (`device_chain.rs:1079,1357`; `audio_clip_editor.rs:915`; `clap_ui.rs:1293-1297`); packaging/install scripts can delete a working install before a failed copy (`scripts/install-free-clap-plugins.ps1:74-100`; `build-overdaw-clap.*:8-14`).

## Fixup 5 plan verdicts

| # | Verdict | Summary |
| --- | --- | --- |
| 1 | **Partial** | Loop set_length/retime/markers/frozen guards exist, but duration semantics truncate on move/tempo and section/split/comp/trim lose repeats. |
| 2 | **Partial** | Curve preservation, batch carry, plugin guard and slot remap are correct; EnvFollower cleanup uses `None`, which the engine interprets as self-follow. |
| 3 | **Partial** | Active-take no-op/sync/IDs and SMF mute are correct; looped comp loses repeats, audio comp can leave stale take data, “Comp Take” is shadowed. |
| 4 | **Implemented with edge** | CC64/sync/meter are present; `Match::All` under a held pedal latches every key and hardware panic cannot clear the processor damper. |
| 5 | **Implemented with edges** | One-shot/slice/ODX1 work; >4M-frame silent fallback and global one-shot stop/undo remain. |
| 6 | **Partial** | Normalization and `solo_audible` are correct; Return stems fail pre-fader/frozen/group/pan/automation, and stem normalization is per-stem. |
| 7 | **Implemented** | Slot reset, frozen utility, compensation resets, pre-fader fast path, send snap and AllNotesOff damper separation are present. |
| 8 | **Partial** | EnvFollower smoothing/CLAP cleanup exist; sidechain timing, callback-wide peak, group-to-group and offline restart remain. |
| 9 | **Implemented with bugs** | Source plumbing/release APIs/scale table exist; chord identity, arp catch-up, held duplication and `SetTrackNoteFx` dispatch are wrong. |
| 10 | **Implemented** | Transient silence/DC guard and one-cycle TempoClip window exist; short-cycle source-window and probe coverage remain. |
| 11 | **Partial** | Guard/undo/transient clears/import/preview exist; guard-Save dirty hole, Touch frame order and Latch guard remain. |
| 12 | **Partial** | Dialog/palette/CLAP/audio settings/tempo fixes exist; instrument/effect replacement doesn’t remap modulators, zero-stem export is unreachable, reset surfaces share one gesture flag. |
| 13 | **Partial / false on Mixer** | Devices cache/eq/frozen/snapshot work; **Mixer frozen rack is not wrapped** and **master removal is not deferred**; AddEffect lacks a snapshot. |
| 14 | **Partial** | Waveform/ExpandTakes/swipe/drop/lane/warp/fade/slice logic exists; looped split/trim loses repeats, warp endpoints are linear, >61 slice keys break. |
| 15 | **Implemented with edges** | Speed ratios, arrow clamp, ramp, ghost, drum step, scale lock, clipboard batch, slider step and overview height exist; Shift fine-step/same-frame drum undo remain. |

## Prior audit re-verification

- Recording guard entry, active Save/Discard, parked-take refusal, undo/redo guards and Devices lane-Off are implemented and covered. Residual: guard-Save dirty/history (P1-7), Group target (P1-8), Save Take As overwrite (P0-1).
- Trim/Width themed sliders and `replace_project` focus reset are done.
- In-process live CLAP remains open (P1-14); RAM streaming takes, global decoded-cache bound, PluginTail, strict truncated-media rejection, control-chase indexing and retrospective MIDI timing remain open.
- Fixup 5’s loop, Note-FX, return-stem, section-sync, sidechain, mixer and test-matrix claims are only partially met as detailed above.
- Older `AUDIT_FINDINGS.md`/`DEEP_ANALYSIS.md` items marked Done in prior passes are not repeated here; this file is the current working list.

## Recommended sequence

1. **P0 media/load safety:** destination-check Save Take As; bound loop preparation with a user-visible rejection.
2. **Loop/warp semantics (one coordinated change):** define `duration_secs`; fix move/paste/tempo/follow, section/split/comp/trim/join, warp endpoints; add the loop matrix and probe comparisons.
3. **Recording/guard safety:** Group `accepts_clips`, guard-Save snapshot/dirty, close/pending-action guard, Save Take As/escape recovery.
4. **Note-FX identity:** distinct chord IDs, per-step arp offs, source/ID dispatch, held dedupe, id-aware release; tests at 2048/8192 frames.
5. **CLAP/undo state:** post-parameter state refresh, structural-edit before-images, master removal deferral, mixer frozen rack.
6. **Live engine sync/export:** section tempo/frozen delivery, Return send graph, per-stem normalization, Master Mono, sidechain/Env timing, SMF loops.
7. **P2 edges:** loop recording, take data, automation indices, sampler caps/one-shot, CC64 routing, Load Sample undo, frozen lane/groups, preview/stem cancellation.
8. **P3/CI:** grouped polish, feature/macOS/overdaw-clap CI, metrics script portability, packaging staging.
9. **Separate epics:** out-of-process CLAP hosting, streaming takes, decoded-cache budget, PluginTail.

## Not checked

Manual DAW/listening, device hot-plug/fallback, 125–150% DPI, native CLAP GUI focus, Windows/macOS-and-feature builds (`asio`, `jack`, `pipewire`, `realtime*`), fuzzing of project JSON/SMF/audio decode, and real callback-deadline profiling were not performed. Static-only findings are marked; probe results are from independent audit harnesses, not this Windows session.
