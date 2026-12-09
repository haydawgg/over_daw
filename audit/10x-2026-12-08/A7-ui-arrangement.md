# A7 — UI arrangement / timeline / clip ops — deep audit

- **Agent:** A7 (independent)
- **Lane:** `crates/daw-ui/src/timeline.rs`, `clip_edit.rs`, `clip_process.rs`, `capture.rs`, `media.rs`, `tempo_lane.rs`, `track_render.rs`
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`polish/m3-ui-followups`, HEAD 9dbdb8e). Working tree dirty only with untracked `.opencode/`, prior `DEEP_ANALYSIS-*.md`, and `audit/`.
- **Date:** 2026-12-08
- **Mode:** read-only; no repository writes, no cargo/rustc/git writes. The parent runs fmt/clippy/test separately.
- **Method:** every lane file read first line to last line (timeline.rs in 8 chunks, all 5650 lines). Supporting call paths read where needed (listed below). Findings formed before looking at any prior `DEEP_ANALYSIS-*.md`; those were not used.

## Files read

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

## Coverage — checklist 7 (focus, shortcuts, hover, hit-testing, DPI)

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

## Coverage — checklist 8 (undo, clipboard, automation)

| Question | Answer / evidence |
| --- | --- |
| Every timeline drag/move/trim/split/duplicate/delete/import undoable and described | **Yes for normal paths.** I traced every direct model mutation in `timeline.rs` to a dirty/gesture signal and through `commit_frame_undo` (main.rs:2734–2767): rename (967), monitor/arm (1058/1071), mute/solo (1080/1089), color (879), track reorder/drag (1148), add track (3512), add clip (450/1380), move single/group (2038/2048), trim (2112), fade (2139/2161), marker add/delete/move/rename (2307/2315/2425/2647/2790), loop edge/new/selection (2383/2410/3173), automation insert/toggle/delete/clear/bend (3677/3759/3843/3873/3900), tempo apply (2210), follow-tempo/process (3226/3237), split/join/paste/duplicate (3194/3206/3165/3188). `describe_change` produces usable labels, though a trim reports “Move Clip” (history.rs:237–241). Import/relink/clip-process/track-render record their own snapshots (media.rs:253/288; clip_process.rs:221–225; track_render.rs:261). **Exceptions: F1 (crash) and F2 (uninvited job).** |
| Clipboard paste clamping and cross-track targets | Normal copy/duplicate keeps group shape and gives fresh clip/note ids; return tracks are skipped to the nearest clip-accepting track; below-last rows clamp (clipboard.rs:192–239, tests 490–541). **Gap — untrusted clipboard data is not clamped/sanitized** (P3 block below). |
| Automation follows clips on move/trim/delete | **N/A by design:** arrangement automation lanes are track-absolute (`volume_automation`/`pan_automation`/`param_automation` on `Track`); there is no clip-relative automation to move. Read/Off is a single `enabled` flag per lane; lane click on an empty lane enables it (timeline.rs:3736–3758); clearing points leaves `enabled` true but `is_active()` requires points, so the lane is inert (model.rs:689–691) — verified consistent. **Remaining issue:** plugin-lane identity is a positional index (P3 block below). |
| History memory bounds | **Gap:** 100 full `Project` snapshots, count-bounded only (P3 cross-lane block below). |

## Coverage — checklist 4 where recording/export UI is reached from the timeline

