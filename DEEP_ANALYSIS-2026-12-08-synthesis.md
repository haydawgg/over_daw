# OverDAW Deep Analysis — 10-Agent Synthesis — 2026-12-08

- **Mode / scope:** `full` (checklists 1–9) + `verify` of both prior audits. Ten independent subagents (A1 realtime/DSP, A2 timing, A3 CLAP/plugins, A4 recording/export, A5 persistence, A6 UI, A7 core/history, A8 arch/build/perf, A9 prior-audit verification, A10 fresh-eyes full) each analysed the whole tree through a lens; the parent re-verified every P1 below against source and ran the build gate.
- **Tree:** HEAD `9dbdb8e` ("Review fixes: contain status pill width…"), branch `polish/m3-ui-followups` per A9. Dirty exactly as found: untracked `.opencode/`, `DEEP_ANALYSIS-2026-12-08.md`, `DEEP_ANALYSIS-2026-12-08-codex.md`. `AUDIT_FINDINGS.md` does not exist in this tree — nothing here verifies it. Inventory: 87 files (excl. `.git/`/`target/`), ~49k lines incl. tests.
- **Parent-run gates (agents were barred from cargo — shared `target/`):** `cargo fmt --all -- --check` **pass**; `cargo clippy --workspace --all-targets --locked -- -D warnings` **pass**; `cargo test --workspace --locked` **215 passed, 1 ignored** (daw-core 56, daw-engine 80 + 1 ignored device test `audio_input.rs:465`, daw-plugins 12, daw-ui 67, overdaw-clap 0). Caveat: the first test run failed to compile against f8258ab-era APIs (`sidechain_track_id`, fade curves, 3-tuple `routing()`) from stale `target/` artifacts left by builds of the newer tree; after `cargo clean -p` on the five workspace crates the tree builds and tests green from its own sources. That is a local-cache artifact, not a repo defect — fresh CI runners are unaffected — but anyone switching between the `9dbdb8e` and `f8258ab` trees in one checkout should `cargo clean -p daw-core -p daw-engine` (or use separate target dirs) first.
- **Headline context (confirmed independently by A2, A3, A5, A8, A9, A10):** both prior `DEEP_ANALYSIS-2026-12-08*.md` files audit **`f8258ab`, 36+ commits ahead** of this checkout. Looped/warped clips, section ops, Note FX, Sampler/EQ/Limiter, Groups, EnvFollower, sidechain routing, Touch/Latch, stem export, take lanes and Save-Take-As **do not exist here**. Most prior P0/P1s are therefore **Obsolete at `9dbdb8e` (feature absent), not Done** — see the verdict table. Nothing was found Regressed relative to this branch.

## Executive summary

This is a coherent older branch: `daw-core` is dependency-pure, project/export writes are genuinely atomic, PDC and tempo math are single-counted and tested, and the first-party audio callback is alloc/lock-free (215 tests pass, clippy/fmt clean). The risks concentrate in lifecycles the atomic core doesn't cover: **an in-progress recording is invisible to every project guard and to undo, so ordinary clicks silently discard a take** (P1-1/P1-2, found by six agents independently); takes are RAM-only and written non-atomically (P1-3); one async edit path panics if the track is frozen mid-render (P1-4); loading a higher-ceiling project silently truncates it and marks the truncated result clean (P1-5); and the hardware panic/sustain path never correctly reaches CLAP instruments (P1-6). **Single most important next fix:** add `recording.session.is_some()` (with finish-or-discard) to `request_project_action`, the window-close guard, and `perform_undo`/`perform_redo`/`jump_history` — one predicate family, removes the only silent take-loss chain reachable by ordinary clicks.

Confidence key: **Verified** = parent re-read the cited code (all P1s, most P2s) · **Likely** = deterministic code path, needs a listen/run to confirm audibly · **Unknown** = needs device/manual pass. P3 items are agent-reported with parent spot-checks where noted.

---

## P1 findings

### P1-1 — Project guards don't know a recording is in progress; clean takes vanish silently
- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards only `is_dirty || gesture_in_progress`), `:325-340` (window-close: same + export), `:253` (`replace_project` sets `recording.session = None`), `:267-323` (`finish_save` never finishes the take; sets `gesture_in_progress = false` at `:308`).
- **Confidence:** Verified. **Agents:** A4, A5, A6, A7, A9, A10.
- **Reachable path:** Clean saved project → Record (audio/MIDI/count-in; take lives only in `RecordSession`, `recording.rs:32-48`, never marks dirty) → File ▸ New/Open/Demo, palette Open, dropped `.json`, or window X. No prompt; session dropped. On a dirty project the guard appears but its **Save** writes the pre-take project, then applies the action and drops the session anyway — every choice except Cancel loses the take.
- **Impact:** Unrecoverable loss of a just-performed take through the exact dialogs meant to protect unsaved work; no status message.
- **Fix:** Include `recording.session.is_some()` in both predicates; guard-Save must `finish_recording(true)` first through the existing before-clone/snapshot wrapper (`main.rs:1282-1294`); Discard explicitly cancels. Test: clean project + live session → New prompts and leaves session intact.

