# OverDAW Deep Analysis — 2026-12-08 (post-Fixup 5)

- **Mode / scope:** `full` — all five crates, scripts and CI, checklists 1–9, plus a line-level verification of the Fixup 5 plan against `f8258ab`. Read-only; no source files were changed. This dated report was created because the existing `DEEP_ANALYSIS.md` already covers the prior `3731e26` pass.
- **Tree:** audited source: `f8258ab` “Fixup 5: consolidated 4-pass audit fixup (items 1-15, batches 1-5)”. `git status` was clean at audit start; the repository main also gained two **audit-only** commits (`6d110c2`, `d3d8df1`) while this report was being written — they add `DEEP_ANALYSIS-2026-12-08.md` and `DEEP_ANALYSIS-2026-12-08-codex.md` and do not touch `crates/`, `Cargo.*`, `.github/` or `scripts/`. An untracked `daw-deep-analysis-portable.md` (a bundled copy of this skill) appeared from a concurrent session and was left untouched. Line numbers below are for the audited source `f8258ab`.
- **Commands run (orchestrator, 2026-12-08 21:27–21:44):**
  - `cargo fmt --all -- --check` → exit 0
  - `cargo clippy --workspace --all-targets -- -D warnings` → exit 0
  - `cargo test --workspace` → exit 0: **378 passed, 1 ignored** (daw-core 87, daw-engine 134 + 1 ignored, daw-plugins 26, daw-ui 131). The ignored test is the live-device test `audio_input.rs:635`.
- **Dives:** eight read-only subagents (daw-core, engine/RT, engine/offline, plugins, UI shell, UI editors, UI devices/mixer, and an independent Fixup-5 diff verifier). Every newly identified P1 below was personally re-read at HEAD; P1‑9 is a re-verified carried item. Lower-severity items marked **Likely** were not executed.
- **Metrics:** `scripts/metrics.ps1` output appended at the end (≈67.2k LOC; counts are leads, not findings).

## Report status

- `AUDIT_FINDINGS.md` — **historical**. It was last updated before `f8258ab` and its header targets `7e6cc0e`/the Fixup 1–3 pass (328 tests). Some “Still open”/“Resolved” entries are superseded by Fixup 4–5; use it as history, not as a current work list.
- `DEEP_ANALYSIS.md` — **historical snapshot of `3731e26`** (Fixup 4), written before `f8258ab` (349 tests). Its “fix outcome” work is now committed in Fixup 5 and several of its P1s are fixed. Do not use its open list as current.
- `daw-deep-analysis-portable.md` — **not an audit**. It is a portable copy of the deep-analysis skill (`SKILL.md` + references) produced by a concurrent session; it contains no project findings.
- `DEEP_ANALYSIS-2026-12-08-f8258ab.md` — **current for source tree `f8258ab`**. No source changes were made after this audit (`git diff f8258ab -- crates Cargo.toml Cargo.lock .github scripts` is empty; the two newer main commits add only audit reports). New P1s were personally re-read; static-only findings are labelled. The carried-over section is explicitly inherited from the older audits, not re-scored as new.

## Executive summary

Build health is green: fmt, clippy and the full workspace suite pass with 378 tests, and most of the 15-item Fixup 5 plan is present with real regression tests. The real-time callback remains allocation/lock/log/panic-free on the traced paths in the changed code; **no P0 crash or RT violation was found**.

The remaining risk is concentrated in ordinary editing and undo paths that the fixup did not fully cover:

1. **Looped audio/MIDI clips still corrupt on normal edits.** An extended looped audio clip shrinks back to one source window when dragged or when tempo changes; split/insert/delete/duplicate/comp/trim either un-loop a multi-cycle half, advance the source offset past the file, or use unwarped source positions. Looped MIDI section edits and comps can lose all repetitions.
2. **Two recording paths can still lose a take.** Recording onto a selected Group track captures MIDI and then fails `add_clip` with no status; and the project guard’s “Save” commits a take without dirty/history bookkeeping, so cancelling Save As (or a failed save) lets a later close replace it without a prompt.
3. **CLAP parameter edits can be silently undone by a later unrelated Undo.** The project keeps the pre-edit `state_blob` until some much later snapshot; undoing a fader/clip edit restores the stale blob and reloads the plug-in state.

The single most important next fix is the looped-clip edit cluster, followed by the group/guard take-loss fixes and the arpeggiator note-off bug (P1‑6).

## Findings

Ordered P0 → P3. Severity: **P0** data loss/crash/RT violation · **P1** wrong audio/timing/recording behaviour or lost edits · **P2** confusing UX, perf cliff, untested risky area · **P3** polish/tech-debt.

### P1‑1 — Extended looped audio clips are truncated by a move, tempo change, or Follow Tempo toggle

- **Where:** `crates/daw-core/src/model.rs:590-594` (`set_follow_tempo` calls `retime(tempo, tempo, …)`), `:598-614` (`set_length_ticks` preserves `duration_secs` as the loop window), `:639-683` (`retime` treats that window as the whole clip duration), `:3018-3027` (`move_audio_clip` calls `retime` even when the tempo is unchanged); media import sets `duration_secs` at `crates/daw-ui/src/media.rs:274-320`; `retime_audio_for_tempo` at `model.rs:1502-1515`.
- **Confidence:** Verified — core agent and orchestrator independently read the chain and computed the tick example.
- **Reachable path:** Import a 1-bar audio clip (120 BPM/960 PPQ, source window 2 s) → enable Loop (cycle = 1 bar) → drag the right edge to extend it to 4 bars (the loop-preserving branch keeps `duration_secs = 2.0`) → drag the clip on its own track. `TimelineDrag::Moving` → `SelectedClip::move_to` → `Project::move_audio_clip` → `retime(before == after)`. The same happens on any project tempo change, or by toggling Follow Tempo off after the clip was extended.
- **Numeric proof:** Old start 0, old length 15 360 ticks (4 cycles), duration 2 s. Move to tick 240: `retime` computes `new_end = seconds_to_tick(0.125 s + 2 s) = 4 080 ticks`, so `length_ticks = 3 840` — the clip collapses to its 1-bar window. Tempo 120→60 BPM is worse: new length becomes 1 920 ticks (2 s), the cycle is scaled to 480 ticks (0.5 s), and each cycle now plays only the first 0.5 s of the 2 s source before the next repetition — four cycles of audio become 2 s of truncated fragments.
- **Impact:** A routine drag or tempo edit silently destroys the arrangement length, loop count and every automation-follow span. Undo restores it, but playback/export is wrong until then.
- **Fix direction:** A pure move (`before == after`) must only shift `start_tick` and warp markers. For looped clips, `retime` must keep the loop count and derive the new total length from `repetitions × new_cycle_ticks` (new cycle from the fixed source-window seconds for non-follow audio), not from a single window. Add tests for (a) moving an extended loop, (b) a 120→60 tempo change with `duration_secs == one cycle`, and (c) Follow Tempo off. The existing `looped_audio_clip_length...` test uses `duration_secs` equal to the whole clip length, so it cannot catch this; its “3 cycles” comment also disagrees with its numbers.

### P1‑2 — Loop materialisation across split, section edits, comp, trim and join loses repetitions or goes silent