- Record arm `R`, monitor `In`, M/S/A buttons: `timeline.rs:1047–1111`; arm routes through `recording::set_track_armed` (one armed track) and `sync_armed_track` (recording.rs:95–105). **F11:** arming is not disabled during a take.
- Recording preview: `recording_preview()` (recording.rs:229–239) draws on `session.track_id`; **F12:** canvas length ignores the growing take.
- Freeze/bounce from the track menu: guards for recording and existing render (track_render.rs:90–109); level correctness is **clean** — `TargetGains::target_gains` returns unity for frozen tracks (graph.rs:158–167) and frozen tracks skip synth/inserts (graph.rs:651–706), so the fader/pan/automation baked into the render are not applied twice. Bounce compensates the equal-power center with `SQRT_2` (track_render.rs:240) and does not copy automation, avoiding double application. **F6:** no timeout/cancel.
- Delete-track during recording is guarded (main.rs:2126–2129); freeze/bounce while recording that track is guarded (track_render.rs:94–102). Clip edits during a take are allowed; that is normal DAW behaviour.

---

## Findings

### P0 — Freezing (or undoing an unfreeze of) a track while an offline clip edit is running panics the UI thread

- **Where:** `crates/daw-ui/src/clip_process.rs:199` (staleness check uses `Project::audio_clip`, which does not filter frozen tracks) vs `clip_process.rs:211–214` (`audio_clip_mut(...).expect("checked clip")`, where `audio_clip_mut` does filter frozen tracks). Model: `crates/daw-core/src/model.rs:1656–1671`.
- **Confidence:** **Verified** — read both accessors and the whole freeze/unfreeze/undo path.
- **Reachable path:** (a) Right-click an audio clip → Process Audio → Pitch Up an Octave (starts a worker). Right-click the same track header → Freeze Track and let the render complete before the pitch shift. Freezing sets `track.frozen` but leaves `track.audio_clips` intact (track_render.rs:201–224). When the edit finishes, `poll_clip_process` sees `self.project.audio_clip(track, id) == Some(&output.clip)` (unchanged clip) and then `.expect("checked clip")` on `audio_clip_mut`, which returns `None` because `track.is_frozen()`. Panic. (b) Fully deterministic variant: freeze a track, unfreeze it (records a history step), start any audio clip process, then press Ctrl+Z to undo the unfreeze while the job runs. `perform_undo` (main.rs:881–893) does not cancel `clip_process`; the restored project is frozen and the clip fields are identical, so the next `poll_clip_process` panics. `project_files.rs:232–265` also does not cancel the job.
- **Impact:** application panic/abort on a normal action sequence; the just-kept processed WAV is left on disk, and any unsaved project changes are at the mercy of crash recovery.
- **Fix direction:** never trust the immutable lookup for mutability. In `poll_clip_process`, do `let Some(clip) = self.project.audio_clip_mut(...) else { stale += 1; continue; }` **before** `output.file.keep()`; treat frozen/deleted as stale. Also cancel `self.clip_process` (drop the receiver) in `replace_project` and on freeze/unfreeze, or refuse freeze while `clip_process.is_some()`. Regression test: build a project, set `track.frozen = Some(...)`, start a `ClipProcessJob` with a matching `ClipInput`, poll once, assert no panic and no applied edit.

### P1 — Clip-processing jobs survive project replacement and can edit the newly opened project

- **Where:** `crates/daw-ui/src/clip_process.rs:119–170` (job captures `origin` and starts a thread), `clip_process.rs:173–235` (`poll_clip_process` has only the clip-equality staleness check); `crates/daw-ui/src/project_files.rs:232–265` resets `media_loader` (259) and `track_render` (260) but **not** `clip_process`; `crates/daw-ui/src/main.rs:212, 1309`.
- **Confidence:** **Verified** for the missing cancellation and the reachable path; the wrong-project apply is deterministic whenever the reopened project has the same clip id and fields (a reopen of the same file, or a copy saved before the edit).
- **Reachable path:** Start Reverse/Normalize/Pitch on an audio clip, then File → Open (invoking the save guard or the picker), choose the same project file. `replace_project` clears history/cache, sets the new project, but `self.clip_process` is still `Some`. The worker finishes against the old snapshot; `poll_clip_process` runs in the new project and, if the clip matches exactly (same id, name, file path, start/length, gain, fades), assigns the old project’s new WAV path to the new project’s clip, sets `offset_secs = 0`, `duration_secs`, records a snapshot in the new project’s history, and marks the new project dirty. The WAV was reserved under the old project’s `<name> Recordings` directory (`recording.rs:895–918`). Until it finishes, new audio edits are rejected with “An audio edit is already running” (clip_process.rs:125–128).
- **Impact:** an edit the user abandoned by switching projects is silently applied to the newly opened project (and the file lands in the old project’s media folder); the “Processing audio…” status leaks into the new project. Undo can revert it, but the user has no reason to expect the edit.
- **Fix direction:** add a project-generation/session guard (the `MediaLoader` already has one via `session: Arc<AtomicU64>`, media.rs:31/69–74) or simply `self.clip_process = None` in `replace_project`; `poll_clip_process` should then ignore a disconnected receiver. Also carry the generation into the job and compare at completion. Test: start a job with a deferred channel, call `replace_project`, send a matching output, assert the project is untouched.