### P1-2 — Undo/redo/history-jump during recording unguarded; failed finish drops notes silently
- **Where:** `crates/daw-ui/src/main.rs:881-936` (no session check on any entry point; entry points at `keyboard_input.rs:132-135`, `command_palette.rs:233-234`, status bar, Edit ▸ History); loss at `recording.rs:452-476` (MIDI `add_clip` → `None` → `return false`, no status) and `:690-698` (audio: WAV written, `add_audio_clip` → `None` → `return false`, orphan WAV).
- **Confidence:** Verified. **Agents:** A4, A5, A7, A9, A10.
- **Reachable path:** Record → Ctrl+Z / palette Undo / History jump. Project swapped under the live session; target deleted/frozen/returned, or tempo changed (surviving sessions misplace notes against the new tempo map). Session was already consumed by `take()` at `recording.rs:392`.
- **Impact:** Silent loss of a finished take; orphan WAV. (Track *delete* via timeline is correctly blocked at `main.rs:2126-2129` — reuse that pattern.)
- **Fix:** Refuse undo/redo/jump while `session.is_some()` with a status; always set a status on finish-insert failure.

### P1-3 — Takes are RAM-only and written non-atomically; a failed write destroys the performance
- **Where:** `crates/daw-engine/src/audio_input.rs:388-407` (`WavWriter::create` directly on the final path, unbuffered per-sample writes); `crates/daw-ui/src/recording.rs:662-680` (racy `!exists()` scan → truncating create; on write error returns `false`, `samples` dropped, no retry), `:40-48` (`AudioTake.samples: Vec<f32>` — nothing reaches disk or recovery until Stop).
- **Confidence:** Verified. **Agents:** A1, A4, A5, A9, A10.
- **Reachable path:** Stop a take with disk full/quota/permissions changed, or crash/kill mid-write → truncated WAV at a plausible take name, performance gone. Crash *during* recording loses the RAM buffer entirely; recovery snapshots serialize only `Project` and only when dirty (`project_files.rs:379-391`), so they can never contain a take. Contrast clip edits, which stage via `TempPath` (`clip_process.rs:99-108`), and project/export saves, which stage-then-commit with `persist_noclobber` (`file_io.rs:29-37`).
- **Impact:** Lost performance precisely in the long-take/full-disk cases; long takes also grow RAM unbounded (~1.4 GB/hour stereo f32).
- **Fix:** Stage through `AtomicFile` with no-clobber commit + `BufWriter`; park failed PCM for retry; stream long takes to a staging WAV. Prove with fault injection: destination byte-identical after a forced failure.

### P1-4 — Clip processing panics if the track is frozen during the render
- **Where:** `crates/daw-ui/src/clip_process.rs:199-214` — staleness check `audio_clip(...)` passes for a frozen track (original clips are retained under `track.frozen`, `model.rs:516,582-588`), then `audio_clip_mut(...).expect("checked clip")` at `:214` returns `None` because `audio_clip_mut` filters frozen tracks (`model.rs:1666-1672`). Freeze is not blocked by a running clip-process job (no `clip_process` reference in `track_render.rs`).
- **Confidence:** Verified (static trace, parent-read). **Agent:** A5 (single-report, parent-confirmed mechanism).
- **Reachable path:** Reverse/Normalize/Pitch a long clip (worker runs seconds) → freeze its track → poll panics on the UI thread.
- **Impact:** Application crash; unsaved edits since last save/recovery lost.
- **Fix:** Treat `None` as stale (drop temp, count it) or block freeze while `clip_process.is_some()`. Test: freeze between request and poll.

### P1-5 — Load silently truncates project content, then marks the truncated result clean
- **Where:** `Project::sanitized` `crates/daw-core/src/model.rs:970-1196`: tracks truncated to `MAX_TRACKS` (`:971`), effects to 4 (`:1115-1119`), lanes to 8 (`:1138`), invalid CLAP configs dropped (`:1108-1118`), return clips/audio/frozen/instrument/sends cleared (`:1145-1153`), excess returns demoted *after* clearing (`:1155-1164`). `sanitized()` returns no report; `replace_project` records the result as the clean saved state (`project_files.rs:249-251`). `Project` has **no schema-version field** (`model.rs:829-850`).
- **Confidence:** Verified. **Agents:** A5 (P1), A10 (P2).
- **Reachable path:** Open a project saved by a higher-ceiling build (the sibling `f8258ab` line) or any foreign/hand-edited JSON over limits → content vanishes with no warning; next save makes it permanent. Unknown enum variants instead fail the whole load; unknown fields are silently dropped.
- **Impact:** Silent, permanent arrangement loss on a routine Open.
- **Fix:** `sanitized()` returns a drop report; surface counts in the Open status, mark loaded project dirty, add a `version` field (default 1, warn when newer than supported). Test: 17-track JSON loads with warning + dirty flag.

### P1-6 — Hardware All-Notes-Off / sustain never correctly reaches CLAP instruments; built-ins ignore CC64
- **Where:** `crates/daw-engine/src/graph.rs:1199-1212` (hardware `AllNotesOff`: synth damper + note-offs for still-held pitches only — no CC64=0/choke to the rack), contrast UI panic `graph.rs:1231-1234` → `queue_all_notes_off` (`clap_host.rs:1398-1418`, choke + CC64-up, MIDI-dialect only); CC64-down forwarded to the **armed** track only (`graph.rs:1179-1188`) while note-offs route to the originating track (`graph.rs:1170-1176`); built-in framework has no CC64 case (`daw-plugins/src/framework.rs:553-566`) while the built-in synth sustains (`synth.rs` damper).
- **Confidence:** Verified code; audible outcome Likely. **Agents:** A1, A3, A9 (residual), A10.
- **Reachable path:** Pedal-latched note in a third-party instrument → hardware CC120/CC123/System Reset (`midi_in.rs:58,82`) → latched voices ring until pedal-up. Arm-switch between note-on and pedal-down misroutes sustain. On FM Keys/Drums sustain simply does nothing.
- **Impact:** The emergency stop fails for exactly the stuck-note cases users panic about; mounting FM Keys breaks a working sustain workflow.
- **Fix:** On hardware All-Notes-Off, send per-instrument latched note-offs + CC64=0 *without* choke (sequencer notes must survive — cf. test intent `graph.rs:2479-2519`); broadcast CC64-down to tracks holding live notes; add a framework damper latch. Test: CC64 + key-up + hardware CC123 → silence, sequenced drone unaffected.