- **Where:** `crates/daw-core/src/model.rs:3994-4000` (`source_secs_between` ignores loop phase), `:4004-4036` (`split_midi_at` slices only the stored first-cycle notes and clears `looped`), `:4047-4075` (`split_audio_at` clears `looped` and adds the full multi-cycle offset), `:4108-4113, 4219-4238, 4399-4413` (section/duplicate callers), `:4276-4302` (`delete_time`), `:3186-3196` (looped comp path), `:3862-3865` (`join_clips` clears loop without tiling); UI mirror: `crates/daw-ui/src/clip_edit.rs:182-203` (split unloops both halves) and `:246-269` (`trim_start` adds full elapsed time without modulo).
- **Confidence:** Verified — core, UI-editor and diff agents agree; orchestrator read the paths and engine offset skip (`graph.rs:2823-2853`).
- **Reachable path (audio silence):** The same 1-bar source looped over 4 bars. Insert Time at bar 2 (`insert_time(7680, …)`) or Delete Time across bars 2–3: `split_audio_at` computes the right half’s offset as `source_secs_between(0, 7680) = 4 s` while the source window is 2 s. The right half is unlooped, starts past the end of the source, and renders silence. Swipe-comp and left-trim use the same full-delta arithmetic. With Follow Tempo, `source_secs_between` uses a fraction of the whole multi-cycle length, which is equally wrong.
- **Reachable path (lost repeats):** Split the same clip at bar 2.5: the right offset is modulo-correct (0.5 cycle) but the half is unlooped and 1.5 bars long; it plays the remaining half-bar of source and 1 bar of silence. The UI test `split_looped_audio_offsets_by_cycle_modulo_and_unloops` explicitly asserts `!looped`, locking in this loss rather than testing audio preservation.
- **Reachable path (MIDI):** A 4-cycle looped MIDI clip edited at cycle 3 via insert/delete/duplicate/comp: `split_midi_at` keeps only `clip.notes` (the stored pattern) and clears `looped`; both halves are silent outside cycle 1. `join_clips` also clears loop without tiling notes, so joining a looped clip with another drops all repetitions past the first cycle.
- **Impact:** Arrangement section ops, swipe comping, split, trim and join can silently mute or truncate looped performances; waveform and engine agree only because both skip out-of-range samples.
- **Fix direction:** Materialise loop iterations (notes + control events + audio schedule entries) before slicing, or keep `looped = true` on audio halves with the correct per-half cycle/phase. Reuse the UI unroll helpers in the core section/comp/join paths. Add render/schedule tests at cuts beyond the first cycle for MIDI and audio. A looped audio half longer than the source window must repeat; un-looping without a materialised buffer cannot preserve it.

### P1‑3 — Warped audio split/copy offsets and take switches ignore the warp/source mapping

- **Where:** `crates/daw-core/src/model.rs:3994-4000` (`source_secs_between` ignores `warp_markers`), used by `split_audio_at` `:4047-4068`, delete `:4292-4297`, duplicate `:4435-4436`, comp `:3257-3269`; `set_audio_clip_take` `:3110-3125` and the comp middle-piece assignment `:3315-3320` change `file_path`/`offset_secs` but leave the old `warp_markers`.
- **Confidence:** Verified — core agent read the full chain; orchestrator confirmed the helper and take assignment.
- **Reachable path:** Warp a clip in the audio editor (e.g. marker at tick 960 maps to source 1.5 s), then split/insert/delete/duplicate it at 960 or comp another take. The right half/copy advances by wall-clock or linear tempo seconds, not the marker-interpolated source position; it starts early/late. Separately, comping or switching to a take with a different `file_path` keeps the previous clip’s warp markers, so the engine applies stale source pins to a different file (`tempo_clip.rs:84-133`).
- **Impact:** Warped audio halves and alternate takes play wrong source regions; markers shown in the editor no longer describe playback.
- **Fix direction:** Add a warp-aware `source_secs_at_tick`/`source_secs_between` using the same piecewise-linear marker interpolation as `TempoClipRender`, use it for all split/copy/trim offsets, and clear or remap markers whenever the take file changes. Add tests with a marker before/after the cut, a tempo change, and take files with different lengths.

### P1‑4 — Recording onto a Group track silently discards the take

- **Where:** `crates/daw-ui/src/recording.rs:491-532` (armed-track search only rejects frozen; the active-track fallback sets `armed = true` on any selected track), `:876-909` (MIDI `add_clip` failure returns `false` with no status), `:695-700` (loop path), `:1258-1266` (audio `add_audio_clip` failure parks the take); `crates/daw-core/src/model.rs:2887-2905` (`add_clip` requires `accepts_clips`).
- **Confidence:** Verified (static) — UI-shell agent traced it; orchestrator confirmed the target selection and `accepts_clips` gate.
- **Reachable path:** Disarm the instrument track (or have no armed instrument), select a Group bus, click Record, play MIDI, stop. A recording session is created, notes are captured, and `add_clip` returns `None`; the take is dropped with no status. Audio behaves slightly better: the WAV is written, `add_audio_clip` fails, the take is parked, and even Retry/Save Take As can never land on a group.
- **Impact:** Silent loss of a whole MIDI performance; a stranded audio take. “Record” on a group is a normal click in a group-heavy project.
- **Fix direction:** Use `Track::accepts_clips()` for both the armed search and the active-track fallback; reject Group/Return/frozen with a status before opening a session. Make `finish_recording`/`finish_audio_take` return a visible error when the target cannot accept clips. Add start/finish tests with a selected group and with no armed instrument.

### P1‑5 — Guard “Save” commits a take without dirty/history bookkeeping, so a cancelled Save As can drop it silently

- **Where:** `crates/daw-ui/src/project_files.rs:786-810` (guard Save calls `finish_recording(ui_time, true)` and then `save_project_or_pick`), `:416-424` (only a successful `finish_save` sets `is_dirty = false`/`saved_project`), `:435-440` (save failure leaves both untouched), `:527-545` (window-close guard omits `pending_action`); `crates/daw-ui/src/recording.rs:609-651` (`finish_recording` commits the clip but performs no `record_snapshot`/`update_dirty_state`). Every other caller wraps it — e.g. `main.rs:1512-1516`, `:2171-2181`, `:2858-2863`.
- **Confidence:** Verified — UI-shell agent and orchestrator read all callers and the close/save paths.
- **Reachable path:** New/untitled project → record a MIDI or audio take → File ▸ New (guard appears) → **Save** → the take is committed; `is_dirty` stays false and no history entry is recorded → Save As opens → **Cancel** (or saving fails) → the guard remains, but the close guard sees no dirty/session/unsaved take and does not cancel the window close. MIDI has no disk copy; an audio take leaves an orphan WAV and recovery is disabled because `is_dirty == false`.
- **Impact:** A performed take can be lost on the exact path intended to protect it, and Undo cannot recover the committed clip.
- **Fix direction:** Capture `before` before `finish_recording`; on success call `history.record_snapshot(&before)` and `update_dirty_state()` before saving. Include `pending_action.is_some()` in the window-close/guard condition. Proof: active MIDI session + pending New → Save → cancel Save As → assert `is_dirty`, one undo entry, and that a subsequent close request is cancelled.

### P1‑6 — Arpeggiator catch-up drops note-offs and leaves stuck voices

- **Where:** `crates/daw-engine/src/note_fx.rs:363-372` (bounded catch-up, up to 4 steps per chunk), `:488-583` (`arp_step`), especially `:569` (`self.arp_sounding_count = 0;` before replacing the entry) and `:494-502` (gate-off only when `arp_phase >= gate_off_phase`).
- **Confidence:** Verified — orchestrator read the state machine; core/diff agents independently flagged it.
- **Reachable path:** Enable an arpeggiator at a fast rate/tempo (1/32 at 240 BPM ≈ 31 ms per step) and render with an 8192-frame block (170 ms at 48 kHz; offline export uses this size). The catch-up loop calls `arp_step` up to four times at the same `arp_phase`; the first call sets `gate_off_phase` in the future, then line 569 overwrites the sounding entry without emitting the previous pitch’s note-off. Earlier steps remain held on the synth/CLAP instrument until panic, all-notes-off, or a later same-note release. The new “large buffers never drop steps” loop introduced this failure mode.
- **Impact:** Stuck notes and wrong polyphony after large-buffer renders/offline export. The existing `arp_voices_release_cleanly_on_all_notes_off` test uses 512-frame blocks and eighth notes, so it never exercises catch-up.
- **Fix direction:** Emit gate-offs for the current `arp_sounding` entries at the start of every `arp_step` (before replacing), or track each emitted step and gate it off at its own boundary; do not reset `arp_sounding_count` without offs. Add a test with 2–4 steps in one `tick` and assert every note-on has a matching note-off.

### P1‑7 — CLAP parameter edits are silently reverted by a later unrelated Undo

