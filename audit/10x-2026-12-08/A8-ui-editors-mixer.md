# A8 — UI editors, clipboard, inspector, mixer

- **Agent id:** A8
- **Lane:** `crates/daw-ui/src/piano_roll.rs`, `clipboard.rs`, `track_inspector.rs`, `mixer.rs`
- **Tree SHA:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`polish/m3-ui-followups`)
- **Date:** 2026-12-09 (audit started 2026-12-08)
- **Mode:** read-only static audit. No cargo/rustc/rustfmt/clippy/test run by this agent; the parent's gate results are separate.

## Files read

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

## 1. Coverage — checklist questions worked

### Checklist 7 — focus, Escape, advertised commands, small windows

**7.1 Focus ownership and shortcut dispatch.** Traced `handle_keyboard_input` (`keyboard_input.rs:9-140`) → `editor_shortcuts_allowed`/`dialog_keyboard_id` (`main.rs:2655-2661`, set at `main.rs:1366-1373`) → each editor's ownership guard (`piano_roll.rs:875-877`, `timeline.rs:2631-2634`) → `EditorFocus` transitions (`main.rs:2006-2012`, `2367`, `2076`). Opening a MIDI clip by double-click/Enter sets `EditorFocus::PianoRoll` in `timeline.rs` output → `main.rs:2075-2078`. Clean for that path. **Not clean** for project replacement: `replace_project` sets `bottom_tab` but never `editor_focus` (`project_files.rs:232-265`), and deferred replacements happen *after* the central panel (`main.rs:2513`), so the next frame cannot detect the tab change (`main.rs:1376`, `2006-2012`). Finding P2-3.

**7.2 Escape order.** There is no `route_escape`; Escape is a global panic-all in `keyboard_input.rs:68-70` → `panic_all_notes` (`recording.rs:823-828`) → `Command::AllNotesOff`. Dialogs are protected because `files.blocks_editor_keys()` / audio settings / compact inspector set `dialog_keyboard_id` (`project_files.rs:62-73`, `main.rs:1366-1373`), and text edits early-return (`keyboard_input.rs:10-17`, `piano_roll.rs:877`). The innermost-dialog rule is therefore effectively satisfied for blocking dialogs; non-blocking popups/menus do not consume Escape first, so Escape closes a menu and also sends AllNotesOff (P3 note, no data impact). The inspector's inline track-name rename is the one place Escape cannot cancel the edit (P3-5). Mixer rename and timeline renames do handle Escape (`mixer.rs:358-369`, `timeline.rs:2780/2841`).

**7.3 Focused-slider arrow keys.** `theme::Slider` only adjusts on arrows when `response.has_focus()` and consumes the key (`theme.rs:2148-2171`); `DragValue` consumes ArrowUp/Down only while it has focus and is in edit mode (`egui-0.38.0/src/widgets/drag_value.rs:454-489`). In the Piano Roll tab the inspector is drawn before the central panel (`main.rs:1925` vs `2001`), so a focused inspector slider consumes arrows before the piano roll's nudge handler. Clean for that path. The hole is **late-drawn** focusable controls (CLAP parameter window is drawn at `main.rs:2495-2497`, after the editors): the piano roll nudge/Delete/Q handler runs first and only excludes text edits, not a focused slider. P3-4. (Clicking `theme::Slider` does not itself request keyboard focus — only DragValue/TextEdit do — so the scenario requires Tab focus; see the egui source note.)

**7.4 DPI / small-window layout.** Piano-roll toolbar wraps (`piano_roll.rs:374-377`); note editor wraps (`piano_roll.rs:1008-1164`); grid gets a 48 px floor (`piano_roll.rs:670`); velocity lane 20-64 px (`658`). Mixer uses per-strip measured overhead and clamps faders to 64-560 (`mixer.rs:193-210`, `741-745`, `859-865`), scrolls both axes (`mixer.rs:240-243`), and gives the master strip its own scroll (`mixer.rs:888-892`); compact master width 156 fits at 960×600 logical. Track inspector in compact mode is a scrollable window capped to viewport height (`track_inspector.rs:21-32`). One real layout defect: auto-fit row height has no lower clamp (P3-1). No other hover-only layout shifts found in these files: mixer strips reserve the R/In slots for returns (`mixer.rs:485-516`) and the Effects toggle is a persistent button, not a hover control.