### P2 — Opening a project from the picker/save guard (and importing audio from the Mixer) leaves a stale `EditorFocus`

- **Where:** `crates/daw-ui/src/main.rs:1376` captures `previous_tab` before the UI; `main.rs:2006–2008` resets focus only when `previous_tab != bottom_tab`; `crates/daw-ui/src/project_files.rs:263` sets `bottom_tab = PianoRoll` without touching `editor_focus`; `crates/daw-ui/src/media.rs:257` does the same after an import. The picker/guard run in `show_file_workflows` at the end of `ui()` (main.rs:2513), after the reset check.
- **Confidence:** **Verified.**
- **Reachable path:** Switch to the Mixer tab (`editor_focus = Mixer`), File → Open Project… (or New/Demo with unsaved changes so the guard defers the action), choose a project. `replace_project` runs at the end of the frame and sets `bottom_tab = PianoRoll`; next frame `previous_tab` already equals `PianoRoll`, so focus stays `Mixer`. Same for File → Import Audio… while on the Mixer tab: the decode reply sets `bottom_tab = PianoRoll` in `logic()` (media.rs:257) with focus still `Mixer`.
- **Impact:** the arrangement is shown but `EditorFocus` is Mixer: the pane focus frame is absent, all arrangement shortcuts (Delete, Ctrl+C/X/V/D/L/E/J, F2, M, Enter, arrow navigation) are disabled, and the status bar reports no selection (`status_bar.rs:237`) until the user clicks the timeline. For a mixer user this is the first interaction after opening every project.
- **Fix direction:** set `self.editor_focus = EditorFocus::Timeline` inside `replace_project` (project_files.rs:263) and when media import forces `bottom_tab = PianoRoll` (media.rs:257), or derive editor focus from `bottom_tab` whenever the tab changes outside the UI pass. Test: set `bottom_tab = Mixer`, call `replace_project`, assert `editor_focus == Timeline`; also simulate an import reply.

### P2 — Arrangement shortcuts run while a popup/menu or another focused control owns the keyboard; arrows are double-handled

