# OverDAW Deep Analysis — Recording, Export & File Safety (Checklist 4)

- **Mode / scope:** full-tree inventory + `subsystem:recording/export/file-safety` (A4 of 10).
  Checklist 4 in full; supporting traces through project guards, undo, media relink,
  audio settings, playback/engine restart, CLAP state, and recovery.
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0`
  ("Review fixes: contain status pill width, viewport-based dialog scroll heights").
  Working tree has only untracked audit artefacts (`.opencode/`, `audit/`, root
  `DEEP_ANALYSIS-2026-12-08*.md`); no tracked file was modified by this audit.
- **Commands run:** none of `cargo fmt` / `clippy` / `test` — this is a read-only subagent and
  the parent owns the build gates (see *Not checked*). Read-only inspection used `git status`,
  `git log -1`, `wc -l`, `rg`, and `nl -ba`; no process was started and no file was changed.
- **Metrics:** `scripts/metrics.ps1` not run; the line-count inventory below is the only metric.
- **Prior reports used as leads only:** `audit/2026-12-08/04-recording-export-file-safety.md`,
  root `DEEP_ANALYSIS-2026-12-08.md` / `-codex.md` / `-synthesis.md`, and the
  untracked `DEEP_ANALYSIS-2026-12-08-10agents.md` that appeared during this audit.
  The three root reports describe a newer branch (`f8258ab`, 36+ commits ahead) for many
  recording/export features; those items are marked **Obsolete (feature absent)** below,
  never “Done”.

## Executive summary

Atomic project/MIDI/recovery/settings/export writes are genuinely stage-then-commit, export
protects source media, project files and plugin bundles, and bounce/freeze/clip renders stage
through `TempPath`; that core is healthy. The lifecycles around it are not: an in-progress take
is invisible to every project-replacing guard, Save, and undo (P0-1), takes are RAM-only and
written non-atomically to their final path (P0-2), and export/bounce subprocesses have no
watchdog or progress (P1-2). Input stream death and the 4-second input ring also corrupt takes
silently (P1-3), and a late async clip edit can be applied to a newly opened project (P1-4).
**Top 3:** silent whole-take loss through New/Open/Close/Save; irrecoverable non-atomic take
writes; unbounded export/bounce hangs. **Single next fix:** make
`recording.session.is_some()` a first-class guard predicate with explicit finish/cancel, then
stage takes through `AtomicFile` with a parked-take retry.

## Data-flow traces

### Audio/MIDI record path

1. `start_recording` (`crates/daw-ui/src/recording.rs:284-388`) auto-arms the selected track if
   nothing is armed (`:294-300`), opens the input if recording audio (`:330-343`), disables the
   *engine's* loop (`:349` — the project’s `loop_region.enabled` is not changed), starts the
   engine count-in (`:351-372`) or playback (`:373-388`), and stores the take only in
   `RecordSession` (`:32-48`); nothing is written to disk.
2. Each UI frame `poll_recording` (`recording.rs:723-805`) drains the input ring into
   `AudioTake.samples: Vec<f32>` (`capture_audio_input`, `recording.rs:568-614`), keeps one
   peak per 512 frames for the preview, and folds hardware MIDI events into
   `RecordPhase::Recording.active_notes/notes` (`:771-804`). The take never enters `Project`,
   `saved_project`, the recovery snapshot, or undo history until Stop.
3. Stop paths — Space/Play-Pause (`main.rs:1281-1294`), transport Record/Stop
   (`main.rs:1894-1912`), palette (`command_palette.rs:121-143`), engine restart
   (`recording.rs:200-227`), dev capture (`main.rs:2498-2508`) — wrap `finish_recording(true)`
   in a before-clone + `history.record_snapshot` + dirty update. `finish_recording` itself
   `take()`s the session first (`recording.rs:391-393`); a CountIn phase is cancelled
   (`:411-415`); `commit=false` has no production caller (`:416-419`).
4. Audio Stop calls `finish_audio_take` (`recording.rs:617-721`): final drain, offset trim/pad,
   `<50 ms` rejection, a **racy `!path.exists()` name scan** (`:660-672`), a direct
   `hound::WavWriter::create` at the final path (`audio_input.rs:367-407`), a second
   de-interleaved RAM copy (`audio_input.rs:350-364`), then `add_audio_clip`. A track deleted
   or frozen by undo between Start and Stop makes `add_audio_clip` return `None` (`:690-698`),
   leaving an orphan WAV; a write error returns `false` with the samples already consumed
   (`:673-680`).

### Project guard / save / close path

- `request_project_action` prompts only for `is_dirty || gesture_in_progress`
  (`project_files.rs:197-204`); `replace_project` unconditionally drops the session
  (`:232-253`). The window-close gate uses the same predicate plus `export.is_running()`
  (`:325-340`). Menu New/Open/Demo (`main.rs:1425-1454`), the empty-state demo
  (`main.rs:2375`), palette Open Demo/Undo/Redo (`command_palette.rs:228-234`), dropped JSON
  (`project_files.rs:459-460`), Recent (`main.rs:1440-1443`), and the Open picker
  (`project_files.rs:720`) all funnel through it.
- Guard Save calls `finish_save` (`project_files.rs:275-323`), which clones the project
  **without the live take**, saves it, sets `is_dirty=false`, clears recovery (`:306-309`),
  then applies the pending action (`:311-313`). Ctrl+S / File ▸ Save during a take takes the
  same path (`main.rs:1457-1459`, `keyboard_input.rs:56-58`).
- Undo/redo/history-jump replace `self.project` directly (`main.rs:881-936`) with no session
  check; `release_all_live_inputs` (`main.rs:887,899,924`) sends engine note-offs but does not
  close `RecordPhase.active_notes`.

### Export path

1. The picker captures `overwrite = path.exists()` at return (`project_files.rs:691`), stores
   it in `ExportDialog` (`:749-753`), and `start_wav_export` clones the current project, origin
   path, config and overwrite (`:1066-1091`) into `plugin_worker::export`.
2. `plugin_worker::run_render` writes `render.json` to a tempdir and spawns the same binary
   with `--render-wav`; the parent polls `try_wait` every 20 ms (`plugin_worker.rs:35-79`).
   Renders pass `timeout: None` (`:175-186`); only plugin scans get the 15 s deadline
   (`:33,49,212`). Mix export passes a cancel `AtomicBool`; `render_track` passes `None`
   (`:149` vs `:153-173`).
3. Child `run_requested` (`:81-128`) calls `export_project_to_wav_with_options` /
   `export_tracks_to_wav` (`export.rs:207-431`): validate destination/source media/plugins
   (`:267,495-522`) → build schedule with missing-media warnings (`:308-314`) → fresh offline
   engine/mount CLAPs (`:315-375`) → render into `AtomicFile` staging (`:377-378`) → finalize →
   revalidate destination (`:423`) → `commit(overwrite)` (`:424`).
4. Bounce/freeze reserves a unique `TempPath` (`recording.rs:895-918`, `track_render.rs:279-284`),
   renders through the same worker, decodes, and only swaps the project after a
   stale-track/tempo/session check and `keep()` (`track_render.rs:138-263`). Clip
   reverse/normalize/pitch does the same (`clip_process.rs:86-115,173-235`).

### Recovery and media path

- Recovery writes `RecoverySnapshot { origin, project }` atomically every 10 s **only while
  `is_dirty`** (`project_files.rs:379-419`); the take is not part of `Project`. `clear_recovery`
  joins the writer before deleting (`:439-447`). `discover` takes the newest snapshot across
  all projects and locks it (`:148-184`); the dialog shows neither origin nor time
  (`:545-575`).
- Media is decoded on a single loader thread (`media.rs:39-58`); failures are cached
  (`media.rs:196-213`, `audio_file.rs:458-466`); relink rewrites `file_path` for every
  matching clip but not `duration_secs` (`media.rs:260-292`).

## Findings

### P0-1 — A live take is invisible to every project guard, Save and window-close; the whole performance is silently discarded

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (guard predicate),
  `:232-253` (`replace_project` sets `recording.session = None`),
  `:275-323` (guard Save never finishes the take; clears recovery at `:309`; applies action at
  `:311-313`), `:325-340` (window X: dirty/gesture/export only).
  `crates/daw-ui/src/main.rs:1425-1454` (File New/Open/Demo), `:2375` (empty-state demo),
  `:1440-1443` (Recent), `:1457-1459` (Save), `:881-936` (undo/redo/jump).
  `command_palette.rs:228-234` (Open Demo/Undo/Redo), `project_files.rs:459-460` (dropped
  JSON), `:720` (Open picker). `recording.rs:294-300` (auto-arm mutates `Track.armed` without
  dirty/undo bookkeeping), `main.rs:1895-1902` (record-start branch sets no
  `frame_discrete_edited`, unlike Stop), `mixer.rs:843-845` (mixer arm changes `armed` but
  never sets `out.discrete_edited`).
- **Confidence:** **Verified** — static trace of every entry point. The clean-project case is
  reproducible without any prior edits because `Project::demo_4bar()` and `empty_project()`
  start with an armed track; the auto-arm path is a second clean case.
- **Reachable path:** Open Demo (clean, Track 1 armed) → Record (MIDI or Audio) → File ▸ New /
  Open / Open Demo / a dropped `.json` / recent project / window X. `is_dirty` is still false,
  so `apply_project_action` runs immediately and `replace_project` sets the session to `None`.
  On a dirty project the guard appears, but **Save** writes the project without the
  uncommitted take, reports “Saved”, then applies New/Open and drops the session; only Cancel
  is safe. Ctrl+S during a take on a saved project has the same save-without-take effect,
  sets `is_dirty=false` and deletes the recovery snapshot (`:306-309`). Undo during a take is
  a separate mechanism (P1-1) but shares the same “session is not state” cause.
- **Impact:** The entire performance since Record — unbounded audio samples (≈0.37 MB/s
  stereo f32) or every MIDI note — is lost with no prompt, no WAV, no undo entry, no recovery
  copy and, in the guard-Save case, while the UI explicitly says the user’s work was saved.
  Count-in is also dropped without a prompt; there is simply less data to lose.
- **Fix direction:** Add `self.recording.session.is_some()` to the `request_project_action`
  and window-close predicates. Guard **Save** must first `finish_recording(true)` through the
  existing before-clone/snapshot wrapper (`main.rs:1282-1294`) and only then save (so the take
  clip is in the saved file); guard **Discard** must `finish_recording(false)` explicitly.
  Save/Ctrl+S during a session should either finish first or refuse with a message. Make
  `start_recording` mark the auto-arm as a discrete edit (or snapshot/arm in the wrapper), and
  add `discrete_edited` to the mixer/auto-arm path. Block or finish `perform_undo`,
  `perform_redo` and `jump_history` while a session exists (P1-1).
- **Proof / test:** Add a guard-matrix test (mirror `dirty_project_is_preserved…`,
  `project_files.rs:1234-1263`): clean project + fake live `RecordSession` → New/Open/Close
  sets `pending_action` and leaves project/session intact; guard Save to a path → reload the
  JSON and assert the take clip/audio clip is present; guard Discard → no clip/WAV;
  window-close predicate → `CancelClose`; Ctrl+S mid-take → no “Saved” that omits the take.
  Fault-injection variant: record 2 s, click New, assert the 2 s take file/clip survives or an
  explicit discard occurred.

### P0-2 — Takes are RAM-only and written non-atomically to their final path; any write failure or crash loses the performance and can damage an existing file

- **Where:** `crates/daw-engine/src/audio_input.rs:388-407` (`write_stereo_wav` calls
  `hound::WavWriter::create(path)` directly at the final path, unbuffered per-sample writes at
  `:402-405`); `crates/daw-ui/src/recording.rs:391-392` (`session.take()` consumes the take
  before writing), `:647-672` (racy `!path.exists()` scan; no byte budget on `safe`, only
  `trim()`), `:673-680` (write error → status + `return false`; samples dropped, no retry),
  `:681-702` (second de-interleaved copy and waveform peaks on the UI thread; `add_audio_clip`
  failure at `:690-698` leaves the WAV orphaned), `:879-892` (records beside project else
  data/temp dir). Recovery cannot help: `project_files.rs:379-397` snapshots only `Project`
  and only when dirty.
- **Confidence:** **Verified** for the direct/truncating write, racy scan, drop-on-error and
  orphan clip path. **Likely** for race outcomes requiring another process or a planted
  symlink/file (the window is real but needs interleaving). Crash/disk-full loss follows
  directly from the code.
- **Reachable path:** Record → Stop with disk full/quota hit, recordings directory made
  read-only/deleted, or a permission change. Crash/kill/power loss at any point during the
  take (RAM-only) or during the Stop write. Two OverDAW instances recording the same track
  name in the same second into the same `* Recordings` directory. A file created or a symlink
  resolution changed between the `exists()` scan and `WavWriter::create`. A 300-character
  track name (the sanitiser keeps all alphanumerics/spaces) makes the path component exceed
  the OS limit, so `create` fails after the session has been consumed.
- **Impact:** The whole performance is lost with no retry (`samples` is dropped after
  `finish_recording` already took the session). A failed `WavWriter` leaves a truncated,
  unfinalised WAV at a plausible take name (the next retry in the same second takes a `-1`
  suffix because the partial exists). In the race/symlink case an existing file at the chosen
  name is truncated/replaced. Long takes also grow RAM without bound and the de-interleave
  copy doubles peak memory (a 1-hour 48 kHz stereo take is ≈1.3 GB in the Vec plus a second
  ≈1.3 GB copy at Stop); unbuffered writes freeze the UI thread at Stop.
- **Fix direction:** Write takes like every other user-data file: create an `AtomicFile` in
  the recordings directory, wrap it in `BufWriter`, write header + samples, `sync_all`,
  commit with `overwrite=false`, and iterate suffixes on `AlreadyExists` at **commit** rather
  than by a pre-scan. On failure retain the `AudioTake` (samples + sample rate + intended
  directory/name + offset/dropped count) in a parked/retryable session state with
  Retry/Save-As; never drop the only copy. Truncate the sanitised stem to a byte budget
  (reserve for `-N.wav`). Stream long takes to a staging WAV (or spill chunks) so a crash
  loses at most a bounded tail; optionally write a sidecar recovery marker when a take
  starts. Reuse `recording_to_decoded` only after the file is committed, and consider moving
  the commit/copy off the UI thread.
- **Proof / test:** Fault-injection test with an injectable writer or a small tmpfs: start a
  take, force mid-write failure, assert (a) no file at the final take name (or only a staging
  file that is cleaned), (b) any pre-existing destination is byte-identical, (c) the take is
  parked and Retry after freeing space produces identical PCM. `kill -9` the app mid-take
  and mid-write: assert recovery/retry state or a clearly named partial is present and no
  earlier take is touched. Pre-create every candidate name (or a dangling symlink) and assert
  the new take lands on a suffix and the pre-existing target is untouched. Test a 300-char
  track name and a non-UTF-8 recordings directory.

### P1-1 — Undo/redo/history-jump during a take replaces the project under the live session; the finished take fails silently or becomes an orphan WAV

- **Where:** `crates/daw-ui/src/main.rs:881-936` (`perform_undo`, `perform_redo`,
  `jump_history`; none check `recording.session`); keyboard entry points
  `keyboard_input.rs:132-136`; palette `command_palette.rs:233-234`; loss sinks
  `recording.rs:452-476` (MIDI `add_clip` → `None` → bare `return false`) and `:690-698`
  (audio: WAV already written; `add_audio_clip` → `None` → `false`, no status).
- **Confidence:** **Verified** — every undo path either replaces `self.project` or restores a
  snapshot; the session keeps its old `track_id`/`start_tick`.
- **Reachable path:** Record (audio or MIDI) → Ctrl+Z / Ctrl+Shift+Z / Edit ▸ Undo/Redo /
  Edit ▸ History / palette Undo. If undo removes or freezes the target track, Stop writes an
  orphan WAV and reports nothing (audio) or silently loses all notes (MIDI). If undo restores
  a project where the same track id now holds different content, the take lands on that
  content; if it restores loop enabled, the engine loop is re-enabled mid-take (P2-1).
- **Impact:** The just-finished performance is lost or placed on the wrong track; audio
  survives only as a manually importable orphan. No status message tells the user the take
  failed.
- **Fix direction:** Refuse undo/redo/jump while `recording.session.is_some()` with a status
  message, or finish+snapshot the take first (same wrapper as Stop). Add the same guard to
  the palette, menu, toolbar, keyboard and history menu (one predicate, not five call sites).
- **Proof / test:** Clean project + live MIDI/audio session → each undo entry point is a no-op
  with a message and the session remains; Stop still commits to the original track. After the
  fix, a deliberately deleted/frozen target at Stop must report a clear error and keep the
  take retryable, never return `false` silently.

### P1-2 — Export/bounce/freeze subprocesses have no watchdog or progress; bounce/freeze cannot be cancelled and a hung plugin wedges the app

- **Where:** `crates/daw-ui/src/plugin_worker.rs:175-186` (`run_render` calls
  `child("--render-wav", …, None, cancel)` at `:180`); `render_track` passes `cancel: None`
  (`:153-173`); `child` supports a deadline but it is only used by scans
  (`:33,49,62-70,212`). `track_render.rs:90-93` (single job slot), `:124-133` (thread has no
  abort handle); `project_files.rs:925-941` (spinner + Cancel only while the dialog is open),
  `:783-795` (closing the window removes Cancel), `:331-336` (window-close is refused while
  the export runs).
- **Confidence:** **Verified** — no render deadline is passed anywhere; the parent poll loop
  has a deadline parameter but receives `None`. Progress is only a post-completion
  `ExportSummary`; no frames/heartbeat file is read.
- **Reachable path:** Any plugin whose `process()`/activation hangs or blocks for a long time
  in a mix export or Bounce/Freeze. Mix export spins forever with only a spinner (the child
  is not killed); closing the dialog removes the only Cancel; window-close is then refused
  forever. Bounce/Freeze has no Cancel at all, holds `self.track_render` so every later render
  says “already running”, and switching projects drops the receiver but leaves the worker
  thread and child running. The only exit is force-killing the app, risking edits since the
  last recovery snapshot (≤10 s cadence).
- **Impact:** Application wedge/force-kill; users cannot distinguish a 10-minute render from a
  hang; bounce/freeze cannot be abandoned. The destination WAV itself stays intact
  (`AtomicFile`), but staging orphans remain (P3-2). This directly violates the
  architecture-map invariant that export cannot hang forever and that the watchdog starts at
  launch, not at the first heartbeat.
- **Fix direction:** Pass a real idle deadline from spawn (for example a range/plugin-scaled
  budget, reset by a progress heartbeat; the scan path already starts its deadline at spawn).
  Have the child write progress `{frames_written,total}` atomically every N frames; the parent
  reads it, shows real progress, and kills on no-progress. Thread the cancel `AtomicBool`
  through `render_track`/`TrackRenderJob` with a Cancel button that remains reachable while
  the dialog is closed or minimised. On app exit, terminate render children and clean staging.
- **Proof / test:** Stub plugin/test worker that never returns: assert the parent kills it at
  the deadline, sets the job slot free, leaves the destination absent/byte-identical, and
  returns the UI to Idle; a slow-but-progressing worker resets the deadline and its progress
  is monotonic. Cancel a bounce and assert the thread/child exits and the temp file is removed.

### P1-3 — Input stream death and 4-second ring overflow silently truncate or splice takes; `AudioInput::error_count` is never read

- **Where:** `crates/daw-engine/src/audio_input.rs:15-16` (`BUFFER_SECONDS = 4`),
  `:174-177` (ring full → count `dropped` and **skip** the frame; no silence inserted),
  `:130-138` (`dropped_frames`), `:134-138`/`:197-215` (stream error callback increments an
  atomic; `error_count()` has no production caller — verified by grep across `crates/`).
  `crates/daw-ui/src/recording.rs:630-635` reads only `dropped_frames` at Stop,
  `:707-712` reports the total only in the final status; no per-frame/per-take abort. During
  CountIn `capture_audio_input` simply `discard()`s (`:588-590`), so an overflow there is
  invisible until the post-take count.
- **Confidence:** **Verified** for the unread error counter and skip-not-pad overflow;
  **Likely** for the audible/recorded effect of a real unplug or driver death (device/backend
  dependent, not reproduced here). The 4 s ring size and UI-thread polling schedule make the
  overflow reachable during a long synchronous Save, a large recovery clone, a blocking
  export-dialog action, or a slow machine.
- **Reachable path:** UI stall >4 s during an audio take (large project save, clip
  normalise/export snapshot, OS pause) → ring overflows, later audio is spliced early and the
  take is permanently shorter/shifted, with only a final “N frames lost” message. Unplug the
  input interface or hit a driver error mid-take → the callback stops, no frames arrive, the
  take simply ends short; `error_count` is never inspected, no warning, no automatic stop.
  Engine/output death mid-take leaves the UI session running against a stale playhead while
  input keeps being captured.
- **Impact:** Missing segments become a permanent timing shift of everything after the gap;
  a dead input produces a silently short take. The user has no in-flight warning and cannot
  know the performance is incomplete until (or unless) they inspect the final status.
- **Fix direction:** On each drain, compare `dropped_frames()` with the last seen value and
  insert that many stereo silence frames before the newly drained audio (preserves timeline
  position), and surface a live warning. Read `error_count()` in `poll_recording`; on an
  increase either abort the take with a clear status or keep capturing but mark it damaged
  and stop automatically if no frames arrive for a timeout. Route the error to Audio & MIDI
  Settings (P2-4), not just the transient status. Consider a larger/segmented ring or a
  dedicated capture thread, but padding is required even then.
- **Proof / test:** Fill the input ring past 4 s without draining (unit/integration harness),
  then drain and finish: assert the committed PCM has silence for the missing interval and
  the take length/timeline position is correct. Inject `error_count` increments and zero
  frames during a take: assert the take aborts or is marked damaged and the settings/status
  show it. Device loopback/unplug test remains manual.

### P1-4 — `replace_project` leaves `clip_process` running; an old async edit can be applied to the newly opened project

- **Where:** `crates/daw-ui/src/project_files.rs:259-260` resets `media_loader` and
  `track_render` but **not** `self.clip_process`; `crates/daw-ui/src/clip_process.rs:168`
  stores the job, `:173-235` polls it and applies outputs by matching
  `self.project.audio_clip(track_id, clip_id) == Some(&output.clip)` (`:199-202`), then
  `keep()`s the file and rewrites `file_path` (`:203-218`). The field is otherwise only
  initialized in `DawApp::new` (`main.rs:211-212,313`) and polled every logic frame
  (`main.rs:1309`).
- **Confidence:** **Verified** — static trace; the collision condition is content/id equality
  in the new project, which is easy to hit by reopening the same file or the stock demo.
- **Reachable path:** Select an audio clip → Reverse/Normalize/Pitch (worker starts) →
  immediately File ▸ Open the same project (clean, so no guard), or File ▸ Open Demo after
  processing a demo clip. The old worker finishes after `replace_project`; the new project
  contains a clip with the same `(track_id, clip_id)` and identical `AudioClip`, so the stale
  check passes. The job keeps its `TempPath` and rewrites the new project’s clip to the old
  render, records an undo snapshot and marks the new project dirty. A different project
  normally fails the stale check and drops the temp, but that is luck, not isolation.
- **Impact:** A project the user just opened is silently modified by an edit requested for the
  previous project; saving persists the wrong audio. The only signal is the normal “Reversed
  …” status after the switch.
- **Fix direction:** Clear `self.clip_process` in `replace_project` (drop the receiver; the
  worker’s send fails and its `TempPath` is deleted), or better stamp every async job with a
  project/session generation and ignore outputs whose generation differs. Apply the same
  generation token to any future async edit (`track_render` is cleared today but has no token
  and would benefit).
- **Proof / test:** Inject a `ClipProcessJob` whose sender is held, call `replace_project`
  with a project containing the same clip, then `poll_clip_process`; assert the new project is
  byte-for-byte unchanged, no file is kept, and the status says the edit was discarded.
  Repeat with a different clip id/content and assert the temp is cleaned.

### P2-1 — Loop can be re-enabled mid-take through the ruler, Ctrl+L, or any project-wide sync; MIDI recording then wraps and misplaces notes

- **Where:** `crates/daw-ui/src/recording.rs:349` disables only the **engine** loop
  (`Command::SetLoopEnabled(false)`); the project’s `loop_region.enabled` remains true.
  `finish_recording` restores it (`:398-400`). `main.rs:846-848`
  (`sync_project_to_engine`) sends the project’s loop-enabled flag on every project sync.
  Timeline loop-edge/new drags mutate and enable the region with no session guard
  (`timeline.rs:2360-2411`); `ClipAction::LoopSelection` does the same (`:3167-3174`,
  keyboard Ctrl+L via `clipboard.rs:165`). Transport only disables the loop **button**
  (`transport.rs:432-453`), not the ruler or the project state. `heard_tick`
  (`recording.rs:922-934`) extrapolates linearly and never wraps.
- **Confidence:** **Verified** mechanism. The audible/misplacement effect follows from the
  engine wrap plus the linear `heard_tick`; no looped-take fixture was run.
- **Reachable path:** Default demo/loop-enabled project → Record (engine loop off, model still
  on) → drag a loop edge or Shift+drag a new loop, or press Ctrl+L on a selection; the
  transport reports `loop_changed`, `main.rs:2085-2092` sends `SetLoopEnabled(true)`. Also
  simpler: during a take, duplicate a track / add a return / import MIDI / finish a bounce
  (`main.rs:732,774,858` etc.) → `sync_project_to_engine` sends the still-enabled model flag.
  MIDI notes arriving after the engine wraps are timestamped by linear extrapolation; at Stop
  the project tick is below `start_tick`, so `rel = now_tick.saturating_sub(start_tick)`
  collapses notes to the clip start and the clip length is wrong.
- **Impact:** A recorded MIDI take can be piled at the start or stretched across the loop
  boundary; audio becomes a performance over a looping backing with a linear clip length that
  no longer matches what was heard. The take is “recorded” but musically wrong.
- **Fix direction:** At Record start set `project.transport.loop_region.enabled = false`
  (remember the previous value and restore at finish), and make `sync_project_to_engine`
  preserve the session’s loop-off state. Disable all loop edits/commands (ruler, Ctrl+L,
  palette, `LoopSelection`) while `session.is_some()`. If loop playback is intentionally
  allowed, teach `heard_tick` to wrap and store per-loop-pass take segments.
- **Proof / test:** Start a MIDI take with loop enabled, drag a loop edge/Ctrl+L, record a note
  after the wrap, Stop: assert the note tick matches the heard position (or the action is
  refused). Start an audio take, duplicate a track mid-take, assert the engine never receives
  `SetLoopEnabled(true)` while the session lives.

### P2-2 — Tempo edits during a take rescale the committed audio clip and make MIDI timestamp extrapolation use the wrong map

- **Where:** `crates/daw-ui/src/transport.rs:528-544` (BPM DragValue is not disabled while
  recording); `main.rs:1879-1883` applies tempo and retimes audio live; the tempo lane is also
  editable during a take. `recording.rs:682-689` computes the take’s length from the **final**
  tempo map, and `:922-934` maps event time with the current map while the engine playhead may
  have been published under the previous one.
- **Confidence:** **Verified** mechanism; magnitude depends on when/how far the user drags.
- **Reachable path:** Record → drag BPM (or a tempo lane point) mid-take → Stop. The audio take
  is a continuous seconds-long performance, but its tick length is computed as if the final
  BPM had been in force for the whole take, so it no longer lines up with the click/backing;
  MIDI events near the change can be off by the map mismatch. The same happens if the tempo
  change is applied by undo/redo during the take (P1-1).
- **Impact:** The committed clip is stretched/compressed against the timeline and exported
  incorrectly; the error grows with the time spent under the old tempo.
- **Fix direction:** Snapshot the tempo map (and time signature) at take start and compute the
  clip length/notes from that snapshot, or split the take at tempo points. Disable BPM/tempo
  lane edits during a session, as seeks are already suppressed (`main.rs:2166-2171`).
- **Proof / test:** Record a known-duration tone at 120 BPM, change to 60 BPM halfway through,
  Stop: assert the clip length equals the written PCM duration (not final-BPM-rescaled) and
  MIDI note ticks match the heard timeline. Numeric example: 10 s at 120 BPM is 20 beats, then
  10 s at 60 BPM is 10 beats, so the heard take spans 30 beats = 28,800 ticks at 960 PPQ; the
  current final-map length is 20 s at 60 BPM = 20 beats = 19,200 ticks, 9,600 ticks short.

### P2-3 — Export result lifecycle: errors vanish when the dialog is closed, one relink erases the whole missing list, and follow-up actions can target a different project

- **Where:** `crates/daw-ui/src/project_files.rs:341-355` sets `Finished` but only a successful
  result sets a status; `:783-787` returns immediately when the export window is closed, so a
  later `MissingMedia`/worker-disconnect result has no visible status. `:920-922` resets any
  `Finished` state to `Idle` on any settings tweak, erasing the missing list; `:188-195`
  (`clear_missing_export_error`) resets the whole error, called by `media.rs:291` after **any**
  successful relink. `:256-258` preserves the running dialog across a project switch; then the
  result belongs to the old project, but `:952-990` “Locate File…” calls `relink_audio` on the
  **current** project (`media.rs:260-262` silently `continue`s if the path is not referenced),
  and “Export Anyway” calls `start_wav_export` which clones `self.project` (`:1066-1071`) — the
  new project — to the old destination. `overwrite` is captured at pick (`:691,751,1074`),
  auto-armed after success (`:349-353`), and used at commit (`export.rs:423-424`).
- **Confidence:** **Verified** — all paths are direct calls on the state machine; the
  cross-project action requires a project switch while the render is in flight.
- **Reachable path:** (a) Start export, close the dialog; child fails with MissingMedia or
  worker disconnect → no status, only reopening the dialog reveals it. (b) Missing two files;
  Locate/relink one → `clear_missing_export_error` sets `Idle`, the second is no longer listed
  until a fresh export. Change sample rate after the failure → same. (c) Start export of A,
  open B while it runs, let A return MissingMedia → “Export Anyway” renders **B** to A’s
  destination; “Locate File…” silently does nothing in B. (d) After a success, `overwrite=true`
  means the next export to the same path replaces a since-changed file without a new prompt.
- **Impact:** Silent export failures; the actionable list disappears before the user has fixed
  all files; a cross-project click can commit the wrong project’s audio over the intended
  destination; stale overwrite consent can destroy a file replaced during the render.
- **Fix direction:** Keep the export result/error independent of dialog visibility and show a
  persistent status/toast for failures. Store the missing list separately from the state
  machine; on relink remove only the relinked path and never clear the whole export error.
  Bind the result dialog and follow-up actions to a project generation/snapshot: disable
  Locate/Export Anyway if the current project differs, or reopen the originating project
  before performing them. Re-check destination identity (mtime/size/`same-file`) at commit and
  re-prompt on change; do not auto-arm overwrite after success.
- **Proof / test:** Close the export window while a fake worker returns MissingMedia →
  assert a persistent status/error exists. Two missing files, relink one → assert the other
  remains. Start export, switch project, inject MissingMedia → assert “Export Anyway” is
  disabled or uses the originating project; Locate acts only on that project. Replace the
  destination between pick and commit → assert refusal/prompt and the swapped file intact.

### P2-4 — Audio settings/backend reporting is not honest for input lists, failed device switches and stream errors

- **Where:** `crates/daw-ui/src/main.rs:615-644` tears down `audio_host`/`channels` and clears
  CLAP state **before** attempting `AudioHost::start`; on failure it returns with the old
  output gone (`:640-643`). `:656-658` refreshes `available_devices` after a successful
  backend change but never invalidates `recording.available_inputs`/`inputs_listed`
  (`audio_settings.rs:112-116`). Output errors only increment
  `AudioHost.error_count` (`host.rs:197-215`) and are shown only inside collapsed Engine
  Diagnostics (`audio_settings.rs:242-246`); the status bar still says online whenever
  `audio_host.is_some()` (`status_bar.rs:188-195`). Input-open failures call
  `set_status` only (`recording.rs:509-511`), not the settings window’s `audio_error`
  (`audio_settings.rs:103-104`).
- **Confidence:** **Verified** for the teardown-before-open, stale input list, unread output
  error count and status-only input error. The exact cpal error/unplug timing is
  **Likely**/device-dependent.
- **Reachable path:** Select a backend/device that has disappeared or fails to open → the
  previously working output is already closed, the app goes offline, and only `audio_error`
  in the settings window explains why. Change backend → the input dropdown still lists the old
  backend’s devices until Refresh; selecting one opens the wrong/failed device. Unplug the
  output or input mid-session → the stream error count rises but the UI remains “Audio &
  MIDI” online and the input error never reaches Settings. Select an input that cannot open →
  a status-bar message only; Settings shows no input error state.
- **Impact:** Users lose a working output when a device switch fails; the device list lies
  after a backend change; a dead stream looks online; input failures are easy to miss.
- **Fix direction:** Open the new host/device first and swap only on success (restore/keep the
  old stream on failure). On backend change clear `inputs_listed` and `available_inputs`
  (or refresh both synchronously), and reconcile `selected_input`. Surface input/output
  `error_count` deltas and `AudioInput` open/error state in Audio & MIDI Settings plus a
  persistent status; mark the output offline when the stream has died rather than relying on
  `audio_host.is_some()`.
- **Proof / test:** Fake host/device whose `start` fails: assert the old `audio_host` is still
  playing and the error is shown. Change backend: assert the input list is re-enumerated.
  Increment output/input error counters: assert the settings/status changes and a dead stream
  no longer reads online. Hardware unplug remains a manual/device test.

### P2-5 — Closing Audio & MIDI Settings with the toolbar button leaves “Test Input” running; the microphone stays hot

- **Where:** The toolbar toggles `show_audio_settings` directly (`main.rs:1776`), but
  `draw_audio_settings` early-returns before its cleanup when the flag is false
  (`audio_settings.rs:11-14`), so the `if !open { input_testing = false; }` at `:249-252`
  never runs on that path. `update_live_input` keeps the stream open while `input_testing` is
  true (`recording.rs:545-553`). The window X path sets `open=false` *inside* the function and
  does run the cleanup.
- **Confidence:** **Verified** — direct control-flow trace; no device needed.
- **Reachable path:** Open Audio & MIDI Settings → click “Test Input” → close the window with
  the top-right “Audio & MIDI” button (not the window X). `show_audio_settings` becomes false,
  the draw function returns at line 12, `input_testing` remains true, and
  `update_live_input` sees `input_testing == true` every frame, so the input stream remains
  open and the mic is live with no settings/UI indication (only the status-bar input meter).
- **Impact:** Unexpected/hidden microphone capture, privacy exposure and battery/CPU use until
  the user reopens Settings and clicks “Stop Test” or exits.
- **Fix direction:** Perform the cleanup on every close path: either clear `input_testing`
  where the toolbar toggles the flag, or move the “settings was open last frame” check before
  the early return. Keep monitoring/recording streams alive deliberately (only the test flag
  should be cleared).
- **Proof / test:** Set `input_testing=true`, close via the toolbar flag, run
  `update_live_input`/poll: assert `live_input` is `None` (when no monitoring/recording is
  active). Repeat with the X path and with `monitor_audio=true` to assert monitoring survives.

### P2-6 — Missing-media lifecycle: cached failures never revalidate, relink does not update clip timing, truncated audio loads as a short clip, and one loader thread can wedge all media

- **Where:** `crates/daw-engine/src/audio_file.rs:458-466` serves a cached `failed` entry
  forever; `:369-374` `retry_path` and `:397-400` `clear_failures` have no production callers
  (only tests), except relinking the same path via UI. `crates/daw-ui/src/project_files.rs:1013-1051`
  (Missing Media window) offers only “Locate File…”, no Retry/Refresh/folder search.
  `media.rs:260-292` (relink) rewrites `file_path` but not `duration_secs`, `length_ticks` or
  sample rate; `:45-58` runs all decodes on one thread with no timeout; `:196-213` caches
  Session failures. `audio_file.rs:110-137,209-222` breaks on EOF/IO and returns a non-empty
  prefix without a truncation warning.
- **Confidence:** **Verified** for cache/relink/truncation mechanisms; **Likely** for the
  FIFO/special-file wedge (a blocking `File::open`/decoder on the single thread).
- **Reachable path:** A drive that mounts late (or a file copied into place after the first
  failure) stays “missing” until the project is reopened or the user relinks the exact path;
  clicking Locate and cancelling leaves no retry. Relink a shorter/different file: the clip
  keeps its old tick length and `duration_secs`, so playback/trim/export use the wrong
  window. A half-downloaded WAV/FLAC/MP3 decodes to a shorter clip and exports the hole with
  no MissingMedia warning. A named pipe/FIFO or a stalled network path in the import queue
  blocks the single loader thread, so every later import/relink/session decode waits.
- **Impact:** Wrong audio windows after relink; late media remains unavailable; truncated
  sources silently render short; all media loading stops behind one bad file.
- **Fix direction:** Revalidate cached failures by mtime/size on timer/focus (or on opening
  Missing Media); add Retry/Refresh and a recursive “find by filename” pass. On relink, decode
  and compare sample rate/length, update `duration_secs`/`length_ticks` and warn on a
  mismatch. Compare decoded frames with the container’s reported duration where available and
  surface “truncated” separately from missing. Replace the single unbounded loader with a
  small worker pool plus a per-request timeout/stat before decode; do not `open` FIFOs blindly.
- **Proof / test:** Missing file later appears → clip restores without relaunch. Two missing
  files, relink one with a shorter file → the other stays listed, the relinked clip’s duration
  updates or warns. Truncate a fixture mid-stream → load reports truncation, export does not
  silently bounce the hole. FIFO fixture → loader remains responsive for other requests.

### P2-7 — Project load silently truncates higher-ceiling projects and reads unbounded files; the truncated result is marked clean

- **Where:** `crates/daw-core/src/model.rs:970-1196` `Project::sanitized`: tracks truncated to
  `MAX_TRACKS` (`:971`), effects to 4 (`:1119`), parameter lanes to 8 (`:1138`), return clips/
  audio/frozen/instrument/sends cleared (`:1145-1152`), excess returns demoted. It returns no
  report. `:1223-1226` `load_from_file` uses `read_to_string` with no size cap.
  `crates/daw-ui/src/project_files.rs:216-220` loads it, and `replace_project` records the
  result as the clean saved state (`:250-251`).
- **Confidence:** **Verified** code; the normal UI cannot create >`MAX_TRACKS`, so the loss
  needs a hand-edited/future-version/crafted file (or a future feature). A multi-GB JSON can
  OOM before validation.
- **Reachable path:** Open a project saved by a version with more tracks/effects/lanes, or a
  hand-edited file. Four tracks/effects silently disappear; the app says “Opened …” and
  `is_dirty=false`; the next Save overwrites the original with the truncated project. A huge
  project file aborts at `read_to_string`/allocation, potentially killing the app.
- **Impact:** Silent permanent data loss on open/save; crash/OOM on untrusted or future files.
- **Fix direction:** Cap project file size before reading (stat/`read_to_end` with limit) and
  make `sanitized` return a report; if tracks/effects/lanes were dropped, present a
  “project was reduced” warning and mark the result dirty, or refuse to load and leave the
  current project untouched. Add a schema/version field and enforce limits on load with an
  actionable error.
- **Proof / test:** Fixture with 17 tracks/5 effects/9 lanes → open reports the reduction and
  does not silently round-trip; Save is blocked or warns. A sparse/oversized JSON errors
  without replacing the current project. Existing legacy JSON still loads (no false positive).

### P2-8 — Path resolution can bind a CWD decoy, Save-As keeps absolute paths, and project-local CLAP bundles are rejected on reopen/export

- **Where:** `crates/daw-ui/src/project_files.rs:1122-1135` (`resolve_project_paths`): if the
  project-relative file is missing and the same relative path exists under the launch CWD, the
  CWD file wins and is absolutised into the project. `:278-298` relativises only paths under
  the **destination** folder, so Save-As elsewhere keeps absolute paths into the old folder.
  `:1143-1149` resolves project-relative CLAP bundle paths to absolute, but
  `crates/daw-engine/src/clap_host.rs:739-751` accepts external bundles only when the path is
  inside the configured CLAP search paths; a bundle under the project folder is rejected.
- **Confidence:** **Verified** — direct code paths. The wrong-audio scenario is easy to
  reproduce with a decoy file; the plugin rejection is deterministic for project-local
  bundles.
- **Reachable path:** Move/rename a project’s media folder → open the project from a CWD that
  happens to contain `Vocals/take.wav` → the decoy is played, exported and persisted as the
  clip source. Save-As the project elsewhere → media paths outside the new folder remain
  absolute and break on another machine. A project whose CLAP bundle lives under its own
  folder (hand-authored, or created while that folder was temporarily a CLAP search path)
  loads in the original session, but after save/reopen the relative bundle is absolutised
  outside the configured search paths and rejected by the trust gate; export aborts with a
  CLAP error.
- **Impact:** Wrong audio silently bound to the project (intent corruption); non-portable
  projects; project-local instruments/effects silently fail after reopen and block WAV export.
- **Fix direction:** Never fall back to CWD-relative for project media; leave unresolved
  references missing and let the existing Missing Media dialog handle them. Canonicalise the
  project folder before relativising and implement Collect All & Save. Keep CLAP bundle paths
  absolute, or extend the trust gate to project-relative bundles with the same extension/
  location checks; surface a clear missing-plugin warning rather than aborting the whole
  export.
- **Proof / test:** Fixture with missing project-relative media + CWD decoy → loads as
  MissingMedia, decoy never referenced. Symlinked project folder save/reopen round-trips.
  Project-folder `.clap` save/reopen mounts the same plugin (or a documented refusal), and
  export reports the plugin by name if unavailable.

### P2-9 — Export ignores plugin-reported tail; freeze/bounce inherit the 1.5 s default tail and extend the clip

- **Where:** `crates/daw-engine/src/clap_host.rs:457,505` stores `PluginTail`;
  `:635-647` tracks `tail_changed`, but no production reader exists. `export.rs:286-291`
  clamps only the user’s `tail_secs` 0–10 s; `:391` renders that plus output latency.
  `track_render.rs:115-121` uses `ExportConfig::default()` (`tail_secs: 1.5`) for bounce/
  freeze, and `:193-197,206-218` sets the frozen/bounced clip length from the rendered
  duration including that tail.
- **Confidence:** **Verified** — `PluginTail` is written but never read; the freeze length
  arithmetic is direct.
- **Reachable path:** Export a project whose reverb/delay/CLAP tail exceeds the user tail
  (or 10 s) → the file cuts the ring. Freeze an 8 s @120 BPM track → the frozen render is
  9.5 s, the frozen clip is 18,240 ticks (0.75 bar longer); a later FullSong export of the
  frozen project ends 1.5 s late. Bounce adds the same tail to the new audio clip.
- **Impact:** Audible truncated tails and arrangement-length drift; freeze/bounce timing is
  not neutral.
- **Fix direction:** Store the longest active plugin-reported tail at export/freeze start and
  use `max(user_tail, plugin_tail, safety)` for mix export; for freeze/bounce, render the
  musical length plus a tail but set the clip length to the musical/source length (or make the
  tail explicit in the clip name/length). Add a numeric test using an 8 s track and a 1.5 s
  tail.
- **Proof / test:** A built-in/CLAP effect with a known 3 s tail exported with user tail 0.5 s
  contains the tail (assert non-zero samples past song end up to 3 s). Freeze an 8 s track and
  assert the frozen clip length is 8 s, not 9.5 s, while the follow-up FullSong export still
  includes the intended tail only once.

### P2-10 — Recovery dialog does not identify the snapshot it offers; newest across all projects wins

- **Where:** `crates/daw-ui/src/project_files.rs:100-104` `RecoverySnapshot` stores only
  `origin` and `project` (no timestamp); `:148-184` picks the newest `.json` across all
  projects and locks it; `:545-575` dialog text names neither origin, project name nor time.
- **Confidence:** **Verified** — direct code; disk mtime is the only ordering key.
- **Reachable path:** Two projects crash (or two stale snapshots exist); relaunch → the newest
  snapshot is offered with a generic “Recover your last session?”; the user can recover the
  wrong project, edit it and save over the intended file. The origin is used as the current
  project path but never shown.
- **Impact:** Wrong-project recovery and potential overwrite of an unrelated project.
- **Fix direction:** Store a snapshot timestamp and project name; show origin path, project
  name and formatted time in the dialog; list all candidates (or at least let the user choose)
  rather than silently choosing the newest; mark the recovered project dirty.
- **Proof / test:** Write two snapshots with different origins/timestamps → the dialog
  identifies both; recovering the wrong one is an informed choice.

### P2-11 — Escape cannot cancel a count-in or discard a take; release/panic/dialog paths drop engine note-offs without closing recorded notes

- **Where:** `crates/daw-ui/src/keyboard_input.rs:10-16` (any dialog / unfocused editor calls
  `release_all_live_inputs` and returns), `:68-70` (Escape always `panic_all_notes`),
  `:125-126`; `recording.rs:807-828` releases `qwerty_held`/`mouse_held_note`/piano drag and
  sends `Command::NoteOff`/`AllNotesOff` but never calls `record_note_off`, so
  `RecordPhase.active_notes` stays open; `finish_recording(_, false)` has **zero production
  callers** (grep). Opening any modal (Export, Settings, guard, Missing Media) therefore
  releases the engine notes while the take keeps the original note-on.
- **Confidence:** **Verified** for zero callers and the missing `record_note_off`; audible
  note-length inflation follows from Stop closing active notes at `rel_end`
  (`recording.rs:426-434`).
- **Reachable path:** Hold a computer-key/mouse note during a MIDI take → open Export or
  Audio Settings (or Alt-tab, which clears editor focus) → `release_all_live_inputs` sends the
  engine NoteOff but the session’s active note remains; Stop closes it at the stop tick, so a
  short held note becomes arbitrarily long. Escape during a count-in does nothing to the
  session; Escape mid-take cannot discard it. The Record button / Stop do cancel a count-in,
  but there is no single “discard take” gesture.
- **Impact:** Wrong note lengths in an otherwise valid take; a ruined take cannot be thrown
  away in flight (the user must Stop, commit a WAV/undo step, then delete/undo); count-in
  cancellation depends on finding the Record/Stop button.
- **Fix direction:** Call `record_note_off` for each released note (with the release timestamp)
  before clearing the held maps, including in `panic_all_notes` and the dialog/focus release
  path. Route Escape: if no innermost dialog/menu consumes it, `finish_recording(false)` during
  CountIn/Recording (and close recorded active notes at the panic tick); otherwise let the
  dialog consume it. Add a dedicated Discard Take action with confirmation when a take exists.
- **Proof / test:** Take with a held note, open Export, release, Stop → the note duration
  equals the held time, not stop−start. Take + Escape → no clip, no WAV, session cleared,
  unsaved project edits untouched. Count-in + Escape → cancelled, no clip/WAV.

### P3-1 — Atomic commits never fsync the parent directory; staged files keep restrictive temp permissions

- **Where:** `crates/daw-core/src/file_io.rs:20` (`NamedTempFile::new_in`), `:29-37` (only
  `sync_all` on the file, then `persist`/`persist_noclobber`); no parent-directory `sync_all`.
  `AtomicFile` is used for project/save/export/MIDI/settings/recovery, so this applies to all
  of them.
- **Confidence:** **Verified** code; **Likely** for tempfile’s Unix 0600 default (documented
  behavior). Power-loss-after-rename duration is filesystem/OS dependent (**Unknown**).
- **Impact:** A just-committed project/export can disappear after power loss (the rename was
  not durable); exported WAVs/projects may be unreadable by other local users/tools until
  chmod. Takes (`File::create`) and atomic outputs therefore have inconsistent permissions.
- **Fix direction:** After `persist`, fsync the parent directory (Unix) / flush metadata
  (Windows as available); set destination permissions to a umask-respecting 0644 before
  commit (or document the intended privacy). Add a `stat` assertion to the atomic test.
- **Proof / test:** `stat` an exported file and a project save (mode); power-loss simulation is
  VM/manual only (see *Not checked*).

### P3-2 — Orphan takes, renders and staging files are never garbage-collected

- **Where:** Failed take writes leave the partial at the final name (`recording.rs:673-680`);
  `add_audio_clip` failure leaves the WAV orphaned (`:690-698`); freeze/unfreeze keeps the old
  frozen file (`track_render.rs:177-218`); clip edits keep old renders after undo/delete
  (`clip_process.rs:203-218`); killed export children leave `AtomicFile` staging files in the
  destination directory (`export.rs:377-378`); killed bounce/clip workers leave `TempPath`
  files. There is no startup/periodic sweep; `remove_file` in production only touches
  recovery/locks/result files.
- **Impact:** Recordings folders grow without bound, which feeds back into the P0-2 disk-full
  take-loss path; users cannot tell referenced media from stale renders.
- **Fix direction:** Startup/periodic sweep of `*-Recordings` for unreferenced
  `Bounce/Freeze/Reverse/Pitch/Normalize` files older than the newest project mtime; delete
  stale `.tmp*` staging from export directories; never delete referenced/orphan-suspect takes
  without a size/report and user confirmation.
- **Proof / test:** Fixture with referenced + unreferenced renders → only the unreferenced
  files older than the project are removed; a take referenced by the project is untouched.

### P3-3 — Smaller file/undo hygiene items (verified, low individual impact)

- **Save mid-gesture clears the flag without ending the undo gesture:**
  `project_files.rs:308` sets `gesture_in_progress=false` without
  `history.end_gesture(&self.project)`, leaving `UndoHistory.gesture_start` set; the next drag
  coalesces with the stale start or the release records a near-final snapshot (see
  `history.rs:76-98`). Fix: end the gesture before saving (as media/track render/clip process
  do) or call `end_gesture` in `finish_save`.
- **Failed settings save is recorded as persisted and never retried:**
  `main.rs:577-589` sets `persisted_settings = settings` before/regardless of the result; a
  disk-full settings write is silently not retried until another setting changes. Fix: only
  update the cached settings on success, or schedule a retry with backoff.
- **Developer capture writes its PPM non-atomically:** `capture.rs:112-120` uses `fs::write`
  (truncates first) to `OVERDAW_CAPTURE`; env-gated developer-only. Fix: `AtomicFile`.
- **Non-UTF-8 paths are mangled by `to_string_lossy`:** `recording.rs:693`,
  `media.rs:244,285`, `clip_process.rs:215`, `track_render.rs:198`,
  `project_files.rs:294-295,1134` convert a legal non-UTF-8 filename into replacement
  characters, so the cache/project reference no longer addresses the file; the take/render
  becomes “missing” on reload. Fix: keep `PathBuf`/`OsString` in the in-memory model or refuse
  non-UTF-8 project media with an actionable message.
- **Mixer arm changes `armed` without a dirty/undo signal:** `mixer.rs:843-845` calls
  `set_track_armed` but never sets `out.discrete_edited` (timeline/Inspector do). This is part
  of the P0-1 clean-guard chain; fix by marking it discrete like the other two paths.
- **Unbuffered take write and UI-thread copy:** `audio_input.rs:402-405` writes one sample per
  call; `recording.rs:681/350-364` makes a second de-interleaved copy and waveform peaks on
  the UI thread at Stop. Long takes freeze the UI and peak memory ≈2× the take; fold into
  P0-2’s streaming/BufWriter fix.

## Checked OK

- **Atomic project/MIDI/settings/recovery/export writes:** `AtomicFile` stages in the
  destination directory, `sync_all`s the file and commits with `persist`/`persist_noclobber`
  (`file_io.rs:13-44`); project save `model.rs:1215-1220`, MIDI export
  `project_files.rs:725-733`, settings `app_settings.rs:118-124`, recovery
  `project_files.rs:398-405`, export `export.rs:377-424`. Commit-time no-clobber is enforced,
  and the `file_io` test proves the destination stays intact until commit
  (`file_io.rs:63-74`). Disk-full/kill-mid-write leaves the previous atomic destination intact
  (staging orphan is P3-2).
- **Export destination protection:** project file, every source media/frozen clip and
  non-builtin CLAP bundle are compared with `same-file`/absolute-path identity before render
  and re-checked after finalize (`export.rs:267,423,495-522`); the hardlink test passes
  (`:586-618`). Missing media requires explicit permission and creates no destination
  (`:731-775`). Unavailable active CLAP aborts before opening the destination (`:833-862`).
- **Export cancel/error atomicity:** cancel kills the child; the staging file is not committed
  and the destination stays intact. A child error returns a `RenderResult::Failed` and the
  parent publishes no destination (`plugin_worker.rs:54-78,119-126,181-185`). Bounce/freeze
  and clip process reserve unique `TempPath`s, keep only after `keep()` and stale checks, and
  preserve the original on any failure (`track_render.rs:138-218`, `clip_process.rs:173-235`).
- **Export range/tail math for the user tail:** start/end tick → sample, output-latency skip,
  loop-region vs full-song bounds, PCM/float format and the WAV size cap are tested
  (`export.rs:272-306,385-416,777-831,947-1007`). Tail is the user value (plugin tail gap is
  P2-9), and `frames_written` includes it truthfully.
- **Take-adjacent guards that do exist:** deleting the recording track is refused
  (`main.rs:2126-2129`); freezing/bouncing the recording track is refused at start and poll
  (`track_render.rs:94-102,160-164`); timeline/piano-roll seeks are suppressed mid-take
  (`main.rs:2166-2171,2416-2420`); the input device dropdown is disabled during an audio take
  (`audio_settings.rs:118-152`); output/backend switches commit the take first
  (`main.rs:615-616`); count-in is cancelled by Record/Stop (`recording.rs:411-415`,
  `transport.rs:294-305`); short/empty takes create no clip (`recording.rs:638-642`); record
  offset is applied in whole stereo frames with a passing test (`recording.rs:863-873,941-958`).
- **Monitor path:** the monitor feed resamples and drift-corrects independently of the record
  ring (`audio_input.rs:231-336`), with a passing resample test; record takes use the input
  rate and the engine resamples playback (`graph.rs:1580-1657`).
- **Load safety:** a corrupt/missing project leaves the current project untouched
  (`project_files.rs:216-224`); recovery `clear_recovery` joins the writer before deleting
  (`:439-447`); the recovery writer creates its directory and stages atomically (`:398-405`);
  settings sanitize finite ranges (`app_settings.rs:82-110`). Silent load truncation and the
  lack of a file-size cap are P2-7.
- **Backend reporting for the successful output path:** after a successful open the UI shows
  the actual backend, device, sample rate and channels (`main.rs:106-108,656-658,
  status_bar.rs:163-187`), and the output device list is refreshed on backend change
  (`main.rs:656-658`). Input-list invalidation, stream errors and failed-switch rollback are
  P2-4; Test Input cleanup is P2-5.
- **Stream cleanup on the X path:** closing Audio & MIDI Settings via the window X clears
  `input_testing` (`audio_settings.rs:249-252`) and `update_live_input` closes the stream when
  no test/monitor/record is active (`recording.rs:545-553`); `close_live_input` detaches the
  monitor feed and track (`:516-527`); `Drop` closes the input and output streams
  (`main.rs:242-255`).

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Not checked (A1) | No new RT-path audit here; recording reads the input ring only on the UI thread. |
| Timing & tempo | Not checked (A2) | Tempo-mid-take interaction is P2-2; core tick math not re-audited. |
| CLAP & built-in plugins / PDC | Not checked (A3) | Plugin tail ignored (P2-9) and project-bundle trust (P2-8) are the only lens crossings. |
| Recording, export & file safety | **At risk** | Atomic project/export core healthy; take lifecycle (P0-1/P0-2), render watchdog (P1-2), input integrity (P1-3), clip-process generation (P1-4) are the gaps. |
| Persistence & formats | **At risk** | Atomic saves hold; silent `sanitized` truncation + unbounded load (P2-7), CWD path binding (P2-8). |
| DSP correctness | Not checked (A6) | Out of lens. |
| UI focus, shortcuts & DPI | Not checked (A7) | Escape routing and dialog focus are touched only in P2-11/P2-5. |
| Undo / clipboard / automation | **At risk** | Undo during a live take swaps the project (P1-1); save-mid-gesture gesture leak (P3-3). |
| Perf & scalability | **At risk** | RAM-only takes + duplicate copy + unbuffered write (P0-2/P3-3); single media loader (P2-6). |
| Tests & CI | **At risk** | No tests for guard matrix, take atomicity, watchdog, plugin_worker/media/settings; CI default features only (see *Not checked*). |

## Checklist 4 coverage

| Checklist item | Verdict | Evidence |
| --- | --- | --- |
| Every user-data write stages then commits; overwrite at commit; disk-full/kill leaves previous intact | **Project/MIDI/settings/recovery/export OK; takes FAIL** | `file_io.rs:29-44` and passing test; takes P0-2. |
| Take lifecycle: count-in/Escape cancellation, failed-take discard only clears take, recovery identifies project/time | **FAIL** | Count-in cancel via Record/Stop OK; Escape/discard absent P2-11; no failed-take park P0-2; recovery unidentified P2-10. |
| Guards: New/Open/Demo/Close, palette Play/Pause, dropped JSON, window X all through same guard | **FAIL** | Play/Pause/Stop/Record finish correctly; New/Open/Demo/Close/dropped JSON/window X/undo do not (P0-1/P1-1). |
| Export: watchdog from launch, real progress heartbeat, actionable missing media, bound to origin project, tail, offline reset, overwrite policy | **PARTIAL** | Watchdog/progress fail P1-2; missing/bound/overwrite P2-3; tail P2-9; offline engine reset and destination protection OK. |
| Backend honesty: actual opened backend/device incl. fallback, device-list invalidation, input errors to Settings, stream cleanup on all close paths | **PARTIAL** | Successful output actual + output list refresh OK; input list/errors/output errors/failed switch P2-4; toolbar close hot mic P2-5; X cleanup OK. |

## Prior audit re-verification

The three root `DEEP_ANALYSIS-2026-12-08*.md` reports describe `f8258ab`; the current tree is
`9dbdb8e`. `audit/2026-12-08/04-…` and the untracked `DEEP_ANALYSIS-2026-12-08-10agents.md`
describe this HEAD and agree on the core take findings; I re-read every cited site independently.

| Prior item (recording/export/file lens) | Verdict at `9dbdb8e` | Current evidence |
| --- | --- | --- |
| P0-1 live take invisible to guards/close/Save | **Still open** | `project_files.rs:197-204,253,275-313,325-340`; guard Save never finishes the take. |
| P0-2 RAM-only/non-atomic take, no retry | **Still open** | `audio_input.rs:388-407`; `recording.rs:391-392,647-680`; recovery `project_files.rs:379-397`. |
| P1-1 undo/redo/history during take | **Still open** | `main.rs:881-936`; loss `recording.rs:452-476,690-698`. |
| P1-2 ring splice/unread input errors/no silence padding | **Still open** | `audio_input.rs:15-16,130-138,174-177,197-215`; no `error_count` UI caller. |
| P1-3 export/bounce no timeout, no progress, no bounce cancel | **Still open** | `plugin_worker.rs:175-186`; `track_render.rs:90-93,124-133`; dialog only cancel `project_files.rs:925-941`. |
| P1-4 CWD media decoy | **Still open** | `project_files.rs:1122-1135`. |
| P2-1 export overwrite consent stale/auto-armed | **Still open** | `project_files.rs:691,751,349-353,1074`; commit `export.rs:423-424`. |
| P2-2 no progress; missing list erased | **Still open** | `project_files.rs:920-922,188-195`; `media.rs:291`; errors also invisible when dialog closed `project_files.rs:341-355`. |
| P2-3 failure cache forever, relink no timing/rate, single loader | **Still open** | `audio_file.rs:458-466,369-374`; `media.rs:45-58,260-292`. |
| P2-4 recovery dialog identifies nothing; newest wins | **Still open** | `project_files.rs:100-104,152-168,545-575`. |
| P2-5 racy take path/long track name | **Still open** | `recording.rs:647-672`; no byte budget. |
| P2-6 no discard; Escape only panics; held notes open | **Still open** | `recording.rs:416-419,807-828`; zero `finish_recording(false)` callers; `keyboard_input.rs:68-70,125-126`. |
| P2-7 truncated decode silently short | **Still open** | `audio_file.rs:110-137,209-222`. |
| P2-8 project-local CLAP bundle rejected after save/reopen | **Still open, mechanism corrected** | `project_files.rs:1143-1149` absolutises; `clap_host.rs:739-751` requires search-path location — so the prior “keeps relative” wording is wrong, the rejection remains. |
| P2-9 tempo/arm mid-take | **Still open** | `transport.rs:528-544`; `main.rs:1879-1883`; `recording.rs:682-689,922-934`; add loop divergence P2-1. |
| P2-10 MIDI record ring overflow | **Still open** | `midi_in.rs:151` 1024-event ring; `recording.rs:771-804`. |
| P2 “parked failed takes” retry feature | **Obsolete (feature absent)** | No parked-take state exists; a failed write simply returns `false` (`recording.rs:673-680`). |
| P3-1 no parent-dir fsync; staging 0600 | **Still open** | `file_io.rs:20,29-37`. |
| P3-2 orphan takes/renders/staging, no GC | **Still open** | `recording.rs:673-698`; `clip_process.rs:203-218`; `track_render.rs:177`; no sweep. |
| P3-3 non-UTF-8 lossy, corrupt settings overwrite, capture PPM, load truncation, mixer arm dirty | **Still open** | `recording.rs:693`; `media.rs:244,285`; `project_files.rs:294-295,1134`; `app_settings.rs:76-80`; `capture.rs:112-120`; `model.rs:971`; `mixer.rs:843-845`. |
| f8258ab-only recording/export features: take lanes/comping, Save-Take-As, parked takes, stems/return stems, stem normalisation, looped/warped clip retime, section ops, auto-write/Touch-Latch guard, device_chain | **Obsolete (feature absent at 9dbdb8e)** | Symbols/files do not exist at this checkout; do not implement fixes conditioned on them. |
| Root report claim “guard Save calls finish_recording” (`project_files.rs:787-810` at f8258ab) | **Obsolete/does not apply** | At this HEAD `finish_save` never calls `finish_recording`; the take-loss path is P0-1. |
| Core atomicity/export-cancel/clip-staging items marked OK by prior audits | **Done/OK** | `file_io.rs:29-44`; `export.rs:377-424`; `track_render.rs:177-218`; `clip_process.rs:199-235`; re-read and unchanged. |
| Regressed relative to `9dbdb8e` | **None** | No tracked file changed; only untracked audit artefacts. |

## Recommended sequence

1. **Recording guards (P0-1/P1-1).** One predicate family
   (`recording.session.is_some()`) in `request_project_action`, the window-close poll, and
   `perform_undo`/`perform_redo`/`jump_history`. Guard Save must finish the take through the
   existing before-clone/snapshot wrapper; Discard must call `finish_recording(false)`; Ctrl+S
   during a take must finish or refuse. Mark auto-arm/mixer-arm as discrete edits. This is the
   smallest diff and removes the only silent whole-take-loss chain reachable by ordinary
   clicks.
2. **Atomic, retryable takes (P0-2).** `AtomicFile` + `BufWriter` + commit-time no-clobber;
   byte budget; park the take on failure with Retry/Save-As; stream long takes or at least move
   the copy/commit off the UI thread. Fault-injection tests before any streaming refactor.
3. **Take integrity (P1-3, P2-1/P2-2, P2-11).** Pad ring drops with silence, read
   `error_count` and abort/warn, snapshot/disable tempo and loop during a take, close recorded
   notes on every release path, add Escape discard.
4. **Async isolation (P1-4, P2-3).** Clear/version `clip_process` on project replace; bind
   export results/follow-ups to the originating project generation; keep export errors visible
   outside the dialog.
5. **Render watchdog/progress (P1-2).** Spawn-deadline + heartbeat + cancel for export and
   bounce/freeze; keep Cancel reachable; kill children on exit.
6. **Backend settings honesty and cleanup (P2-4/P2-5).** Rollback failed device switches,
   invalidate input lists, surface input/output errors, clear Test Input on every close path.
7. **P2/P3 file hygiene (P2-6…P2-10, P3-1…P3-3).** Load caps/report, path resolution/trust,
   plugin tail, recovery identification, parent fsync/permissions, orphan sweep, save-mid-
   gesture. Do not split the god-files (`timeline.rs`, `main.rs`, `clap_host.rs`) until the
   P0/P1 fixes and their tests are in place; the refactor would make the guard/atomicity diff
   much harder to review.

## Not checked

- **No cargo/fmt/clippy/test run.** This is a read-only subagent; the parent owns the shared
  target and build gates. No claim is made about the current test suite, formatting or clippy.
- **No real audio/MIDI hardware pass.** Input unplug/stream-error behavior (P1-3), monitor
  feedback, latency-offset alignment, clock drift, device fallback and cpal error callback
  timing are code-traced; effects are marked **Likely/Unknown** where device-dependent.
- **No fault injection executed.** Disk-full mid-take, `kill -9` mid-write/mid-export,
  power-loss-after-rename and a hung plugin are traced from code, not reproduced. The
  fix-direction sections specify the tests to add.
- **No Windows/macOS path/permission/dialog behavior.** The 0600/rename/`create_new` points are
  Linux-read; Windows reserved names and macOS bundle behavior were not exercised.
- **Feature-gated backends not compiled:** `asio`, `jack`, `pipewire`, `realtime`,
  `realtime-dbus` (`crates/daw-engine/Cargo.toml:8-13`, `crates/daw-ui/Cargo.toml:17-22`);
  CI (`.github/workflows/ci.yml`) builds default features only. Backend behavior under those
  features is unverified.
- **File depth:** All 60 `.rs` files, 6 `Cargo.toml`s, CI, scripts, manifests and root docs
  were inventoried; 37 `.rs` were read end-to-end, 4 targeted (`clap_host.rs`, `graph.rs`,
  `mixer.rs`, `timeline.rs`), and 19 non-lens files (`tempo.rs`, `time.rs`, `fx.rs`,
  `sequencer.rs`, `synth.rs`, all `daw-plugins/*`, `clap_ui.rs`, `clipboard.rs`,
  `piano_roll.rs`, `tempo_lane.rs`, `theme.rs`) were only full-file grep-scanned for
  `fs::`, `File`, `Wav`, `save`, `load`, `record`, `export`, `Path`, `remove`, `persist` plus
  header/signature inventory. No additional production file-write/record/export path was
  found in them, but they were not line-audited for their own lenses. `Cargo.lock` and the four
  `.ttf` binaries were structurally/by-name only; `target/` was excluded.
- **Prior audits** were used as leads, not trusted: every finding above was re-derived from
  the current source. The root reports’ `f8258ab` features are marked Obsolete, not Done.

## Appendix — files and line counts

Depth: **F** = read end-to-end; **T** = targeted regions (recording/export/file/guard paths);
**G** = inventoried/signature + full-file grep for the file/record/export symbols above.
All paths are under `crates/`; line counts are from `wc -l` at HEAD `9dbdb8e`.

**daw-core (10 files):** `command.rs` 818 F · `file_io.rs` 76 F · `history.rs` 457 F ·
`intervals.rs` 87 F · `lib.rs` 43 F · `midi.rs` 407 F · `model.rs` 3166 F · `shared.rs` 116 F ·
`tempo.rs` 471 G · `time.rs` 568 G.

**daw-engine (14 files):** `audio_edit.rs` 447 F · `audio_file.rs` 700 F ·
`audio_input.rs` 483 F · `clap_host.rs` 3028 T · `export.rs` 1094 F · `fx.rs` 816 G ·
`graph.rs` 3287 T · `host.rs` 288 F · `lib.rs` 45 F · `metronome.rs` 359 F ·
`midi_in.rs` 364 F · `sequencer.rs` 1278 G · `synth.rs` 646 G · `tempo_clip.rs` 184 F.

**daw-plugins (9 files):** `chorus.rs` 107 G · `compressor.rs` 112 G · `delay.rs` 118 G ·
`drums.rs` 357 G · `dsp.rs` 164 G · `framework.rs` 600 G · `keys.rs` 234 G ·
`lib.rs` 396 G · `reverb.rs` 172 G.

**daw-ui (26 files):** `app_settings.rs` 167 F · `audio_settings.rs` 254 F · `capture.rs` 120 F ·
`clap_sync.rs` 308 F · `clap_ui.rs` 813 G · `clipboard.rs` 542 G · `clip_edit.rs` 251 F ·
`clip_process.rs` 303 F · `command_palette.rs` 242 F · `engine_commands.rs` 212 F ·
`keyboard_input.rs` 339 F · `main.rs` 3024 F · `media.rs` 310 F · `midi_input.rs` 65 F ·
`mixer.rs` 1682 T · `piano_roll.rs` 3441 G · `plugin_worker.rs` 231 F ·
`project_files.rs` 1264 F · `recording.rs` 986 F · `status_bar.rs` 367 F ·
`tempo_lane.rs` 265 G · `theme.rs` 2835 G · `timeline.rs` 5650 T ·
`track_inspector.rs` 674 F · `track_render.rs` 368 F · `transport.rs` 1212 F.

**overdaw-clap (1 file):** `lib.rs` 6 F. **Total: 60 `.rs`, 47,419 lines.**

**Manifests/docs/CI/scripts read:** root `Cargo.toml`; `crates/daw-core/Cargo.toml`,
`crates/daw-engine/Cargo.toml`, `crates/daw-ui/Cargo.toml`, `crates/daw-plugins/Cargo.toml`,
`crates/overdaw-clap/Cargo.toml`; `.github/workflows/ci.yml`;
`scripts/build-overdaw-clap.ps1` (15), `build-overdaw-clap.sh` (15),
`install-free-clap-plugins.ps1` (141); `plugins/README.md`,
`plugins/free-clap-plugins.json`; root `DEEP_ANALYSIS-2026-12-08.md` (40,169 B),
`-codex.md` (40,362 B), `-synthesis.md` (41,812 B), `-10agents.md` (62,057 B, appeared during
the audit); `audit/2026-12-08/*.md` (12 reports, 480 KB); and the skill references under
`.opencode/skills/daw-deep-analysis/references/`. `Cargo.lock` was structurally inspected
(529 packages) and not semantically audited; the four `.ttf` binary fonts were not decoded.