**7.5 Advertised commands actually wired.** Checked every tooltip/shortcut in the four files. Wired and verified: Ctrl+T add track in the mixer (`keyboard_input.rs:33-44`) and arrangement (`timeline.rs:401-420`); all piano-roll tool/snap/scale/zoom/ghosts/note-editor controls; Ctrl+A/C/X/V/D, Delete, Q, 1/2/3 in the piano roll (`piano_roll.rs:937-970`); double-click resets for volume/pan/sends (`mixer.rs:1100-1115`, `mixer.rs:706-730`; `track_inspector.rs:215-230`, `262-303`); meter click clear and Clear Clip Lights (`mixer.rs:1264-1266`, `174-187`). **Not wired:** Mixer's Ctrl+Shift+D duplicate (P2-4); palette "Toggle volume automation" does not reveal its lane (P2-5); piano-roll Help output is a dead field (P3-7); the shortcuts window labels Q under "Editing (both editors)" although the arrangement has no Q handler (P3-7, doc only).

**7.6 Modal correctness (border).** `files.blocks_editor_keys` includes export, picker, pending project action, missing-media and recovery (`project_files.rs:62-73`), so editor shortcuts cannot bypass those. The shortcuts window is intentionally non-modal. No bypass found in these files.

### Checklist 8 — undo, clipboard, automation, mixer duplicate, metering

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

### Checklist 9 — per-frame work scaling with notes/tracks

- **Whole-project `compile_sequence` on every edit frame.** P2-1.
- **Quadratic selection work per frame.** P2-2.
- **Track inspector clones the entire discovered-plugin list every frame.** P3-6 (small but unbounded by plugin count).
- **Ghost notes** iterate every note of every overlapping clip when enabled (`piano_roll.rs:2584-2638`); default off; P3 note.
- **Mixer** per-frame work is O(tracks) (meter decay/push, any_solo, overhead measurement); no note-dependent work. Clean.
- **Status bar** recomputes the piano-roll selection string every frame (`status_bar.rs:220`, `piano_roll.rs:230-247`); part of P2-2.
- **Tests:** piano_roll 13 tests, mixer 3, clipboard 5, track_inspector 0. No test asserts the undo transaction for a note drag (only `Out.gesture_active/discrete_edited` booleans), no clipboard-overflow test, no mixer-shortcut/focus test, no inspector test. Gaps listed in §4/§5.

---

## 2. Findings (P0 → P3)

No P0 or P1 findings were substantiated in this lane. The findings below are P2/P3.

### P2-1 — Every frame of a MIDI note/velocity drag rebuilds the entire project's sequence and swaps it into the engine

- **Where:** `crates/daw-ui/src/piano_roll.rs:1804-1812, 1824-1829, 1884-1891, 2434-2438`; `crates/daw-ui/src/main.rs:2431-2432`; `main.rs:717-720`; `crates/daw-core/src/model.rs:2058-2146`; `crates/daw-core/src/command.rs:106-145`.
- **Confidence:** Likely (complexity and call path are exact; no timing run, per read-only rules).
- **Reachable path:** drag a note (Moving/Resizing) or a velocity stem in the open clip → the drag branch calls `Project::move_note`/`resize_note`/`set_note_velocity` and sets `PianoRollOutput.sequence_dirty = true` → `main.rs:2431-2432` calls `sync_sequence_to_engine` → `Project::compile_sequence()` walks *every* track/clip/note, builds and sorts the event list, clones active automation point vectors, then `PreparedSequence::new` builds two `HashMap`s and an interval index (`command.rs:123-145`) and sends `Command::SwapPreparedSequence`.
- **Impact:** cost scales with the entire project, not the edited clip, and is paid on every snapped position/velocity change (with snap Off, essentially every pointer frame). For 16 tracks × 2,000 notes = 32,000 notes → 64,000 `NoteEvent`s (~2.5 MB) copied and sorted plus two hash maps and the interval index per drag frame. At 100k notes it is ~200k events (~8 MB)/frame. This is UI-thread work while the user is dragging; it competes with painting and can turn a large-session note edit into a slideshow, and it floods the UI→engine command ring with full sequence swaps.
- **Fix direction:** make drag-time note edits incremental. Options: (a) compile once at gesture start and on release, with a lightweight per-clip `UpdateClipNotes` command for the live drag; (b) coalesce/throttle `sync_sequence_to_engine` to e.g. 20-30 Hz during an active gesture and always flush on release; (c) at minimum skip the `SequenceNoteIndex` rebuild on drag-time swaps by reusing the index when only note starts/velocities changed in one clip. Verification: instrument `sync_sequence_to_engine` duration with a 5k/50k-note fixture and assert <4 ms/frame at 60 fps.

