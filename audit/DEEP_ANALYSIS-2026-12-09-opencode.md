# OverDAW Deep Analysis — 2026-12-09

- **Mode / scope:** `full` — all five crates (`daw-core`, `daw-engine`, `daw-ui`, `daw-plugins`, `overdaw-clap`), the three scripts, CI and docs; checklists 1–9. Run 2026-12-08 → 2026-12-09 by 10 parallel auditors, one lens each, consolidated here by the lead.
- **Tree:** HEAD `9dbdb8e` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"), 80 tracked files (60 `.rs`, 47 419 Rust lines). No tracked modifications; untracked audit artefacts only (`.opencode/`, `audit/`, the prior `DEEP_ANALYSIS-2026-12-08*.md` reports). This file is named with 2026-12-09 (write date) so it never collides with the 2026-12-08 batch.
- **Method:** Each auditor was independently instructed to read **every tracked file**, apply the skill's evidence rules (`path:line`, reachable path, impact, `Verified`/`Likely`/`Unknown`), and write its own report. The lead then reconciled all ten, de-duplicated cross-lens findings, and personally re-read every P0/P1 anchor in the source before it entered this report. Sub-reports: `/tmp/opencode/overdaw-audit/01-realtime-audio.md` … `10-architecture-build-health.md`.
- **Commands run (by auditor 10 only, to avoid a shared `target/` lock):** `cargo fmt --all -- --check` exit 0 · `cargo clippy --workspace --all-targets -- -D warnings` exit 0 · `cargo test --workspace` exit 0 → **215 passed, 0 failed, 1 ignored** · `cargo check --workspace --all-features --locked` exit 0 · all-features clippy exit 0 · `cargo build -p overdaw-clap` debug and release exit 0. Nothing else was executed; all other findings are static.
- **Prior audits:** `AUDIT_FINDINGS.md` does not exist in this tree. The `audit/DEEP_ANALYSIS-2026-12-08*.md` files and the consolidated ten-lens report `audit/DEEP_ANALYSIS-2026-12-08-10agents.md` are prior audits, treated as leads, never ground truth.

**Severity legend.** **P0** unrecoverable data loss or crash reachable in ordinary use · **P1** severe data-loss/crash/wrong-audio risk under realistic conditions · **P2** silently wrong, risky or confusing behaviour with no data loss · **P3** polish, robustness edges, tech debt.

## Executive summary

The codebase is genuinely well engineered on its happy paths: the workspace is green on the exact CI commands, the first-party audio callback is allocation-, lock-, log- and heap-free, PDC arithmetic is correct and numerically tested, and committed file writes are atomic with overwrite protection. The risk sits at the edges: the **recording take lifecycle is invisible to every guard and lives only in RAM**, third-party CLAP code runs **in-process on the audio callback**, and **loading a project can silently truncate content and then mark it clean**. A saved project can also become **unopenable** if a plug-in reports a non-finite parameter value. Top 3 risks: (1) silent, unrecoverable loss of a just-recorded take; (2) a crashing/hanging third-party plug-in taking the DAW with it; (3) permanent loss from silent truncation-on-load. Single most important next fix: add the `recording.session.is_some()` predicate family to the project/close/undo guards and finish the take before any guard-Save — it is small and removes the only silent-loss chain reachable by ordinary clicks.

## Findings

### P0

#### P0-1 — A recording in progress is invisible to every project-replace/close/undo guard and is silently discarded

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards only `is_dirty || gesture_in_progress`), `:250-253` (`replace_project` sets `saved_project`, `is_dirty = false`, then `recording.session = None`), `:325-340` (window-close guard uses the same predicate), `crates/daw-ui/src/main.rs:242-256` (`Drop for DawApp` never finishes a take), `crates/daw-ui/src/main.rs:881-936` (`perform_undo`, `perform_redo`, `jump_history` have no session check).
- **Confidence:** Verified. Three auditors reached it independently (04, 07, 08); the lead re-read the guard, `replace_project`, `Drop`, and the undo/redo/jump paths.
- **Reachable path:** Open or save a project (clean), press Record (auto-arming does not mark the project dirty), record. Then File ▸ New/Open/Open Demo/Open Recent, drop a `.json`, close the window, or press Ctrl+Z whose history entry rewrites the recorded track. A clean project prompts nothing: `replace_project` clears the session and `Drop` discards it. A dirty project prompts, but **Save writes the pre-take project** and **Don't Save** applies the action directly; only Cancel keeps the take. Recording a take never calls `update_dirty_state`.
- **Impact:** Unrecoverable loss of the only copy of a performance (minutes of audio, or all recorded MIDI), with no status message and nothing on disk. The recovery snapshot cannot represent a take.
- **Fix direction:** Add `recording.session.is_some()` to both guard predicates and to undo/redo/jump (refuse with a status or finish first); guard-Save must `finish_recording(true)` before applying; `Drop` must finish or persist; add an explicit cancel/discard. Test: clean project + live session → New prompts and leaves the session intact.
- **Cross-reference:** Prior synthesis P1-1/P1-2, still open at unchanged HEAD.