### P1-7 — Live third-party CLAP runs in-process on the audio thread; failures are silent and permanent
- **Where:** `crates/daw-engine/src/clap_host.rs:752` (unsafe in-process `PluginEntry::load`), `:1525-1545` (`ensure_processing_started`/`process()` on the callback via `graph.rs:991` ← `host.rs:279`); no `catch_unwind` anywhere in the workspace (parent grep: none); `start_failed` latched at `:1529`, never reset or surfaced; `log_issue_count` (`:493`) has no callers.
- **Confidence:** Verified mechanism; crash/hang likelihood depends on plug-ins. **Agents:** A1, A3, A9, A10. (Deferred-by-design in both prior audits; keep as known risk, not a regression.)
- **Reachable path:** Mount any external `.clap` → native `start_processing`/`process`/`stop_processing` execute on the CPAL thread. A segfault/hang kills or wedges the DAW; a panic unwinds through the callback. A *returned* start error leaves the slot silently dead until remount.
- **Impact:** One buggy plug-in can lose unsaved edits (recovery snapshot bounds, not prevents) or freeze playback.
- **Fix:** Interim: `catch_unwind` around process/start/stop → node silent + rack badge; surface `start_failed`/log counter; retry on reactivation. Long-term out-of-process hosting is a separate project (scan/export already isolate).

### P1-8 — Arrow keys on a focused slider also drive the editors
- **Where:** `crates/daw-ui/src/theme.rs:2148-2171` (slider consumes arrows only `has_focus()`); `crates/daw-ui/src/main.rs:2663-2671` (`key_pressed_once` scans raw `input.events`, ignoring consumption); `timeline.rs:2632-2634` / `piano_roll.rs:875-900` (owns-shortcuts gate is `clip_has_focus || !text_edit_focused()` — a focused slider sets neither); draw order inspector (`main.rs:1921`) → editors (`:2001`) → CLAP window (`:2496`).
- **Confidence:** Verified for timeline (raw-event scan bypasses consumption by construction); Likely for piano-roll/CLAP ordering. **Agent:** A6.
- **Reachable path:** Focus an inspector volume/pan slider → ArrowLeft/Right. Timeline: slider nudges **and** clip selection navigates (Alt+arrows moves the clip). CLAP Parameters window (drawn last): piano roll's consumed arrows transpose notes first; the focused plug-in slider appears dead.
- **Impact:** Accidental, easy-to-miss clip/note edits while keyboard-adjusting controls; violates checklist 7 explicitly.
- **Fix:** One consume-based dispatch rule (editor shortcuts require no non-editor widget to own egui focus); replace raw scans with consumed-key checks. Tests per surface: slider-focused + ArrowRight ⇒ value changed, selection unchanged.

---

## P2 findings

### P2-1 — Renders have no deadline; bounce/freeze also has no cancel
`plugin_worker.rs:175-186` launches renders with `timeout: None`; `render_track` (`:153-173`) also passes `cancel: None` — a plug-in hanging in `process()` wedges bounce/freeze forever (poll loop `main.rs:1310-1313`, job slot held `track_render.rs:90-93`) until app restart. Full-song export has manual Cancel (`project_files.rs:929-941`) but likewise no deadline, and neither render reports progress. Scan *does* have a 15 s launch deadline (`plugin_worker.rs:33,212`) — mirror it. **Verified.** (A1, A3, A4, A9, A10.)

### P2-2 — Export/truncation ignores plug-in-reported tail; freeze length includes the export tail
`PluginTail` is stored (`clap_host.rs:457,505`) and `tail_changed` set (`:635-647`) but never read; built-ins register no tail; export length is user `tail_secs` only, clamped 0–10 s (`export.rs:286-291,391`) — tails are cut mid-ring, and >10 s tails are uncapturable. Separately, freeze/bounce inherits the default 1.5 s tail in its clip length (`track_render.rs:115-122,193-218`): A2's numeric example — 8.0 s song @120 BPM freezes to 9.5 s / 18,240 ticks (+0.75 bar), and every later FullSong export ends 1.5 s late. **Verified** (A2, A4, A9, A10; parent re-read tail grep + freeze config).

### P2-3 — Audio callback drains command/MIDI/CLAP queues unbounded (no per-callback budget)
`graph.rs:1149,1218,1416` — all three rings (512) drain `while pop().is_ok()` while producers keep feeding; UI pending backlogs are also unbounded (`engine_commands.rs:10,71`). Worst offenders per drain: `SwapPreparedSequence`, `SetNode` mounts. Dropouts under UI floods (slider/tempo drags at 60 fps) with no starvation protection. **Verified mechanism; deadline impact Unknown/unmeasured.** (A1, A8, A9, A10.)

