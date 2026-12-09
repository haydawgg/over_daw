# OverDAW Deep Analysis — 2026-12-08 — Independent 10-Agent Audit

- **Mode / scope:** `full` (checklists 1–9), all five crates, workspace manifests, CI, scripts, packaging. Ten delegates were spawned with disjoint lanes covering every tracked source file; the parent re-read every P0/P1 path and ran the build gate.
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` — “Review fixes: contain status pill width, viewport-based dialog scroll heights”, branch `polish/m3-ui-followups`. No tracked modifications; untracked at start: `.opencode/`, three older `DEEP_ANALYSIS-2026-12-08*.md`, plus this audit's artifacts.
- **Commands run (parent):**
  - `cargo fmt --all -- --check` → exit 0.
  - `cargo clippy --workspace --all-targets --locked -- -D warnings` → exit 0.
  - `cargo test --workspace --locked` → exit 0: **215 passed, 1 ignored** (daw-core 56; daw-engine 80 + 1 ignored device test `audio_input.rs:465`; daw-plugins 12; daw-ui 67; overdaw-clap 0).
  - `cargo check -p daw-engine --all-features --locked` → exit 0; `cargo clippy -p daw-engine --all-features --all-targets --locked -- -D warnings` → exit 0.
  - `metrics.ps1` → failed on Linux (`Path` null at the per-crate size step); a read-only bash equivalent was used and is appended.
- **Metrics:** appended; counts are leads, not findings.

## Coverage and method

Ten delegates were spawned with disjoint lanes; each read every file in its lane from the first line to the last, and cross-read call-path files where reachability required it. The lanes together cover all 60 tracked `.rs` files, the six manifests, CI, scripts and packaging assets; high-risk files (`graph.rs`, `clap_host.rs`, `model.rs`, `main.rs`, `recording.rs`, `project_files.rs`, `timeline.rs`, `piano_roll.rs`) were read by two or more agents. This is not ten independent full-tree reads (47k lines do not fit one context); it is one full read per file plus overlapping verification of every risky path. The parent re-read every P0/P1 cited below.

| Agent | Lane | Primary files read in full | Reported headings (P0/P1/P2/P3) |
|---|---|---|---|
| A1 | core model / persistence / undo | `model.rs` 3166, `history.rs`, `file_io.rs`, `lib.rs`, core manifest | 0/1/5/3 |
| A2 | core timing / tempo / SMF / commands | `time.rs`, `tempo.rs`, `intervals.rs`, `midi.rs`, `command.rs`, `shared.rs`, manifest | 0/0/3/7 |
| A3 | engine RT callback / graph / sequencer | `host.rs`, `graph.rs` 3287, `sequencer.rs` 1278, `lib.rs`, manifest | 0/2/7/7 |
| A4 | engine CLAP host / tempo render | `clap_host.rs` 3028, `tempo_clip.rs`, manifest | 0/0/5/11 |
| A5 | engine DSP / recording / audio files / export | `synth.rs`, `fx.rs`, `audio_input.rs`, `audio_file.rs`, `audio_edit.rs`, `export.rs`, `metronome.rs`, `midi_in.rs`, manifest | 0/1/5/7 |
| A6 | built-in plugins / standalone CLAP | all nine `daw-plugins` sources + manifest, `overdaw-clap` | 0/0/3/7 |
| A7 | UI arrangement / timeline / clip ops | `timeline.rs` 5650, `clip_edit.rs`, `clip_process.rs`, `capture.rs`, `media.rs`, `tempo_lane.rs`, `track_render.rs` | 1/1/6/8 |
| A8 | UI piano roll / clipboard / inspector / mixer | `piano_roll.rs` 3441, `clipboard.rs`, `track_inspector.rs`, `mixer.rs` 1682 | 0/0/6/8 |
| A9 | UI app lifecycle / recording / project files | `main.rs` 3024, `project_files.rs`, `recording.rs`, `transport.rs` + 7 small modules | 0/1/5/4 |
| A10 | presentation / build / CI + prior-audit verification | `theme.rs` 2835, `clap_ui.rs`, `clap_sync.rs`, `plugin_worker.rs`, manifests, CI, scripts, assets | 0/0/10/4 |

The concurrent `audit/2026-12-08/` ten-lens artifact set and its `DEEP_ANALYSIS-2026-12-08-10agents.md` synthesis appeared in the working tree during this audit; they were used only as a cross-check, and their findings were re-read against source where cited, not accepted as primary evidence. Neither file was overwritten. Per-agent reports for this audit are preserved under `audit/10x-2026-12-08/`.

## Executive summary

The first-party audio callback is allocation/lock-free, the core tick/tempo/PDC math is tested and numerically sound, and project/export writes are atomic. The risk is concentrated in **the live take**, **CLAP lifecycle/trust**, and **untrusted-input/persistence boundaries**.

Top 3 risks: (1) an in-progress recording is invisible to every project guard, the close path and undo/redo, and the take is RAM-only and written non-atomically — ordinary clicks or a disk-full Stop can destroy a performance; (2) project/audio/MIDI load paths silently truncate or partially decode content, with no schema version or drop report; (3) live third-party CLAP runs in-process, its GUI/parameter calls have no unwinding barrier, and teardown stops/deactivates nodes on the UI thread.

**Single most important next fix:** make `recording.session.is_some()` part of every project-replacement/close/undo guard and stage the take through `AtomicFile` with retry. One predicate family plus one write path removes the only silent full-performance loss reachable by ordinary clicks.

Confidence key: **Verified** = the parent re-read the full cited path; **Likely** = deterministic static path but audible/device outcome unmeasured; **Unknown** = needs a listen, a device, or a manual DAW run.

---

## P0 findings

### P0-1 — A live take is invisible to every project guard, the window-close path and undo/redo; guard-Save discards it

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards only `is_dirty || gesture_in_progress`), `:325-340` (window-close guard: same plus export), `:253` (`replace_project` sets `recording.session = None`), `:275-323` (`finish_save` never finishes the take); `crates/daw-ui/src/main.rs:881-936` (undo/redo/history-jump have no session check); `crates/daw-ui/src/recording.rs:32-48` (the take exists only in `RecordSession`), `:288-300` (record-time auto-arm does not mark dirty).
- **Confidence:** Verified — full static trace; every File ▸ New/Open/Demo/Close, palette Open, dropped `.json` and window-X path funnels through these guards (`project_files.rs:449-461`, `main.rs:1425-1453`, `command_palette.rs:228`).
- **Reachable path:** Press Record on a clean project (the default track is already armed, so nothing marks the project dirty) → File ▸ New/Open/Demo, palette Open, drop a `.json`, click the window X, or Ctrl+Z while the take runs. No prompt appears. On a dirty project the guard does prompt, but **Save** writes the pre-take project and then applies the action, dropping the session anyway.
- **Impact:** Unrecoverable loss of the entire performance — minutes of audio, every captured MIDI note — through the exact dialogs meant to protect unsaved work. Audio may leave an orphan WAV only if the take happens to finish after the swap; MIDI is simply gone.
- **Severity note:** A5, A9 and A10 rate this P1; retained as P0 under the skill's data-loss definition.
- **Fix direction:** Add `recording.session.is_some()` to both guard predicates. Guard-Save must finish-and-snapshot the take first through the existing `main.rs:1282-1294` pattern; Discard must call `finish_recording(ui_time, false)` explicitly. Refuse undo/redo/jump while a session is live (status message) or finish it first. Prove with tests: clean project + fake session → New/Close prompts and Cancel leaves the session intact; guard-Save produces a saved clip containing the take.

### P0-2 — Clip processing panics if its track is frozen while the worker runs

- **Where:** `crates/daw-ui/src/clip_process.rs:199-214` — the staleness check `project.audio_clip(...)` passes for a frozen track (freeze retains the original `audio_clips`, `model.rs:516/582-588`), then `audio_clip_mut(...).expect("checked clip")` returns `None` because `audio_clip_mut` filters frozen tracks (`model.rs:1665-1672`). Freeze is not blocked by a running clip-process job (`clip_process` appears only in `clip_process.rs`, `main.rs`, `timeline.rs`; not `track_render.rs`).
- **Confidence:** Verified — static trace; `track_render.rs:202-218` sets `track.frozen = Some(...)` without clearing `audio_clips`.
- **Reachable path:** Reverse/Normalize/Pitch a long clip (worker runs seconds) → freeze its track before `poll_clip_process` runs → UI thread panic.
- **Impact:** Application crash; unsaved edits since the last save/recovery are at risk.
- **Fix direction:** Treat `audio_clip_mut` returning `None` as stale (drop the temp, count it) or block Freeze while `clip_process.is_some()`. Test by freezing between request and poll.

---

## P1 findings

### P1-1 — Takes live only in RAM and are written non-atomically; a failed write loses the performance with no retry

- **Where:** `crates/daw-ui/src/recording.rs:392` (`session.take()` consumes the take before any write), `:617-721` (`finish_audio_take`), `:660-672` (racy `!path.exists()` scan feeding a truncating create), `:673-680` (write error → status + `return false`, `samples` dropped), `:690-698`/`:452-476` (finish-insert failure returns `false` with no status); `crates/daw-engine/src/audio_input.rs:388-407` (`WavWriter::create(path)` directly on the destination, no `BufWriter`, finalize only on success); `crates/daw-core/src/file_io.rs:29-37` (the correct `AtomicFile` pattern is available and used by project/export writes).
- **Confidence:** Verified — code trace; failure modes are disk-full/quota/permission loss, crash/kill during recording or during the Stop write. No fault injection was run.
- **Reachable path:** Record → Stop with a full disk or a recordings directory made read-only mid-take; or kill/crash/power loss at any point before Stop. A partial WAV with an unpatched header remains at a plausible take name. Crash *during* recording loses the RAM buffer entirely; recovery snapshots serialize only `Project` and only when dirty (`project_files.rs:379-397`), so they can never contain a take.
- **Impact:** 100% loss of the take. A long stereo take also costs ~1.38 GB/hour in the `Vec`, plus a second de-interleaved copy at commit (`audio_input.rs:350-356`).
- **Severity note:** A5 and A9 rate this P2 in isolation; retained as P1 because the consequence is total loss of a performance.
- **Fix direction:** Stage through `AtomicFile` with `overwrite=false` under a `BufWriter`; on failure park the PCM + destination in `RecordingState` with Retry/Save-As instead of dropping it. Stream long takes to a staging WAV once parked-retry exists. Prove with fault injection: pre-existing destination byte-identical, no partial file at the take name, retry after freeing space succeeds with identical samples.

### P1-2 — Loading a project silently truncates it and records the truncated result as clean; no schema version

- **Where:** `crates/daw-core/src/model.rs:970-1196` — `sanitized()` truncates tracks to `MAX_TRACKS` (`:971`), effects to 4 (`:1115-1119`), param lanes to 8 (`:1138`), drops invalid CLAP configs (`:1108-1118`), clears return clips/audio/frozen/instrument/sends (`:1140-1165`), and returns no report. `Project` has no schema-version field (`model.rs:829-850`); fields added across this tree's known history do have `#[serde(default)]` (A1), but a future rename/type change will be a hard load failure and unknown fields are silently dropped on save. `replace_project` records the loaded result as clean (`project_files.rs:249-251`).
- **Confidence:** Verified (A10/prior; parent re-read the truncation and clean-state path).
- **Reachable path:** Open a project saved by a higher-ceiling build, a foreign/hand-edited JSON, or any project over the current limits. Content disappears with no warning; the next save makes it permanent. Unknown enum variants fail the whole load; unknown fields are silently dropped.
- **Impact:** Silent, permanent arrangement loss on a routine Open. If over-limit/foreign projects are in the supported migration path, treat this as P0.
- **Severity note:** A1 rates the truncation path P3 and A10 rates it P1; retained as P1 while forward-version projects are supported.
- **Fix direction:** `sanitized()` returns a drop report; surface counts in the Open status and mark the loaded project dirty; add a `version` field (default 1, warn when newer) and complete serde defaults. Test: 17-track JSON loads with warning + dirty flag.

