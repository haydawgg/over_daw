# OverDAW Deep Audit 08 — Undo / History, Clipboard, Automation, and Model-Mutation Coverage

- **Mode / scope:** `full` for checklist 8, read-only; independently re-verifies this lens at
  `9dbdb8e`. Every mutating path in `daw-ui` and every mutating `daw-core::Project`/`Track`
  method was cross-checked against a history call and an engine-refresh call.
- **Tree:** `9dbdb8e` “Review fixes: contain status pill width, viewport-based dialog scroll
  heights”, branch `polish/m3-ui-followups`. `git status` dirty only with pre-existing
  untracked `.opencode/`, `audit/`, and several untracked `DEEP_ANALYSIS-2026-12-08*.md`
  files. No tracked file was modified.
- **Commands run:** none. This agent was barred from `cargo` (shared target) and ran no
  build/test gate. Prior parent runs at this HEAD: `cargo fmt --check` pass, clippy
  `-D warnings` pass, `cargo test --workspace` 215 passed / 1 ignored (daw-core 56,
  daw-engine 80, daw-plugins 12, daw-ui 67). Those are inherited claims, not re-run here.
- **Metrics:** no `metrics.ps1` run (Windows-oriented). Line inventory below was produced
  with `find`/`wc -l`; 60 `.rs` files, 47,419 lines.

## Executive summary

The history *core* is sound: full-project CoW snapshots, normalized transport, gesture
coalescing, 100-entry cap, redo clearing on new recorded edits, and a genuinely complete
engine re-sync on undo (tracks, routing, tempo, loop, master FX, sequence/automation,
audio schedule, CLAP mounts/state, armed/frozen state). The defects are at the seams:
**recording is invisible to history and to the project guards**, and any full re-sync during
a take re-enables the project loop and destroys the take’s timing; **CLAP state and
automation are only partially represented in history**, so stateless plug-ins and native-GUI
edits make undo lie; **key-repeat and typed field editing fragment/evict history**; and
**crafted clipboard data can corrupt a clip with no undo step**. Real-time engine restore and
CLAP param-cache invalidation are otherwise thorough.

Top risks: (1) full re-sync during recording re-enables looping (P1), and undo/redo is
unguarded during a take and can delete/freeze its target (P1, data loss); (2) stateless CLAP
param undo is a silent no-op and native-GUI edits bypass history entirely (P1); (3)
held keys / crafted clipboard text can flood or corrupt history (P1). **Single most important
next fix:** make `recording.session.is_some()` a first-class guard in
`request_project_action`, the close poll, and `perform_undo/perform_redo/jump_history`, and
force the engine loop off (and the project loop state preserved but overridden) for the
session’s duration.

## Mutation-site inventory (checklist 8)

`H` = recorded through `UndoHistory` (frame capture or a manual `record_snapshot`); `E` =
undo re-applies engine-visible state through `sync_project_to_engine`. All rows were read at
the cited site.

| # | Mutation | Site | H | E / notes |
|---|----------|------|---|-----------|
| 1 | Frame-capture commit (`begin/end_gesture`, discrete gate) | `main.rs:1383-1389,2481-2493,2734-2767` | yes | pre-edit clone skipped on hover; release-frame double-record suppressed |
| 2 | Manual out-of-frame snapshots | `media.rs:228-288`, `clip_process.rs:185-225`, `track_render.rs:188-263`, `recording.rs:219-223`, `project_files.rs:761-765`, `clap_ui.rs:677-731`, `command_palette.rs:122-212`, `keyboard_input.rs:38`, `main.rs:1284-1288,2503-2507` | yes | each records its own before/after |
| 3 | Timeline new clip / toolbar Clip | `timeline.rs:444-451,1372-1382` | yes discrete | `sequence_dirty` |
| 4 | Clip move (single/group), trim, fades | `timeline.rs:2032-2056,2082-2113,2117-2165` | yes gesture / release | applied on release except fades |
| 5 | Clip delete/cut/paste/duplicate/split/join | `timeline.rs:3124-3215`; `clipboard.rs:192-239,255-268` | yes discrete | fresh IDs; group selection |
| 6 | Clip rename / track rename / marker rename | `timeline.rs:952-970,2786-2791,2807-2865` | yes discrete | `frame_before` forced while renaming |
| 7 | Clip follow-tempo / process-audio request | `timeline.rs:3218-3240` | yes discrete / manual job | job result separately snapshotted |
| 8 | Loop selection, loop edges, loop fields, loop enable | `timeline.rs:2360-2418,3167-3181`; `transport.rs:447-453,665-702` | yes | Ctrl+L and ruler paths are **not** recording-guarded (P1-1) |
| 9 | Markers add/delete/drag | `timeline.rs:2301-2317,2419-2428` | yes | |
| 10 | Tempo lane add/move/delete/edit dialog | `tempo_lane.rs:159-216,220-237`; `timeline.rs:2198-2212` | yes on release/Apply | retimes audio in same step |
| 11 | Base BPM, tap tempo, time signature | `transport.rs:528-544,554-565,658-664`; `main.rs:1879-1883` | yes (tap = per tap) | retime in same frame |
| 12 | Track add/duplicate/delete/move | `main.rs:723-751,2126-2164,2700-2715`; `timeline.rs:1121-1149,3500-3513`; `mixer.rs:806-858` | yes | delete refused for recording target |
| 13 | Return add | `main.rs:755-793`; callers `mixer.rs:820-835`, palette | yes | full sync (P1-1 trigger) |
| 14 | Arm / monitor / mute / solo / color | timeline headers, mixer strips, inspector; `recording.rs:833-848` | yes for explicit controls | record-start auto-arm is the exception (P2-6) |
| 15 | Mixer vol/pan/filter/sends, master vol/delay/reverb | `mixer.rs:421-740,916-1073` | yes gesture/discrete | commands sent; undo full sync |
| 16 | Inspector rename/color/arm/monitor/vol/pan/synth/filter/sends/CLAP picker | `track_inspector.rs:122-668` | yes via `synth_gesture/synth_discrete` | text-focus treated as one gesture |
| 17 | CLAP rack add/replace/remove/move/bypass | `clap_ui.rs:127-473` | yes via inspector return + frame discrete | replaces can use a stale blob (P1-3) |
| 18 | CLAP editor param/bypass/automate-lane | `clap_ui.rs:563-746` | yes manual / gesture | press-only phantom step; keyboard repeats re-record |
| 19 | Native plug-in GUI state/param change | `clap_sync.rs:45-119,122-165` | **no** | silent blob capture (P1-3) |
| 20 | Audio clip gain/delete, clip create | `main.rs:2233-2323,2348-2370` | yes | |
| 21 | Audio import / relink | `media.rs:147-162,220-293` | yes manual poll | target re-validated |
| 22 | MIDI import | `project_files.rs:757-781` | yes manual | rolls back on zero tracks |
| 23 | Freeze / bounce / unfreeze | `track_render.rs:73-263` | yes manual poll | full sync; unfreeze trigger is undoable |
| 24 | Clip reverse/normalize/pitch | `clip_process.rs:119-235` | yes manual poll | only clip equality guard (P2-4) |
| 25 | Recording start (auto-arm/disarm) | `recording.rs:284-389` | **no** | direct `armed` writes; no dirty flag (P2-6) |
| 26 | Recording finish (MIDI/audio) | `recording.rs:391-477,617-721`; callers `main.rs:1284-1288,1895-1912,2503-2507`; palette | yes when it succeeds | failure path silent (P1-2) |
| 27 | Piano create/draw/move/resize/erase/velocity | `piano_roll.rs:1578-1920,2382-2530` | yes gesture/click | one step per gesture |
| 28 | Piano quantize/legato/humanize/transpose/clear | `piano_roll.rs:526-633,1310-1388` | yes discrete if changed | |
| 29 | Piano copy/cut/paste/duplicate/delete | `piano_roll.rs:1293-1472` | yes | paste early-return loses flags (P1-8) |
| 30 | Piano note-editor fields / arrow nudge | `piano_roll.rs:1049-1204,891-936` | yes per change / **per key-repeat** | P1-4 |
| 31 | Project name/title | `main.rs:1656-1675` | yes discrete | label “Edit Project” (P3-5) |
| 32 | New/Open/Demo/Recover/Close | `project_files.rs:197-265,502-614` | history cleared by design | **clears a live session** (P1-2) |
| 33 | Save / Save As | `project_files.rs:267-323` | not an edit | captures CLAP blobs; clears gesture flag (P2-5) |
| 34 | Undo / redo / history jump | `main.rs:881-936`; status bar; palette; keyboard | — | no session guard (P1-1); redo lacks pre-snapshot (P1-3) |
| 35 | Device restart | `main.rs:615-689` | runtime only | snapshots CLAP state; finishes take |