### P1

#### P1-1 — Takes are RAM-only and written non-atomically to their final WAV; a failed write destroys the performance

- **Where:** `crates/daw-ui/src/recording.rs:40-48` (`AudioTake.samples: Vec<f32>`), `:662-672` (racy `!path.exists()` name scan), `:673-680` (on write error: status line, then samples dropped); `crates/daw-engine/src/audio_input.rs:388-407` (`hound::WavWriter::create` opens the **final** path and writes unbuffered per sample; no staging, no finalize on error); `crates/daw-ui/src/project_files.rs:100-104`, `:379-391` (recovery snapshots serialize only `Project`).
- **Confidence:** Verified (write path read; crash/disk-full consequences are a static trace, no fault injection).
- **Reachable path:** Record audio, then stop when the destination is full/quota-limited/read-only, or kill/crash the app mid-recording. A truncated WAV remains at a plausible take name with no clip pointing at it; crash mid-recording loses the whole in-RAM buffer.
- **Impact:** Loss of a just-performed take exactly in the long-take/full-disk case; ~1.4 GB/hour stereo f32 RAM, doubled at finish by `recording_to_decoded`.
- **Fix direction:** Stream the take to a staging WAV via `AtomicFile` + `BufWriter`, commit only with the clip, park failed PCM for retry, and extend recovery with a take reference. Fault-inject: destination byte-identical after a forced failure.

#### P1-2 — Loading a project silently truncates over-limit content and records the truncated result as the saved baseline

- **Where:** `crates/daw-core/src/model.rs:971` (`tracks.truncate(MAX_TRACKS)`), `:1118-1119` (effects retained/truncated to 4), `:1138` (param lanes truncated to 8), `:1145-1164` (return-track clips/audio/frozen/instrument/sends cleared; extra returns demoted after clearing), `:1204-1207` (`from_json` sanitizes and returns no report); `crates/daw-ui/src/project_files.rs:216-220` (Open), `:250-251` (`saved_project = Some(...)`, `is_dirty = false`).
- **Confidence:** Verified (every limit is a silent mutation; the Open path passes `dirty = false`).
- **Reachable path:** Open a project saved by a build/configuration with higher limits (or any hand-edited/foreign JSON) that exceeds 16 tracks, 4 inserts, 8 param lanes, 4 returns, or has clips on a return. Status says "Opened", title shows no `*`, and the next Ctrl+S permanently deletes the dropped content.
- **Impact:** Permanent, unwarned loss of tracks, insert chains, automation and return content.
- **Fix direction:** Return a drop report from `sanitized()`, surface it, and mark the project dirty when anything was dropped; add a `version` field and warn on newer files. Test: 17-track JSON opens with a warning and a dirty title.

#### P1-3 — A saved project can become unopenable: a non-finite plug-in parameter is serialized as JSON `null`

- **Where:** `crates/daw-ui/src/clap_ui.rs:611-622` (`ParamLane { min: p.min_value, max: p.max_value }` copied straight from the plug-in; `lane.normalize(p.value)` can be NaN), `crates/daw-engine/src/clap_host.rs:1053-1055` (plug-in value not sanitized), `crates/daw-core/src/model.rs:1199-1220` (save serializes without validation), `:1131-1133` (lanes would be dropped only after a successful parse), `:1204-1207`.
- **Confidence:** Mechanism Verified (serde_json writes non-finite floats as `null`; `null` into `f32` is a deserialize error). Reachability Likely (needs a plug-in reporting NaN/∞).
- **Reachable path:** A misbehaving CLAP plug-in reports a non-finite parameter range/value → its automation button is clicked → Ctrl+S succeeds (file contains `null`) → the project can never be opened again ("invalid type: null, expected f32").
- **Impact:** Total project loss on the next open, from a save that reported success.
- **Fix direction:** Reject/clamp non-finite `min`/`max`/value when creating lanes and before saving, plus a save→reload round-trip test with an injected NaN.

#### P1-4 — Third-party CLAP plug-ins load and process in-process; a crashing or hanging plug-in kills or wedges the DAW

