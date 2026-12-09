# OverDAW Deep Audit 04 — Recording, Export & File Data Safety (Checklist 4)

- **Scope:** `daw-ui/src/recording.rs`, `capture.rs`; `daw-engine/src/audio_input.rs`,
  `audio_file.rs`, `export.rs`, `audio_edit.rs`; `daw-core/src/file_io.rs`;
  `project_files.rs` save/export/recovery paths; supporting traces through
  `graph.rs`, `midi_in.rs`, `host.rs`, `transport.rs`, `main.rs` guards,
  `plugin_worker.rs`, `media.rs`, `clip_process.rs`, `track_render.rs`, `model.rs` save/load.
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0`
  ("Review fixes: contain status pill width, viewport-based dialog scroll heights").
- **Git status at start (and unchanged at end, apart from this file):**
  `?? .opencode/`, `?? DEEP_ANALYSIS-2026-12-08*.md` (3 untracked root files, not read for
  findings, not overwritten). No tracked file modified by this audit.
- **Commands run:**
  - `cargo test -p daw-core file_io` → **1 passed**
    (`staged_write_preserves_destination_until_commit_and_respects_no_clobber`).
  - `cargo test -p daw-engine --lib -- recorded_takes_round_trip missing_media_requires
    source_media_cannot audio_buffer_cache_caches_missing` → **4 passed**.
  - No full-workspace test, fmt, or clippy run — see *Not checked*.
- **Prior reports:** the untracked root `DEEP_ANALYSIS-2026-12-08*.md` files were **not**
  trusted or cited; every finding below was re-derived from source at this HEAD.

## Files read

Prompt said 56 `.rs` files; this tree actually has **60** (`find crates -path '*/src/*.rs'`),
plus root `Cargo.toml` and 5 crate `Cargo.toml`s (all 6 read in full).

- **Deep, full read (30):** `daw-core/{file_io,lib,midi,shared,intervals}.rs`,
  `daw-engine/{audio_input,audio_file,audio_edit,export,host,midi_in,metronome,tempo_clip,lib}.rs`,
  `daw-ui/{recording,capture,project_files,plugin_worker,media,clip_process,track_render,
  audio_settings,midi_input,app_settings,keyboard_input,command_palette,clip_edit,
  engine_commands}.rs`, `overdaw-clap/src/lib.rs`, `daw-ui/src/clap_sync.rs`.
- **Deep, targeted sections (11):** `daw-engine/{graph,clap_host}.rs` (count-in, monitor
  feed, bundle trust gate), `daw-core/{model,command,history,tempo,time}.rs` (save/load,
  sanitised, add-audio-clip, history/tempo APIs), `daw-ui/{main,transport,timeline,mixer}.rs`
  (recording wrappers, guards, undo, device restart, arm/locate/preview hooks).
- **Skimmed (19):** `daw-engine/{synth,fx,sequencer}.rs`, `daw-plugins/{lib,framework,dsp,
  drums,keys,chorus,compressor,reverb,delay}.rs`, `daw-ui/{piano_roll,theme,clipboard,
  clap_ui,track_inspector,status_bar,tempo_lane}.rs` — headers, public outlines, tests,
  and grep for every recording/file/export hook (`fs::`, `File::`, `WavWriter`, `Path`,
  `recording`, `export`, `session`); none beyond the targeted sections touch file writes.

## Executive summary

Project save, MIDI export, recovery snapshots and WAV export stage-then-commit correctly
(`AtomicFile`: `sync_all` + `persist`/`persist_noclobber`), and export refuses to clobber
protected media — that core is healthy. The losses are in lifecycles around it: a live
recording is invisible to the New/Open/Close/quit guards and to undo, so ordinary clicks
silently discard an entire take (P0-1); takes live only in RAM and are written
non-atomically on Stop, so a crash, kill, disk-full or OOM loses the whole performance
with no retry (P0-2). Export/bounce subprocesses have no timeout and bounce has no cancel
(P1-3). Most important fix: make `recording.session.is_some()` a first-class guard
predicate everywhere, and stage takes through `AtomicFile` with a parked-take retry.

## Data-flow traces

### Record path (audio)

1. `start_recording` (`crates/daw-ui/src/recording.rs:284-388`) opens the shared input via
   `AudioInput::start` (`crates/daw-engine/src/audio_input.rs:36-100`): CPAL callback
   `Capture::push` (`audio_input.rs:157-185`) folds channels to stereo, sanitises to
   `[-1,1]`, pushes to a 4-second ring (`BUFFER_SECONDS`, `audio_input.rs:16,63`) and a
   monitor ring. Ring-full frames increment `dropped` and are **skipped, not replaced
   with silence** (`audio_input.rs:174-177`).
2. Count-in is engine-timed: `Command::StartCountIn` (`recording.rs:357`) →
   `graph.rs:1250-1261` → `Metronome::start_count_in` (`metronome.rs:83-92`); on finish
   the engine starts playback (`graph.rs:1053-1055`), and the UI transitions
   `CountIn → Recording` only after seeing stopped then playing telemetry
   (`recording.rs:737-768`).
3. Each UI frame `poll_recording → capture_audio_input` (`recording.rs:568-614`) drains
   the ring into `AudioTake.samples: Vec<f32>` (RAM only). The first drain is trimmed by
   elapsed post-count-in ticks (`recording.rs:594-602`). MIDI takes instead accumulate
   `notes`/`active_notes` in the session (`recording.rs:241-282,771-804`), timestamped
   via `heard_tick` (`recording.rs:922-934`).
4. Stop routes: Space/palette/transport button → `toggle_play_or_finish_recording`
   (`main.rs:1282-1294`), record/stop buttons (`main.rs:1895-1912`), palette
   (`command_palette.rs:121-143`) — each clones `before`, calls
   `finish_recording(true)`, and only on `true` records an undo snapshot + dirty flag.
   Engine restart commits too (`recording.rs:202-227`, called from `main.rs:616`).
5. `finish_recording` (`recording.rs:391-477`) **`take()`s the session first** (line 392),
   stops transport, then for audio calls `finish_audio_take` (`recording.rs:617-721`):
   final drain, offset trim/pad, `<50 ms` rejection, path picked by `exists()` scan
   (lines 660-672), `write_recording_wav` → `WavWriter::create` directly at the final
   path (`audio_input.rs:388-407`), then `add_audio_clip` + cache insert. MIDI path
   builds a clip in the project only (lines 452-476).

### Export path (WAV mix / bounce / freeze)

1. Native picker returns a path; `overwrite = path.exists()` is captured **at pick time**
   (`project_files.rs:691,749-753`). Extension-append re-checks existence (`:692-715`).
2. `start_wav_export` (`project_files.rs:1066-1091`) clones the project + origin path and
   spawns a thread → `plugin_worker::export` (`plugin_worker.rs:130-186`), which writes
   `render.json` to a fresh tempdir and spawns **thissame binary** `--render-wav <in> <out>`.
   Parent polls `try_wait` every 20 ms (`plugin_worker.rs:48-79`); timeout is `None` for
   renders, `Some(15 s)` only for plugin scans (`:33,212`). UI Cancel sets an
   `AtomicBool` (`project_files.rs:937-941`); parent kills the child (`plugin_worker.rs:54-61`).
3. Child `run_requested` (`plugin_worker.rs:81-128`) calls
   `export_project_to_wav_with_options` / `export_tracks_to_wav` (`export.rs:207-431`):
   `validate_destination` (project file + source media + plugin bundles, hardlink-aware)
   → render into `AtomicFile` staging in the destination directory (`export.rs:377-378`)
   → `writer.finalize()` → re-validate → `output.commit(overwrite)` (`export.rs:422-424`).
   Result returns via `result.json` written with plain `fs::write` in the tempdir
   (`plugin_worker.rs:126`).
4. Bounce/freeze (`track_render.rs:267-285`) reserves a `TempPath` in the recordings dir
   (`recording.rs:895-918`), renders to it through the same worker (`overwrite: true`,
   `plugin_worker.rs:166-167`), decodes, and only in `poll_track_render` (`track_render.rs:138-264`)
   `keep()`s the file and swaps the project, after a stale-track/tempo/session check.
   Clip edits (`clip_process.rs:86-115,172-235`) follow the same reserve→write→`keep()` pattern.

### Save path (project / MIDI / settings / recovery)

- `finish_save` (`project_files.rs:275-323`): snapshot CLAP states, clone project,
  relativise paths under the project folder (lexical `strip_prefix`, `:278-298`),
  `check_destination` against project file/media/bundles (`:1153-1181`), then
  `save_to_file_with_overwrite` → `write_atomically` (`model.rs:1215-1220` → `file_io.rs:40-44`).
  On success only: mark clean, clear recovery, then apply any pending action (`:303-313`).
- Recovery: background thread serialises a cloned `RecoverySnapshot{origin, project}` and
  `write_atomically(..., true)` every 10 s **only while `is_dirty`** (`project_files.rs:379-419`);
  `clear_recovery` joins the writer before deleting (`:439-447`).
- Load: `Project::load_from_file` (`model.rs:1223-1226`) parses + `sanitized()`; failure
  leaves the current project untouched (`project_files.rs:216-224`).
- Path resolution on open: `resolve_project_paths` (`project_files.rs:1122-1151`)
  absolutises relative media/plugin refs against the project folder (with a CWD fallback, P1-4).

## Failure-sequence table

| # | Sequence (user action → …) | Exact loss |
|---|---|---|
| F1 | Record (auto-armed track, clean project) → File ▸ New/Open/Demo, Recent, dropped `.json`, or palette Open Demo | `request_project_action` sees `is_dirty=false` (`project_files.rs:197-204`) → `replace_project` sets `recording.session=None` (`:253`). **Entire RAM take lost** (audio samples or all MIDI notes since Record), no prompt, no WAV. |
| F2 | Record on dirty project (or timeline-armed) → New → guard **Save** | `finish_save` clones the project **without the uncommitted take** (`project_files.rs:277,300-301`), reports success, then applies the action → session dropped (`:311-313,253`). Take lost **despite** the user choosing Save. Discard does the same knowingly; Cancel is the only safe button. |
| F3 | Record on clean project → close window (X) | Close guard checks only `is_dirty \|\| gesture \|\| export.is_running()` (`project_files.rs:326-340`); recording is absent → app exits. **Entire take lost.** |
| F4 | Crash / kill / power loss / OOM **during** recording | Samples exist only in `AudioTake.samples` (`recording.rs:40-48`); recovery snapshots serialise only `Project` and only when `is_dirty` (`project_files.rs:385-397`). **Whole take** lost; at 48 kHz stereo f32 the Vec alone is ≈0.37 MB/s (≈1.3 GiB/hour, before the de-interleaved copy at `audio_input.rs:350-356`). |
| F5 | Disk full / quota / permission change **at Stop** | `session.take()` already consumed the take (`recording.rs:392`); `WavWriter::create` truncates the final path and `write_sample` fails mid-file (`audio_input.rs:402-406`) → error status, `return false`, **samples dropped, no retry, partial unfinalised WAV left** at the take name. |
| F6 | Undo / Redo / History-jump **mid-take**, then Stop | `perform_undo/redo/jump_history` replace `self.project` with no session check (`main.rs:881-936`). Audio: WAV written, then `add_audio_clip` fails on the vanished track → silent `return false` (`recording.rs:690-698`), orphan WAV, no clip. MIDI: notes vanish silently (`recording.rs:452-476`). |
| F7 | UI stall > 4 s during audio take (long synchronous save, huge project, GC-like pause) | Ring holds 4 s (`audio_input.rs:16`); overflow frames are discarded and later audio **splices early** (`audio_input.rs:174-177`). Loss = stall−4 s of audio **plus** a permanent timing shift of everything after it; only a `dropped frames` count in the end status (`recording.rs:707-712`), no silence padding. |
| F8 | Input device unplugged / stream error mid-take | Callback errors only increment a counter (`audio_input.rs:211-213`) that **no UI code reads** (`AudioInput::error_count` has no UI caller). No frames arrive; take continues shorter than the performance, outage missing, no warning. (Exact CPAL behaviour device-dependent — Likely.) |
| F9 | Cancel export mid-render | Parent kills child (`plugin_worker.rs:54-61`); staging `NamedTempFile` in the destination dir is never unlinked on SIGKILL → **orphan `.tmpXXXX` litter** ≈ rendered size; destination itself intact (commit never reached). App crash mid-export: same orphan, destination intact. |
| F10 | Plugin hangs during WAV export | No render timeout (`plugin_worker.rs:180` passes `None`; child render loop `export.rs:391-416` has no watchdog). Spinner forever until manual Cancel. Bounce/freeze: **no cancel at all** (`plugin_worker.rs:171` passes `None`, `track_render.rs:131-133` thread has no abort); job blocks all further renders (`track_render.rs:90-93`); killing the app risks edits since the last recovery snapshot (≤10 s cadence, `project_files.rs:391`). |
| F11 | Power loss just after a successful Save/Export commit | `commit` does `sync_all` on the file only — no parent-directory fsync (`file_io.rs:29-37`). Rename may not survive; window is OS/filesystem-dependent (Unknown duration). Previous file or absence reloads. |
| F12 | Project moved media missing, same relative path exists under launch CWD | `resolve_project_paths` prefers the CWD file and absolutises it (`project_files.rs:1128-1135`) → **wrong audio bound**, then saved/exported as the project's media. |
| F13 | Two projects crash; relaunch → recovery dialog | Newest snapshot across **all** projects wins (`project_files.rs:152-168`); dialog shows no origin path or timestamp (`:545-575`, struct `:100-104`) → user can recover the wrong project and save it over the intended one. |

## Findings

### P0-1 — Recording is invisible to project guards and window-close; ordinary clicks silently discard the whole take

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards only
  `is_dirty || gesture_in_progress`), `:325-340` (window close: same + export), `:253`
  (`replace_project` sets `recording.session = None`), `:275-323` (`finish_save` never
  finishes the take); auto-arm path `crates/daw-ui/src/recording.rs:288-300` (mutates
  `track.armed` without dirty/undo bookkeeping; the start branch at `main.rs:1895-1902`
  sets no `frame_discrete_edited`, unlike the finish branch).
- **Confidence:** Verified — static trace above (F1–F3); every New/Open/Demo/Close entry
  funnels through `request_project_action` (`main.rs:1427,1442,1453,2375`,
  `command_palette.rs:228`, `project_files.rs:460,720`).
- **Reachable path:** Arm-by-record or mixer-arm (mixer arm at `mixer.rs:843-845` also
  skips `discrete_edited`, so `is_dirty` stays stale-clean) → start take → File ▸ New.
  With timeline-arm the project is dirty, the guard **does** prompt — but Save saves a
  project that does not contain the take and then discards it (F2).
- **Impact:** Entire in-progress performance — unbounded (minutes of audio, or every
  MIDI note), with no prompt in the clean case and a misleading "Saved" in the guard case.
- **Fix direction:** Add `self.recording.session.is_some()` to both guard predicates.
  Guard-Save must `finish_recording(true)` first through a before-clone/snapshot wrapper
  (as `main.rs:1282-1294` does), then save; Discard must explicitly cancel the session.
  Prove: test that a clean project + live session prompts on New/Close and leaves the
  session intact on Cancel; guard-Save test asserts the committed clip is in the saved file.

### P0-2 — Takes are RAM-only and written non-atomically; crash/disk-full at Stop loses the performance with no retry

- **Where:** `crates/daw-ui/src/recording.rs:392` (`session.take()` consumes the take before
  writing), `:673-680` (write error → status + `return false`, samples dropped),
  `:660-672` (path chosen by racy `!path.exists()` scan); `crates/daw-engine/src/audio_input.rs:388-407`
  (`WavWriter::create(path)` truncates the final file in place; error mid-loop drops the
  writer unfinalised); recovery cannot help (`project_files.rs:379-397` snapshots `Project`
  only, gated on `is_dirty`).
- **Confidence:** Verified (code trace F4/F5). Crash-during-write and disk-full are the
  reachable triggers; no fault-injection was run (see *Not checked*).
- **Reachable path:** Record → Stop with disk full/quota hit, recordings dir deleted or
  made read-only mid-take, or kill/crash/power loss at any point during recording or the
  Stop-write. Contrast the correct patterns already in-tree: export staging
  (`export.rs:377,424`) and clip edits via `TempPath`+`keep()` (`clip_process.rs:99-108,203`).
- **Impact:** Whole take (F4). On write failure: a truncated WAV with an unpatched header
  sits at the plausible take name, the session is already consumed, and the user cannot
  retry — quantised loss = 100% of the take; partial file size = whatever filled the disk.
  Long-take RAM: ≈0.35–0.37 MB/s in the Vec plus a second de-interleaved copy at commit
  (`audio_input.rs:350-356`) — a 1-hour 48 kHz take peaks above ~2.5 GiB.
- **Fix direction:** Stage through `AtomicFile` with `overwrite=false` commit (reuse the
  `file_io.rs` machinery under a `BufWriter`); on failure **park the take** (keep
  `samples` + path in `RecordingState`) with a Retry/Save-As affordance instead of
  dropping it; stream long takes to a staging WAV (or spill chunks) once parked-retry
  exists. Prove with fault injection: fill a tmpfs/ulimit to fail mid-write and assert
  (a) pre-existing destination byte-identical, (b) no partial file at the take name,
  (c) retry after freeing space succeeds with identical samples.

### P1-1 — Undo/redo/history-jump during recording replaces the project under the live session and silently fails the take

- **Where:** `crates/daw-ui/src/main.rs:881-936` (`perform_undo`, `perform_redo`,
  `jump_history` — none check `recording.session`); failure sinks at
  `crates/daw-ui/src/recording.rs:690-698` (audio: `add_audio_clip` → `None` → bare
  `return false`, no status) and `:452-476` (MIDI: `add_clip` → `None` → `false`).
- **Confidence:** Verified.
- **Reachable path:** Ctrl+Z / Ctrl+Shift+Z / Edit ▸ History during a take (keyboard path
  `keyboard_input.rs:132-136` also unguarded) → Stop.
- **Impact:** Audio: performance survives only as an orphan WAV in the Recordings folder
  with no clip and no message (recoverable only by manual import). MIDI: total loss.
  If undo restores the same track id with different content, the take lands on the wrong track.
- **Fix direction:** Refuse undo/redo/jump while `session.is_some()` (status message), or
  finish+snapshot the take first. Prove: dirty-clean project + live session → Undo is a
  no-op with message; existing history tests still pass.

### P1-2 — Recorded timeline integrity: ring overflow splices audio, stream death is silent, and input/output clock drift is uncompensated on the recorded copy

- **Where:** `crates/daw-engine/src/audio_input.rs:16,63` (4 s ring), `:174-177` (overflow
  frames dropped, no silence inserted), `:211-213` (stream errors counted, never read by
  UI — `error_count()` `audio_input.rs:136-138` has no UI caller), `:68-74,146-153`
  (recording producer and monitor producer are separate; drift correction at
  `:227-310` applies **only** to `MonitorFeed`), `crates/daw-ui/src/recording.rs:635,707-712`
  (dropped count reported at end, gaps not padded).
- **Confidence:** Verified for ring splice + unread error counter; **Likely** for
  unplug/drift magnitudes (needs a device; sample-rate mismatch itself is handled —
  take rate comes from the input at `recording.rs:341` and clip length is computed at
  that rate, `:682-689`).
- **Reachable path:** UI stall >4 s mid-take (F7); device unplug/driver error mid-take (F8);
  long take on two independent clocks: drift error grows linearly — at 100 ppm mismatch a
  10-minute take ends ~60 ms adrift of the backing/click and plays back stretched against
  the timeline, invisible in the WAV.
- **Impact:** Missing segments become timing shifts (everything after a gap is early by
  the gap length); silent short takes on disconnect; unbounded end-drift on long takes.
- **Fix direction:** Insert silence for dropped frames (preserve timeline position) and
  surface `error_count` deltas in `poll_recording` (abort or at least loud-status the
  take); resample/anchor the recorded copy the way `MonitorFeed` anchors monitoring, or
  at minimum measure input frames vs engine playhead frames over the take and warn.
  Prove: synthetic stall test (undrained ring) yields silence-padded take of correct
  length; fake-clock drift grows the take by the injected ppm.

### P1-3 — Export/bounce subprocesses have no timeout and bounce/freeze has no cancel or progress

- **Where:** `crates/daw-ui/src/plugin_worker.rs:175-186` (`run_render` passes
  `timeout: None` for both export and track render; cancel `Some` only for mix export,
  `:149` vs `None` at `:171`), `:49-71` (20 ms poll loop exists but deadline is `None`);
  `crates/daw-ui/src/track_render.rs:90-93,131-133` (single job, no cancel handle);
  export UI shows a spinner only (`project_files.rs:925-941`); child result is written
  once at the end (`plugin_worker.rs:119-126`).
- **Confidence:** Verified.
- **Reachable path:** Any hung/slow CLAP plugin (native or third-party) in a mix export or
  Bounce/Freeze. Mix export is manually cancellable (child killed, destination intact —
  checked OK below); bounce/freeze is not cancellable short of killing the app.
- **Impact:** Indefinite hang (CPU spinning in the worker); for bounce, the only exit is
  killing OverDAW, risking unsaved edits since the last recovery snapshot (~10 s cadence).
  No progress means users cannot distinguish slow from hung.
- **Fix direction:** Give renders a deadline (scaled to range/plugin count, or idle-based
  once progress heartbeats exist); thread the `AtomicBool` cancel into track renders with
  a Cancel button in the status/dialog; have the child report frames rendered via the
  result file periodically. Prove: a stub plugin that sleeps forever is killed by the
  watchdog and the UI returns to Idle with the destination untouched.

### P1-4 — Project-relative media resolution can silently bind the wrong file from the launch directory

- **Where:** `crates/daw-ui/src/project_files.rs:1122-1135` (`resolve_project_paths`:
  project-folder candidate missing **and** same relative path present under CWD ⇒ CWD
  file wins and is absolutised into the project, then saved by `finish_save`'s
  relativisation at `:278-298`).
- **Confidence:** Verified.
- **Reachable path:** Move/rename project media folder → open project launched from a
  directory containing a coincidentally-named `Vocals/take.wav` → wrong audio plays,
  exports, and is persisted as the clip's source.
- **Impact:** Wrong-audio project (silent data corruption of intent; user files untouched).
  Same code absolutises with `std::path::absolute` (lexical), so symlinked project
  folders also fail to relativise on save and break portability.
- **Fix direction:** Never fall back to CWD-relative for project media; unresolved refs
  stay missing (the Missing Media dialog already exists). Canonicalise the project
  folder before relativising. Prove: fixture with missing project-relative file + CWD
  decoy loads as MissingMedia, decoy untouched/unreferenced.

### P2-1 — Export overwrite consent is captured at pick time and goes stale; a successful export silently arms overwrite for the next run

- **Where:** `crates/daw-ui/src/project_files.rs:691` (`overwrite = path.exists()` at
  picker return), `:751,1074` (stored in dialog, used at export start), `:349-353`
  (after success, `export.overwrite = true` unconditionally); commit side
  `file_io.rs:31-32` (`persist` replaces whatever is at the destination at commit time).
- **Confidence:** Verified mechanism.
- **Impact:** Another app/user replacing the destination during a long render is
  overwritten without re-confirmation (consent was for the file seen at pick time);
  re-exporting after a success overwrites a since-replaced file with no prompt.
  (The no-overwrite direction is safe: `persist_noclobber` at commit, F9-row.)
- **Fix direction:** Re-check destination identity (mtime/size or the `same-file`
  identity) at commit and re-prompt on change; don't auto-arm overwrite after success —
  rely on the native save dialog next pick. Prove: swap destination mid-render →
  export refuses/prompts and the swapped file is intact.

### P2-2 — No export progress, and the actionable MissingMedia list is erased by unrelated actions

- **Where:** `crates/daw-ui/src/project_files.rs:925-941` (spinner only),
  `:920-922` (any settings tweak resets `Finished → Idle`, discarding the missing list),
  `crates/daw-ui/src/media.rs:291` + `project_files.rs:188-195` (first successful relink
  clears the whole export error, losing still-missing items).
- **Confidence:** Verified.
- **Impact:** Users can't tell a 10-minute render from a hang (compounds P1-3); after
  fixing one missing file they must re-run the export to rediscover the rest.
- **Fix direction:** Progress callback (frames rendered/total) from child to dialog;
  keep `MissingMedia` state across setting changes and remove only relinked entries.
  Prove: two missing files, relink one → dialog still lists the other.

### P2-3 — Missing-media lifecycle: failures are cached forever, relink does no identity check, and there is no folder search

- **Where:** `crates/daw-engine/src/audio_file.rs:458-466` (cached `failed` served without
  re-probing; `clear_failures`/`retry_path` at `:370-400` have **no production callers** —
  only tests), `crates/daw-ui/src/media.rs:260-295` (relink rewrites `file_path` for all
  clips sharing the old path but never updates `duration_secs` or checks rate/length),
  `crates/daw-ui/src/media.rs:45-58` (single loader thread, no timeout — one wedged decode
  blocks all later imports), `crates/daw-ui/src/media.rs:164-167` (manual per-path picker only).
- **Confidence:** Verified (the cache-forever behaviour is even asserted by the existing
  test at `audio_file.rs:670-678`).
- **Impact:** A drive that mounts late stays "missing" until reopen/relink-by-hand;
  relinking a wrong/shorter file silently mismatches clip duration; moving a whole media
  folder means one picker per distinct file with no search-by-name.
- **Fix direction:** Revalidate failures on a timer/focus event (stat mtime), verify
  relinked duration/rate against the clip (warn + offer trim), add a "search folder by
  filename" pass. Prove: file appears on disk → clip restores without relaunch.

### P2-4 — Recovery dialog does not identify the snapshot it offers

- **Where:** `crates/daw-ui/src/project_files.rs:100-104` (snapshot stores `origin` only,
  no timestamp), `:148-184` (newest across all projects selected), `:545-575` (dialog
  text names neither origin nor time).
- **Confidence:** Verified (F13).
- **Impact:** Wrong-project recovery; saving after recovery can overwrite an unrelated
  project file with another project's edits.
- **Fix direction:** Show origin path + snapshot mtime + project name; list candidates
  when several exist. Prove: two sessions' snapshots → dialog identifies each.

### P2-5 — Take path selection is a racy exists-check feeding a truncating create, and long track names can make a take unsavable

- **Where:** `crates/daw-ui/src/recording.rs:647-672` (name sanitisation keeps unicode
  alphanumerics/spaces, no length cap; suffix scan via `path.exists()`), then
  `audio_input.rs:402` (`WavWriter::create` truncates whatever is at the path).
  Same pattern family: `reserve_render_path` caps at 40 chars (`recording.rs:902-917`) —
  takes don't.
- **Confidence:** Verified for the race window and the length failure (component >255 B
  → `create_dir_all`/`create` error → P0-2 path).
- **Impact:** A file created at the chosen take path between scan and create (other app,
  sync client, second OverDAW instance recording the same track name in the same second)
  is truncated and replaced by the new take. A long/unicode track name loses the take at Stop.
- **Fix direction:** Create the take file with `create_new` (or stage via `AtomicFile`
  per P0-2) and iterate suffixes on `AlreadyExists`; truncate the sanitised stem to a
  byte budget. Prove: pre-create the candidate path → take lands at `-1` with the
  pre-existing file byte-identical.

### P2-6 — There is no discard-take gesture; Escape only panics notes and held notes close inflated

- **Where:** `crates/daw-ui/src/keyboard_input.rs:68-70,125-126` (Escape → `panic_all_notes`),
  `crates/daw-ui/src/recording.rs:823-828` (`panic_all_notes` clears held keys **without**
  `record_note_off`); `finish_recording(commit=false)` at
  `recording.rs:416-419` exists but has **no caller** in `crates/` (verified by grep);
  count-in cancel happens only via `finish_recording` on a CountIn phase (`:411-415`).
- **Confidence:** Verified.
- **Impact:** A ruined take cannot be discarded in flight — the user must Stop (committing
  a WAV + undo step) then undo/delete. Escape mid-MIDI-take leaves computer-key notes open
  until Stop, closing them at the stop tick (`recording.rs:426-434`): wrong lengths, not loss.
- **Fix direction:** Escape (or a dedicated shortcut) during CountIn/Recording calls
  `finish_recording(false)` when no inner dialog/menu owns Escape; `panic_all_notes`
  should close recorded notes at the panic tick. Prove: take + Escape → no clip, no WAV,
  notes not inflated.

### P2-7 — Truncated audio files decode as silently-short clips (exports then bounce the hole)

- **Where:** `crates/daw-engine/src/audio_file.rs:110-138` (EOF/`IoError` breaks the loop;
  `DecodeError` packets skipped), `:209-222` (any non-empty prefix returns `Ok`).
- **Confidence:** Verified mechanism; **Likely** audible impact for MP3/FLAC truncations
  (WAV data-chunk length usually surfaces as a decode error/EOF — either way prefix wins).
- **Impact:** A half-downloaded or crash-truncated source plays/exports short with no
  MissingMedia warning; export `build_export_schedule` treats it as present.
- **Fix direction:** Compare decoded frames against the container's reported duration
  (where available) and surface a "truncated" warning distinct from missing. Prove:
  truncate a fixture mid-stream → load reports truncation instead of clean Ok.

### P2-8 — Saving relativises CLAP bundle paths under the project folder, which the loader's trust gate then rejects on reopen

- **Where:** `crates/daw-ui/src/project_files.rs:286-296` (`bundle_path` relativised like
  media) vs `crates/daw-engine/src/clap_host.rs:742-751` (`load_from_path` requires the
  bundle inside configured CLAP search paths) and `:1126` (`resolve_project_paths` keeps
  relative bundle refs relative, so they never re-enter a search path either).
- **Confidence:** Verified chain.
- **Impact:** A project-local plugin that loaded once fails to mount after save+reopen
  (silent in playback; hard error in export, `export.rs:349-364`) — arrangement renders
  without that instrument/effect.
- **Fix direction:** Don't relativise `bundle_path` (keep absolute), or extend the trust
  gate to project-relative bundles with the same extension check. Prove: save/reopen
  round-trip with a project-folder bundle mounts identically.

### P2-9 — Tempo/arm mutations during a take are unguarded and rescale or misdirect the take

- **Where:** tempo edits apply live (`main.rs:1879-1883` retime + resync while a session
  may be running); finish computes clip length with the **final** tempo map
  (`recording.rs:682-689`) and MIDI ticks from the **current** map (`:194-198`);
  arm toggles in timeline/mixer (`timeline.rs:1057`, `mixer.rs:843-845`) don't move the
  session's fixed `track_id` (`recording.rs:32-37`) but do move monitoring (`:95-105`).
  Seeking, by contrast, **is** guarded (`main.rs:2167,2416`).
- **Confidence:** Verified mechanism; audible magnitude Likely.
- **Impact:** Mid-take tempo change stretches/compresses the committed clip against the
  performance; re-arming mid-take monitors a track that isn't recording.
- **Fix direction:** Capture the tempo map (or bpm) at take start and compute the clip
  from it; disable arm toggles during a session like the input-device dropdown
  (`audio_settings.rs:119-152`). Prove: tempo change mid-take leaves clip length/notes unchanged.

### P2-10 — MIDI record ring overflow loses notes and strands note-offs

- **Where:** `crates/daw-engine/src/midi_in.rs:151` (1024-event ring), `:259-271` (push
  failure → `dropped_count`, shared with the engine ring), `crates/daw-ui/src/recording.rs:771-804`
  (events recorded only if still in Recording phase when drained), `:426-434` (stranded
  active notes closed at stop tick).
- **Confidence:** Verified; overflow needs >1024 events queued during a UI stall
  (dense playing + freeze) — Likely rare.
- **Impact:** Lost NoteOns (silent missing notes) or lost NoteOffs (notes inflated to
  Stop). The overflow status exists (`main.rs:1317-1319`) but arrives after the loss.
- **Fix direction:** Enlarge/segment the record ring, drain in `poll_recording` before
  other work (already first — verify frame ordering), and on overflow close active notes
  at the last seen tick with a per-take warning. Prove: injected 2000-event burst during
  a stall → all notes present or a named loss report.

### P3-1 — Atomic commits never fsync the parent directory; staged files keep restrictive temp permissions

- **Where:** `crates/daw-core/src/file_io.rs:29-37` (file `sync_all` only; `persist`
  retains `NamedTempFile`'s 0600 on Unix — **Likely**, tempfile's documented default).
- **Impact:** Post-commit power loss can lose the rename (F11, window Unknown);
  exported WAVs/projects may be unreadable by other local users/tools until chmod.
- **Fix direction:** fsync the parent dir after persist; set destination permissions
  (0644 umask-respecting) on the staging file before commit. Prove: `stat` on exported
  file; power-loss simulation is manual/VM-only (see recommendations).

### P3-2 — Orphaned render/take/staging files are never garbage-collected

- **Where:** undo/delete of a clip never deletes its WAV (`clip_process.rs:203-218` keeps
  the rendered file; project undo just stops referencing it); bounce/clip-process
  `TempPath`s orphan on crash/kill before `keep()` (`track_render.rs:177`, `clip_process.rs:203`);
  killed export children leave staging files (F9); no sweep exists (grep: `remove_file`
  in production code touches only recovery/lock/result files).
- **Impact:** Recordings folders grow unboundedly — which feeds back into P0-2 disk-full
  take loss over months of use.
- **Fix direction:** Startup/periodic sweep of `*-Recordings` for unreferenced
  `Bounce/Freeze/Reverse/…` renders older than the newest project mtime, with a size
  report. Prove: orphan fixture removed, referenced media untouched.

### P3-3 — Smaller file-hygiene items (verified, low individual impact)

- **Non-UTF-8 paths are mangled by `to_string_lossy`** on store
  (`recording.rs:693`, `media.rs:244,285`, `clip_process.rs:215`, `track_render.rs:198`,
  `project_files.rs:294-295,1134`): valid-UTF-8 spaces/unicode are fine (paths never go
  through a shell — `plugin_worker.rs:42-48`, `project_files.rs:1108-1111`), but a
  non-UTF-8 filename (legal on Linux) becomes replacement-char≠actual and unrelocatable.
- **Corrupt `settings.json` is silently reset then overwritten:**
  `app_settings.rs:76-80` falls back to defaults on parse failure; autosave
  (`main.rs:1322-1327` → `app_settings.rs:118-124`) then replaces the file — prefs/recents
  lost without a backup.
- **Dev capture writes its PPM non-atomically** to whatever `OVERDAW_CAPTURE` names
  (`capture.rs:112-120`, `fs::write` truncates first) — developer-only, env-gated.
- **Project load silently truncates >`MAX_TRACKS`** (`model.rs:971`) and `replace_project`
  marks the result clean (`project_files.rs:250-251`) — only reachable from
  crafted/future-version files today (UI enforces the cap), hence P3/Unknown.
- **Mixer arm toggle doesn't signal a discrete edit** (`mixer.rs:843-845`, cf. timeline
  `timeline.rs:1057-1058`) — contributes stale-clean state to P0-1 sequences.

## Checked OK

- **Atomic project/MIDI/settings/recovery/export writes:** `AtomicFile` stages in the
  destination directory, `sync_all`, then `persist`/`persist_noclobber` — commit-time
  overwrite enforcement, destination intact on failure. Covered by the passing
  `file_io` test and `write_atomically` callers (`model.rs:1219`, `project_files.rs:404,732`,
  `app_settings.rs:123`, `midi.rs:307`).
- **Export destination protection:** re-validated before **and after** render
  (`export.rs:267,423`), hardlink/symlink-aware via `same-file`
  (`file_io.rs:47-55`); passing test proves source media survives byte-identical.
  Missing-media export requires explicit permission and creates no destination
  (passing test); unavailable CLAP likewise aborts before opening the destination.
- **Export cancel leaves no partial destination:** child killed before commit; only
  staging litter remains (F9). Export is bound to its cloned originating project
  (`project_files.rs:1070-1091`); engine-restart commit of a live take also works
  (`recording.rs:202-227`).
- **Clip edits & bounce/freeze:** stage to unique `TempPath`, project pointer swaps only
  after successful `keep()` + stale checks (`clip_process.rs:199-218`,
  `track_render.rs:157-187`); original file preserved on any failure. Recording-track
  renders are refused at start and poll (`track_render.rs:94-102,160-164`).
- **Take-adjacent guards that do exist:** delete-track of the recording track refused
  (`main.rs:2126-2130`); timeline/piano-roll seeks suppressed mid-take
  (`main.rs:2167,2416`); input-device switch disabled while recording audio
  (`audio_settings.rs:119-152`); output-device switch commits the take first
  (`main.rs:615-616`). Monitor path resamples and drift-corrects correctly
  (`audio_input.rs:262-327`); record offset applies in whole stereo frames
  (`recording.rs:863-873`, with test).
- **Load safety:** corrupt/missing project open leaves the current project untouched
  (`project_files.rs:216-224`); decode caps at 512 MiB/clip (`audio_file.rs:150-155`);
  recovery write joins before delete on clear (`project_files.rs:441-447`); space/unicode
  valid-UTF-8 paths survive end-to-end (no shell anywhere on file paths).

## Not checked

- **No full test suite / fmt / clippy run.** Only the 5 targeted tests listed at the top
  were executed (all passed). I did not run `cargo test --workspace`, so no claim about
  the other ~200 tests.
- **No real audio/MIDI hardware pass:** device unplug (F8), clock-drift magnitude (P1-2),
  input-latency alignment (manual `offset_ms`, `audio_settings.rs:153-176`), and CPAL
  error-callback behaviour are code-traced, marked Likely/Unknown — they need a device loop.
- **No fault injection actually executed:** disk-full mid-write, kill-mid-record,
  kill-mid-commit, and power-loss-after-rename sequences are traced from code, not
  reproduced. The recommendations below specify how to prove them.
- **Feature-gated backends not compiled:** `asio`, `jack`, `pipewire`, `realtime`
  (`crates/daw-engine/Cargo.toml`, `crates/daw-ui/Cargo.toml`) — CI parity unknown here.
- **Skimmed files** (19 listed above) were not line-audited for checklist 4; only their
  file/recording/export hooks were inventoried. `timeline.rs`/`piano_roll.rs`/`theme.rs`
  bodies were sampled, not fully read.
- Windows/macOS path, permission (P3-1), and dialog behaviour unverified on this Linux tree.

## Tests / fault-injection recommendations

1. **Guard matrix test (P0-1/P1-1):** construct `DawApp` with a live session on a clean
   project; assert New/Open/Demo/Close/quit and Undo/Redo all prompt or refuse, Cancel
   preserves the session, and guard-Save persists the finished clip. Mirror the existing
   `dirty_project_is_preserved_until_the_pending_action_is_saved` test
   (`project_files.rs:1234-1263`).
2. **Disk-full take test (P0-2):** point recordings at a size-limited tmpfs (or a
   `FailWriter` injected behind `write_stereo_wav`); stop a take; assert destination
   absence/byte-identity, no partial WAV, parked take retryable to identical samples.
3. **Kill-mid-write test (P0-2/P1-3):** spawn `--render-wav` against a stub plugin that
   blocks/livelocks; assert watchdog kill, destination intact, no orphan staging after
   cleanup (and decide/document orphan policy).
4. **Ring-overflow test (P1-2):** fill the input ring past 4 s without draining; finish a
   take; assert silence-padded timeline (post-fix) instead of spliced audio.
5. **Drift/unplug device tests (P1-2, `#[ignore]`d like `live_input_captures_frames`
   at `audio_input.rs:466-482`):** two-device loopback measuring end-of-take drift
   over 5 min; unplug mid-take and assert loud failure or padded honesty.
6. **Relink/identity tests (P2-3/P2-7):** truncated-file fixture must warn; relink with a
   different-duration file must warn and update `duration_secs`; late-appearing media
   must clear Missing without restart.
7. **Path fixtures (P1-4/P2-5/P3-3):** CWD-decoy resolution, 300-char track name take,
   non-UTF-8 filename round-trip, symlinked project folder save/reopen.
8. **Recovery identification (P2-4):** two crash snapshots → dialog shows both origins;
   recovering the wrong one is at least an informed choice.

## Severity counts

- **P0:** 2 · **P1:** 4 · **P2:** 10 · **P3:** 3 (18 findings total; P3-3 bundles 5 minor items)