Rows 8 (recording loop), 19 (silent CLAP), 25 (auto-arm), 33 (save-mid-gesture) are the only
mutating paths that bypass or corrupt history/guards. Everything else is history-backed and
re-synced on undo.

## Findings

### P1-1 — Any full project re-sync during a take re-enables the saved loop and ruins the recording

- **Where:** `crates/daw-ui/src/recording.rs:349` (start sends `SetLoopEnabled(false)` to the
  engine only; `project.transport.loop_region.enabled` is left true),
  `crates/daw-ui/src/main.rs:846-852` (`sync_project_to_engine` always re-sends
  `SetLoopEnabled(self.project.transport.loop_region.enabled)` and the range),
  `crates/daw-ui/src/main.rs:881-936` (undo/redo/jump call it),
  `crates/daw-ui/src/main.rs:723-793` (duplicate track / add return call it),
  `crates/daw-ui/src/project_files.rs:757-768` (MIDI import calls it),
  `crates/daw-ui/src/track_render.rs:262` (freeze/bounce poll calls it),
  `crates/daw-ui/src/command_palette.rs:207-210` (palette add track/marker/clip calls it).
  Also reachable directly via `timeline.rs:3167-3181` (Ctrl+L) and `piano_roll.rs:1962-1971`
  (piano ruler), where `out.loop_changed` re-sends the enabled loop while recording
  (`main.rs:2085-2092,2421-2429`).
- **Confidence:** Verified mechanism (command sequence); audible/user impact Likely (needs a
  live take). `start_recording` never mutates the project’s loop flag, and no sync path knows
  about the session.
- **Reachable path:** Project with loop on (the demo default) → Record → press Ctrl+Z (or
  duplicate a track, add a return, palette “Add track”, import MIDI, freeze another track).
  The engine loops; the project still reports loop enabled, so every later full sync repeats
  it.
- **Impact:** `heard_tick` (`recording.rs:922-934`) extrapolates the wrapped telemetry
  playhead with no loop handling. MIDI notes captured after a wrap get
  `rel = now_tick.saturating_sub(start_tick) == 0` (`recording.rs:250-258,273-280`); the
  finish path clamps `end_tick` to `start_tick` (`:424-425`), so post-wrap notes cluster at
  the take start with minimum durations and the committed clip can be shorter than the
  performance. An audio take is recorded continuously against looping playback and is placed
  at the take start with its wall-clock length, so it no longer aligns with the music. The
  take is not written into history as lost, but its timing is destroyed.
- **Fix direction:** Preserve the project’s loop flag but make the session authoritative:
  set `loop_region.enabled=false` in the model at recording start **without** a history step
  (restore at finish), or make `sync_project_to_engine` emit `SetLoopEnabled(false)` whenever
  `recording.session.is_some()` and re-enable only in `finish_recording`. Guard Ctrl+L and
  ruler/shift-drag loop edits while a session is live. Prove with a UI test that starts a
  fake session, calls `sync_project_to_engine`/`perform_undo`, and asserts the queued loop
  command is `false`; plus a headless sequencer/recording test that a wrap does not map notes
  to tick 0.

### P1-2 — Undo/redo/history-jump during a live recording is unguarded; the take can be silently lost

- **Where:** `crates/daw-ui/src/main.rs:881-936` (`perform_undo`, `perform_redo`,
  `jump_history` have no `recording.session` check; only seek is guarded at
  `main.rs:2167` and `piano_roll.rs:2416`). Loss paths: `recording.rs:392` consumes the
  session with `take()`, `:452-476` returns `false` with no status when
  `add_clip` fails (target deleted/frozen), `:673-698` writes the WAV **before**
  `add_audio_clip` and returns `false` with no status when the target rejects it (orphan
  WAV). `perform_undo` also calls `release_all_live_inputs` (`main.rs:887`), which clears
  `qwerty_held`/`mouse_held_note` without recording the matching `record_note_off`.
- **Confidence:** Verified code path; the final take loss requires the undo target to be
  absent/frozen at Stop (e.g. undo an “add track”, or undo an “unfreeze” to freeze the
  recording track).
- **Reachable path:** Record a MIDI or audio take → Ctrl+Z (or Edit ▸ History → an older
  state) while it is recording → Stop/Space. Undoing an added track removes the target;
  undoing an unfreeze restores `frozen`; both make `add_clip`/`add_audio_clip` return `None`.
- **Impact:** MIDI notes are dropped silently; audio leaves an orphan WAV on disk and no
  clip or message. Undoing an unrelated edit changes the tempo map under the session, so
  later note timestamps are computed against a different map. This is the only silent
  take-loss chain reachable by an ordinary keyboard shortcut.
- **Fix direction:** Refuse `perform_undo/redo/jump_history` while `session.is_some()` with a
  status (mirror the seek/delete guards), or finish the take first through the existing
  `main.rs:1282-1294` wrapper. Always surface `add_clip`/`add_audio_clip` failures in the
  finish paths. Prove with a test: fake session + one history entry + `perform_undo` →
  session and project unchanged, status set; and a finish test with a deleted target
  asserting an error status (and no orphan committed silently).

