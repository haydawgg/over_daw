# OverDAW UI behaviour audit — focus, shortcuts, DPI/layout (lens 07, checklist 7)

- **Scope:** `crates/daw-ui/*` deep-read; egui focus ownership (Space/arrows/Escape/Delete under text field / piano roll / timeline / mixer / modal / plug-in editor / command palette), shortcut conflicts & duplication, Escape priority, DPI/small-window layout (re-verifying commits `9dbdb8e`, `92727ab`, `1cec442`), drag edge cases, per-frame polling, keyboard-only paths. Non-UI crates skimmed for UI-adjacent contracts (telemetry, commands, settings).
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog scroll heights". `git status` at start: clean except untracked `.opencode/` and root `DEEP_ANALYSIS-2026-12-08*.md` (pre-existing, not trusted/overwritten). No source files modified by this audit.
- **Commands run:** `cargo test -p daw-ui` (via `~/.cargo/bin/cargo`) — **67 passed, 0 failed**. `git show 9dbdb8e` inspected. Eg​ui 0.38 semantics verified in the vendored registry source (`input_state/mod.rs`, `memory/mod.rs`, `context.rs`, `containers/modal.rs`). One headless replica experiment (slider focus/arrow behaviour, §F3) run in `/tmp`, deleted afterwards; not a repo test. No GUI was launched — anything needing eyes/DPI/a display is marked **Unknown** with the exact manual test.
- **Files read:** 60 `.rs` files exist under `crates/*/src` (prompt said 56; `find` says 60). **Deep-read (26, all `daw-ui`):** `main.rs` (3024), `timeline.rs` (5650), `piano_roll.rs` (3441), `theme.rs` (2835), `mixer.rs`, `transport.rs`, `project_files.rs`, `recording.rs`, `clap_ui.rs`, `track_inspector.rs`, `keyboard_input.rs`, `clipboard.rs`, `clip_edit.rs`, `clip_process.rs`, `command_palette.rs`, `tempo_lane.rs`, `status_bar.rs`, `audio_settings.rs`, `app_settings.rs`, `capture.rs`, `clap_sync.rs`, `engine_commands.rs`, `media.rs`, `midi_input.rs`, `plugin_worker.rs`, `track_render.rs`. **Skimmed (34):** all of `daw-core` (10), `daw-engine` (14), `daw-plugins` (9), `overdaw-clap` (1) — module docs + public API + targeted greps for UI contracts (full reads of the small ones: both `lib.rs` files, `file_io.rs`, `intervals.rs`, `shared.rs`, `overdaw-clap/lib.rs`). **Skim ≠ deep** for `model.rs`/`graph.rs`/`clap_host.rs` interiors; flagged where relevant. Also read: root `Cargo.toml` + all 5 crate `Cargo.toml`s; `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`.

## Executive summary

Routing is better than its size suggests: a single `EditorFocus` enum plus a `dialog_keyboard_id` temp flag gate most pane shortcuts, text fields are reliably excluded, and the save-guard/recovery/palette cannot be bypassed from the keyboard. The weaknesses are mechanical, not architectural: toggle chords use repeat-inclusive `consume_key` (holding Space/Ctrl+Z repeats), arrow ownership depends on draw order and egui's cardinal focus navigation rather than explicit focus, and Escape has no router — every layer `key_pressed`-scans independently, so one Escape can close a window *and* cancel a rename *and* panic notes, while other windows ignore Escape entirely. Two advertised paths are dead or invisible (Ctrl+Shift+D outside Timeline focus; palette "Toggle volume automation" never reveals its lane), project replacement is blind to an in-progress take on a clean project, and the DPI fixes in `9dbdb8e` cover three dialogs but not the palette modal, Missing Media, or the 3-column Shortcuts grid. No P0s. Top fixes: repeat-proof toggle chords, a central `route_escape`, and including `recording.session` in the replacement guards.

## Focus / shortcut routing map

Gatekeepers: `editor_shortcuts_allowed` (`crates/daw-ui/src/main.rs:2655`, requires OS-window focus and `dialog_keyboard_id` temp unset); that temp is set in `main.rs:1366` from `blocks_editor_keys()` (`project_files.rs:62`: pending save-guard action, file picker, active picker, Export open, Missing Media open, recovery snapshot pending) + audio-settings + compact inspector, and forced true by the palette (`command_palette.rs:61`). Frame order in `main.rs:1377` (palette → global keys → panels/inspector → timeline → piano/mixer → audio settings → CLAP-editor window → shortcuts window → file workflows) decides several races below. There is **no** `route_escape` function anywhere (grep: 0 hits).