- **Where:** `crates/daw-ui/src/timeline.rs:2632–2634` (`owns_shortcuts` checks only `EditorFocus` and `text_edit_focused`), `2636–2696` (Delete/Ctrl+…/F2/M), `2709–2721` + `2869–2998` (`navigate_clips`); `timeline.rs:2236–2244` (ruler arrow seek); `crates/daw-ui/src/main.rs:2663–2671` (`key_pressed_once` reads events without consuming); `crates/daw-ui/src/theme.rs:2148–2170` (a focused slider consumes arrows later).
- **Confidence:** **Verified** for the code paths; the popup/focus part needs a manual keyboard run to confirm egui does not consume the keys first (egui menus do not handle Delete/Backspace, so the risk is concrete).
- **Reachable path:** With a clip selected, right-click it to open the clip context menu, then press Delete or F2: the timeline handles it in the same frame (deletes the clip / starts rename) while the menu stays open. Same with the Tempo Change window (timeline.rs:183–215, not modal, no `dialog_keyboard_id`): Delete removes the selected clip behind the window. Keyboard users who Tab-focus the ruler and press ArrowRight get **both** a playhead seek (ruler handler) and a selection change/scroll (`navigate_clips`); Tab-focusing the audio Clip Gain slider and pressing ArrowRight changes gain **and** the selected clip. The Ctrl+Left/Right marker shortcuts do consume (`consume_key`), which shows the intended pattern.
- **Impact:** unintended clip deletion/rename/selection while navigating a menu, and an unexpected piano-roll clip switch while scrubbing or adjusting gain. All model edits are undoable, but the user did not request them.
- **Fix direction:** gate `owns_shortcuts` on `!ui.ctx().memory(|m| m.any_popup_open())` and on focus not being on a non-timeline widget (`ctx.memory(|m| m.focused()).is_none_or(|id| id == clip_widget_id(...))` or similar), and consume the keys actually handled (`input_mut.consume_key`). Make the ruler handle arrows only when it is the focused control and ensure `navigate_clips` skips when the ruler owns focus; consume arrows in whichever handler wins. Test: open a popup, press Delete, assert the clip survives; Tab-focus the ruler, press ArrowRight, assert the playhead moves and the selection/piano-roll clip does not change.

### P2 — Track-header controls overflow the fixed gutter at narrow widths / high UI zoom

- **Where:** `crates/daw-ui/src/timeline.rs:627` (`gutter_width = (width*0.22).clamp(144,190)`), `936–941` (inner rect = gutter − 20 px), `1018–1119` (R/In/M/S/A row; `min_width(26)` at 1028, `add_space(4)` at 1074, item spacing 4 at 1019), `1114–1118`; sizing formula `crates/daw-ui/src/theme.rs:745–770` with Medium `pad = 12` (`theme.rs:342–347`).
- **Confidence:** **Likely** — width arithmetic from the widget code; no GUI run (the parent build gate cannot show pixels).
- **Reachable path:** Resize the window to its 800×480 minimum (main.rs:123) with default Medium rows (`compact_rows` is height-only, timeline.rs:624–626). Available width ≈ 784 → gutter ≈ 172 → inner 152. The row needs roughly `26 + 26 + (9+24)×3 + 4×4 + 4 ≈ 171 px`: the last `A` button is pushed into the 12 px right margin and then into the lane. At ~640 logical points (960×600 window at 150% scaling, or 960 points at 1.5 app zoom) the gutter floors at 144 → inner 124 and ~47 px spills into the lane, where the lane background is painted afterwards (timeline.rs:1495–1503) and covers it. The existing regression test only covers compact rows at 960 width (timeline.rs:5613–5649).
- **Impact:** the Automation `A` toggle (and part of `S`) is visually clipped/covered and its overflow hit area is stolen by the lane at small windows/high DPI, defeating the header’s “stable controls” guarantee. Core automation access still exists via the track context menu, so this is not a dead end, but the header is broken at the documented small size.
- **Fix direction:** make the button row adapt: reserve the measured width (or use icon-only/small buttons when `gutter_width - 20 < buttons_width`), or compute `compact_rows` from available width as well as height; raise the gutter clamp or wrap the row. Add a layout test at 800×480 and at 640 logical points with `row_height_index = 1` asserting every button’s `x1 <= gutter_right`.

### P2 — Freeze/Bounce have no timeout and no cancel; a hung render wedges the feature and orphans the child process