### P1-3 — Hardware All-Notes-Off and sustain never reach CLAP instruments correctly; built-ins ignore CC64

- **Where:** `crates/daw-engine/src/graph.rs:1199-1212` (hardware `AllNotesOff` only clears the built-in synth damper and held *live* notes — no CLAP choke/CC64), contrast UI panic `graph.rs:1231-1234` → `queue_all_notes_off` (`clap_host.rs:1398-1418`, choke + CC64-up, MIDI dialect only). CC64-down is forwarded to the **armed** track only (`graph.rs:1178-1189`) while note-offs route to the originating track (`graph.rs:1167-1176`). The built-in framework handles only CC120/123 (`framework.rs:553-566`), while the built-in synth sustains via its own damper.
- **Confidence:** Verified code; audible outcome Likely.
- **Reachable path:** Pedal-latched note in a third-party instrument → hardware CC120/CC123/System Reset (`midi_in.rs:58/82`) → latched voices ring until pedal-up. Arm-switch between note-on and pedal-down misroutes sustain. On FM Keys/Drums, sustain simply does nothing.
- **Impact:** The emergency stop fails for exactly the stuck-note cases users panic about; mounting FM Keys breaks a working sustain workflow.
- **Fix direction:** On hardware All-Notes-Off, send per-instrument latched note-offs + CC64=0 *without* choke (sequencer notes must survive); broadcast CC64-down to tracks holding live notes; add a framework damper latch. Test: CC64 + key-up + hardware CC123 → silence, sequenced drone unaffected.

### P1-4 — Live third-party CLAP is trusted on both threads: in-process load/process, no unwinding barrier, teardown on the UI thread, silent process failure

- **Where:** `crates/daw-engine/src/clap_host.rs:752` (`unsafe { PluginEntry::load(&path) }`), `:1525-1545` (`ensure_processing_started()`/`process()` from the callback via `graph.rs:991` ← `host.rs:279`); no `catch_unwind` anywhere in the workspace; `start_failed` latches at `:1529` and is never reset or surfaced; `log_issue_count` (`:493`) has no callers. GUI/param calls run directly on the UI thread (`clap_ui.rs:451-461/517-525`, `clap_host.rs:950-967/1034-1050/1093-1096`). On device switch/quit, `main.rs:623-632` drops `audio_host` and the callback-owned nodes; clack-host's `PluginInstanceInner::drop` calls `deactivate_with` → `stop_processing` on whichever thread drops the instance (UI), violating CLAP's audio-thread requirement (`clap_host.rs:1582-1596`).
- **Confidence:** Verified mechanism; crash/hang likelihood depends on the plug-in.
- **Reachable path:** Mount any external `.clap` → start/process/stop execute on the CPAL thread; a native C/C++ segfault/hang kills or wedges the DAW. A Rust panic in a `clack-plugin`-built plug-in is caught by clack-plugin and returned as `CLAP_PROCESS_ERROR`, then `.ok()`ed away, leaving a permanent dry passthrough or silent instrument (and a wrong export). Clicking Parameters/Window calls third-party GUI/param code with no unwind barrier. Switching device or quitting stops/deactivates live nodes on the UI thread.
- **Impact:** One buggy plug-in can lose unsaved edits, freeze playback, crash the UI thread, or render a silently wrong export; built-ins tolerate the teardown path, so manual testing can look clean.
- **Severity note:** A4 rates the silent-failure path P2 and teardown P3; A3 and A10 rate the lifecycle P1. Retained as P1.
- **Fix direction:** Interim: `catch_unwind` around process/start/stop and GUI/param entry points → node silent + rack badge; surface `start_failed`/`log_issue_count`; make export fail with a clear error if a mounted node faulted; before dropping the stream, retire every node through the audio thread (`SetNode{None}` + drain `clap_garbage_rx`) and only then deactivate on the UI thread. Long-term out-of-process hosting is a separate project (scan/export already isolate).