- **Where:** Load: `crates/daw-engine/src/clap_host.rs:752-753` (`unsafe { PluginEntry::load(&path) }`) from the UI thread. Process: `crates/daw-engine/src/host.rs:279-280` (CPAL callback) → `crates/daw-engine/src/graph.rs:687-705` → `clap_host.rs:1525-1545` (`ensure_processing_started`, `processor.process`) and `:1504` (`OutputEvents::void`), plus `stop_processing`/`reset`/`flush_active` on the same thread from `graph.rs` command handling. Contrast the isolated scan: `crates/daw-ui/src/plugin_worker.rs:32-33,188-220` (subprocess, 15 s kill, mtime blacklist).
- **Confidence:** Verified (architecture read end to end; no `catch_unwind` anywhere in the workspace). Crash/hang outcome is inherent, not reproduced.
- **Reachable path:** Mount any buggy or hostile `.clap` that passed descriptor enumeration, then play. A panic in `process()` unwinds through the C callback, a segfault kills the process, a hang misses every deadline.
- **Impact:** DAW crash (unsaved edits at risk) or frozen audio/UI. Scan isolation gives a false sense of coverage: discovery faults are contained, use faults are not.
- **Fix direction:** Short term, validate in the scan worker (instantiate + activate + one silent block) and surface failures; wrap the RT entry points in `catch_unwind` and force-bypass a failed node; long term out-of-process hosting. Prove with a fixture that aborts in `activate`.

#### P1-5 — Clip processing panics if the track is frozen while its render runs

- **Where:** `crates/daw-ui/src/clip_process.rs:199-214` — the staleness check uses `audio_clip()` (works on frozen tracks, `crates/daw-core/src/model.rs:1656-1663`) but the apply uses `audio_clip_mut(...).expect("checked clip")`, and `audio_clip_mut` returns `None` for frozen tracks (`model.rs:1665-1672`); `crates/daw-ui/src/track_render.rs:90-109` does not refuse a freeze while `clip_process` runs.
- **Confidence:** Verified statically (deterministic branch; lead re-read both model functions and the expect).
- **Reachable path:** Reverse/Normalize/Pitch a long audio clip (worker runs seconds) → freeze that track → next poll panics on the UI thread.
- **Impact:** Application crash; unsaved edits since the last save/recovery at risk.
- **Fix direction:** Treat `None` as stale (drop the temp file, count it) or block freeze while `clip_process.is_some()`.

#### P1-6 — Only audio port 0 is fed and read: sidechain/aux inputs get permanent silence, `IS_MAIN` is ignored

- **Where:** `crates/daw-engine/src/clap_host.rs:1608-1635` (`inspect_plugin_capabilities` keeps only `channel_count`; `IS_MAIN`, `port_type`, `in_place_pair` discarded), `:1489-1495` (process copies into `in_bufs.first_mut()` only), `:1552-1564` (output read from `out_bufs.first()` only). Instrument input slices are always empty (`:2116-2123`).
- **Confidence:** Verified mechanism (lead re-read the port wiring). Impact per plug-in is Likely.
- **Reachable path:** Mount an effect with a second input port (sidechain compressor/gate) or one whose main port is not index 0. Port counts up to 64 with 1–8 channels are accepted at load.
- **Impact:** The sidechain hears silence forever; non-zero main ports or extra output channels produce silently wrong audio. No warning is shown.
- **Fix direction:** Select ports by `IS_MAIN`, route sidechain inputs or refuse at load with a UI message, and prove with a two-input test plug-in.

### P2

Audio engine, CLAP and DSP:

- **Latency changes reset every compensation line → multi-second mix dropout.** `crates/daw-engine/src/fx.rs:31-49`; `graph.rs:709-718`, `:1415-1454`. Up to the new delay (1.37 s at the 65 536 cap; ~2.7 s chain worst case at 48 kHz). Rated P1 by the CLAP lens because of the worst case; kept P2 here because no data is lost and it needs a high-latency plug-in. Prime/crossfade instead of reset.
- **CLAP automation values are forwarded unclamped and lane ranges go stale after rescan.** `daw-core/src/command.rs:90-97`; `graph.rs:435-448`; `clap_host.rs:1284-1291`; `clap_ui.rs:693-700`. A crafted/old project can send out-of-range values to a third-party plug-in (built-ins re-clamp).
- **Plug-in `tail` is collected and never used.** `clap_host.rs:457,505,643-647`; export length is a fixed user value (`export.rs:286-291,391`).
- **Event and held-note caps silently drop notes and parameter events; dropped automation values stick.** `clap_host.rs:42,1139,1284-1291,1301-1306,1339-1342,1398-1418`; `graph.rs:438-448`.
- **Plug-in state lifecycle gaps:** stateless plug-ins lose all parameters, a corrupt state blob unmounts the plug-in, save errors are ignored. `clap_host.rs:850-863,816-820,1103-1106`; `clap_sync.rs:122-165`; `export.rs:349-364`.
- **`start_processing`/`process` failure is latched and invisible.** `clap_host.rs:1131-1132,1525-1546`; `log_issue_count` has no UI caller.
- **`list_params` trusts an unbounded plug-in-reported count.** `clap_host.rs:1034-1045` (`Vec::with_capacity(count)`), unlike the 64-port cap.
- **Garbage-ring overflow leaks retired plug-in nodes without deactivation.** `graph.rs:1504-1517`.
- **CLAP GUI sync gaps:** no `Gui::set_scale`, editor polling stops with audio, per-frame capability queries. `clap_host.rs:950-969,535-538`; `clap_sync.rs:45-57`.
- **Installing the standalone `OverDAW.clap` duplicates every built-in in the browser.** `plugin_worker.rs:188-230`; `clap_host.rs:351`.
- **Editing an automated parameter does not switch its lane Off; the Read lane re-stomps it.** `clap_ui.rs:726-746`; `graph.rs:1455-1466,418-449`.
- **Parameter rescan invalidates the editor cache but not automation lanes.** `clap_sync.rs:53-55`; `model.rs:739-750`.
- **Export aborts on a mid-render plug-in restart; bounce/freeze has no watchdog or cancel.** `export.rs:401-404,439-491`; `plugin_worker.rs:180,153-173`; `track_render.rs:131-133`.
- **The callback drains command/MIDI/CLAP rings with no budget while UI backlogs are unbounded.** `graph.rs:1149,1218,1416`; `engine_commands.rs:8-11,69-121`.
- **Chase on seek/start/loop wrap emits one note-on per overlapping note in one callback.** `sequencer.rs:430-432,493-512,553-575`; CLAP caps at 256 events and the synth thrashes 16 voices.