- **Where:** `crates/daw-ui/src/track_render.rs:90–93` (single-job guard), `123–135` (spawn), `138–172` (poll); `crates/daw-ui/src/plugin_worker.rs:153–186` (`render_track` → `run_render` → `child("--render-wav", …, None, None)`), `plugin_worker.rs:35–79` (`child` only exits on process exit, a timeout, or a cancel flag; both are `None` for track renders).
- **Confidence:** **Verified** for the missing timeout/cancel; the wedge needs a hanging third-party CLAP (or a pathologically long render), hence Likely in practice.
- **Reachable path:** Any track with a CLAP insert/instrument whose offline `process()` hangs (or a huge freeze) → the subprocess never exits, the worker thread blocks in `child`, `track_render` stays `Some`. Every later Freeze/Bounce (timeline and mixer) shows “A track render is already running” (track_render.rs:90–93) with no cancel button; the child is a separate executable and is not killed when the app exits. Export uses a cancel flag (plugin_worker.rs:130–151) but track render passes none.
- **Impact:** freeze/bounce becomes permanently unavailable for the session, and a stuck render keeps consuming CPU / stays as an orphan process after quit. It is a feature-local wedge, not a whole-app freeze, because rendering is out of process.
- **Fix direction:** pass a cancel `AtomicBool` (and a generous timeout) into `render_track`, expose Cancel in the status/context menu, and kill the child from `replace_project`/app close. Mirror the export dialog’s cancel path. Manual test with a deliberately hanging test plugin; unit-test `child` with `timeout = Some(50ms)`.

### P2 — “Normalize” ignores the clip gain, so the audible peak is not 0 dBFS (and can still clip)

- **Where:** `crates/daw-ui/src/clip_process.rs:29–32` (normalize edit), `210–218` (completion updates only `file_path`, `offset_secs`, `duration_secs`); `clip.gain` is preserved; menu promise `crates/daw-ui/src/timeline.rs:4408–4413` (“Raise the level so the loudest peak reaches 0 dBFS”).
- **Confidence:** **Verified.**
- **Reachable path:** Select an audio clip with Clip Gain 0.5 (set in the audio inspector, main.rs:2232–2253) and run Process Audio → Normalize. The worker normalizes the source window to peak 1.0 and writes it, but playback multiplies by the unchanged 0.5 gain: audible peak 0.5 (−6.02 dBFS), not 0. With gain 2.0 the normalized file is multiplied by 2 and clips at +6 dBFS. Fades also reduce the audible peak.
- **Impact:** the destructive edit does not do what its label says; the user has to adjust gain manually, and at gain > 1 the normalized result clips despite the promise.
- **Fix direction:** either bake the clip gain into the rendered window (scale by `clip.gain`), or set `clip.gain = 1.0` in the same undo step (which also changes other uses of the clip’s gain), or change the hint to “normalize the source file (clip gain still applies)”. Add a test asserting the post-edit effective peak for `gain = 0.5`, `1.0`, `2.0`. Numeric acceptance: source peak 0.25, gain 0.5 → expected audible peak after Normalize 0 dBFS, current 0.5.

### P3 — Return/frozen tracks: create-clip and audio-import controls are enabled but fail silently

- **Where:** `crates/daw-ui/src/timeline.rs:431–452` (Clip button enabled for any selected track), `454–466` (Audio… enabled for any), `1372–1382` (double-click empty lane calls `add_clip` and ignores `None`); `crates/daw-ui/src/media.rs:147–162` (only frozen is warned about), `220–229` (the reply silently `continue`s when `!accepts_clips`); `crates/daw-core/src/model.rs:587–589` (`accepts_clips = !return && !frozen`).
- **Confidence:** **Verified.**
- **Reachable path:** Select a return track, click “Audio…”, pick a WAV: it decodes, then `poll_media` drops the result with no status. Select a return track and click “Clip” or double-click its lane: `add_clip` returns `None`, no status. A frozen track: the import path warns, but the Clip button and lane double-click are silent.
- **Impact:** dead-end controls with no explanation; the user cannot tell whether the click registered, and the import decode is wasted.
- **Fix direction:** disable the buttons / double-click creation when `!track.accepts_clips()`, with a tooltip (“Return tracks take no clips”, “Unfreeze to edit”), and give `poll_media` a status for the `!accepts_clips` reply. Test the return-track import path.