- **Where:** `crates/daw-ui/src/clap_ui.rs:1080-1131` and `crates/daw-ui/src/device_chain.rs:129-151, 360-372` (snapshot *before* the edit, record an undo entry, send `SetParam`, but never write the post-edit state back to the project); `crates/daw-ui/src/main.rs:1087-1094` (`perform_undo` refreshes the current state, then restores the target); `crates/daw-ui/src/clap_sync.rs:274-338, 411-451` (state-blob mismatch reloads the plug-in state).
- **Confidence:** Verified (static) — UI-devices agent traced the frame/undo order; orchestrator confirmed the missing post-gesture snapshot and the undo/sync path.
- **Reachable path:** Open a built-in plug-in’s Parameters window (or edit a Devices compact slider), change a parameter, then make an unrelated fader/clip edit and press Ctrl+Z. The unrelated frame’s `frame_before` still carries the pre-parameter-edit `state_blob`; `perform_undo` snapshots the live (edited) state into the redo stack, restores the stale target, and `sync_clap_plugins_to_engine` reloads the stale blob/defaults. The parameter reverts even though it was not the edit being undone; the next edit clears redo.
- **Impact:** Silent loss of plug-in edits in normal undo use; sampler blobs can be reverted/defaulted. Every later edit carries this stale-state hazard until a save/duplicate/freeze triggers a snapshot.
- **Fix direction:** After a parameter gesture completes (or on the next frame after the queued `SetParam` drains), refresh that slot’s `state_blob` from the live instance without touching history; keep the pre-edit snapshot for the gesture’s own undo. Regression test: change a parameter, clone the project as an unrelated edit’s `before`, undo that edit, assert the parameter state/blob is untouched.

### P1‑8 — Instrument mount/bypass duplicates Note-FX held notes, so an arp keeps playing released notes

- **Where:** `crates/daw-engine/src/graph.rs:2677-2683` (`refresh_instrument_notes` calls `sequencer.restore_track_notes` on every mount/unmount/bypass), trigger sites `:2595-2635` (`SetNode`/`SetBypassed`); `crates/daw-engine/src/note_fx.rs:231-238` (`note_on` appends a held entry with no dedupe), `:260-290` (`note_off` removes only one pitch/source match).
- **Confidence:** Verified — RT agent traced the mount path; orchestrator confirmed `refresh_instrument_notes` and the non-deduplicating `note_on`.
- **Reachable path:** Hold a sequencer chord on an arp-enabled track with a CLAP instrument, then toggle the instrument’s Active/Bypassed switch or mount/replace an instrument while the note is sounding. `restore_track_notes` re-sends `note_on` for each note straddling the playhead; each call appends a second identical `HeldNote`. The real sequencer note-off removes only the first entry; `held` remains non-empty, so the arp keeps stepping the released pitch until transport stop/seek or the 16-entry held array fills.
- **Impact:** Arp continues after the note ends (indefinitely with loop off); repeated toggles accumulate duplicates and eventually cause chord-off loss. This is the most reachable new stuck-note path after P1‑6.
- **Fix direction:** Deduplicate `note_on` by `(source, note_id, pitch)` (or `(source, pitch)` for live notes), or clear/release the track’s chain held state before `restore_track_notes`. Add an engine test that toggles bypass mid-note, lets the note end, and asserts zero active voices/tail silence.

### P1‑9 — Live third-party CLAP hosting remains in-process without failure isolation (known deferred)

- **Where:** `crates/daw-engine/src/clap_host.rs:820-887` (load/instantiate/state), `:1332` (activate), `:1821-1832` (`process`), `:1035-1042` (GUI); `crates/daw-engine/src/clap_sync.rs:249-276, 395` (state load/mount on the UI thread). No `catch_unwind` or subprocess probe exists on the live path.
- **Confidence:** Verified code read; unchanged from the prior audit, not a Fixup 5 regression.
- **Reachable path:** Open a project with a third-party plug-in, or insert one. Any bundle that passes the scan but crashes/hangs/panics in instantiate/activate/state/`process`/GUI takes the DAW with it; a C++ panic across the ABI aborts, a UI-thread hang wedges the app, and an audio-thread hang wedges output, losing unsaved work.
- **Impact:** One bad plug-in can kill the whole DAW; scan/export are already subprocess-isolated but live hosting is not.
- **Fix direction:** Long-term out-of-process live hosting; interim subprocess-probe instantiate+activate+state+one block with a timeout/blacklist before the first in-process mount, and label the trust model. Verify with a deliberately crashing/hanging test bundle that fails to mount gracefully.

### P2‑1 — Return-track stems still miss frozen/group-fed wet paths and mis-scale post-fader sends

- **Where:** `crates/daw-engine/src/export.rs:327-395` (`feeder_ids`, `track.volume = 0.0`, unconditional `send.level *= baked_volume`, `send.pre_fader = true`, `track.muted = track.is_frozen()`), `:418-433` / `crates/daw-engine/src/audio_file.rs:418-433` (`build_export_schedule` excludes muted tracks).
- **Confidence:** Verified — offline agent and diff verifier; orchestrator read the filter/schedule and send arithmetic.
- **Reachable path:** (a) Freeze a track with a send to a return → export that return stem: the feeder is muted, its frozen clip is excluded from the schedule, and the stem is silent. (b) A group sends to a return → export the return: the group is retained but its members are dropped, so the group sums silence. (c) A pre-fader send at level 0.5 from a track at fader 0.5: live wet is 0.5 (pre-fader), export bakes 0.25 — −6 dB. (d) A post-fader send from a track whose original mute/volume automation would zero the dry path is still rendered because the export overwrites `muted`/clears the lane; pan is also lost because the tap is forced pre-fader.
- **Impact:** “Export stems” produces silent or level/stereo-wrong return stems for common freeze/group/pre-fader setups, while reporting success.
- **Fix direction:** Recursively retain feeder sources (including group members), use an explicit send-only/dry-mute routing flag instead of `muted`, bake the fader/pan/automation only into post-fader sends (leave pre-fader levels untouched), and keep volume automation enabled for post-fader scaling. Add frozen, group-fed, pre-fader, pan and automation return-stem tests.

### P2‑2 — Master Mono (and master soft clipping) leaks into stems and freeze/bounce renders

- **Where:** `crates/daw-engine/src/export.rs:396-399` resets `master_volume`, delay, reverb and effects but not `render_project.master_mono`; applied at `crates/daw-engine/src/graph.rs:2164-2173`. Track render/freeze goes through the same path (`crates/daw-ui/src/track_render.rs:316`).
- **Confidence:** Verified — offline agent; orchestrator confirmed the missing reset and the graph application.
- **Reachable path:** Enable Master Mono → export a track/group/return stem, or freeze/bounce a track. The stereo stem is mono-summed and loses L/R information even though the export dialog says master effects are bypassed. PCM stems also inherit the master output soft clipper; only Float32 stems disable it.
- **Impact:** Stems cannot reconstruct the mix; frozen renders are mono/coloured.
- **Fix direction:** Reset `master_mono = false` (and decide explicitly whether PCM stems bypass the safety clipper) for track/group/return renders; add a stereo stem + Master Mono test and a hot Float32 test.

### P2‑3 — CLAP snapshot ordering is still wrong for structural edits, and master-effect removal is not deferred

- **Where:** `crates/daw-ui/src/main.rs:1612-1616` (`frame_before` captured before any UI), `:2774-2792` (deferred track insert snapshots then mutates, but the frame records the stale `frame_before`), `:841-852` (`duplicate_track` snapshots but the frame fallback still uses `frame_before`); `crates/daw-ui/src/mixer.rs:1656-1659` (master removal mutates immediately), `:1710-1712`; `crates/daw-ui/src/device_chain.rs:1289-1307` (AddEffect does not snapshot); `crates/daw-ui/src/track_inspector.rs:467-477` and `crates/daw-ui/src/clap_ui.rs:441-502` (instrument/effect replacement snapshots incompletely);
- **Confidence:** Verified (static) — UI-devices and diff verifier; orchestrator confirmed the master path and `frame_before`.
- **Reachable path:** Tweak a plug-in, then remove/move a track insert (or remove a master insert, add an effect, duplicate a track, replace an instrument). `snapshot_clap_states_into_project` may refresh the project, but the undo entry recorded at frame end is still `frame_before` with the old blob; removing a master effect is not deferred at all. Undo restores stale state or reloads downstream master slots from stale blobs.
- **Impact:** Live plug-in state is lost on structural edits; the item-13 deferral exists only for track inserts, not master inserts, and the refreshed blob is not what history stores.
- **Fix direction:** Give each structural mutation its own `before` captured after the CLAP snapshot, call `record_snapshot(&before)`, and suppress the frame fallback; add `remove_master_effect`/add requests to `MixerOutput`. Test with two mounted effects and a native-state change before remove/undo.

