# A9 — UI app lifecycle, recording, and project files

- **Agent:** A9
- **Lane:** `crates/daw-ui/src/{main,project_files,recording,transport,engine_commands,app_settings,audio_settings,command_palette,keyboard_input,status_bar,midi_input}.rs`
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`polish/m3-ui-followups`; lane files match HEAD — the working tree only has untracked audit/skill files)
- **Date:** 2026-12-08
- **Method:** Independent read of the source from line 1 to the last line for every lane file. No prior `DEEP_ANALYSIS-*.md` was opened before the findings below were formed. Every finding was traced through the actual call path; supporting reads into `daw-core` and `daw-engine` are listed below.

## Files read

Lane files, read in full:

| File | Lines |
| --- | ---: |
| `crates/daw-ui/src/main.rs` | 3024 |
| `crates/daw-ui/src/project_files.rs` | 1264 |
| `crates/daw-ui/src/recording.rs` | 986 |
| `crates/daw-ui/src/transport.rs` | 1212 |
| `crates/daw-ui/src/engine_commands.rs` | 212 |
| `crates/daw-ui/src/app_settings.rs` | 167 |
| `crates/daw-ui/src/audio_settings.rs` | 254 |
| `crates/daw-ui/src/command_palette.rs` | 242 |
| `crates/daw-ui/src/keyboard_input.rs` | 339 |
| `crates/daw-ui/src/status_bar.rs` | 367 |
| `crates/daw-ui/src/midi_input.rs` | 65 |

Config: `crates/daw-ui/Cargo.toml`, root `Cargo.toml`.

Supporting call-path reads (ranges, not primary scope): `daw-core/src/{model,file_io,history,time,command}.rs`, `daw-engine/src/{audio_input,export,host,graph,metronome}.rs`, `daw-ui/src/{media,clap_sync,clap_ui,track_render,clip_process,plugin_worker,mixer,timeline,piano_roll,clipboard}.rs`, and `eframe-0.38.0/src/{epi,native/epi_integration,native/run}.rs`, `egui-0.38.0/src/context.rs` (to confirm `logic`/`ui` pass semantics and multi-pass behavior).

---

## 1. Coverage against the checklists

### Checklist 4 — recording, export, file safety

**4.1 Atomicity of user-data writes — PARTIAL.**
- Project save, MIDI export, WAV export, recovery snapshot and settings all stage-then-commit:
  `project_files.rs:301` → `Project::save_to_file_with_overwrite` (`model.rs:1215`) → `write_atomically`; MIDI at `project_files.rs:726-732`; WAV at `export.rs:377`/`:423-424` (`AtomicFile`, destination re-validated immediately before `commit`); recovery at `project_files.rs:404`; settings at `app_settings.rs:122-123`. `AtomicFile::commit` uses `persist_noclobber` when overwrite is false (`file_io.rs:29-37`), so the overwrite decision is enforced at rename time, not only by the earlier `path.exists()` check. **Clean.**
- Recorded takes are the exception: `write_recording_wav` is `hound::WavWriter::create` in place (`audio_input.rs:388-407`), i.e. truncate-then-write, not atomic, and a failed take is not retryable (finding **A9-2**).

**4.2 Take lifecycle — count-in, cancel, failed take — PARTIAL.**
- Starting a take: `recording.rs:284-389`. Audio input is opened and drained before the session starts; the take is stereo f32 in memory.
- Count-in cancel via the Record button, Stop button, Space, or the palette all route through `finish_recording` and hit the `CountIn` branch: `Command::CancelCountIn` + status + `return false` (`recording.rs:406-415`), with the `AudioTake` dropped and never written. Verified no clip/WAV is created on these paths. **Clean for those paths.** Escape does *not* cancel a count-in (Escape is “Release all notes”, `keyboard_input.rs:68-70`); that is a polish gap only, since Record/Stop/Space are available.
- Failed-take discard: there is no user-facing “discard take” path at all (`finish_recording` is only ever called with `commit = true`; grep of all callers). The `commit = false` branch is dead code. N/A for “clears only the take”.
- Failed *write*: the captured audio is dropped and there is no retry (finding **A9-2**).

**4.3 Guards on every project-replacing/close path — FAIL for live recordings.**
All replacement paths are centralized in `request_project_action` (`project_files.rs:197-204`): File > New (`main.rs:1425-1429`), Open Recent (`main.rs:1439-1444`), Open Demo (`main.rs:1451-1455`, empty-state button `main.rs:2374-2377`, palette `command_palette.rs:228`), drag-drop JSON (`project_files.rs:459-461`), native Open (`project_files.rs:720`), and window close (`project_files.rs:326-340`). The guard correctly covers `is_dirty` and `gesture_in_progress`, and the Save-then-continue flow is atomic-ish (`project_files.rs:311-313`; test at `:1234`). **It never checks `recording.session`** (finding **A9-1**). The only place that considers the recording session is track deletion (`main.rs:2126-2129`) and track render (`track_render.rs:94-102`).