### P3 — Trim clamps the result to a whole snap division, inflating short/off-grid clips and blocking left trim

- **Where:** `crates/daw-ui/src/timeline.rs:2079–2087` (`min_len = snap_step.max(60)`; right `next_length = tick - old_start` then `.max(min_len)`; left limit `end - min_len.min(length)`).
- **Confidence:** **Verified.**
- **Reachable path:** The clamp is one full grid division, not one tick: with the default Snap = Beat at 960 PPQ, `min_len = 960`; with Snap = Bar it is 3840; only Snap = Off falls back to the fixed 60. Split near a clip edge to create a 1-tick clip (split only requires `cut > 0 && cut < length`) and grab its right edge: `next_length = max(tick_delta, 960)` grows the clip to 960 ticks (a 960× jump) even before the pointer reaches the old end; at Snap Off the same jump is 60×. On a clip shorter than `min_len` the left limit reduces to `end - length = start`, so the left edge cannot be moved at all. Off-grid starts (moved with Snap Off, or imported) can also be forced to grow by almost a full division.
- **Impact:** surprising length jump on an ordinary resize; some short clips cannot be trimmed from the left; the snap setting silently changes the minimum editable length.
- **Fix direction:** clamp the *edge* to the grid but allow the resulting length to be as small as 1 tick (`min_len = snap_step.max(1).min(length)` for the right edge, and use the current length in the left limit); only enforce a minimum against the result. Test with 1-, 30-, 480-, and 960-tick clips at Snap Off/Beat/Bar.

### P3 — “Rename Track F2” does not rename the track when a clip is selected

- **Where:** `crates/daw-ui/src/timeline.rs:816` (menu label and shortcut), `986–991` (track-name tooltip “press F2 to rename”), `2680–2688` (F2 prefers a single selected clip).
- **Confidence:** **Verified.**
- **Reachable path:** Select a clip (the normal state), right-click its track header → “Rename Track (F2)” or hover the track name and press F2: the single-clip branch wins and opens the clip rename field. The track is only renamed when the selection is empty or has more than one clip.
- **Impact:** the advertised track-rename command renames a different object; the user then types into the clip name by mistake (undoable but confusing).
- **Fix direction:** either rename the track when the pointer/F2 originates from the track header/menu (pass a target), or change the advertised key to something unclaimed (e.g. Shift+F2) and make the menu invoke the track rename directly.

### P3 — Record-arm buttons stay live during a take and can move the red arm indicator off the recording track

- **Where:** `crates/daw-ui/src/timeline.rs:1047–1059` (R toggle has no recording guard), `crates/daw-ui/src/recording.rs:831–848` (`set_track_armed` disarms every other track), `recording.rs:229–239` (preview follows `session.track_id`).
- **Confidence:** **Verified.**
- **Reachable path:** Start a take on track A; click `R` on track B. `set_track_armed` disarms A and arms B, so the header shows B armed while the session, preview, and eventual take remain on A. `finish_audio_take` uses the captured `session.track_id` (recording.rs:617–704), so the take still lands on A.
- **Impact:** the arm indicator lies about where the audio is going; a second record press may surprise the user. No take is lost.
- **Fix direction:** disable arm/monitor toggles while `recording.session.is_some()` (or route the click to “stop/retarget the take” with a confirmation), and keep the record track visibly armed until the take ends.

### P3 — The recording preview is clipped at the static canvas end