### P2‑4 — Touch/Latch and CLAP parameter-gesture bookkeeping still produces wrong undo/lane state

- **Where:** `crates/daw-ui/src/auto_write.rs:56-70` (session `before` cloned after the fader was mutated), `:142-159` (ramp target from `session.before`), `:205-211` (`record_snapshot` then `cancel_gesture`); `crates/daw-ui/src/mixer.rs:742-760` and `main.rs:2730-2744` (fader mutates before `note_auto_write`); `crates/daw-ui/src/device_chain.rs:46, 127-151, 348-349` and `clap_ui.rs:654, 1080-1132` (one global `param_gesture` written by both surfaces); `main.rs:2203, 2850-2852` (auto-write request drained after the panels).
- **Confidence:** Verified (static) — UI-shell/UI-devices agents traced frame ordering; orchestrator confirmed the shared flag and snapshot code.
- **Reachable path:** Touch/Latch while playing, drag a fader or plug-in parameter. The fader value changes before `auto_session` is created, so the “underlying” fallback for an empty lane is the first dragged value, not the pre-drag level; a normal release can yield two undo steps (fader gesture + auto-write) or, if Touch finishes mid-drag, `cancel_gesture` discards the pre-drag snapshot. With the floating CLAP editor and Devices tab both open, each surface overwrites the single `param_gesture` flag, so the other’s drag stop pausing cache refresh, records a new snapshot every frame, and can snap the slider back. On the first Touch/Latch parameter frame `auto_session` is still `None`, so the lane is switched Off and an extra undo step is recorded before the write session exists; the `writing` guard is not scoped to the edited track/parameter, so unrelated Read lanes stay On.
- **Impact:** Undo restores a value the user never dialed, history is flooded/evicted during one drag, and hand edits fight automation. The new tests pre-seed `auto_session` and call `note_auto_write` before mutating volume, so they do not exercise the real order.
- **Fix direction:** Capture pre-mutation fader/lane state when the gesture starts; scope the write session to the exact track/parameter; drain/view the pending request before deciding “writing”; make `param_gesture` frame-scoped (OR both surfaces) with one owner; record only the auto-write diff or reuse the gesture entry. Add harness tests for real mixer/inspector order and both editors open.

### P2‑5 — EnvFollower cleanup turns a deleted source into “follow self”

- **Where:** `crates/daw-core/src/model.rs:2064-2072, 2825-2833` (sets `source_track_id = None`); `crates/daw-engine/src/graph.rs:714-720` (`None => slot.last_chunk_peak`, i.e. the track’s own peak).
- **Confidence:** Verified — diff verifier and core agent; orchestrator confirmed the engine interpretation.
- **Reachable path:** Delete a track that is the source of another track’s EnvFollower modulator. The modulator is not disabled; it now follows the carrier track’s own output, producing unexpected self-modulation instead of silence. The same happens after `sanitized()` drops a missing source.
- **Impact:** Wrong modulation after delete/load; can make a parameter pump with its own audio.
- **Fix direction:** Represent “no source” distinctly from “self” (drop the modulator, add an enabled/source enum, or set a sentinel that the engine maps to silence); add delete/sanitize tests.

### P2‑6 — Unbounded loop tiling can hang or exhaust memory during load/export

- **Where:** `crates/daw-core/src/model.rs:4575-4577` (`iterations = length_ticks.div_ceil(cycle)` with no cap; `sanitized()` does not bound length/cycle); `crates/daw-engine/src/audio_file.rs:501-531` (same shape for the audio schedule).
- **Confidence:** Verified — core/offline agents; orchestrator read both loops.
- **Reachable path:** Crafted/corrupt project JSON with `length_ticks = u64::MAX`, `loop_length_ticks = 1`, or a very large legitimately extended loop. `compile_sequence` on the UI thread iterates ~1.8×10¹⁹ times; the export/UI schedule builds the same number of entries. The export range-size check does not bound clip length.
- **Impact:** UI/export hang or OOM; watchdog kills the worker but destination safety is not enough.
- **Fix direction:** Cap tiled events/iterations in `sanitized()`/`compile_sequence`/`build_schedule_for` (max song length or max entries), use saturating/checked multiplication, and add a pathological-loop test.

### P2‑7 — Sidechain timing is still wrong: group sources are one chunk late, taps miss consumer PDC, and the return alignment buffer can clamp

- **Where:** `crates/daw-engine/src/graph.rs:1323-1344` (only the current pass’s `out_l/out_r` are zeroed; later-pass slots keep the previous chunk), `:1546-1592` (taps read the source’s fully compensated `out_l/out_r`, while the consumer effect runs before its own `track_compensation.process`), `:1760-1775` (`align_delay = group_latency + return_latency`); `CompensationDelay::new(MAX_CHAIN_LATENCY)` at `:195` and the clamp at `crates/daw-engine/src/fx.rs:31-36`.
- **Confidence:** Verified — RT agent and orchestrator read the pass/tap/compensation order.
- **Reachable path:** (a) Instrument in pass 0 sidechained from a Group bus (pass 1) reads the group’s previous block: 10.7 ms late at 512 frames/48 kHz (170.7 ms at 8192). (b) Any latent plug-in anywhere raises `instr_latency`; a zero-latency compressor on another track reads the source after compensation but processes its own input before compensation, so ducking is late by the consumer’s remaining PDC (up to ~683 ms at the 32768 cap). (c) A group chain of 30k plus a return chain of 30k requires `align_delay = 60k`, but `return_alignment` is only 32768 samples, so direct tracks play up to 32768 samples early relative to grouped ones. A group→group sidechain in pass 1 reads freshly zeroed output or current-chunk output depending on channel order.
- **Impact:** Audible sidechain/parallel-path timing errors that grow with latency and buffer size; telemetry still reports “aligned.”
- **Fix direction:** Snapshot group taps before pass 0 or render dependency groups first; tap pre-compensation (or delay the tap by the consumer’s compensation); size `return_alignment` for `2*MAX_CHAIN_LATENCY` (or chain two delays) and include the sum in `latency_capped`; extend dependency sorting to pass 1 or reject group→group. Add impulse tests with an unrelated latent plug-in and 512/2048/8192-frame blocks, plus a long group+return chain.

### P2‑8 — Hardware CC123/CC120/panic does not clear a built-in instrument’s sustain latch

- **Where:** `crates/daw-engine/src/midi_in.rs:56-83` (0xFF/CC120/CC123 collapse to `LiveMidiEvent::AllNotesOff`), `crates/daw-engine/src/graph.rs:2344-2358` (clears only the engine synth’s damper and sends per-pitch note-offs to the CLAP rack), `crates/daw-plugins/src/framework.rs:806-918` (the built-in CLAP processor’s `damper` latches those note-offs).
- **Confidence:** Verified (static) — plugins agent; orchestrator confirmed the engine path.
- **Reachable path:** Arm a built-in instrument (Drums/FM Keys/Sampler), hold sustain, play and release notes, then send CC123/CC120/panic instead of pedal-up. The engine sends NoteOffs while the CLAP instrument’s damper is still true; they are latched into `sustained`, and nothing sends CC64=0/NoteChoke. Notes ring until a later pedal-up.
- **Impact:** Permanent stuck notes; “All Sound Off” is not honoured by built-in instruments.
- **Fix direction:** On hardware AllNotesOff, route through `clap_rack.queue_all_notes_off()` (which emits NoteChoke/CC64=0) or explicitly queue CC64=0/CC123 to every CLAP instrument. Add the pedal + CC123 decay test.

### P2‑9 — Slice-to-Sampler maps every transient after the 61st to the same pitch