Recording, timing and export:

- **Dropped input frames silently shift a take earlier** (no silence padding). `audio_input.rs:174-177`; `recording.rs:630-636,673,682-689`.
- **Freeze/bounce bakes the default 1.5 s export tail into the clip length**, so later FullSong exports run long (demo 9.5 s → 11.0 s). `track_render.rs:115-122,193-218`; `export.rs:61-83`.
- **Input stream errors are counted and never shown**; a truncated take is committed as complete. `audio_input.rs:136-138`; `recording.rs:617-721`.
- **Loop-region export renders the whole song prefix before the range.** `export.rs:272-281,389-391,525-570`.
- **Take memory is unbounded and doubles at finish.** `recording.rs:568-614`; `audio_input.rs:348-364`.

Persistence and formats:

- **No schema version or forward-compatibility contract:** unknown fields vanish on save; an unknown enum variant aborts the whole open. `model.rs:829-850,25-31,477-485,496-544`.
- **Untrusted project/SMF/recovery files are read whole with no size cap**, limits only after full deserialization. `model.rs:1223-1226`; `midi.rs:180-183`; `project_files.rs:581-583`.
- **SMF import/export is lossy:** CC/pitch-bend/meter/channel identity dropped; the 10th track exports on the GM drum channel. `midi.rs:90-137,231,193-194,215-221`.
- **Corrupt/truncated audio decodes as a silent shorter clip with no truncation flag.** `audio_file.rs:129-138,212-222`.
- **Decoded-media cache has no aggregate memory bound.** `audio_file.rs:283-395,150-155`.
- **Project path identity is ambiguous:** CWD shadows project-relative media; recovery dialog shows no origin or time. `project_files.rs:1122-1151,148-184,545-575`.
- **Saving is synchronous on the UI thread and state blobs are decimal byte arrays** (~3–4× file growth, no cap). `model.rs:466,1199-1220`; `project_files.rs:275-323`.

UI:

- **CLAP Parameters, Tempo Change and Shortcuts windows are not in the dialog key block:** Delete/Ctrl+A/arrows edit the arrangement while their controls are focused. `main.rs:1366-1373,2495-2498`; `piano_roll.rs:874-936`; `timeline.rs:2632-2697`.
- **Stale `EditorFocus::Mixer` after project replace/async import leaves both editors' shortcuts dead.** `project_files.rs:263`; `main.rs:1376-1377,2006-2012`; `media.rs:257`.
- **Escape is not routed innermost-first, cannot cancel a take, and is ignored by several windows.** `keyboard_input.rs:68-70`; `main.rs:1230`; `project_files.rs:783-1052`; `audio_settings.rs:11-253`.
- **Modified arrows on a focused slider still drive the timeline** (clip nudge / marker jump). `theme.rs:2148-2171`; `timeline.rs:2651-2657,2879-2952`.
- **Small window + in-app zoom can collapse the editor stack** (Likely; arithmetic, not rendered). `main.rs:121-123,2013-2025`; `piano_roll.rs:657-670`; `app_settings.rs:92-96`.

Performance and scalability:

- **Whole-project sequence is recompiled and re-indexed on every drag frame.** `piano_roll.rs:1809,1827,1889`; `main.rs:2431-2433,717-720`; `model.rs:2058-2147`; `command.rs:123-146`. O(N log N) per frame over all notes; unusable around 100k notes.
- **Linear membership scans turn Select All into quadratic work** (hang-class). `model.rs:1852,1898,1971,2015`; `piano_roll.rs:230-247,2151,2507,1908`; `timeline.rs:3069`.
- **Undo/redo labels deep-diff up to 100 snapshots every frame, and history holds 100 full project copies with no byte budget.** `main.rs:1611-1640`; `history.rs:11,119-204,150-155`.
- **Piano-roll grid scans every note each frame and creates a widget per visible note.** `piano_roll.rs:2123-2226,2806-2825`.