### P2-4 — CLAP event/held-note caps drop notes and automation silently; dropped params stick
256-event buffer and 64 held-seq slots (`clap_host.rs:42,1301-1306`): note-ons vanish when full; `push_param_event` failure is discarded (`:1284-1291`) while `graph.rs:438-448` marks the param "sent" *before* queuing, so a dropped automation value sticks until it changes again; note-off overflow at a saturated buffer escalates to `queue_all_notes_off`, which (when saturated) clears all pending events incl. params (`:1339-1342,1403-1408`). No drop telemetry on this path. **Verified mechanism; audibility Likely under dense playing.** (A1, A10.)

### P2-5 — Count-in clicks ignore tempo changes ahead of the playhead
`metronome.rs:83-92,145-166` schedules clicks every fixed `beat_samples` from current BPM; caller passes only `sequencer.bpm()` (`graph.rs:1255-1259`). Playback clicks correctly use per-beat `tick_to_sample` (`metronome.rs:176-187`). A2's example: tempo point inside the count-in span puts every click after beat 1 at the wrong sample. **Verified** (A2; parent re-read caller + metronome).

### P2-6 — SMF import/export drops meter, controllers, pitch-bend and channel identity
`midi.rs:90-137` retains only Tempo/TrackName/NoteOn/Off — `TimeSignature`, CC (incl. sustain), bend, program change fall to `_ => {}`; notes lose channel (parsed per-channel, pooled after); export writes project meter (`midi.rs:193-209`) so round-trips lose it; tempo adopted only into a note-less, tempo-point-less project (`model.rs:1556-1564`), yet clip length is rounded against the *existing* meter (`model.rs:1566-1577`) — a 3/4 file (2,880 ticks) into 4/4 becomes a 3,840-tick clip. First-tempo-after-tick-0 files get base 120 BPM (`midi.rs:169-171`). **Verified.** (A2, A5, A9, A10.)

### P2-7 — Truncated/corrupt audio decodes as a silent prefix
`audio_file.rs:129-138`: packet `DecodeError` → `continue`, `IoError` → `break`, then any non-empty prefix returns `Ok` (`:212-222`) with no truncation flag — a damaged MP3/FLAC imports as a shorter clip, no MissingMedia/status. **Verified.** (A4, A5, A9, A10.)

### P2-8 — No aggregate memory bound for decoded media or takes
Per-clip cap is 512 MiB (`audio_file.rs:150-155`), but `AudioBufferCache` (`:286-290`) prunes only by project reference (`retain_project_media`, `:377-395`) — N referenced files × up to 512 MiB each, plus a second stretched copy per follow-tempo clip, plus RAM-only takes (P1-3) and a ~2× copy peak at take finish (`recording_to_decoded` while interleaved samples are alive, `audio_input.rs:350-364` per A1). **Verified statically; OOM threshold Likely.** (A1, A4, A5, A8, A10.) Parent note: A8 rated this P1; consensus of the other four is P2 — retained as P2.

### P2-9 — Multi-port CLAP plug-ins are silently misrouted (no sidechain; only port 0 fed/read)
`clap_host.rs:1608-1635` collects only channel counts, discarding `IS_MAIN`/flags; `:1489-1495` fills only input port 0 (others stay zero forever); `:1552-1564` reads only output port 0. A stereo compressor declaring a sidechain input, or a plug-in whose main output isn't port 0, loads and silently does the wrong thing — no warning. Adjudication: A3 rates P1; A9/A10 treated "no sidechain" as feature-absent. Synthesis: **P2** — there is no sidechain feature to break, but the silent zero-feed of declared ports is a real defect; at minimum warn/refuse or select by `IS_MAIN`. (Parent re-read port code; `grep -ri sidechain` = 0 hits.)

### P2-10 — Latency change forces live restart (audible dropout) and aborts export generically
Latency read once at activation (`clap_host.rs:1177-1184`), immutable per node (`:1258-1264`); a change folds into a full deactivate/reactivate (`clap_sync.rs:82-115`, DSP state resets) and in export makes `poll_offline_plugins` return `ExportError::LatencyChanged` (`export.rs:403`) naming no plug-in. **Verified** (A3; parent grepped both sites).

### P2-11 — Built-in kernel parameter handling: tick-0 stale params, unsmoothed steps
Drums `trigger` reads cached `self.params` (`drums.rs:149-151`) refreshed only inside `render` (`:340`), but the framework dispatches events before rendering the segment (`framework.rs:436-481`) — first hit after load/preset/automation boundary uses previous/default decay/tune. Several parameters step raw per 256-frame chunk (Drums Level/Drive, Delay Feedback/Tone, Reverb Size/Damping, Chorus Rate/Feedback — `drums.rs:340-355`, `delay.rs:84-90`, `reverb.rs:134-135`, `chorus.rs:84-86`): zipper noise under automation; the compressor's smoothed reduction (`compressor.rs:85-92`) is the done-right counterexample. **Verified mechanism (parent re-read drums/framework); audibility Likely.** (A3.)

### P2-12 — Floating plug-in editors never receive a scale factor
Host code never calls `gui.set_scale` (only a test mock implements it, `clap_host.rs:2311`); `request_resize` is an acknowledged no-op (`:535-538`). Third-party editors on 125–150% displays default to scale 1.0 — tiny/blurry/clipped. **Verified absence; visual severity Unknown** (needs DPI pass). (A3.)

### P2-13 — Hand-editing an automated CLAP parameter fights its Read lane (no Off switch)
Edit path sends `SetParam` and never touches the lane (`clap_ui.rs:727-746`); engine `SetParam` → `forget_sent_params` with the comment "the lane wins again" (`graph.rs:1461-1466`), re-queued next automation pass. No UI code sets `enabled = false` on manual edit (parent grep). While stopped the edit sticks (sent-cache suppresses resend); while playing the slider snaps back. **Verified mechanism; audible fight Likely.** (A7, A9.)