**4.4 Project-media identity — CLEAN.**
Save/export destinations are compared by real file identity (`file_io.rs:47-55`) and media are protected at both start and commit (`project_files.rs:1153-1181`, `export.rs:267`, `:423`). Relink replaces every clip whose `file_path` equals the previous path (`media.rs:270-290`) and drops stale decode failures via `clear_missing_export_error` (`project_files.rs:188-195`). Imported/recorded media paths are absolute in memory; relative paths are only used on disk.

**4.5 Export watchdog / progress — FAIL.**
The render worker is spawned with `timeout = None` (`plugin_worker.rs:180`) and the parent only checks `cancel`; there is no idle/deadline watchdog and no heartbeat. The UI shows only a spinner (`project_files.rs:925-941`), no frame/percentage progress. While the export is running, the window-close path is *blocked every frame* and tells the user to wait (`project_files.rs:331-339`) — combined, a plugin that hangs in the render subprocess makes the export never finish and the app's X button do nothing until the user finds the dialog's Cancel. Finding **A9-5**.

**4.6 Backend honesty / device invalidation — MOSTLY CLEAN, two P3 issues.**
`AudioHost::start` does not silently fall back: a missing device is `DeviceNotFound` (`host.rs:157-176`), and on success the app stores the *actual* host id and device name (`main.rs:656-658`); the status bar and settings window show them (`status_bar.rs:164-174`, `audio_settings.rs:106-108`). Output device lists are refreshed when the backend opens (`main.rs:658`). Device/backend changes route through `start_audio_device` → `end_recording_for_engine_restart` (`recording.rs:202-227`), so a live take is committed before the stream is replaced (but see A9-1 for close/replace). Gaps: the input-device list is not invalidated on backend change (`inputs_listed` latch, `audio_settings.rs:112-116`), closing the window with the toolbar toggle leaves `input_testing` on (`main.rs:1774-1777` vs `audio_settings.rs:249-252`), and Escape does not close the window (finding **A9-7**).

### Checklist 5 — persistence and file formats

**5.1 Schema evolution / limits on load — CLEAN.** `Project::from_json` → `sanitized()` (`model.rs:1204-1226`, `:970-1195`) truncates to `MAX_TRACKS`/`MAX_TRACK_EFFECTS`/`MAX_PARAM_LANES`/`MAX_RETURNS`, clamps BPM (`clamp_bpm`), normalizes tempo points, repairs duplicate ids, clamps audio clip fields, prunes sends/automation. New fields use `#[serde(default)]` on `Project`/`Track`; serde ignores unknown fields (no `deny_unknown_fields`). Old-project tests exist (`model.rs:3144`, `:499`).

**5.2 Torn/hand-edited JSON — CLEAN.** `load_from_file` returns an error; `apply_project_action` sets `Open failed: …` and never replaces the current project (`project_files.rs:216-224`). No half-loaded state.

**5.3 Recovery snapshots — PARTIAL.** Discovery, locking and atomic writing are well done (`project_files.rs:119-185`, `:379-447`): only lock-free session snapshots are offered, the snapshot is written off-thread atomically, and `clear_recovery` joins the writer. Gaps: the dialog does not identify the project or snapshot time (`project_files.rs:555-575`), only the *newest* snapshot is offered (`:152-168`), and older snapshots are never cleaned up (finding **A9-4**); a corrupt snapshot is left on disk and re-offered forever (`:580-609`).

**5.4 Relative vs absolute media paths — CLEAN with one caveat.** Saves relativize media/plugin paths that live under the save folder (`project_files.rs:278-299`); opens resolve them against the project folder (`:1122-1151`), with a cwd fallback if the project-relative file is absent (`:1128-1132`) — see lead L4. Save-As to a different folder keeps absolute references (no media collection); that is a stated design limitation, not a bug.

**5.5 Missing media — CLEAN.** Decode failures are cached per path (`audio_cache.cached_failure`) and surfaced in the clip inspector (`main.rs:2261-2286`), File > Missing Media (`project_files.rs:1013-1052`), and the export error’s per-item Locate buttons (`project_files.rs:952-990`). Relink is undoable (`media.rs:269-289`). The error is not surfaced until an attempt fails, which is expected.

### Checklist 7 — UI behaviour