### P1-3 — Project guards and window close are blind to a live take; a clean take is discarded without a prompt

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards
  only `is_dirty || gesture_in_progress`), `:325-340` (close poll: same plus export),
  `:253` (`replace_project` sets `recording.session = None`), `:275-323`
  (`finish_save` never finishes the take and sets `gesture_in_progress = false`), and
  `crates/daw-ui/src/main.rs:242-256` (`Drop` clears recovery when clean). Record-start
  auto-arm (`recording.rs:288-329`) does not mark the project dirty.
- **Confidence:** Verified.
- **Reachable path:** Clean saved project → Record (audio/MIDI/count-in) → File ▸ New /
  Open / Demo, palette Open, drop a `.json`, window X, or Ctrl+S then any of those. On a
  dirty project the guard appears, but its **Save** saves the pre-take project and then
  applies the action, discarding the session anyway.
- **Impact:** Unrecoverable loss of a just-performed take via the exact dialogs meant to
  protect unsaved work; no status. The take is RAM-only until Stop
  (`recording.rs:40-48,662-680`), so crash/close loses it too.
- **Fix direction:** Add `recording.session.is_some()` to both guard predicates; guard-Save
  must `finish_recording(true)` first through a history-snapshot wrapper; Discard must
  explicitly `finish_recording(false)`. Prove: clean project + fake session → New/Close
  prompts and Cancel leaves it intact; guard-Save writes a project containing the take.

### P1-4 — Held keys flood/evict the 100-entry history (sliders, piano nudges, Ctrl+Z, Ctrl+T)

- **Where:** `crates/daw-ui/src/theme.rs:2148-2171` (focused Slider arrows via
  `consume_key`, which egui documents as “Includes key-repeat events”,
  `~/.cargo/registry/.../egui-0.38.0/src/input_state/mod.rs:734-745`); consumers
  `mixer.rs:97-107`, `main.rs:2717-2729`, `clap_ui.rs:653-663,727-732`;
  `piano_roll.rs:891-936` (`consume_key` at `:900`, discrete flag at `:935`);
  `keyboard_input.rs:46-58` (undo/redo/Space use `consume_key`), `:33-39` (Ctrl+T uses
  `consume_key`).
- **Confidence:** Verified mechanism (egui source read); repeat counts are runtime-dependent
  and were not measured.
- **Reachable path:** Click a fader/slider (focus retained) and hold ←/→; select notes and
  hold an arrow; hold Space, Ctrl+Z or Ctrl+T. Contrast the correct pattern
  `key_pressed_once` (`main.rs:2663-2671`, requires `repeat:false`) used by Delete/marker-M/
  quantize, with the regression test `timeline.rs:4550-4604`.
- **Impact:** One hold records dozens of discrete snapshots, evicting real edits from the
  100-entry stack (`history.rs:150-155`); Ctrl+Z held pops an arbitrary number of steps;
  Ctrl+T creates tracks up to `MAX_TRACKS`. The user’s intended “undo the tempo change” can
  become unreachable after a three-second hold.
- **Fix direction:** Gate all stepping/toggle shortcuts on `!repeat` (or consume once per
  press), and treat focused-slider arrow holds as one gesture (begin on first change, end on
  blur/release). Prove with egui frame tests feeding two `repeat:true` ArrowRight events:
  `undo_len` grows by ≤1 for a mixer slider, a piano nudge, a CLAP slider, and held Ctrl+Z
  performs one undo.

### P1-5 — Stateless CLAP parameter undo is a silent no-op

- **Where:** `crates/daw-engine/src/clap_host.rs:850-863` (`save_state` returns
  `Ok(Vec::new())` when the plug-in has no CLAP `state` extension);
  `crates/daw-ui/src/clap_sync.rs:142-153` (only non-empty/different blobs are recorded),
  `:221-251` (equal/empty blobs short-circuit before `load_state`), `:296-298`
  (`param_cache` invalidated only when state was loaded); `crates/daw-ui/src/clap_ui.rs:727-746`
  records a step and sends `SetParam` regardless.
- **Confidence:** Verified for a plug-in without the state extension; built-ins implement it
  (`daw-plugins/src/framework.rs:375-410`) and are unaffected. Whether a given third-party
  plug-in lacks state is Unknown.
- **Reachable path:** Parameters… for a stateless CLAP → drag any slider (status/undo label
  “Plug-in: …”) → Ctrl+Z.
- **Impact:** Undo and redo are silent no-ops: the engine keeps the dragged value,
  `param_cache` stays stale so the slider also shows the wrong value, and saving loses it.
  The user believes the edit was reverted; it was not.
- **Fix direction:** Track per-instance `supports_state`. When unsupported, snapshot all
  parameter values via `list_params` into the history step’s side-channel and replay them on
  undo/redo (invalidating `param_cache`), or refuse to record and warn that the edit cannot
  be undone/saved. Test with a mock stateless instrument: drag → undo → value reverts (or no
  step and an error).

### P1-6 — Native plug-in GUI edits bypass history entirely; redo lacks a pre-snapshot

- **Where:** `crates/daw-ui/src/clap_sync.rs:49-57` (`take_state_dirty` from
  `HostState::mark_dirty`/params-applied), `:116-119` (`snapshot_clap_states_into_project()`
  + `update_dirty_state()` with **no** `record_snapshot`, no redo clear); `main.rs:895-905`
  (`perform_redo` does not snapshot live state, unlike undo `:883`).
- **Confidence:** Verified mechanism; how often a given plug-in calls `mark_dirty` while its
  GUI edits parameters is plug-in-dependent (Unknown). Built-ins’ editor path does record
  (`clap_ui.rs`), but their native-window edits use the same host callback.
- **Reachable path:** Open a plug-in’s own editor, turn a knob (plug-in calls
  `mark_dirty`/applies params), then Ctrl+Z / Edit ▸ History; or undo, tweak in the native
  GUI, then Redo.
- **Impact:** The tweak has no step of its own. Ctrl+Z undoes the previous unrelated edit and
  silently absorbs the tweak into that step’s redo entry; History labels misattribute the
  blob diff. Redo after a post-undo tweak loads the redo blob and discards the tweak from the
  project/engine. A plug-in that never marks dirty can also lose GUI edits on close without
  the project becoming dirty.
- **Fix direction:** In `service_clap_instances`, when a pre-existing live state differs from
  the newly snapshotted blob and no param gesture is active, snapshot the pre-change project
  and push a discrete step (clearing redo); mirror the pre-redo snapshot in `perform_redo`
  and positive `jump_history`. Prove with a fake state-changing instance: one changed blob ⇒
  exactly one undo step and redo cleared; undo → GUI write → redo restores the write.

### P1-7 — Crafted clipboard paste can overflow/panic and corrupt a clip with no undo step