### P2-2 — Large note selections are quadratic per frame in painting, selection summary and edit application

- **Where:**
  - Paint membership: `piano_roll.rs:2151` (`selected_notes.contains(&note.id)` inside the per-note paint loop) and `2507` (same in the velocity lane).
  - Status bar: `piano_roll.rs:230-247` (per-note `contains`, new `Vec<u8>` every frame), called every frame at `status_bar.rs:220/234-236`.
  - Edit application: `piano_roll.rs:1824-1829` and `1884-1891` call `Project::resize_note`/`move_note` once per selected note per drag frame; each call linearly scans the clip for the ID (`model.rs:1788-1789`, `1811-1812`). `delete_notes`/`transpose_notes`/legato/humanize/clipboard copy also use `Vec::contains` over the selection (`model.rs:1852, 1898, 1971, 2015`; `clipboard.rs:106`).
- **Confidence:** Likely (static complexity; no measurement).
- **Reachable path:** Ctrl+A on a long MIDI clip (or marquee-select thousands of notes), then play or drag. Every repaint runs the paint loops; every drag frame runs K `move_note`/`resize_note` calls.
- **Impact:** with a 5,000-note clip and all notes selected: paint grid 25M `u64` comparisons, velocity lane another 25M, status summary another 25M → ~75M comparisons per frame plus ~5,000 `format!` strings for AccessKit labels; conservatively tens of milliseconds per frame at 60 fps. Dragging adds 5,000 × 5,000 = 25M ID-scan comparisons per frame. With 20k notes it is unusable. A single-note selection is fine (linear), so this is a select-all/large-selection bug, not an everyday cost.
- **Fix direction:** maintain `selected_notes` as an ordered `HashSet<u64>` (plus a `Vec` for order), or build a membership map once per frame and pass it to paint/velocity/status. For drags, snapshot `(note_id, index)` pairs at gesture start and edit by index (or add a bulk `move_notes(&[(id, tick, pitch)])` API that does one pass). Cache the status summary string and rebuild it only when the selection/project changes.

### P2-3 — New/Open/Demo/Recovery performed while the Mixer tab is active leaves `EditorFocus::Mixer` stale, disabling editor shortcuts

- **Where:** `crates/daw-ui/src/project_files.rs:232-265` (`replace_project` sets `bottom_tab` at 263, never `editor_focus`); `crates/daw-ui/src/main.rs:1376` (`previous_tab` captured at frame start), `2006-2012` (focus reset only when `previous_tab != bottom_tab`), `2513` (`show_file_workflows` runs after the central panel).
- **Confidence:** Verified (full call order read; no run).
- **Reachable path:** switch to the Mixer tab (editor_focus = Mixer), use File ▸ Open Project (or a New/Demo from a dirty project, or a recovery restore) from `project_files.rs:206-229/532-542/576-592`. The file picker/guard resolves at the end of a frame, so `replace_project` changes `bottom_tab` to `PianoRoll` *after* that frame's tab-change check. The next frame's `previous_tab` is already PianoRoll, so line 2006 sees no change and `editor_focus` stays `Mixer`.
- **Impact:** the app is on the Piano Roll tab but no editor owns shortcuts: Delete/Ctrl+A/Ctrl+C/X/V, Q, 1/2/3, note arrow nudges and the Arrangement's clip shortcuts all do nothing (`piano_roll.rs:875`, `timeline.rs:2632`), and the status bar shows no piano-roll selection summary. The Mixer itself is not even drawn. The user must click the Arrangement or Piano Roll to recover; until then it looks like the keyboard is dead.
- **Fix direction:** in `replace_project`, explicitly set `self.editor_focus = EditorFocus::Timeline` (or PianoRoll if a note editor should open) before/with `bottom_tab`. Add a regression test that replaces a project from the Mixer tab and asserts the focus is not `Mixer`. Also consider owning "the tab each editor belongs to" rather than comparing a one-frame-late `previous_tab`.