**7.1 Focus ownership — ONE BUG.** Tab switching sets `editor_focus` only when the tab actually changes within a frame (`main.rs:2006-2012`), and `replace_project` does not set `editor_focus` (`project_files.rs:232-265`). Replacements that happen *after* the central panel (native Open, drag-drop JSON, guard “Don’t Save”, recovery restore) therefore leave the focus on `Mixer` while the UI shows the Arrangement/Piano Roll. Both editors gate their keyboard handling on focus (`timeline.rs:2631-2634`, `piano_roll.rs:875-878`), so Delete/arrows/clipboard/split are dead until the user clicks a pane. Finding **A9-3**. `sync_selection_bounds` handles selection; focus is the missing piece.

**7.2 Escape order — MOSTLY CLEAN, one gap.** The save guard and recovery dialog are `egui::Modal`s and `blocks_editor_keys()` prevents editor handlers from running (`project_files.rs:62-73`; `keyboard_input.rs:10-17`; `draw_command_palette` sets the same block). The palette closes via `modal.should_close()`. The shortcuts window explicitly handles Escape (`main.rs:1230-1232`). The Audio & MIDI Settings and Export windows do not close on Escape, and while they are open Escape is swallowed by the “dialog open” gate (finding **A9-7**/A9-6). Escape during a count-in does not cancel it (minor).

**7.3 Hover/layout stability — OUT OF LANE (timeline/mixer owners), transport clean.** The transport’s record/options geometry is pinned by an accesskit test for count-in/recording states at 800×480 (`transport.rs:1080-1155`); the master row wraps rather than overlapping (`transport.rs:704-710`). I did not re-audit the track header hover behavior.

**7.4 Small-window dialogs — CLEAN.** All floating windows in my lane use a vertical `ScrollArea` with a `max_height` tied to `content_rect()` and fit at the 800×480 minimum: Export (`project_files.rs:792-800`), Audio & MIDI Settings (`audio_settings.rs:19-29`), Shortcuts (`main.rs:1192-1201`), Command Palette (`command_palette.rs:63-96`), Missing Media (`project_files.rs:1027-1051`), guard (`project_files.rs:507-531`), recovery (`project_files.rs:555-575`).

**7.5 Advertised shortcuts / palette parity — SEVERAL GAPS.**
Wired and verified: Space, Ctrl+Z/Ctrl+Shift+Z/Ctrl+Y, Ctrl+S, Esc, F1, Ctrl+K, Ctrl+T (Arrangement `timeline.rs:402-406`; Mixer `keyboard_input.rs:33-44`), Ctrl+Shift+D in the Arrangement when `editor_focus == Timeline` (`timeline.rs:2636-2643`). Gaps: Ctrl+Shift+D is advertised by the Mixer’s own track context menu (`mixer.rs:316-319`) but no handler exists in the Mixer tab (timeline isn’t drawn there and `keyboard_input.rs` doesn’t handle it); the palette has no New Project, Save As, Open Recent, or Missing Media; the palette/transport still say “Record MIDI” when Audio In is selected; “Toggle volume automation” flips Read/Off without revealing the lane. Finding **A9-8**.

**7.6 Modal correctness — CLEAN for the guard; over-broad elsewhere.** The save-changes modal cannot be bypassed by the editor shortcuts (the same `blocks_editor_keys` gate), and the palette/recovery modals set the same flag. F1 is a raw key read in the menu bar and can still open the Shortcuts window behind a modal (cosmetic). Conversely, non-modal windows (Export, Missing Media) block *all* editor keys while open — finding **A9-6**.

### Checklist 8 — undo, clipboard, automation

**8.1 Undo/redo during recording — FAIL.** `perform_undo`/`perform_redo`/`jump_history` do not consider `recording.session` (`main.rs:881-936`). Undo can restore a project in which the recording track no longer exists (or is frozen, or the ids were reused); the take then fails to commit silently (finding **A9-3b** below, numbered **A9-2b**). The rest of undo routing (engine sync, plugin state snapshots, dirty state) is sound: `perform_undo` snapshots plugin state before undo (`main.rs:883`), `history.undo` restores the live transport (`history.rs:100-114`), and `sync_project_to_engine` re-syncs tracks/sequence/audio/CLAP (`main.rs:795-868`).

**8.2 Save mid-gesture — ONE BUG.** `finish_save` sets `gesture_in_progress = false` without calling `history.end_gesture` (`project_files.rs:303-309`). If Ctrl+S lands on the frame a drag is released, `gesture_start` stays set; the next drag’s `begin_gesture` is a no-op and its `end_gesture` commits the older snapshot, merging two drags into one undo step (finding **A9-9**).

**8.3 Every mutation through history — MOSTLY CLEAN.** Timeline/mixer/inspector/transport/clipboard edits set `gesture_active`/`discrete_edited` and flow through `commit_frame_undo` (`main.rs:2734-2767`); imports, renders, clip processing, and CLAP edits record their own snapshots (`media.rs:253/288`, `track_render.rs:261`, `clip_process.rs:222`, `clap_ui.rs:749-752`). One small exception: `start_recording` auto-arms the active track (`recording.rs:294-300`) without marking dirty or recording a step; it is picked up only if a later take finishes or another edit updates dirty state.