- **Where:** `crates/daw-ui/src/clipboard.rs:52-55` (decode is a header check plus raw
  `serde_json::from_str`, no validation), `:209` (`(top + entry.track_offset).min(last)`,
  unchecked `usize` add), `:218-233` (pastes the copied `Clip`/`AudioClip` directly,
  bypassing `Project::sanitized` limits and gain/fade/length clamps), `:348-360`
  (`tick.saturating_add(note.end_tick())` then `end.div_ceil(bar) * bar` with plain `*`,
  resize **before** placement), `:361-374` (`checked_add` filters placement);
  `crates/daw-ui/src/piano_roll.rs:1440-1443` (empty `ids` ⇒ caller sets no discrete/
  sequence flags). Also `crates/daw-ui/src/clipboard.rs:302` (`(start as i64 + ticks) as
  u64`) and `model.rs:1576-1577` share unchecked tick arithmetic on hand-edited input.
- **Confidence:** Verified arithmetic. The overflow panics in debug builds and wraps in
  release (no `[profile]` override); normal in-app copies are well-formed, so reachability
  requires crafted/foreign clipboard text or a hand-edited project.
- **Reachable path:** Ctrl+V text starting `OverDAW clipboard v2\n` with a huge
  `start_tick`/`duration_ticks`/`track_offset`; or paste an audio clip with non-finite gain/
  fades and zero length.
- **Impact:** Debug: panic on the UI thread. Release: `new_length` wraps (often to 0 → clip
  clamped to 1 tick) before the checked note placement filters every note, so the caller
  records **no undo step and no engine sync** — silent, unrecoverable clip corruption. Raw
  pasted clips bypass every model clamp (length/fades/gain/note pitch/duration). The
  `trim_left` zero-length “underflow” reported by a prior audit is **not** reproducible here:
  `model.rs:315-326` guards `start < offset`; a zero-duration pasted note surfaces as a
  zero-length note, which is still unsanitized but not a panic.
- **Fix direction:** Validate on decode against the same clamps as `Project::sanitized`;
  use `saturating/checked` arithmetic; cap `track_offset`, clip/note counts, string and blob
  sizes; compute the note placement and extension with `checked_add` before resizing and only
  resize when ≥1 note will be placed. Prove with `u64::MAX`/`usize::MAX` fixtures: no panic,
  clip length unchanged, no undo entry; and with a non-finite-gain audio clip: sanitized.

### P1-8 — Clip processing panics if the track is frozen by Freeze or by undoing an Unfreeze

- **Where:** `crates/daw-ui/src/clip_process.rs:199` (staleness check uses
  `project.audio_clip`, which still finds clips under a frozen track, `model.rs:1658-1663`),
  `:211-214` (`audio_clip_mut(...).expect("checked clip")`, while `audio_clip_mut` filters
  frozen tracks, `model.rs:1666-1672`). Freeze is not blocked while a clip-process job runs
  (`track_render.rs:90-102` only checks `track_render`/same-track recording), and undo of an
  Unfreeze (`track_render.rs:75-85`, history step) restores `frozen`.
- **Confidence:** Verified static trace. Prior audits caught the manual Freeze trigger
  (10x P0-2; synthesis P1-4); the undo-of-Unfreeze path is an additional trigger and was not
  listed.
- **Reachable path:** Start Reverse/Normalize/Pitch on a clip, then either freeze its track
  or unfreeze → Ctrl+Z to the frozen state before the worker finishes.
- **Impact:** UI-thread panic; unsaved edits since the last recovery snapshot are at risk.
- **Fix direction:** Treat a `None` from `audio_clip_mut` as stale (drop the temp, increment
  `stale`) instead of `expect`; additionally block Freeze while `clip_process.is_some()` or
  while a session targets the track. Prove: start a job, freeze the track, deliver its
  result, assert no panic and unchanged project. The same test with an undo-restored frozen
  state.

### P2-1 — Read→Off is inconsistent for CLAP parameters: no fallback value, so the engine keeps the last automated value

- **Where:** `crates/daw-core/src/model.rs:679-697` (lane active iff `enabled && points`
  non-empty), `:736-770` (`ParamLane` has points/min/max/stepped but **no fallback value**),
  `:2110-2144` (only active lanes compile); `daw-engine/src/graph.rs:384-451`
  (`apply_automation` resets `auto_volume/auto_pan` to `None` each pass, so volume/pan fall
  back to the fader, but parameter lanes have no equivalent reset/fallback);
  `daw-engine/src/clap_host.rs:1278-1282` (`queue_automation_value` deliberately leaves
  `param_pending` false); `daw-ui/src/clap_sync.rs:221-251` (equal state blobs short-circuit
  before `load_state`; lane edits do not change blobs). Toggling clear/Off/removal:
  `timeline.rs:3674-3679,3702-3708,3841-3875,3890-3902`; lane creation:
  `clap_ui.rs:610-623`.
- **Confidence:** Verified code; audible result Likely (needs a play pass).
- **Reachable path:** Automate a CLAP cutoff/mix → play until the value moves → click the
  lane chip to Off (or clear/delete the lane, or Ctrl+Z the lane’s creation). Volume/pan
  lanes audibly return to the fader; the plug-in parameter does not.
- **Impact:** “Off” is not a defined value for plug-in params: the engine keeps the last
  automated value, the project’s saved blob may say something else (or is later baked to the
  transient value by Save/undo snapshots), and undo of lane removal does not restore the
  audible parameter. The CLAP editor shows the stuck value and does not invalidate its
  parameter cache. This breaks the checklist requirement that Read/Off semantics be
  identical across lane types and that undo restore engine-visible state.
- **Fix direction:** Store a fallback `value` with each `ParamLane` (captured when the lane
  is created/enabled and when the user leaves Read), and when a lane becomes inactive send
  `SetParam` with that value (and invalidate `param_cache`); alternatively reload the
  plug-in’s saved state when a sequence swap drops active param lanes. Test: automate a
  built-in param, switch Off/undo lane creation, assert the parameter returns to the stored
  fallback.

### P2-2 — A Read lane silently overrides manual CLAP parameter edits, with no slider warning

- **Where:** `daw-ui/src/clap_ui.rs:727-746` (manual edit queues `SetParam` but never touches
  the lane); `daw-engine/src/graph.rs:1455-1466` (`SetParam` calls `forget_sent_params`;
  the next automation pass re-queues the lane value — “the lane wins again”);
  `daw-ui/src/clap_ui.rs:543-553,595-609` only badges the automate button, not the slider;
  contrast honest tooltips in `mixer.rs:411-420,551-555` and
  `track_inspector.rs:208-310`.
- **Confidence:** Verified mechanism; audible fight Likely.
- **Reachable path:** Playback with a cutoff lane in Read → drag Cutoff in Parameters… (or a
  native GUI knob). The value snaps back within ~a chunk; while stopped the edit appears to
  stick, then jumps on play.
- **Impact:** Lost/illusory edits and an undo step that appears broken (the lane immediately
  re-applies). No Touch/Write exists, so a performance cannot be captured into a lane.
- **Fix direction:** At minimum disable or badge the slider while its lane is Read-active
  (mirroring the mixer). Proper fix: Touch/Write modes that write points at the playhead
  during playback, thinned, one gesture per take. Test: editor slider is disabled/badged
  when `lane.is_active()`; engine test that a hand `SetParam` is overridden next chunk
  (already implicit at `graph.rs:2214`).