- **Where:** `crates/daw-ui/src/audio_clip_editor.rs:879-885` (truncates to 92 keys), `:941-953` (`(36 + idx.min(60)) as u8`); sampler slice mapping at `crates/daw-plugins/src/sampler.rs:367-369`.
- **Confidence:** Verified — UI-editor/offline agents and orchestrator.
- **Reachable path:** Slice a drum loop with 62–92 detected transients. Slices 61–91 are packed but all notes use pitch 96, so keys 97–127 are never generated and 31 slices are unreachable; several notes retrigger the same slice.
- **Impact:** Dense loops lose up to a third of their slices/repeats.
- **Fix direction:** Use `pitch = (36 + idx).min(127)` after truncating to 92 (or truncate to 61), and add a 92-transient test asserting unique keys/slices.

### P2‑10 — Sampler silently falls back to the bass for samples over ~4M frames; one-shot state is global

- **Where:** `crates/daw-plugins/src/sampler.rs:49, 301-313` (`frames > MAX_SAMPLE_FRAMES` returns without error), `:55-66` (packer accepts any length), `:386-401, 419-479` (one-shot is a single cached flag used at note-off/render); `crates/daw-ui/src/project_files.rs:1096-1127` reports success; `crates/daw-ui/src/device_chain.rs:1175-1191` draws peaks from the blob.
- **Confidence:** Verified (static) — plugins agent; orchestrator confirmed the cap and packer.
- **Reachable path:** Load/slice a stem longer than ~83 s at 48 kHz (or a crafted project blob). The UI says “Loaded”, the state contains PCM, but activation rejects it and the fallback bass plays; export differs from the shown waveform. Separately, toggling One-Shot during a note (preset/ParamMod) can swallow a needed release or turn a releasing looped voice back into Sustain.
- **Impact:** Wrong instrument after a successful-looking import; stuck/looping voices after One-Shot changes.
- **Fix direction:** Enforce the frame cap in the packer/UI with a visible error (or raise it), and latch one-shot/key-held per voice; test the 4M boundary and toggling One-Shot mid-note with Loop on.

### P2‑11 — Loop recording undercounts wraps and can make the active take empty; loop-take offsets ignore latency

- **Where:** `crates/daw-ui/src/recording.rs:361-384` (`record_rel_tick` increments wrap_count at most once per event and only for a large raw drop), `:679-771` (pass partition/active take), `:1090-1123` (take offsets from unadjusted pass frames; `apply_record_offset` trims/pads samples afterwards), `:1441-1459`.
- **Confidence:** Verified (static) — UI-shell agent; orchestrator read the wrap and offset code.
- **Reachable path:** Loop-record one pass, let it wrap, stop. `pass_count` includes the new empty pass and `active_take` points at it while `clip.notes` mirrors only the previous pass, so the clip appears/plays empty until the user selects another take. Sparse events across silent passes count as one/zero wraps, putting later notes in the wrong take. With a non-zero record offset, later take offsets point into the previous pass.
- **Impact:** Recorded material appears lost/merged; comping starts from the wrong take; loop comps are misaligned.
- **Fix direction:** Count wraps from the playhead every poll (or compute from the cumulative raw drop), choose the last non-empty pass as active, and apply the record offset delta to `pass_frames` before computing offsets. Add stop-after-wrap, sparse-multi-wrap and ±offset tests.

### P2‑12 — Audio comp/section edits still lose or stale alternate-take data

- **Where:** `crates/daw-core/src/model.rs:4031-4032, 4054-4055, 4222-4233, 4282-4300` (section split/delete clears `takes` and `trimmed_notes`), `:3110-3125` (`set_audio_clip_take` syncs outgoing take file/offset but `comp_audio_take_range` slices from `original.takes` at `:3260-3320`); stale markers noted in P1‑3.
- **Confidence:** Verified — core/diff agents; orchestrator read the clear and comp paths.
- **Reachable path:** Comp a clip with two takes, then insert/delete time through it: the alternate takes are discarded. If the visible clip was slipped/relinked while a take was active, comping another take restores stale file/offset; switching back can lose the slip.
- **Impact:** User comp recordings and trim heads are destroyed by section edits; comped audio can point at the wrong source window.
- **Fix direction:** Slice takes/trimmed heads through section helpers instead of clearing them (or explicitly confirm a destructive edit), sync the active take from the clip before slicing, and add take-survival/zip tests.

### P2‑13 — Open parameter automation lanes track vector positions, which shift on chain edits

- **Where:** `crates/daw-ui/src/timeline.rs:61-63, 465-471, 5499-5516` (`AutoParam::Plugin(i)` is an index into `param_automation`; only the lane-menu removal remaps it); unhandled/partial removals at `crates/daw-ui/src/track_inspector.rs:467-477`, `command_palette.rs:335-343`, `clap_ui.rs:441-502` (instrument/effect replace), `clap_sync.rs:161-169` (effect remove).
- **Confidence:** Verified — UI-editor/UI-devices/diff agents; orchestrator read the index checks.
- **Reachable path:** Open lanes for effect 1 and 2, then remove effect 0 (or replace an instrument/effect). The vector shifts, but the open-lane indices still fit by length, so the first lane silently points at a different plug-in parameter; drawing in it edits the wrong automation.
- **Impact:** Silent editing of the wrong parameter; hard to diagnose.
- **Fix direction:** Key open lanes by stable `(slot, param_id)` (or a lane id), or centralise insertion/removal with an index-remap applied to every open-lane store. Add a remove-earlier-lane test.

### P2‑14 — Mixer insert rack is still interactive on frozen tracks (plan item 13 claim is false)

- **Where:** `crates/daw-ui/src/mixer.rs:476-582` (rack drawn before `frozen` is computed at `:587`), `:504-507` (bypass mutates `track.clap_effects[idx].bypassed` directly), `:533-564` (remove/drag requests); backend guards `clap_sync.rs:140-189`; main deferral `main.rs:2769-2792`.
- **Confidence:** Verified — UI-devices agent; orchestrator confirmed there is no `add_enabled_ui(!frozen)` around the rack.
- **Reachable path:** Freeze a track, expand its mixer FX, click an insert bypass dot or try to remove/drag an insert. Bypass changes the frozen track’s project state and records an undo entry; remove/drag silently no-op after the backend rejects them. Devices/Inspector correctly hide these controls.
- **Impact:** Frozen-lockstep invariant broken and silent no-op edits.
- **Fix direction:** Compute `frozen` before the rack and wrap/hide the whole insert section; disabled hover text should explain. Add a frozen-rack frame test.

### P2‑15 — Recording recovery still has two data-loss holes: Save Take As can overwrite referenced media, and Escape over a context menu cancels the take

- **Where:** `crates/daw-ui/src/project_files.rs:1093-1095` (SaveTakeAs has no `check_destination`), `crates/daw-ui/src/recording.rs:1205-1234` (forced path implies `overwrite = true`); `crates/daw-ui/src/keyboard_input.rs:94-107, 163-165` (context menus are not in `dialog_owns_escape`).
- **Confidence:** Verified (static) — UI-shell agent; prior audits already identified both, and the paths remain.
- **Reachable path:** Parked take → Save Take As → choose a WAV already referenced by a clip/take: the source is replaced. Or start recording → right-click a clip/track → press Escape to close the menu: `finish_recording(false)` discards the live take (no park/WAV).
- **Impact:** Corruption of referenced media; loss of a take on a routine menu dismiss.
- **Fix direction:** Run `check_destination` (including takes/project) before forced-path writes and re-park on refusal; track any open context menu into the Escape ownership check. Add sentinel-file and menu+Escape tests.

### P2‑16 — Note-FX `note_off` matches by pitch/source only, ignoring `note_id`, so overlapping same-pitch notes release the wrong voice

- **Where:** `crates/daw-engine/src/note_fx.rs:260-290` (`note_off`), `:231-238` (held entries carry `note_id` but `note_on` allows duplicates).
- **Confidence:** Verified — RT agent; orchestrator read the lookup.
- **Reachable path:** Two overlapping sequencer notes at the same pitch (common with legato/overlap) with Chord or Arp enabled. The first note-off removes whichever held entry is earlier, not necessarily the ending id; the emitted chord offs carry that entry’s id. The synth/CLAP instrument releases the wrong chord/note and the later off releases the other, leaving a ghost past its note end.
- **Impact:** Audible early cut plus a stuck ghost note; third-party CLAP instruments that match note ids can stick entirely.
- **Fix direction:** When `note_id` is `Some`, prefer an exact `(source, note_id, pitch)` match, then fall back to pitch/source; dedupe note-ons. Unit test: note_on(60,id1), note_on(60,id2), note_off(id2) — assert the off carries id2 and id1 remains held.