**8.4 History bounds — CLEAN by construction.** 100 snapshots (`history.rs:11`), `Project` clones share `Arc<Track>` and `Arc<[u8]>` plugin state, so snapshots are cheap until a track is mutated. No measured perf issue at realistic sizes; no finding.

---

## 2. Findings (P0 → P3)

P0: **none found in this lane.** There is no reachable panic in these files (the few `unwrap`s are guarded: `main.rs:2702` is protected by all three `MAX_TRACKS` checks; `project_files.rs:682` is guarded by the `Some(picker)` branch), all durable writes except the take are atomic, and no real-time code lives here.

### A9-1 — P1 — A live recording is invisible to every close/replace guard, so the take is silently discarded

**Where:** `project_files.rs:197-204` (`request_project_action`), `:225-228` (`ProjectAction::Close`), `:232-265` (`replace_project`, `recording.session = None` at `:253`), `:326-340` (window-close guard); `main.rs:242-256` (`Drop`); `recording.rs:32-37`, `:391-421`.

**Confidence:** Verified (every path read end-to-end).

**Reachable path:** Start a take on a clean project (the default track is already armed — `model.rs:1326` — so `start_recording` does not even change project state). During the take:
1. **Window X**: `poll_file_jobs` cancels close only when `is_dirty || gesture_in_progress || export.is_running()` (`project_files.rs:328`). A live take is none of those, so eframe closes; `Drop` stops the host and drops `recording.session`, whose `AudioTake.samples`/MIDI notes are the only copy. No prompt, no WAV.
2. **File > New / Open / Open Recent / Open Demo / drag-drop JSON** (`main.rs:1425-1455`, `:2374-2377`, `project_files.rs:459-461`): `request_project_action` sees a clean project and calls `replace_project`, which sets `recording.session = None` and drops the take. No status message.
3. **Dirty project**: the guard appears, but “Save” saves `self.project` — which never contains the take — and then `apply_project_action` replaces the project. The user is told “Saved …”, then the take disappears.
4. **Count-in** is also abandoned this way (no take yet, so only the count-in is lost).

The only lifecycle code that checks the recording session is track deletion (`main.rs:2126-2129`) and track rendering (`track_render.rs:94-102`); the device-restart path does the right thing by committing the take first (`recording.rs:202-227`).

**Impact:** The entire performance is lost with no prompt, after an action as ordinary as closing the window or opening another project. For a 30-minute audio take this is the whole recording; for MIDI it is every captured note. The dirty-at-close variant is arguably worse because “Save succeeded” gives false assurance.

**Fix direction:** Make “there is a live take” a first-class guard state: in `request_project_action` and the close check, treat `recording.session.is_some()` like dirty; on close/replace, either commit the take (call `end_recording_for_engine_restart`) or show a “Stop recording and keep/discard the take?” prompt. Never let `replace_project`/`Drop` drop a non-empty `RecordSession` without an explicit decision. Add tests that simulate a session and assert close/New/Open refuse or commit.

### A9-2 — P2 — Take durability: RAM-only buffer, non-atomic write, no retry

**Where:** `recording.rs:40-48` (`AudioTake { samples: Vec<f32> }`), `:338-343`, `:590` (`drain_into`), `:617-680` (`finish_audio_take`), `:673-680` (write failure); `audio_input.rs:388-407` (`write_stereo_wav` = `WavWriter::create`); `audio_input.rs:14-20` (4-second input ring).

**Confidence:** Verified for the buffering and write path; Likely for the crash/kill consequence (not executed).

**Reachable path:** Record audio. Samples accumulate only in `take.samples`; nothing is written until `finish_audio_take`. A process kill, power loss, panic, or OOM loses the whole take. At 48 kHz stereo f32 the buffer grows 384 KB/s → 23 MB/min → **1.38 GB/hour**, unbounded, on top of a full decoded copy made by `recording_to_decoded` at finish (`:681`). If the write fails (disk full, read-only project folder, permission), `write_recording_wav` has already truncated/created the destination and the function returns `false` after dropping `samples`; there is no retry and the UI only shows “Could not save the recording”. A partial WAV remains in the recordings folder with no clip pointing at it. The same `hound` in-place write is used by clip processing (`clip_process.rs:107`), where the path is a temp file, so the user-data risk is the take path.

**Impact:** A failed save loses the same take twice (audio in RAM and no retry). A crash loses the take entirely. Long takes can exhaust memory. This also explains why A9-1 cannot simply “keep the take” on close.

