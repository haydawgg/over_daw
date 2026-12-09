# OverDAW UI behaviour — focus, shortcuts, Escape order, layout/DPI (lens 07, checklist 7)

- **Mode / scope:** independent UI deep-dive of `crates/daw-ui` (all 26 modules), plus UI-facing contracts in `daw-core`/`daw-engine`; focus ownership, shortcut dispatch/duplication, Escape and popup ordering, modal guards, small-window/DPI layout, CLAP parameter UI, and the 9dbdb8e follow-up claims. Read-only; no source/config changes.
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog scroll heights"; working tree dirty only with untracked audits/logs (`.opencode/`, root `DEEP_ANALYSIS-*`, `audit/`). `git status` showed no modified tracked source.
- **Commands run:** **none — see Not checked.** The brief forbade `cargo` (shared target) and destructive git. Egui 0.38 event/focus semantics were checked in the vendored registry source (`~/.cargo/registry/.../egui-0.38.0/src/{memory,context,interaction,response,widgets/slider_core}.rs`); no headless GUI run this pass.
- **Metrics:** not run — `scripts/metrics.ps1` referenced by the skill/architecture map is absent from this tree; inventory below from `find`/`wc`.

## Executive summary

Routing is still order-dependent rather than owned: there is no `route_escape`, no popup/modal gate for floating windows, and directional keys are both consumed by handlers and reinterpreted by egui's cardinal focus navigation. No P0 in this lens. **P1:** an in-progress take is invisible to every project-replacement/close/undo guard, so ordinary clicks, drops and even Save-mid-take discard the performance. The highest-value P2s are the arrow/focus double-act (timeline navigation skips clips; slider focus jumps to the editor), shortcuts firing behind Help/CLAP/Tempo/context menus, repeat-inclusive toggle chords (Space, Ctrl+Z, Ctrl+T, Ctrl+Shift+D), stale `EditorFocus::Mixer` after async loads, dead `Ctrl+Shift+D`, and the palette's invisible automation toggle. The 9dbdb8e dialog-height fixes are present; the top chrome/status budgets and fixed-height palette/Missing Media still need a 960×600 @150% pass. **Single most important fix:** one input dispatcher plus a live-session predicate in every project guard.

## Findings

### P1 — Active recording is invisible to every project guard; a take is lost by ordinary clicks

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards only `is_dirty || gesture_in_progress`), `:325-340` (window-close guard same plus export), `:253` (`replace_project` sets `recording.session = None`), `:306-309` (Save clears `is_dirty`), `crates/daw-ui/src/main.rs:242-255` (`Drop` stops audio without finishing the take), `:881-936` (`perform_undo`/`perform_redo`/`jump_history` have no session check), `crates/daw-ui/src/recording.rs:32-48` (take RAM-only until finish), `:391-476` (finish path).
- **Confidence:** Verified — static trace of every replacement entry point and frame order. (Same class as prior synthesis P1-1/P1-2; still open at this HEAD.)
- **Reachable path:**
  1. Clean saved project → arm a track → Record (0- or 1-bar count-in) → play/let audio run → click the window **X**. `poll_file_jobs` sees `is_dirty == false`, does not cancel the close, and `Drop` discards `RecordSession`. No prompt.
  2. Dirty project + active take → File ▸ New/Open/Demo (or palette Open, Open Recent, dropped `.json`) → guard → **Save**. `finish_save` writes the pre-take project, sets `is_dirty = false` (`:307`), then applies the pending action; `replace_project` drops the session. The take is gone even though the user chose Save.
  3. Record → Ctrl+S (saves and marks clean) → File ▸ New: no prompt at all; the take dies.
  4. Record → Ctrl+Z / palette Undo / Edit ▸ History. Undo can remove the recorded track or change tempo under the live session; `finish_recording` then fails silently (`recording.rs:452-476`, audio `:690-698`, orphan WAV).
- **Impact:** Unrecoverable loss of a just-performed MIDI/audio take through the exact dialogs and shortcuts meant to protect unsaved work. Count-in can be cancelled safely, but an actual `Recording` phase has no discard/finish-on-replace policy.
- **Fix direction:** Add `recording.session.is_some()` to `request_project_action` and the close poll; treat CountIn as safely cancellable, but a `Recording` phase must prompt (Finish & keep / Discard / Cancel). Guard-Save must `finish_recording(true)` inside the normal `before = project.clone(); … history.record_snapshot(&before); update_dirty_state()` wrapper **before** saving/applying. Refuse undo/redo/history while a session exists (or finish first). Route the drop path through the same predicate. Test: clean + live session ⇒ New prompts and leaves the session intact; dirty + live session ⇒ Save keeps the take; X does not exit.

### P2 — Arrow keys both edit and move egui focus; timeline navigation skips clips and slider focus jumps into the editor

- **Where:** `crates/daw-ui/src/timeline.rs:2879-2888` (arrow scan), `:2987-2997` (`request_focus(clip_widget_id(next))` after selecting the next clip); `crates/daw-ui/src/theme.rs:2148-2171` (custom slider consumes arrows but never sets a focus-lock filter); `crates/daw-ui/src/piano_roll.rs:891-900` (consumes arrows), `:2133-2148` (`gained_focus` collapses the selection to the newly focused note); `crates/daw-ui/src/main.rs:2663-2671` (`key_pressed_once` scans raw events and does not consume).
- **Confidence:** Verified by code plus egui 0.38 source. `Memory::begin_pass` derives `focus_direction` from raw arrow events before any widget consumes them (`memory/mod.rs:590-622`); `end_pass` moves focus in that direction (`:651-657`). Egui's built-in slider installs an arrow focus lock (`widgets/slider_core.rs:484-497`); grep `set_focus_lock_filter` in `daw-ui` = 0 hits.
- **Reachable path:**
  - Arrangement: three adjacent clips → select the first → **ArrowRight**. `navigate_clips` selects C2 and requests focus on it; `end_pass` then applies the same raw ArrowRight to the newly requested widget. If the next focusable to the right is C3, C3 gets focus and selects itself next frame, so one press lands on C3 rather than C2 (the same displacement can cross tracks for Up/Down). The requested clip therefore does not reliably survive its own focus request.
  - Keyboard-focus an inspector/mixer/CLAP slider (Tab/accesskit), press **ArrowRight**: the themed slider consumes and nudges once, then `end_pass` moves focus to the next focusable to the right. If that is a clip, the next frame changes the clip selection; the user's next arrow now edits the editor, not the slider.
  - Tab-focus a piano note, press **ArrowUp**: the note transposes; egui can then move focus to a neighbouring note, whose `gained_focus` clears the multi-selection (`piano_roll.rs:2139-2148`). Piano-roll arrows only leak when a note widget (or another focusable) owns focus; the timeline path leaks because it explicitly requests focus.