### P2‑17 — `SetTrackNoteFx` dispatch drops each note’s `source` and `note_id`

- **Where:** `crates/daw-engine/src/graph.rs:602-617` (`dispatch_fx_out` takes `_source` and passes `None` for `note_id`), caller `:585-598` (`set_note_fx`); contrast the correct source/id dispatch at `:1114-1152, 1198-1260`.
- **Confidence:** Verified — RT agent; orchestrator read the function.
- **Reachable path:** Change an arp/scale/chance setting while a CLAP instrument note is held; `SetTrackNoteFx` releases chain notes through this path. NoteOns are queued with their id, but offs are emitted with `None`/pitch-derived ids, so id-aware CLAP instruments never match them. Live-held notes are also sent to the Sequencer bucket on the synth. Built-in plugins match by key and mask the bug.
- **Impact:** Stuck notes on id-aware third-party CLAP plug-ins after a note-FX edit or a structural sync that resends `SetTrackNoteFx`.
- **Fix direction:** Dispatch with `note.source`/`note.note_id` like the normal paths; add an FmKeys/CLAP test that sends `SetTrackNoteFx` mid-note and asserts the node’s held notes are empty and the tail is silent.

### P2‑18 — Live pitch bend stays latched on the previously armed track

- **Where:** `crates/daw-engine/src/graph.rs:2338-2343` (bend sent only to `armed_id`), `:2282-2313` (no bend reset when the armed track changes), `crates/daw-engine/src/synth.rs:395-414`.
- **Confidence:** Verified — RT agent; orchestrator read the armed-only dispatch.
- **Reachable path:** Move the pitch wheel on track A, arm track B (no centered bend is sent to A), then release the wheel. A’s live voices remain detuned until `all_notes_off`/`release_source(Live)` or a later bend reaches A.
- **Impact:** Old track stays out of tune during live play; especially confusing with sustained notes.
- **Fix direction:** Remember the previous armed id and send a centered bend to it on switch (or broadcast the current bend to all live tracks). Add a bend/arm-switch test.

### P3 — Grouped backlog

Confidence is Verified by code read unless marked Likely; each is lower-impact or narrower than the findings above.

- **UI editors/timeline:** a take-lane swipe still skips audio comps once any MIDI clip comps (`timeline.rs:2838-2868`); fade handles are drawn at the canvas centre but hit-tested below `top+16`, so short canvases seek instead (`audio_clip_editor.rs:484-493, 642-649`); scale-lock can move FoldUsed/DrumKit notes onto hidden pitches (`piano_roll.rs:2690-2697`); stepped sliders discard Shift fine-step (`theme.rs:2179-2185`); a same-frame drum-step click can miss undo/dirty (`piano_roll.rs:587-602, 1280-1288, 2328-2361`); later-cycle warp markers are accepted but ignored by the engine (`audio_clip_editor.rs:770-804`); ghost painting includes frozen/looped ghosts the double-click path ignores (`piano_roll.rs:3761-3802`); `ExpandTakes` reassigns MIDI IDs before `set_midi_clip_take` overwrites them (`timeline.rs:4690-4693`); looped MIDI unrolling clamps occurrences at the clip end, not the cycle end, so long notes materialise differently from engine playback (`clip_edit.rs:306-342`); the looped waveform uses the full-clip span as the source window when `duration_secs` is `None` or the cycle is shorter (`timeline.rs:4955-4977`).
- **Media/export UI:** a stale Preview error clears a newer pending preview (`media.rs:230-247`); `ImportNewTrack` can leave an orphan track if `add_audio_clip` fails and silently drops at MAX_TRACKS (`media.rs:249-274`); stem selection can be stale/zero-stem while Export is enabled (`project_files.rs:1264-1290, 1473-1475, 1652-1666`); stem preflight only checks path existence and a later failure leaves earlier stems committed (`plugin_worker.rs:270-341`); the watchdog can fire during decode/setup or the normalized write pass without a heartbeat (`plugin_worker.rs:39, 129-154`); Float32 master mix is soft-clipped/clamped while only Float32 stems preserve headroom (`export.rs:284, 407, 870-879`); freeze/unfreeze orphans rendered WAVs (`track_render.rs:205-227`); master inserts still receive no sidechain signal (`clap_host.rs:2534-2544`).
- **Core/data:** section ops clear alternate takes and trimmed heads (`model.rs:4031-4055, 4222-4233, 4282-4300`); frozen renders are dropped on insert-inside/straddle rather than split (`model.rs:4143-4152, 4312-4321`); real comps are labelled “Edit Notes/Controllers” before the takes check (`history.rs:243-248`); `scale_notes_time` extends to a global bar multiple, not the clip’s local bar line (`model.rs:3483-3489`); `clip_process` is not cleared on undo/redo/history jump (`main.rs:1084-1105`), so a late offline clip job can apply after an undo; ID allocation can saturate on `u64::MAX` (`model.rs:1725, 4710-4717`); extreme delete/scale ticks can panic/wrap (`model.rs:4272, 4302, 4318, 3488`); SMF export still tiles only the first loop cycle and does not parse time signatures (`midi.rs:92-162, 291-306`); project rename is not parent-directory fsynced (`file_io.rs:29-36`).
- **Plugins:** CC121 is unhandled; `Match::All` NoteOff under a held pedal latches every key (`framework.rs:862-921`); pedal state is lost across processor restarts and CC64-down is sent only to the armed track (`framework.rs:582-615`; `graph.rs:2313-2336`); the meter parameter advertises 0..1 while Drum masks reach 4095 (`framework.rs:443-454`; `drums.rs:347-363`); dropped ODSL slices shift later key mappings (`sampler.rs:331-347`); Hermite interpolation bleeds two frames past a slice/region end (`sampler.rs:244-261`); oversized/truncated extra sections silently keep the old sample (`framework.rs:556-574`); pre-activation state load can leave a spurious restart request (`clap_host.rs:884-897`); non-finite ParamMod amounts can poison kernels (`framework.rs:879-888`); sample rates below ~20.4 Hz can panic in `dsp.rs:81-84`; in an external host, `PluginAudioProcessorParams::flush` now writes kernel state from a possibly non-audio thread (`framework.rs:927-933`), a data race that OverDAW’s own host avoids.
- **RT/engine edges:** `FxOut` holds 20 notes, so `release_all` with 5+ chorded held notes can drop chord offs (`note_fx.rs:35-67, 455-486`); note-FX clocks still run for frozen/return/group channels (`graph.rs:642-674`), creating inaudible voices and stale CLAP events; any structural project sync resends every `SetTrackNoteFx`, whose `set_configs` releases all held arp notes mid-gesture (`graph.rs:570-599`; `note_fx.rs:141-151`; `main.rs:1022-1033`); a loop-end CC fires then is overridden by the wrap chase (`sequencer.rs:554-585, 680-721`); automation is marked sent before the CLAP event buffer accepts it (`graph.rs:969-984`; `clap_host.rs:1444-1471`); modulation/arp rate follows 8192-frame chunks when no automation lane exists (`graph.rs:2084-2089, 621-631`); `start_failed` latches a silent node with full reported latency (`clap_host.rs:1689-1693, 1813-1824, 1418-1424`); `remove_track` queues CLAP offs just before stopping the node (`graph.rs:1033-1038, 2486-2490`); master-slot panic paths iterate only track slots (`clap_host.rs:2392-2413, 2476-2485`).
- **Devices/mixer:** `eq_drag` is keyed only by `(track_id, handle_index)` and is not cleared on unmount (`device_chain.rs:27, 1015-1047`); the modulator target picker changes `param_id` but not `slot` (`device_chain.rs:525-560`); a removed sole target leaves a modulator with no add affordance (`device_chain.rs:561-563`); the open CLAP editor follows a slot index across chain edits (`device_chain.rs:1309-1311`); `MoveEffect` remaps on a refused end-of-chain move (`device_chain.rs:1255-1282`); sample-browser arrow previews enqueue full decodes per key repeat (`sample_browser.rs:342-368`).