### P2-14 — CLAP state lifecycle gaps: redo asymmetry, stateless plug-ins, silent save failures, export abort
Four related seams, all parent-verified: (a) `perform_undo` snapshots live state first (`main.rs:883`), `perform_redo`/`jump_history` (positive) do not — Undo → tweak in native GUI → Redo loses the tweak. (b) Plug-ins without the CLAP `state` extension: `save_state` returns `Ok(empty)` (`clap_host.rs:850-863`), config stores only the blob (`model.rs:453-467`) — params neither persist nor undo, silently (A7). (c) `snapshot_clap_states_into_project` ignores `save_state` errors (`clap_sync.rs:146-148`, `let Ok(blob)`) — Save reports success with stale blobs (A5). (d) Conversely an incompatible blob fails the whole mount (`clap_host.rs:816-820`) and aborts WAV export (`export.rs:349-364`) instead of falling back to defaults with a warning (A5). A10's related Likely item — the param-drag undo point may capture a post-first-frame value (`clap_ui.rs:727-732`) — remains **Likely/Unconfirmed** (async timing).

### P2-15 — Saving mid-gesture orphans the history gesture
`finish_save` clears the app flag `gesture_in_progress = false` (`project_files.rs:308`) without `history.end_gesture(...)`; `UndoHistory::gesture_start` stays `Some(pre-drag)` (`history.rs:59-114`). The drag's release then records as a discrete edit against a near-final `frame_before` (effectively un-undoable), and the *next* gesture inherits the stale start (`begin_gesture` ignores new starts while one is active, `history.rs:76-80`), swallowing intervening edits into one mislabelled step. Media/track-render/clip-process paths end the gesture first — `finish_save` is the outlier. **Verified logic trace.** (A7.)

### P2-16 — Escape has no innermost-first routing, and cannot cancel a recording
`keyboard_input.rs:68-70` sets `panic_all` unconditionally (after `blocks_editor_keys()`, which covers dialogs/pickers but not egui menus/popovers — `project_files.rs:62-73`, parent-read). Consequences: Escape with a context menu open closes it *and* panics all notes; Escape mid-piano-erase keeps already-erased notes (drag state cancelled, mutations stay — `recording.rs:823-828`, `piano_roll.rs:250-275`); timeline drags aren't cancelled at all (`timeline.rs:2032-2057`); Escape during recording/count-in does nothing to the session — parent grep confirms **no `finish_recording(_, false)` caller exists**, so there is no discard-take gesture (and held computer-key notes can close with inflated lengths). **Verified mechanisms; feel Unknown.** (A4, A6, A10; A6 rated P1, synthesis P2 — edits are undoable, no data loss.)

### P2-17 — Stale `EditorFocus::Mixer` after project replace / async import kills editor shortcuts
`replace_project` sets `bottom_tab = PianoRoll` but never touches `editor_focus` (`project_files.rs:263`); the in-frame fix-up (`main.rs:2006-2012`) only fires on tab change *between frames*, which already happened during the previous frame's workflow draw — so it never fires. Delete/arrows/Copy/Paste dead in both editors until a pane is clicked. Media-import completion (`media.rs:257`) has the sibling path. **Verified trace.** (A6, A9, A10.)

### P2-18 — Project file identity: CWD shadowing, bundle relativisation, unidentified recovery
`resolve_project_paths` (`project_files.rs:1122-1151`): project-relative missing + same relative path under CWD ⇒ CWD file wins and is absolutised into the project (wrong audio, then saved). Save relativises CLAP `bundle_path` under the project folder (`finish_save`, parent-read `:278-298`) but the load trust gate requires bundles inside CLAP search paths (`clap_host.rs:742-751`) — reopened project silently fails to mount that plug-in. Relativisation is lexical `strip_prefix`, so symlinked project folders silently persist absolute paths. Recovery dialog (`project_files.rs:545-575`) shows neither origin path nor snapshot time (snapshot struct stores `origin` only, `:100-104`, no timestamp) though newest-across-all-projects wins (`:148-184`) — wrong-project recovery risk. **Verified.** (A4, A6, A10, A5.)

### P2-19 — Unbounded/unclamped trust boundaries: file sizes, clipboard paste, tick arithmetic
Whole-file reads with no size cap: project (`model.rs:1222-1226`), SMF (`midi.rs:180-183`), recovery (`project_files.rs:581-583`). Clipboard decode is raw `serde_json::from_str` (`clipboard.rs:52-55`); `paste_clips` pushes clips raw — pitch/velocity/duration/`length_ticks` unclamped, bypassing `sanitized()` (`:224,232`) — and `(top + entry.track_offset)` can overflow (`:209`); `paste_notes` extension `end.div_ceil(bar) * bar` overflows near `u64::MAX` (`:356`; same pattern `model.rs:1576-1577`, `piano_roll.rs:1403-1404`). Debug panic / release wrap on crafted paste/import; oversized files freeze/OOM the UI before validation. **Verified static arithmetic; reachability needs crafted input.** (A5, A7.)