### P2-3 — History cost: per-frame label diffs and no byte budget; opaque plug-in state blobs amplify both

- **Where:** `daw-ui/src/main.rs:1611-1640` computes `undo_labels` **and** `redo_labels`
  every frame the menu bar draws; `daw-core/src/history.rs:119-148,160-296` walks up to 100
  snapshots and deep-compares tracks/clips/notes (linear per-clip `find`, O(C²) per track);
  `:11,66-73,150-155` cap by entry count only. `daw-core/src/model.rs:452-467` stores
  `state_blob: Arc<[u8]>`; `ClapPluginConfig`/`Track` derive `PartialEq`, and
  `Arc<[u8]>::eq` compares **byte contents** (no pointer shortcut), so changing a late
  `Track` field (automation/color/sends are declared after `clap_*`) makes every snapshot
  comparison read an unchanged 1 MB plug-in blob.
- **Confidence:** Verified code for the comparisons and call frequency; frame-time impact
  Likely/unmeasured. (A prior 10-agent note called history “fine for realistic ≤16-track
  projects”; that is true for MIDI-only projects but misses opaque state blobs and the
  per-frame label diff.)
- **Reachable path:** Any project with a plug-in whose `save_state` is large, while the Edit
  menu bar is visible (always); no interaction required.
- **Impact:** Up to 2 × 100 `describe_change` calls per frame, each scanning the edited
  track’s notes and potentially several MB of plug-in state: a steady UI-thread/battery
  cost that scales with history depth × clips²/blobs. History itself is count-bounded:
  corrected realistic example — 16 tracks × 2,000 notes = 32k notes (~1 MB payload), 100
  steps sharing untouched CoW tracks ≈ tens of MB worst case when one track is edited 100
  times; a 5 MB sampler state per gesture edits adds up to ~500 MB. No byte cap or size-based
  eviction exists.
- **Fix direction:** Cache labels keyed by a history generation (invalidate on
  record/undo/redo/clear); make `ClapPluginConfig` comparison use `Arc::ptr_eq`/a content
  hash for `state_blob` in history comparisons; add a byte budget or per-entry size cap.
  Prove: a frame test/repro with 100 snapshots and a 10 MB blob keeps label rebuild under a
  budget (or a unit test that repeated `undo_labels` does not deep-compare blob contents),
  plus a memory test for 100 large-state steps.

### P2-4 — Clip-process results only compare the clip, not the project generation or tempo map; undo/redo can change them under the job

- **Where:** `daw-ui/src/clip_process.rs:78-84,119-170` (request captures a source window
  using the current tempo and snapshots the clip), `:173-235` (poll accepts when
  `project.audio_clip(track, id) == Some(&output.clip)`; no project/session generation and no
  tempo comparison; it then records an undo snapshot in the current project).
  `project_files.rs:232-265` resets `media_loader`/`track_render` but not `clip_process`.
- **Confidence:** Verified missing guard. Cross-project application with an identical clip is
  prior 10x P1-5; the tempo/undo variant is new and needs a matching clip whose fields did
  not change (e.g. a tempo point after the clip’s end, or an undo of an unrelated edit).
- **Reachable path:** Start a long Reverse/Pitch render → undo/redo an unrelated edit, open a
  copy of the project, or change tempo outside the clip’s span, then let the job finish.
- **Impact:** The abandoned edit can land on the new/undone project, point the clip at a WAV
  reserved under another project’s recordings folder, reset `offset_secs`/`duration_secs`,
  and mark the new project dirty; new clip edits are blocked until it finishes.
- **Fix direction:** Carry a project-generation token (as `MediaLoader` does) plus the
  tempo map/signature into the job and compare on completion; set `clip_process = None` in
  `replace_project`; treat a changed project as stale. Test: start a job, replace/undo,
  deliver a matching clip, assert the current project is untouched and the status says
  stale.

### P2-5 — Saving mid-gesture strands the history gesture; the next drag swallows two edits

- **Where:** `daw-ui/src/project_files.rs:275-323` (`finish_save` sets
  `self.gesture_in_progress = false` at `:308` without `history.end_gesture`),
  `daw-ui/src/main.rs:2734-2767` (`commit_frame_undo` derives `ended_gesture` from that flag),
  `history.rs:76-98` (`begin_gesture` ignored while `gesture_start` is `Some`).
- **Confidence:** Likely (requires Ctrl+S processed in the same frame as a drag release;
  `keyboard_input.rs:56-58` runs before editors and saves before the frame’s release handling).
- **Reachable path:** Drag a fader/slider and release on the same egui frame that Ctrl+S is
  processed (press Ctrl+S while finishing a drag).
- **Impact:** `history.gesture_start` stays stale; the next gesture is coalesced with the
  interrupted one, and one undo reverts two gestures under a mislabeled step.
- **Fix direction:** Call `history.end_gesture(&project)` in `finish_save` before clearing
  the app flag (or re-derive the flag from history). Test around `commit_frame_undo` with the
  flag cleared mid-gesture (pattern at `main.rs:2988`).

### P2-6 — Record-start auto-arm/disarm bypasses history and dirty tracking

- **Where:** `daw-ui/src/recording.rs:288-329` writes `track.armed = true/false` directly at
  `:297,310,325`; callers set no discrete flag: `main.rs:1901`, `command_palette.rs:141`,
  capture `main.rs:445`. (Explicit arm buttons use `set_track_armed` and are undoable.)
- **Confidence:** Verified.
- **Reachable path:** Press Record with nothing armed, then cancel the count-in and close; or
  select a return/frozen track and press Record (silently disarmed).
- **Impact:** No undo step, no redo clear, and `is_dirty` not recomputed, so the close guard
  can miss a genuinely dirty project; the arm change is lost on reopen without a prompt and
  is silently absorbed into the next recorded edit’s snapshot.
- **Fix direction:** Have `start_recording` return whether it changed `armed`; callers set
  `frame_discrete_edited`/record a step (or the function records a manual snapshot when
  called outside a frame) and always `update_dirty_state`. Test: start with no armed track,
  assert one undo step and dirty.

### P3-1 — Clearing/deleting the last automation point leaves the lane Read-enabled with zero points

- **Where:** `timeline.rs:3702-3708` (double-click delete), `:3841-3844` (menu delete),
  `:3865-3875` (clear) never touch `lane.enabled`; `AutomationLane::is_active`
  (`model.rs:686-697`) hides the empty lane from the engine, but the chip renders
  Read/Off from `enabled` (`timeline.rs:3666-3678,4072`).
- **Confidence:** Verified. **Impact:** The lane shows “Read” while doing nothing; persisted
  and restored by undo. **Fix:** clearing the last point also sets `enabled=false`, or render
  the chip from `is_active()`. Extend the automation-lane UI test (`timeline.rs:5423`) to
  assert Off after clear.

### P3-2 — Positional automation view can silently retarget after undo/chain edits