### P1-5 — Clip-processing jobs survive project replacement and can edit the newly opened project
- **Where:** `crates/daw-ui/src/clip_process.rs:119-170` (job captures `origin`, starts a thread), `:173-235` (poll has only clip-equality staleness); `project_files.rs:232-265` resets `media_loader`/`track_render` but not `clip_process`. `main.rs:212/1309`.
- **Confidence:** Verified missing cancellation; wrong-project apply is deterministic when the reopened project has the same clip id/fields.
- **Reachable path:** Start Reverse/Normalize/Pitch on an audio clip → File ▸ Open the same project (or a copy saved before the edit). `replace_project` swaps the project but leaves `clip_process = Some`; when the worker finishes, `poll_clip_process` sees the matching clip in the *new* project and assigns the old project's new WAV path, resets offset/duration, records an undo snapshot in the new project and marks it dirty. The WAV was reserved under the old project's recordings folder.
- **Impact:** An abandoned edit silently lands on a freshly opened project; new audio edits are blocked with “An audio edit is already running” until it finishes. Undoable but completely unexpected.
- **Severity note:** A7 rates this P1.
- **Fix direction:** Add a project-generation/session guard like `MediaLoader`'s (`media.rs:31/69-74`), or set `clip_process = None` in `replace_project`; carry the generation into the job and compare on completion. Test: start a job, replace the project, send a matching output, assert the new project is untouched.

### P1-6 — CLAP channel layout mishandled: mono/two-mono-port plug-ins collapse stereo or lose a channel; sidechain is silent
- **Where:** `crates/daw-engine/src/clap_host.rs:1489-1498` fills only the first input port; `:1552-1564` reads only the first output port and duplicates a single channel to both outputs; `:1608-1637` accepts any 1–8-channel layout without a main-port map. Built-ins use one stereo port, so the default app hides it.
- **Confidence:** Verified construction; how many installed third-party plug-ins use mono/multi-mono layouts is Unknown.
- **Reachable path:** Mount a valid CLAP effect whose main audio is a mono port, or stereo exposed as two 1-channel ports. A mono effect gets L on its only input and its output is copied to L/R — the right input is lost; two mono ports never fill port 1 and port 0 is duplicated; a sidechain input port is permanently zero.
- **Impact:** Wrong audio with no warning — stereo material becomes mono/left-only, mono effects collapse the image, sidechain never ducks. The output is finite and plausible, so meters don't reveal it.
- **Severity note:** A3 rates this P1.
- **Fix direction:** Build an explicit channel map at activation: flatten main input ports to L/R (one 2-channel port, or two 1-channel ports), flatten main output ports to L/R, fill/read all mapped channels; route auxiliary ports explicitly or reject unsupported layouts with a clear mount-time error. Add test plug-ins with 1ch, 2×1ch, 1×2ch and 4ch mains.

---

## P2 findings (grouped by subsystem)

### P2-1 — CLAP tail is collected but never used; export cuts reverb/delay tails
`clap_host.rs:457/505` stores `PluginTail`, `:635-647` sets an unread `tail_changed`; export uses only `tail_secs`, clamped 0–10 s (`export.rs:286-291`). Built-in Reverb/Delay register no `PluginTail` at all (`framework.rs:233-241`). Numeric: a 100 %-wet reverb at Size 0.9 has RT60 ≈ 5.15 s; the default 1.5 s export tail cuts it at ≈ −17.5 dB (Size 1.0 ≈ −7.2 dB). Freeze includes the default 1.5 s tail in its clip length (`track_render.rs:115-122/193-218`). Fix: consume `PluginTail` as `max(config.tail_secs, reported)`, implement it in Reverb/Delay, and exclude export tail from freeze length. *Confidence: Verified; audibility Likely.*

### P2-2 — CLAP event/held-note caps drop notes and automation silently; dropped params stick
`CLAP_EVENT_CAPACITY = 256` (`clap_host.rs:42`), `held_seq_notes: [..; 64]` (`:1139`); `push_param_event` failure is discarded (`:1284-1291`) while `graph.rs:438-448` marks the automation value “sent” before queuing, so a dropped value sticks until it changes again. Fix: mark sent only after a successful queue; add drop counters/telemetry; coalesce/replace param events or reserve note-off slots. *Confidence: mechanism Verified; audibility Likely.*

### P2-3 — CLAP parameter moves serialise the whole plug-in state every frame; instantiation/state restore runs on the UI thread
`clap_host.rs:1271-1276` sets `param_pending`, `:1420-1425` sets `params_applied`, `clap_sync.rs:50-56/116-152` snapshots the full `save_state()` on the next UI frame and once per frame during a knob drag. A 2 MB state at 60 fps is ~120 MB/s of serialisation + allocation. Separately, `load_from_path`/`state.load` run synchronously on the UI thread with no timeout (`clap_sync.rs:254-262/230-235`), so a slow/licence-dialog plug-in freezes the app. Fix: throttle state snapshots (250 ms + drag end/save/undo) and instantiate on a dedicated CLAP main thread with a watchdog. *Confidence: Verified code; impact Likely.*

### P2-4 — BPM drag re-renders follow-tempo clips per frame; failed tempo renders cache forever; PDC changes/seek blank delay lines
`main.rs:1879-1883` calls `retime_audio_for_tempo` + `sync_audio_clips_to_engine` every frame of a BPM drag; `media.rs:111-131` requests a full-clip spectral stretch after every reply, so a 4-minute stereo clip (~11.5 M frames) can queue 14 s renders back-to-back and play a stale/mistimed buffer for seconds after the drag. A failed render is cached as `Err` forever (`audio_file.rs:294-304/316-323/469-489`), so the clip silently disappears from playback. Any latency change/seek resets `CompensationDelay` to silence for up to the new delay (`fx.rs:26-48`, `graph.rs:328-335`); with a 4096-sample (85 ms) plug-in that is an audible gap on every seek. Fix: debounce tempo renders to drag end, make failed renders retryable, crossfade/short-prime compensation on change/seek. *Confidence: Verified code; magnitudes Likely.*

### P2-5 — Built-in Delay ping-pong omits the left channel from the right delay line
`delay.rs:108-109`: `input_r = dry_r * (1 - cross*0.5)` lacks `+ dry_l * cross*0.5`. For a centred mono source at the default cross=0.5 the right line writes 0.75 vs left 1.0 (−2.5 dB); at cross=1.0 it is 0.5 vs 1.0 (−6 dB), and a hard-left source writes 0 into the right line. Fix: add the cross term; test centred and hard-left impulses at cross 0/0.5/1. *Confidence: Verified arithmetic.*

### P2-6 — GM drum map silently drops keys 54, 58, 60–87
`drums.rs:64-83` maps only 12 pieces and returns `None` for the rest; `note_on` ignores unmapped keys (`:333-337`). Tambourine, vibraslap, bongos, congas, timbales, agogo, cabasa, woodblocks, cuica, maracas, shaker, jingle bell, bell tree, castanets and triangles are silent, while the test claims full GM coverage (it iterates 20 keys). Fix: map the missing keys or document/expose the supported set; test 35..=87. *Confidence: Verified.*