- **Impact:** Keyboard selection and keyboard parameter editing target the wrong clip/note/track; a following Delete edits the wrong item. The checklist invariant “arrows on a focused slider must not also move clip selection” holds only for by luck draw order, not ownership.
- **Fix direction:** One consume-based dispatcher: directional keys route to the focused editor/control first, and handlers either consume or are not consulted. Add `response.set_focus_lock_filter` with arrows excluded to `theme::Slider`, clip widgets (`timeline.rs:4255`) and note widgets (`piano_roll.rs:2133`); remove `request_focus` from `navigate_clips` (selection is already explicit), or set it after clearing the focus direction. Add tests: slider-focused + ArrowRight ⇒ value changes and selection unchanged; clip-focused + ArrowRight ⇒ exactly one clip moves.

### P2 — Shortcuts fire behind floating windows, menus and popups; Escape has no innermost-first router

- **Where:** `crates/daw-ui/src/main.rs:1366-1372` (dialog temp = file workflows / audio settings / compact inspector only), `:1378` (keyboard runs before every panel/window), `:2495-2497` (audio settings, CLAP editor and Help draw after the editors), `:2513` (file workflows draw last); `crates/daw-ui/src/keyboard_input.rs:65-70` (Space consumed, Escape panics, non-consuming); `crates/daw-ui/src/main.rs:1230` (Help closes on raw `key_pressed(Escape)`); `crates/daw-ui/src/project_files.rs:540` (save guard `should_close` consumes the same Escape later); no handlers in `crates/daw-ui/src/audio_settings.rs:19` (window), `crates/daw-ui/src/project_files.rs:792` (Export), `:1027` (Missing Media), `crates/daw-ui/src/tempo_lane.rs:185` (Tempo Change), `crates/daw-ui/src/clap_ui.rs:555` (CLAP Parameters). No `any_popup_open`/menu check exists in the shortcut path.
- **Confidence:** Verified (frame order + egui `Modal::should_close` consuming Escape at `containers/modal.rs:151-156`).
- **Reachable path:**
  1. Select a clip → **F1** → **Delete**: the clip is deleted behind the Help window (Help is not in the dialog temp); **Space** starts playback behind it.
  2. Open a CLAP **Parameters…** window, click a parameter slider (no text focus) → **Delete**: selected notes/clips are deleted behind the window; **Escape** panics all notes and leaves the window open.
  3. Open **Tempo Change** (double-click a tempo point) → **Escape**: notes panic, window stays.
  4. Right-click a clip to open its context menu → **Delete**: the clip is deleted while the menu is still open.
  5. Hold a Computer-Keys note, press **F1**, then **Escape**: Help closes and the note is panicked. Inline renames are not a shield either: egui clears text focus at frame start on Escape, so `handle_keyboard_input` no longer sees `text_edit_focused()` and also panics (`memory/mod.rs:607-615`).
  6. Save-guard open → **F1** → **Escape**: Help (drawn earlier) closes and the guard (drawn later) consumes the same Escape, cancelling the pending New/Open prompt with one key. Audio Settings / Export / Missing Media ignore Escape entirely.
- **Impact:** Destructive edits happen while the user's attention is in a plug-in/help/tempo window; the universal “back out” key either does nothing to the innermost window or performs a second action. Modal prompts can be dismissed by closing an unrelated help window.
- **Fix direction:** A single frame-start `route_escape` and modal gate: popup/menu → top Modal (`should_close`) → inline rename → Help/CLAP/Tempo/Audio/Export/Missing Media → panic. Include `show_shortcuts`, `clap.editor_slot` and the tempo editor in the destructive-shortcut block set; gate editor shortcuts on no open popup and no focused control from another window. Make each consumer consume exactly one Escape. Test each sequence above.

### P2 — Held toggle chords repeat: playback flickers, undo overshoots, tracks multiply

- **Where:** `crates/daw-ui/src/keyboard_input.rs:36` (Mixer Ctrl+T), `:48-65` (Ctrl+Shift+Z/Y/Z/S, Space); `crates/daw-ui/src/timeline.rs:406` (Ctrl+T), `:2636-2640` (Ctrl+Shift+D duplicate track); `crates/daw-ui/src/main.rs:1602` (F1). Contrast the repeat-proof helper `key_pressed_once` (`main.rs:2663-2671`, `repeat: false`) used by Delete.
- **Confidence:** Verified — egui 0.38 documents `consume_key`/`count_and_consume_key` as “Includes key-repeat events” (`input_state/mod.rs:702-750`); OS repeats therefore re-fire one action per repeat event.
- **Reachable path:** Click a clip → hold **Space** ~1 s: play/pause toggles repeatedly (final state depends on repeat parity). Hold **Ctrl+Z**: multiple undos. Hold **Ctrl+T** in Arrangement/Mixer: tracks append until `MAX_TRACKS`. Hold **Ctrl+Shift+D** with Timeline focus: duplicate after duplicate. Hold **F1**: Help flickers.
- **Impact:** Surprise track spam, undo overshoot, unusable Space-hold. Undo is recoverable via redo, but a subsequent edit makes the overshoot permanent.
- **Fix direction:** For toggles, match one `Event::Key { repeat: false }` and remove all matching events (repeat-proof consume); keep repeat-inclusive consumption only for arrows/palette navigation. Add held-Space/held-Ctrl+Z regression tests next to `held_delete_repeat_removes_only_one_clip` (`timeline.rs:4551`).