**Fix direction:** Stream the take to a staging file in `recordings_dir` as it is captured (write chunks from `capture_audio_input`), finalize/rename atomically at finish (`AtomicFile` or temp + `persist`), and only then add the clip. Keep the in-memory copy optional for the waveform. On write error, keep the staging file and offer Retry/Discard. Add a test for write failure leaving any earlier destination intact.

### A9-3 — P2 — Undo/redo/history-jump during a take can silently destroy the take

**Where:** `main.rs:881-936` (`perform_undo`, `perform_redo`, `jump_history`); `recording.rs:391-421`, `:452-476` (MIDI), `:690-698` (audio); `model.rs:1597-1618`, `:1675-1701`.

**Confidence:** Verified.

**Reachable path:** Two track-level edits are in history (e.g. add track 2, then arm it). Start recording on track 2. Press Ctrl+Z twice (or Edit > History > an older step, or palette “Undo”) while the take runs. The second undo removes track 2. The recording session keeps `track_id = 2`; at Stop/Space/Record, `finish_recording`:
- MIDI: `self.project.add_clip(track_id, …)` returns `None` because the track is gone → `return false` with **no status message** (`recording.rs:452-476`).
- Audio: the WAV is written successfully, then `add_audio_clip` returns `None` → `return false` with no status (`recording.rs:690-698`), leaving an orphan WAV.

A related hazard: undo restores the old `next_id`, so a subsequently created track can reuse the deleted id and a later-finishing take would attach to the wrong track.

**Impact:** Silent loss of a live take (or an orphan file) after a normal undo. The user gets no feedback, and the track deletion guard that exists for the mouse path (`main.rs:2126-2129`) is bypassed because undo doesn’t go through it.

**Fix direction:** Disallow undo/redo/history-jump while `recording.session.is_some()` (status: “Stop recording before undoing”), or cancel the take explicitly with a prompt. Independently, make `finish_recording` verify the target track before writing anything and report a clear error (and delete/finalize the staging WAV) instead of returning `false` silently.

### A9-4 — P2 — Recovery prompt does not identify the project or snapshot; only the newest snapshot is ever offered

**Where:** `project_files.rs:100-104` (`RecoverySnapshot { origin, project }`), `:152-168` (newest by mtime only), `:555-575` (dialog body), `:576-613` (actions), `:119-133` (only orphaned *locks* are cleaned).

**Confidence:** Verified.

**Reachable path:** Crash with unsaved edits, relaunch. The modal says only “OverDAW closed before your latest edits were saved. A recovery copy is available.” It does not show `snapshot.project.name`, `snapshot.origin`, or the snapshot’s mtime. “Discard” permanently deletes that file (`:610-612`). If two sessions/projects crashed, only the newest `session-*.json` is offered (`:167`); older snapshots remain on disk forever and are never surfaced or cleaned. A corrupt snapshot is also left on disk and re-offered on every launch after the failed Recover (`:580-609` sets `previous = None` without deleting).

**Impact:** The user must choose Recover/Discard blind. Discard is irreversible and can delete the only copy of the project they wanted. Orphaned snapshots silently accumulate in the data directory.

**Fix direction:** Show project name, origin path (or “Unsaved project”), and snapshot timestamp/size in the dialog; list all valid snapshots (newest first) instead of one; delete the chosen snapshot only after a successful recovery, and delete/quarantine unreadable ones; prune snapshots older than N days/size on startup.

### A9-5 — P2 — Export worker has no watchdog or progress; a hung plugin makes the export never finish and the app refuse to close

**Where:** `plugin_worker.rs:175-186` (`child("--render-wav", …, None, cancel)`), `:35-79` (loop has only cancel), `project_files.rs:331-339` (close is canceled while `export.is_running()`), `:925-941` (spinner only).

**Confidence:** Likely (absence is Verified statically; the hang needs a misbehaving plugin to execute).

**Reachable path:** Start a WAV export on a project with a third-party CLAP plugin whose `process()`/load hangs. The render child never exits; the parent has no deadline or heartbeat, so `run_render` waits forever. The dialog shows an indeterminate spinner; the app’s X is canceled every frame with “Wait for the WAV export to finish before closing”. The only escape is reopening the Export window and pressing Cancel (which does kill the child), or killing the process. Long, healthy exports likewise give no progress or ETA, so “is it stuck?” is unanswerable.

**Impact:** Violates the repository’s own stated invariant (“Export cannot hang forever: the subprocess watchdog’s idle timeout starts at launch”). The user can be trapped in an unclosable app and may force-kill during a dirty project (recovery snapshot is their only protection).

**Fix direction:** Add an idle/deadline watchdog started at launch (e.g. no output-file growth or no heartbeat for N seconds → kill + `TimedOut`), have the child write periodic frame-count heartbeats, and surface progress/ETA; on app close while rendering, offer “Cancel export and close”.

### A9-6 — P2 — Project replacement via native picker / drag-drop / guard action leaves `editor_focus` on Mixer