### P2-7 — SMF import/export is note-only and re-bars non-4/4 content; tempo adoption is state-dependent
`midi.rs:108-136` drops CC (including sustain), pitch-bend, program, aftertouch and channel identity; export emits only notes/name and the project meter (`:193-209`). Import ignores `TimeSignature`, so a 3/4 bar (2,880 ticks) is rounded to a 4/4 3,840-tick clip, adding 960 ticks of silence per bar. Tempo adoption (`model.rs:1550-1563`) only checks `track.clips` notes, not audio clips: importing a 140 BPM file into an audio-only 90 BPM project retimes the audio and jumps the grid, while adding one MIDI note blocks the same adoption. Fix: persist CC/bend/program/channel, parse and adopt meter under the same rule, define one tempo-adoption policy, and round-trip test 3/4/6/8 plus CC/bend. *Confidence: Verified.*

### P2-8 — Export has no watchdog/progress and stale overwrite consent
`plugin_worker.rs:130-151` passes `timeout: None`; `:153-172` `render_track` passes `cancel: None`; `project_files.rs:331-339` cancels window close while exporting, and `:925-941` shows only an indeterminate spinner. A hung plug-in makes export never finish and the app refuse to close. The export destination/overwrite consent is captured at pick time and can go stale after the path is adjusted (`project_files.rs:349-354`). Fix: scan-style deadline + heartbeat/progress and an explicit “cancel export and close” path. *Confidence: Verified code; hang Likely.*

### P2-9 — Recovery, scan blacklist, installer and CI safety gaps
Recovery dialog shows no project name/origin/time and only offers the newest snapshot (`project_files.rs:100-104/152-168/545-575`); Discard deletes it permanently. A single transient scan failure blacklists a plug-in by `(path, mtime)` with no UI/clear/rescan path (`plugin_worker.rs:196-213`). Scan seeds built-ins then appends disk entries with no ID dedup (`:188-220`), so installing the repo's own `OverDAW.clap` duplicates every built-in. `install-free-clap-plugins.ps1:77-78` deletes the destination before copying and `:90-92` runs downloaded installers without an exit-code check or checksum. CI builds only default features on Ubuntu/Windows; ASIO/JACK/pipewire/realtime, macOS and the release `.clap` bundle are never compiled (`ci.yml:16-32`). Fix: identify/prune recovery snapshots, add rescan-all/clear-failures, dedup by ID, stage copies and verify checksums/exit codes, add feature/macOS/bundle CI jobs. *Confidence: Verified config/code; DPI/CI runtime Unknown.*

### P2-10 — UI focus/DPI: stale Mixer focus, CLAP arrow double-dispatch, Shortcuts window overflow, positional automation lanes
`replace_project` sets `bottom_tab` but not `editor_focus` (`project_files.rs:232-264`), and the in-frame fix (`main.rs:2006-2012`) misses picker/drop/guard replacements, so editor shortcuts stay dead until a pane is clicked. The timeline raw-scans arrows (`timeline.rs:2879-2888`) while a keyboard-focused, late-drawn CLAP parameter window consumes them (`main.rs:2496`), so with Arrangement focus a clip selection moves while the plug-in slider nudges; with Piano Roll focus the slider is starved. The Shortcuts window is centered/non-resizable with a 3-column grid and no horizontal scroll (`main.rs:1192-1228`), likely wider than a 960×600 viewport at 125–150%. `AutoParam::Plugin(index)` is positional (`timeline.rs:49-53`), so removing/reordering an insert makes a visible lane point at a different parameter (`clap_ui.rs:404-447`, `model.rs:646-654`). Fix: reset focus on replace, replace raw scans with consume/focus-ownership checks, make Shortcuts responsive, store `(slot,param_id)` not an index. *Confidence: Verified static; DPI Likely.*

### P2-11 — Unbounded callback drains and per-event sub-chunking; per-frame whole-project work
`graph.rs:1149/1218/1416` drains command/MIDI/CLAP rings with `while pop()` (512 slots) and `sequencer.rs:438-491` splits rendering at every note event, re-running fixed graph/CLAP costs per tiny chunk; a project/device switch or dense MIDI can overrun small buffers. On the UI thread, the inspector rack drains/rebuilds every frame (`clap_ui.rs:92/138/395`; `Arc::make_mut` deep-clones shared tracks), undo/redo labels are rebuilt twice per frame (`main.rs:1611-1640`), the track inspector clones the entire discovered CLAP plug-in list every frame (A8 P3-6), every frame of a MIDI note/velocity drag rebuilds the entire project sequence and swaps a new `PreparedSequence` (`piano_roll.rs:1811/1828/1890`, `main.rs:717-720`), and large note selections are quadratic per frame in paint, status summary and edit application (`Vec::contains` patterns). History keeps 100 snapshots with no byte budget; decoded/tempo caches have no total budget. Fix: budget drains/lifecycle ops per block, coalesce event gaps, cache project-derived labels/racks, batch note edits, add byte budgets. *Confidence: mechanisms Verified; magnitudes unmeasured.*

### P2-12 — DSP hygiene and `sanitize_sample` divergence
Built-in Chorus never sanitises/clamps and recirculates feedback (`chorus.rs:95-99`); Compressor's `gain_to_db` uses `gain.max(1e-9)`, so a NaN sample does not poison its detector (`compressor.rs:83-95`); Reverb can blow up on huge finite input; Drums Level/Drive, Chorus Width, Reverb Pre-delay are unsmoothed (zipper/click); no FTZ/DAZ anywhere, so Delay/FmKeys/Chorus tails run denormal arithmetic. In-app ingress is narrow (decoded audio clamps ±16 `audio_file.rs:226-232`, capture ±1, CLAP non-finite zeroed), so this is **P2 for the standalone `.clap`** and P3 in-app. Separately, CLAP output only zeros non-finite samples but passes huge finite values (`clap_host.rs:1665-1666`), while decoded audio clamps ±16; the master soft clip is after downstream effects, so a huge finite plug-in output can poison later delays/reverbs. Fix: sanitise/clamp at every plug-in boundary, unify the clamp, smooth the three controls, flush denormals. *Confidence: Verified code; audibility Likely.*

### P2-13 — Automation, save-mid-gesture, missing media and project-path seams
A manual CLAP param edit on a Read lane is re-applied within one chunk and the lane is never switched Off (`graph.rs:1455-1466`, `clap_ui.rs:727-746`); there is no Touch/Write. `finish_save` clears `gesture_in_progress` without `history.end_gesture` (`project_files.rs:308`), so the next drag merges two gestures; undo/redo during a drag also drops `gesture_start` (`history.rs:101-114`), making a committed value unreachable. Clipboard decode is raw serde (`clipboard.rs:52-55`); `paste_clips` does unchecked `top + entry.track_offset` (`:209`, debug panic/release wrap), pushes clips that bypass every model clamp (`:218-233`), and `paste_notes` can overflow `end.div_ceil(bar) * bar` (`:356`); a zero-duration pasted note underflows `trim_left` (`model.rs:317`). Missing-media/decode failures are cached and not revalidated; a settings tweak can reset the actionable MissingMedia state. `finish_save` relativises CLAP bundle paths under the project folder (`project_files.rs:278-298`), but the loader requires bundles inside CLAP search paths (`clap_host.rs:742-751`), so reopened projects silently fail to mount. The input-device list is latched forever after a backend switch (`audio_settings.rs:112-116`; `main.rs:658` refreshes outputs only). Fix: switch the lane Off on manual edit or add Touch/Write; end the gesture on save and fold it into undo/redo; validate/sanitize clipboard data with checked arithmetic; revalidate/relocate missing media; keep bundles absolute or extend the trust gate; reset the input list on backend change. *Confidence: Verified code.*