- **Where:** `timeline.rs:49-54` (`AutoParam::Plugin(u8)` is an index into
  `param_automation`), `:246,373-375` (retain only checks range), `:3623-3626`;
  `clap_ui.rs:702-705` stores the created index.
- **Confidence:** Verified. **Impact:** An in-range index can point at a different parameter
  after undo/lane insertion/removal; the lane pane silently edits the wrong automation.
  **Fix:** key the view by `(slot, param_id)` and resolve it on draw. Test: undo a lane
  creation/chain change and assert the displayed parameter remains the same
  `(slot,param_id)`.

### P3-3 — Typed numeric fields create one undo step per keystroke (mixer, transport, note editor)

- **Where:** `mixer.rs:596-628,447-480,943-961` (`track_continuous_undo`,
  `mixer.rs:97-107`, has no text-focus guard); `transport.rs:528-544,614-702,729-743`
  (BPM/loop/master flags from `changed()`); `piano_roll.rs:1049-1181` (note editor
  `DragValue` responses); contrast `main.rs:2717-2729` `track_slider_undo`, which treats
  focused text editing as one gesture (used by the inspector).
- **Confidence:** Verified mechanism (egui `DragValue` `update_while_editing` defaults true
  and marks changed per parseable keystroke; `theme.rs:1946-1951` does not disable it).
  Typing `100` produces up to three changed frames.
- **Reachable path:** Double-click a mixer dB/pan box, the transport BPM/loop fields, or a
  note-editor pitch/length/velocity box and type a multi-digit value.
- **Impact:** One undo step per digit (and BPM retimes audio per digit), polluting/evicting
  the 100-entry stack; undo lands on intermediate values. **Fix:** use the existing
  text-focus-as-gesture helper (or `update_while_editing(false)` where retiming should wait)
  on every `DragValue`; test typing a 3-digit BPM/velocity and assert one step after commit.

### P3-4 — History labels miss arm/monitor/frozen/kind and project rename

- **Where:** `history.rs:160-204` never checks `Project.name`; `:214-295`
  `describe_track_change` checks name, clips/notes, automation, sends, volume/pan,
  mute/solo, patch, filter, CLAP/blobs and color, but not `armed`, `monitor_input`,
  `frozen`, `kind`, `legacy_clap_effect`, or `next_id`.
- **Confidence:** Verified. **Impact:** Undoing an arm/monitor toggle or freeze shows
  “Edit <track>” (or “Edit Project” for a project rename); compound steps still get a single
  label. **Fix:** add those fields and a project-name case; optionally join the top two
  labels. Extend `history_labels_describe_each_step_in_order`.

### P3-5 — Undo does not chase sustained notes restored under the playhead

- **Where:** `main.rs:856-858` swaps the compiled sequence during undo via
  `sync_project_to_engine`; `sequencer.rs:279-307` `swap_prepared_sequence` only keeps/removes
  voices that were already sounding and sets `next_event_idx`; it does not set
  `chase_pending`. `restore_track_notes` is only called for CLAP mount changes
  (`graph.rs:1483-1489`).
- **Confidence:** Verified mechanism; audible result Likely.
- **Reachable path:** While playing inside a sustained note, delete its clip/track, then
  Ctrl+Z. The restored note’s NoteOn is behind the playhead, so it stays silent until the
  next event or a seek/loop/start.
- **Impact:** Undo restores the model but not the audible note, until the next transport
  event. **Fix:** chase newly restored spans after an undo/redo sequence swap (targeted
  chase of notes whose span covers the playhead), with a sequencer test asserting a voice
  is started.

### P3-6 — Clipboard edges: misleading empty-paste status; no track/automation clipboard

- **Where:** `timeline.rs:3150-3165` announces `Pasted 0 clips at …` when every track is
  frozen/return (`clipboard.rs:201-215` returns empty); `ClipboardItem` has only
  `Notes`/`Clips` (`clipboard.rs:33-39`); `delete_clips` (`:271-279`) can partially fail on
  a now-frozen track while the caller clears the whole selection.
- **Confidence:** Verified. **Impact:** Misleading confirmation; no way to copy a track or
  automation between projects/tracks (only in-place `duplicate_track`); partial deletes
  clear selection of surviving clips. **Fix:** error status when nothing was pasted; optionally
  add `ClipboardItem::Track`/automation reusing sanitized clone logic; clear only deleted
  refs. Extend the clipboard tests with an all-frozen paste.

### P3-7 — Tap tempo records one undo step per tap; status-bar Undo lacks the frame-undo skip

- **Where:** `transport.rs:554-565` sets `discrete_edited` on every effective tap (a 4-tap
  sequence = 3–4 steps); `status_bar.rs:132-137` calls `perform_undo` without setting
  `skip_frame_undo`, unlike the menu/toolbar/keys (`main.rs:1508,1520,1629,1651`), while the
  commit runs later at `main.rs:2481`.
- **Confidence:** Verified (tap); Likely (status-bar frame race). **Impact:** Undoing tempo
  lands on an intermediate tap value and history is cluttered; a discrete edit batched into
  the same frame as the status-bar click can record the pre-undo project and clear the redo
  just created. **Fix:** coalesce taps within ~2 s into one manual step; have
  `draw_status_bar` return/set a skip flag. Add transport/history tests.

### P3-8 — Palette/mixer shortcut mismatch and duplicate-record redo semantics

- **Where:** `mixer.rs:315-320` advertises Ctrl+Shift+D, but no handler exists outside
  `timeline.rs:2636-2644`/`keyboard_input.rs`; `history.rs:66-73` returns early on a
  duplicate snapshot before `redo_stack.clear()`.
- **Confidence:** Verified (shortcut); Unknown reachability for the duplicate-record path
  (no normal discrete path found that records a `before` equal to the stack top while redo
  is pending; the CLAP press-only path is the closest). **Impact:** Advertised shortcut is
  dead in the Mixer view; duplicate-record semantics are unpinned. **Fix:** add the Mixer
  handler (or drop the label); decide/document duplicate-record semantics and add a history
  unit test for undo → duplicate-record → redo.

## Checked OK (evidence)

- **One drag = one step:** timeline move/trim (preview then apply), fades, piano
  create/move/resize/erase/velocity, automation point drag/bend, tempo lane drag, marker
  drag, loop drags, mixer/inspector/transport pointer drags all set `gesture_active` while
  held and suppress the release-frame discrete fallback (`main.rs:2743-2753`, test
  `main.rs:2988` passes by inspection).
- **Release-frame double-record** is guarded by `ended_gesture` before `discrete_edited`
  (`main.rs:2743-2765`).
- **Key-repeat immunity where implemented:** Delete/Backspace, marker M, quantize Q, marker
  arrows and timeline Alt+arrow nudges use `key_pressed_once`/`repeat:false`
  (`main.rs:2663-2671`; test `timeline.rs:4550-4604`). The negative cases are P1-4.