### P2-4 — The mixer's context menu advertises Ctrl+Shift+D for Duplicate Track, but the chord is only handled when the Arrangement owns focus

- **Where:** `crates/daw-ui/src/mixer.rs:315-319` (menu item with `duplicate_track_shortcut` text); `crates/daw-ui/src/keyboard_input.rs:33-44` (only Ctrl+T is handled in the Mixer tab); `crates/daw-ui/src/timeline.rs:2635-2644` (`Ctrl+Shift+D` consumed only inside `owns_shortcuts = EditorFocus::Timeline`); `main.rs:1135` / `command_palette.rs:25` list it as a global shortcut.
- **Confidence:** Verified (no other consumer of the chord; grep shows only the timeline handler).
- **Reachable path:** Mixer tab → right-click a track title (the menu itself works) → read "Duplicate Track Ctrl+Shift+D" → press the advertised chord. Nothing happens; `bottom_tab == Mixer` means the timeline is not drawn and `handle_keyboard_input` has no Ctrl+Shift+D branch.
- **Impact:** an advertised command is dead exactly where it is advertised. Users conclude keyboard shortcuts are broken; they must use the menu or the palette.
- **Fix direction:** handle `(COMMAND|SHIFT, D)` in `handle_keyboard_input` when `bottom_tab == Mixer` (and ideally in the Piano Roll too), mirroring the Ctrl+T path: guard `!gesture_in_progress`, snapshot history, call `duplicate_track(selected_track_id, ui_time)`. Alternatively remove the shortcut text from the mixer menu and the palette. Test both tabs.

### P2-5 — "Toggle volume automation" in the palette does not reveal its lane, and Read/Off state is defined differently by the lane chip and the inspector/mixer

- **Where:** `crates/daw-ui/src/command_palette.rs:30, 175, 200-204` (toggles `volume_automation.enabled` only); `crates/daw-ui/src/timeline.rs:1092-1111` (header A button uses `is_active` for `reading`, `automation_view` for `shown`), `3674-3678` (chip toggles `enabled`), `3865-3875` ("Clear … Automation" clears points but not `enabled`); `mixer.rs:544`, `track_inspector.rs:209` (`is_active`); `theme.rs:2043-2053` (`Slider::automation`/`live_value` exist but have no callers).
- **Confidence:** Verified.
- **Reachable path:** Palette (Ctrl+K) ▸ "Toggle volume automation" on a track whose Volume lane has no points (the initial state). `enabled` becomes true; `compile_sequence` treats the lane as inactive because `points.is_empty()` (`model.rs:2115-2120`); the inspector label stays "Volume", the mixer fader gets no (Auto) outline, the timeline A button stays unlit, and no lane opens. The command has no visible or audible effect. On a lane with points, Read toggles audibly, but the lane is still not revealed; if the user later uses the lane menu's "Clear Volume Automation", `enabled` stays true, so the lane chip still reads "Read" while inspector/mixer report no automation (`is_active` false).
- **Impact:** an advertised command appears broken on the default lane; the two UIs disagree about whether the track is in Read, so a user can believe automation is off while the lane chip says on (and the next drawn point immediately drives the track). This is the checklist's "Toggle volume automation revealing its lane" gap.
- **Fix direction:** route all Read/enable changes through one helper that (a) sets `enabled`, (b) inserts `(track_id, AutoParam::Volume)` into `timeline.automation_view` so the lane is visible, and (c) syncs the sequence. Use a single predicate (`enabled`, not `enabled && !points.is_empty()`) for the "(Auto)" indicators, or insert a first point at the playhead when enabling an empty lane. "Clear Volume Automation" should clear `enabled` too. Then wire `theme::Slider::automation/live_value` so the fader shows the automated level instead of a stale fallback.

### P2-6 — Paste/duplicate arithmetic on untrusted tick values can overflow: panic in dev builds, clip shrink + out-of-bounds notes in release