### P2-14 — Audio clip playback and input monitoring decimate without an anti-alias filter
`graph.rs:1624-1657` advances the source by `ratio = buffer.sample_rate / eng_sr` and reads with Hermite interpolation but no prefilter; `audio_input.rs:305-326` (MonitorFeed) does linear interpolation with no low-pass. A 96 kHz source tone at 30 kHz played at 48 kHz folds to |30−48| = **18 kHz at full level**; a 48 kHz clip in a 44.1 kHz export folds 23 kHz to ~21.1 kHz. 96 kHz recordings and monitoring are a common configuration, so this is audible grit/whistle, not a theoretical edge. Fix: low-pass before decimation (polyphase/half-band SRC, or at least a 2-pole Butterworth at 0.45 × output Nyquist), or store a rate-converted copy at the engine rate on import. Test a 30 kHz tone in 96 kHz media at 48 kHz engine. *Confidence: Verified mechanism; audibility certain from sampling theory, ear check pending.*

### P2-15 — Recording alignment is anchored to a wall-clock heuristic; the default take sits late by block + PDC
`recording.rs:920-934` subtracts `block_frames` and `output_latency_frames` from the heard tick, but the take is anchored at `start_tick = transport.playhead_tick` (`:364/374`) and the count-in transition happens one or more UI frames after the engine starts. With a 512-frame block (10.7 ms) and a 1024-frame PDC plug-in (21.3 ms), L ≈ 32 ms; a 60 fps transition adds 0–16.7 ms of jitter that the constant `offset_ms` cannot remove. An uncalibrated default take is ~30–50 ms late against the click/grid. Fix: anchor input frames with an absolute captured-frame counter and the telemetry playback-start sample, subtract the known engine latency automatically, leave `offset_ms` for ADC/DAC round-trip; add a loopback test. *Confidence: Likely (static derivation; needs loopback).*

### P2-16 — The “at least one instrument track” invariant is not enforced
`delete_track` only checks `tracks.len() <= 1` (`model.rs:1530-1545`) and `sanitized` only repairs an empty list (`:970-997`), so deleting the last instrument while a return exists (2 tracks, delete enabled) leaves a project containing only a return bus; it can be saved and reopened, and no track accepts clips. Fix: refuse deleting the last non-return track, insert a default instrument when all tracks are returns, and change the UI delete-enabled condition to “at least one instrument remains.” *Confidence: Verified.*

### P2-17 — Freeze is not tempo-safe: any tempo/BPM edit retimes the frozen render and desynchronises it from the MIDI arrangement
`track_render.rs:202-218` stores the render as `AudioClip { follow_tempo: false, duration_secs: Some(duration), .. }`; `retime_audio_for_tempo` includes `track.frozen` (`model.rs:879-894`) and `AudioClip::retime` preserves the seconds, so freezing 4 bars at 120 BPM (8.000 s, 15,360 ticks) and dragging BPM to 60 shrinks the frozen clip to 7,680 ticks (2 bars) while the MIDI stays 4 bars; the frozen track falls silent from bar 3. At 240 BPM it stretches to 8 bars. Fix: set `follow_tempo: true` on the frozen clip or mark the frozen track stale on tempo changes and require re-render/unfreeze. Test frozen vs unfrozen playback at two BPMs. *Confidence: Verified arithmetic; audible drift Likely.*

### P2-18 — A non-finite CLAP parameter range can make every save unloadable
`clap_ui.rs:611-617` builds `ParamLane.min/max` from `p.min_value/p.max_value`; `clap_host.rs:1034-1071` copies plugin-reported ranges with no finite check. `serde_json` serialises NaN/±Infinity as `null`, and the loader rejects `null` for `f64` before `sanitized()` can drop the lane. A buggy/malicious plugin reporting `NaN` for an automated parameter therefore makes the next project save and recovery snapshot unreadable. Fix: validate `min/max` (`is_finite`, `max >= min`, sane magnitude) when creating the lane and before serialisation; test a save→load round-trip with NaN/Inf lanes. *Confidence: Likely (serialization behaviour verified; needs a plugin reporting a non-finite range).*

### P2-19 — Architecture/test boundary debt
`daw-engine` exposes every module and the UI reaches internals directly (`lib.rs:5-17`); `clack-extensions` is version-pinned locally instead of via the workspace (`daw-plugins/Cargo.toml:10`); `metrics.ps1` is Windows-path-only and fails on Linux. Zero tests in `host.rs`, `plugin_worker.rs`, `clap_sync.rs`, `keyboard_input.rs`, `audio_settings.rs`, `media.rs`, `tempo_lane.rs`, `track_inspector.rs`, `status_bar.rs`, `capture.rs`, `command_palette.rs`, `midi_input.rs`, `overdaw-clap`. Fix: add a facade, pin the workspace dep, port metrics to portable paths, and add the named tests. *Confidence: Verified.*

---

### P2-20 — The PDC cap warning is backwards: an over-long chain plays late, not early, and export stays misaligned
`MAX_PLUGIN_LATENCY = 65_536` (`clap_host.rs:45`), `MAX_CHAIN_LATENCY = 131_072` (`graph.rs:49`); `latencies()` clamps the max, but an instrument + 4 effects can legally total 327,680 samples. The over-long track's output arrives at its true 180,000-sample latency while every other track is padded to 131,072 — so it plays **48,928 samples late** (1.019 s at 48 kHz), not early. `main.rs:1267-1278` warns “that track plays early”; export uses the clamped 131,072 and silently misaligns. Fix: size the cap for the worst legal chain, or refuse/report an uncompensable chain and refuse export; correct the message direction. *Confidence: Verified math; occurrence Unknown.*

### P2-21 — A lost/erroring output stream is not detected; the DAW looks “playing” but is silent
`host.rs:282-284` only increments `error_count`; the UI shows it inside collapsed Engine Diagnostics (`audio_settings.rs:242-246`). `transport.rs:116-129` keeps overwriting `playing` from the last telemetry snapshot, so after a device unplug/driver stop the transport/meters freeze in the playing state and `SetPlayingAcknowledged` goes into a ring nobody drains. Fix: detect non-advancing `published_at_ns`/`sample_position` or a rising error count, stop the transport locally, show a persistent “Audio device lost” banner with Reconnect, and store the last `cpal::StreamError` string. *Confidence: Likely (code path + cpal source; needs unplug test).*

### P2-22 — “Normalize” ignores clip gain, so the audible peak is not 0 dBFS and can still clip
`clip_process.rs:29-32/210-218` normalizes the source window and updates only `file_path`/`offset_secs`/`duration_secs`; `clip.gain` is preserved. With gain 0.5 the audible peak is −6.02 dBFS, not 0; with gain 2.0 the normalized file clips at +6 dBFS. Fix: bake the clip gain into the rendered window, or set `gain = 1.0` in the same undo step, or change the menu text to “normalize the source (clip gain still applies)”. Test effective peak for gain 0.5/1.0/2.0. *Confidence: Verified.*

### P2-23 — Track-header controls overflow the fixed gutter at narrow widths / high UI zoom
`timeline.rs:627` clamps the gutter to 144–190 px; the R/In/M/S/A row needs ~171 px, so at the 800×480 minimum or ~640 logical points (960×600 at 150%) the last `A`/part of `S` is pushed into the lane and covered by the lane background. The existing regression test only covers compact rows at 960 width. Fix: make the button row adaptive/icon-only below a measured width, or compute `compact_rows` from width as well as height; add a layout test at 800×480 and 640 logical points. *Confidence: Likely (width arithmetic; no GUI run).*


### P2-24 — Stateless CLAP plug-ins lose parameter edits on reload/undo; GUI edits bypass history; save errors are swallowed