### P2 — Global Space/Enter run before focused controls

- **Where:** `crates/daw-ui/src/keyboard_input.rs:65` (Space consumed), `crates/daw-ui/src/main.rs:1378` (input runs before the menu/toolbars/panels at `:1394`); `crates/daw-ui/src/timeline.rs:2710` (`Enter` opens the clip editor with non-consuming `key_pressed_once`). Egui activates a focused click-sense widget on Space/Enter via `input.key_pressed(Space|Enter)` (`context.rs:1775-1785`).
- **Confidence:** Verified mechanism (consumption order + egui source). Whether a given widget is focusable by Tab is standard.
- **Reachable path:** Tab to the Export/Audio/Arrange button or a dialog button → **Space**: playback toggles and the button does not activate (Space was consumed). **Enter** works. Conversely, with a clip selected and a toolbar button focused, **Enter** can both activate that button and open the clip editor (timeline's Enter is non-consuming). A focused context-menu item also never sees Space.
- **Impact:** Keyboard-only users must discover Enter-only activation; focused-control workflows feel broken, contrary to checklist 7's “focused control first”. Enter can double-act.
- **Fix direction:** If `ctx.memory.focused()` is a click-sense control, let Space/Enter reach it (and consume only once); return Space to transport only when the focused widget is an editor/clip/note. Consume Enter when the clip editor is opened.

### P2 — `Ctrl+Shift+D` (“Duplicate track”) is dead outside Timeline focus

- **Where:** sole handler `crates/daw-ui/src/timeline.rs:2632-2644` (gated on `*editor_focus == EditorFocus::Timeline`); advertised at `crates/daw-ui/src/command_palette.rs:25`, `crates/daw-ui/src/mixer.rs:318`, `crates/daw-ui/src/timeline.rs:826`, `crates/daw-ui/src/main.rs:1135`. `crates/daw-ui/src/keyboard_input.rs:33-44` handles only Ctrl+T in Mixer; `clipboard::edit_shortcuts` uses `modifiers.command_only()` (`clipboard.rs:162`) so Ctrl+Shift+D is not duplicate-notes.
- **Confidence:** Verified (one handler; grep of all `Key::D` sites).
- **Reachable path:** Mixer tab → **Ctrl+Shift+D**: nothing. Arrangement tab, click a piano-roll note (focus PianoRoll) → **Ctrl+Shift+D**: nothing (Ctrl+D duplicates notes). The mixer strip menu still prints the shortcut next to Duplicate Track.
- **Impact:** Advertised command silently dead in two of three contexts; the menu text is wrong.
- **Fix direction:** Hoist duplicate-track to `keyboard_input.rs` with the same preconditions as timeline's Ctrl+T (any pane when not text editing), or remove the shortcut text until wired. Add a test that dispatches from Mixer and PianoRoll focus.

### P2 — Stale `EditorFocus::Mixer` after async project/media replacement kills editor shortcuts

- **Where:** `crates/daw-ui/src/project_files.rs:232-264` (`replace_project` sets `bottom_tab = PianoRoll` but never `editor_focus`); `crates/daw-ui/src/media.rs:255-258` (audio import completion sets the tab only); rescue at `crates/daw-ui/src/main.rs:2006-2012` only runs when `previous_tab` (captured at `:1376`) differs from the current tab. Picker completion/drop/recovery happen at end of frame (`:2512-2513`); media import completes in `logic` before `ui`.
- **Confidence:** Verified (frame-order trace).
- **Reachable path:** Mixer tab → File ▸ Open… → pick a project (or drop a `.json`, or recover a snapshot) → Arrangement appears with neither pane focus dot lit. Delete/Ctrl+A/arrows/Ctrl+Shift+D do nothing until a clip or pane is clicked. Same after File ▸ Import Audio from the Mixer: completion switches to Arrange with focus still Mixer.
- **Impact:** Keyboard appears “eaten” on the most common project-open paths and after audio import.
- **Fix direction:** Set `editor_focus = EditorFocus::Timeline` (or PianoRoll when a clip is selected) inside `replace_project` and the media-import completion; remove reliance on the tab-change rescue for async paths. Test open-via-picker/drop/recovery and import-audio.

### P2 — Palette “Toggle volume automation” flips an invisible lane (and can target the wrong track)

- **Where:** `crates/daw-ui/src/command_palette.rs:200-203` toggles `track.volume_automation.enabled` only. Revealing a lane requires `timeline.automation_view.insert(...)`, done by the header A button (`timeline.rs:1109`), track menu (`:859`) and CLAP automate button (`clap_ui.rs:703`); none is used here, and no status message is set. `active_track_mut()` falls back to the first non-frozen track when the selected track is frozen (`main.rs:521-535`).
- **Confidence:** Verified (absence).
- **Reachable path:** Ctrl+K → “Toggle volume automation” → Enter: nothing visibly changes when the lane is hidden (the normal case); undo history still records it (`command_palette.rs:207-210`). Select a frozen track first: the command silently toggles another track's automation.
- **Impact:** Command looks broken; invisible undo steps; edits the wrong track in a frozen-selection state.
- **Fix direction:** Use the selected track only, insert `AutoParam::Volume` into `automation_view`, switch to the Arrangement tab, and set a status message; mirror the A-button semantics.

### P2 (Unknown — needs a display) — Top chrome/status budgets do not reflow at 960×600 @150% or the minimum window

- **Where:** `crates/daw-ui/src/main.rs:122-123` (min inner 800×480 points), `:1401` (`egui::MenuBar::new().ui` = non-wrapping `ui.horizontal`), `:1727-1755` (single-line search/reserve arithmetic with `right_reserve` 280/336/360), `:1757-1838` (right-to-left cluster: Audio, Export, keyboard, inspector, Arrange/Mixer, title, dirty dot); `crates/daw-ui/src/status_bar.rs:104-106` (message pill max = `available - 380`) and `:178-186` (fixed 240-point device label + DSP meter + optional input meter + selection summary).
- **Confidence:** Unknown — no GUI launched. Arithmetic makes overlap likely: at 960×600 physical @150% the content is ~640×400 points, while the menu row's fixed items plus the right cluster conservatively exceed 700 points; at 800×480 + 150% UI zoom it is ~533×320. The status row adds a 240-point label + 84-point DSP meter + up to 84-point input meter + selection summary to a 160-point-minimum message pill.
- **Reachable path:** OS scale 150% + resize to 960×600 physical (or View ▸ Zoom In to 150% at 800×480) → inspect the top-right Arrange/Mixer segmented control, Audio/Export pills, and a long status message with a selected clip/recording input meter.
- **Impact:** Overlapping/clipped chrome can hide or mis-hit the view switch, Audio, Export or the status dismiss/Locate buttons. (The 9dbdb8e changes did fix the dialog scroll heights and the status pill's child max-width; this is the residual row budget.)
- **Fix direction:** Collapse the right cluster into an overflow menu below a measured threshold, or use a wrapping/second row; compute the reserve from the actual measured widths rather than constants. Test with `OVERDAW_CAPTURE_SCALE=1.5`, `OVERDAW_CAPTURE_SIZE=960x600`, and at 800×480/150% zoom. Also convert the palette/Missing Media fixed heights (see P3).

### P3 — Text-field and parameter polish: CLAP reset/filter, inspector Escape, built-in resets

- **Where:** CLAP parameter sliders are built without `.reset(...)` (`crates/daw-ui/src/clap_ui.rs:643-648`) even though `ClapParamInfo.default_value` is available (`daw-engine/src/clap_host.rs:1067`); built-in synth/filter rows use `theme::param`, which passes `reset: None` (`theme.rs:1790-1798`, `track_inspector.rs:508-532`, `:574-577`); the CLAP filter is a persistent `String` field (`clap_ui.rs:29`, `:572-579`) never cleared on close/Escape/instance change; the inspector track-name `TextEdit` is bound directly to `track.name` and commits on `lost_focus` with no Escape-cancel branch (`track_inspector.rs:151-168`), unlike every other rename.
- **Confidence:** Verified.
- **Reachable path:** Double-click a CLAP parameter: nothing resets. Double-click built-in Level/ADSR/Cutoff: nothing. Filter “cutoff” in one plug-in, close with X, open another: only “cutoff” parameters are shown (and the empty message says the plug-in has none). Inspector: type junk in the name, press Esc: junk is kept (and, per P2, all notes are panicked on the Escape frame).
- **Impact:** Checklist 7's “double-click param reset for built-ins and CLAP” is unmet; stale filters hide parameters; the only rename that cannot be cancelled is the inspector's.
- **Fix direction:** Add `.reset(p.default_value as f32)` to CLAP sliders and use `param_with_reset` for built-in synth/filter defaults. Clear `param_filter` when the editor opens/closes/changes instance and on Escape. Mirror the timeline/mixer draft + `cancel` pattern in the inspector.

### P3 — Palette Ctrl+K re-press wipes the query and steals focus from text edits; shortcuts help is inaccurate

- **Where:** `crates/daw-ui/src/command_palette.rs:10-13` (`open()` resets query/selection) and `:51-55` (Ctrl+K consumed while open, not text-gated); `crates/daw-ui/src/main.rs:1602` (F1 not text- or dialog-gated); docs at `main.rs:1131-1165` (Q listed under “Editing (both editors)” but only exists in the piano roll `piano_roll.rs:950`; Ctrl+L/Ctrl+E are documented under Arrangement but `clipboard::edit_shortcuts` parses them in PianoRoll and `piano_roll.rs:940-955` ignores both); missing Alt+Up/Down, missing Ctrl+K; hardcoded “Ctrl+K” tooltip/tip on macOS (`main.rs:1751`, TIPS `:2845`).
- **Confidence:** Verified (code + absence).
- **Reachable path:** Ctrl+K, type “export”, Ctrl+K again: query is wiped, palette stays open. Click the inspector name/CLAP filter, press Ctrl+K: palette opens and the text edit loses focus. F1 while a save guard is open: Help opens over the prompt (and Escape then cancels the prompt, see P2). On macOS the shortcut help still says Ctrl+K.
- **Impact:** Focus is stolen from active edits; help teaches dead/misgrouped keys; platform labels are wrong.
- **Fix direction:** Toggle instead of reopen when the query is open; gate Ctrl+K/F1 on `!text_edit_focused` and no modal; fix the shortcut table and use `ctx.format_shortcut` for every label.

### P3 (Unknown — needs a display) — Residual fixed heights: palette and Missing Media

- **Where:** `crates/daw-ui/src/command_palette.rs:96-97` (`ScrollArea::max_height(320)` fixed; modal ≈ heading + search + 320) and `crates/daw-ui/src/project_files.rs:1027-1036` (Missing Media window has no `max_height`; 300-point scroll). The 9dbdb8e viewport-based heights for Audio (`audio_settings.rs:25-29`), Export (`project_files.rs:797-801`) and Shortcuts (`main.rs:1197-1200`) are present and verified.
- **Confidence:** Unknown — needs the manual pass; at ~533×320 points (800×480 @150%) the palette content is taller than the viewport and Missing Media is ~330 points tall before the title bar.
- **Manual tests:** (1) 800×480 with View ▸ Zoom In to 150%, Ctrl+K: can the last command be reached and the modal moved/dismissed? (2) Same size/zoom, File ▸ Missing Media with ≥20 entries: is the scroll area's bottom reachable, and the close X? (3) 960×600 physical @150%: palette + status bar with a selected clip.
- **Fix direction:** Base both heights on `ctx.content_rect().height()` with a minimum that still fits the smallest supported viewport; give Missing Media a window `max_height` and a scroll that shrinks with it.

### P3 — Audio & MIDI Settings keeps the old backend's input-device list

- **Where:** `crates/daw-ui/src/audio_settings.rs:112-116` (`inputs_listed` latch set once, never reset); `start_audio_device` refreshes only `available_devices`/outputs (`crates/daw-ui/src/main.rs:656-658`); Refresh updates inputs (`audio_settings.rs:86-93`) but a backend switch does not.
- **Confidence:** Verified (grep: declaration/init/set only).
- **Reachable path:** Open Audio & MIDI Settings → switch Backend → reopen/observe Input: the dropdown still lists the previous backend's devices; selecting one fails with a transient status. Restart required to fix.
- **Impact:** Backend honesty/UX; users cannot select a valid input after switching backends.
- **Fix direction:** Clear `inputs_listed` (and optionally `available_inputs`) whenever `start_audio_device` changes the host; refresh input devices alongside outputs.

### P3 — Recovery prompt is not protected against OS file drops

- **Where:** `crates/daw-ui/src/project_files.rs:449-460` (`handle_dropped_files` refuses only when `pending_action.is_some()`), `:545-575` (recovery modal has no `should_close` and no drop guard), `:197-204` (clean startup ⇒ immediate Open).
- **Confidence:** Verified.
- **Reachable path:** Launch with a recovery snapshot → drag a `.json` project onto the window. The project is loaded/replaced behind the recovery modal; the prompt then offers Recover/Discard against the new context. No save prompt because the dropped project is clean.
- **Impact:** A modal that exists to protect unsaved work can have the current project changed underneath it; recovery context is lost/confused, though the previous snapshot itself is not deleted.
- **Fix direction:** Block drops while `recovery.previous.is_some()`, or queue the drop and apply it only after Recover/Discard.

### P3 (Unknown — needs a display) — Third-party CLAP editors are never told the DPI scale

- **Where:** `crates/daw-engine/src/clap_host.rs:949-969` (`open_editor` creates/shows the GUI but never calls `gui.set_scale`); `:535-538` (`request_resize` is a no-op). The only `set_scale` implementation is a test mock at `:2311`.
- **Confidence:** Verified absence; visual impact Unknown (needs 125–150% display + a third-party editor).
- **Reachable path:** Load any external `.clap` with a floating editor on a 150% display → its window opens at the plug-in's default scale, typically 1.0 (tiny/clipped controls on a HiDPI screen).
- **Impact:** Third-party editor UI unusable at high DPI; first-party UI scales via egui.
- **Fix direction:** Call the CLAP GUI `set_scale(host_scale)` before `create/show` and re-apply on scale changes; implement `request_resize` or document it.

### P3 — No discard-take gesture; Escape only panics notes

- **Where:** `crates/daw-ui/src/recording.rs:391-419` (`finish_recording(commit: bool)`), but every caller passes `true` (grep `finish_recording(`: only true at `main.rs:1285/1897/1905/2504`, `command_palette.rs:124/136`, `recording.rs:220`); `crates/daw-ui/src/keyboard_input.rs:68-70` maps Escape to `AllNotesOff`.
- **Confidence:** Verified (no `finish_recording(_, false)` caller).
- **Reachable path:** Record a take → press Escape: notes panic but recording continues; the only exit is Stop/Record (which commits) then Undo, or the P1 discard paths.
- **Impact:** No way to abort a bad take without creating a clip/undo step; Escape in count-in does nothing (Record/Stop cancels it).
- **Fix direction:** Escape during `Recording` should finish with `commit=false` after a confirmation/status, and during CountIn should send `CancelCountIn`. Keep “Release all notes” on a different chord or only when not recording.

### P3 — Mixer strip row shifts when clip lights appear; compact track names are over-reserved

- **Where:** `crates/daw-ui/src/mixer.rs:157-190` (`if compact || any_clipped` adds the “Clear Clip Lights” row + 4 px, pushing every strip down/up as overloads latch/clear); `crates/daw-ui/src/timeline.rs:945-947` (compact header reserves 134 px for the controls row, leaving `inner_width - 134` for the name; at 800 px width the gutter is ~176 px, so ~24 px of name).
- **Confidence:** Verified geometry (display pass needed for feel).
- **Reachable path:** Play a loud project until the master/track clip latch lights, then click Clear Clip Lights: all mixer strips jump vertically. Alt+wheel the arrangement to the 40 px row height at the minimum window: track names truncate to one or two characters.
- **Impact:** Pointer targets move under the cursor during a clip event; compact rows cannot identify tracks.
- **Fix direction:** Reserve the clip-light row permanently (or overlay it) and measure the compact name width against the actual controls; consider a two-line name or larger minimum gutter.

## Checklist 7 coverage

| Item | Verdict | Evidence |
| --- | --- | --- |
| Shortcuts to focused editor, not another pane | Partial | Exclusive `EditorFocus` prevents two-pane Delete; but stale Mixer focus (P2) and no focused-control gating (P2) break the full invariant. |
| Opening a clip focuses Piano Roll | OK | `main.rs:2075-2077` sets `EditorFocus::PianoRoll` and stops text input; `piano_roll.rs:382` heading click too. |
| New/Open/Demo reset stale Mixer focus | **Fails** for async paths | P2; menu/palette same-frame rescue works, picker/drop/recovery/media import do not. |
| Arrows on focused slider must not move clip selection | **Fails** | P2; no focus-lock filter on `theme::Slider`; `end_pass` moves focus, next arrow drives editor; raw scans/non-consuming handlers. |
| Text fields swallow shortcuts | Mostly OK, with exceptions | `keyboard_input.rs:10-17`, timeline `:2632-2634`, piano `:875-877` gate on `text_edit_focused`; exceptions: Ctrl+K/F1, Escape after egui clears focus (P2/P3). |
| Escape order innermost-first | **Fails** | P2; no `route_escape`; Help closes and guard cancels on one Esc; CLAP/Tempo ignore; context menus don't consume first. |
| Search filters clear on Escape as on close | Partial | Palette query clears on close; CLAP filter persists (P3). |
| Hover-only controls do not shift neighbours | OK for R/In/M/S/A | Reserved in `timeline.rs:1018-1112`; the hover-only delete ✕ (`:992-1015`) sits in its own right-to-left slot (a display check of long names is still advisable). |
| Floating dialogs scroll/reachable at 960×600/150% | Partial/Unknown | 9dbdb8e fixed Audio/Export/Shortcuts; palette/Missing Media/top bar/status remain (P2/P3). |
| Material 3 via shared `theme.rs` | OK (functional) | `theme::install` + shared widgets; `workspace_focus` is uncalled (`theme.rs:1894-1904`) but the heading dot still communicates focus; no per-widget functional break found. |
| Double-click param reset built-in + CLAP | **Fails** | P3; CLAP sliders and `theme::param` synth/filter rows have no reset; mixer/inspector faders/sends/transport do. |
| Every advertised command wired | **Fails** | `Ctrl+Shift+D` dead outside Timeline; palette automation unseen; docs list Q/Ctrl+L/E where dead. |
| Modal correctness (unsaved/recovery/overwrite) | **Fails for recording**, otherwise OK | Save guard cannot be bypassed by palette/keys/close/drop; recovery modal has no backdrop/Escape bypass; but both omit a live take (P1), and drops can replace a project behind the recovery modal (P3). |

## Checked OK (non-findings worth knowing)

- **Exclusive selection/focus enum:** `EditorFocus` prevents cross-pane Delete; clip/note focus selection is exclusive; Delete is repeat-proof (`timeline.rs:2659`, `piano_roll.rs:938`, test `timeline.rs:4551`).
- **Palette command set:** all 30 `COMMANDS` entries have match arms; record/stop commands go through `toggle_play_or_finish_recording`/`finish_recording`, so palette transport during a take does not bypass it.
- **Save guard:** window X is cancelled and routed to the prompt (`project_files.rs:325-340`); palette and editor keys are blocked (`:62-73`, `main.rs:1366-1372`); drops are refused while `pending_action` is set (`:456-458`); Escape/backdrop cancel safely.
- **Recovery modal:** no `should_close`, so backdrop/Escape cannot dismiss it without Recover/Discard; `blocks_editor_keys` covers it. (Drops are the exception, P3.)
- **Clip-open focus:** double-click/Enter sets PianoRoll and stops text input; tab changes via menu/palette are rescued in the same frame.
- **Track headers:** R/In/M/S/A have reserved width in normal and compact rows; return tracks pad the missing R/In slots (`timeline.rs:1034-1091`).
- **Dialog scroll fixes from 9dbdb8e:** Audio (`audio_settings.rs:25-29`), Export (`project_files.rs:797-801`) and Shortcuts (`main.rs:1197-1200`) now use viewport height; status pill max-width is set on the frame child and the device label has a fixed 240-point budget (`status_bar.rs:99-106`, `:178-186`). Fader label gap widened (`mixer.rs:1214`).
- **Palette keyboard operability:** arrow/Enter selection, `scroll_to_me`, Escape close via `Modal::should_close`, accesskit labels; the palette cannot open over save/export/missing-media/picker dialogs.
- **Accessibility basics:** clips/notes are focusable accesskit widgets with Click actions; sliders expose `WidgetInfo::slider`; transport record button width is pinned and tested at minimum width (`transport.rs:1081`).

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Not checked (other lens) | Read for UI contracts only; no audio/device run. |
| Timing & tempo | Not checked (other lens) | Not exercised in this pass. |
| CLAP & built-in plugins / PDC | At risk (UI surface) | CLAP Parameters window is not a dialog for shortcuts (P2), no reset/DPI scale (P3); hosting/PDC itself not re-audited. |
| Recording, export & file safety | **At risk** | Live take invisible to guards (P1); no discard gesture (P3); export/save dialogs otherwise correctly gated. |
| Persistence & formats | Not checked (other lens) | UI open/save plumbing read; model sanitization not re-audited. |
| DSP correctness | Not checked (other lens) | Not in scope. |
| UI focus, shortcuts & DPI | **At risk** | Arrow/focus double-act, no Escape/popup router, repeat chords, stale focus, dead Ctrl+Shift+D, layout budgets. |
| Undo / clipboard / automation | At risk (UI surface) | Undo during recording (P1), invisible automation toggle (P2); full history audit belongs to lens 08. |
| Perf & scalability | Not checked | Repaint/alloc rates noted below but not profiled. |
| Tests & CI | Not checked | No cargo/test run by this agent; UI has tests for Delete repeat, accesskit, export dialog and focus retention, but none for the P2 key-routing cases. |

## Prior audit re-verification (UI items only)

The two root `DEEP_ANALYSIS-2026-12-08*.md` files audit `f8258ab` (36+ commits ahead); their looped-clip, Note FX, Sampler/EQ/Limiter, groups, sidechain, touch/latch and stem items are **Obsolete here — features absent**, not “Done”. `AUDIT_FINDINGS.md` is absent from this tree.

| Prior UI claim (audit/2026-12-08/07 and 10-agent synthesis) | Verdict at 9dbdb8e | Current evidence |
| --- | --- | --- |
| Held Space/Ctrl chords repeat | **Still open** | P2; `keyboard_input.rs:36,48-65`, `timeline.rs:406,2636`, `main.rs:1602`; egui `consume_key` includes repeats. |
| Recording/project-replacement guard blind to a take | **Still open (worse: Save-mid-take clears dirty)** | P1; `project_files.rs:198,253,307,328`; `main.rs:881-936`; no guard in `Drop`. |
| Arrow ownership/focused-slider one-step | **Still open, refined** | P2; timeline `request_focus` + egui `end_pass` skip; no focus-lock filters. |
| Escape has no router / dialogs ignore it | **Still open** | P2; `keyboard_input.rs:68`, `main.rs:1230`, missing handlers; no `route_escape`. |
| `Ctrl+Shift+D` dead outside Timeline | **Still open** | P2; sole handler `timeline.rs:2632-2644`. |
| Stale `EditorFocus::Mixer` after picker/drop/recovery | **Still open** | P2; `replace_project` line 263, media 257, rescue 2006. |
| Space hijacks focused-button activation | **Still open** | P2; Space consumed before widgets. |
| Palette “Toggle volume automation” invisible | **Still open** | P2; `command_palette.rs:200`. |
| CLAP Parameters window not in editor-key block list | **Still open** | P2; `clap_ui.rs:555`, dialog temp 1366 excludes `editor_slot`. |
| CLAP param filter persists / no double-click reset | **Still open** | P3; `clap_ui.rs:572`, `:643`; inspector/built-in resets also partial. |
| Inspector rename commits on Escape | **Still open** | P3; `track_inspector.rs:151-168`. |
| Ctrl+K re-press wipes query / steals text focus | **Still open** | P3; `command_palette.rs:10-13,51-55`; F1 line 1602. |
| Shortcut help documents dead/misgrouped keys | **Still open** | P3; `main.rs:1164` Q, Ctrl+L/E parsed-ignored (`piano_roll.rs:940-955`), missing Alt+Up/Down/Ctrl+K. |
| Small-window dialog heights | **Partially Done** | Done: Audio/Export/Shortcuts viewport-based (`audio_settings.rs:25-29`, `project_files.rs:797-801`, `main.rs:1197-1200`). Still open: palette 320 (`command_palette.rs:96-97`), Missing Media 300/no max (`project_files.rs:1027-1036`), top/status budgets (P2/P3). |
| Status pill width containment | **Done** | `status_bar.rs:99-106` child max-width; device label fixed at `:178-186`; residual whole-row budget remains P2. |
| Drag release outside window / Alt+Tab note hang | **Unknown/unverified** | No display run; code unchanged (`timeline.rs:2032`, `recording.rs:807-829`). |
| Idle 100 ms repaint / `poll_recording` Vec per frame | **Still open (P3)** | `main.rs:1348-1359`; `recording.rs:729`; not measured. |
| Piano roll refits row height on window resize | **Still open (P3)** | `piano_roll.rs:692-705`. |
| Keyboard-only track delete/move, automation points | **Still open (P3)** | No keyboard opener in `timeline.rs:883-891`/`:992`; automation is pointer-only. |
| Synthesis cross-lens P1-4: clip-process freeze panic | **Still open** | `clip_process.rs:199-214` `expect` after `audio_clip` passes on a frozen track; `track_render.rs:73-109` does not block freeze during `clip_process`. Verified static; not counted as a UI-lens finding. |
| Synthesis cross-lens P2-12: native CLAP editor scale | **Still open** | P3; `clap_host.rs:950-969`, `:535`. |
| Regressed items | **None found** | Same HEAD as the prior UI audit; substantive items remain open, none newly broken here. |

## Recommended sequence

1. **Recording guards (P1):** one predicate family in `request_project_action`, the close poll, `perform_undo/redo/jump_history`; Guard-Save finishes the take with normal snapshot/dirty bookkeeping; CountIn cancellable; test clean/dirty/save-mid-take/X.
2. **One input dispatcher (arrow/focus, Escape routing, repeat chords, Space/Enter):** consume-based routing for arrows/Space/Enter; repeat:false for toggles; focus-lock filters on sliders/clips/notes; remove `request_focus` from arrow navigation; `route_escape` (popup → modal → rename → floating window → panic) and include Help/CLAP/Tempo in the destructive-shortcut block. This fixes the largest class with one refactor and enables reliable tests.
3. **Focus lifecycle + advertised commands (stale focus, Ctrl+Shift+D, palette automation):** set `editor_focus` in `replace_project`/media import; hoist Ctrl+Shift+D; make palette automation reveal its lane; test each from Mixer/PianoRoll/Arrange.
4. **Text/parameter polish (CLAP reset/filter, inspector cancel, Ctrl+K/help):** CLAP `.reset(default)` and filter clearing; inspector cancel; built-in param resets; correct the shortcut table and Ctrl+K behavior.
5. **Small-window/DPI (top chrome, residual dialog heights, native CLAP scale):** replace fixed top/status/palette/Missing Media budgets with measured/reflowed layouts; capture at 960×600@150% and 800×480@150%; pass `set_scale` to native CLAP editors.
6. **Manual/ear checks** after the above: drag release outside, Alt+Tab note release, screen-reader pass, long-name hover delete, mixer clip-light row feel.

## Files read

All 60 `.rs` files were opened. Depth is stated honestly: “full” means line-read in chunks (tests may be skimmed); “targeted” means the module was read around the UI-facing handlers/contracts plus grep for all references, not every paint helper line. No file is omitted.

**daw-ui (26):** `main.rs` 3024 full · `timeline.rs` 5650 targeted (toolbar 340-520, headers 700-1459, ruler 2215-2284, shortcut/rename 2600-2886, navigate/zoom 2860-3059, clip registration/menu 4230-4329, test inventory 4450+) · `piano_roll.rs` 3441 targeted (toolbar 270-470, grid/interactions 660-1205, zoom/actions 1207-1316, note paint/focus 2100-2179, test inventory 2827+) · `theme.rs` 2835 targeted (search 900-1019, param/reset 1735-1845, focus widgets 1880-1905, Slider 1973-2220, test inventory 2635+) · `mixer.rs` 1682 targeted (strip 109-1088, sliders/fader 1091-1209, test inventory 1586+) · `transport.rs` 1212 targeted (record 220-400, master 690-790, test inventory 1080+) · `project_files.rs` 1264 full · `recording.rs` 986 targeted (state 1-260, start/finish 280-476, input 482-568, take write 610-721, poll/panic 723-839, helper/test inventory 839-935) · `clap_ui.rs` 813 full · `track_inspector.rs` 674 targeted (1-659; tail/tests) · `keyboard_input.rs` 339 full · `clipboard.rs` 542 targeted (120-349; opening/test tail) · `command_palette.rs` 242 full · `tempo_lane.rs` 265 full · `status_bar.rs` 367 full · `audio_settings.rs` 254 full · `app_settings.rs` 167 full · `capture.rs` 120 full · `clip_edit.rs` 251 full · `clip_process.rs` 303 full · `engine_commands.rs` 212 full · `media.rs` 310 full · `midi_input.rs` 65 full · `plugin_worker.rs` 231 full · `clap_sync.rs` 308 full · `track_render.rs` 368 full.

**daw-core (10):** `model.rs` 3166 full (1-2166 + tests inventory) · `command.rs` 818 full · `time.rs` 568 full · `tempo.rs` 471 full · `history.rs` 457 full · `midi.rs` 407 full · `shared.rs` 116 full · `intervals.rs` 87 full · `file_io.rs` 76 full · `lib.rs` 43 full.

**daw-engine (14):** `graph.rs` 3287 targeted (channels 1-120, mixer/AudioEngine 778-1027, command/MIDI drains 1140-1519; tests inventory) · `clap_host.rs` 3028 targeted (host handlers 445-680, instance/UI 684-1123, node params 1116-1305, rack commands 1714+; tests inventory) · `sequencer.rs` 1278 full (1-595 + tests inventory) · `export.rs` 1094 full (1-572 + tests inventory) · `audio_file.rs` 700 full (1-524 + tests inventory) · `synth.rs` 646 full (1-527 + tests inventory) · `fx.rs` 816 full (1-565 + tests inventory) · `audio_input.rs` 483 full (1-338 + tests inventory) · `audio_edit.rs` 447 full (1-255 + tests inventory) · `midi_in.rs` 364 full · `metronome.rs` 359 full · `host.rs` 288 full · `tempo_clip.rs` 184 full · `lib.rs` 45 full.

**daw-plugins (9):** `framework.rs` 600 full · `lib.rs` 396 full · `drums.rs` 357 full · `keys.rs` 234 full · `reverb.rs` 172 full · `dsp.rs` 164 full · `delay.rs` 118 full · `compressor.rs` 112 full · `chorus.rs` 107 full.
**overdaw-clap (1):** `lib.rs` 6 full.

**Manifests/build/docs:** root `Cargo.toml` 36; `crates/{daw-core,daw-engine,daw-ui,daw-plugins,overdaw-clap}/Cargo.toml` 12/31/25/13/14; `.github/workflows/ci.yml` 32; `scripts/build-overdaw-clap.ps1` 15, `.sh` 15, `scripts/install-free-clap-plugins.ps1` 141; `plugins/README.md` 2618 bytes, `plugins/free-clap-plugins.json` 205; skill refs `architecture-map.md` 70, `checklists.md` 196, `report-template.md` 74; root `DEEP_ANALYSIS-2026-12-08.md` 347, `-codex.md` 299, `-synthesis.md` 215. `Cargo.lock`, fonts/assets and `.ttf` glyph contents were not semantically audited.

## Not checked

- **No GUI, no cargo, no tests run by this agent.** All findings are static code/egui-source traces; the parent owns fmt/clippy/test gates. No headless egui replica was run this pass.
- **DPI/visual pass:** exact 960×600/125–150% overlap, top-bar hit targets, status-bar collision, palette/Missing Media reachability, hover paint, long track names and focus rings are marked Unknown/Likely with explicit manual tests.
- **Input/device pass:** real OS key-repeat rate, drag release outside the window, Alt+Tab held-note release, native CLAP editor DPI/scale, screen-reader (accesskit) announcements, and audio monitoring are not exercised.
- **Cross-lens:** engine/CLAP/PDC, persistence, undo internals, DSP and performance were only read as far as UI contracts require; the clip-process freeze panic and native CLAP scale are re-verified only statically. Feature-gated backends (`jack/asio/pipewire/realtime*`) and macOS/Windows builds were not compiled.
- `scripts/metrics.ps1` (referenced by the skill/architecture map) is **absent** in this tree, so no metrics run; `Cargo.lock` structure, font binaries and third-party plug-in binaries not inspected. Root prior audits target `f8258ab`; their absent-feature items are marked Obsolete rather than re-tested.

## Appendix — metrics

Not run. Repository inventory from `find`/`wc`: 60 `.rs` files, 47,419 lines (workspace source; 87 files / ~49k lines including tests/docs per prior synthesis). Largest: `timeline.rs` 5650, `piano_roll.rs` 3441, `graph.rs` 3287, `model.rs` 3166, `clap_host.rs` 3028, `main.rs` 3024, `theme.rs` 2835, `mixer.rs` 1682, `sequencer.rs` 1278, `project_files.rs` 1264, `transport.rs` 1212.