- **Where:** `crates/daw-ui/src/clipboard.rs:336-360` (`end = tick.saturating_add(note.end_tick())` then `end.div_ceil(bar) * bar` at 356); `clipboard.rs:209` (`top + entry.track_offset`); `piano_roll.rs:1404` (duplicate offset `(end - start).div_ceil(step) * step`); `clipboard.rs:52-55` (decodes any clipboard text with the header; no value validation).
- **Confidence:** Verified for the arithmetic/call path; reachability requires crafted clipboard JSON or a hand-edited/imported project with extreme note ticks (not a normal OverDAW copy).
- **Reachable path:** copy a crafted `"OverDAW clipboard v2\n{...Notes...}"` string in another app (or have a project with a note start near `u64::MAX`), focus the piano roll, Ctrl+V. `paste_notes` computes `end` (saturating to `u64::MAX`), then `u64::MAX.div_ceil(3840) * 3840` exceeds `u64::MAX` by 3,584: debug build panics (dev profile has overflow checks); release wraps `new_length` to 3,584 ticks, so `resize_clip` shrinks a 3,840-tick (one 4/4 bar) clip to 3,584 instead of growing it; subsequent `add_note`s store starts near `u64::MAX`, which `compile_sequence` skips as out of bounds (`model.rs:2067-2069`). Result: the clip looks emptied and can be saved that way. A crafted `track_offset = usize::MAX` at `clipboard.rs:209` similarly panics in dev and wraps to an arbitrary track in release.
- **Impact:** remote-ish data (clipboard/JSON) can crash a debug build or silently corrupt the open project's clip lengths and note placement in release. Undo can recover, but saving first makes it persistent.
- **Fix direction:** validate decoded clipboard values (tick bounds, duration bounds, `track_offset < MAX_TRACKS`) at `decode`, and use `checked_*` on the length computation, e.g. `end.checked_add(bar - 1).map(|v| v / bar * bar)` with a `MAX_CLIP_TICKS` cap and a status error when out of range; use `saturating_add` for `top + track_offset` plus an explicit bound. Add a paste test with `start_tick = u64::MAX` and one with `track_offset = usize::MAX`.

---

### P3-1 — Piano-roll auto-fit shrinks rows below legibility with no lower clamp

- **Where:** `piano_roll.rs:695-706` (line 703 `self.row_height = 15.0_f32.min(grid_viewport_h / padded_rows)`), manual zoom clamps at `1224` (10-26 px), and note rectangles derive from row height at `2791-2804`.
- **Confidence:** Verified by arithmetic.
- **Reachable path:** open/import a clip with a wide pitch range (or resize the window small / use 150% UI scaling with the keyboard panel open). Example: `grid_viewport_h = 150 px`, notes C1-C7 = 72 semitones, `padded_rows = 75` → `row_height = 2.0 px`; note rects are `max(row-1, row*0.8) = 1.6 px` tall and take the `< 5 px` solid-fill branch (`piano_roll.rs:2182-2185`), so pitches/velocities are unreadable and adjacent rows overlap for hit testing (`find_note_hit`, 2806-2825).
- **Impact:** on a small window or a wide-range MIDI clip, the piano roll opens with near-invisible rows; users must find the "Fit" button (which resets to 15 px) or Ctrl+Shift+wheel (clamped 10-26) to recover. Layout polish, not data loss.
- **Fix direction:** clamp auto-fit to `10.0..=15.0` (same as manual row zoom) and let the vertical scroll area show the overflow; or only auto-fit when `high-low <= ~40` semitones. Add a test at 150 px grid height asserting `row_height >= 10.0`.

### P3-2 — Typed value boxes apply every keystroke (audible jumps, one undo step per keystroke), and the mixer disagrees with the inspector on coalescing