Architecture, tests and CI:

- **CI proves only the default configuration:** no feature build, no release/cdylib, no toolchain pin/MSRV, no `--locked`. `.github/workflows/ci.yml:30-32`; feature lists `crates/daw-engine/Cargo.toml:7-13`, `crates/daw-ui/Cargo.toml:19-25`.
- **Zero tests in 11 high-risk files** (each paired with the regression it would miss): `host.rs`, `plugin_worker.rs`, `clap_sync.rs`, `keyboard_input.rs`, `media.rs`, `tempo_lane.rs`, `audio_settings.rs`, `track_inspector.rs`, `command_palette.rs`, `status_bar.rs`, `midi_input.rs`. 216 `#[test]` attributes over 60 files; 20 files have none.
- **`daw-engine` has no API boundary:** all 12 modules are `pub` and `daw-ui` reaches into `clap_host` internals from 7 files (16 long-path uses). `daw-engine/src/lib.rs:5-17`.
- **`DawApp` is a ~60-field god-struct mutated from 13 files; `EditorFocus` is assigned inline 30 times and there is no Escape router.** `main.rs:162-240,64-69`; Escape handled independently at `keyboard_input.rs:68`, `main.rs:1230,1665`, `mixer.rs:358`, `timeline.rs:958,2780,2841`.

### P3

Engine and DSP:

- Denormal creep: no FTZ/DAZ anywhere; plug-in SVF/envelopes, Chorus feedback, Delay/Compressor state unflushed. `daw-plugins/dsp.rs:91-102`; `keys.rs:201-217`; `chorus.rs:95-98`.
- Chorus recirculates non-finite samples with no guard (Delay/Reverb sanitize). `chorus.rs:95-98`.
- Synth oscillator phase wrap subtracts 1.0 once; breaks below ~12.5 kHz at high pitch. `synth.rs:490-493,195`.
- Unsmoothed effect parameters (reverb pre-delay/size, delay feedback, drums drive/level, chorus rate) → zipper noise. `reverb.rs:134-137`; `delay.rs:89-90`; `drums.rs:342-343`; `chorus.rs:84-86`.
- Ping-pong delay input asymmetry (right loses half at 100 %). `delay.rs:108-109`.
- Drums' first hit after a parameter change uses the previous values. `drums.rs:149-151,340`; `framework.rs:470-490`.
- Frozen track: mixer disables sends with a false premise while the engine still feeds returns. `mixer.rs:630-636` vs `graph.rs:720-754`.
- `dsp::Svf::set` panics at sample rates below ~20 Hz (`clamp(10.0, sr*0.49)` with min > max). `dsp.rs:82`.
- FM Keys cannot overlap same-pitch notes independently (note_id dropped). `framework.rs:536-547`; `keys.rs:84-110,141-169`.
- GM drum map covers 12 of the GM pieces. `drums.rs:64-83`.
- Compressor `+inf` input poisons `reduction` to NaN. `compressor.rs:83-95`.
- Drums choke cuts with `active = false` → click. `drums.rs:205-207`.

Timing and tempo:

- Automation at exactly one loop of delay reads the loop-end tick (numeric example in sub-report 02). `sequencer.rs:359-360`.
- Loop-start de-click envelope also applied on the first pass → step to zero. `graph.rs:1617-1621,1669-1675`.
- Snap uses floor for creation but round for move/quantize; `GridDivision::Off` differs per path. `piano_roll.rs:1713,1771` vs `:1331,1806-1887`.
- No triplet grid and no swing. `daw-core/time.rs:110-149`.
- `set_bpm` silently no-ops once a tempo map has points (no production caller today). `sequencer.rs:125-136`.
- Piano-roll ruler labels are clip-relative, not song-relative. `piano_roll.rs:2667-2731`.
- MIDI import rounds clip length up to the project meter. `model.rs:1566-1577`.
- Count-in click spacing ignores tempo edits made during the count-in. `metronome.rs:82-92`; `graph.rs:1250-1260`.
- Export proceeds silently when PDC latency is capped. `graph.rs:245-259`; `export.rs:383,402`.
- MIDI recording has no input-latency compensation (audio has a manual offset). `recording.rs:922-934`; `audio_settings.rs:153-176`.
- `join_clips` adds ticks without saturation. `model.rs:1941`.
- Automation interpolation uses f32 tick differences. `model.rs:775-788`.

Files and formats:

- `AtomicFile` publishes 0600 permissions and never fsyncs the directory. `file_io.rs:14-37`.
- A corrupt `settings.json` is silently replaced by defaults on the next save. `app_settings.rs:82-124`.
- Recovery lock cleanup is racy; old snapshots are never pruned. `project_files.rs:119-133,148-184`.
- A cancelled/killed export leaks its staging file. `export.rs:377-378`; `plugin_worker.rs:50-71`.
- Clipboard paste bypasses `sanitized()`; offset math can overflow. `clipboard.rs:52-55,192-239,338-376`.
- `sanitized()` leaves a stale parameter lane on a return whose instrument it clears. `model.rs:1123-1138,1145-1153`.
- Crafted `u64::MAX` IDs saturate `allocate_id`, producing duplicates forever. `model.rs:898-916,1228-1233,2158-2165`.
- MIDI export truncates deltas to `u28` while `last_tick` keeps the exact value. `midi.rs:215-221,265-270`.
- Failed decodes stay cached; relink keeps the old clip duration. `audio_file.rs:344-374`; `media.rs:260-293`.
- Takes under 50 ms are discarded; an offset longer than the take empties it. `recording.rs:639-642,863-873`.
- `finish_save` clears `gesture_in_progress` without ending the undo gesture. `project_files.rs:308`; `history.rs:76-98`.

UI:

- Inspector track rename edits live and commits on Escape. `track_inspector.rs:151-168`.
- Hover-only track delete shifts the name row and is unreachable for long names. `timeline.rs:992-1016`.
- View ▸ Track Inspector is inert in compact mode (the default at 150 % DPI). `main.rs:1576-1578`; `track_inspector.rs:21-33`.
- CLAP filter persists, CLAP params have no double-click reset, palette lane toggle hides its lane. `clap_ui.rs:29,572,579,643-648`; `command_palette.rs:200-204`.
- Rename state can outlive its target and force a per-frame project clone. `mixer.rs:347-370`; `timeline.rs:948-971`; `main.rs:1383-1387`.
- Status bar can overlap its message at high zoom. `status_bar.rs:104-106,163-228`.
- Raw colour literals drift from the theme tokens. `timeline.rs:1498-1501,2028-2034`; `piano_roll.rs:2028-2034`.

Undo:

- In-app clipboard slot goes stale when a foreign OverDAW paste is decoded. `clipboard.rs:147-183,128-131`; `timeline.rs:3360-3372`.
- Clearing automation points leaves the lane in Read. `timeline.rs:3702-3709,3865-3875,4063-4079`.
- One undo step per keystroke when typing values. `transport.rs:528-544`; `mixer.rs:97-107`; `piano_roll.rs:1149-1156`.
- Undo restores `next_id` → entity IDs are reused while stale references exist. `history.rs:298-310`; `model.rs:1228-1233`.
- Reverse/Normalize keep the old fade handles. `clip_process.rs:210-218`.
- Automation lane view is index-based and not remapped on undo/lane removal. `timeline.rs:48-73,373-374,3890-3901`.
- Record-start auto-arm is not recorded in undo or dirty state. `recording.rs:288-329`.
- Only `commit_frame_undo` has a unit test. `main.rs:2988-3023`.

Plug-in host edges:

- Note IDs are masked to 30 bits inside the plug-in → collisions. `clap_host.rs:1313-1315,1356-1358`.
- Plug-in-generated output events are discarded (`OutputEvents::void()`). `clap_host.rs:1504`.
- MIDI never reaches effect note ports even when declared. `clap_host.rs:2032-2072`.
- `ProcessStatus` is ignored (sleeping plug-ins are processed every block). `clap_host.rs:1533-1545`.
- `open_editor` `gui_open` desync on a failed `show`; `param_filter` survives editor close. `clap_host.rs:950-969`; `clap_ui.rs:475-576`.
- No plug-in relink flow when a project moves machines (trust gate refuses). `clap_host.rs:738-751`.
- A relative bundle path can resolve to a different CWD bundle. `project_files.rs:1122-1151`.
- The scan blacklist has no manual override (mtime-only). `plugin_worker.rs:196-219`.

Repo, build and tests:

- Free-plug-in installer script: token in shared headers, no checksum, executes the downloaded installer. `scripts/install-free-clap-plugins.ps1:47,67,90,92`.
- Dependency inheritance is inconsistent: `audio-stretch` pinned in `daw-engine/Cargo.toml:16`, `clack-extensions` re-declared in `daw-plugins/Cargo.toml:10` instead of `.workspace = true`.
- `MAX_PARAMS` is unchecked at runtime and its guard test is weak (unsorted dedup, two kernels omitted). `framework.rs:33,188-207,224,266-284`; `lib.rs:184-206`.
- Tests are not hermetic: they open the real audio device and read the user's real settings. `main.rs:259-337`; `track_render.rs:294`; `clap_ui.rs:784`; `project_files.rs:1189,1243`.
- Repo hygiene: no root `README.md` or `LICENSE` despite the manifest licence claim; no CI permissions/timeout/`--locked`/deny/audit.
- `metrics.ps1` cannot run on Linux (Windows path separators → `Select-String -Path $null`). `.opencode/skills/daw-deep-analysis/scripts/metrics.ps1:53,86,98`.
- Architecture-map drift: phantom modules (`Eq`, `Limiter`, `Sampler`, `loudness`, `presets.rs`) and stale LOC/hotspot sizes. `.opencode/skills/daw-deep-analysis/references/architecture-map.md:3,11-12,24-27`.
- `theme.rs` has a module-wide `#![allow(dead_code)]`. `theme.rs:13`.
- Duplicated helper kernels with drift: smoothing coeff `fx.rs:560-563` ≡ `synth.rs:517-520`; dB↔gain `dsp.rs:6-13` vs `mixer.rs:1353-1366`; wheel zoom limits `piano_roll.rs:1209-1231` vs `timeline.rs:3001-3043`; count-in beats `metronome.rs:113-118` vs `recording.rs:140-167`.
- No integration tests, benches, examples or doc-tests; `overdaw-clap` has 0 tests. All 216 tests are inline unit tests.

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | **At risk** | First-party callback verified alloc/lock/log/free-free and chunked; third-party CLAP uncontained (P1-4), unbounded drains, chase fan-out, event caps. |
| Timing & tempo | **Healthy (edge defects)** | Conversions, tempo map, loop wrap and event dispatch consistent and tested; dropped-frame take drift, freeze tail, loop-boundary automation. |
| CLAP hosting & built-in plugins / PDC | **At risk** | PDC arithmetic correct and numerically tested; multiport silence (P1-6), in-process use (P1-4), compensation reset, tail ignored, state gaps. |
| Recording, export & file safety | **At risk** | Committed writes atomic and destination-protected; take lifecycle unguarded (P0-1) and RAM-only (P1-1). |
| Persistence & formats | **At risk** | Atomic saves; silent truncation (P1-2), unopenable-after-save (P1-3), unbounded reads, lossy SMF. |
| DSP correctness | **Healthy in-app, edges P3** | Finite/clamp discipline holds on the in-app path; plug-in-local denormals, unsmoothed params, foreign-host NaN, P2 automation clamp. |
| UI behaviour | **At risk** | Focus model coherent on paper; CLAP/shortcut windows bypass it, stale focus, Escape routing, modified arrows, DPI collapse (Likely). |
| Undo / clipboard / automation | **At risk** | Snapshot core, gesture coalescing and engine restore sound; recording guards and Read-lane override open. |
| Perf & scalability | **At risk** | RT side bounded by MAX_TRACKS/MAX_BLOCK_FRAMES; UI side recompiles per drag frame, quadratic selection scans, history memory. |
| Tests & CI | **At risk** | 215 passed / 1 ignored; 11 high-risk files untested; CI proves only the default configuration. |

### Checked and healthy (executed or verified clean)

- `cargo fmt`, `clippy -D warnings`, `cargo test --workspace` (215 passed / 1 ignored), all-features check/clippy, and the overdaw-clap debug+release builds all pass (auditor 10, exact matrix in the appendix).
- First-party CPAL callback: no allocation, deallocation, locks, logging or syscalls; heap-owning objects retire over lock-free rings; oversized device buffers chunk correctly to `MAX_BLOCK_FRAMES` (`host.rs:266-288`; `graph.rs:991-1116`, `:26`).
- PDC is summed once per stage and compensated once, with the automation stage delays and loop wrap tested (`graph.rs:245-283,390-451,569-774`, tests `:1761-1836,3158-3286`).
- Project/MIDI/WAV export/settings/recovery writes stage→fsync→rename with commit-time overwrite policy and destination protection (`file_io.rs:29-37`; `export.rs:267-270,377-424`).
- Invalid/torn project JSON leaves the open project untouched; `sanitized()` repairs IDs and most non-finite values.
- Master soft-clip ceiling, equal-power pan law, per-sample gain smoothing, filter/feedback stability clamps (`graph.rs:1555-1568,158-180,734-736`; `fx.rs:143-208`).
- Plug-in scan is subprocess-isolated with a 15 s kill and mtime blacklist (`plugin_worker.rs:32-33,188-220`).
- Dependency direction is acyclic and correct: no `daw-core → {engine,ui}`, no `daw-ui → daw-plugins`, no `daw-plugins → {core,engine}` (verified with `cargo tree`).

## Prior audit re-verification

HEAD is unchanged at `9dbdb8e` and the tracked tree is clean, so no prior item can be newly Done or Regressed. Every prior item that still maps to code in this checkout was re-checked in source and is **Still open**; none was found fixed. Items in the root `DEEP_ANALYSIS-2026-12-08*.md` reports that describe files absent here (`auto_write.rs`, group tracks, sidechain/device chain, sampler/EQ/limiter, Touch/Latch) are **Obsolete for this tree**. Highlights, all re-verified:

- **Still open:** take invisibility to guards and undo; RAM-only non-atomic take writes; clip-process freeze panic; silent load truncation + clean flag; SMF loss; truncated decode; unbounded media memory; path identity/recovery identity; CLAP state seams; NaN-parameter save; `sanitize_sample` divergence; in-process plug-in hosting; multi-port silence; compensation reset; ignored `tail`; event/held-note caps; engine API boundary; god-struct/focus scatter; zero-test high-risk files; CI blind spots; per-frame sequence recompile; per-frame undo labels; history without a byte budget; quadratic selection scans; `theme.rs` dead-code blanket; duplicated helpers; architecture-map drift; no integration tests; unbounded command backlog; `held_seq_notes` 64 cap.
- **Verified done (from the prior reports):** copy-on-write snapshots, transport preservation across undo, frame-level gesture/discrete coalescing (`shared.rs:16-75`; `history.rs:298-310`; `main.rs:2734-2767`, test `:2988-3023`).
- **Not reproduced:** the prior claim that the Compressor integrates to a permanent NaN (`gain_to_db` floors NaN via `f32::max(1e-9)`, `dsp.rs:11-13`); the prior count-in claim as stated is narrowed to tempo edits *during* the count-in (the playhead-frozen case is correct).

## Coverage & not checked

- **Coverage:** all 60 tracked `.rs` files plus every tracked text file were read in full by at least one auditor (most auditors read all of them). The only tracked files not read as text are the four `.ttf` font binaries (verified valid TrueType; SHA-256s in sub-report 10) and the generated `Cargo.lock` was read structurally/in full by different auditors. Individual auditors that left a file unfinished say so in their sub-report (e.g. the DSP lens did not finish `model.rs`, which the persistence lens read in full).
- No listening, device or profiling pass; every audibility/CPU magnitude is static reasoning (`Likely`/`Unknown`).
- No fuzzing or fault injection (project JSON, SMF, clipboard, audio decode, disk-full, kill mid-write).
- No third-party `.clap` fixtures: multiport/stateless/tail/panic behaviour is reasoned from code, not measured.
- Feature-gated backends (`asio`, `jack`, `pipewire`, `realtime*`), Windows/macOS builds and runtime device behaviour were not compiled or executed (CI does not compile them either).
- `cargo test --release`, MSRV/older toolchains and the ignored live-input device test (`audio_input.rs:464-482`) were not run.
- No manual DAW GUI/DPI/small-window pass; native dialogs and OS window focus were not exercised.
- `metrics.ps1` crashes on Linux (path-separator bug), so the appendix metrics are `wc`/`grep` equivalents.

## Appendix A — Build/test matrix (auditor 10, cwd `/home/haydend/over_daw`, cargo 1.100.1)

| Command | Exit | Result |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 0 | no diff |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | default features, all targets |
| `cargo test --workspace` | 0 | 215 passed, 0 failed, 1 ignored (core 56, engine 80+1, plugins 12, ui 67, overdaw-clap 0, doc-tests 0) |
| `cargo check --workspace --all-features --locked` | 0 | all cpal backend features |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings` | 0 | all features |
| `cargo build -p overdaw-clap --locked` | 0 | debug `.so` 12 001 080 B |
| `cargo build -p overdaw-clap --release` | 0 | release `.so` 806 104 B |

## Appendix B — Inventory (Linux-equivalent metrics; `wc`/`grep` over tracked files)

| Crate | Rust LOC | `#[test]` |
| --- | ---: | ---: |
| daw-core | 6 209 | 56 |
| daw-engine | 13 019 | 81 |
| daw-plugins | 2 260 | 12 |
| daw-ui | 25 925 | 67 |
| overdaw-clap | 6 | 0 |
| **Total** | **47 419** | **216** |

Largest files: `timeline.rs` 5 650 · `piano_roll.rs` 3 441 · `graph.rs` 3 287 · `model.rs` 3 166 · `clap_host.rs` 3 028 · `main.rs` 3 024 · `theme.rs` 2 835 · `mixer.rs` 1 682 · `sequencer.rs` 1 278 · `project_files.rs` 1 264 · `transport.rs` 1 212 · `Cargo.lock` 5 567.

Pattern leads (not findings): 10 `unsafe` blocks (all `clap_host.rs` FFI/loading) · 4 `.lock()` (all `midi_in.rs`, none on the audio callback) · 497 `.unwrap()` · 42 `.expect(` · 0 `TODO/FIXME`. Limits: `MAX_TRACKS=16`, `MAX_RETURNS=4`, `MAX_PARAM_LANES=8`, `MAX_TRACK_EFFECTS=4`, notes unbounded (`model.rs:15-22`).

`metrics.ps1` output stops at "Cannot bind argument to parameter 'Path' because it is null" because its crate filter uses Windows `\` separators against Linux paths (`metrics.ps1:53,86,98`) — a skill-script portability bug, not a repo bug.