**Where:** `project_files.rs:232-265` (`replace_project` sets `bottom_tab` at `:263` but never `editor_focus`); `main.rs:2006-2012` (focus only corrected on a tab change observed inside the central panel); replacement entry points after the central panel: `project_files.rs:496`/`:720` (picker), `main.rs:2512` (`handle_dropped_files`), `project_files.rs:535-537` and `:586-591` (guard “Don’t Save”, recovery restore).

**Confidence:** Verified.

**Reachable path:** Save layout with the Mixer tab open (`restore_layout` sets `editor_focus = Mixer`, `main.rs:599-602`), or click the Mixer workspace tab. While in the Mixer, use File > Open Project… and choose a project (the picker completes at the end of the frame, after the central panel has been drawn and `previous_tab` has already been captured), or drop a project `.json`, or click “Don’t Save” in the save-changes modal, or recover a crashed session. `replace_project` switches `bottom_tab` to `PianoRoll`, but `editor_focus` stays `Mixer`. On the next frame `previous_tab == bottom_tab`, so the correction at `main.rs:2006` never runs. The Arrangement and Piano Roll are visible but neither owns shortcuts: `timeline.rs:2631-2634` and `piano_roll.rs:875-878` both require the matching focus, so Delete/Backspace, arrows, copy/cut/paste, split/join, quantize, and piano-roll tools do nothing. The status bar also suppresses its selection summary (`status_bar.rs:234-239`).

**Impact:** After a very common action (opening a project while in the Mixer), keyboard editing appears broken until the user clicks a pane heading. Easy to misread as data loss (“Delete does nothing”).

**Fix direction:** In `replace_project`, set `editor_focus` explicitly (e.g. `EditorFocus::Timeline` for the newly shown Arrangement, or PianoRoll when a clip is selected). Add a test that replaces a project while the focus is Mixer and asserts the focus is valid for the new tab.

### A9-7 — P3 — Audio & MIDI Settings cleanup and invalidation gaps

**Where:** `audio_settings.rs:12-14` (early return), `:112-116` (`inputs_listed` latch), `:249-252` (cleanup only on the window’s own X); `main.rs:1774-1777` (toolbar toggle bypasses that cleanup); `main.rs:658` (only output devices refreshed on backend open).

**Confidence:** Verified.

**Reachable path:**
- Click “Test Input”, then close Audio & MIDI Settings with the toolbar “Audio & MIDI” pill (the natural close). `show_audio_settings` becomes false; next frame `draw_audio_settings` returns before the cleanup, so `recording.input_testing` stays true. `update_live_input` keeps the input stream open indefinitely (mic held, input meter in the status bar) with no visible toggle until the window is reopened.
- Press Escape with the window open: it does not close (only the title-bar X does).
- Change the audio backend: `start_audio_device` refreshes `available_devices` (`main.rs:658`) but never clears `recording.inputs_listed`/`available_inputs`, so the input dropdown keeps listing the previous backend’s devices until Refresh.

**Impact:** A microphone/interface can stay open after the settings window is “closed”; the user may believe testing stopped. Backend changes show a stale input-device list.

**Fix direction:** Centralize the close cleanup (run it whenever `show_audio_settings` transitions to false, including the toolbar toggle), handle Escape like the X, and reset `inputs_listed = false` (and the cached input list) whenever `start_audio_device` opens a different host id.

### A9-8 — P3 — Shortcut/command parity gaps

**Where:** `keyboard_input.rs:9-140` (no Ctrl+Shift+D); `timeline.rs:2636-2643` (only when the Arrangement is drawn and focused); `mixer.rs:316-319` (advertises the shortcut in the Mixer); `command_palette.rs:16-47` (command list), `:133-143` (“Record MIDI”), `:200-203` (“Toggle volume automation”); `transport.rs:301-312` (record label/tooltip).

**Confidence:** Verified.

**Reachable path / impact:**
- In the Mixer tab, the track context menu shows “Duplicate Track Ctrl+Shift+D”, but pressing it does nothing (the timeline handler is not drawn; `keyboard_input` handles only Ctrl+T). The palette command does work, so the shortcut is simply unwired in that view.
- Ctrl+K palette has no “New Project”, “Save As…”, “Open Recent”, or “Missing Media…” even though the File menu does; creating a new project is impossible from the palette.
- With “Audio In” selected, the transport accessible label/tooltip (`transport.rs:304,310-311`) and the palette command still say “Record MIDI”; the palette also has no way to choose the source.
- “Toggle volume automation” flips `volume_automation.enabled` but does not insert the track into `timeline.automation_view`, so on a hidden lane the command has no visible effect (and the checklist expects it to reveal the lane).