- **Where:** `piano_roll.rs:1058-1148` (bare `DragValue`s for pitch/start/length/bar/beat/tick/velocity) and `1165-1181`; `mixer.rs:590-628` (dB box), `448-480` (pan), `1391-1403` (`db_drag_value`), `1418-1424` (`pan_drag_value`), `97-107` (`track_continuous_undo`); `track_inspector.rs:230-254` + `main.rs:2717-2729` (`track_slider_undo` coalesces while a text edit is focused).
- **Confidence:** Verified (egui 0.38 `DragValue` default `update_while_editing = true`: `egui-0.38.0/src/widgets/value_format.rs:42-56`, applied at `drag_value.rs:578-595`).
- **Reachable path:** click a value box (e.g., velocity), select the text, type `120`. The valid prefixes update the model as you type: velocity becomes 1, then 12, then 120; each frame has a Key/Text event so `frame_before` is cloned and `discrete_edited` records a separate undo entry, and the piano roll sends a sequence swap each time (`piano_roll.rs:1179-1180`). In the mixer, typing `-12.5` dB produces up to four `Command::SetTrackVolume` sends and four undo entries; the inspector's volume field produces one coalesced entry because `track_slider_undo` sees `text_edit_focused()`.
- **Impact:** audible level/velocity jumps while typing during playback; Ctrl+Z walks back one digit at a time in the mixer/piano roll but one value in the inspector. A 100-entry history can be consumed by a few typed values.
- **Fix direction:** call `.update_while_editing(false)` on these value boxes (apply on Enter/blur), and/or give the mixer/inspector/piano-roll a shared text-entry gesture helper so the whole typing session is one undo step and one engine command per committed value. Add a test that types a multi-character value and asserts one undo entry and one command.

### P3-3 — Key-repeat on note nudges/sliders records one undo entry per repeat and can flush the 100-step history

- **Where:** `piano_roll.rs:890-936` (arrow nudge uses `input_mut(consume_key)`); `theme.rs:2148-2171` (focused slider uses `consume_key`); `main.rs:2734-2767`; `history.rs:11` (capacity 100).
- **Confidence:** Verified (egui `consume_key` "Includes key-repeat events": `egui-0.38.0/src/input_state/mod.rs:734-744`).
- **Reachable path:** select notes and hold ArrowUp/Right for ~2 s at the OS repeat rate; or Tab-focus a fader and hold Shift+Arrow. Every repeat frame is a new `frame_before` snapshot + `discrete_edited`, so ~30-60 entries are pushed. Holding Ctrl+Z likewise repeats app undo (the global handler also uses `consume_key`), compounding it.
- **Impact:** holding an arrow for a few seconds evicts earlier edits from the 100-entry history (data-loss-adjacent annoyance); undo labels become a wall of tiny steps.
- **Fix direction:** coalesce repeated nudges while the key is down: start a gesture on the first press, update values on repeats, end the gesture on the first frame with no arrow key down (or use `count_and_consume_key` with a step multiplier and one snapshot per frame but a `gesture_active` flag). Ignore `repeat: true` for discrete commands like tool selection/delete; for nudges, treat a repeat burst as one entry.

### P3-4 — Piano-roll shortcuts are taken before a keyboard-focused late-drawn CLAP parameter slider can use arrows (and Delete/Q can hit notes while the slider is focused)

- **Where:** `piano_roll.rs:875-971` (the guard only excludes `text_edit_focused`, not a focused non-text widget; arrows at 900, Delete at 938, Q at 950); `main.rs:2495-2497` (CLAP editor window is drawn after the central panel); `clap_ui.rs:643-658` (parameter sliders).
- **Confidence:** Verified for call order/guards; reachability requires Tab-focusing a CLAP slider (clicking a `theme::Slider` does not request keyboard focus — only DragValue/TextEdit do; see `egui-0.38.0/src/widgets/drag_value.rs:647`, `text_edit/builder.rs:897/942`, and `theme::Slider`'s `allocate_exact_size` with no focus request).
- **Reachable path:** open a CLAP instrument's Parameters window from the inspector, Tab to a slider, press ArrowUp. Because the piano roll drew earlier in the frame and consumes ArrowUp whenever `EditorFocus::PianoRoll` and a note selection exists (`piano_roll.rs:891-900`), the slider never receives the key and the selected notes move instead. Delete/Q behave the same way (note deletion/quantize instead of the focused widget's action). A focused *text edit* in the CLAP window is protected, so this is specifically the non-text slider case.
- **Impact:** keyboard parameter editing is dead while a piano-roll selection exists, and the keys silently edit the wrong thing (notes) — confusing and destructive-ish, though undoable. This is checklist 7's "focused control first" requirement.
- **Fix direction:** gate pane shortcuts on there being no other keyboard-focused widget (e.g., check `ctx.memory(|m| m.focused())` is none/this pane's widgets), or dispatch editor shortcuts after all windows have had a chance to consume keys, or centralize key routing in a single focused-control-first `route_keys` (the skill's intended `route_escape` pattern). At minimum, skip the piano-roll nudge/delete/Q branch when a CLAP window is open and has keyboard focus.