### P2-20 — Per-frame whole-project work defeats the CoW design (inspector clone, drag recompiles, label diffs)
(a) Inspector rack: `track_mut()` (`clap_ui.rs:92`) → `clap_effects.drain(..)` (`:138`) → put-back (`:395-397`) every frame the inspector is visible; `DerefMut` is `Arc::make_mut` (`shared.rs:54-58`), so whenever the track is shared (virtually always — `frame_before` clone `main.rs:1383-1387`, history, saved) the whole `Track` deep-clones per frame. (b) Piano-roll drags set `sequence_dirty` per frame (`piano_roll.rs:1811,1828,1890`) → `sync_sequence_to_engine` recompiles+sorts the entire project (`model.rs:2058-2146`, `main.rs:717-720`); fade drags similarly rebuild the audio schedule per frame (`timeline.rs:2139`, `media.rs:127-130`); tempo drags rebuild via `sync_audio_clips_to_engine` (`main.rs:1879-1883`). (c) `undo_labels`/`redo_labels` rebuilt twice per frame (`main.rs:1611-1640`, `history.rs:119-148`) — up to 100 deep `describe_change` diffs + 100 String allocs/frame even idle. **Verified mechanisms (parent re-read a+b-loop and c); magnitudes Likely (unmeasured).** (A8, A10; A7 for labels.)

