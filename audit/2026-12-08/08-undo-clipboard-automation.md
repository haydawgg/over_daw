# OverDAW Deep Audit 08 — Undo / History, Clipboard, Automation, Command System

- **Lens:** checklist 8 (`daw-deep-analysis/references/checklists.md:166-180`) — every mutating path:
  undoable? via history or bypass? redo-safe? one drag = one step? coalescing? does undo restore engine state?
- **Scope:** `daw-core/{command,history,model,shared}.rs`; every mutating path in `daw-ui`
  (`clipboard.rs`, `clip_edit.rs`, `clip_process.rs`, `engine_commands.rs`, `command_palette.rs`,
  `piano_roll.rs`, `timeline.rs`, `mixer.rs`, `track_inspector.rs`, `transport.rs`, `tempo_lane.rs`,
  `clap_ui.rs`, `clap_sync.rs`, `recording.rs`, `track_render.rs`, `media.rs`, `project_files.rs`,
  `keyboard_input.rs`, `main.rs`); automation in `daw-engine/{graph,sequencer,clap_host}.rs` and
  `daw-plugins/framework.rs` state save/load. Read-only mode.
- **Tree:** branch `polish/m3-ui-followups` @ `9dbdb8e` ("Review fixes: contain status pill width…").
  `git status` at start/end: clean except pre-existing untracked `.opencode/` and
  `DEEP_ANALYSIS-2026-12-08*.md` (not trusted, not overwritten) plus this `audit/` file.
- **Commands run:** `cargo test -p daw-core` → 56 passed. `cargo test -p daw-ui` → 67 passed
  (incl. 5 clipboard, `track_render::freeze_and_bounce…are_undoable`, automation-lane UI test).
  No fmt/clippy run (out of lens; read-only audit).
- **Files read — 60 `.rs` under `crates/*/src`** (brief said 56; actual tree has 60, discrepancy noted):
  **Deep (23):** `daw-core/{command,history,model,shared}.rs` (full);
  `daw-ui/{clipboard,clip_edit,clip_process,engine_commands,command_palette,keyboard_input,tempo_lane,
  media,clap_ui,clap_sync,track_inspector,track_render}.rs` (full);
  `daw-ui/{main,timeline,piano_roll,mixer,transport,recording,project_files}.rs` (every mutating
  section + frame-undo wiring; purely cosmetic paint code skimmed).
  **Skim (37):** all remaining `daw-core` (`lib,midi,time,tempo,intervals,file_io`), `daw-engine`
  (13 files; `graph.rs` automation/sync and `clap_host.rs` state/param sections read targeted-deep,
  rest skimmed), `daw-plugins` (9 files; `framework.rs` state section read), `daw-ui`
  (`app_settings,audio_settings,capture,midi_input,plugin_worker,status_bar,theme` — theme Slider
  widget read), `overdaw-clap/lib.rs` (full, 6 lines).
  **Docs/tomls read:** 3 reference files (`architecture-map`, `checklists`, `report-template`),
  root `Cargo.toml` + all 5 crate `Cargo.toml`s.

## Executive summary

History is a snapshot stack (`history.rs`, cap 100, CoW `Shared<Track>`) fed by one frame-capture
mechanism in `main.rs:1383-1387,2481-2493,2734-2767` plus ~12 manual `record_snapshot` sites for
out-of-frame work — most paths are correctly undoable with one step per drag. The systematic risks
are PLUGIN-STATE bypasses: plug-in GUI edits enter the project with no history step (P1-2), and
param undo only works if the plug-in implements CLAP state (P1-1); key-repeat on sliders/piano
nudges floods the 100-entry stack (P1-3); crafted clipboard text can corrupt a clip with no undo
step (P1-4). Automation is Read/Off only (no Touch/Write), clipboard carries notes/clips but not
tracks/automation. Engine restore on undo is generally thorough (`sync_project_to_engine`).

## How undo actually works (mechanism, verified)

- `UndoHistory` (`history.rs:15-156`): stacks of full `Project` snapshots, normalized
  (`playing=false, playhead_tick=0`, `298-303`), so undo/redo preserve live transport
  (`restore_preserving_transport:305-310`). `record_snapshot(before)` dedups vs stack top and clears
  redo (`66-73`); gestures coalesce via `begin_gesture/end_gesture` (`76-98`, no-op drags dropped);
  capacity 100 with `pop_front` eviction (`150-155`). Labels are diff-derived (`describe_change:160-296`).
- **Frame capture (dominant path):** at `main.rs:1383` a `frame_before` clone is taken if
  `frame_may_edit` (any non-hover input) or a rename draft is active. Editors report only two booleans
  (`gesture_active`, `discrete_edited`); `commit_frame_undo:2734` then does `begin_gesture` /
  `end_gesture` / `record_snapshot(frame_before)` (suppressed when a gesture just ended, and gated by
  `projects_differ_ignoring_runtime:2769`). One drag = one step **iff** the editor sets those flags.
- **Manual sites** (outside the frame: `logic()` polls, palette, keyboard, CLAP editor window):
  grep-verified in `media.rs:228-288`, `clip_process.rs:185-222`, `track_render.rs:188-261`,
  `recording.rs:219-221`, `project_files.rs:761-764`, `clap_ui.rs:677-731`,
  `command_palette.rs:123-208`, `keyboard_input.rs:38`, `main.rs:1286,2505`.
- **Undo/redo restore engine state** via `perform_undo/redo/jump_history` (`main.rs:881-936`):
  undo first `snapshot_clap_states_into_project()` (so redo can restore live plug-in blobs), then
  `sync_project_to_engine` (`795-868`) re-upserts tracks/routing/tempo/master, swaps sequence +
  audio schedule, and `sync_clap_plugins_to_engine` (`clap_sync.rs:167-307`) reloads changed blobs
  (`load_state`), invalidates `param_cache` when state was loaded (`296-298`), and remounts/drops
  plug-ins whose config changed. Selection is clamped, not restored (`sync_selection_bounds:537`).

## Mutating-path inventory

`Hist` = goes through `UndoHistory` (frame capture or manual record). `Und` = undoable in practice.
Engine restore noted where undo must re-apply more than the model.