| Key | Text field focused | Palette open | Save-guard / recovery modal | Timeline focus | Piano-roll focus | Mixer tab | CLAP params window open |
|---|---|---|---|---|---|---|---|
| Space | typed (`keyboard_input.rs:11` early-out) | typed in search | blocked (dialog temp) | Play/pause, consume incl. repeat (`keyboard_input.rs:65`) | same | same | Play/pause behind window — window not in any block list (`clap_ui.rs:555`) |
| Escape | cancels rename (`timeline.rs:958,2841`; mixer `358`) but **commits** inspector name (`track_inspector.rs:161`) | closes palette, `consume_key` in egui Modal (`command_palette.rs:114`) | save-guard cancels (`project_files.rs:540`); recovery: **no Esc path** (`555`) | panic notes (`keyboard_input.rs:68`, non-consuming) | same | same | panic fires, window stays (no handler) |
| Delete/Backspace | edits text | edits search (panes gated off) | blocked | deletes clips, repeat-proof (`timeline.rs:2659`) | deletes notes, repeat-proof (`piano_roll.rs:938`) | nothing (no handler) | deletes notes/clips behind window if pane focus set |
| Arrows ←/→/↑/↓ | carets / DragValue step | consumes ↓/↑ selection (`command_palette.rs:87`) | blocked | prev/next clip/track, alt=nudge (`timeline.rs:2879`), repeat-proof scan | transpose/nudge notes, consuming, repeat-inclusive (`piano_roll.rs:900`) | theme-slider step if slider focused (`theme.rs:2148`) | double-fire or starved, see F3 |
| Ctrl+Z/Y/S | blocked (global) | blocked (dialog temp) | blocked | undo/redo/save, consume incl. repeat (`keyboard_input.rs:48`) | same | same | same (behind window) |
| Ctrl+K | **opens palette** (not text-gated, `command_palette.rs:51`) | re-opens = clears query (`54`→`10`) | blocked (`blocks_editor_keys`) | opens palette | opens palette | opens palette | opens palette |
| Ctrl+T | blocked | blocked | blocked | adds track (`timeline.rs:403`) | adds track (timeline handler, no focus check) | adds track (`keyboard_input.rs:33`, Mixer-only) | adds track |
| Ctrl+Shift+D | blocked | blocked | blocked | duplicates track (`timeline.rs:2636`) | **dead** | **dead** (advertised `mixer.rs:318`) | dead |
| F1 | toggles shortcuts (**not** gated, `main.rs:1602`) | toggles behind palette | toggles over modal | toggles (consume, repeat-inclusive) | same | same | same |
| Enter | commits text | runs selected command (`command_palette.rs:93`) | activates focused button | opens clip editor (`timeline.rs:2710`) | nothing (note editor is mouse/DragValue) | activates focused button | activates focused button |
| Ctrl+A/C/X/V/D/L/E/J, Q, 1/2/3, M, F2 | text editing | n/a (search text) | blocked | clips (`timeline.rs:2658` via `clipboard.rs:147`) | notes (`piano_roll.rs:937`); L/E parsed but ignored | dead except global Ctrl+Z/S | pane handlers still fire |

## Findings

### P1 — Held Space / Ctrl chords repeat: playback flickers, undo overshoots, tracks multiply