- **Where:** `crates/daw-engine/src/clap_host.rs:850-863` (`save_state` returns `Ok(empty)` when the plug-in has no `state` extension); `crates/daw-core/src/model.rs:451-467` (config stores only the opaque blob); `crates/daw-ui/src/clap_ui.rs:727-746` (param edits record a project snapshot; native GUI edits are invisible); `crates/daw-ui/src/clap_sync.rs:142-152` (`let Ok(blob)` ignores `save_state` errors).
- **Confidence:** Verified static paths; built-in plug-ins implement state and are clean (A6/A4), so this is third-party scope.
- **Reachable path:** Mount a plug-in without CLAP state → edit parameters → save/reload, or Undo/Redo: the blob is empty, so the host cannot restore the sound. Edit in the plug-in's native window: no history entry is recorded. Save with a failing `save_state`: the project reports success with a stale blob.
- **Impact:** Silent loss of sound design and undo correctness; user sees “saved” but the plug-in reloads at defaults.
- **Fix direction:** Persist parameter values host-side when the state extension is absent; route native-GUI edits through a snapshot/gesture; surface `save_state` errors at Save time. Test with a mock stateless plug-in: edit → save → reload → values match; edit → undo → values revert.


### P2-25 — Relative media can silently bind the wrong file from the launch directory

- **Where:** `crates/daw-ui/src/project_files.rs:1122-1136` — if the project-relative path is missing but the same relative path exists under the current working directory, the CWD file wins and is absolutized into the project.
- **Confidence:** Verified.
- **Reachable path:** Open a project whose relative media is missing; launch from a directory containing a same-named relative path (common with `recordings/…` or `media/…`) → wrong file binds silently; the next save persists it.
- **Impact:** Wrong audio in the project, saved as if correct; the real media remains missing.
- **Fix direction:** Resolve only against the project folder; if absent, mark `MissingMedia` and offer Locate. Never fall back to CWD. Test with two same-named files.


### P2-26 — Untrusted ingestion has no size/count caps; decoded-audio and take memory are unbounded

- **Where:** `crates/daw-core/src/model.rs:1222-1226` (`read_to_string` whole project), `crates/daw-core/src/midi.rs:180-183` (whole SMF), `crates/daw-ui/src/project_files.rs:581-583` (whole recovery), `crates/daw-ui/src/clipboard.rs:52-55` (raw `serde_json::from_str`); `crates/daw-engine/src/audio_file.rs:150-155` (per-clip 512 MiB cap only), `:286-290/377-395` (cache prunes by project reference, no byte budget); recording takes are RAM-only (P1-1). A crafted SMF with a low PPQ can also overflow the imported clip-length multiplication (`model.rs:1576-1577`).
- **Confidence:** Verified statically; OOM threshold depends on machine/input.
- **Reachable path:** Open/paste a huge JSON/MIDI/clipboard, or load many referenced audio files; the UI thread parses/serializes with no cap. A crafted clipboard can push raw clip fields past model limits.
- **Impact:** Multi-second freezes or OOM with unsaved edits at risk; cache growth is unbounded across a session.
- **Fix direction:** File-size and count caps at every read boundary; a total cache byte budget; clamp clipboard paste through the same sanitizer. Test with oversized fixtures rejected before allocation.


### P2-27 — Truncated/corrupt audio decodes as a silently shortened clip

- **Where:** `crates/daw-engine/src/audio_file.rs:129-138` — packet `DecodeError` → `continue`, `IoError` → `break`; any non-empty prefix returns `Ok` at `:212-222` with no truncation flag.
- **Confidence:** Verified.
- **Reachable path:** Import a cut MP3/FLAC/WAV → decodes to a shorter clip with no warning; export/bounce writes the hole.
- **Impact:** Missing audio in the arrangement, mistaken for a short file; no actionable error.
- **Fix direction:** Track `truncated`/`decode_errors` in `DecodedAudio`, surface in status/MissingMedia, and refuse or warn at import. Test with a file cut at 50%.


### P2-28 — Recording drops input frames without padding and never surfaces stream errors; long takes drift

- **Where:** `crates/daw-engine/src/audio_input.rs:16/63` (4 s ring), `:155-185` (`Capture::push` drops frames when full, no silence inserted), `:211-216` (stream errors increment a counter), `:136-138` (`error_count` has no UI caller); `crates/daw-ui/src/recording.rs:635/707-712` reports dropped frames only at the end.
- **Confidence:** Verified for the splice and unread error counter; drift magnitude Likely (needs a device).
- **Reachable path:** UI stall >4 s mid-take (save/undo/render) → frames vanish and the rest of the take shifts earlier; device unplug/driver error → silent short take; long take on two independent clocks → linear drift vs the click/backing.
- **Impact:** Missing segments become timing shifts; silent short takes; audible drift on long takes.
- **Fix direction:** Pad dropped frames with silence to preserve timeline position; surface `error_count` deltas and abort/warn; anchor the recorded copy to the engine clock (or measure and warn). Test with an undrained ring and a fake clock.


### P2-29 — Holding Space, Ctrl+Z, Ctrl+T or an arrow on a focused slider triggers OS key-repeat: transport flicker, undo flooding, track spam

- **Where:** `crates/daw-ui/src/keyboard_input.rs:36` (Ctrl+T), `:48-66` (Ctrl+Z/Ctrl+Y/Ctrl+S/Space) use `consume_key`, which includes key-repeat (egui 0.38 `input_state/mod.rs:712-745`); `theme.rs:2148-2171` (focused slider arrows) and `piano_roll.rs:900` (note nudge) also use repeat-inclusive `consume_key`. The Delete/timeline paths already use repeat-proof `key_pressed_once`.
- **Confidence:** Verified mechanism.
- **Reachable path:** Hold Space → play/pause toggles at the repeat rate. Hold Ctrl+Z → multiple undos, potentially past the intended step. Hold Ctrl+T in Mixer → tracks multiply up to `MAX_TRACKS`. Hold an arrow on a focused fader/piano note → dozens of discrete undo steps, evicting real edits from the 100-entry stack.
- **Impact:** Accidental multi-step edits/history loss and a flickering transport from a common key habit.
- **Fix direction:** Central repeat-proof key API (`repeat: false` or consume once per press) for toggles/undo/nudges; treat focused-slider arrow holds as a gesture. Test: held Space produces one toggle, held Ctrl+Z one undo, held ArrowRight one undo entry.

### P2-30 — Count-in clicks ignore tempo changes ahead of the playhead
`metronome.rs:83-92` computes one `beat_samples` from the current BPM and renders fixed spacing (`:145-166`); the caller passes only `sequencer.bpm()` (`graph.rs:1255-1259`). Playback clicks correctly use per-beat `tick_to_sample` (`metronome.rs:176-187`). Numeric: 120 BPM → 24,000 frames/beat at 48 kHz; a tempo point at beat 2 to 60 BPM should put beats 3/4 at 1.5/2.5 s, actual 1.0/1.5 s. Fix: schedule count-in clicks through the tempo map like playback clicks; test a tempo point inside the count-in span. *Confidence: Verified code; audible mismatch Likely.*

### P2-31 — Loop can be re-enabled mid-take; `heard_tick` misplaces notes at the wrap
Recording start disables the engine loop (`recording.rs:349`) and transport Loop/seeks are gated, but ruler loop drags (`timeline.rs:2328-2411`, `piano_roll.rs:1948-1971`) and Ctrl+L (`timeline.rs:3167-3181`) are not. `heard_tick` (`recording.rs:922-934`) extrapolates linearly with no loop handling, so notes after a wrap land a full loop late and second-pass notes overlay first-pass ticks. Numeric: loop 0..15,360 ticks at 120 BPM/48 kHz = 0..384,000 samples; an event 200 frames after a publish at 383,900 sounds at wrapped sample 100 (tick 4), but `heard_tick` returns tick 15,364 — a 2.0 s error. Fix: gate `loop_changed` while a session is live, and/or wrap the extrapolated sample. *Confidence: Likely (needs a runtime ordering pass).*