**Fix direction:** Wire Ctrl+Shift+D in `handle_keyboard_input` for the Mixer tab (or route it through a shared command dispatcher); add the missing File commands to the palette; derive the record labels from `record_audio`; make the automation toggle also reveal the lane (`automation_view.insert(track_id, AutoParam::Volume)`), matching the A-button behavior.

### A9-9 — P3 — Saving mid-gesture leaves `UndoHistory.gesture_start` stale

**Where:** `project_files.rs:303-309` (`gesture_in_progress = false`); `main.rs:2734-2767` (`commit_frame_undo`); `history.rs:75-98`.

**Confidence:** Likely (requires Ctrl+S to land on the release frame of a drag; the mechanism is certain from the code).

**Reachable path:** Hold a fader/clip drag and press Ctrl+S exactly on the frame the mouse button is released. `handle_keyboard_input` runs before the frame’s undo bookkeeping; `finish_save` clears `gesture_in_progress` without `end_gesture`. The release frame then sees `ended_gesture == false`, so `history.gesture_start` keeps the pre-drag snapshot. The next drag’s `begin_gesture` is a no-op and its `end_gesture` pushes the older snapshot, merging two drags into a single undo step.

**Impact:** Undo skips one logical edit step (reverts two drags at once). No data loss; a confusing history.

**Fix direction:** In `finish_save`, if `gesture_in_progress`, call `history.end_gesture(&self.project)` before clearing the flag (or leave the flag alone and let the normal release path end it). Add a test mirroring `end_gesture_with_release_frame_edit_records_single_undo_step` but with a save on the release frame.

### A9-10 — P3 — Grouped polish / tech debt (each Verified unless noted)

1. **Recordings folder name**: `recordings_dir` uses `Path::file_stem` (`recording.rs:879-892`); for the app’s own save name `Song.overdaw.json` (`project_files.rs:694`, default name at `:632`) the stem is `Song.overdaw`, so takes land in `Song.overdaw Recordings`, not `Song Recordings`. The unit test (`recording.rs:955`) uses a path the app never produces, so it doesn’t catch this.
2. **Export dialog keeps a stale destination across a mid-export project switch**: `replace_project` intentionally preserves a running export (`project_files.rs:256-258`); when it finishes, `overwrite` is forced to `true` (`:349-354`). In the new project, the Export window still shows the old destination and an enabled Export button, so one click exports the new project over the previous project’s file without a new confirmation. Narrow (switch while exporting, then export again before another project replace) but a silent overwrite.
3. **Non-modal windows block all editor keys**: `blocks_editor_keys()` includes `export.open` and `show_missing_media` (`project_files.rs:62-73`), so with the Export window open Space, Ctrl+S, Ctrl+K and Delete are dead. These are not modals and the project is exported from a snapshot; only true modals need this gate.
4. **“Save changes before closing this project?”** is shown for New/Open/Demo too (`project_files.rs:509`), and never names the destination project. Cosmetic but misleading.
5. **Tips default hidden**: `AppSettings::default().tips_dismissed = true` (`app_settings.rs:56`) yet the strip is the first-run tip strip; new users never see it until Help > Show Tips.
6. **MIDI activity counters not reset on `attach`** (`midi_input.rs:29-47`): after a device restart the new host’s counters start at zero while `last_activity_count`/`last_dropped_count` retain the old values, so early activity/overflow is not reported until the new counters exceed the old ones.
7. **`auto-arm` not recorded/dirty**: `start_recording` mutates `track.armed` (`recording.rs:294-300`) without a history snapshot or `update_dirty_state`; closing afterwards can lose the arm change with no prompt.
8. **Stale master clip light / meters across project replacement**: `replace_project` doesn’t reset `master_clipped`/`meter_peak_*`; cosmetic.
9. **Recovery temp files**: a killed recovery writer leaves `NamedTempFile` temp files in the Recovery dir; `remove_orphaned_locks` removes only `session-*.lock` (`project_files.rs:119-133`). Disk hygiene only.

---

## 3. Leads not yet traced (hypotheses, not findings)