- **Undo restores engine-visible state:** `perform_undo/redo/jump` → `sync_project_to_engine`
  (`main.rs:795-868`) re-upserts tracks/routing, tempo map, signature, loop enabled/range,
  master volume/delay/reverb, a fresh `PreparedSequence` (which makes the engine forget all
  sent automation values, `graph.rs:1384-1396`), the audio clip schedule, and CLAP mounts;
  `sync_clap_plugins_to_engine` loads changed state and clears `param_cache`
  (`clap_sync.rs:221-298`); `sync_armed_track` restores the engine monitor target. Freeze/
  bounce undo has a passing test (`track_render.rs:292-366`).
- **Redo discipline:** every recorded edit (discrete, gesture-end, manual site) clears redo
  through `record_snapshot`/`end_gesture`; silent CLAP capture is the exception (P1-6).
- **Clipboard hygiene:** paste allocates fresh clip/note IDs (`clipboard.rs:219-233`) and
  keeps trimmed halves linked; return/frozen retargeting is tested (`:470-487`); group shape
  through copy/duplicate/move is tested (`:490-527`); foreign text is rejected and the
  in-app slot forgotten (`:173-181`, test `:405-415`); copy is history-neutral.
- **Automation compile semantics:** only `enabled && !points.is_empty()` lanes compile
  (`model.rs:2110-2144`), values/curves are sanitized (`:721-733`), and a sequence swap
  re-sends every active lane (`graph.rs:1384-1396`). Clearing/last-point behavior is P3-1.
- **Automation follows clips:** there are no per-clip automation lanes; track
  volume/pan/param automation is absolute by design (no code shifts points on clip edits).
  This is a design choice, not a defect; Touch/Latch/Write and thinning do not exist in this
  tree (grep-verified).
- **Async job guards that work:** track render compares the full source `Track`, tempo map
  and signature before applying (`track_render.rs:157-172`); media import re-checks
  `accepts_clips` (`media.rs:220-249`); relink re-checks the old path (`:260-291`); clip
  process drops a job when the clip itself changed (`clip_process.rs:199-201`, except the
  frozen panic P1-8 and the project/tempo gap P2-4).
- **Project replacement:** clears history/gesture/timeline/mixer/caches/media session and
  fully syncs the engine (`project_files.rs:232-265`) — correct when the user actually
  intends to replace the project; the recording-session/live-job cases are P1-3/P2-4.
- **Export/render workers** capture a project clone at launch
  (`project_files.rs:1066-1090`, `track_render.rs:111-133`, `clip_process.rs:129-168`), so
  undo cannot swap state under an export; only the clip-process result application has the
  project/tempo gap.
- **ID/selection integrity:** `Project::allocate_id` is globally monotonic
  (`model.rs:1229-1233`); paste always allocates, so undo/redo of pastes cannot collide in
  the live project; timeline selection is pruned against bounds each frame
  (`timeline.rs:3063-3078`); piano-roll selection is not pruned but stale IDs are inert until
  an ID is reused, and the common creation paths clear/reset it (noted, not raised).
- **History cap:** 100 entries, CoW shares untouched tracks (`shared.rs`, test
  `model.rs:3157`), no-op gestures/dedup are dropped (`history.rs:66-98`).

## Prior-audit re-verification (undo / clipboard / automation)

The required leads (`audit/2026-12-08/08-undo-clipboard-automation.md`, `DEEP_ANALYSIS-2026-12-08*.md`)
audit this same HEAD; two newer untracked reports (`DEEP_ANALYSIS-2026-12-08-10agents.md`,
`-10x.md`) also audit `9dbdb8e`; `DEEP_ANALYSIS-2026-12-08-10-agent.md` references
`device_chain.rs`/Touch/Latch and is therefore **Obsolete at `9dbdb8e`** (features absent).

| Prior item | Verdict at 9dbdb8e | Current evidence |
|---|---|---|
| 08 P1-1 stateless CLAP undo no-op | **Still open** | `clap_host.rs:850-863`; `clap_sync.rs:221-251`; `clap_ui.rs:727-746` |
| 08 P1-2 native GUI edits bypass history | **Still open** | `clap_sync.rs:49-57,116-119`; redo `main.rs:895-905` |
| 08 P1-3 key-repeat history flood | **Still open** | `theme.rs:2148-2171`; `piano_roll.rs:900,935`; `clap_ui.rs:653-663,727-732`; egui source confirms repeats |
| 08 P1-4 crafted clipboard overflow | **Still open** | `clipboard.rs:209,224-233,348-375`; `piano_roll.rs:1440-1443` |
| 08 P2-1 save-mid-gesture | **Still open** | `project_files.rs:308`; `main.rs:2734-2767` |
| 08 P2-2 record-start auto-arm bypass | **Still open** | `recording.rs:294-329` |
| 08 P2-3 no Touch/Write; Read overrides manual edits | **Still open** | `graph.rs:1455-1466`; `clap_ui.rs:727-746`; plus new P2-1 Off fallback |
| 08 P2-4 undo/redo during recording unguarded | **Still open (rated P1-2 here)** | `main.rs:881-936`; `recording.rs:392,452-476,673-698` |
| 08 P3-1 phantom CLAP press step | **Still open** | `clap_ui.rs:727-732` records on `param_held` |
| 08 P3-2 tap tempo 1 step/tap | **Still open** | `transport.rs:554-565` |
| 08 P3-3 stale Read + positional lane view | **Still open** | `timeline.rs:3707,3842,3872`; `timeline.rs:49-54` |
| 08 P3-4 paste status/no track clipboard | **Still open** | `timeline.rs:3150-3165`; `clipboard.rs:33-39` |
| 08 P3-5 labels misattribute compound steps | **Still open; extended** | `history.rs:160-296`; arm/monitor/frozen/project-name gaps P3-4 |
| 08 P3-6 Mixer Ctrl+Shift+D dead | **Still open** | no mixer/keyboard handler; handler only `timeline.rs:2636-2644` |
| 08 P3-7 status-bar Undo no skip | **Still open** | `status_bar.rs:132-137` vs `main.rs:2481` |
| 08 P3-8 duplicate record vs redo | **Still open/Unknown** | `history.rs:66-73`; no normal reachable no-op record found |
| 10agents “loop can re-enable mid-recording via ruler/Ctrl+L” | **Still open; broader** | direct paths `timeline.rs:3167-3181`, `piano_roll.rs:1962-1971`; new full-sync path P1-1 |
| 10agents “history labels rebuilt every frame; O(C²)” | **Still open; extended** | `main.rs:1611-1640`; `history.rs:119-296`; blob content compare P2-3 |
| 10agents “typed value boxes one undo per keystroke” | **Still open** | `mixer.rs:97-107,596-628`; `transport.rs:528-544`; `piano_roll.rs:1149-1156` |
| 10agents “history fine for realistic projects; no byte bound” | **Partly disagree** | count-bounded and tens of MB for MIDI-only; 5 MB plug-in state × 100 steps can approach ~500 MB; labels also read blobs per frame (P2-3) |
| 10agents “10x zero-duration pasted note underflows `trim_left`” | **Not reproduced / Obsolete** | `model.rs:315-326` guards `start < offset`; zero-length notes surface but do not underflow |
| 10x P0-2 clip-process freeze panic | **Still open; extra trigger** | `clip_process.rs:199,211-214`; undo of Unfreeze restores `frozen` (P1-8) |
| 10x P1-5 clip process survives project replacement | **Still open; undo/redo gap** | `clip_process.rs:199-235`; `project_files.rs:232-265` (P2-4) |
| 10agents “non-history mutations leave stale redo” | **Still open for GUI/auto-arm** | `clap_sync.rs:116-119`; `recording.rs:294-329`; the `ensure_valid_next_id` sub-claim was not reproducible (snapshots carry valid `next_id`) |
| f8258ab findings: looped/warped clips, section ops, Note FX, Sampler, Groups, Touch/Latch, stem export | **Obsolete** | features/files absent at this HEAD (grep-verified) |