### P2-32 — Non-history mutations leave a stale redo stack
Redo is cleared only by `record_snapshot`/`end_gesture` (`history.rs:72,96`). Bypasses: native CLAP GUI state snapshot (`clap_sync.rs:116-119`), recording auto-arm (`recording.rs:294-300`), and `ensure_valid_next_id()` inside `sync_project_to_engine` (`main.rs:796`). Edit → Undo → turn a GUI knob or press Record → Redo silently overwrites that change without a new undo step. Fix: call `discard_redo()` (or record a step) at every such site; auto-arm should set dirty/discrete like every other arm path. *Confidence: Verified code; reachability of each bypass is deterministic.*

## P3 backlog (brief)

- **SMF edge codec:** malformed/truncated SMF is partially imported because midly is built without `strict` (`midi.rs:68-73`); u28 delta truncation shifts later events (`:211-222/265-283`); tempo-only files are rejected with a misleading “empty” message; `Project::tempo_map()` rebuilds/sorts per UI frame (`tempo.rs:68-90`); `Command::SetBpm` no-ops on non-constant maps (`sequencer.rs:126-136`); non-power-of-two meters are truncated.
- **Built-in plug-in polish:** state loader applies entries incrementally and accepts empty/wrong-plugin blobs (`framework.rs:386-409`); FmKeys steals a held voice with a hard cut (`keys.rs:95-109`); NoteChoke ignores the key (`framework.rs:549`); Drums params lag one event span (`drums.rs:149-151`); only four of six plugins are checked for param IDs, and `dedup()` runs without `sort()` (`lib.rs:184-207`); macOS standalone helper is a hard error.
- **Presentation:** theme palette drift and dead M3 dialog kit (`theme.rs:1572-1618/1845`); CLAP param editor lacks double-click reset, filter survives reopen, display text lags the slider; Shortcuts window DPI (P2-10).
- **File hygiene:** `AtomicFile` does not fsync the parent directory; staging files keep 0600 permissions; orphaned render/take/staging files are never garbage-collected; bounced/processed WAVs are not GC’d.
- **Recording/MIDI edges:** pitch bend survives All Notes Off (`synth.rs:347-368`, `graph.rs:1199-1212`), so every subsequent live note stays detuned until another bend message; recorded MIDI drops CC/pitch bend (`recording.rs:774-801`); waveform peaks sum L+R and draw a flat line for anti-phase stereo (`audio_file.rs:250-257`); absurd sample-rate headers (1 Hz or 4 GHz) import as silent/tiny clips because only `== 0` is rejected (`audio_file.rs:209-211`); export loads/validates CLAP plug-ins on tracks outside the rendered range (`export.rs:328-375`).
- **Arrangement async/job hygiene:** freeze/bounce has no timeout/cancel and can orphan the child process (`track_render.rs:90-135`, `plugin_worker.rs:153-186`); rendered WAVs from undone edits are never cleaned (`clip_process.rs:203-218`, `track_render.rs:177-198`); freeze discards a render when unrelated `Track` fields (arm/CLAP blob) differ (`track_render.rs:157-172`); non-UTF-8 media paths are stored lossily (`media.rs:244/285`); return/frozen tracks leave “Clip”/“Audio…” enabled but silently fail; right-edge trim inflates clips shorter than the 60-tick minimum; F2 rename does nothing when a clip is selected; record-arm buttons stay live during a take and can move the red indicator; the recording preview is clipped at the static canvas end.
- **Engine memory/perf:** ~42 MiB of compensation/metronome buffers preallocated per engine (`graph.rs:106-108/218-236`), a 1 MiB metronome delay-line fill inside every stop/seek (`metronome.rs:95-97`), quadratic legacy `SwapSequence`/chase paths (public API only today), unbounded UI command backlogs when the engine stops draining (`engine_commands.rs`), and no device buffer-size choice.
- **CLAP/automation edges:** lane ranges are a snapshot kept across `Params::rescan`, so a plug-in update that shrinks a range leaves lanes sending out-of-spec values (built-ins self-clamp; third-party undefined); live pitch-bend/sustain are forwarded only as MIDI bytes, so CLAP-dialect-only instruments never receive them; `params.clear` is a no-op and `request_flush` is honoured only for bypassed nodes.
- **Real-time polish:** no RT thread priority in the default build (opt-in `realtime` features); `assert_no_alloc` gaps in Metronome, MonitorFeed, Capture, Compressor, framework param events, automation-active path and an oversize callback; telemetry seqlock spins without backoff; `monotonic_ns` is called 3×/callback.
- **Editor/mixer polish:** piano-roll auto-fit shrinks rows below legibility with no lower clamp; typed value boxes apply every keystroke (audible jumps, one undo per keystroke) and mixer/inspector coalescing differs; inspector track-name rename ignores Escape and can commit a blank/raw name if the track changes mid-edit; automation-aware fader plumbing exists but is unused, so mixer/inspector faders show the fallback value while a Read lane drives the audible level; small wiring/doc gaps.
- **UI consistency:** six divergent rename implementations; Inspector Escape commits while others cancel; advertised Ctrl+Shift+D dead outside Timeline; palette “Toggle volume automation” doesn’t reveal the lane; tips hidden by default; stale master clip light/meters after project replace; history is count-bounded (100) but not byte-bounded (a 16-track × 100-clip × 200-note project is ~1 GB of note data across snapshots).

## Subsystem health

| Area | Verdict | One-line basis |
|---|---|---|
| Real-time thread & engine | **At risk** | First-party callback alloc/lock-free; unbounded drains, per-event subchunks, in-process CLAP |
| Timing & tempo | **Healthy** | A2 found no P1; round-trip/loop/tempo-boundary/BPM-clamp evidence strong; SMF edge issues only |
| CLAP & built-in plugins / PDC | **At risk** | PDC single-counted + numeric tests; tail, multi-port, GUI panic, teardown, stateless state |
| Recording, export & file safety | **Broken** | P0-1/P1-1 take loss; export has no deadline; input splice/drift |
| Persistence & formats | **At risk** | Silent truncation, no version, SMF/decode fidelity, unbounded inputs |
| DSP correctness | **Healthy in-app / At risk standalone** | Kernels allocation-free and stable in-app; Delay ping-pong, GM map, NaN/denormal in standalone |
| UI focus, shortcuts & DPI | **At risk** | Key-repeat, stale focus, CLAP arrow dispatch, Shortcuts DPI; DPI Unknown |
| Undo / clipboard / automation | **At risk** | CoW history core sound; recording guard, stateless plugin undo, save mid-gesture, Read/Off |
| Perf & scalability | **At risk** | Per-frame whole-project work, BPM-drag re-renders, unbounded caches; magnitudes unmeasured |
| Tests & CI | **At risk** | 215 pass + clippy/fmt clean; feature/macOS/bundle blind spots, zero-test modules |

## Prior audit re-verification

`AUDIT_FINDINGS.md` does not exist in this tree. The three root `DEEP_ANALYSIS-2026-12-08*.md` files were checked:

- The two non-synthesis files audit `f8258ab` (36+ commits ahead). Their looped/warped clips, section ops, Note FX, Sampler/EQ/Limiter, Groups/EnvFollower, sidechain, Touch/Latch, stem export and Save-Take-As findings are **Obsolete at `9dbdb8e` (feature absent)**, not Done.
- The same-commit synthesis's P1s are **Still open**: P1-1/P1-2/P1-3 → **P0-1/P1-1** here; P1-4 → **P0-2**; P1-5 → **P1-2**; P1-6 → **P1-3**; P1-7 → **P1-4**; P1-8 → **P2-10, scope corrected** — the inspector-slider claim is not reproducible because the inspector draws before the editors and consumes the arrow; the real double-dispatch is the late-drawn CLAP parameter window.
- Its P2-1…P2-24 were re-checked: all remain open where cited above; none was found regressed relative to this branch. Notably P2-2 tail, P2-7 decode, P2-9 ports, P2-14 state, P2-16 Escape, P2-17 focus, P2-18 project identity, P2-19 ingestion, P2-20 per-frame work, P2-21 scan, P2-22 CI, P2-23 installer, P2-24 input list.
- A10 independently verified the same table and separately cleared the installer credential/redirect claim: PowerShell strips `Authorization` by default, so the remaining installer issues are delete-before-copy, unchecked executables and no checksums.