## Fixup 5 plan verdicts

| # | Item | Verdict | Evidence |
| --- | --- | --- | --- |
| 1 | Looped audio set_length/retime, warp markers, frozen section ops | **Partial / bug** | `set_length_ticks` and cycle scaling exist (`model.rs:598-689`), but `retime` treats one window as the whole clip so moves/tempo/follow toggle truncate loops (P1‑1); section/split/comp offsets and unlooping lose repeats (P1‑2); frozen straddles are dropped, not split (`:4143-4152, 4312-4321`). |
| 2 | Automation curves/batch/plugin-id/modulator remap/EnvFollower | **Partial** | Curve, batch two-phase, same-plugin guard and remap are correct (`model.rs:2429-2458, 2516-2666, 1169-1179`); EnvFollower cleanup sets `None`, which the engine interprets as self-follow (P2‑5). |
| 3 | Comp ranges, note IDs, scale notes, SMF mute, history labels | **Partial** | Active-take no-op, sync and piece IDs exist (`model.rs:3131-3227`); looped comp/section loses repetitions (P1‑2); audio comp can leave stale take file/offset (P2‑12); history “Comp Take” is shadowed by notes/controls (`history.rs:243-248`). |
| 4 | CC64 sustain, tick-0 Drums params, Drums meter | **Implemented with edge** | Sustain state machine and sync/meter are present (`framework.rs:806-925, 620-629`; `drums.rs:340-363`); `Match::All` NoteOff under a held pedal latches every key, and hardware CC123 cannot reach the processor’s damper (P2‑8). |
| 5 | Sampler one-shot, slice clamp, empty ODX1 | **Implemented with edges** | `sampler.rs:386-401, 301-349`; `framework.rs:511-575`. Missing empty-ODX1 test; >4M-frame silent fallback and global one-shot flag (P2‑10). |
| 6 | Peak normalization, group solo, return stems | **Partial** | Normalization and group `solo_audible` are correct (`export.rs:801-841, 476-491`; `audio_file.rs:418-433`); return stems fail frozen/group/pre-fader/pan/automation cases (P2‑1); Master Mono leaks into stems (P2‑2). |
| 7 | TrackMixer slot resets, frozen utility, delays, pre-fader skip, send snap, AllNotesOff | **Implemented** | `graph.rs:1006-1032, 231-279, 1626-1665, 1474-1488, 988-1002, 2344-2358`; tests present. |
| 8 | EnvFollower and group sidechain/CLAP slot cleanup | **Partial** | EnvFollower closed-form/unipolar and CLAP cleanup exist (`graph.rs:709-732`; `clap_host.rs:2250-2292`); sidechain timing is still wrong (group one chunk late, taps miss consumer PDC, return alignment can clamp; P2‑7) and EnvFollower cleanup turns deleted sources into self-follow (P2‑5). |
| 9 | NoteFx source/IDs, scoped release, arp drift, scale, comment | **Implemented with bugs** | Source tracking/scoped release and Harmonic Minor are present (`note_fx.rs:402-486, 568-583, 604-613`); catch-up drops note-offs (P1‑6), mount/bypass duplicates held state (P1‑8), `note_off` ignores `note_id` for overlaps (P2‑16), and `SetTrackNoteFx` dispatch drops source/id (P2‑17). |
| 10 | detect_transients / looped TempoClipRender | **Implemented** | `audio_edit.rs:269-315`; `tempo_clip.rs:32-40, 90-108`. Short-cycle source-window caveat remains (P3). |
| 11 | Project guard, transient clears, touch value/undo, drop-to-new-track, preview | **Partial** | Guard/take routing `project_files.rs:784-837`; clears `:352-354`; touch `auto_write.rs:142-211`; ImportNewTrack `media.rs:248-284`; Preview isolation `:239-247`. Guard commit dirty/history hole (P1‑5), Touch/Latch ordering (P2‑4), preview race (P3), `clip_process` not cleared on undo (P3). |
| 12 | Export dialog/palette/CLAP sync/audio settings/tempo modal | **Partial** | Dialog/folder/stem selection `project_files.rs:1265-1290, 1494-1587`; palette `command_palette.rs:273-290, 344-349`; CLAP sync `clap_sync.rs:370-517`; settings/tempo. Instrument/effect replacement doesn’t remap modulators, and zero-stem export is unreachable (P2‑3/P2‑13/P3). |
| 13 | Devices cache/frozen/snapshot/remap, mixer frozen rack, master removal | **Partial / false on mixer claims** | Devices fixes largely present (`device_chain.rs:46-151, 238-339`); **mixer rack is not wrapped for frozen** (P2‑14) and **master removal is not deferred** (P2‑3); AddEffect lacks a snapshot. |
| 14 | Clip split/trim, timeline waveform/ExpandTakes/swipe/drop/lane, audio editor | **Partial / bug** | `clip_edit.rs:66-207, 235-272`; `timeline.rs:2835-2875, 2956-2966, 4672-4728, 4951-4979, 5499-5516`; `audio_clip_editor.rs:755-816, 869-953`. Looped audio split/trim loses repeats (P1‑2); >61 slice mapping (P2‑9); mixed MIDI/audio swipe and later-cycle markers are P3. |
| 15 | Piano roll speed/arrow/ramp/ghost/drum/scale, clipboard, theme, transport | **Implemented with edges** | `piano_roll.rs:1951-1958, 1216-1228, 3544-3600, 2433-2517`; `clipboard.rs:353-370`; `theme.rs:2178-2185`; `transport.rs`. Same-frame drum-step undo and Shift fine-step are P3. |

## Carried-over items from the prior audit

These were already open at `3731e26`; Fixup 5 does not address them. They are not re-scored as new findings.

- **P1 (architectural, deferred): see P1‑9** — live third-party CLAP hosting is still in-process with no `catch_unwind`/probe.
- **P2: unbounded decoded-audio cache** (`audio_file.rs` entry/failure/tempo maps; per-clip cap only).
- **P2: RAM-only, uncapped recording takes** (`recording.rs` `AudioTake.samples`; no streaming/crash recovery).
- **P2: plug-in tails are not queried** (`clap_host.rs` tail extension stored, never read; export uses only `tail_secs`).
- **P2: truncated/corrupt media decodes as a partial clip** (`audio_file.rs` EOF/decode handling).
- **P2: chase still scans the pre-target control prefix** (`sequencer.rs:680-722`).
- **P2: retrospective MIDI capture still uses poll-time `playhead_tick` for batched playing events** (`recording.rs:1506-1508`).
- **P2/P3: master-bus inserts still receive no sidechain signal** (`clap_host.rs:2534-2544` always passes `None` to `process_effect_at`; export never pushes master `SetSidechain`).

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | **Healthy (safety) / At risk (voice lifecycle)** | Traced callback path remains allocation/lock/log/panic-free; fixed arrays in new NoteFx/EnvFollower code. Arp catch-up and mount/bypass held duplication leave stuck voices (P1‑6/P1‑8), sidechain timing is late (P2‑7). |
| Timing & tempo | **At risk** | Core conversions/tests remain exact, but looped audio length/cycle semantics corrupt on move/tempo/follow and section edits (P1‑1/P1‑2). |
| CLAP & built-in plugins / PDC | **At risk** | Sustained/sync/meter fixes are correct; live parameter edits are not persisted for undo (P1‑7), structural snapshot ordering is stale (P2‑3), hardware panic cannot clear sustain (P2‑8), hosting remains in-process. |
| Recording, export & file safety | **At risk** | Group recording loses takes (P1‑4), guard Save lacks dirty/history (P1‑5), return stems and Master Mono are wrong (P2‑1/P2‑2), recovery holes remain (P2‑15); streaming/cache/truncation deferred. |
| Persistence & formats | **Healthy** | Serde defaults, `sanitize`, MIDI muted skip and ID tests hold; SMF loop/meter round-trip and max-ID saturation are P2/P3. |
| DSP correctness | **Healthy** | New tests pass; non-finite guards/clamping maintained. No new DSP regression found. |
| UI focus, shortcuts & DPI | **At risk** | Themed sliders/focus reset remain; shared `param_gesture`, lane-Off first frame and automation index drift (P2‑4/P2‑13); manual DPI run outstanding. |
| Undo / clipboard / automation | **At risk** | Batch automation is correct; plug-in edits are lost on unrelated undo (P1‑7), structural edits record stale CLAP blobs (P2‑3), Touch/Latch can double-undo (P2‑4), lane indices drift (P2‑13). |
| Perf & scalability | **At risk (known)** | Unbounded loop tiling (P2‑6), decoded cache/RAM takes/chase/whole-project clones remain. |
| Tests & CI | **Healthy but gaps** | 378 passed/1 ignored; fmt/clippy clean. Gaps: loop move/section render, group recording, guard cancel, warped/loop comp, arp multi-step, plugin-editor undo, return feeders, >61 slices. |