## Recommended sequence

1. **Recording guards + loop override (P1-1/P1-2/P1-3):** one
   `recording.session.is_some()` predicate family in `request_project_action`, the close
   poll, `perform_undo/perform_redo/jump_history`; make full sync emit
   `SetLoopEnabled(false)` during a session; guard Ctrl+L/ruler loop edits; finish the take
   on guard-Save; always surface finish-insert failures.
2. **Clip-process safety (P1-8/P2-4):** treat missing mutable clip as stale; block Freeze or
   undo-to-frozen while `clip_process` is active; carry project generation + tempo into the
   job and reset it in `replace_project`.
3. **Plug-in state correctness (P1-5/P1-6):** host-side param persistence for stateless
   CLAP, GUI-dirty history steps, pre-redo snapshot, and a fallback value for parameter
   automation Off (P2-1/P2-2).
4. **Input/undo ergonomics (P1-4/P2-5/P3-3):** central repeat-proof shortcut path and
   text-focus-as-gesture for every `DragValue`; end the history gesture on save.
5. **Clipboard validation (P1-7/P3-6):** sanitize on decode, checked arithmetic, only resize
   when notes will be placed, error status for empty paste.
6. **History performance/memory (P2-3):** cache labels, pointer/hash-compare `state_blob`,
   add a byte budget; correct the prior overstated 1 GB estimate but keep the cap.
7. **P3 polish:** clear-points disables Read (P3-1), `(slot,param_id)` automation view
   (P3-2), label fields (P3-4), restore chase (P3-5), tap/status-bar/palette nits
   (P3-7/P3-8).

## Files read

All 60 `.rs` files under `crates/*/src` were inventoried. 55 were read end-to-end
or in full production (for `export.rs` and `piano_roll.rs` only the test tail was skimmed);
five large files were read at lens-relevant sections and are labelled so below (no file was
skipped silently). Manifests (root + 5 crates), `ci.yml`, scripts, and root docs were read.
Line counts are `wc -l`.

**daw-core (10, 6209 lines) — full:** `command.rs` 818, `file_io.rs` 76, `history.rs` 457,
`intervals.rs` 87, `lib.rs` 43, `midi.rs` 407, `model.rs` 3166, `shared.rs` 116,
`tempo.rs` 471, `time.rs` 568.

**daw-engine (14, 13019) — 10 full, 4 targeted:** `audio_edit.rs` 447, `audio_file.rs` 700,
`audio_input.rs` 483, `export.rs` 1094 (all production 1-571; test tail skimmed),
`host.rs` 288, `lib.rs` 45, `metronome.rs` 359, `midi_in.rs` 364, `sequencer.rs` 1278,
`tempo_clip.rs` 184 full.
`clap_host.rs` 3028 (state/param/role/lifecycle/param-cache sections: 450-620, 770-919,
1040-1304, 1370-1510, 1600-1660, 1950-1994; test inventory grepped), `graph.rs` 3287
(engine-command drain 1-180, 820-1509; automation/param-sent 180-480, 1000-1049; tests
1761-2260), `fx.rs` 816 (API/module inventory only — outside this lens), `synth.rs` 646
(API/NoteSource inventory only — outside this lens).

**daw-plugins (9, 2260) — full:** `chorus.rs` 107, `compressor.rs` 112, `delay.rs` 118,
`drums.rs` 357, `dsp.rs` 164, `framework.rs` 600, `keys.rs` 234, `lib.rs` 396,
`reverb.rs` 172.

**daw-ui (26, 25925) — 25 full, `theme.rs` targeted:** `app_settings.rs` 167,
`audio_settings.rs` 254, `capture.rs` 120, `clap_sync.rs` 308, `clap_ui.rs` 813,
`clipboard.rs` 542, `clip_edit.rs` 251, `clip_process.rs` 303, `command_palette.rs` 242,
`engine_commands.rs` 212, `keyboard_input.rs` 339, `main.rs` 3024, `media.rs` 310,
`midi_input.rs` 65, `mixer.rs` 1682, `piano_roll.rs` 3441 (production 1-3000; test tail
skimmed), `plugin_worker.rs` 231, `project_files.rs` 1264, `recording.rs` 986,
`status_bar.rs` 367, `tempo_lane.rs` 265, `timeline.rs` 5650, `track_inspector.rs` 674,
`track_render.rs` 368, `transport.rs` 1212 full; `theme.rs` 2835 (full Slider/ValueBox/
widgets sections 2080-2260, 1770-1960; decorative painters skimmed).

**overdaw-clap (1, 6) — full:** `lib.rs` 6.

**Manifests/docs/CI/scripts:** root `Cargo.toml`; all five crate `Cargo.toml`;
`.github/workflows/ci.yml`; `scripts/{build-overdaw-clap.ps1,build-overdaw-clap.sh,install-free-clap-plugins.ps1}`;
`plugins/README.md`; reference skill files; prior reports listed above.

## Not checked

- No DAW launch, listening pass, device run, or frame-time/profile measurement. Loop-wrap
  recording damage, Read→Off audibility, label/blob frame cost and key-repeat counts are
  code-inferred; magnitudes are `Likely`, not measured.
- No `cargo fmt/clippy/test` run by this agent (parent owns gates/shared target). Inherited
  215-pass result is stated, not re-verified.
- Third-party CLAP behaviour (whether a plug-in implements `state`, calls `mark_dirty`,
  tolerates live save/load, or has large state) is Unknown by definition.
- Feature-gated backends (`asio`, `jack`, `pipewire`, `realtime*`), macOS/Windows builds,
  and the standalone `.clap` bundle were not compiled.
- `theme.rs` decorative painters, `clap_host.rs` deep port/latency/process internals beyond
  the cited state/param/role sections, and `fx.rs`/`synth.rs` DSP internals were not read
  line-by-line; they are outside this lens and were checked only where undo/automation or
  engine-state restore touches them.
- No fuzzing of project JSON/CLIPBOARD/SMF, no disk-full/kill fault injection; clipboard and
  history failures are static traces. `Cargo.lock` and font binaries were not semantically
  audited.
