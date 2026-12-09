# OverDAW Deep Analysis — 2026-12-08

- **Mode / scope:** `full` — all five crates + scripts + CI, checklists 1–9. Five parallel read-only subsystem dives; every P1 below personally re-verified against HEAD before inclusion.
- **Tree:** `3731e26` "Fixup 4: post-b0d9887 review pass (17 High/Medium findings)"; `git status` clean.
- **Commands run (this pass, personally):** `cargo fmt --all -- --check` → exit 0 · `cargo clippy --workspace --all-targets -- -D warnings` → exit 0 · `cargo test --workspace` → exit 0 (**341 passed, 1 ignored**: daw-core 79, daw-engine 125, daw-plugins 22, daw-ui 115). Identical to CI (`.github/workflows/ci.yml:30-32`).
- **Fix outcome (same day, uncommitted working tree):** P1‑1…P1‑4 and the two UI P2s (Trim/Width sliders, `replace_project` focus) implemented in `daw-ui` only, with 8 regression tests (`daw-ui` 115→123). Post-fix `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test --workspace` all exit 0 (**349 passed, 1 ignored**). Everything else below remains open as written.
- **Metrics:** `scripts/metrics.ps1` output appended at the end (67k LOC; counts are leads, each traced below).

## Executive summary

Overall health is **good and measurably better than the previous audit**: no P0s remain anywhere — the entire Fixup 1–3 backlog (crashes & data loss, DSP/PDC/RT hardening, polish) and the Fixup 4 review pass hold up under re-reading, with fmt/clippy/tests fully green. The real-time thread is genuinely allocation/lock/log-free on traced paths, timing math is exact, and PDC core compensation is correct. The remaining risk concentrates in **recording-session guards**: three new P1s let a live take be silently dropped by the project-action guard (P1‑1), overwritten as a parked take (P1‑2), or destroyed by an unguarded undo mid-take (P1‑3) — all reachable through normal UI actions on a clean project. Next priority after those: edited CLAP parameters do not reliably reach the engine's automation state (P1‑4), and live third-party CLAP still runs in-process with no failure isolation (P1‑5, known deferred epic). Everything else is P2 correctness edges (sidechain timing/routing, plugin tails, param rescan, unbounded caches/decodes) and a long, mostly-carried-over P3 backlog.

**No P0 findings.**

## Findings

Ordered P0 → P3. Severity: **P0** data loss/crash/RT violation · **P1** wrong audio/timing/recording behaviour or lost edits · **P2** confusing UX, perf cliff, untested risky area · **P3** polish/tech-debt (grouped).

### P1 — Commit or protect the active take in the project-action guard's Save/Discard choices

- **Where:** `crates/daw-ui/src/project_files.rs:758-774` (guard choices), `:414-415` (`finish_save` applies pending action), `:332-333` (`replace_project` clears session), `crates/daw-ui/src/recording.rs:629-642` (audio lands only via `finish_recording(commit=true)`)
- **Confidence:** Verified — read the full chain this pass.
- **Reachable path:** Clean project → start recording → File ▸ New (or window Close) → guard dialog (`request_project_action:268-280`, correctly triggered by `session.is_some()`) → **Save**: `finish_save` saves the project *without* the uncommitted take, then applies the action and `replace_project` drops the session and its samples → take gone despite choosing Save. **Don't Save** (`:759-763`) applies directly, same loss. Compounding: parked take + active take + clean project → **Discard Take Only** (`:770-774`) auto-applies the pending action because `!is_dirty`, ignoring the active session.
- **Impact:** A performed audio/MIDI take is silently lost on the exact dialog meant to protect it.
- **Fix direction:** While `session.is_some()`, Save/Discard must first `finish_recording(commit)` the take (or offer an explicit "Finish take & continue / Discard active take" choice); Discard Take Only must not apply the action while a session is active. Proof: session in `Recording` with samples, pending `New`, drive the Save choice — assert the take is committed as a clip before `replace_project`, or the session survives.

### P1 — Block recording while a failed take is parked; never overwrite it silently

- **Where:** `crates/daw-ui/src/recording.rs:1133-1141` (unconditional `unsaved_take = Some(...)`), `:477-539` (`start_recording` never checks `unsaved_take`)
- **Confidence:** Verified — `unsaved_take` assignment grep is exhaustive over the file; no start guard exists.
- **Reachable path:** Take A fails to save (disk full/blocked dir) and parks → user records take B without discarding A (banner is non-modal, Record still works) → B also fails → A is replaced with no hint.
- **Impact:** The first performed take is silently lost.
- **Fix direction:** Refuse `start_recording` while `unsaved_take.is_some()` with a status ("Retry/save/discard the unsaved take first"), and/or park into a list. Proof: park A, fail B, assert A is still parked with identical content.

### P1 — Guard undo/redo/history-jump during recording

- **Where:** `crates/daw-ui/src/main.rs:1075-1099` (`perform_undo`/`perform_redo`), `:1102-1130` (`jump_history`), reached via `crates/daw-ui/src/keyboard_input.rs:173-177` and `crates/daw-ui/src/command_palette.rs:282-283`
- **Confidence:** Verified — read all three functions; none checks `recording.session`.
- **Reachable path:** Make an edit → record on it → Ctrl+Z / palette Undo mid-take → `self.project` is replaced under the live session. MIDI finish: `add_clip` returns `None` (`recording.rs:685-690`) and the take returns `false` with no status — notes lost. Audio finish: WAV commits first (`recording.rs:1205-1214`), then `add_audio_clip` fails → orphaned WAV + parked take; every retry writes another orphan. Inconsistent with the existing delete-track/seek/track-render recording guards (`main.rs:2418-2422`, `track_render.rs:94-102`).
- **Impact:** Silent take loss (MIDI), orphaned WAVs and misplaced takes (audio).
- **Fix direction:** Early-return in `perform_undo`/`perform_redo`/`jump_history` when `recording.session.is_some()` with a "Finish recording first" status. Proof: session active + history snapshot → undo leaves project and session untouched.

### P1 — Push hand-edit lane-state to the engine: floating editor never re-syncs the sequence, Devices tab never switches the lane off (and keyboard edits are unundoable)

- **Where:** `crates/daw-ui/src/clap_ui.rs:1052-1096` (lane Off in project + `SetParam`, no `sync_sequence_to_engine`), drawn at `crates/daw-ui/src/main.rs:2824` after the frame's sync points (`:2629-2650`); `crates/daw-ui/src/device_chain.rs:263-280` (snapshot/send, no lane-Off), `:819-837` (compact sliders: `param_held` only from `dragged()` at `:832`)
- **Confidence:** Verified — read both edit blocks, the `main.rs` draw order, and confirmed via grep that the only `sync_sequence_to_engine` calls in `clap_ui.rs` are the bypass (`:1008`) and lane-add (`:1033`) paths.
- **Reachable path:** Playing with a Read param lane, drag or arrow-key that parameter in Parameters… or the Devices tab. The engine's compiled sequence still holds the lane Read (lanes drop only at compile time, `crates/daw-core/src/model.rs:4421-4433`), so automation overrides the hand edit within a chunk — snap-back/fight — even though the UI badge shows Off; the `SetParam` drain even re-arms the sent-cache (`crates/daw-engine/src/graph.rs:2503-2504`). Devices-tab extras: keyboard edits record **no** undo snapshot (the `:263` gate requires `param_held`, which arrows never set), and no Touch/Latch write is queued from this surface at all (only `clap_ui.rs:915-926`/inspector/mixer queue `auto_write_request`).
- **Impact:** Hand edits to automated parameters appear broken on both surfaces; Devices keyboard edits are unundoable (Undo pops an unrelated step); Touch/Latch writing silently does nothing from Devices.
- **Fix direction:** In the floating editor, call `sync_sequence_to_engine()` when `switched_off` is true. In `draw_device_chain`, mirror `clap_ui.rs:1052-1097`: snapshot when `param_held || !edited_params.is_empty()`, switch the lane Off unless writing, queue the `AutoLaneKind::Param` write. Proof: engine-level test — Read lane engaged, hand-edit via each surface, render ≥2 chunks, assert the plug-in keeps the hand value and the engine snapshot excludes the lane; arrow-step a compact slider with a Read lane → lane Off, one undo restores value+Read.