### P2-21 — Plug-in scan duplicates built-ins and is sequential/uncancellable
`plugin_worker.rs:188-220`: seeds `builtin_clap_plugins()`, then appends every scanned entry with no ID dedup (host dedup is per `(path,id)`, `clap_host.rs:351`). Installing `OverDAW.clap` (the repo's own scripts) into a default search path duplicates every `org.overdaw.*` entry, and choosing the disk copy bakes a non-portable absolute path into the project. Scan is strictly sequential at up to 15 s/bundle with no cancel. **Verified.** (A3, A8, A9.)

### P2-22 — CI never compiles declared backends, macOS, or the standalone bundle; named modules have zero tests
`.github/workflows/ci.yml:17,30-32`: Ubuntu+Windows, default features only — `asio/jack/pipewire/realtime*` (`daw-engine/Cargo.toml:8-13`), macOS code, and the `overdaw-clap` release bundle are never built, so advertised configs can break under green CI. Test inventory (parent-run counts: core 56, engine 80+1 ignored, plugins 12, ui 67): zero tests in `host.rs`, `plugin_worker.rs`, `media.rs`, `clap_sync.rs`, `audio_settings.rs`, `keyboard_input.rs`, `status_bar.rs`, `tempo_lane.rs`, `track_inspector.rs`, `overdaw-clap/lib.rs`; `recording.rs` has only 2 pure-helper tests. Each gap pairs with a failure above (worker timeout, stale-session media, restart state, host format selection). **Verified.** (A3, A6, A8.)

### P2-23 — Installer/build scripts can destroy a working install; exit codes unchecked
`install-free-clap-plugins.ps1:77-78` deletes the destination bundle *before* copying the replacement; `:92` never checks installer exit codes; no checksums on downloaded GitHub assets. `build-overdaw-clap.sh:11-14` / `.ps1:13` hardcode `target/release` (breaks under `CARGO_TARGET_DIR`) and overwrite the installed `.clap` in place. **Verified by reading (all agents concur on lines).** (A3, A4, A5, A8, A9.)

### P2-24 — Audio-backend switch never invalidates the input-device list
`inputs_listed` latch (`audio_settings.rs:112-116`) is set once and never reset (parent grep: decl/init/set only — `start_audio_device` refreshes outputs at `main.rs:658` but not inputs). After a backend switch the dropdown shows the old backend's devices; selecting one fails with only a transient status. Restart-to-fix. **Verified.** (A4, A6; A9 P3.)

---

## P3 backlog (grouped; agent-reported, spot-checked where noted)

**DSP/plugin edges:** Chorus never sanitizes input and recirculates it unclamped (`chorus.rs:95-99`, parent-read) and Compressor integrates `reduction` to permanent NaN on one non-finite sample (`compressor.rs:83-95`, parent-read) — rated P3 in synthesis (A1/A10 said P2): in-app ingress is narrow (decode clamps ±16 `audio_file.rs:226-232`, capture clamps ±1, node outputs sanitized `clap_host.rs:1555-1562`; Delay *does* sanitize+clamp `delay.rs:106-111`, correcting A10) but a standalone `.clap` in a foreign host has no such guard. Plugin `Svf` has no denormal flush (`dsp.rs:91-102`); FmKeys same-pitch overlap releases both voices via key-only retrigger (`keys.rs:84-91,141-159`, A1); synth phase grows unbounded at extreme rate/pitch (A1, Unknown reachability); compressor makeup +24 dB no ceiling, chorus buffer unclamped vs Delay's ±4 (A1); pitch-bend ±4 synth vs ±2 CLAP (A3); unsmoothed-param neighbours in P2-11. Host sends unclamped param values to plug-ins (`clap_host.rs:1271-1291`, A3), and automation lane ranges go stale after a plug-in rescan (A1/A3). Metronome click transient on latency change (A3). Frozen-track mute/solo/sends affordances inconsistent — mixer locks sends on a false premise while the engine still feeds returns (`mixer.rs:633-635` vs `graph.rs:744-753`, A3), header A-toggle inserts undrawn lane state on frozen tracks (A6).

**Timing/edges (A2, numeric):** no triplet grid or swing anywhere (`time.rs:112-149`); snap inconsistency — creation floors (`piano_roll.rs:1713,1771`), move/quantize rounds (`:1331,1856-1859`), clicked tick 359 → note at 240 vs quantize → 360; `Sequencer::set_bpm` silently no-ops on non-constant maps (`sequencer.rs:126-136`, also A10); `tick_delayed_by` returns loop-end tick at exactly-one-loop delay (`sequencer.rs:344-363`, A2 only); hand-edited extreme ticks unclamped on load (A2, Likely display-only).

**UI/history nits:** six divergent rename implementations — Inspector Escape *commits* (`track_inspector.rs:151-168`) vs cancel elsewhere (A6); advertised Ctrl+Shift+D dead outside Timeline, three different Ctrl+T behaviours, palette "Toggle volume automation" flips `enabled` without revealing the lane (A6); CLAP `param_filter` survives editor close, no double-click param reset (A6/A3); View ▸ Track Inspector checkbox binds the compact-dead flag (A6); Mixer clip-light row shifts strips (A6); `pane_focus_frame` is a documented no-op stub (A6); clearing/deleting automation points leaves the lane Read-enabled with zero points (A7, also A10); `describe_change` mislabels compound edits (A7, also A9); value-box typing = one undo step per keystroke on some surfaces (A7); undo restores `next_id` so IDs are reused (A7; A9 notes the codex exhaustion aside is overstated — saturation at `u64::MAX`, `model.rs:1229`); history retains 100 snapshots with no byte budget (A7); Reverse doesn't swap fades (`clip_process.rs:210-218`, A7); auto-arm on record-start is unrecorded/undirtied (A7/A6); `AutoParam::Plugin(i)` index-based lane-view drift (A3).

**File/format hygiene:** no directory fsync after atomic rename (`file_io.rs:29-37`, A4/A5 — parent-read); `AtomicFile` staging persists 0600 perms (A5); export consent captured at pick time vs path adjusted later (A4/A5); MissingMedia error state reset by any settings tweak (A4); single media-loader thread wedges on FIFO/special files, failed decodes never revalidated until relink (A5); corrupt `settings.json` silently overwritten by autosave (A5); recovery-lock TOCTOU (A5); rendered WAVs never garbage-collected (A4/A5/A7); SMF export truncations (non-power-of-two denominator → /1, delta > u28 truncated, `midi.rs:194,218`, A5); history-label ordering (A9).

**Build/architecture:** `clack-extensions` not workspace-pinned in daw-plugins (`Cargo.toml:10` repeats `version="0.2"` vs root `:29`, parent-read — latent type-split on a future bump); `metrics.ps1` Windows-only backslash paths (`:37,53,66,86,98`); UI coupled to engine internals via `pub mod` with no facade re-exports (`daw-engine/src/lib.rs:5-17`, A8 — boundary otherwise holds: daw-core deps are serde/midly/tempfile/same-file only, zero `daw_plugins` refs in UI); god-files with named mechanisms — `timeline.rs` `ui()` monolith + per-lane hit rescans, `piano_roll.rs` per-frame all-notes paint + ghost scan-all + linear `contains` in loops, `main.rs` ~80-field `DawApp` (A8; sequence any split last); `assert_no_alloc` gaps: Compressor::render, StereoSvf/StereoDelay process, Metronome count-in, MonitorFeed, automation-active path, Sequencer directly, integer-format CPAL conversion (A1; 25 `assert_no_alloc` sites workspace-wide, parent-counted).

---

## Prior-audit verdicts (both `DEEP_ANALYSIS-2026-12-08*.md`, audited `f8258ab`)

| Prior claim group | Verdict at `9dbdb8e` |
|---|---|
| Looped-clip retime collapse, section ops destroy loops, loop-expansion OOM on open, warped splits, Note-FX identity leaks, Sampler, Groups/EnvFollower/sidechain (mechanism), return stems, Touch/Latch, master-FX removal, Save-Take-As overwrite (codex P0), preview race, slice-to-sampler | **Obsolete** — features/files absent here (six agents' greps clean). Correct about `f8258ab`, inapplicable to this tree. |
| Guard-Save / undo-during-recording take loss | **Still open (worse/different mechanism)** — P1-1/P1-2 above. Prior "Done" for undo-during-record at f8258ab does not hold here. |
| Hardware panic leaves CLAP sustaining (CC64) | **Still open** (generalized) — P1-6. The specific f8258ab "framework damper latch" mechanism is absent here (no damper at all). |
| In-process live CLAP isolation | **Still open** — P1-7 (deferred-by-design in both audits). |
| CC64-down armed-only | **Still open** — `graph.rs:1179-1188`. |
| RT drain budget, PluginTail ignored, SMF meter/CC loss, truncated decode, unbounded cache/takes, scan duplicates built-ins, CI backend/macOS blind spots, installer staging, `clack-extensions` pin, `metrics.ps1` Linux, history labels | **Still open** — P2-1…P2-8, P2-21…P2-23, P3. |
| Chase O(n²) scans | **Done/mitigated here** — indexed chase (`intervals.rs`, `sequencer.rs:570-575`); UI always sends prepared sequences. Legacy swap commands remain as latent public-API hazards (A1, unreachable from UI). |
| Mixer frozen-rack interactivity; slot-0 modulator remap; non-recordable auto-arm; inactive-take relink | **Done (equivalents)** — inspector short-circuits frozen tracks and snapshots before chain edits (`clap_ui.rs:404-405`); swaps drop slot-0 lanes (`track_inspector.rs:390`); Return/Frozen rejected before session creation (`recording.rs:304`); relink rewrites all referencing clips (`media.rs:270`). |
| "379/380 tests green", orchestrator "Real-time Healthy", codex persisted-ID exhaustion severity | **Wrong/overstated for this tree** — parent-run: 215 passed + 1 ignored here. Codex's "At risk" on the RT thread is the accurate call (P2-3/P1-7). ID saturation needs ~2⁶⁴ allocations (P3 at most). |
| Regressed items | **None found** on this branch. |

## Subsystem health (synthesis)

| Area | Verdict | Basis |
|---|---|---|
| Real-time thread & engine | **At risk** | First-party callback verified alloc/lock-free; unbounded drains (P2-3) + in-process plug-ins (P1-7) |
| Timing & tempo | **Healthy** (edges) | Core conversions/boundaries tested (A2 replica: 0 round-trip mismatches / 300 random maps); count-in (P2-5), freeze tail (P2-2) |
| CLAP & built-ins / PDC | **At risk** | PDC single-counted + numeric tests; pedal (P1-6), isolation (P1-7), tail (P2-2), ports (P2-9), latency (P2-10) |
| Recording, export & file safety | **At risk** | Atomic project/export core sound; take lifecycle (P1-1…P1-3) and render watchdog (P2-1) are the gaps |
| Persistence & formats | **At risk** | Sanitized load + atomic writes hold; silent truncation (P1-5), SMF (P2-6), partial decode (P2-7), unbounded inputs (P2-19) |
| DSP correctness | **Healthy in-app** | Finite/clamp discipline on engine paths; chorus/compressor permanence is P3 with narrow in-app ingress |
| UI focus, shortcuts & DPI | **At risk** | Slider arrows (P1-8), Escape (P2-16), stale focus (P2-17); HEAD dialog-height fixes verified present; DPI feel Unknown |
| Undo / clipboard / automation | **At risk** | CoW snapshot core sound; recording guards (P1-2), save-mid-gesture (P2-15), lane fight (P2-13), redo/stateless (P2-14) |
| Perf & scalability | **At risk** | Per-frame whole-project work (P2-20), unbounded cache/takes (P2-8); `MAX_TRACKS=16` caps tracks, notes unbounded |
| Tests & CI | **At risk** | Parent-run 215 pass + clippy/fmt clean; CI feature/macOS/bundle blind spots (P2-22), zero-test modules named there |

## Coverage (honest per-agent account — the "read every file" brief)

All ten agents inventoried the same 87 files. Depth varied by lens and is recorded here rather than papered over: **A2, A4, A5, A8, A10** claim every text file read in full (A10: 82 full + lock skim + 4 binary-noted; A5: 82+1+4; A4: 79+1+4 with the balance in the skill/read set; A8/A2 list all sources full). **A9** read all source full *except* `timeline.rs`/`piano_roll.rs`/`theme.rs` targeted regions. **A3**: 71 full + 9 partial (incl. `model.rs`, `main.rs` sections). **A6**: all 26 `daw-ui` files full; non-UI crates skimmed (headers/signatures/test inventory). **A1**: engine/core/plugins full; `main.rs` partial, `timeline/piano_roll/theme` inventory-only. **A7**: daw-core + undo consumers full/traced; several UI files traced (mutation paths) rather than line-read. Every agent skimmed `Cargo.lock` structurally (529 packages) and noted the four `.ttf` binaries by size only — nobody decoded font glyphs or semantically audited the lockfile. Collectively, every file was read in full by at least two agents; the parent additionally re-read the cited regions for all P1s and most P2s above. `metrics.ps1` was read but not executed by anyone (Windows-oriented; fails on Linux per P3).

## Not checked

- No listening/manual/device/DPI pass by any agent or the parent: pedal/count-in/zipper audibility, callback deadlines, plug-in GUI scale feel, 125–150% DPI and small-window layouts, and all ear-verification items remain **Unknown** until played.
- Feature-gated builds (`asio/jack/pipewire/realtime*`), macOS and Windows binaries: inventoried/read, not compiled (CI gap is P2-22). `cargo audit`/dependency-vulnerability verdict: not run.
- No fuzzing (project JSON, SMF, clipboard, audio decode); no crash/disk-full fault injection (P1-3/P1-4 are static traces); no frame-time/callback profiling (P2-3/P2-20 magnitudes unmeasured); no third-party plug-in behaviour testing (hang/panic/latch are code-path verdicts).
- `.ttf` contents and `Cargo.lock` semantics (structure/versions only, all agents).
- `AUDIT_FINDINGS.md`: absent from this tree — not verified (the verdict table covers the two `DEEP_ANALYSIS-2026-12-08*.md` files only).

## Recommended sequencing

1. **Recording guards** (P1-1 + P1-2): one predicate family in `request_project_action`, close poll, `perform_undo/redo/jump_history`; guard-Save finishes the take. Smallest diff, removes the only silent-loss-by-click chain.
2. **Hardware panic broadcast** (P1-6): latched-note release + CC64=0 without choke on `LiveMidiEvent::AllNotesOff`; framework damper.
3. **Clip-process freeze guard** (P1-4) and **load drop-report + dirty-on-truncate** (P1-5): small, contained.
4. **Take staging** (P1-3): `AtomicFile` for `write_stereo_wav` + parked-take retry; streaming follows if long-take work is scheduled.
5. **Slider-arrow dispatch** (P1-8) and **Escape routing** (P2-16): one consume-based key dispatcher fixes both classes; retire `key_pressed_once` raw scans.
6. Then the P2 engineering backlog in checklist order (watchdogs P2-1, drains P2-3, tail P2-2, memory budgets P2-8), with CI feature jobs (P2-22) landed early so the fixes can be gated.