| # | Action | File:line | Hist | Und | Notes |
|---|--------|-----------|------|-----|-------|
| 1 | Timeline clip drag-move (single/group, cross-track) | `timeline.rs:2032-2056` | Y (gesture) | Y | Preview-only during drag, applied on release; group via `move_clips` pre-planned (`clipboard.rs:285`) |
| 2 | Timeline clip trim L/R | `timeline.rs:2095-2113`, `clip_edit.rs:134` | Y (gesture) | Y | Applied on release only |
| 3 | Audio fade drag | `timeline.rs:2117-2164` | Y (gesture) | Y | Mutates live per frame; one step via gesture |
| 4 | Timeline double-click empty lane → new MIDI clip | `timeline.rs:1372-1382` | Y discrete | Y | |
| 5 | Timeline double-click empty lane (toolbar path) → new clip | `timeline.rs:444-451` | Y discrete | Y | |
| 6 | Clip actions menu/shortcuts: copy | `timeline.rs:3124-3139` | N (no mutation) | — | Stores clipboard only |
| 7 | Cut clips | `timeline.rs:3131-3136` | Y discrete (`mark_group_edit`) | Y | Copy+delete in one step |
| 8 | Delete clips (Del/menu) | `timeline.rs:3141-3147` | Y discrete | Y | |
| 9 | Paste clips (Ctrl+V/menu) | `timeline.rs:3149-3166`, `clipboard.rs:192` | Y discrete (`select_edited`) | Y | Fresh ids; nearest accepting track; see P1-4 for crafted-input edges |
| 10 | Duplicate clips (Ctrl+D/menu) | `timeline.rs:3182-3188`, `clipboard.rs:255` | Y discrete | Y | `paste_clips` at group end |
| 11 | Split clip at playhead (Ctrl+E) | `timeline.rs:3190-3199`, `clip_edit.rs:66` | Y discrete | Y | Right half gets fresh note ids |
| 12 | Join MIDI clips (Ctrl+J) | `timeline.rs:3201-3215`, `model.rs:1914` | Y discrete | Y | Compiled sequence preserved (model test) |
| 13 | Loop selection (Ctrl+L) | `timeline.rs:3167-3180` | Y discrete | Y | Loop region is persistent+undoable |
| 14 | Follow-tempo toggle | `timeline.rs:3218-3233` | Y discrete | Y | `set_follow_tempo` retimes; empty target still flags discrete but commit diff-gates it |
| 15 | Clip rename (inline draft) | `timeline.rs:2807-2865` | Y discrete | Y | Applied on lost-focus; `frame_before` forced while renaming (`main.rs:1384`) |
| 16 | Track rename (header/inline draft) | `timeline.rs:952-970` | Y discrete | Y | Draft string, applied on commit |
| 17 | Track rename (inspector TextEdit) | `track_inspector.rs:151-168` | Y gesture | Y | Mutates name per keystroke; `has_focus⇒gesture`, trimmed on lost focus inside same gesture |
| 18 | Track color | `timeline.rs:877-880`; `mixer.rs:341-344`; `track_inspector.rs:137-142` | Y discrete | Y | All three sites flag it |
| 19 | Track arm toggle | `timeline.rs:1057-1058`; `mixer.rs:501-502,843-845`; `track_inspector.rs:188-189,627-629` | Y discrete | Y | Via `set_track_armed` (`recording.rs:833`, single-arm invariant) |
| 20 | Track monitor toggle | `timeline.rs:1070-1071`; `mixer.rs:513-514`; `track_inspector.rs:201-202` | Y discrete | Y | |
| 21 | Mute / Alt-mute-all | `timeline.rs:1079-1081`; `mixer.rs:846-848`; `main.rs:2570 click_mute` | Y discrete | Y | Engine via `SetTrackMute` cmd + undo upsert |
| 22 | Solo / Alt-solo-only | `timeline.rs:1089-1090`; `mixer.rs:850-852`; `main.rs:2593 click_solo` | Y discrete | Y | |
| 23 | Add track (`+` button, mixer/timeline) | `timeline.rs:3500-3512`; `mixer.rs:814-817` | Y discrete | Y | `append_track` (`main.rs:2700`) + Upsert cmd |
| 24 | Add track Ctrl+T (Mixer via keyboard, Arrange via timeline toolbar) | `keyboard_input.rs:33-44`; `timeline.rs:403-422` | Y (manual record / discrete) | Y | Keyboard path records pre-state itself (`:38`) because it runs before `frame_before` |
| 25 | Add return (reverb/delay) | `main.rs:755-793 add_return`; callers `mixer.rs:821-833`, `main.rs:2462-2464`, palette | Y discrete (frame) / manual (palette) | Y | `add_return` snapshots CLAP states first (see P1-2 collateral) |
| 26 | Duplicate track | `main.rs:723-751`; callers timeline/mixer/palette | Y discrete/manual | Y | Clones clips/notes/plugins/automation with fresh ids (`model.rs:1506`); engine full sync |
| 27 | Delete track (menu) | `main.rs:2126-2164` (delete+`RemoveTrack`+CLAP sync) | Y discrete (gated on success) | Y | Refused while recording that track; last track refused in model |
| 28 | Move/reorder track (drag, menus) | `timeline.rs:1121-1149`; `mixer.rs:854-857`; `model.rs:1491` | Y discrete (gated on `move_track` bool) | Y | Applied on release |
| 29 | Marker add (M key / ruler menu / palette) | `timeline.rs:2305-2317,2645-2647`; `command_palette.rs:197-199` | Y discrete/manual | Y | |
| 30 | Marker delete / rename | `timeline.rs:2301-2303,2786-2791` | Y discrete | Y | Rename via draft |
| 31 | Marker drag-move | `timeline.rs:2419-2428` | Y gesture | Y | `move_marker` per frame, gesture coalesced |
| 32 | Loop edge drag / loop-new drag (ruler) | `timeline.rs:2360-2417`; piano ruler `piano_roll.rs:1948-1974` | Y discrete-on-release | Y | Preview only during drag; applied on release |
| 33 | Tempo lane drag / add / delete / edit-dialog | `tempo_lane.rs:159-216,220-237`; caller `timeline.rs:2199-2211` | Y discrete | Y | Applied only on `drag_stopped`/Apply; `retime_audio_for_tempo` inside same step |
| 34 | Base BPM drag/type | `transport.rs:535-544` | Y gesture/discrete | Y | Main retimes audio same frame (`main.rs:1879-1883`); undo restores bpm+clip lengths from snapshot |
| 35 | Tap tempo | `transport.rs:554-565` | Y discrete **per tap** | Y | 2–5 steps per tap sequence — see P3-2 |
| 36 | Time signature change | `transport.rs:658-663` | Y discrete | Y | Sends `SetTimeSignature`; no retime (ticks reinterpreted) |
| 37 | Loop start/end fields | `transport.rs:665-702` | Y gesture/discrete | Y | |
| 38 | Loop enable toggle | `transport.rs:447-452` | Y discrete | Y | |
| 39 | Master volume (transport/mixer sliders) | `transport.rs:729-743`; `mixer.rs:919-960` | Y gesture/discrete | Y | Undo via `SetMasterVolume` in full sync |
| 40 | Master delay/reverb toggles+sliders (mixer, palette) | `mixer.rs:978-1068`; `command_palette.rs:149-162` | Y discrete/gesture; palette manual | Y | |
| 41 | Track volume/pan faders+value boxes (mixer) | `mixer.rs:421-628` | Y gesture/discrete | Y* | *Audible only when lane Off; with Read lane it edits fallback only (see Automation trace) |
| 42 | Track volume/pan (inspector) | `track_inspector.rs:208-310` | Y gesture/discrete (`track_slider_undo`) | Y* | Same Read-lane caveat; amber/blue outline communicates fallback |
| 43 | Sends (post-fader) mixer+inspector | `mixer.rs:701-739`; `track_inspector.rs:589-620` | Y gesture/discrete | Y | `SetTrackRouting` cmd; undo via routing in full sync |
| 44 | Filter busy/enable+cutoff+resonance | `mixer.rs:637-699`; `track_inspector.rs:545-587` | Y gesture/discrete | Y | |
| 45 | Synth patch: waveform, gain, ADSR (inspector) | `track_inspector.rs:485-539` | Y gesture/discrete | Y | Engine cmds per change; undo upsert |
| 46 | Project rename (title) | `main.rs:1656-1675` | Y discrete | Y | Draft-only until commit; `frame_before` forced (`:1386`) |
| 47 | Piano: click-create note | `piano_roll.rs:1777-1787` | Y discrete | Y | |
| 48 | Piano: Alt/Drag-create note + resize drag | `piano_roll.rs:1719-1731,1800-1812` | Y gesture | Y | Note added on drag-start frame, gesture captured same frame |
| 49 | Piano: move notes drag | `piano_roll.rs:1834-1893` | Y gesture | Y | From captured initial positions |
| 50 | Piano: resize notes drag | `piano_roll.rs:1814-1832` | Y gesture | Y | |
| 51 | Piano: erase-tool sweep | `piano_roll.rs:1578-1603,320,973-980` | Y gesture | Y | Correctly ONE step per sweep (Erasing ∈ gesture set; discrete only on release frame, suppressed) |
| 52 | Piano: velocity drag (EditingVelocity) | `piano_roll.rs:2442-2491` | Y gesture | Y | Discrete only for pure click |
| 53 | Piano: velocity line (Shift+drag release ramp) | `piano_roll.rs:2416-2440` | Y discrete-on-release | Y | Applied only on release frame |
| 54 | Piano: arrow-key nudge (pitch/time) | `piano_roll.rs:891-935` | Y discrete **per key event incl. repeat** | Y | **P1-3**: `consume_key` includes repeats (egui 0.38 `input_state/mod.rs:735`) |
| 55 | Piano: note-editor DragValues (pitch/start/len/vel) | `piano_roll.rs:1056-1180` | Y gesture+discrete | Y | Typing-commit grouping: Likely one step per commit; no text-focus gesture guard (cf. `main.rs:2723`) — Unknown |
| 56 | Piano: quantize / legato / humanize / transpose / clear | `piano_roll.rs:526-630,1310-1387` | Y discrete (gated on changed>0) | Y | |
| 57 | Piano: copy/cut notes | `piano_roll.rs:1293-1308` | Cut Y discrete; Copy N/A | Y | Via `delete_selected:1461` |
| 58 | Piano: paste/duplicate notes | `piano_roll.rs:1389-1459`; `clipboard.rs:338 paste_notes` | Y discrete | Y | Grows clip to bar if needed; crafted-input flaw P1-4 |
| 59 | Piano: delete notes (Del/menu/editor) | `piano_roll.rs:1182-1186,1461-1472,1562-1575` | Y discrete | Y | Also removes trimmed heads (`model.rs:1854`) |
| 60 | Audio clip gain slider (editor strip) | `main.rs:2233-2253` | Y gesture/discrete | Y | `set_audio_clip_gain` clamps 0..=2 |
| 61 | Audio clip delete (editor strip) | `main.rs:2319-2323` | Y discrete | Y | |
| 62 | New clip button (empty state) | `main.rs:2348-2370` | Y discrete (diff-gated) | Y | Return/frozen target silently no-ops (no status) |
| 63 | Drop-file audio import onto lane | `media.rs:147-162,220-258` | Y manual (poll) | Y | Async decode; records `before` at poll time, ends active gesture first |
| 64 | Import audio (menu/dialog, at playhead) | `media.rs:133-145` | Y manual (poll, as #63) | Y | |
| 65 | Import MIDI (dialog/drop) | `project_files.rs:757-781`; `model.rs:1550` | Y manual (guarded) | Y | One step for all imported tracks+tempo adoption; full restore if 0 tracks (tempo retime rolled back, `775`) |
| 66 | Relink missing audio | `media.rs:260-293` | Y manual (poll) | Y | Rewrites all clips incl. frozen with old path, one step |
| 67 | Record MIDI finish (transport/palette/Space/capture) | `recording.rs:452-476`; callers `main.rs:1895-1902,2503-2507`, `command_palette.rs:134-139`, `main.rs:1282-1288` | Y frame-discrete or manual | Y | Syncs sequence inside finish; callers record exactly once |
| 68 | Record audio finish | `recording.rs:617-721` | Y (as #67) | Y | WAV written before clip added; orphaned file if track rejects clip (see P2-4) |
| 69 | Recording start auto-arm / disarm return+frozen | `recording.rs:288-329` | **N** | **N** | **P2-2**: direct `track.armed=` with no record/dirty update in any caller |
| 70 | Count-in cancel (no notes) | `recording.rs:411-419` | N (no project change) | — | Correct: creates nothing |
| 71 | Freeze / Bounce to audio | `track_render.rs:201-263` (poll applies; request at `:73`) | Y manual (poll) | Y | Stale-source guard (`:157`); undo tested (`:292` test pass) |
| 72 | Unfreeze | `track_render.rs:74-85` | Y via caller discrete (`main.rs:2117`, `track_inspector.rs:74`) | Y | `request_track_render` returns true only when frozen clip existed |
| 73 | Clip process reverse/normalize/pitch | `clip_process.rs:119-235` | Y manual (poll, one step for batch) | Y | Stale-clip guard (`:199`); renders new WAV, undo swaps `file_path` back |
| 74 | CLAP rack: add/replace/bypass effects | `clap_ui.rs:127-402` | Y discrete via inspector return (`track_inspector.rs:665`) | Y | Drain/restore-each-frame is net-zero when untouched (test `clap_ui.rs:783`) |
| 75 | CLAP rack: remove/move insert | `clap_ui.rs:404-447` | Y discrete (as #74) | Y | `snapshot_clap_states` first; `remap_param_slots` keeps lanes with plug-ins |
| 76 | CLAP instrument swap (inspector picker) | `track_inspector.rs:385-397` | Y discrete | Y* | Drops slot-0 lanes on id change; old plug-in live state only as good as last snapshot (P1-2 collateral) |
| 77 | CLAP instrument bypass (inspector) | `track_inspector.rs:410-423` | Y discrete | Y | |
| 78 | CLAP editor window: bypass switch | `clap_ui.rs:563-568,677-687` | Y manual (reconstructed `before`) | Y | Window draws after frame commit, so self-records — correct but fragile pattern |
| 79 | CLAP editor: param slider drag | `clap_ui.rs:641-746` | Y manual-at-drag-start | **Conditional** | **P1-1** (stateless plug-ins), **P3-1** (press-no-move phantom step) |
| 80 | CLAP editor: param checkbox (stepped 0/1) | `clap_ui.rs:626-640` | Y manual (`edited_params`) | Conditional | One step; `param_held` not set but non-empty edits trigger record |
| 81 | CLAP editor: automate button (create/show lane) | `clap_ui.rs:610-622,688-726` | Y manual if lane added | Y | Existing lane → view-only, no step (correct); MAX_PARAM_LANES refused with status |
| 82 | Plug-in GUI window param/state changes | `clap_sync.rs:45-119` (`take_state_dirty`→`snapshot_clap_states_into_project`+dirty) | **N** | **N (own step)** | **P1-2**: blob captured silently; bundled into adjacent undo/redo, mislabels history |
| 83 | Slider arrow-key steps (all theme sliders: mixer/inspector/transport/CLAP editor) | `theme.rs:2148-2171` | Y discrete **per press incl. key-repeat** | Y | **P1-3**: `consume_key` includes repeats; floods/evicts 100-cap stack |
| 84 | Automation lane: click/drag-add point, drag point, Alt-bend | `timeline.rs:3701-3832` | Y gesture (drag) / discrete (click) | Y | Drag = one step; click-add on empty lane also sets Read (`3736,3755`) |
| 85 | Automation lane: Read/Off chip + menu checkbox | `timeline.rs:3674-3678,3857-3863` | Y discrete | Y | Sequence resync forgets sent params (`graph.rs:1395`) |
| 86 | Automation lane: delete point (dbl-click/menu), straighten, clear lane | `timeline.rs:3702-3709,3841-3874` | Y discrete | Y | Clear/delete-last leaves `enabled=true` stale — P3-3 |
| 87 | Automation lane: remove plug-in lane | `timeline.rs:3890-3902` | Y discrete | Y | View falls back to Volume |
| 88 | Automation: show/hide/cycle lane (chip name, A button, menus) | `timeline.rs:3670-3672,1102-1111` | N (view state only) | — | Correct: `automation_view` is UI state; but index-based — P3-3 |
| 89 | Command palette: master toggles, add track/return/marker/clip, vol-automation toggle, duplicate | `command_palette.rs:149-212` | Y manual (guarded `project != before`) | Y | Same helpers as direct UI; runs pre-`frame_before` so self-records |
| 90 | Command palette: stop/record-finish | `command_palette.rs:122-143` | Y manual if finish ok | Y | Mirrors `main.rs:1895-1912` |
| 91 | Command palette: play/undo/redo/open/save/import/export/view toggles | `command_palette.rs:121,226-238` | Same helpers as buttons/keys | Y | Parity checked — see Clipboard/Palette trace; shortcut-label gaps P3-6 |
| 92 | Save (Ctrl+S/menu/palette) | `project_files.rs:267-322` | N (not an edit; snapshots CLAP blobs `:276`) | — | **P2-1**: clears `gesture_in_progress` without ending history gesture |
| 93 | New/Open/Demo/Recover (project replace) | `project_files.rs:197-265,580-602` | N/A (history cleared `:241`) | N (by design) | Resets timeline/mixer/cache/media session, syncs engine; selection reset — checked OK |
| 94 | Engine restart (device/backend change) | `main.rs:615-689 start_audio_device` | N (snapshots CLAP `:620`, `playing=false` runtime) | — | Runtime-only fields normalized out of history |
| 95 | Undo/Redo/History jump (keys/menu/toolbar/palette/status) | `main.rs:881-936`; status `status_bar.rs:132-137` | — | — | Status-bar path lacks `skip_frame_undo` — P3-7 |
| 96 | Capture scenarios (dev env-gated) | `main.rs:340-513` | **N** | N | Direct mutations after `replace_project` clears history; dev-only (`OVERDAW_CAPTURE`), process exits — not user-facing |
| 97 | Playhead/seek/playing/telemetry writes | `transport.rs:116-215` | N (runtime, normalized) | — | Correctly excluded from snapshots and dirty checks |
| 98 | Metronome/count-in/record-mode settings | `transport.rs` via `main.rs:1887-1894`; palette `:145-148` | N (app settings) | — | Persisted via `save_settings` (palette relies on idle autosave `main.rs:1322`) |

Rows 3, 41–43, 54, 79, 83 are the grouping defects; rows 69, 82 are the outright bypasses;
row 58 is the only undoable-but-unsafe-under-crafted-input path.

## Clipboard trace

**Storage/lifetime.** Two slots (`clipboard.rs:118-131`): OS clipboard as `HEADER + JSON`
(`"OverDAW clipboard v2\n"`, `:14,44-55`) via `ctx.copy_text`, and an egui temp-data in-app slot
(`insert_temp`) for menu Paste. Temp data lives for the `Context` lifetime (app session), survives
project replace (cross-project paste works), and is explicitly forgotten when a foreign-text
`Paste` event is seen (`:173-181`) so menu state agrees with Ctrl+V. `ClipboardItem` has exactly
two variants — `Notes(Vec<MidiNote>)` and `Clips(Vec<CopiedClip>)` (`:33-39`): **no track copy and
no automation copy exist** (P3-5). Track duplication (`duplicate_track`) is the only whole-track
copy and it is in-place, not clipboard-mediated.

**Copy.** `from_clips:58-93` rebases to (top track index, earliest start), sets audio
`duration_secs` when absent (`:70-75`) so cross-tempo paste preserves seconds; `from_notes:96-115`
rebases to earliest note, drops `trimmed_notes` heads (visible notes are the musical content).
Copy never records history and never clears redo (correct). Cut = store + delete in the same
discrete step (rows 7, 57).

**Paste clips.** `paste_clips:192-239`: target must exist and non-frozen (top frozen → empty);
each row clamped to last track then retargeted to nearest `accepts_clips()` track (return/frozen
skipped, `:208-215`); start via `saturating_add` (`:216`); fresh clip ids, `reassign_note_ids`
keeps trimmed halves linked (`:222`); audio `retime` same-tempo (preserves `duration_secs`).
Undoable as one discrete step; engine resync picks up pasted clips (sequence/audio dirty flags).
Gaps: (a) if every track rejects, returns empty and timeline still announces
“Pasted 0 clips…” (P3-5); (b) pushed clips are **not sanitized** (length/fades/gain as decoded) —
only reachable with crafted clipboard text (P1-4 family).

**Paste notes.** `paste_notes:338-376`: grows clip to next bar if notes overrun
(`end.div_ceil(bar) * bar`, plain `*` at `:356`), then `add_note` (which sanitizes
pitch/velocity/duration, `model.rs:1767-1770`) with `checked_add` per note (`:364`). Anchor is
the snapped playhead inside the clip else clip start (`piano_roll.rs:2660-2665`); duplicate-notes
offsets by snapped span (`:1403-1416`). The resize happens **before** the checked adds, so the
overflow path can shrink/grow the clip and then place nothing — with no discrete flag set by the
caller because `place_notes` returns early on empty ids (`piano_roll.rs:1441-1443`). P1-4.

**Undo interaction.** Clipboard content is id-carrying but paste always allocates fresh ids, so
undo (which rolls back `next_id`) cannot collide in the live project: re-pasting after undo reuses
ids only after the redo entry holding them is discarded by the new `record_snapshot`. Redo of a
paste restores the exact pasted ids from the snapshot. No orphan-id issue found.

## Automation trace

**Model.** `AutomationLane { enabled, points }` (`model.rs:679-734`); active iff
`enabled && !points.is_empty()` (`is_active:689`). Volume/pan lanes are per-track; plug-in lanes
are `ParamLane { slot, param_id, name, min, max, stepped, lane }` with **normalized** points
(`752-770`), max 8/track (`MAX_PARAM_LANES`). There are exactly two modes — Read (enabled) and
Off — **no Touch/Latch/Write anywhere** (grep-verified; the only “latch” in tree is the meter clip flag).

**Engine path.** `compile_sequence` (`model.rs:2110-2145`) emits only active lanes into
`SequenceData.automation`; `graph.rs:390-451 apply_automation` writes vol/pan over faders and
queues param values (deduped via `param_sent` cache, forgotten on sequence swap `1395` and on
hand-edited `SetParam` `1464-1465` — i.e. “the lane wins again”). Undo/redo recompile via full sync,
so lane state, points, and engine sent-cache all restore together. **Checked OK.**

**Editing.** Timeline lane (`timeline.rs:3610-3939`): chip toggles Read/Off (discrete), name cycles
lanes (view-only), click adds (auto-enables only if lane was empty, `:3736,3755`), drag moves
(gesture = 1 step), Alt+drag bends curve (gesture), dbl-click/menu deletes, menu clears points,
straightens, toggles Read. Every mutation sets `sequence_dirty` (+discrete/gesture), and main
resyncs the sequence the same frame. Param lanes are created from the CLAP editor’s automate
button with one point at tick 0 (`clap_ui.rs:611-622`) and follow their plug-in through FX-chain
remove/move/replace (`remap_param_slots`, `model.rs:646`; rack retain `clap_ui.rs:398-402`;
inspector instrument swap drops slot-0 lanes `track_inspector.rs:389-393`). Sanitization on load
drops lanes for missing slots/dupes and truncates to 8 (`model.rs:1120-1141`).

**Semantic gaps.**
1. **No write/touch:** dragging a mixer/inspector fader or a CLAP param slider during playback
   never writes points and never switches the lane Off. For vol/pan the tooltips honestly say
   “switch the lane to Off…/fallback value” (`mixer.rs:412,553`); for CLAP params the editor
   slider has no such warning and the lane re-asserts within a chunk (P2-3).
2. **Stale Read:** clearing points or deleting the last point leaves `enabled=true`
   (`timeline.rs:3872,3707,3842` never touch `enabled`); `is_active()` hides it from the engine
   and the A-button, but the lane chip still renders “Read” selected. P3-3.
3. **View index vs undo:** `automation_view: HashMap<track, AutoParam::Plugin(u8)>` is a positional
   index into `param_automation` (`timeline.rs:49-54`) stored outside the project, so undo/redo of
   a chain edit or lane creation can silently retarget the visible lane to a different parameter
   (out-of-range is handled by `exists()` `3623`; wrong-but-in-range is not). P3-3.
4. No thinning exists (`thin_automation_points` absent — grep); points are only user-placed, so
   no curve-stepping risk. Automation does not “follow clips” by design (track-automation in
   absolute ticks); clip move/trim/delete never touches lanes — consistent with compile tests.

## Findings

### P1 — Make plug-in param undo work for plug-ins without CLAP state (or refuse to record it)

- **Where:** `crates/daw-engine/src/clap_host.rs:850-855` (`save_state` → `Ok(vec![])` when no state ext);
  `crates/daw-ui/src/clap_sync.rs:142-152` (empty blob = no change recorded);
  `crates/daw-ui/src/clap_sync.rs:221-251` (equal blobs ⇒ no `load_state`, no cache invalidation);
  `crates/daw-ui/src/clap_ui.rs:727-746` (records step + sends `SetParam` regardless).
- **Confidence:** Verified (code path; conditional on the plug-in lacking the `state` extension —
  built-ins implement it, `daw-plugins/src/framework.rs:375-410`, and work).
- **Reachable path:** open Parameters… for a third-party CLAP without state, drag any slider
  (step recorded, status/undo-label say “Plug-in: …”), press Ctrl+Z.
- **Impact:** Undo (and redo) are silent no-ops: engine keeps the dragged value, `param_cache`
  stays stale so the slider also shows the wrong value, project save likewise loses the param.
  User believes the edit was reverted; it was not.
- **Fix direction:** track per-instance `supports_state`; when unsupported, either (a) snapshot all
  param values (`list_params`) into the history step’s config side-channel and replay via
  `SetParam` on undo/redo + invalidate cache, or (b) don’t record a step and warn “this plug-in
  doesn’t save state; parameter edits can’t be undone/saved”. Proof: unit test with a fake/instrument
  whose `save_state` returns empty asserting undo restores value (option a) or records nothing (b).

### P1 — Plug-in GUI-window edits bypass history entirely

- **Where:** `crates/daw-ui/src/clap_sync.rs:49-119` (`take_state_dirty` → snapshot blobs into
  project + `update_dirty_state`, no `record_snapshot`, no redo clear); redo side
  `crates/daw-ui/src/main.rs:895-905` (no pre-redo snapshot, unlike undo `:883`).
- **Confidence:** Verified.
- **Reachable path:** open a plug-in’s own editor window, turn a knob (plug-in calls `mark_dirty`
  or params-applied fires, `clap_host.rs:594-597,895-901`), then Ctrl+Z / Edit ▸ History.
- **Impact:** The tweak has no undo step of its own. Ctrl+Z undoes the previous *unrelated* edit
  (tweak is captured into that step’s redo entry, so it is recoverable only by redoing that step);
  History labels misattribute the blob diff to that step (`history.rs:289`); a subsequent redo
  overwrites the tweak in the engine (preserved only in the pushed undo entry). Same silent-capture
  occurs on save (`project_files.rs:276`) and engine restart (`main.rs:620`).
- **Fix direction:** in `service_clap_instances`, when a *pre-existing* recorded state differs from
  the newly snapshotted blobs and no param gesture is active, push a discrete step (snapshot before
  writing blobs; clear redo) — or explicitly coalesce GUI tweaks into a gesture while the editor
  window is interacted with. Mirror the snapshot in `perform_redo`/`jump_history(+)`.
  Proof: headless test driving `snapshot_clap_states_into_project` with a changed blob asserting
  `undo_len` increments by 1 and redo clears; GUI-knob manual scenario.

### P1 — Key-repeat floods undo history (sliders + piano nudges)

- **Where:** `crates/daw-ui/src/theme.rs:2148-2171` (focused Slider: `consume_key` arrows, no
  repeat filter — egui 0.38 documents `consume_key` “Includes key-repeat events”,
  `input_state/mod.rs:735`); consumers via `track_continuous_undo` (`mixer.rs:97-107`),
  `track_slider_undo` (`main.rs:2717-2729`, text-focus guard doesn’t cover slider focus),
  CLAP editor (`clap_ui.rs:653-663,727-732`); piano nudge `crates/daw-ui/src/piano_roll.rs:900`
  (`consume_key` at `:900`, discrete at `:935`).
- **Confidence:** Verified mechanism (egui source read locally); step counts not runtime-measured.
- **Reachable path:** click a fader/slider (focus retained), hold ←/→; or select notes in piano
  roll and hold an arrow. Contrast timeline (correct): `key_pressed_once` requires `repeat:false`
  (`main.rs:2663-2671`), and there is a regression test `held_delete_repeat_removes_only_one_clip`.
- **Impact:** One hold = dozens of discrete steps (each repeat frame records; CLAP editor also
  re-snapshots plug-in state each time), evicting real edits from the 100-entry stack
  (`history.rs:150-155`) and making “undo the tempo change” unreachable after a 3-second hold.
- **Fix direction:** gate arrow stepping/nudging on `!repeat` like `key_pressed_once`, or treat
  focused-slider arrow holds as a gesture (begin on first `changed` while focused, end on
  blur/release). Proof: egui-frame test feeding two `repeat:true` ArrowRight events asserting
  `undo_len` grows by ≤1 (model after `held_delete_repeat…` test); same for piano nudge and one
  mixer slider.

### P1 — Crafted clipboard paste can resize a clip with no undo step (and overflow-panic in debug)

- **Where:** `crates/daw-ui/src/clipboard.rs:52-55` (decode = header + raw JSON, no validation),
  `:348-375` (`saturating_add` end, then `end.div_ceil(bar) * bar` with plain `*` at `:356`,
  resize **before** `checked_add` filtering at `:364`); caller early-return
  `crates/daw-ui/src/piano_roll.rs:1440-1443` (empty ids ⇒ no discrete/sequence flags).
- **Confidence:** Verified (code arithmetic).
- **Reachable path:** Ctrl+V any text starting `OverDAW clipboard v2\n` + JSON `Notes` with huge
  `start_tick` (attacker-crafted or a hostile app overwriting the clipboard; normal in-app copies
  cannot produce it). Paste clips analog: unsanitized clip pushed directly (`clipboard.rs:224`).
- **Impact:** Debug: `*` overflow panic crashes the UI thread. Release: wrap-around bar length
  shrinks/extends the clip, all notes then fail `checked_add`, caller records **no undo step and
  no engine sync** — silent, unrecoverable clip corruption (the resize is in no snapshot diff gate
  because flags were never set).
- **Fix direction:** validate on decode (sanitize like `Project::sanitized`: clamp ticks/durations,
  drop out-of-range notes), use `saturating_mul`, compute placement with `checked_add` **before**
  resizing, and only resize when ≥1 note will be placed. Proof: clipboard unit tests with
  `u64::MAX` ticks asserting no panic, clip length unchanged, no undo entry.

### P2 — Saving mid-gesture can strand the history gesture snapshot

- **Where:** `crates/daw-ui/src/project_files.rs:308` (`gesture_in_progress = false` in
  `finish_save`, no `history.end_gesture`); flag lifecycle `main.rs:2734-2767`; Ctrl+S path
  `keyboard_input.rs:56-58,137-139` (runs before editors in that frame).
- **Confidence:** Likely (needs Ctrl+S batched into the pointer-release frame of a drag).
- **Reachable path:** drag a slider/fader, release it in the same egui frame that Ctrl+S is processed.
- **Impact:** `commit_frame_undo` sees `ended_gesture=false`, so `history.gesture_start` stays
  stale forever (until next undo/clear). The *next* gesture’s `begin_gesture` is ignored
  (`history.rs:76-79`) and its `end_gesture` pushes the stale pre-first-drag snapshot: one undo
  silently reverts two gestures, mislabeled.
- **Fix direction:** in `finish_save`, call `history.end_gesture(&project)` (and only then clear the
  app flag) or re-derive the flag from history state; audit other flag resets (`main.rs:886,898,923`
  are safe — `history.undo/redo` clears `gesture_start`). Proof: unit test around
  `commit_frame_undo` simulating flag cleared mid-gesture (pattern exists at `main.rs:2988`).

### P2 — Recording start auto-arm/disarm bypasses history and dirty tracking

- **Where:** `crates/daw-ui/src/recording.rs:294-329` (direct `track.armed =` at `:297,310,325`);
  callers set no discrete flag: `main.rs:1901`, `command_palette.rs:141`, capture `main.rs:445`.
  (Contrast explicit arm buttons, inventory #19, which are undoable.)
- **Confidence:** Verified.
- **Reachable path:** press Record with nothing armed (active track auto-armed), abort count-in,
  close the app. Or select a return/frozen track and press Record (silently disarmed).
- **Impact:** `armed` changes with no undo step, no redo clear, and `is_dirty` not recomputed
  (frame commit sees no discrete/gesture), so the close guard can miss a genuinely dirty project;
  the arm change is then lost on reopen without any prompt. Next recorded edit’s snapshot silently
  absorbs the arm change (same bundling as P1-2).
- **Fix direction:** make `start_recording` return whether it changed `armed` and have callers
  record/`frame_discrete_edited` (or record inside `start_recording` when called outside a frame);
  always `update_dirty_state` after auto-arm. Proof: test `start_recording` with no armed track
  asserting one undo step + dirty.

### P2 — Automation has no Touch/Write: Read lanes silently override manual edits

- **Where:** no write mode exists (`model.rs:679-690` binary `enabled`); fader edits while Read
  change only fallback (`mixer.rs:544-628`, `track_inspector.rs:209-310`, honestly tooltip’d);
  CLAP param edits while lane is Read queue `SetParam` then engine forgets sent-cache so lane
  re-wins (`graph.rs:1455-1466`, comment “the lane wins again”); CLAP editor gives no Read warning
  on the slider (`clap_ui.rs:595-663` only annotates the automate button).
- **Confidence:** Verified (design as coded).
- **Reachable path:** playback with a cutoff lane in Read; drag Cutoff in Parameters… (or ride the
  GUI knob). Value snaps back within ~a chunk; during stop it appears to “work” then jumps on play.
- **Impact:** Lost/illusory edits; undoing the param drag (P1-1 machinery) also appears broken
  because the lane immediately re-applies. Users cannot capture a performance into the lane at all.
- **Fix direction:** minimum viable honesty: while a param/volume/pan lane is Read-active, disable
  or badge the manual control (“automated — switch lane Off”, mirroring mixer tooltips) in the CLAP
  editor; proper fix is Touch/Write modes writing points at playhead during playback (thinned,
  one gesture per take). Proof: engine test that hand-set param is overridden next chunk (exists
  implicitly `graph.rs:2214`), plus UI test that editor slider is disabled/badged when lane active.

### P2 — Undo/redo during an active recording session is unguarded

- **Where:** `main.rs:881-936` (no recording check); session consumption
  `recording.rs:401-476` (MIDI `add_clip` may fail) and `:690-698` (audio take: WAV already
  written at `:673`, `add_audio_clip` failure returns `false` with no status).
- **Confidence:** Likely (code-verified failure branch; needs undo-to-state where target track is
  frozen/return/deleted mid-take — e.g. undoing an unfreeze or track-delete, then finishing).
- **Reachable path:** record a take, press Ctrl+Z (or History-jump) to a state where the target
  track is frozen/absent, stop recording.
- **Impact:** Take is silently dropped (MIDI: notes lost; audio: orphan WAV on disk, no message,
  clip never appears). Also seek is guarded during recording (`main.rs:2167`) but undo is not —
  inconsistent.
- **Fix direction:** block undo/redo/history-jump while `recording.session.is_some()` (with status),
  mirroring seek/delete guards; and surface `add_clip/add_audio_clip` failure in finish paths.
  Proof: unit test undo during session asserting session/project unchanged + status.

### P3-1 — Clicking a CLAP param slider without moving creates a phantom undo step (and clears redo)

- **Where:** `crates/daw-ui/src/clap_ui.rs:727-732` (records on `param_held` alone).
- **Confidence:** Verified. **Impact:** press+release with no value change pushes a duplicate-of-current
  snapshot (label “Edit Project”), clears redo; user must undo twice to reach the real previous edit.
  Fix: only record when `edited_params` non-empty that frame or blob actually differs after snapshot;
  proof: frame test press/release asserting `undo_len` unchanged. (Checkbox path unaffected.)

### P3-2 — Tap-tempo records one step per tap

- **Where:** `transport.rs:554-565`. **Confidence:** Verified.
  **Impact:** a 4-tap tempo set = up to 3–4 undo steps (each fires `discrete_edited`), label
  “Change Tempo” ×N; undoing once lands on an intermediate tap value. Fix: coalesce taps within
  ~2 s into one manual step (record pre-tap-sequence BPM on first effective tap). Proof: transport
  test with synthetic tap times asserting single step after sequence.

### P3-3 — (grouped with P2-3 evidence) Automation stale-Read + positional lane view after undo

- **Where:** clear/delete-last-point `timeline.rs:3707,3842,3872` (never clears `enabled`);
  view state `timeline.rs:49-54,3623-3626`; creation `clap_ui.rs:703-705`.
- **Confidence:** Verified. **Impact:** chip shows Read with zero points; after undo of a chain
  move/lane creation the lane pane can silently show a different parameter (in-range index).
  Fix: clearing points also `enabled=false` (or render chip from `is_active()`), and store the
  viewed lane by `(slot,param_id)` instead of index, resolving on draw. Proof: lane UI test
  (extend `timeline.rs:5423` test) asserting chip state after clear + after undo of lane creation.

### P3-4 — Clipboard edges: empty-paste status, no track/automation clipboard

- **Where:** `timeline.rs:3159-3165` (status from `pasted` even when empty; `clips_label` of []
  ⇒ “0 clips”); variants `clipboard.rs:34-39`.
- **Confidence:** Verified. **Impact:** misleading “Pasted 0 clips” (all tracks frozen/return);
  feature gap: tracks/automation cannot be copied between tracks/projects (only in-place
  duplicate). Fix: status-error when `pasted.is_empty()`; optionally `ClipboardItem::Track(Track)`
  reusing `duplicate_track`’s fresh-id logic. Proof: extend `clipboard.rs` tests (all-frozen paste).

### P3-5 — History labels misattribute multi-change and silent-blob steps

- **Where:** `history.rs:160-296` (project label trumps track changes `:195-197`; marker label
  trumps all `:168-171`; clip-count trumps note edits `:220-222`; blob-only diff ⇒ “Plug-in:” `:289`).
- **Confidence:** Verified by reading `describe_change`. **Impact:** Edit ▸ History / toolbar tips
  (`main.rs:1611-1640`) show the wrong name whenever a step bundles changes (e.g. GUI tweak absorbed
  into a volume step reads “Plug-in:” or vice versa; BPM+retime reads only “Change Tempo” — the
  latter is arguably right). Fix: join top-2 labels (“Change Tempo + Clip Gain”) and treat
  blob-only diffs explicitly. Proof: extend `history_labels_describe_each_step_in_order` test.

### P3-6 — Command-palette parity/completeness gaps (actions themselves are correctly wired)

- **Where:** `command_palette.rs:16-47,120-240`; dead shortcut `mixer.rs:318` (labelled
  Ctrl+Shift+D, handler only in timeline `timeline.rs:2636-2644` — in Mixer tab the key does
  nothing; palette action itself works in both tabs via `duplicate_track`).
- **Confidence:** Verified (grep: no `Key::D` consume in `mixer.rs`/`keyboard_input.rs`).
  **Impact:** advertised shortcut dead in the Mixer view; palette also cannot delete/cut/paste,
  duplicate clips, freeze, or process clips (direct UI can) — and “Record MIDI” actually records
  audio when Record-Audio mode is on (`recording.rs:330`). Fix: add Mixer-tab Ctrl+Shift+D handler
  (or drop the label), rename palette item dynamically, consider palette entries for
  delete/duplicate-clip. Proof: mixer frame test with Ctrl+Shift+D event.

### P3-7 — Status-bar Undo button doesn’t suppress frame-undo commit

- **Where:** `status_bar.rs:132-137` vs menubar/toolbar paths setting `skip_frame_undo=true`
  (`main.rs:1508,1520,1629,1651`); status bar draws at `main.rs:1920`, before commit at `:2481`.
- **Confidence:** Likely (needs a discrete edit batched in the same frame as the status-bar click).
  **Impact:** `commit_frame_undo` could record the pre-undo `frame_before`, clearing the redo just
  created by that undo. Fix: return a flag from `draw_status_bar` (or set a `skip` field) like other
  undo entry points. Proof: frame test clicking status Undo + simultaneous discrete edit asserting
  redo survives.

### P3-8 — `record_snapshot` duplicate-suppression doesn’t clear redo (Unknown reachability)

- **Where:** `history.rs:66-73` (early return before `redo_stack.clear()`).
- **Confidence:** Unknown — no normal discrete path found that records a `before` equal to stack top
  while redo is pending (frame commit diff-gates first); the CLAP press path (P3-1) is the closest
  candidate. Listed for completeness; fix is one line (clear redo even on duplicate) if intended —
  but verify semantics first: a truly duplicate record means “no new edit”, and clearing redo would
  then be wrong if the edit was a no-op. Proof/teardown: add a history unit test for
  undo→record-same-before→redo behavior documenting the chosen semantics.

## Checked OK (evidence)

- **One drag = one step** for timeline move/trim (preview-then-apply), fades, piano
  create/move/resize/erase-sweep/velocity, automation point drag/bend, tempo-lane drag,
  marker drag, loop drags, all mixer/inspector/transport sliders (pointer drags). Release-frame
  double-record guarded (`main.rs:2743-2753`, test `:2988` passes).
- **Key-repeat immunity** where editors use `key_pressed_once`: delete, marker-M, quantize-Q,
  timeline Alt+arrow clip moves (no repeat; test `held_delete_repeat_removes_only_one_clip` passes).
- **Undo restores engine, not just model:** full sync on undo/redo (`main.rs:795-868`): tracks,
  routing, tempo map, time sig, loop, master fx, sequence (incl. automation lanes, sent-cache
  forgotten `graph.rs:1395`), audio schedule, CLAP mounts/`load_state`/bypass + `param_cache`
  invalidation (`clap_sync.rs:296-298`). Freeze/bounce undo has a passing test (`track_render.rs:292`).
- **Redo-stack discipline:** new recorded edits clear redo (discrete, gesture-end, manual sites);
  silent snapshots that *shouldn’t* clear redo (CLAP capture) are the P1-2 exception, not the norm.
- **Clipboard hygiene:** fresh ids on paste (notes+clips, trimmed halves linked), return/frozen
  retargeting tested (`clipboard.rs:470`), shape-preserving group paste/duplicate/move tested
  (`:491`), foreign-text rejection tested (`:405`); copy is history-neutral.
- **Automation link integrity:** param lanes follow plug-ins on remove/move/replace and drop on
  instrument swap; sanitized on load (`model.rs:1120-1141`, test `:3011` passes); undo of lane
  edits resyncs sequence same-frame.
- **Project replace:** history cleared, gesture cleared, timeline/mixer/cache/media-session/clip
  process state reset, engine fully resynced (`project_files.rs:232-265`) — no stale undo across projects.
- **Async apply guards:** clip-process/track-render/media polls re-validate the target
  (clip equality `clip_process.rs:199`, track+tempo equality `track_render.rs:157` — tweaks during
  render correctly abort), import-MIDI rolls back fully on zero tracks.
- **CoW snapshots:** `Shared<Track>` keeps 100-entry history cheap for untouched tracks
  (`shared.rs`, test `model.rs:3157`); mixer pan edits a copy to avoid unsharing on draw
  (`mixer.rs:422`).

## Not checked

- Runtime/ear verification: no DAW launched — slider-arrow repeat *counts*, CLAP GUI knob
  `mark_dirty` frequency per plug-in, and automation override audibility during playback are
  code-inferred (P1-3 mechanism is egui-source-verified, counts are not measured).
- `daw-engine`/`daw-plugins` internals beyond automation/state surfaces (graph dispatch,
  sequencer chasing, export) — other lenses own those; only their undo-relevant contracts were read.
- Theme.widget internals beyond `Slider` (`theme.rs:2115-2224`) and `param`/`param_with_reset`
  callers were verified at call sites via `track_slider_undo`; DragValue internal keyboard-repeat
  behavior inside egui was not source-checked (P3-1-adjacent note-editor typing grouping = Unknown).
- Feature-gated/platform code (ASIO/JACK/PipeWire paths in `audio_settings`/`host`) beyond the
  shared `start_audio_device` snapshot point.
- Perf of per-frame `frame_before` clones / `undo_labels` diffing — noted only where it interacts
  with correctness (history eviction).

## Tests to add (per bypass/gap above)

| Finding | Test |
|---|---|
| P1-1 stateless CLAP undo | daw-ui test: press/drag param on instance with empty `save_state` ⇒ undo restores (or records nothing + warns, per chosen fix) |
| P1-2 GUI tweak bypass | `clap_sync` test: mutate blob via `snapshot_clap_states_into_project` ⇒ exactly 1 new undo step, redo cleared; redo snapshots pre-state |
| P1-3 key-repeat flood | egui frame tests (theme Slider arrow, piano nudge, CLAP slider): second `repeat:true` event grows `undo_len` by 0 |
| P1-4 crafted clipboard | `clipboard.rs` tests: `u64::MAX` note ticks ⇒ no panic, clip length unchanged, no undo entry; unsanitized clip sanitized on paste |
| P2-1 save-mid-gesture | `main.rs` commit test: clear app gesture flag mid-gesture (save simulation) ⇒ next gesture still one correct step |
| P2-2 auto-arm | recording test: `start_recording` with none armed ⇒ armed change is one undo step and `is_dirty` true |
| P2-3 Read override honesty | UI test: CLAP editor slider disabled/badged when its lane is Read-active; (full Touch/Write later: playback-write integration test in `graph.rs` style) |
| P2-4 undo during recording | DawApp test: session active + `perform_undo` ⇒ refused/status, session intact |
| P3-1 phantom CLAP step | `clap_ui` frame test: press+release slider, no change ⇒ `undo_len` unchanged, redo preserved |
| P3-2 tap tempo | `transport.rs` test: 4 taps ⇒ 1 undo step to pre-tap BPM |
| P3-3 automation stale/index | extend `timeline.rs:5423` lane test: clear-points ⇒ chip Off; undo lane creation ⇒ view resolves by (slot,param_id) |
| P3-4 clipboard edges | `clipboard.rs` test: paste with all tracks frozen ⇒ empty result + caller status is error, no step |
| P3-5 labels | `history.rs` test: bundled step label names both changes; blob-only step labeled as plug-in state |
| P3-6 palette/mixer shortcut | mixer frame test: Ctrl+Shift+D in Mixer tab duplicates selected track |
| P3-7 status-bar undo | frame test: status-bar Undo + same-frame discrete edit ⇒ redo still available after |
| P3-8 duplicate-record/redo | `history.rs` unit test pinning chosen semantics for undo→record-duplicate→redo |

*End of audit 08. Counts: P0=0, P1=4, P2=4, P3=8. Inventory rows: 98. Files read: 60 `.rs` (23 deep / 37 skim) + 6 `Cargo.toml` + 3 reference docs.*