### P1 — Isolate live third-party CLAP from the DAW process (known deferred epic, still open)

- **Where:** `crates/daw-engine/src/clap_host.rs:820` (load), `:875` (instantiate), `:887` (state load), `:1332` (activate), `:1821-1832` (`process`), `:1035,:1042` (GUI); `crates/daw-ui/src/clap_sync.rs:395` (mount on UI thread), `:249,:276` (`save_state` on UI thread). No `catch_unwind` anywhere under `crates/` (grep: zero hits — personally re-confirmed).
- **Confidence:** Verified (code read). Already tracked as deferred in `AUDIT_FINDINGS.md:21`; unchanged at HEAD.
- **Reachable path:** Project plug-ins auto-mount on project open (`sync_clap_plugins_to_engine`). Any bundle that passes the subprocess scan but crashes/hangs/panics in instantiate/activate/state/`process`/GUI takes the DAW with it — panic across the C ABI aborts, a UI-thread hang wedges the app, an audio-thread hang wedges output — losing unsaved work. Scan and export are already subprocess-isolated with timeouts (`plugin_worker.rs`); live hosting is not.
- **Impact:** One bad plug-in = whole-DAW crash/hang, including on open of a shared/crafted project.
- **Fix direction:** Long-term out-of-process live hosting (sequence last). Interim: subprocess-probe instantiate+activate+state-load+one process block before first in-process mount (per-bundle timeout + blacklist, as scan does), label the in-process trust model in the UI. Proof: deliberately crashing/hanging test bundle fails to mount gracefully, DAW stays responsive, bundle blacklisted.

### P2 — Validate "Save Take As…" destinations against protected project media before overwriting