- **Where:** `crates/daw-ui/src/main.rs:2812–2833` (`project_total_bars` ignores the recording preview and markers), `crates/daw-ui/src/timeline.rs:629–642` (canvas ticks fixed for the frame), `1842–1893` (preview rect clipped by `lp = painter_at(lane_rect)`), `733–742` (follow-playhead scroll clamped to the canvas).
- **Confidence:** **Verified.**
- **Reachable path:** A 4-bar song (canvas = 6 bars), record starting at bar 4. After ~2 bars the red “● Recording…” block reaches the canvas edge; a 3-bar take’s last bar is not painted, and Follow cannot scroll further because the content width does not include the live take.
- **Impact:** the visible take appears to stop growing while recording continues; the user cannot see the end of a long take until it is committed and the canvas grows.
- **Fix direction:** include the live recording end in `total_display_bars` (pass `recording_preview`/session end into the bar calculation or add a per-frame canvas extension for the take), and let follow-playhead extend the scroll range while recording.

### P3 — Clipboard paste trusts deserialized clip data (overflow panic in debug, unbounded geometry in release)

- **Where:** `crates/daw-ui/src/clipboard.rs:192–239`; specifically `top + entry.track_offset` at 209 (usize overflow → debug panic), `tick.saturating_add` at 216, no clamp of `length_ticks`, `start_tick`, `fade_*`, or `gain`; `crates/daw-ui/src/timeline.rs:3566–3578` (`length_ticks as f32` → `inf` rect); entry `timeline.rs:3149–3166` (`ClipAction::Paste`).
- **Confidence:** **Verified** for the missing sanitization; the crash needs a crafted clipboard.
- **Reachable path:** Any process can set the OS clipboard to `OverDAW clipboard v2\n{…}`. Ctrl+V in the arrangement decodes it (`edit_shortcuts` → `ClipboardItem::decode`), and `paste_clips` pushes the clip into `track.clips`/`audio_clips` without sanitizing. A `track_offset` near `usize::MAX` overflows the addition; a `length_ticks` of `u64::MAX` becomes an infinite `clip_rect` width and a truncated bar count.
- **Impact:** debug-build panic or an unusable/unselectable clip/scroll geometry from untrusted text; low likelihood, but this is the one place the timeline consumes foreign data.
- **Fix direction:** clamp/reject pasted geometry (`track_offset <= MAX_TRACKS`, `start_tick/offset` to a sane max, `length_ticks` to `MAX_CLIP_*`, finite non-negative gain/fades), and use `checked_add`/`saturating_add` for the track offset. Fuzz `ClipboardItem::decode` + `paste_clips` with huge fields.

### P3 — Automation plugin-lane identity is a positional index; swapping the instrument can silently retarget an open lane

- **Where:** `crates/daw-ui/src/timeline.rs:52, 64, 70–77, 107–121` (`AutoParam::Plugin(u8)` indexes `track.param_automation`); `crates/daw-ui/src/track_inspector.rs:389–393` removes all `slot == 0` lanes on instrument swap; `crates/daw-ui/src/clap_ui.rs:695–697` appends lanes.
- **Confidence:** **Verified** for the index model; the exact multi-lane scenario was traced statically.
- **Reachable path:** Have three param lanes: instrument A (slot 0, index 0), effect A (index 1), effect B (index 2); open the timeline’s index-1 lane. Swap the track’s instrument. `retain(|p| p.slot != 0)` removes index 0, so index 1 now points at effect B; `automation_view` retains `Plugin(1)` because `exists` only checks bounds, and the chip/points silently belong to a different parameter.
- **Impact:** the user edits/reads automation for the wrong plug-in parameter after an instrument swap (undoable, but silent). The same class applies to any future reorder/removal of `param_automation`.
- **Fix direction:** key the open lane by `(slot, param_id)` or a stable lane id, not the vector index, and re-resolve on every frame; clear `automation_view` for a track when its lane list is rebuilt. Add a test that removes an earlier lane and asserts the open lane still addresses the same `param_id`.

### P3 (cross-lane, brief) — other real issues found while tracing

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

## Leads not yet traced (hypotheses, not findings)