### P3-5 — Inspector track-name rename ignores Escape and can commit a blank/raw name if the track changes mid-edit

- **Where:** `track_inspector.rs:151-168` (TextEdit binds `track.name` directly; only `lost_focus` trims/normalizes, no Escape check); contrast `mixer.rs:347-370` (draft + explicit Escape cancel) and `timeline.rs:2780-2841` (draft + Escape).
- **Confidence:** Verified by code; escape behavior cross-checked against egui TextEdit, which does not itself cancel on Escape (`egui-0.38.0/src/widgets/text_edit/builder.rs` has no Escape handler; egui's DragValue does check Escape at `drag_value.rs:545-560`, TextEdit does not).
- **Reachable path:** click the track name in the inspector, clear it (or edit it), press Escape. `handle_keyboard_input` early-returns because a text edit is focused, so no global action; the inspector has no Escape branch, so the field keeps focus and nothing is cancelled. Alternatively, clear the name and click a different track header: the old TextEdit disappears, `lost_focus()` never runs for that widget, and the empty/raw name stays in `project` (undoable, but visible). Normal blur paths do normalize (`159-167`).
- **Impact:** Escape does not behave like the other rename surfaces, and a track can end up with an empty name for the session (the saved project keeps it; only a reload sanitizes? `sanitized` does not fix names). Low-frequency polish.
- **Fix direction:** edit a local `draft` string, apply on Enter/blur, restore on Escape (mirror the mixer's inline rename), and/or handle Escape explicitly. Add a test for empty-name blur and Escape cancel.

### P3-6 — Automation-aware fader plumbing exists but is unused; mixer/inspector faders show the fallback value while Read drives the audible level

- **Where:** `theme.rs:2043-2053` (`Slider::automation`, `Slider::live_value`), `theme.rs:2115-2278` (rendering supports tint + live marker); no callers in `mixer.rs`/`track_inspector.rs` (grep `\.automation(`/`\.live_value(` returns none); `mixer.rs:544-559`, `track_inspector.rs:209-249` paint their own outlines instead.
- **Confidence:** Verified (dead API + state math).
- **Reachable path:** enable a Volume lane with points in Read and play. `graph.rs:410-416` applies `lane.volume` at the delayed playhead tick every block; the mixer fader and inspector slider still show `track.volume` (the fallback), so the fader sits still while the level changes. Dragging it changes only the fallback (`graph.rs:1344-1347`) and has no audible effect; the tooltip says so but only on hover.
- **Impact:** users cannot see where automation has the fader, and a drag feels broken during playback. This is the "param edit vs Read lane" answer for volume/pan.
- **Fix direction:** either use `Slider::automation(Some(...)).live_value(Some(lane.value_at(playhead)))` with a marker/locked style while Read is active, or disable the fader (or label it loudly as fallback). Remove the dead API if the design is to keep faders manual.

### P3-7 — Small wiring/doc/tech-debt items in this lane

- **Where:** `piano_roll.rs:38` (`open_shortcuts` is never assigned; only read at `main.rs:2413`); `main.rs:1156-1166` lists Q under "Editing (both editors)" but `timeline.rs` has no Q handler; `piano_roll.rs:1444-1458` paste-extension undo label is "Add Notes" (not "Paste/Extend Clip"); notes menu/paste status is fine otherwise.
- **Confidence:** Verified.
- **Impact:** dead field and a misleading shortcut list line; no functional damage. Low-value cleanup.
- **Fix direction:** remove or wire the Help output (a toolbar Help button that sets `open_shortcuts = true`), change the shortcut heading to "Piano Roll editing" or add arrangement Q behavior, and extend `describe_change` to name paste/extension if labels matter.

---

## 3. Clean areas (explicitly checked)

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

## 4. Leads not yet traced (hypotheses)

1. **CLAP param edit vs an active Read lane** (clap_ui/graph, outside this lane): the CLAP parameter slider is not disabled or switched Off when its lane is active (`clap_ui.rs:596-663`); `graph.rs:418-448` re-sends automation on change. Because `param_sent` skips an unchanged automation value (`439-441`), a UI edit during a flat segment may persist until the curve moves, then be overwritten. Needs a manual/CLAP-plugin run; could be a P2 for the clap lane.
2. **Arrangement paste into a frozen/return selected track**: `clipboard.rs:198-203` returns empty for a frozen top track; I did not trace the timeline's status feedback for that empty result. Likely a silent no-op; low.
3. **Huge pasted clip lengths vs egui canvas**: `piano_roll.rs:650-654` computes `canvas_width` from `display_ticks`; a corrupted clip length near `u64` would saturate the f32 and allocate an extreme scroll content. Secondary to P2-6; needs a manual run.
4. **MIDI import creating extreme note starts**: I did not read `midi.rs`; if deltas can produce `u64`-scale starts, P2-6's duplicate path is reachable without a crafted clipboard.
5. **Stale meter latches** for tracks deleted while the Mixer tab is hidden: `mixer.rs:153-158` prunes only when `ui` is called; `any_clipped` may show a Clear row for a dead track next time. Cosmetic.
6. **Undo snapshot budget**: `Shared<Track>` COW keeps idle snapshots cheap, but a single huge edited track is copied per snapshot (`model.rs:837`, history capacity 100). A 100k-note track ≈ 400 MB worst case; measure with a generated fixture before treating it as a finding.
7. **Selection ids after undo**: `selected_notes` is not part of history; after undoing an add, a stale id can make Copy/Delete no-ops or a menu report "already on the grid". No alias to a different live note found; low.
8. **`track_inspector.rs` per-frame plugin clone** is P3-6 above (discovered-plugin list cloned at line 98-104); if the CLAP scanner ever returns thousands of entries this becomes measurable.

## 5. Unknowns needing a device, ear, or manual DAW run

- Whether per-frame full-sequence swaps during a drag cause an audible glitch/dropout on a real device; static analysis only shows the UI cost and queue traffic (P2-1).
- Actual frame time for 5k/50k-note clips with a large selection (P2-2) — no build/run permitted here.
- Debug-vs-release behavior of the clipboard overflow; I proved the arithmetic but did not execute it (P2-6).
- Whether a Tab-focused CLAP slider can be reached in practice (focus order/window layer) and whether arrows are visibly stolen (P3-4).
- 125%/150% DPI and ~960×600 visual checks for the auto-fit row collapse, mixer strip widths, and inspector compact window (P3-1 and layout claims).
- Audible per-keystroke value jumps and meter/peak-hold feel (P3-2, metering).
- Fader taper/unity-mark accuracy and meter ballistics by ear (not measured).
- OS key-repeat rate and whether holding an arrow for a realistic time actually exhausts the 100-entry history quickly enough to matter (P3-3).

## 6. Top 3 risks in this lane

1. **P2-1** — Full-project `compile_sequence` + `PreparedSequence` rebuild per drag frame: the dominant scaling risk for large MIDI sessions and the hardest to notice in small tests.
2. **P2-2** — Quadratic selection work in paint/status/edit: select-all on a long clip turns the piano roll into a slideshow, and the same `Vec::contains` pattern is reused in core note APIs.
3. **P2-3** — Stale `EditorFocus::Mixer` after Open/Demo/Recovery from the Mixer tab: the keyboard silently loses its editor and several shortcuts stop working until the user clicks a pane.

**Subsystem verdict:** the editors' undo/clipboard-target logic is genuinely solid (every mutation path is covered and engine state is re-synced after undo), and the mixer's layout/metering is careful. The remaining work is scale (P2-1/2), a couple of focus/wiring gaps (P2-3/4/5), and clipboard input hardening (P2-6); no P0/P1 was found in these four files.

---

### Post-draft cross-check against the other audit artifacts

Read after the findings above were formed. The parent notes independently list the dead Ctrl+Shift+D and the palette-lane gap, and the stale `EditorFocus::Mixer` after `replace_project`; those three agree with P2-3/4/5. The parent's "piano_roll per-frame all-note paint" corresponds to P2-2; its "arrow keys on a focused slider" is narrowed here to the late-drawn CLAP window (P3-4) because clicking `theme::Slider` does not itself focus it. The clipboard overflow (P2-6) and the per-keystroke undo granularity (P3-2) were not in the parent notes; both are read directly from this tree.