- **L1 — Queued `FilePicker`/`pending_action` requests survive `replace_project`:** `FileWorkflow` has one `picker` slot plus one `active_picker`; a request assigned while a native dialog is open is queued and later applied to whatever project is current (`project_files.rs:616-755`, `:232-265` does not clear `picker`/`active_picker`). If the platform’s `rfd` dialog is not app-modal (Linux portal), a drop or menu action during the dialog could make the queued save/open apply to the wrong project. Reachability depends on platform modality — needs a manual run on Linux/Windows/macOS.
- **L2 — Dropped input frames compress take timing:** the input ring holds 4 s (`audio_input.rs:14-20`); `Capture::push` increments `dropped` when full, and `drain_into` does not pad silence (`audio_input.rs:109-117`). If the UI thread stalls > 4 s (large project save/load, plugin GUI, OS stall), the take loses the intervening frames and every later sample shifts earlier relative to the timeline by the drop duration; the user is told only at the end (“N frames were lost”, `recording.rs:707-713`). Audibility depends on a stall; needs a manual stress test. Possible fix: append silence for the drained drop delta at the drain boundary (approximate) or abort/flag the take.
- **L3 — Multi-instance races:** there is no project-file lock. Two instances can open/save the same project and can choose the same take filename in the same second (`recording.rs:661-672` checks `exists()` before a non-atomic write). Low likelihood, but the “atomic take” claim is per-instance only.
- **L4 — `resolve_project_paths` cwd fallback can bind the wrong file:** `:1128-1132` uses the process-relative path when the project-relative one does not exist but the same relative name exists under the cwd. A moved project can silently reference an unrelated file. Needs a contrived layout to confirm.
- **L5 — Recovery dialog bypass via drag-drop:** `handle_dropped_files` is not gated by `recovery.previous.is_some()`; a project JSON dropped while the recovery modal is up can load a project and then a subsequent “Recover” replaces it (`project_files.rs:449-462` vs `:545-614`). Modal backdrop blocks menu input, but OS drops are raw input. Low impact; verify interactively.
- **L6 — Export child outlives a force-quit:** `submit` child has no process group/session tie; if the app is force-killed while rendering, the orphan child can still `commit` its atomic destination. Only relevant if the user force-quits during an export; opposite of data loss (unexpected file appears), but worth knowing.
- **L7 — eframe multi-pass side effects:** `App::ui` may run more than once per repaint when `request_discard` is called (egui `run_dyn` loop); `logic()` runs once. This app performs side effects in `ui` (palette/transport/guard). I found no concrete double-execution path (click/key events are consumed on the first pass; drag deltas are zero on the extra pass), but this is an architectural fragility worth a dedicated pass, not a finding.

---

## 4. Unknowns needing a device, ear, or manual DAW run

- Whether losing a live take on window close is considered acceptable by the product; the code path is certain, the UX policy is not.
- Whether a third-party CLAP plugin can actually wedge the render child long enough to reproduce A9-5 (need a deliberately hanging or very slow plugin).
- Whether the input-test stream remaining open after the toolbar close is visible in the OS microphone indicator on Windows/macOS (privacy impact).
- Audibility of the 4 s input-ring drop (L2) under a real UI stall — needs a long project/plugin-GUI stall during a take.
- Platform modality of `rfd::AsyncFileDialog` (L1) on each target OS.
- Audio-device failure mid-take (unplug USB interface): does the take continue and commit with a truncated/extrapolated end? Needs hardware.
- Count-in behavior with a very slow/blocked engine command ring: the UI has no timeout if the engine never starts the count-in (it can be cancelled, but it will sit in count-in indefinitely).
- `AudioHost::start` fallback/device-list behavior on real multi-backend systems (JACK/PipeWire/ASIO).

---

## 5. Top 3 risks in this lane

1. **A9-1 (P1):** a live take is not part of any close/replace guard — closing, New/Open/Demo, drag-drop, or even the “Save” branch of the unsaved-changes prompt silently discards the performance.
2. **A9-2 (P2):** audio takes exist only in an unbounded RAM Vec and are written non-atomically with no retry; a crash, OOM, or disk-full loses the take, and a 1-hour stereo take is ~1.38 GB.
3. **A9-3 (P2):** undo/redo/history-jump during a take can delete the recording track and then drop the finished take without any message (MIDI) or leave an orphan WAV (audio). Runner-up: **A9-5**, the export worker has no watchdog and blocks window close while it runs.

**Subsystem verdict:** The dirty/save/open guard and the on-disk project/recovery/export writes are cleanly factored and genuinely atomic; persistence/load robustness is solid. The weak seam is the live recording session, which is a UI-local structure the lifecycle guards, undo, recovery, and take writer were never taught about.

---

## 6. Test map (what would have caught the above)

| Area | Existing coverage | Gap |
| --- | --- | --- |
| Save guard | `project_files.rs:1234` dirty project + pending action | no recording-session guard test; no close-request test |
| Undo/gesture | `main.rs:2918-3023` | no undo-during-recording; no save-on-release-frame |
| Recording | `recording.rs:941-985` (offset, heard tick) | no take write/retry/failure test; no count-in cancel assertion; no long-take memory guard |
| Recovery | none | no dialog identity/snapshot selection/corrupt-file test |
| Editor focus | none | no replace-while-Mixer-focus test |
| Shortcuts/parity | `transport.rs:1080` layout | no palette/keybind parity test; no mixer duplicate shortcut test |
| Export | `project_files.rs:1188` dialog enablement | no watchdog/hang test; no cross-project destination test |