1. **Large-project frame cost.** Every visible clip gets a `ui.interact` widget (timeline.rs:4255), hover hit-testing scans all clips per lane per frame (`find_any_clip_hit`, 3580–3602), and marker labels are re-laid-out every frame (2264–2274). No profiling was run; 1–2 k clips likely measurably raise frame time.
2. **Automation drag recompiles the whole sequence each frame.** `out.sequence_dirty` on every drag frame (timeline.rs:3825) → `sync_sequence_to_engine` (main.rs:717–720, 2431) → `Project::compile_sequence` over every clip/note. Complexity O(total notes)/frame; needs measurement on a 320 k-note project.
3. **`paint_fades` draws one rect per 3 px of fade** (timeline.rs:4152–4162) and `draw_waveform` up to 512 columns per clip per frame (3444–3488). A zoomed-in long-fade project may spend most of the frame in these loops.
4. **`frame_before` no-input edit fallback** (`main.rs:2754–2763`) marks dirty but records no undo entry in release builds (and `debug_assert!(false)` in debug). I found no reachable trigger today, but any new background edit that sets `discrete_edited` without a frame input would silently lose undo.
5. **Undo/redo during an active recording take** is not guarded (`keyboard_input.rs:132–137` → `perform_undo`); a restored project can delete the take track while `recording.session` survives. This is the recording lane’s call path, but the timeline exposes the shortcut.
6. **`param_automation` writers beyond the instrument swap** (undo/redo, `clap_ui.rs` append, project load) can also shift the positional index held in `automation_view`; only the instrument-swap case was traced end-to-end.

## Unknowns needing a device, ear, or manual DAW run

- Whether the track-header row actually clips/overlaps at 960×600 @125–150% or only at the 800-point minimum (F5 is arithmetic + paint-order reasoning; a screen capture at `OVERDAW_CAPTURE_SIZE=960x600` with `OVERDAW_CAPTURE_SCALE=1.5` and a frozen/return track would settle it).
- Whether egui's popup/menu layer consumes Delete/F2/arrows before the timeline reads them in the packaged build (F4); a keyboard-only manual run is needed to confirm the exact season.
- Audible confirmation that freeze playback is unity (the code path is clear: graph.rs:158–167 returns `(gate, gate)` and skips inserts/synth), and that bounce center compensation is level-exact for a panned source — no listening was possible.
- Whether a hanging third-party CLAP render occurs in practice (F6); requires a deliberately hung plugin.
- Real-world frequency of the P1 stale-project apply (it depends on the reopened project having an identical clip id/fields).
- The perceptual impact of the tempo-lane drag resolution / BPM jitter; needs a hand-on-mouse run.
- The actual large-project frame times behind leads 1–3; needs a profiler and a big session.

## Top 3 risks in this lane

1. **P0 crash:** freezing/unfreezing+undo a track while an offline clip edit runs hits `expect("checked clip")` on a frozen track (`clip_process.rs:199` vs `211–214`; `model.rs:1656–1671`). A deterministic undo sequence exists.
2. **P1 wrong-project edit:** `clip_process` is not cancelled by `replace_project` (`project_files.rs:232–265`), so an abandoned Reverse/Pitch can land on a freshly opened identical project and write its file into the old project’s recordings folder.
3. **P2 focus/shortcut ownership:** project open/import leaves `EditorFocus` on Mixer while the arrangement is shown (`project_files.rs:263`, `media.rs:257`, `main.rs:1376/2006`), and arrangement shortcuts/arrow handlers run while a popup or a non-timeline control owns the keyboard (`timeline.rs:2632–2634`, `main.rs:2663–2671`). Both are common user paths with unexpected edits/selection changes.

**Subsystem verdict:** the arrangement edit model (move/trim/split/duplicate/paste/join/automation/tempo and their undo coverage) is fundamentally sound and unusually well tested for its size; the weak seams are the *asynchronous job lifecycle* (clip process/track render — one P0 crash and two stale/hang paths) and *focus/shortcut ownership*, not the musical edit math. Fix the clip-process frozen `expect` first, then cancel jobs on project switch, then consolidate shortcut routing.