## Recommended sequence

1. **P0-1 + P1-1 — protect the take.** One session predicate family in both guards, close and undo/redo/jump; guard-Save finishes the take; `AtomicFile` + retry for take writes. Smallest diff, removes the only silent full-performance loss chain.
2. **P0-2 — clip-process freeze guard.** Treat `None` as stale or block Freeze while `clip_process` is active. One-line fix, prevents a UI crash.
3. **P1-2 + P2-26 + P2-27 — load/ingestion trust.** Drop report + dirty-on-truncate + schema version; size/count caps; decode truncation flag.
4. **P1-4 + P1-6 + P2-1 + P2-24 — CLAP lifecycle.** `catch_unwind` + surfaced failures at process/start/GUI/param; stop/deactivate on the audio thread; channel-map the main ports; stateless param persistence; honour tail.
5. **P1-3 — hardware panic/sustain broadcast** (latched note-offs + CC64 without choke; framework damper).
6. **P2-29 + P2-10 — keyboard/UI routing.** Repeat-proof toggles, one Escape router, reset focus on project replace, fix CLAP arrow ownership, wire advertised shortcuts.
7. **P2-25 + P2-28 + P2-7/8 — media/recording/export fidelity.** No CWD fallback, input padding/error surface, SMF round-trip, export deadline/progress.
8. **P2 perf/DSP/CI backlog** in checklist order (drains P2-11, Delay/GM P2-5/6, DSP P2-12, CI P2-9), with CI feature jobs landed early so fixes are gated.

## Not checked

- No listening, device, or DPI pass: pedal/count-in/zipper audibility, callback deadlines, plug-in GUI scale, 125–150% layouts and small windows remain **Unknown**.
- No fault injection (disk full, kill mid-take) and no fuzzing (project JSON, SMF, clipboard, audio decode); P1-1/P0-2/P2-26/P2-27 are static traces.
- No frame-time/callback profiling; P2-4/P2-11 magnitudes are unmeasured.
- No third-party plug-in crash/hang/latch testing (P1-4/P1-6 are code-path verdicts).
- Feature-gated code: `daw-engine --all-features` check/clippy pass on Linux; Windows/ASIO, macOS and runtime backend behaviour was not compiled or run. `cargo audit`/dependency vulnerabilities not run.
- `.ttf` glyph contents and `Cargo.lock` semantics were not audited; `metrics.ps1` was not usable on Linux.
- The concurrent `audit/2026-12-08/` artifact set present in the working tree was read only as a cross-check; its findings were re-read against source where cited above, not accepted as evidence.

## Appendix — metrics

Read-only bash equivalent of `metrics.ps1` (the PowerShell script fails on Linux at the per-crate size step):

```text
=== OverDAW metrics (bash equivalent) ===
Root: /home/haydend/over_daw
Date: 2026-12-08 23:34

--- Git ---
9dbdb8e Review fixes: contain status pill width, viewport-based dialog scroll heights
92727ab Polish M3 UI: themed sliders/dropdowns, transport capsule, inspector and mixer cleanup
1cec442 Finish Material 3 port pass: gutters, dialogs metadata and capture sizing
896f405 Port Material 3 inspector, transport readouts and piano-roll toolbar
98e326a Port Material 3 header layout onto current main
4d15b0d Port Material 3 theme onto current main
eb199bf Split DawApp state and logic into focused modules
9256a32 Share unchanged tracks between project copies
e8f7ca3 Open plug-in editors as native Wayland windows when supported
679f8e2 Monitor input at any sample rate and follow clock drift
f534323 Read automation at each processing stage's latency
aff52fd Warn when a plug-in chain's latency is capped
8b2c669 Export cancel, latency-aware recording timing, Ctrl+T undo guard
a9fbf58 Add CI, forward audio backend features, and document all built-ins
5c3fdb0 Run cargo fmt across the workspace
Status:
?? .opencode/
?? DEEP_ANALYSIS-2026-12-08-codex.md
?? DEEP_ANALYSIS-2026-12-08-synthesis.md
?? DEEP_ANALYSIS-2026-12-08.md
?? audit/

--- Size & tests per crate ---
daw-core       files=10   LOC=6209    #[test]=56
daw-engine     files=14   LOC=13019   #[test]=81
daw-plugins    files=9    LOC=2260    #[test]=12
daw-ui         files=26   LOC=25925   #[test]=67
overdaw-clap   files=1    LOC=6       #[test]=0

--- Largest files (top 15) ---
   5650 crates/daw-ui/src/timeline.rs
   3441 crates/daw-ui/src/piano_roll.rs
   3287 crates/daw-engine/src/graph.rs
   3166 crates/daw-core/src/model.rs
   3028 crates/daw-engine/src/clap_host.rs
   3024 crates/daw-ui/src/main.rs
   2835 crates/daw-ui/src/theme.rs
   1682 crates/daw-ui/src/mixer.rs
   1278 crates/daw-engine/src/sequencer.rs
   1264 crates/daw-ui/src/project_files.rs
   1212 crates/daw-ui/src/transport.rs
   1094 crates/daw-engine/src/export.rs
    986 crates/daw-ui/src/recording.rs
    818 crates/daw-core/src/command.rs
    816 crates/daw-engine/src/fx.rs

--- Pattern counts: ALL crates ---
unsafe blocks                10
lock() calls                 4
Mutex/RwLock mentions        5
alloc-shaped calls           713
unwrap()                     497
expect()                     42
panic/todo/unimplemented     10
TODO/FIXME/XXX/HACK          0

--- Pattern counts: RT crates (daw-engine + daw-plugins) ---
unsafe blocks                10
lock() calls                 4
Mutex/RwLock mentions        5
alloc-shaped calls           134
unwrap()                     235
expect()                     9
panic/todo/unimplemented     2
TODO/FIXME/XXX/HACK          0

--- Lead sites in RT crates (unsafe / lock / panic-todo) ---
crates/daw-engine/src/graph.rs:1891:            panic!("expected retired tempo map");
crates/daw-engine/src/midi_in.rs:126:            .or_else(|| self.handoff.lock().ok().and_then(|mut g| g.take()));
crates/daw-engine/src/midi_in.rs:130:            .or_else(|| self.record_handoff.lock().ok().and_then(|mut g| g.take()));
crates/daw-engine/src/midi_in.rs:282:                self.producer = handoff.lock().ok().and_then(|mut g| g.take());
crates/daw-engine/src/midi_in.rs:283:                self.record_producer = record_handoff.lock().ok().and_then(|mut g| g.take());
crates/daw-engine/src/clap_host.rs:317:        let Ok(entry) = (unsafe { PluginEntry::load(&bundle_path) }) else {
crates/daw-engine/src/clap_host.rs:752:        let entry = unsafe { PluginEntry::load(&path) }
crates/daw-engine/src/clap_host.rs:2592:        unsafe { PluginEntry::load_from_raw(&LONG_LATENCY_ENTRY, c"/virtual/long-latency.clap") }
crates/daw-engine/src/clap_host.rs:2597:        unsafe { PluginEntry::load_from_raw(&LATENCY_ENTRY, c"/virtual/latency.clap") }.unwrap()
crates/daw-engine/src/clap_host.rs:2602:            unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2604:            unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2771:            unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2773:            unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2865:            unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2867:            unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:2939:                .unwrap_or_else(|| panic!("{id} missing"))

--- TODO/FIXME sites (all crates, case-sensitive) ---
```