## Prior audit re-verification (selected)

Source: `AUDIT_FINDINGS.md` and `DEEP_ANALYSIS.md` at `3731e26`. **Done** = current evidence; **Still open** = present at HEAD; **Residual** = fixed core with a named edge.

- **Recording guard P1‑1/P1‑2/P1‑3: Done with residual.** Guard triggers on clean projects/parked takes, Save/Discard resolve an active session, Discard-Take-Only checks dirty/gesture/session, undo/redo/history are blocked mid-take (`project_files.rs:268-280, 784-837`; `recording.rs:477-487`; `main.rs:1075-1132`). Residual: guard Save commit omits snapshot/dirty (P1‑5); group-target recording still loses takes (P1‑4).
- **Devices-tab param sync P1‑4: Done, with a new undo-fidelity P1.** `apply_device_param_edits` snapshots, switches the edited lane Off and pushes the sequence refresh (`device_chain.rs:121-151`), but the post-edit state is never stored, so later unrelated undo reverts it (P1‑7).
- **Trim/Width themed sliders, `replace_project` focus reset: Done.** `track_inspector.rs:333-358`; `project_files.rs:358-367`.
- **In-process CLAP: Still open** (P1 above).
- **Return stem/group solo: Partial.** The direct post-fader, unfrozen test passes (`export.rs:1708-1755`); frozen/group/pre-fader/pan/automation variants fail (P2‑1).
- **Group sidechain: Residual.** Group silence is fixed by previous-chunk taps; block alignment and group→group remain (P2‑7).
- **PluginTail, decoded-cache bound, RAM takes, strict truncated decode, chase index, retro timing: Still open** (carried-over list).
- **Fixup 5 tests:** all pass and assert the intended happy paths, but the gaps named under each finding are real coverage holes (not failures). The looped-audio split test asserts unlooping, so it locks in the P1‑2 behavior.

## Recommended sequence

1. **Loop edit semantics (P1‑1, P1‑2, P1‑3, P2‑6, P2‑12):** one core/UI batch. Add the numeric move/tempo test, section/split/comp render tests, warp-aware offset tests, a join/duplicate test, and the tiling cap. This is the largest user-visible correctness risk and is not an audio-callback change.
2. **Recording targets and guard bookkeeping (P1‑4, P1‑5, P2‑15):** use `accepts_clips`, snapshot/update dirty in the guard, include `pending_action` in close, then add the group-target, cancelled-Save-As and menu-Escape tests. Data safety.
3. **CLAP edit persistence and undo ordering (P1‑7, P2‑3, P2‑13):** post-gesture state refresh; own `before` for structural edits; defer master removal; stable automation keys. High user visibility.
4. **Arp/Note-FX lifecycle (P1‑6, P1‑8, P2‑16, P2‑17):** per-step gate-offs, dedupe held notes, id-aware note-off matching, and source/id dispatch; test multi-step catch-up, mount/bypass mid-note, and same-pitch overlaps under `assert_no_alloc`.
5. **Export correctness (P2‑1, P2‑2, P3 stem items):** feeder retention, frozen/group/pre-fader/pan/automation, Master Mono isolation, stem preflight/progress.
6. **EnvFollower/sidechain/panic (P2‑5, P2‑7, P2‑8):** explicit disabled source, group tap alignment/PDC/return capacity, hardware CC123 path.
7. **Loop recording/takes/UI edges (P2‑4, P2‑9, P2‑10, P2‑11, P2‑14 + grouped P3):** small, mechanical, high-value tests.
8. **Deferred epics** (in-process CLAP P1‑9, streaming takes, cache bound, tails, truncation) as their own workstreams; none blocks the above.

No god-file split is required for these fixes; `timeline.rs`/`model.rs`/`graph.rs` size is a maintenance concern, not the cause of this pass’s findings.

## Not checked

- Manual DAW run, listening/ear checks, DPI at 125–150%, device hot-plug/fallback, count-in boundary and live CLAP GUI behaviour were not exercised.
- Feature-gated builds (`asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus`) were not compiled; CI does not compile them either.
- No fuzzing of project JSON/SMF/symphonia and no profiler run; perf claims are complexity-based and marked Likely where not measured.
- The subagents were read-only and did not run cargo; all build/test claims are from the orchestrator’s commands. The untracked skill copy from the concurrent session was not read for findings and not modified.

## Appendix — metrics

```
=== OverDAW metrics ===
Root: C:\Users\jhdga\OneDrive\Documents\ChatGPT\over_daw
Date: 2026-12-08 21:27

--- Git ---
f8258ab Fixup 5: consolidated 4-pass audit fixup (items 1-15, batches 1-5)
3731e26 Fixup 4: post-b0d9887 review pass (17 High/Medium findings)
b0d9887 Fixup 3: polish and regression tests (P2 #1-#5, tests #1-#7)
fe41708 Phase 6: PARAM_MOD host modulators, note FX chain, warp markers + transient slicing
2cfea7c Phase 5: CLAP meter params, device chain with built-in faces, mixer insert rack + GR bars
f121a59 Phase 4: retrospective MIDI capture, scale lock + note transforms, ghost switch, CC ramps, drum step mode
8f5f209 Phase 3: collapsible group folders, vertical take lanes + swipe comping, zebra shading + status hover hints
a325fcd Phase 2: raise ceilings (64 tracks/8 FX), track utility + master mono, 24-bit/dither/LUFS export, clip mute+color
55b0524 Phase 1: group labels/solo dimming, async sample browser with favorites, drop-to-new-track, plugin docs
39402f8 Fixup 2: DSP, PDC and audio/RT hardening (P1-1..P1-7 + deep P2s)
fd76941 Fixup 1: crashes and data loss (P0-1..P0-7, still-open 1-5)
7e6cc0e Add codebase audit report and daw-deep-analysis skill
fa3b41f Batch 6.2: dynamic command palette, Collect All & Save, sample browser, master LUFS
77561d8 Batch 6.1: OverDAW Sampler and factory/user preset system
20b1311 Batch 5.2: touch/latch live automation, expandable sub-lanes, automation follows clips
Status: clean (plus concurrent untracked skill copy)

--- Size & tests per crate ---
daw-core       files=10   LOC=9985    #[test]=87
daw-engine     files=16   LOC=17981   #[test]=136
daw-plugins    files=13   LOC=4422    #[test]=26
daw-ui         files=30   LOC=38067   #[test]=131
overdaw-clap   files=1    LOC=5       #[test]=0

--- Largest files (top 15) ---
  7549  crates\daw-ui\src\timeline.rs
  6786  crates\daw-core\src\model.rs
  5444  crates\daw-engine\src\graph.rs
  4767  crates\daw-ui\src\piano_roll.rs
  3260  crates\daw-engine\src\clap_host.rs
  3256  crates\daw-ui\src\main.rs
  2737  crates\daw-ui\src\theme.rs
  2288  crates\daw-ui\src\mixer.rs
  2281  crates\daw-ui\src\recording.rs
  2047  crates\daw-ui\src\project_files.rs
  1870  crates\daw-engine\src\export.rs
  1532  crates\daw-engine\src\sequencer.rs
  1529  crates\daw-ui\src\device_chain.rs
  1439  crates\daw-ui\src\clap_ui.rs
  1318  crates\daw-ui\src\audio_clip_editor.rs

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