- **Where:** `crates/daw-ui/src/project_files.rs:1036-1038` (picker result, no `check_destination`), `crates/daw-ui/src/recording.rs:1188-1206` (forced path ⇒ `overwrite=true`, `:1189`, WAV written before clip insert); contrast project save at `project_files.rs:403-405`
- **Confidence:** Verified — read both sites this pass.
- **Reachable path:** Parked-take banner → Save Take As… → pick an existing WAV already referenced by a clip/take (the native dialog's own overwrite confirm is the only gate) → file replaced by parked samples; the earlier take now reads wrong-duration audio.
- **Impact:** Corruption of existing referenced media — exactly what export's `ProtectedDestination` guard exists to prevent.
- **Fix direction:** Run `check_destination(project, path, current_project_path)` (covers `all_media_paths()` incl. takes) before writing, both in the picker branch and inside `commit_audio_take_to` for forced paths; on failure return `Err` so the take re-parks (`recording.rs:1315-1322`). Proof: sentinel clip file + parked take → commit-to-sentinel leaves the sentinel byte-identical and the take still parked.

### P2 — Escape with a context menu open cancels the live take; Export/compact windows don't own Escape

- **Where:** `crates/daw-ui/src/keyboard_input.rs:94-107` (owners are only shortcuts/title/renames at `:99-102` — personally read), `crates/daw-ui/src/project_files.rs:74-85` (blockers), Export window `project_files.rs:1136-1142` and compact Inspector `track_inspector.rs:21-32` (no Escape handler)
- **Confidence:** Verified (owner list + cancel path); Likely (egui menu consumes its own Escape first, then the same press still reaches the handler because menus aren't fed into `keyboard_input`, which runs before the timeline draws).
- **Reachable path:** Recording → right-click a clip/track (context menu) → Escape: menu closes *and* `finish_recording(false)` discards the live take (samples dropped, no park). Separately, Escape in Export/Missing-Media/compact-Inspector is a no-op while editor keys stay blocked.
- **Impact:** Innermost-first Escape is broken for menus; a routine menu-close Escape can destroy a take in progress.
- **Fix direction:** Track "any context menu open last frame" into `dialog_owns_escape`; add Escape-close to the Export/Missing-Media/compact-inspector windows. Proof: menu open + recording + Escape → menu closed, session alive; second Escape cancels.

### P2 — Stream takes to disk (or cap them): RAM-only, uncapped, crash-unrecoverable

- **Where:** `crates/daw-ui/src/recording.rs:128-136` (`AudioTake.samples: Vec<f32>`), `:1035-1050` + `crates/daw-engine/src/audio_input.rs:173-181` (unbounded `drain_into` extend), `crates/daw-ui/src/project_files.rs:604-617` (recovery snapshot = `Project` only, and only when dirty)
- **Confidence:** Verified. Deferred item from the prior audit; still open.
- **Reachable path:** Stereo ‖48 kHz ≈ 1.4 GB/h in RAM with no streaming and no duration/byte cap; a multi-hour take grows until allocation failure aborts the process (unsaved edits included). Kill/crash mid-take or while parked loses the performance entirely: no WAV exists until `finish_recording` commits, and recovery snapshots never contain samples.
- **Impact:** OOM-abort and crash data loss on long takes.
- **Fix direction:** Stream to an `AtomicFile` staging WAV during capture (finalize/commit at stop); minimum: a hard cap with graceful park. Proof: feed capture beyond the cap in a test harness → graceful stop with file/park intact; kill during a take leaves a finalizable staging file.

### P2 — Bound the decoded-audio cache in total, not per clip

- **Where:** `crates/daw-engine/src/audio_file.rs:286-290` (unbounded `entries`/`failed`/`tempo_audio` maps — personally read), `:316-367` (insert/load/cache with no budget), per-clip cap only at `:150-155`
- **Confidence:** Verified. Deferred item; still open.
- **Reachable path:** Open a project referencing many large files (each up to the 512 MiB per-clip cap; warped clips additionally hold a full stretched copy in `tempo_audio`). `retain_project_media` (`:377-397`) evicts only *unreferenced* paths, so all referenced media stays decoded simultaneously — twenty 10-minute stereo files ≈ 2.3 GB.
- **Impact:** Multi-GB RAM on project open; OOM/hang.
- **Fix direction:** Total frames/bytes budget across `entries`+`tempo_audio` with eviction (LRU) and/or streaming; at minimum evict inactive-take buffers and surface a status. Proof: insert buffers past budget → total retained frames ≤ budget, oldest evicted.

### P2 — Reject truncated/corrupt media instead of decoding a silent partial clip

- **Where:** `crates/daw-engine/src/audio_file.rs:110-138` (`UnexpectedEof` breaks as EOS `:113-117`; `DecodeError` packets skipped `:131`; decoder `IoError` breaks `:132` — personally read), `:209-222` (success needs only non-empty audio; `codec_params` cloned at `:100`, expected frame count never compared)
- **Confidence:** Verified. Deferred item; still open.
- **Reachable path:** Import/play/export a truncated WAV/FLAC/MP3 → partial clip accepted, trailing audio silently missing, no missing-media warning; bounces render the partial audio as if complete.
- **Impact:** Silent wrong audio in session and export.
- **Fix direction:** Treat post-start EOF/decode errors as `Err` unless the container's expected length is satisfied (compare decoded frames to `codec_params.n_frames` when present). Proof: byte-truncated WAV and FLAC → `Err`; valid files (existing round-trip tests) still `Ok`.

### P2 — Budget the audio-thread drains (commands/MIDI/CLAP) per block

- **Where:** `crates/daw-engine/src/graph.rs:1914-1917` (drains at callback entry — personally read), `:2143`, `:2223`, `:2451`; rings sized 2048 at `:1806-1810`
- **Confidence:** Verified mechanism; Likely impact (needs a backlog flood or one prior stall).
- **Reachable path:** UI/OS floods a ring (slider drags, MIDI flood, repeated seeks) or the engine stalls once → the next callback drains *all* queued work before rendering a frame. Expensive handlers multiply it: each `SeekTick` calls `reset_compensation` (`:2272-2278`, 512 KB metronome fill), a pedal-up CC loops all channels (`:2177-2187`), CLAP unmount floods call native `stop_processing` per node (`:2556-2558`).
- **Impact:** One callback exceeds its deadline by orders of magnitude; overruns cascade after any hiccup.
- **Fix direction:** Budget each drain (count and/or time-box; defer remainder, preserving seek-ack latency). Proof: fill rings with seeks/CC64, assert one `render_interleaved_f32` under `assert_no_alloc` drains ≤ budget within one block budget.

### P2 — Chase scans the whole pre-target control prefix on every play/seek/wrap (no early exit, no index)

- **Where:** `crates/daw-engine/src/sequencer.rs:680-722` — reverse scan over `controls[..before]` (`:688`, personally read: the loop only `continue`s, never breaks when all (track,kind) values are found). Callers: segment-start chase `:470-471`, loop wrap via `:584`, CLAP-mount refresh `sequencer.rs:624-628` ← `graph.rs:2535-2541`. (The old *quadratic* chase is Done — this is its linear-but-unbounded residue; the scale test at `:1562-1608` bounds wall time at 2 s, not a block deadline.)
- **Confidence:** Verified.
- **Reachable path:** CC-dense project → every loop wrap/seek/play/mount re-scans the entire control history before the target on the audio thread; cost ∝ total history, not block size. Notes are indexed (`sequencer.rs:647-652`); controls are not.
- **Impact:** Wrap/seek callback spike grows with project history; a loop after a CC-dense verse can overrun its block.
- **Fix direction:** Index controls by (track,kind) in `PreparedSequence::new` (`crates/daw-core/src/command.rs:120-128`, off-thread) and binary-search the latest ≤ target; or early-exit once every present (track,kind) has been seen. Proof: extend `chase_at_scale` with ~200k pre-loop events under `assert_no_alloc`, elapsed < one 512-frame budget.

### P2 — Query and render plug-in tails (PluginTail): exports/freeze truncate rings to the user tail

- **Where:** `crates/daw-engine/src/clap_host.rs:523` (extension stored — personally confirmed: only 2 grep hits in all crates), `:571,:704,:711` (`tail_changed` flag set, never read; `PluginTail::get` never called); built-ins register no tail (`crates/daw-plugins/src/framework.rs:308-313`) and `Kernel` has no tail method (`:178-215`); export renders only `config.tail_secs` (default 1.5 s, `crates/daw-engine/src/export.rs:159`, clamped `:385-390`)
- **Confidence:** Verified. Deferred item; still open.
- **Reachable path:** Export/stem/freeze/bounce (`crates/daw-ui/src/track_render.rs:115-122` uses the default) of any reverb/delay/long-tail plug-in whose ring exceeds the user tail. Live playback is unaffected, so mixes differ between monitoring and export.
- **Impact:** Tails cut mid-ring in every rendered file.
- **Fix direction:** `Kernel::tail_samples` + register `PluginTail` in the framework; host queries at activation and on `tail_changed` (move the flag to a shared atomic), stores it on the node like latency; export renders `max(user_tail, mounted tails)`. Proof: kernel reporting a 48 000-sample tail exported with `tail_secs=0` yields ≥1 s of ring past song end.

### P2 — Refresh RT parameter specs on plug-in param rescan (new/changed params are silently dropped)

- **Where:** `crates/daw-engine/src/clap_host.rs:1228-1265` (`collect_param_specs`, sole call site at activation `:1349` — personally grep-verified), staleness acknowledged at `:1276-1280`; `push_param_event` drops unknown ids (`:1454-1468`) while `list_params` (`:1122-1182`) reads fresh ranges
- **Confidence:** Verified.
- **Reachable path:** Third-party plug-in rescans parameters (preset/bank change, via its own GUI) while mounted → the UI can show/edit a parameter the node then discards; automation marks it sent (`graph.rs:955-961`) so even the lane appears to work.
- **Impact:** New parameters uneditable and unautomatable until remount; silent no-ops.
- **Fix direction:** Treat param rescan like latency change — trigger restart/reactivate (cf. `clap_host.rs:960-968`) or swap freshly collected specs into the node off-RT. Proof: fake plug-in that rescans with a new param/range; edits/automation land after rescan without remount.

### P2 — Fix sidechain routing/timing edges: group sources tap silence, master never fed, tap offset by latent chains

- **Where:** Group sources offered (`crates/daw-ui/src/clap_ui.rs:109-115`, filters only returns — personally read) but pass‑0 consumers tap `out_l/out_r` zeroed at `crates/daw-engine/src/graph.rs:1220-1223`, before pass‑1 groups render (`:1226-1228`, personally read); master inserts always pass `None` (`crates/daw-engine/src/clap_host.rs:2525-2527` — personally read; called at `graph.rs:1997-2003`) and export mounts master effects with no `SetSidechain` (`export.rs:486-517`); scan-time discovery still hardcodes `id == "org.overdaw.compressor"` (`clap_host.rs:453`). Tap timing: taps copied after track compensation (`graph.rs:1603-1605`) into consumers at their own prefix delay (`:1403-1407`) with no correction.
- **Confidence:** Verified (group silence, master unfed, scan gate); Likely (tap offset magnitude — derived from code, needs an impulse test to pin).
- **Reachable path:** Pick a Group in "Sidechain Input ▸" for an instrument-track compressor → menu shows it routed, nothing ducks (connected-silence = unity release). Master-bed sidechain in a project file is stored but ignored live and in export. Any latent plug-in anywhere raises the max-track timeline, so a kick→pad duck with a slot‑0 compressor fires ≈max-latency late (5 ms typical, ~200 ms extreme); return consumers are correspondingly early by group latency.
- **Impact:** Silently wrong or absent ducking; routing stored in the project ignored for master effects.
- **Fix direction:** Snapshot group taps before pass‑0 consumers that need them (or exclude groups for pass‑0 consumers with a warning); feed the master pre-insert sum live and push `SetSidechain` for master in export; probe audio-port counts in the subprocess scan for `has_sidechain`; snapshot taps per stage timeline (pre-compensation + per-consumer prefix delay). Proof: group-routed kick ducks a pad; master compressor ducks in live render and WAV; impulse test — 37-sample latent plug-in on an unrelated track, kick at frame *n*, assert duck onset aligns in both slot orders.

### P2 — Fix retrospective MIDI capture timing during playback

- **Where:** `crates/daw-ui/src/recording.rs:1484-1489` (batch-drained events get `song_tick = playhead_now`, discarding `at_ns`), `:386-392` (`retro_song_tick`), `:1535-1542` (`tick_of` prefers the coarse tick), `:67-90` (`phrase()` floor on raw wrapping ticks)
- **Confidence:** Likely (code path clear; needs a synthetic-events test to pin).
- **Reachable path:** Play a phrase during loop playback (or any UI stall), stop, Capture Recent MIDI → events drained in one batch collapse to poll-time ticks instead of their `at_ns`; across a loop wrap, earlier-pass notes sit near loop-end ticks and later-pass notes near 0, so passes superimpose/reorder. (The stopped case correctly uses `at_ns` deltas.)
- **Impact:** Captured phrase has wrong rhythm/order — the feature's core promise.
- **Fix direction:** Store an unwrapped cumulative tick per event via `tick_at_ns(at_ns)` + wrap counting (mirror `record_rel_tick:361-384`); base the phrase floor on cumulative ticks. Proof: synthetic retro events across a loop wrap → captured note starts monotonic and matching intended offsets.

### P2 — Convert Inspector Trim/Width to `theme::Slider` so arrows stop moving editor selection

- **Where:** `crates/daw-ui/src/track_inspector.rs:341,356` (plain `egui::Slider` — personally read); guards at `piano_roll.rs:1161`, `timeline.rs:3901,3964`; focus registration only in `theme::Slider` (`crates/daw-ui/src/theme.rs:2150-2158`, consumed at `:2166-2174`)
- **Confidence:** Verified (egui 0.38 `slider_core` steps via `num_presses` without consuming; plain sliders never register with `slider_has_focus`).
- **Reachable path:** Inspector open, Piano Roll/Timeline focus, click Trim or Width, press ←/→/↑/↓ → slider steps *and* notes nudge or clip/track selection moves.
- **Impact:** Unintended note/selection edits while keyboard-adjusting utility params; contradicts the verified "focused themed slider keeps Arrow keys" behaviour for these two controls.
- **Fix direction:** Convert both to `theme::Slider`/`param_with_reset` (gains double-click reset too). Proof: focus Trim, ArrowRight → trim changes, selected note and timeline selection unchanged.

### P2 — Reset stale Piano Roll focus on New/Open/Demo of a clipless project

- **Where:** `crates/daw-ui/src/project_files.rs:347-354` (`replace_project` remaps only Mixer→Timeline — personally read); correct startup logic at `crates/daw-ui/src/main.rs:334-338` is not reused. Timeline ownership requires Timeline focus (`crates/daw-ui/src/timeline.rs:3881-3883`).
- **Confidence:** Verified.
- **Reachable path:** Edit a clip (Piano Roll focus) → File ▸ New → `empty_project()` has no clip (`selected_clip=None`, `:348`) but `editor_focus` stays PianoRoll; Delete/M/arrows/Ctrl+Shift+D do nothing until clicking the Arrangement heading. (Startup is correct; replacement is not — Fixup 1's empty-project fix covered `DawApp::new` only.)
- **Impact:** Arrangement shortcuts dead after New/Open until manually refocused.
- **Fix direction:** In `replace_project`, set `editor_focus = if selected_clip.is_some() { PianoRoll } else { Timeline }`. Proof: PianoRoll-focused app → `request_project_action(New)` → focus is Timeline; M/Delete act on the arrangement.

### P3 — Grouped backlog

Confidence is Verified (code-read) unless marked Likely/Unknown. Each item: where — impact in one line — fix direction.

**Real-time / perf**

- **Legacy (non-prepared) paths still quadratic, public-API only:** `sequencer.rs:653-668,286-291`, `graph.rs:2759-2764` — app-unreachable (UI sends prepared variants, `main.rs:836`, `media.rs:135`). Remove/deprecate legacy command variants and meter arms.
- **Dropped automation recorded as sent, never retried:** `graph.rs:948-961` writes `param_sent` before `queue_automation_value`; `clap_host.rs:1440-1447` silently drops on a full 256-event buffer. Mark sent only on successful push.
- **One-shot multi-MB `fill(0.0)` clears on the audio thread:** master delay `fx.rs:298-324`, reverb `clear()` `fx.rs:480-491`, metronome ≈512 KB per seek `metronome.rs:95-96`, built-in Delay `reset()` `delay.rs:75-77`. Epoch-stamped lines or budgeted incremental clear.
- **Full mixer re-render per inter-event segment with repeated whole-mixer scans:** `sequencer.rs:478-551`, `graph.rs:1178-1180,1246-1266`, linear `find_slot` `clap_host.rs:2168-2186`. Cache latencies/solo/order per chunk. Magnitude Unknown — needs profiling.
- **Latent RT panic (new):** `graph.rs:517` slices `[..modulator.target_count]` unclamped (compile twin at `:541` clamps; personally read). In-app producer clamps, so reachability needs a bypassing producer. Clamp with `.min(MAX_MOD_TARGETS)`; proof: crafted `target_count=255` drained under `assert_no_alloc` without panic.
- **`assert_no_alloc` coverage gaps (leads):** unwrapped blocks include `Sequencer::process_block`/`chase_at` (2 s wall bound only), `Synth::render_add`, `StereoDelay`/`StereoSvfFilter`, `Metronome`, framework `BuiltinProcessor::process` (indirect only), EQ recompute renders, compressor basic render. Wrap each listed block.

**CLAP / DSP**

- **`start_failed` latches forever; failed nodes still count latency:** `clap_host.rs:1813-1820` sets, `reset()` `:1689-1693` never clears (bypass goes through the same `reset()`), `latency()` `:1418-1424` still reports full latency → permanently silent node, and dry passthrough misaligned by its own latency. Clear in `reset()`, report 0 while failed.
- **Corrupt/truncated built-in state aborts the slot instead of defaulting:** `framework.rs:518-536` errors mid-parse after partial apply; `clap_sync.rs:367-376` retries the same blob and empties the slot. Parse-validate into temporaries; apply-or-default atomically.
- **MIDI-effect plug-ins receive no notes; output events voided:** notes queue only to the instrument slot (`clap_host.rs:2407-2445`); `OutputEvents::void()` (`:1779-1780`) though note support is computed (`:1927-1949`). Add a pre-instrument note-effect role.
- **`f32::clamp` panics at sample rates ≲20 Hz:** `dsp.rs:81-83`, `eq.rs:102-104` (`clamp(10.0, sr*0.49)` with min>max). Reached by `Svf::set` every block in sampler/drums. OverDAW rates never trigger it; exported bundle in a degenerate host can. Order the bounds.
- **GM drum map: 23 keys, shared voices choke each other:** `drums.rs:64-82` (missing e.g. 54, 58, 60–81), per-piece voices at `:143,:223`. Map remaining GM keys; separate toms.
- **Denormal tails unflushed in delay/chorus/`Svf`:** `delay.rs:99-112`, `chorus.rs:103-104`, `dsp.rs:91-102` (reverb flushes — copy it). Impact Unknown until profiled.
- **Non-finite `PARAM_MOD` amounts poison kernel state (other hosts):** `framework.rs:814` stores `ev.amount()` unvalidated; NaN then sticks in `Smoothed` (`dsp.rs:126-132`) and EQ DF2T state. Sanitize in `handle_event`. In-app host already drops non-finite mods (`clap_host.rs:1477`).
- **Zipper steps / bypassed-EQ thump:** `eq.rs:187-189,287-304` (stale state on insert), sampler per-block params `sampler.rs:398-413,422-427`, drums `drums.rs:357-369`. **Unknown** — needs a listening pass + derivative-bound test.
- **Device-chain cache refreshes mid-drag; EQ face hardcodes 48 kHz:** `device_chain.rs:40-45` (0.25 s timer, no gesture guard — slider can snap back), `:853` (`let sr = 48_000.0`, display-only wrong at other rates). Suppress refresh while held; pass host rate in.
- **GUI show failure sticks `editor_open() == true`:** `clap_host.rs:1034-1044` sets the flag before `show`; on error the next Window click closes the invisible editor. Set the flag only after `show` succeeds.
- **Installer/build scripts:** no integrity checks, delete-then-copy installs, copy-over builds — `install-free-clap-plugins.ps1:69,79-80,95,97`, `build-overdaw-clap.ps1:13`. Pin SHA-256 in the manifest; stage-then-rename.

**Core / persistence (timing dive — all still open unless marked new)**

- **ID allocator saturates onto `MASTER_BUS_ID` and repeats it:** `model.rs:30,1461,1521-1529,1638,2045-2048,4460-4467` — loaded `next_id == u64::MAX` makes every allocation `u64::MAX` (the master bus). Reserve `u64::MAX`; repair loaded ids equal to it.
- **`sanitize` non-idempotent — orphan slot‑0 lanes on Return/Group survive one pass:** `model.rs:1881-1901` vs `:1905-1922`. Lane visibly vanishes after save/reload. Clear before the param retain.
- **`save_to_file` serializes unsanitized — NaN BPM becomes unloadable JSON (Likely):** `model.rs:2015-2017,2031-2035`; UI save `project_files.rs:366-368`. A "successful" save overwrites the last good file with `"bpm": null`. Serialize `sanitized()`; proof: `bpm = NAN` → save → reload yields `DEFAULT_BPM`.
- **Unbounded loop tiling in `compile_sequence` (load-time hang/OOM):** `model.rs:4325-4326` (personally read) — `length_ticks = u64::MAX`, `loop_length_ticks = 1` iterates ~1.8×10¹⁹ times on the UI thread at open. Cap tiled events in `compile_sequence`/`sanitized()`. Audio mirror at `audio_file.rs:501-506`.
- **Unbounded inner collections on load:** `model.rs:2020-2022,2039-2041,1517` — full parse before any cap; tracks 65+ silently truncated after allocation. File-size ceiling + per-track caps with the drop reported.
- **SMF round-trip losses:** looped repetitions exported once (`midi.rs:274-306`), empty tracks dropped on import (`:181-197`), time signature never parsed back (`:92-109` has no `TimeSignature` arm). Tile on export; keep named empties; parse the meta event.
- **SMF export delta clamp drops the remainder:** `midi.rs:250-253,319-322` — a gap >268M ticks lands ~32,900 beats early. Split oversized deltas with filler events or error.
- **SMF export includes muted clips (new):** no `muted` check in `midi.rs` (grep: zero hits — personally verified) vs `model.rs:4315`. Skip `clip.muted` in export.
- **Non-power-of-two time-signature denominators accepted then corrupted:** `model.rs:1574-1576`, `time.rs:43-52` (denom 7 → 548 ticks/beat ≠ 3840), `midi.rs:226` (`trailing_zeros` mislabels /3, /6, /12). Round to nearest power of two in `sanitized()`.
- **Zero-length intervals match interior queries (latent):** `intervals.rs:51-54`. Filter `end > start` in `Intervals::new`. No current producer emits zero-length spans.
- **Residual non-saturating tick arithmetic:** `model.rs:3295-3297` (u128→u64 truncation teleports notes), `clipboard.rs:282,284,313,359`, `timeline.rs:4523`. The advertised saturating-tick fixup covers `insert_time` only. Clamp/saturate at each site.
- **Clipboard paste bypasses per-clip sanitization (new):** `clipboard.rs:52-55,218-233` — crafted `gain: 1e999`, zero lengths, unclamped fades/warp/takes enter the project unvalidated (`paste_notes` sanitizes via `add_note`; clips don't). Extract per-clip sanitize from `Project::sanitized()` and apply on paste.
- **Loop-repair edge persists:** `model.rs:1577-1600` — `{start: u64::MAX, end: 0}` still sanitizes to a zero-length (disabled) loop despite the comment. Repair to `[0, bar)` when `end <= bar`.
- **Loop-end control event overridden by wrap chase (new, edge of Fixup‑2 chase):** `sequencer.rs:554-566` fires a CC exactly at loop end, then `:470-472` chases at loop start and the pre-loop value wins in the same buffer instant (numeric example: loop `[3840,7680)` @120 BPM/48 kHz — CC1=0 at tick 7680 never applies when CC1=127 exists at tick 3839). Confidence Likely. Let chase own `== loop_end_sample`.
- **History capped by count (100), not bytes:** `history.rs:11,150-155` — mitigated by COW sharing (`shared.rs:40-57`), still hundreds of MB worst-case across 64 edited tracks. Byte/step budget accounting touched tracks.

**Recording / export / UI misc**

- **Media loader queue unbounded:** `media.rs:47-49,87-102` (`mpsc::channel()`, only Session deduped). Bounded channel + preview coalescing.
- **Stale `AtomicFile` staging leaks on kill; no dir-sync:** `file_io.rs:19-21,29-37`. Recognizable prefix + startup sweep; best-effort parent-dir sync. (Durability after power loss: Unknown.)
- **Collect All copies non-atomic; partial-missing reported as success:** `project_files.rs:1766-1768,1729`. Temp-in-Media + rename; report skipped-missing count.
- **Relink doesn't rewrite alternate-take paths; inactive missing takes never listed:** `media.rs:274-307`, `project_files.rs:1527-1534`, `audio_file.rs:454-459`. Relink all takes with `file_path == previous`; list `all_media_paths()` in Missing Media.
- **Relative media can resolve against CWD:** `project_files.rs:1774-1789` fallback `:1780-1783` silently loads a same-named CWD file instead of reporting missing. Resolve only against the project folder.
- **Export watchdog blind during setup/decode and normalize write-out:** `export.rs:408-418,546-551,604-632` — >120 s of pre-progress work is killed as "stalled". Publish total from bounds before decode; heartbeat through the write pass. (Previous destination stays intact via atomic commit.)
- **Stem set commits incrementally; a protected later stem fails after earlier stems landed:** `plugin_worker.rs:270-341`, `export.rs:366`. Preflight all stem destinations before rendering any.
- **Mid-render project switch: success goes silent; stale stem selection survives:** `project_files.rs:336-344,548-573,1632-1635`. Capture origin destination at launch for status; re-seed selection per generation.
- **"−1 dB Peak" never boosts (ceiling-only) despite "normalize" wording:** `export.rs:148-150,766-773`, label `project_files.rs:1326`. `gain` starts at 1.0 with no LUFS target, so a −26 dBFS program stays −26. Boost to ceiling or relabel "pull-down only". Semantics ambiguity — product call.
- **Decode header anomalies:** trusted rate `audio_file.rs:99-100,141-143`, unchecked `n_frames * n_channels` `:156`, unclamped multi-channel downmix `:185-205`, mid-stream spec changes ignored. Validate rate/spec consistency, `checked_mul`, normalize downmix. Crafted files needed for the worst cases.
- **Backend settings go stale after a failed device start:** `main.rs:703-716` (`Err` leaves note/selection/lists untouched), displayed at `audio_settings.rs:220-229`. Clear/replace on failure.
- **Record destination label ≠ actual target when nothing armed; palette Capture bypasses the recording disable:** `main.rs:2096-2101`, `transport.rs:391-405,362-375` vs fallback `recording.rs:481-493`, palette `command_palette.rs:160`. Share one `effective_recording_track()`; early-return retro capture while recording.
- **Export dialog "Show in Folder" opens parent in Stems mode:** `project_files.rs:1508-1517` always `.parent()`; the mode-aware helper `:1564-1582` exists (status bar uses it — the P1‑5 fix covered only that path). Route the dialog button through it.
- **Recovery timestamp is UTC but unlabeled; identity vanishes on parse failure:** `project_files.rs:180-203,813-826,233-238`. Label UTC (or localize); show `snapshot.origin` as fallback identity.
- **Advertised shortcuts still focus-gated/missing:** Ctrl+T/Ctrl+Shift+D only in Mixer (`keyboard_input.rs:34-61`), Ctrl+Shift+D dead under Piano Roll/Devices focus, Q advertised "both editors" but piano-only (`main.rs:1350-1359` vs `piano_roll.rs:1241-1244`). Handle globally (guard only text/dialog focus) or fix the advertised list.
- **Snap bypass is Alt-only and Creating-drag only:** `piano_roll.rs:2510-2517` sole site; Resizing/Moving/create-start always snap (`:2541-2544,2578-2581,2309`). Compute one effective step per drag frame (Alt **or** Cmd) used everywhere incl. minimum length.
- **"Clear Automation" has no keyboard path:** `timeline.rs:5454-5467` (mouse menu only; correctly clears Read at `:5464`). Route a chord/Delete-on-lane-point through the same undo path.
- **CLAP parameter sliders lack double-click reset:** `clap_ui.rs:891-901` (`theme::Slider` without `.reset(...)`), Devices compact sliders plain egui (`device_chain.rs:829-831`). Defaults are validated (`clap_host.rs:115-121,1150-1157`) — wire them.
- **Inspector residuals (AUDIT Still-open — verified still open):** Mixer INST/FX open Inspector without section jump (`mixer.rs:451-474`); fade durations read-only text, no numeric fields, no end-of-audio marker (`audio_clip_editor.rs:190-244`, `timeline.rs:4931-5035`). Add section target + drag fields in ms + source-end marker.
- **Live CLAP state not captured before Inspector/rack swap or Redo:** `track_inspector.rs:463-475,819-822`, `clap_ui.rs:486-489`, `main.rs:1089-1099` (Undo snapshots at `:1077`, Redo doesn't). Native-GUI tweaks lost on swap; redo doesn't round-trip. Snapshot before apply, as `main.rs:2750-2757` does for the mixer path.
- **UI perf residuals:** piano-roll all-notes scan pre-cull + linear `row_of_pitch` (`piano_roll.rs:2888-2894,516-518`), per-frame ghost scans (`:3666-3688`), sample-browser `filtered()` clone + unvirtualized rows (`sample_browser.rs:146-161,337,386-434`), timeline per-frame sorted copy (`timeline.rs:2519-2524`), Inspector COW clone per gesture (`track_inspector.rs:126`). Pitch LUT + tick-window cull; virtualize browser (`show_rows`) and memoize filter. Magnitudes Unknown without profiling.
- **Fixed-height dialogs at 960×540 / 125–150%:** palette list 320 (`command_palette.rs:95-96`), History menu 420 (`main.rs:1169-1170`), Missing Media 300 (`project_files.rs:1545-1546`) are not viewport-relative like the other dialogs. **Unknown** — needs the manual GUI check in *Not checked*.

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | At risk | No alloc/lock/log on traced callback paths and extensive `assert_no_alloc` coverage, but drains are unbudgeted (P2), chase rescans full history, and native plug-in `process()` runs unisolated on the thread (P1‑5) |
| Timing & tempo | Healthy | Conversions exact with round-trip tests to 2⁵³ ticks; tempo edits preserve audio length on all paths; residues are P3 edges (loop-end CC, tick truncation) |
| CLAP & built-in plugins / PDC | At risk | Core PDC once-per-stage verified with tests; tails never queried, rescan specs stale, sidechain group/master/timing edges wrong (P2s), live hosting in-process (P1‑5) |
| Recording, export & file safety | At risk | Atomic core is solid (stage-then-commit everywhere, sentinel tests), but the session guards around takes have three P1 holes; RAM takes/cache/truncated decode remain deferred P2s |
| Persistence & formats | Healthy | No `deny_unknown_fields`, torn JSON never half-loads, `MAX_*` enforced on load; SMF round-trip losses and unsanitized save are P3 |
| DSP correctness | Healthy | Non-finite guards per kernel verified; limiter click/overshoot fixed with derivative test; denormal/zipper tails are P3/Unknown-ear |
| UI focus, shortcuts & DPI | At risk | Focus/Escape core verified, sub-lane alignment regressed-tested; Devices-tab param edits (P1‑4), stale Piano Roll focus, Trim/Width arrows, Escape-vs-menus remain |
| Undo / clipboard / automation | At risk | Touch/Latch snapshot fixed and tested; but undo is unguarded mid-take (P1‑3), Devices edits unundoable/lane-desynced (P1‑4), clipboard clips unsanitized (P3) |
| Perf & scalability | At risk | Unbounded cache/load/tiling/history-bytes are the cliffs; per-frame UI scans measured only by complexity — profiling still outstanding |
| Tests & CI | Healthy | fmt/clippy/`cargo test` all exit 0 this pass (341 passed, 1 ignored), matching CI on both OSes; gaps are the named `assert_no_alloc`/multi-rate holes, not failures |

## Prior audit re-verification

Source: `AUDIT_FINDINGS.md` at HEAD `3731e26`. **Done** = fixed with current evidence this pass; **Still open** = present at HEAD (pointers above); **Regressed/residual** = claimed fixed, edge remains.

- **Engine/file safety §1 (watchdog-from-launch, token, atomic takes, tempo-on-import, ≥1 instrument, palette Play guard, saturated paste): Done.** Watchdog launch-stamped + rendered-frames heartbeat (`plugin_worker.rs:47-69,199-215`, tests `:549-583`); takes stage→finalize→commit no-clobber (`audio_input.rs:489-515`); tempo-on-import covers audio+frozen (`model.rs:2683-2698`); `delete_track` refuses sole Instrument incl. all-Return (`model.rs:2638-2655`).
- **Failed takes & recovery (dirty path): Done. Still-open #1 (clean-project take guard): Done with residual** — guard triggers on clean projects (`project_files.rs:268-280`, test `recording.rs:2140-2173`), but the dialog's Save/Discard/Discard-Take-Only choices mishandle an *active* session → **P1‑1/P1‑2/P1‑3 above are the residual**.
- **Recording polish: Done with residuals.** Input testing stops on every close, effective backend reported on success, Escape order for dialogs that own it, armed-target display — all verified. Residuals: failure-path backend staleness, unarmed-target display, palette Capture bypass (P3s above).
- **MIDI/shortcut/automation §4: Done with residuals.** CLAP lane-Off snapshot (project side), Clear-Automation-clears-Read, Toggle-volume reveals lane, slider-focus arrows (themed sliders), Mixer Ctrl+Shift+D — verified. Residuals: engine-side lane sync (P1‑4), Trim/Width arrows (P2), Ctrl+Shift+D under Piano Roll (P3), snap bypass scope (P3).
- **Visual/DPI §5: Done with residuals.** Hover × removed, 960×540 minimum, viewport-relative dialogs for Export/Settings/Shortcuts — verified. Residuals: fixed-height palette/History/Missing-Media (**Unknown**, P3), Show-in-Folder stems parent (P3 — P1‑5 fix covers status bar only).
- **Orchestrator P0‑1 Sampler: Done** — full `ODP1+ODX1` packing (`sampler.rs:76-125`), restart-on-extra-change (`framework.rs:554-556`), Start/End 0..=1 with start-frame snap; regression test `clap_host.rs:3474-3531` passes.
- **P0‑2 folder picker: Done** (`SampleBrowserFolder` is a folder picker). **P0‑3 section-op IDs/durations/takes: Done** (seeded counter write-back, `set_length_ticks`, takes cleared; test `model.rs:5404-5421`). **P0‑4 AudioClipEditor: Done** (barline-safe ruler, engine-mirrored fade-out, clamped scroll; off-barline frame test passes). **P0‑5 sub-lane gutters/`auto_menu`/`fit_h`: Done** (single-alloc `new_child(max_rect)` `timeline.rs:1350-1366`; alignment test `timeline.rs:7598-7643` passes). **P0‑6 sidechain core: Done with residuals** — fast-path routing, export `SetSidechain`, connection signalling, dependency order all verified; group-source silence, master unfed, tap timing, scan gate remain (P2 above). **P0‑7 group-routed silence: Done** (missing-group→Master fallback `graph.rs:960` area; group/member stem tests pass).
- **P1‑1 limiter click: Done** (moving-average gain, derivative test `lib.rs:564-581`). **P1‑2 PDC/automation alignment: Done** (items 1/3/4 fixed and tested `graph.rs:4829-5051`; item 2 verified already-correct, unchanged). **P1‑3 Touch/Latch undo: Done for floating editor, Regressed on Devices/inline surfaces** — session snapshot + same-frame CLAP drain verified (`auto_write.rs:200-218`, `main.rs:2824-2828`); Devices-tab path never queues writes and floating-editor lane-Off never re-syncs the engine → P1‑4. **P1‑4 group labels/`can_delete`: Done. P1‑5 export dialog mode-switch/"Show in Folder": Done (status bar), residual in dialog button (P3). P1‑6 capabilities polling: Done** (cached per host/device). **P1‑7 loudness: Done** (f64 ring, direct −14 LUFS test).
- **P2 polish #1–#5: Done** (drum/fold scroll, browser dock/preview-clear/drop highlight/coalescing, all-media-paths, master Window toggle, palette entries — verified in UI dive). #6 recording.rs: answered by dives; CC/PB recording, overdub merge, loop takes verified (`recording.rs:448-475,659-864`, tests pass); retro-during-playback timing is the open P2.
- **Deep P2s:** take mirror **Done**; stem-overwrite **Done** (collision count + preflight, sentinel tests); section bundle **Done** (residual tick truncation P3); quadratic chase **Done** (linear residual P2); non-finite guards **Done**; param validation/clamping **Done** (rescan-refresh residual P2); export watchdog rendered-frames **Done** (setup-phase residual P3); export-dialog residuals **mostly Done** (mid-render silent-success becomes P3). **Still open (explicitly deferred, unchanged): decoded-cache total bound, RAM streaming takes, PluginTail, strict truncated-media rejection** — all now P2 above with fresh evidence. **In-process CLAP: Still open** (P1‑5). **Inspector residuals (section jump, fade fields, end-marker): Still open** (P3).
- **Fixup 4 (post-`b0d9887` 17 findings): Accepted as Done, not re-audited line-by-line.** Sampled surfaces show no regressions (fixed-size RT payloads, warp markers, browser drops, timeline dirty-marking, note-FX release, send-delay resets — all present and their tests pass in the full run). This pass's P1‑4 (Devices surface, Phase 5) is adjacent to but distinct from the Fixup-4 devices items.
- **Conflicts rulings updated:** empty-project focus — startup Done, replacement path still open (P2 above). PDC — deep-dive "correct" ruling stands for core compensation; orchestrator P1‑2 items verified fixed. Touch/Latch — P1‑3 confirmed real and fixed on the floating path; Devices residual is P1‑4. Palette-Escape refutation stands (palette blocks keys, `command_palette.rs:57-67`).

## Recommended sequence

1. **Recording guards (P1‑1, P1‑2, P1‑3 + Escape-menu P2 + Save‑Take‑As P2):** one batch, all in `recording.rs`/`project_files.rs`/`keyboard_input.rs`/`main.rs`, each with the proof test named above. This closes the only paths that silently destroy a performance.
2. **Param-edit engine sync (P1‑4):** floating-editor `sync_sequence_to_engine` on lane-Off + Devices snapshot/lane-Off/write-queue. Small, mechanical, high user visibility while playing.
3. **Sidechain completion (P2 group/master/timing + scan gate):** grouped as one graph/clap_host batch with the impulse alignment test.
4. **RT budgets (drain budget + chase index/early-exit):** do together with their `assert_no_alloc` scale tests; both are callback-deadline insurance for large projects.
5. **Deferred data-safety trio (streaming takes, cache budget, strict truncate) + PluginTail + param-rescan refresh:** each is a self-contained epic; sequence by user pain — streaming takes first if long-form recording matters, PluginTail if bounce fidelity does.
6. **UI P2 pair** (Trim/Width themed sliders, `replace_project` focus): trivial fixes, bundle with batch 2.
7. **P3 backlog**, grouped by file as listed. Sequence the god-file splits (`timeline.rs` 7524, `model.rs` 6218, `graph.rs` 5085) last and only where a named bug class forces it — none of this pass's findings require a split.
8. **Last:** out-of-process CLAP hosting (P1‑5) as its own epic; interim subprocess probe first.

Needs a human before/while fixing: sidechain tap-offset magnitude (impulse listen/test), zipper/EQ-thump audibility, denormal CPU cost, DPI/dialog reachability and hover stability at 960×540 @125–150%, slider arrow feel, LUFS-peak label semantics (product call).

## Not checked

- **Listening / devices / manual GUI:** no DAW run this pass — sidechain timing magnitude, tail truncation audibility, zipper/thump, denormal CPU creep, DPI at 960×540 and 125–150% (incl. the three fixed-height dialogs), hover pointer-sweep stability, backend fallback/unplug behaviour, count-in Escape at the transition frame. All marked Unknown/Likely above where relevant.
- **Feature-gated builds:** `asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus` never compiled (CI doesn't either); findings are for the default feature set. Note there are no `cfg(feature)` sites in `crates/*/src` — features only forward to CPAL.
- **Parser fuzzing:** SMF/project-JSON/symphonia graded statically only; the unbounded-allocation findings (P3) are complexity arguments, not fuzz results.
- **Profiling:** callback-time and frame-time claims are complexity-based (drain counts, scan lengths, clone sites); no `dsp_load`/overrun telemetry or frame timing was captured on hardware.
- **Built-in bundle in third-party hosts:** behaviour of the exported `.clap` (PARAM_MOD NaN, <20 Hz clamp) is code-traced, not executed in another host.
- **Fixup 4 line-by-line:** accepted on sampled evidence + its test suite passing, per the re-verification section.
- Subagent dives did not run cargo; all build/test claims above are from the orchestrator's own runs.

## Appendix — metrics

```
=== OverDAW metrics ===
Root: C:\Users\jhdga\OneDrive\Documents\ChatGPT\over_daw
Date: 2026-12-08 20:28

--- Git ---
3731e26 Fixup 4: post-b0d9887 review pass (17 High/Medium findings)
b0d9887 Fixup 3: polish and regression tests (P2 #1-#5, tests #1-#7)
fe41708 Phase 6: PARAM_MOD host modulators, note FX chain, warp markers + transient slicing
2cfea7c Phase 5: CLAP meter params, device chain with built-in faces, mixer insert rack + GR bars
f121a59 Phase 4: retrospective MIDI capture, scale lock + note transforms, ghost switch, CC ramps, drum step mode
8f5f209 Phase 3: collapsible group folders, vertical take lanes + swipe comping, zebra shading + status hover hints
a325fcd Phase 2: raise ceilings (64 tracks/8 FX), track utility + master mono, 24-bit/dither/LUFS export, clip mute+color
55b0524 Phase 1: group labels/solo dimming, async sample browser with favorites, drop-to-new-track, plugin docs
39402f8 Fixup 2: DSP, PDC and audio/RT hardening (P1-1..P1-7 + deep P2s)
fd76941 Fixup 1: crashes and data loss (P0-1..P0-7, still-open 1-5)
7e6cc0e Add codebase audit report and daw-deep-analysis skill
fa3b41f Batch 6.2: dynamic command palette, Collect All & Save, sample browser, master LUFS
77561d8 Batch 6.1: OverDAW Sampler and factory/user preset system
20b1311 Batch 5.2: touch/latch live automation, expandable sub-lanes, automation follows clips
7a75146 Batch 5.1: group buses, pre/post-fader sends and CLAP sidechain routing
Status:
(clean)

--- Size & tests per crate ---
daw-core       files=10   LOC=9348    #[test]=79
daw-engine     files=16   LOC=17211   #[test]=127
daw-plugins    files=13   LOC=4197    #[test]=22
daw-ui         files=30   LOC=36814   #[test]=115
overdaw-clap   files=1    LOC=5       #[test]=0

--- Largest files (top 15) ---
  7524  crates\daw-ui\src\timeline.rs
  6218  crates\daw-core\src\model.rs
  5085  crates\daw-engine\src\graph.rs
  4583  crates\daw-ui\src\piano_roll.rs
  3243  crates\daw-engine\src\clap_host.rs
  3233  crates\daw-ui\src\main.rs
  2731  crates\daw-ui\src\theme.rs
  2288  crates\daw-ui\src\mixer.rs
  2090  crates\daw-ui\src\recording.rs
  1946  crates\daw-ui\src\project_files.rs
  1702  crates\daw-engine\src\export.rs
  1532  crates\daw-engine\src\sequencer.rs
  1404  crates\daw-ui\src\clap_ui.rs
  1319  crates\daw-ui\src\device_chain.rs
  1256  crates\daw-ui\src\audio_clip_editor.rs

--- Pattern counts: ALL crates ---
unsafe blocks                10
lock() calls                 6
Mutex/RwLock mentions        7
alloc-shaped calls           1118
unwrap()                     871
expect()                     57
panic/todo/unimplemented     17
TODO/FIXME/XXX/HACK          0

--- Pattern counts: RT crates (daw-engine + daw-plugins) ---
unsafe blocks                10
lock() calls                 6
Mutex/RwLock mentions        7
alloc-shaped calls           190
unwrap()                     385
expect()                     14
panic/todo/unimplemented     4
TODO/FIXME/XXX/HACK          0

--- Lead sites in RT crates (unsafe / lock / panic-todo) ---
crates\daw-engine\src\clap_host.rs:381: let Ok(entry) = (unsafe { PluginEntry::load(&bundle_path) }) else {
crates\daw-engine\src\clap_host.rs:820: let entry = unsafe { PluginEntry::load(&path) }
crates\daw-engine\src\clap_host.rs:3025: unsafe { PluginEntry::load_from_raw(&LONG_LATENCY_ENTRY, c"/virtual/long-latency.clap") }
crates\daw-engine\src\clap_host.rs:3030: unsafe { PluginEntry::load_from_raw(&LATENCY_ENTRY, c"/virtual/latency.clap") }.unwrap()
crates\daw-engine\src\clap_host.rs:3035: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:3037: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:3204: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:3206: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:3298: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:3300: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:3372: .unwrap_or_else(|| panic!("{id} missing"))
crates\daw-engine\src\graph.rs:2951: panic!("expected retired tempo map");
crates\daw-engine\src\midi_in.rs:126: .or_else(|| self.handoff.lock().ok().and_then(|mut g| g.take()));
crates\daw-engine\src\midi_in.rs:130: .or_else(|| self.record_handoff.lock().ok().and_then(|mut g| g.take()));
crates\daw-engine\src\midi_in.rs:282: self.producer = handoff.lock().ok().and_then(|mut g| g.take());
crates\daw-engine\src\midi_in.rs:283: self.record_producer = record_handoff.lock().ok().and_then(|mut g| g.take());
crates\daw-plugins\src\framework.rs:267: if let Ok(mut slot) = self.extra.lock() {
crates\daw-plugins\src\framework.rs:274: .lock()
crates\daw-plugins\src\presets.rs:250: panic!(
crates\daw-plugins\src\presets.rs:261: .unwrap_or_else(|| panic!("{}: no param {id} on {}", preset.name, info.name));

--- TODO/FIXME sites (all crates, case-sensitive) ---
```

Dispositions (traced in the RT dive): every `unsafe` site is `PluginEntry::load`/`load_from_raw` on scan/mount/test threads, never the callback; every `.lock()` site is off-callback (`midi_in.rs` producer adoption/disconnect, `framework.rs` state load/activate); the `panic!` sites are in tests. Zero TODO/FIXME sites exist.