- **Where:** `crates/daw-ui/src/keyboard_input.rs:48` (Ctrl+Shift+Z/Z/Y/S), `:65` (Space), `:36` (Ctrl+T, Mixer), `crates/daw-ui/src/timeline.rs:406` (Ctrl+T), `crates/daw-ui/src/main.rs:1602` (F1) — all `consume_key`. Contrast the repeat-proof helper already in-tree: `key_pressed_once` (`main.rs:2663`, `repeat:false`) used for Delete (`timeline.rs:2659`, `piano_roll.rs:938`) with an explicit regression test `held_delete_repeat_removes_only_one_clip` (`timeline.rs:4551`).
- **Confidence:** Verified — egui 0.38 `input_state/mod.rs:743` documents `consume_key` = "Includes key-repeat events"; `count_and_consume_key` (`:712`) matches any `pressed:true` event regardless of `repeat`. OS key-repeat therefore re-fires these handlers every repeat event.
- **Repro:** Click a clip in the arrangement → **hold Space ~1 s** → play/pause toggles repeatedly; final state depends on repeat-count parity. Hold **Ctrl+Z** → multiple undos. Hold **Ctrl+T** (arrangement or mixer) → tracks appended until `MAX_TRACKS`. Hold **F1** → shortcuts window flickers.
- **Impact:** Lost edits (undo overshoot), surprise track spam, unusable Space-hold. Piano-roll arrow stepping (`piano_roll.rs:900`, also repeat-inclusive consume) is the one place repeat is desirable — keep it there.
- **Fix direction:** Scan toggle-type chords with a `repeat:false` event test (mirror `key_pressed_once`, but still remove the event so focused widgets don't also act), keeping consuming semantics only for arrows/palette navigation. Add a held-Space / held-Ctrl+Z timeline-style test next to `held_delete_repeat_removes_only_one_clip`.

### P1 — Project-replacement and window-close guards cannot see an in-progress take

- **Where:** `crates/daw-ui/src/project_files.rs:328` (close gate: `is_dirty || gesture_in_progress || export.is_running()`), `:198` (`request_project_action` same test), `:253` (`replace_project` sets `recording.session = None`). Take audio/notes live only in `RecordSession` (`recording.rs:32`) until `finish_recording` commits them — the project stays clean throughout a take.
- **Confidence:** Verified (code path).
- **Repro:** Open a saved (clean) project → arm a track → Record → play notes (or let an audio take run) → click the window **X**, or File ▸ New/Open/Demo, or **drop a `.json` project file** onto the window (`handle_dropped_files`, `project_files.rs:459`) → app exits / project is replaced with **no save prompt**; the buffered take is silently discarded. (On a dirty project the guard does prompt — the hole is specifically clean-project + active session.)
- **Impact:** Lost take with no warning — the exact failure the save guard exists to prevent.
- **Fix direction:** Add `recording.session.is_some()` to both gates (treat count-in as cancellable-without-prompt if desired, but a `Recording` phase must prompt or finish-and-keep). Route the drop path through the same check. Test: clean project + fake session → `request_project_action(New)` sets `pending_action`, doesn't replace.

### P2 — Arrow-key ownership is draw-order dependent; a focused slider keeps focus for exactly one step

- **Where:** theme slider arrows consume only when focused (`crates/daw-ui/src/theme.rs:2148`); timeline arrows scan without consuming (`timeline.rs:2886` `key_pressed_once`, ruler `:2238`); piano arrows consume (`piano_roll.rs:900`); CLAP editor window drawn **last** (`main.rs:2496`, after both panes); egui cardinal focus navigation (`memory/mod.rs` `end_pass`: focus moves to the widget in the arrow direction unless a focus-lock filter is set — `theme::Slider` sets none, grep `set_focus_lock_filter` in `daw-ui`: 0 hits).
- **Confidence:** Verified for the slider-focus-loss half (headless replica of the theme-slider pattern against egui 0.38: click/focus slider → ArrowRight nudged value 0.50→0.51 **and** slider lost focus; second ArrowRight did nothing). Verified by draw order + egui source for the double-fire/starve halves; the piano-note variant (transpose then focus jumps to neighbouring note, whose `gained_focus` collapses selection at `piano_roll.rs:2139`) is Likely by the same mechanism.
- **Repro (three faces):** (a) Inspector ▸ Volume slider → click it → ArrowRight: nudges once, focus ring vanishes; ArrowRight again: nothing. (b) Open a CLAP **Parameters…** window, click a parameter slider, press ArrowUp with notes selected in the piano roll → notes transpose (piano consumed first; slider starved) — or with a clip selected in the arrangement → clip selection moves **and** slider nudges (timeline scan doesn't consume, slider sees the event second). (c) Tab-focus a piano note → ArrowUp: transposes, then focus/selection jumps.
- **Impact:** Keyboard parameter editing is effectively one-step; the checklist invariant "arrows on a focused slider must not also move clip selection" holds only for panes drawn *before* the control (inspector/transport, protected by order + consume), not for the CLAP window drawn after.
- **Fix direction:** Set a focus-lock filter (`EventFilter` excluding arrows) on `theme::Slider` (and piano note/clip widgets that handle arrows themselves), or check `ctx.text_edit_focused`/focused-widget ownership before pane arrow handlers. Centralising arrow dispatch in one place (see F4) prevents the order dependence.

### P2 — Escape has no priority router: one press can do three things, or nothing

- **Where:** non-consuming `key_pressed(Escape)` at `keyboard_input.rs:68` (panic), `main.rs:1230` (shortcuts window, drawn last at `:2497`), `main.rs:1665` (title draft), `timeline.rs:958` (track rename), `:2780` (marker rename), `:2841` (clip rename), `mixer.rs:358` (strip rename); missing entirely in `tempo_lane.rs:185` (Tempo Change window), `audio_settings.rs:19`, `project_files.rs:792` (Export), `:1027` (Missing Media), `clap_ui.rs:555` (CLAP editor — also absent from every block list). `blocks_editor_keys` (`project_files.rs:62`) and the `dialog_keyboard_id` temp (`main.rs:1366`) omit `show_shortcuts` and `clap.editor_slot`.
- **Confidence:** Verified (code + egui Modal source: `should_close` *consumes* Escape — `containers/modal.rs:151` — which is why palette/save-guard behave; everything else scans).
- **Repro:** (i) F1 (shortcuts) → hold a computer-key/piano note → **Esc**: notes panic *and* help closes (expected: close help only). (ii) F2-rename a track → F1 → **Esc**: rename draft is discarded *and* help closes. (iii) Tempo lane ▸ double-click a point → **Esc**: notes panic, tempo window stays open. (iv) Audio & MIDI Settings / Export WAV / Missing Media → **Esc**: nothing happens (panic is correctly blocked, but the window doesn't close). (v) CLAP Parameters… → **Esc**: panic, window stays.
- **Impact:** Draft loss, surprising note-kill, windows that feel unresponsive to the universal "back out" key. Innermost-first order (checklist 7) currently emerges by accident from draw order and the text-focus gate.
- **Fix direction:** One `route_escape` pass at frame start: popover/menu → modal (`should_close`) → inline rename → floating window (shortcuts/audio/export/clap/tempo) → panic. Make each consumer consume. Add `show_shortcuts` and `clap.editor_slot` handling to the dialog flag so Esc in those windows can't also reach panes.

### P2 — Ctrl+Shift+D ("Duplicate track") is dead everywhere except Timeline focus

- **Where:** sole handler `crates/daw-ui/src/timeline.rs:2636`, gated on `*editor_focus == EditorFocus::Timeline` (`:2632`). Advertised at `command_palette.rs:25`, `mixer.rs:318` (mixer strip menu's shortcut text), `timeline.rs:826`, shortcuts window `main.rs:1135`.
- **Confidence:** Verified (grep: one handler site; `keyboard_input.rs` handles only Ctrl+T in Mixer, `piano_roll.rs` parses Ctrl+D as duplicate-notes via `clipboard.rs:163` where `command_only()` excludes Shift).
- **Repro:** Mixer tab → **Ctrl+Shift+D**: nothing. Arrangement tab → click a piano-roll note (focus = PianoRoll) → **Ctrl+Shift+D**: nothing (Ctrl+D duplicates the notes instead).
- **Impact:** Advertised shortcut silently dead in two of three contexts; the mixer menu even prints it next to the button it annotates.
- **Fix direction:** Hoist to `keyboard_input.rs` beside Ctrl+T (Mixer path) with the same any-pane preconditions as timeline's Ctrl+T (`:403`), or drop the shortcut text from mixer/palette until wired. Note Ctrl+T's split implementation (Mixer-only in `keyboard_input.rs:33`, any-pane in `timeline.rs:403`) is the pattern to unify.

### P2 — Stale `EditorFocus::Mixer` after opening a project via picker / drop / recovery

- **Where:** `replace_project` forces `bottom_tab = PianoRoll` but never touches `editor_focus` (`project_files.rs:263`, `192`); the rescue at `main.rs:2006` only fires when the tab changes *before* the central panel draws that frame. Picker completion (`main.rs:2513` end-of-frame), drag-drop (`:2512`), recovery restore and save-guard discard (both via `show_file_workflows`, end-of-frame) miss it. Menu/palette paths are rescued same-frame — verified by the ordering.
- **Confidence:** Verified (frame-order trace).
- **Repro:** Mixer tab → File ▸ Open… → pick a project (or drop a `.json`) → arrangement appears with **neither** pane focus dot lit (`theme.rs:1813`) → Delete / Ctrl+A / arrows do nothing until you click a clip or Tab to one (`register_clip` gained-focus sets `Timeline`, `timeline.rs:4262`).
- **Impact:** Keyboard dead until first click on the most common project-open path; looks like the app "ate" the keystrokes.
- **Fix direction:** Set `editor_focus = EditorFocus::Timeline` (or PianoRoll) inside `replace_project` itself; delete reliance on the tab-change rescue for this path.

### P2 — Space hijacks activation of the focused button (keyboard-only friction)

- **Where:** `keyboard_input.rs:65` consumes Space at `main.rs:1378`, before every widget is drawn. Eg​ui activates a focused click-sense widget on Space via `input.key_pressed(Space)` at interact time (`context.rs:1780`) — the event is already removed.
- **Confidence:** Verified mechanism (egui source + call order).
- **Repro:** Tab to any toolbar button / segmented option / switch (e.g. Export) → **Space**: playback toggles, button doesn't activate. **Enter** works. Screen-reader and keyboard conventions both expect Space to activate.
- **Impact:** Keyboard-only users must discover Enter-only activation; focused-control workflows (menus, dialogs) feel broken. (Space-to-play is a legitimate DAW convention — the finding is that it wins even when a *control* has focus, contrary to checklist 7's "focused control first".)
- **Fix direction:** If `ctx.memory.focused()` is a click-sense control (not a clip/note/slider), let Space reach it and require click-away/Escape to return Space to transport; or document Enter. At minimum, don't consume Space while a popup menu is open.

### P2 — Palette "Toggle volume automation" flips an invisible lane

- **Where:** `command_palette.rs:200` toggles `track.volume_automation.enabled` only. Revealing a lane requires `automation_view.insert(...)`, done by the header A-button (`timeline.rs:1109`), track menu (`:859`) and CLAP automate button (`clap_ui.rs:703`) — none used here. No status message either.
- **Confidence:** Verified (absence).
- **Repro:** Ctrl+K → "Toggle volume automation" → Enter: nothing visibly changes when the lane is hidden (the usual case); undo history *does* record it (`:207`), so an invisible edit entered the stack.
- **Impact:** Command appears broken; invisible undo steps confuse History.
- **Fix direction:** Insert `AutoParam::Volume` into `timeline.automation_view` (and switch tab to arrangement), mirroring the A-button.

### P2 — CLAP Parameters window is not in any editor-key block list

- **Where:** `clap.editor_slot` window (`clap_ui.rs:555`) drawn at `main.rs:2496`; neither `blocks_editor_keys` (`project_files.rs:62`) nor the dialog temp (`main.rs:1366`) includes it. Only its filter TextEdit (`:572`) incidentally gates via `text_edit_focused`.
- **Confidence:** Verified.
- **Repro:** Open Parameters… for a plug-in → click a parameter slider (not the filter) → **Delete** with piano notes selected: notes are deleted behind the window; **Space** toggles playback; **Esc** panics notes (F4). Arrow behaviour is covered in F3.
- **Impact:** Destructive pane shortcuts fire while the user's focus is ostensibly in the plug-in window.
- **Fix direction:** Treat open `editor_slot` like audio settings in the dialog temp (block pane/global edits), or explicitly document it as a non-modal peer window and make its sliders win arrows (F3) — but Delete-behind-window should not survive either choice.

### P2 — No keyboard path to delete/move tracks; automation points are mouse-only

- **Where:** track delete = hover-only ✕ (`timeline.rs:992`, gated `row_hovered`, absent in compact rows) or right-click menus (`timeline.rs:814`, `mixer.rs:309` — egui context menus open on secondary click only); track move = drag (`timeline.rs:1121`) or menu items; automation points = click/drag/double-click on the lane (`timeline.rs:3702`), with no focusable/accesskit widget per point (contrast clips `timeline.rs:4255` and notes `piano_roll.rs:2133`, which do expose widgets).
- **Confidence:** Verified (absence of keyboard openers/handlers).
- **Repro:** Keyboard-only: select a track, try to delete it — no key or Tab-reachable control exists (duplicate exists only per F5, move not at all). Try to add an automation point by keyboard — impossible (A-button reveals the lane, then mouse is required).
- **Impact:** Critical track operations and all automation editing are pointer-mandatory.
- **Fix direction:** Keyboard opener for the track context menu on focused headers (e.g. Menu key / Shift+F10 via egui `Secondary` keyboard equivalent) or a Track menu in the menu bar; long-term, focusable automation points. At minimum add a Delete-with-modifier for the selected track when the header has focus.

### P2 (Unknown — needs a display) — Remaining fixed-height dialogs vs 150% + minimum window

- **Where:** fixed after `9dbdb8e` (viewport-based): Audio & MIDI (`audio_settings.rs:25`), Export (`project_files.rs:797`), Shortcuts scroll (`main.rs:1200`), status pill (`status_bar.rs:104`). **Not** updated: palette Modal scroll `max_height(320)` fixed (`command_palette.rs:97`, total modal ≈380pt vs a 480pt-min window at 150% zoom = 320pt of points); Missing Media window has **no** `max_height` (`project_files.rs:1027`) with fixed 300pt scroll (`:1036`); Shortcuts window uses `ui.columns(3)` (`main.rs:1202`) inside a vertical-only scroll — no horizontal escape at narrow widths; Edit ▸ History menu scroll `max_height(420)` fixed (`main.rs:976`); CLAP editor inner scroll has no `max_height` at all (`clap_ui.rs:580`, relies on window max `:560`); compact inspector window likewise (`track_inspector.rs:28` vs `:81`). Min window is 800×480 (`main.rs:123`); persisted zoom clamps to 2.5× (`app_settings.rs:93`). Eg​ui `Window` itself clamps on screen, so several of these may degrade gracefully — hence Unknown, not Verified.
- **Confidence:** Unknown — needs manual runs (no GUI launched in this audit).
- **Manual tests:** (1) Window 800×480, View ▸ Zoom In to 150%, Ctrl+K — is the search field and first/last command reachable/scrollable? (2) Same size/zoom, File ▸ Missing Media with ≥20 missing files — can the window be scrolled to its close button? (3) F1 at 800×480 @150% — is the third column (Computer keyboard group) reachable? (4) Edit ▸ History with ≥40 edits at minimum height. (5) Resize-to-minimum *while* audio settings / CLAP editor open (pivot-anchored at `audio_settings.rs:21`) — controls reachable?

### P3 — Inspector rename commits on Escape; CLAP filter doesn't clear on Escape

- **Where:** inspector name `lost_focus` commit with no Escape check (`track_inspector.rs:161`); egui clears focus on Escape (`memory/mod.rs:614`), so Esc = commit — opposite of timeline/mixer/clip/marker/project-title renames which all check `cancel` first (`timeline.rs:958` etc.). CLAP param filter (`clap_ui.rs:572`) has no Escape handling; the themed `search_field` clear is button-only (`theme.rs:946`). Checklist 7: "search filters clear on Escape exactly as on close."
- **Repro:** Inspector: click track name, type junk, Esc → junk kept. CLAP editor: type filter text, Esc → focus drops, filter (and hidden params) remain.
- **Fix:** Mirror the rename `cancel` pattern in the inspector; clear `param_filter` on Escape in the CLAP window.

### P3 — Shortcuts window documents behaviours that don't exist (and omits ones that do)

- **Where:** `main.rs:1164` lists Q under "Editing (both editors)" but Q exists only in piano roll (`piano_roll.rs:950`); Ctrl+L/Ctrl+E are parsed in piano roll (`clipboard.rs:165`) then ignored (`piano_roll.rs:940` handles neither) — dead keys pressed in PianoRoll focus. Piano arrow transpose/nudge (`piano_roll.rs:891`) and Alt+↑/↓ track-move (`timeline.rs:2927`) are undocumented. Tempo editor: Enter in its DragValue (`tempo_lane.rs:198`) doesn't Apply/close — only the Apply button (`:206`) commits.
- **Fix:** Correct the groups; either wire Ctrl+L (loop over selected notes' span) in piano roll or stop parsing it there.

### P3 — Ctrl+K re-press clears the palette query instead of toggling it closed

- **Where:** `command_palette.rs:54` → `open()` resets `query`/`selected` (`:10`). Ctrl+K is also not text-gated (`:51` checks only `blocks_editor_keys`/audio settings), so it steals focus from a rename in progress — and its Escape then also cancels that rename (F4).
- **Repro:** Ctrl+K, type "export", Ctrl+K again → query wiped, palette stays open.
- **Fix:** Toggle: if palette open, close (query=None) instead of reopening.

### P3 — Idle/playback repaint polling is constant-rate; recording allocates per frame

- **Where:** `main.rs:1348`: `request_repaint_after(16ms)` while playing/voices/meters/export/MIDI-recent, else **100ms forever** (10 fps idle wakeups, UI thread). `poll_recording` allocates `Vec::new()` every logic frame even idle (`recording.rs:729`); `theme::pulse` requests 33ms repaints while recording (`theme.rs:2629`, called `transport.rs:288`). Mitigating checked-OK: whole-project undo clone is skipped on hover-only frames (`main.rs:1383`, tested `hover_only_frames_skip_the_undo_snapshot`); CLAP param refresh throttled to 4 Hz (`clap_ui.rs:506`).
- **Confidence:** Likely (rates are code-verified; CPU impact unmeasured — no profiler run).
- **Fix:** `Vec::with_capacity` reuse / take-and-clear buffer in `poll_recording`; consider raising idle interval when nothing is dirty (status expiry already handles its own timing).

### P3 — Piano roll refits row height on any window resize, discarding manual pitch zoom

- **Where:** `piano_roll.rs:692` — a height change alone re-runs the fit (`row_height = min(15, …)`, `:703`), even after Ctrl+Shift+wheel pitch zoom (manual intent only clears `fitted_height` on edit gestures, `:689`).
- **Confidence:** Verified (code; behaviour is codified by test `opening_or_resizing_a_clip_frames_both_extremes`, `piano_roll.rs:2908` — so this flags the UX trade-off, not a crash).
- **Repro:** Piano roll → Ctrl+Shift+wheel to enlarge rows → drag window border taller by a few px → rows snap back to fitted size.
- **Fix:** Only refit on clip change, or preserve a user-set row height once zoomed (track a `user_pinned` flag cleared on clip change).

### P3 (Unknown — needs a display) — Drag/release outside the window and focus-loss note hangs

- **Where:** clip-move commits only on the release frame (`timeline.rs:2032`) and drag state resets when `!primary_down` (`:384`); QWERTY/on-screen held notes release via `release_all_live_inputs` (`keyboard_input.rs:15`, gated on the logic pass running) and piano audition via `!primary_down` (`piano_roll.rs:307`). Eg​ui pointer capture usually delivers releases outside, but a release while the OS window is unfocused (Alt+Tab mid-drag, release on another app) was not — and cannot be — exercised headlessly here.
- **Confidence:** Unknown.
- **Manual tests:** (1) Drag a clip toward the window edge, release the mouse *outside* the window on the desktop — does the clip land, revert, or vanish? (2) Computer Keys on: hold `A`, Alt+Tab away, release, Alt+Tab back — is the note still sounding? (3) Drag a piano-roll note or separator (`main.rs:2850`) fully outside and release. (4) Start a clip drag, press Esc — drag continues (no cancel path in `TimelineDrag` handling); confirm whether that's acceptable.

## Checked OK

- **Text-field exclusion is consistent:** global keys bail on `text_edit_focused` (`keyboard_input.rs:11`); pane Delete/arrows require `!text_edit_focused` or widget focus (`timeline.rs:2634`, `piano_roll.rs:877`) — covered by `delete_works_after_marquee_select_even_when_external_widget_or_text_edit_had_focus` (`piano_roll.rs:3147`). Typing Space/Delete/arrows in renames, DragValues (note editor `piano_roll.rs:1058` ff.) and the CLAP filter does not drive the DAW.
- **Palette cannot bypass modals:** Ctrl+K early-returns under `blocks_editor_keys`/audio settings (`command_palette.rs:51`); save-guard/recovery set the dialog temp so pane keys are inert; palette Play/Pause during recording routes through `toggle_play_or_finish_recording` (`command_palette.rs:121`), Record/Stop finish the take first (`:122`).
- **Save guard:** window-close is cancelled and routed to the same prompt (`project_files.rs:326`); drops are refused while it's open (`:456`); Escape/backdrop cancels (`:540`).
- **Delete repeat:** held Delete deletes once in both panes (`timeline.rs:4551` test).
- **Cross-pane double-delete prevented** by the exclusive `EditorFocus` enum (`main.rs:62`); opening a clip focuses PianoRoll (`main.rs:2076`), tab switches reset focus (`:2006`), heading clicks set it (`timeline.rs:397`, `piano_roll.rs:382`).
- **Ctrl+T works in both tabs** (two implementations, F5 notes the asymmetry with Ctrl+Shift+D); **Ctrl+Z/Y/S precedence over QWERTY piano/octave** is handled by checking chords first (`keyboard_input.rs:47`).
- **Drag robustness inside the window:** timeline clip drag below the lanes lands on the nearest lane (tested `timeline.rs:5164`); piano gutter/keyboard glissando clamps pitch (`piano_roll.rs:2283`, `keyboard_input.rs:193` sends NoteOff on leaving keys); edge autoscroll exists for grid drags (`piano_roll.rs:1235`).
- **Keyboard paths that do exist:** clips/notes are focusable accesskit widgets with Click actions (`timeline.rs:4255`, `piano_roll.rs:2133`); note focus opens the numeric Note Editor (`piano_roll.rs:2149`); palette is fully arrow+Enter operable (`command_palette.rs:87`); sliders expose `WidgetInfo::slider` labels (`theme.rs:2183`); double-click fader reset works for mixer/inspector/transport (`mixer.rs:560`, `track_inspector.rs:223`, `transport.rs:729`) but **not** CLAP param sliders, which are built without `.reset()` (`clap_ui.rs:643`) — minor inconsistency, noted here rather than as a finding.
- **Layout stability:** track-header R/In/M/S/A always occupy space (no hover-only shift except the delete ✕, F10); transport record button width is pinned and tested at 800×480 (`transport.rs:1081`); post-`9dbdb8e` status pill is contained (`status_bar.rs:104`) and audio/export/shortcuts scroll heights are viewport-based (F9 covers the leftovers).

## Manual tests needed (consolidated)

1. **DPI/small window:** the five sequences in F9 (palette, Missing Media, Shortcuts columns, History menu, anchored windows) at 800×480 with 125%/150%/200% interface zoom, and at OS scaling 150% on a ~1366×768 panel.
2. **Drag outside:** the four sequences in the last P3 finding above (clip drag release outside, held QWERTY + Alt+Tab release, piano note/separator drag outside, Esc mid-drag expectation).
3. **Focus navigation:** Tab order sanity — Tab from transport into arrangement clips: does focus land on clips (`register_clip`) before/after hundreds of buttons? Arrow-from-focused-clip behaviour vs F3's piano-note variant.
4. **Native CLAP editor windows** (separate Wayland/X11 windows, `clap_host`): do Space/Delete in the main window while a native editor has OS focus leak? (`editor_shortcuts_allowed` checks viewport focus, `main.rs:2656` — expected safe, unconfirmed.)
5. **Screen reader pass** (accesskit): announce-on-focus for clips/notes/sliders; verify palette list semantics.

## Not checked

- No GUI launched: all DPI, drag-outside-window, native-editor-window, screen-reader and visual-overlap behaviour is code-traced only and marked Unknown where it matters.
- No audio listening: stuck-note audibility, count-in timing feel, and CLAP editor audio-thread interaction are out of this lens (see 01/03/04 audits).
- Perf claims are rate-traced from code, not profiled (no `perf`/frame-time capture run).
- `daw-engine`/`daw-core` interiors skimmed, not deep-read; engine-side widget equivalents (e.g. CLAP GUI sizing in `clap_host.rs`) only checked for the UI-facing surface (`open_editor`/`poll_editor` call sites).
- Feature-gated backends (`jack`, `asio`, `pipewire`, `realtime*` in `daw-ui/Cargo.toml:19`) not compiled; `cargo test -p daw-ui` (default features) is the only test command run — 67 passed.
- Colour/spacing polish intentionally excluded beyond P3 (per instructions); the untracked root `DEEP_ANALYSIS-2026-12-08*.md` files were not read as evidence.
