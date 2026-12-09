# OverDAW Deep Analysis — 2026-12-08 (10-subagent synthesis)

> **Consolidated 2026-12-09:** Part II reproduces the ten subagent reports in full; the original per-agent files were removed after merging. Git history retains the pre-consolidation copies.

- **Mode / scope:** `full` — all five crates + scripts + CI, checklists 1–9. Ten parallel
  subagents, one per lens (RT thread · timing/tempo · CLAP/PDC · recording/export ·
  persistence · DSP · UI/DPI · undo/automation · perf/architecture · panics/tests/CI),
  each instructed to enumerate and read every tracked file. This report is the
  orchestrator’s synthesis; it is a **new file** and overwrites nothing.
- **Tree:** `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog
  scroll heights". Dirty only with untracked artefacts (`.opencode/`, `audit/`,
  `DEEP_ANALYSIS-2026-12-08*.md` from earlier today, and this file). No tracked file
  was modified by this audit.
- **Commands run (orchestrator, once):** `cargo fmt --all -- --check` — **pass**;
  `cargo clippy --workspace --all-targets -- -D warnings` — **pass**;
  `cargo test --workspace` — **pass, 215 passed / 0 failed / 1 ignored**
  (daw-core 56, daw-engine 80 + 1 device-gated ignored, daw-plugins 12, daw-ui 67).
  Cargo lives at `~/.cargo/bin` (not on the default PATH in this shell).
  `scripts/metrics.ps1` **fails on Linux pwsh** (exit 1, `Cannot bind argument to
  parameter 'Path' because it is null` after the git section); the appendix is a
  Python regeneration of the same metrics.
- **Method / confidence:** Every P0/P1 below was **personally re-verified by the
  orchestrator** against the cited lines before inclusion. P2/P3 items are
  subagent-verified (`Verified` = read end-to-end in current code by the lens agent,
  spot-checked by the orchestrator where noted); items needing a listen, a device,
  a GUI run, or a deliberately misbehaving plugin are `Likely`/`Unknown`. Raw counts
  were treated as leads throughout. Where subagents disagreed, the code was re-read
  and the report says so (see P1 take-atomicity).
- **Coverage honesty:** Subagents 4, 7 and 10 read 75–80 files in full. Others read
  their lens files in full and listed the remainder as partial/grep-scanned (each
  return named its unfinished files). Collectively every `.rs` file was read in full
  by at least one agent; `Cargo.lock` and the four font binaries were by-name only
  (both font licences read). The unfinished sets were complementary — e.g. Subagent 1
  did not finish `timeline.rs`/`theme.rs`, which Subagents 7 and 10 read fully.

## Executive summary

OverDAW is a genuinely well-built codebase for its size: the RT core is allocation-free
under test, timing/PDC math is single-counted and numerically tested, atomic writes and
value sanitisation on load are thorough, and fmt/clippy/tests are green (215 tests).
The risks that remain are concentrated at the trust boundaries — third-party plugins,
in-progress takes, and untrusted files — not in the musical core.

Top 3 risks:

1. **A panicking third-party plugin crashes the app** — no panic isolation exists anywhere
   on the mount/process path (P0).
2. **Takes can be lost silently by ordinary clicks** — project-replacing guards ignore
   in-progress recordings, and take writes are non-atomic and unretryable (P1 ×2).
3. **A hung plugin wedges export/bounce forever** — render subprocesses have no watchdog
   deadline at all (P1).

Single most important next fix: **make a take impossible to lose silently** — add the
recording session to every project-replacing guard (finish-or-cancel explicitly) and
write takes atomically with a retryable failure state. It is a small, contained change
that closes two P1s affecting normal, non-adversarial use.

## Findings

Ordered P0 → P3. Required format per finding: Where / Confidence / Reachable path /
Impact / Fix direction.

### P0 — A panicking third-party CLAP plug-in kills the audio thread; mounting one can kill the app

- **Where:** `crates/daw-engine/src/clap_host.rs:1526-1545` (`ensure_processing_started()`
  and `processor.process(...)` called bare; only `Err` is handled via `.ok()`);
  `crates/daw-engine/src/host.rs:279-284` (CPAL output closure calls
  `engine.render_interleaved_with` bare); also
  `crates/daw-engine/src/audio_input.rs:210`, `crates/daw-engine/src/midi_in.rs:246-273`.
  Workspace grep for `catch_unwind`: **zero hits** (orchestrator-verified).
  Mount path: `crates/daw-ui/src/clap_sync.rs:254` → `clap_host.rs:752,807-814` runs
  in-process on the UI thread. Rated P1 by Subagents 1 and 3, P0 by Subagent 10;
  consolidated here as P0 because the consequence is crash + unsaved-edit loss.
- **Confidence:** Verified (orchestrator read the call sites; absence of any guard
  verified by grep). Trigger probability is plugin-dependent.
- **Reachable path:** Mount any third-party `.clap` whose `process()`/`activate()` panics
  (Rust plug-ins) or throws across FFI (C++ plug-ins), then play.
  CPAL callback → `graph::render_interleaved_with` → `ClapAudioNode::process_block`
  (`clap_host.rs:1535`). Contrast: scanning (`plugin_worker.rs:188-231`, subprocess +
  15 s timeout + blacklist) and export/freeze renders (subprocess) *are* isolated;
  live mounting/processing — the hottest path — is not.
- **Impact:** Unwind through the CPAL C callback / `extern "C"` CLAP boundary aborts the
  process or drops the device; unsaved edits lost (10 s recovery snapshot mitigates
  partially). A single bad plug-in crashes the DAW instead of being silenced.
- **Fix direction:** Wrap `processor.process()` and `ensure_processing_started()` (and the
  CPAL closures) in `catch_unwind(AssertUnwindSafe(..))`; on catch, fill silence / pass
  dry through and latch the node failed (the `start_failed` pattern at
  `clap_host.rs:1528-1531` already exists for errors), surfacing one status message.
  Prove with a test plug-in that panics in `process()`: subsequent blocks render, the
  node reports failure. Document the remaining inherent risk (segfaults cannot be
  caught in-process; out-of-process hosting is the long-term answer) in the README/UI.

### P1 — An in-progress take is invisible to every project-replacing guard; guard-Save discards the take it “saved”

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action`
  prompts only on `is_dirty || gesture_in_progress`), `:253` (`replace_project` sets
  `recording.session = None`), `:275-323` (`finish_save` never finishes the take, then
  applies the pending action at `:311-313`), `:325-340` (window-close gate: same
  predicate); `crates/daw-ui/src/recording.rs:295-310` (auto-arm mutates the project
  without dirty tracking); `crates/daw-ui/src/main.rs:881-936` (undo/redo/history-jump
  replace the project with no session check). Found independently by Subagents 4 and 7.
- **Confidence:** Verified (orchestrator read `project_files.rs:197-265,275-340`).
- **Reachable path:** Clean saved project → Record with nothing armed (auto-arms, project
  stays `is_dirty == false`) → File ▸ New/Open/Demo/Recent, palette Open, dropped `.json`,
  or window X. All apply immediately and drop the session. On a dirty project the prompt
  appears, but **Save** writes the project without the uncommitted take, reports success,
  then replaces it — take lost despite "Save"; only **Cancel** is safe. Ctrl+Z during a
  take likewise swaps the project under the session; finishing then fails silently.
- **Impact:** The entire RAM take (audio samples or all MIDI notes since Record) is
  silently lost by ordinary clicks; the Save path actively misleads.
- **Fix direction:** Add `recording.session.is_some()` to `request_project_action` and
  the close gate; guard-Save must `finish_recording(true)` first (existing wrapper at
  `main.rs:1282-1294`), Discard must `finish_recording(false)`; block undo/redo/jump
  while a session is active. Tests: clean project + fake session → New sets
  `pending_action`, project/session intact; dirty + session → guard Save → take clip
  present in the saved file.

### P1 — Takes are written non-atomically to their final path and dropped irrecoverably on any write error

- **Where:** `crates/daw-engine/src/audio_input.rs:388-407` (`hound::WavWriter::create(path)`
  truncates/creates in place, unbuffered per-sample writes at `:402-405`);
  `crates/daw-ui/src/recording.rs:661-680` (path chosen by `!path.exists()` scan at
  `:671`, then `write_recording_wav`; on error, status + `return false` at `:679` — the
  samples are dropped; the session is consumed before commit at `recording.rs:391-392`
  per Subagent 4’s trace). Contrast `AtomicFile` (`daw-core/src/file_io.rs:29-37`) used
  for projects/exports/settings.
- **Confidence:** Verified (orchestrator read both write sites). **Contradiction resolved:**
  Subagent 10’s checked-OK claims takes use atomic writes; re-reading the code shows they
  do not. Subagents 4 and 5 traced the actual path. Concurrent-create/symlink truncation
  is Likely (needs interleaving/planted link); the drop-on-error is deterministic.
- **Reachable path:** Stop a take with disk full/quota/read-only dir (error mid-write), or
  crash/power loss during the write; two instances recording the same track name in the
  same second into the same Recordings dir; pre-planted dangling symlink at the scanned name.
- **Impact:** Performance gone with no retry (session already consumed); truncated WAV
  left at a plausible take name (retry then takes the `-1` suffix because the partial
  exists); in race/symlink cases a pre-existing file is destroyed. Unbuffered writes also
  freeze the UI thread on long takes. (Previous takes are normally safe — names are unique;
  that is why Subagent 5 rated the orphan aspect P3. The irrecoverable drop is the P1.)
- **Fix direction:** Write takes via `AtomicFile` with a `BufWriter` in the recordings
  dir, commit `overwrite=false` (`persist_noclobber` enforces uniqueness *at commit*
  instead of the racy scan); on failure park the `AudioTake` in a retryable session
  state. Proof: fault-injection test (read-only dir / failing writer) — prior file
  byte-identical, no partial at final path, take retained and retry-after-fix succeeds.

### P1 — Export/bounce/freeze subprocesses have no watchdog deadline and no progress heartbeat; bounce/freeze cannot be cancelled

- **Where:** `crates/daw-ui/src/plugin_worker.rs:175-186` (`run_render` calls
  `child("--render-wav", …, None, cancel)` at `:180`); `render_track` passes
  `cancel: None` (`:153-173`); contrast the scan path, whose 15 s deadline correctly
  starts at spawn (`:33,49,212`). `track_render.rs:90-93,131-134` (single job slot, no
  cancel plumbed); `project_files.rs:331-336` (window close refused while export runs).
  Corroborated by Subagents 4, 7 (out-of-lens flag) and 10.
- **Confidence:** Verified (orchestrator read all of `plugin_worker.rs`).
- **Reachable path:** Any plug-in whose `process()`/activation hangs → export spins
  forever, window-close is refused forever, and closing the export dialog removes the
  only Cancel (reopen via the header Export toggle to recover; otherwise force-kill).
  Bounce/Freeze wedges the render slot permanently — every later render refused
  "already running" — and switching projects orphans the worker thread + subprocess.
  This directly contradicts the architecture-map invariant that export "cannot hang
  forever" and that the watchdog starts at launch.
- **Impact:** Application wedge requiring force-kill. The destination WAV itself stays
  intact (`AtomicFile`), but staging orphans remain (see P3s). Users cannot distinguish
  slow from hung — no frames/progress ever surface.
- **Fix direction:** Pass a real deadline from spawn for renders (the `child()` timeout
  parameter already exists), add a progress heartbeat carrying real
  `frames_written`/`total`, and thread a cancel `Arc<AtomicBool>` through
  `render_track`/`TrackRenderJob`. Proof: hanging fake plug-in — subprocess killed at
  deadline, job slot freed, destination unchanged; heartbeat monotonic.

### P1 — Any live latency change silences the whole mix for up to ~2.7 s

- **Where:** `crates/daw-engine/src/fx.rs:31-48` (`CompensationDelay::process` resets on
  any delay-value change via `reset()` at `:33-35`; `primed=false` outputs literal
  `0.0` for the first `delay` samples at `:42`); applied per-channel at
  `graph.rs:714-718` (track) and `graph.rs:756-761` (return alignment); latencies
  recomputed every chunk (`graph.rs:245-283,587-588`).
- **Confidence:** Verified (orchestrator read `fx.rs:26-48`; silent-sample count is
  deterministic). Audibility at typical small latencies is by arithmetic, not listened.
- **Reachable path:** Playback running → mount/bypass/unbypass any latent plug-in, or a
  plug-in reports a new latency (`clap_host.rs:600-604` → reactivate). Every channel
  whose compensation changes resets: adding a 65,536-sample effect silences all tracks
  for up to `MAX_CHAIN_LATENCY` = 131,072 frames ≈ 2.7 s at 48 kHz. Small latencies
  (37 samples in tests) are inaudible, which is why existing tests pass. In export the
  same event correctly aborts instead (`export.rs:402-404`).
- **Impact:** Audible hole/dropout on ordinary live editing.
- **Fix direction:** Repurpose the delay-line contents on delay change (adjust cursor
  by delta, keep `primed`) or crossfade old/new lines over one block. Proof: graph test
  — impulse through a latent track, change latency mid-stream, assert no run of
  > block-size near-zero output while input is non-silent; keep
  `latent_return_effects_stay_in_time…` (`graph.rs:3077`) green.

### P1 — Hand-editing an automated CLAP parameter is immediately stomped by its Read lane

- **Where:** Editor sends only `SetParam` (`crates/daw-ui/src/clap_ui.rs:733-745`,
  orchestrator-verified) and never touches `lane.enabled` (no lane-disable exists in
  `clap_ui.rs`/`track_inspector.rs`/`mixer.rs`/`piano_roll.rs`); engine drain explicitly
  re-arms the lane: `crates/daw-engine/src/graph.rs:1455-1466` (`forget_sent_params`,
  comment "the lane wins again" — orchestrator-verified); `apply_automation`
  (`graph.rs:418-448`) re-queues the lane value on the next chunk (≤256 frames).
  Found independently by Subagents 3 and 8.
- **Confidence:** Verified.
- **Reachable path:** Click "Automate" on a parameter (creates an enabled Read lane,
  `clap_ui.rs:610-622`) → play → drag the Parameters slider. The edit is overridden
  within ~5 ms; the slider then refreshes to the lane value. The saved state blob also
  becomes the lane value.
- **Impact:** Lost edits / unusable manual override during playback — contradicts the
  documented invariant "editing a param switches its lane Off".
- **Fix direction:** In the `edited_params` path, set `lane.enabled = false` for that
  `(slot, param_id)` lane inside the same pre-edit snapshot (`clap_ui.rs:727-731`), then
  `sync_sequence_to_engine()`. Proof: UI test mirroring
  `drawing_the_rack_keeps_plugin_automation_lanes` asserting lane Off + new value after
  a simulated edit; engine test that a hand edit survives ≥1 s of chunks.

### P1 — Project load has no caps on clips/notes/audio/automation/markers/tempo/strings or `state_blob`

- **Where:** `crates/daw-core/src/model.rs:1223-1226` (`load_from_file` = unbounded
  `read_to_string` + `from_json`, orchestrator-verified); `:970-1196` `sanitized()` caps
  only tracks (`:971`), effects and param lanes — no caps on clips per track, notes per
  clip, audio clips, automation points, markers, tempo points (`tempo.rs:17-30` does not
  truncate either), names/paths, or `state_blob` (`model.rs:466`). In-session add paths
  (`add_clip`/`add_note`/`add_audio_clip`) are uncapped too.
- **Confidence:** Verified (orchestrator read `load_from_file` and the `sanitized()`
  head/tail; Subagent 5 traced the full body).
- **Reachable path:** Open any `.json` project (picker, Recent, drag-drop
  `project_files.rs:459-461`). Fixture: one track with 200,000 valid notes (~15 MB
  JSON), 10,000 audio clips, 100,000 markers, or five effects each with a 5,000,000-byte
  `state_blob`. It loads; `compile_sequence` then allocates ~400k events, each edit
  deep-clones the mutated track, history holds 100 COW snapshots — hang/OOM abort of the
  whole app, losing the previously open unsaved project (recovery snapshot aside).
  A multi-GB file aborts at `read_to_string` before any parse error.
- **Impact:** Crash / lost edits on opening a shared or hand-edited project.
- **Fix direction:** Define `MAX_CLIPS_PER_TRACK`, `MAX_NOTES_PER_CLIP`,
  `MAX_AUDIO_CLIPS_PER_TRACK`, `MAX_AUTOMATION_POINTS`, `MAX_MARKERS`,
  `MAX_TEMPO_POINTS`, `MAX_STATE_BLOB` (e.g. 1 MiB), max name/path lengths, and a max
  project-file size in `load_from_file`; enforce in `sanitized()` and reject-with-error
  (not silent truncation) above hard caps. Tests: JSON fixtures with 200k notes / 5 MB
  blob / sparse huge file must error or clamp deterministically without allocating
  proportionally.

### P1 — Audio decode cache has no total memory bound (512 MiB per clip × N clips)

- **Where:** `crates/daw-engine/src/audio_file.rs:150-155` (per-clip 64M-frame ≈ 512 MiB
  cap, orchestrator-verified); `:287-290,338-367` (`AudioBufferCache.entries` is an
  unbounded `HashMap`; `retain_project_media` at `:377-395` drops only *unreferenced*
  paths); tempo cache likewise; `crates/daw-ui/src/media.rs:99-110` queues a decode for
  every referenced path. Corroborated by Subagent 9.
- **Confidence:** Verified mechanism, Likely trigger scale.
- **Reachable path:** Project referencing 24 distinct silent stereo FLACs, each 22 min
  @48 kHz (~63.4M frames, under the per-clip cap; ~1–3 MB on disk; ~500 MiB decoded
  each) — possible because clips-per-track is uncapped (previous finding). On open the
  loader decodes all → ~12 GiB RAM → OOM abort. The same file under two path spellings
  decodes twice (cache key is the literal path string).
- **Impact:** Crash on open; steady-state blow-up on legitimate large projects (no
  eviction except project switch).
- **Fix direction:** Byte-budgeted LRU over `entries`/`tempo_audio` (e.g. ≤1–2 GiB),
  canonical-path keys, and/or split the peaks-only display cache (8 KB/buffer) from PCM.
  Test: cache 3 × 600 MiB buffers with a 1 GiB budget fixture; assert eviction and
  bounded RSS while waveforms still draw.

### P1 — “≥1 instrument track” invariant broken on load and by track deletion

- **Where:** `crates/daw-core/src/model.rs:972-997` (sanitizer only inserts a track when
  the list is *empty*), `:1155-1164` (converts only returns *beyond* `MAX_RETURNS` back
  to instruments — if all ≤4 tracks are returns, nothing converts one back),
  `:1531-1544` (`delete_track` refuses only `len ≤ 1`). All orchestrator-verified.
- **Confidence:** Verified.
- **Reachable path:** JSON with a single return track loads sanitized with zero
  instrument tracks; or in-app: 1 instrument + 1 return → delete the instrument
  (sole UI caller `main.rs:2131` has no instrument guard). `add_clip`/`add_audio_clip`
  then refuse everywhere ("return tracks take no clips"), recording to the only track is
  dead, and the broken state round-trips through save/load forever.
- **Impact:** Unusable project until the user manually adds a track.
- **Fix direction:** In `sanitized()`, if no instrument track exists, convert the first
  return (or append a fresh instrument track). In `delete_track`, refuse deleting the
  last instrument track. Tests: all-return JSON fixture; delete-last-instrument fixture.

### P1 — MIDI import silently drops CC, pitch-bend, aftertouch, programme change, channel and time signature

- **Where:** `crates/daw-core/src/midi.rs:108-136` (only NoteOn/NoteOff handled;
  `_ => {}` at `:133` — orchestrator-verified); `:156` (tracks with no notes dropped
  entirely); `ImportedMidi` (`:24-28`) has no time-signature field; export (`:230-297`)
  writes notes only, reassigning channel = track index.
- **Confidence:** Verified.
- **Reachable path:** Import any expressive SMF — e.g. PPQ-480 Format 1 with CC64
  sustain, CC1 mod, pitch-bend, programme change and a `FF 58` time-signature meta —
  then export to `.mid`: all expression data gone, no warning (UI status at
  `project_files.rs:769-776` reports only track counts).
- **Impact:** Silent musical data loss on the import→export round trip.
- **Fix direction:** Either model per-track CC/pitch-bend in `ImportedMidi` (with
  channel preservation), or at minimum surface "N controller/bend events were dropped"
  in the import status and adopt the file's time signature. Test fixture: SMF with
  CC64 + 2 pitch-bends + programme change → assert preserved or explicitly reported.

### P1 — Installer script forwards the GitHub token to download hosts, with no integrity verification

- **Where:** `scripts/install-free-clap-plugins.ps1:47` builds
  `Authorization: Bearer $env:GITHUB_TOKEN` into shared `$headers`, then `:67` and `:90`
  reuse `$headers` for release-asset downloads (`browser_download_url` → redirect to
  `objects.githubusercontent.com`/S3). No checksum/signature anywhere (`:51-55` picks the
  newest matching asset from the last 15 releases unpinned; `:69` `Expand-Archive`
  unvalidated; `:88` installer `.exe` to a predictable `%TEMP%\<asset-name>` path,
  deleted only on the success path at `:93`; `:92` executes it unverified).
  Orchestrator-verified by reading the script.
- **Confidence:** Verified (header reuse, no hashing); token-on-redirect forwarding
  mechanics Likely (depends on PS 5.1 vs PS 7 redirect handling — but the initial
  asset-host request already carries the bearer header). Rated P1 by Subagent 10,
  P2 by Subagent 5; consolidated as P1 with Likely confidence because the leaked
  credential’s scope is the user’s token.
- **Reachable path:** `GITHUB_TOKEN` set → run script → token sent to every asset
  download host/CDN. A compromised upstream release (or malicious zip) is extracted
  and, for `-IncludeInstallers`, executed with no verification.
- **Impact:** Credential leakage; supply-chain code execution.
- **Fix direction:** Send `Authorization` only to `api.github.com`; strip it for asset
  downloads. Pin SHA-256 per asset in `free-clap-plugins.json` and verify before
  extract/run; GUID temp dir for installers, cleanup in `finally`. Proof: fake token
  against a local mock redirector — header absent on hop 2; tampered-zip fixture fails
  verification.

## P2 findings

Each bullet is one finding (Where / path / impact compressed); fix directions follow the
same pattern as above. All were traced to reachable paths by their lens agents.

- **P2 — `PluginTail` is collected then never read; built-ins report no tail.**
  `clap_host.rs:457,505,635-647` stores the tail extension and sets `tail_changed`;
  grep shows no `tail.get()` reader anywhere (orchestrator-verified). Built-ins register
  no tail extension (`framework.rs:233-241`). Export length comes solely from the user
  `tail_secs` clamped 0–10 s (`export.rs:286-291`); freeze inherits the default 1.5 s
  tail and bakes it into clip length (`track_render.rs:115-122,193-218`), so every later
  FullSong export ends 1.5 s late. *Fix:* store per-node tail frames at activation,
  implement tail reporting in Reverb/Delay/Chorus, export tail = max(user, longest
  mounted), freeze length excludes export tail.
- **P2 — Multi-port CLAP plug-ins are silently misrouted (only port 0 connected).**
  `clap_host.rs:1608-1635` collects all ports without using `IS_MAIN`/sidechain flags;
  processing fills only `in_bufs.first()` (`:1489-1495`) and reads back only
  `out_bufs.first()` (`:1552-1564`). Sidechain/aux inputs are fed silence forever (a
  sidechain compressor never ducks); multi-output instruments lose all but the first
  output. *Fix (minimum):* reject/warn at mount for ≠1 in/out port, as with the latency
  cap. Proof: test plug-in with a marker on port 1.
- **P2 — A failed effect still reports its latency, shifting its dry audio early.**
  `clap_host.rs:1258-1264` returns `latency_samples` regardless of `start_failed`;
  process error passes dry through (`:1565-1574`); graph sums unconditionally
  (`graph.rs:261-277`). The track then plays early by exactly the failed effect’s
  latency (up to 65,536 frames). *Fix:* latency 0 when `start_failed`; latch bypass on
  process error.
- **P2 — Automation/hand values are never clamped to the plug-in’s current spec.**
  `push_param_event` sends raw `f64` (`clap_host.rs:1284-1291` — also Subagent 6);
  lane ranges are a stored snapshot kept across rescan (`model.rs:1131-1141` checks only
  finiteness). A plug-in update that shrinks a range leaves lanes sending out-of-spec
  values forever (built-ins self-clamp; third-party behaviour undefined). *Fix:* capture
  the spec table in the node at activation, clamp in `push_param_event`, refresh lane
  ranges on rescan/load.
- **P2 — Live pitch-bend and sustain never reach CLAP-dialect-only instruments.**
  Hardware bend/CC are forwarded only as MIDI bytes and only when the plug-in supports
  the MIDI dialect (`graph.rs:1186-1198` → `clap_host.rs:2062-2072`); no CLAP
  pitch-bend event type exists in the host. Notes arrive; wheel/pedal silently do
  nothing. *Fix:* queue a CLAP `PitchBendEvent` for CLAP-dialect nodes.
- **P2 — Native plug-in GUI edits mutate the project with no history step (and no lane-Off).**
  `clap_sync.rs:116-119` snapshots state-dirty blobs into the project + dirty flag with
  no `record_snapshot`. Ctrl+Z then undoes the *previous unrelated* edit, and the next
  discrete edit bakes the knob turn into its before-snapshot — never independently
  undoable. Same lane-fight as the P1 above for automated params. (Subagent 8.)
- **P2 — Non-history mutations leave a stale redo stack.**
  Redo is cleared only in `history.rs:72,96`. Bypasses: GUI blob snapshot
  (`clap_sync.rs:117`), recording auto-arm (`recording.rs:297,310` — also changes
  `armed` in saved JSON with no dirty flag or undo step), `ensure_valid_next_id()`
  inside `sync_project_to_engine` (`main.rs:796`). Edit → Undo → turn a GUI knob or
  press Record → Redo silently overwrites that change. *Fix:* `discard_redo()` (or
  record) at every such site; auto-arm must set discrete/dirty like every other
  `set_track_armed` caller.
- **P2 — Loop can be re-enabled mid-recording via rulers/Ctrl+L; `heard_tick` then misplaces notes at the wrap.**
  Recording start disables the engine loop (`recording.rs:349`) and transport Loop/seeks
  are gated, but ruler loop drags (`timeline.rs:2328-2411`, `piano_roll.rs:1948-1971`)
  and Ctrl+L (`timeline.rs:3167-3181` → `SetLoopEnabled(true)`) are not. `heard_tick`
  (`recording.rs:922-934`) extrapolates linearly with no loop handling: notes at the
  restart land a full loop too late and second-pass notes overlay first-pass ticks.
  Confidence Likely (needs a runtime ordering pass). *Fix:* gate `loop_changed` while
  `recording.session.is_some()`, and/or wrap the extrapolated sample in `heard_tick`.
  Numeric: loop 0..15,360 ticks @120 BPM/48 kHz = 0..384,000 samples; event 200 frames
  after a telemetry publish at 383,900 actually sounds at wrapped sample 100 (tick 4);
  before fix, heard = 384,100 → tick 15,364. Error = 15,360 ticks = 2.0 s.
- **P2 — Tempo edits during count-in desync engine clicks from the UI flash (and playback).**
  Count-in freezes `beat_samples` from scalar BPM at start (`metronome.rs:83-92,145-161`;
  caller `graph.rs:1250-1260`); the UI flash recomputes live from the tempo map
  (`recording.rs:169-188`). Transport BPM and the tempo lane are not disabled while
  counting. Pre-roll beats are also wrong-by-construction across a tempo change before
  the start tick (Subagent 2 worked the numbers: true span 120,000 samples vs computed
  192,000 in its example). *Fix:* gate tempo edits during count-in or restart it; drive
  the flash from engine telemetry.
- **P2 — Tempo and record-source can be edited mid-take.**
  BPM DragValue (`transport.rs:528-544`) and the record-source control (`:354-363`) are
  not gated by an active session; `tick_at_ns`/`heard_tick` use the *current* tempo map
  (`recording.rs:194-198,922-934`) and audio clip length is computed with the map at
  finish (`:682-689`). A mid-take tempo drag computes MIDI ticks across two maps and
  retroactively rescales the audio clip. *Fix:* disable those controls while recording,
  or snapshot the tempo map at record start.
- **P2 — Escape cannot cancel a count-in or discard a take; panic leaves held notes open.**
  Escape routes only to `panic_all_notes` (`keyboard_input.rs:68-70,125-126`), which
  clears held computer-key notes without `record_note_off` (`recording.rs:823-828`);
  `finish_recording(commit=false)` has **zero callers** — every caller passes `true`.
  Escape during count-in: recording proceeds. Escape mid-take intending discard: the take
  later commits, including QWERTY-held notes closed at the end tick with inflated
  durations. Corroborated by Subagents 4 and 7. *Fix:* innermost-first Escape routing;
  with a session active and no dialog owning Escape, `finish_recording(false)` and close
  held notes at the panic tick.
- **P2 — No Escape routing at all: double-actions and dead Escape by draw order.**
  There is no `route_escape`. Global Esc→panic runs at `main.rs:1378`, *before* the
  Shortcuts window, CLAP editor, Audio Settings and file dialogs (`:2495-2513`);
  `blocks_editor_keys` (`project_files.rs:62-72`) does not cover `show_shortcuts` or the
  CLAP editor. Result: Esc with Shortcuts open both panics notes *and* closes the window;
  Esc in Export/Missing-Media/Audio/Tempo dialogs does nothing (egui `Window` does not
  self-close on Esc — the user must find the X). *Fix:* central `route_escape` consumed
  innermost-first (rename → popup → palette → dialog → panic/recording).
- **P2 — Recovery dialog identifies neither the project nor the snapshot time, yet Discard permanently deletes the snapshot.**
  Snapshot stores `origin` only — no name/timestamp (`project_files.rs:100-104`);
  `discover()` picks newest by mtime across all projects/sessions (`:148-184`); dialog
  text is generic (`:545-575`); Discard deletes the file (`:610-612`). A user who
  believes it is a stale/other snapshot can irreversibly delete the wrong project’s only
  recovery copy. *Fix:* store `saved_at`, show path + project name + formatted time
  before Recover/Discard.
- **P2 — Media paths: wrong-file heuristic on load, absolute retention on Save-As, no Collect-All.**
  `resolve_project_paths` (`project_files.rs:1122-1151`): `:1128`
  `from_project.exists() || !relative.exists()` keeps the *CWD-relative* path if the
  project-relative one is missing but a same-named file exists under the launch
  directory — a different `kick.wav` there is silently played/exported as the project’s
  audio. `finish_save` (`:275-299`) relativizes only paths under the *destination*
  folder, so Save-As elsewhere keeps absolute paths into the old folder; import stores
  picked absolute paths with no copy (`media.rs:241-246`). *Fix:* resolve relative
  references only against the project folder (missing ⇒ `MissingMedia`); relativize on
  Save-As against the source location; add copy-on-import or Collect All & Save.
- **P2 — Load silently truncates bounded fields, or wholly rejects on unknown enum variants.**
  Silent: tracks >16 dropped (`model.rs:971`), effects >4 (`:1119`), param lanes >8
  (`:1138`), excess returns converted to instruments *after* their clips/CLAP instrument
  were cleared (`:1145-1164`) — and `replace_project` then records the truncated project
  as the clean saved state (`project_files.rs:249-251`, orchestrator-verified), with the
  status just "Opened …". Fragile: `SynthPatch`/`AdsrParams`/`TransportState`/`Track`/
  `MidiNote` core fields have no `#[serde(default)]`; an unknown `Waveform`/`TrackKind`
  variant aborts the whole load with a raw serde message. Triangulated by Subagents
  4, 5 and 3. *Fix:* return truncation warnings from `from_json` and show them on open;
  `#[serde(default)]` on leaf fields, fallback parsing for enums with safe defaults.
- **P2 — SMF parsing has no size/track/note caps; far-apart events corrupt on export.**
  `midi.rs:180-183` reads the whole file then parses per-event with no caps; PPQ=1
  rescale (`:87-88,311-316`) multiplies ticks ×960; export clamps each delta to
  `u28::MAX` but keeps `prev_tick` at the true tick (`:267-270`), compressing all later
  positions; tempo export casts unclamped `60e6/bpm` to `u24` (`:216-220`). A ~50-byte
  crafted SMF creates a clip of ~5×10¹¹ ticks; two notes 300M ticks apart round-trip to
  the wrong positions. *Fix:* cap input bytes/tracks/notes/max tick (reject with
  `MidiFileError`); split long export deltas into multiple events so cumulative time is
  exact.
- **P2 — Tempo adoption on MIDI import uses a notes-only test and a synthesized default.**
  `has_existing_notes` checks `clips[].notes` only (`model.rs:1551-1564`) — audio-only
  projects get their base BPM overwritten; `midi.rs:169-171` synthesizes
  `Some(DEFAULT_BPM)` when only later tempo points exist, then adopts it as if authored.
  Contradicts the "musical content = notes **or** audio" rule (the underlying
  rescale-on-import bug itself is fixed — see Checked-OK). *Fix:* include
  `audio_clips`/`frozen`/`trimmed_notes` in the test; distinguish authored tick-0 tempo.
- **P2 — Forged OS-clipboard paste: no size cap, no sanitisation, overflow panics/wraps.**
  `clipboard.rs:52-55` decode is unbounded `serde_json::from_str`; `:209`
  `(top + entry.track_offset)` plain `+`; `:354-360` `end.div_ceil(bar) * bar` plain
  `*` (overflow near `u64::MAX`: debug panic, release wrapped clip length); pasted clips
  are never passed through `sanitized()` (pitch 255, velocity 0, NaN clip gain reaching
  the graph unclamped). Triangulated by Subagents 2, 5 and 8. *Fix:* cap text size
  (e.g. 4 MiB) and counts in `decode`; clamp pasted data as `sanitized()` does;
  `saturating_add`/`checked_mul` at `:209,356`.
- **P2 — Backend honesty: input list never invalidated on backend change; failed switches leave stale selections; input errors never route to settings.**
  Backend change calls `start_audio_device(picked, None)` (`audio_settings.rs:51-53`);
  inputs are listed once per session (`:112-116`); on success `available_inputs` is not
  refreshed, on failure selections revert to the old backend while `audio_host = None`
  (`main.rs:638-658`); input-open errors are a status string only
  (`recording.rs:509-511`). The settings readout shows rate/channels/backend but not the
  device (`audio_settings.rs:106-108`). *Fix:* refresh hosts/outputs/inputs and clear
  `inputs_listed` on every `start_audio_device` outcome; show the actually-opened device.
- **P2 — Closing Audio & MIDI Settings via the header toggle leaks the Test Input stream.**
  The early return when `!show_audio_settings` skips cleanup (`audio_settings.rs:12-14`);
  cleanup is reached only via the window X path (`:249-252`); the header toggle flips the
  flag directly (`main.rs:1774-1777`); `update_live_input` then keeps the stream open
  indefinitely (`recording.rs:531-553`). Invisibly hot microphone. (The X path is correct
  and properly preserves live monitoring/recording streams.) *Fix:* clear
  `input_testing` whenever the window is hidden.
- **P2 — Missing-media export errors evaporate.**
  Any settings tweak resets `ExportState::Finished` to `Idle` (`project_files.rs:920-922`);
  Locate/Export-Anyway exists only inside the dialog (`:952-990`); a render finishing
  with the dialog closed sets no status message (`:341-355`); relinking one file clears
  the entire missing list (`media.rs:291`, `project_files.rs:188-195`). The destination
  file itself is untouched (engine refuses before staging). *Fix:* reset only on
  destination change; remove only the relinked path; persistent status error with a
  reopen/Locate action.
- **P2 — Command/CLAP/MIDI rings drain unbounded at the top of every callback.**
  `graph.rs:997-1001` drains all three rings with `while let Ok(..) = rx.pop()` and no
  count/time budget (orchestrator-verified entry); expensive variants inside the drain
  include plug-in stop/reset (`graph.rs:1504-1516`, `clap_host.rs:1949-1951`) and
  sequence swaps. A stalled-then-released UI can present hundreds of commands inside
  the one callback that must also fill the device buffer. *Fix:* budget drains per
  block (the `started_ns` at `graph.rs:997` already exists), transport-critical commands
  always immediate.
- **P2 — Plug-in start/stop runs lazily on the RT thread inside a live callback.**
  `clap_host.rs:1525-1532` runs `start_processing()` on first block after a swap;
  symmetric stop in `retire_clap_garbage` (`graph.rs:1506`). Convolution/sampler
  plug-ins that load IRs/samples in start can blow that block’s deadline (2.7–5.3 ms at
  128–256 frames). Partly inherent to CLAP, but the cost lands concentrated in one
  deadline-bearing block. Confidence Likely (plug-in-dependent). *Fix:* measure with a
  slow-start test plug-in; at minimum regression-test start-once/`start_failed` latch.
- **P2 — Legacy (non-prepared) swap paths do unbounded/quadratic work on the RT thread.**
  `sequencer.rs:265-270` scans remaining events per sounding voice; non-indexed
  `chase_at` (`:577-590`) is quadratic; legacy `render_track_audio_clips`
  (`graph.rs:1699-1705`) iterates all clips per track per chunk. Latent: the current UI
  never sends `SwapSequence`/`SwapAudioClips` (only the prepared variants), but the
  public `Command` variants remain. *Fix:* delete the legacy variants or route them
  through `PreparedSequence::new` at the graph boundary.
- **P2 — Telemetry seqlock reader spins unboundedly on the UI thread.**
  `command.rs:647-652`: `while generation & 1 != 0 { spin_loop(); continue; }` — no
  bound, yield or fallback, called every frame (`main.rs:1252`). If the audio thread is
  preempted mid-publish — or panics there (see P0) — the UI spins at 100%, potentially
  starving the audio thread. *Fix:* bounded spin then `yield_now`/sleep-and-retry, or
  return the previous snapshot.
- **P2 — Plug-in state is saved on the UI thread while the audio thread may be inside the same plug-in.**
  `clap_sync.rs:147` `save_state()`, called every frame when dirty and from
  `start_audio_device` **before** the old stream is dropped (`main.rs:620-623`).
  A plug-in that locks shared state in both `save` and `process` can block the RT thread
  behind the UI or race internally. Confidence Unknown (plug-in-dependent; built-ins use
  atomics and are unaffected). *Fix:* drop the audio host before snapshotting on device
  switch; verify against a locking test plug-in.
- **P2 — Stale Mixer `editor_focus` after opening a project from the file picker.**
  `replace_project` forces the Piano Roll tab but never touches `editor_focus`
  (`project_files.rs:263`); picker results apply at end-of-frame (`main.rs:2513`), so the
  tab-change correction (`main.rs:2006-2008`) never fires. New project: timeline and
  piano-roll shortcut guards are both false — Delete/arrows/Q/Ctrl+A dead until the user
  clicks a pane. Same for recovery restore. *Fix:* `editor_focus = EditorFocus::Timeline`
  in `replace_project`.
- **P2 — `Ctrl+Shift+D` (duplicate track) is advertised in Mixer/Piano Roll focus but dead there.**
  Handler exists only in the timeline under `owns_shortcuts` (`timeline.rs:2636-2644`);
  advertised by the palette (`command_palette.rs:25`), the Shortcuts window
  (`main.rs:1135`) and the Mixer context menu (`mixer.rs:314-324`); `keyboard_input.rs`
  handles only `Ctrl+T` for Mixer. *Fix:* handle it in `keyboard_input.rs` like `Ctrl+T`.
- **P2 — Palette “Toggle volume automation” flips the flag but never reveals the lane.**
  `command_palette.rs:200-204` only toggles `enabled`; the timeline `A` button and header
  menu also `automation_view.insert(track_id, Volume)` (`timeline.rs:851-861,1102-1111`).
  The command appears to do nothing (and silently no-ops for frozen tracks). *Fix:*
  mirror the `A` button.
- **P2 — Create-clip paths inconsistently focus the Piano Roll; Delete then deletes the clip.**
  Palette “Create MIDI clip” (`command_palette.rs:187-196`) sets only the tab; the
  tab-change logic then assigns Timeline focus — so Delete deletes the whole clip and
  Q/arrows/`1-2-3` are dead in the editor the user is looking at. Focus visibility is
  weak (`pane_focus_frame` is a no-op, `theme.rs:1843-1845`; only a 6 px heading dot
  indicates ownership). *Fix:* set `EditorFocus::PianoRoll` in the palette arm.
- **P2 — Arrow keys with the arrangement ruler focused both seek and move clip selection.**
  Ruler seeks on `key_pressed_once(ArrowLeft/Right)` (`timeline.rs:2236-2244`);
  `navigate_clips` fires on the same events later in the frame (`:2713-2721`);
  `key_pressed_once` ignores consumption and neither handler consumes. Confidence
  Likely (needs a manual focus run). *Fix:* ruler handler consumes, or skip navigation
  when the ruler has focus.
- **P2 — Dragging notes/clips/automation recompiles and reindexes the *entire* sequence every frame.**
  `main.rs:717-720,2431-2433` → `compile_sequence` (`model.rs:2058-2146`: flatten all
  notes, sort, clone automation) → `PreparedSequence::new` (`command.rs:106-155`:
  HashMap + interval sort) per drag frame. At ~32k notes that is ~64k-event sorts at
  60 fps for a one-clip edit. UI-side coalescing (`engine_commands.rs:44-65`) only helps
  while the ring is full. (Subagent 9.) *Fix:* throttle sequence sync during drags
  (≤30 Hz, always on release) or patch only the edited clip’s events.
- **P2 — Undo/redo tooltip labels recomputed for all ≤100 snapshots every frame.**
  `main.rs:1611-1618,1631-1640` builds both label lists unconditionally; each label
  zip-compares tracks and linearly finds clips (O(C²) per track, `history.rs:119-296`).
  Steady CPU/battery burn scaling with history depth × clips², for a tooltip usually
  not hovered. *Fix:* cache keyed by (undo_len, redo_len, snapshot identity), or
  `last()`/`first()` label-only APIs.
- **P2 — Every edit frame deep-clones the touched track (COW granularity cliff).**
  `frame_before = project.clone()` per edit-capable frame (`main.rs:1383-1387`) shares
  track `Arc`s, so the first mutation that frame `Arc::make_mut`s (`shared.rs:54-58`)
  a copy of the *entire Track* (all clips/notes/strings) — every drag frame. The project
  clone itself is cheap (≤16 Arc bumps); the cliff is track-granularity COW plus a deep
  equality scan per discrete edit. Compounded by the inspector dereferencing
  `active_track_mut()` unconditionally every draw (`main.rs:521-535`,
  `track_inspector.rs:122`), which unshares the selected track each snapshot cycle —
  defeating commit `9256a32`’s intent on the default-open inspector. *Fix:* finer COW
  granularity (`Vec<Shared<Clip>>`), gesture snapshot taken once at drag-start, read-only
  inspector sections via `project.track()`.
- **P2 — Full audio-schedule rebuild per audio-affecting frame.**
  `media.rs:99-131` rebuilds HashSets, tempo renders and interval sorts over *all*
  clips per dirty frame (`main.rs:2434-2444`), including O(C×W) warning dedup
  (`audio_file.rs:506-508`). Dragging one audio clip costs O(total audio clips).
  *Fix:* resync only when clip set/order/tempo inputs change; lighter commands for
  gain/fade-only edits.
- **P2 — DSP (standalone `.clap`): Chorus and Compressor permanently poison on one non-finite sample.**
  Chorus writes unclamped input into its feedback buffer (`chorus.rs:95-104`); with
  feedback 0, `NaN*0` rewrites NaN forever — a NaN tick every ~43 ms until `reset()`.
  Compressor: Inf → `gain_to_db(Inf)=Inf` → next finite sample makes the `reduction`
  integrator NaN permanently (`compressor.rs:83-95`, `dsp.rs:11-13`); NaN input is safe
  only by accident (`f32::max` semantics). In-app ingress is sanitised between nodes
  (`clap_host.rs:1555-1562,1665-1667`), so this bites on the standalone-bundle foreign-
  host path (`overdaw-clap`, `plugins/README.md:19-20`). *Fix:* sanitise dry input and
  clamp buffer writes (as Delay already does, `delay.rs:106-110`); guard/clamp the
  compressor integrator. Tests: NaN/Inf burst → finite output, tail dies.
- **P2 — Plug-in Delay ping-pong is L/R asymmetric.**
  `delay.rs:108-109`: `input_l` gets the `dry_r·c/2` crossfeed but `input_r` is missing
  the symmetric `dry_l·c/2` term. A right-only impulse’s first echo appears *left*.
  The master delay does this symmetrically (`fx.rs:336-337`). Intent Unknown; code
  arithmetic Verified. *Fix:* add the missing term or document/test the intended law.
- **P2 — Clip (and monitor) sample-rate conversion decimates with no anti-alias filter.**
  `graph.rs:1625,1647,1656-1657,1725-1738` (Hermite at stepped positions),
  `audio_input.rs:312-325` (linear). 192 kHz → 48 kHz steps 4 source samples per output
  sample; content above 24 kHz folds in-band (30 kHz → 18 kHz alias). Upsampling is
  fine. Confidence Likely (math verified; audibility Unknown — needs an ear). *Fix:*
  decimation low-pass/polyphase resampler when ratio > 1.
- **P2 — Drums trigger reads stale parameters for notes at offset 0.**
  `drums.rs:149-151,223` reads cached `self.params`, refreshed only in `render`
  (`:340`); framework handles events before any render segment at the same offset
  (`framework.rs:436-438,470-481`). A state/automation change coincident with a hit at
  sample 0 plays that hit with previous/default tune/decay — including the first hit
  after project load in export (the empty priming render does not refresh params).
  *Fix:* pass current params into `note_on` or a `sync_params` hook before dispatch.
- **P2 — Engine synth oscillator phase wraps once per sample: explodes above Nyquist-ratio pitch at low sample rates.**
  `synth.rs:490-493` (`if phase>=1 { phase-=1 }`); at pitch 127 @8 kHz, inc ≈ 1.568 →
  phase grows ~0.568/sample → saw output ≈5×10⁴ after 1 s (master soft-clip squashes it
  live; Float32 track export preserves it). Reachability is narrow (8–12.5 kHz device;
  the export UI limits to ≥44.1 kHz) — hence P2, not P1. Related dead code:
  `Synth::set_sample_rate` (`synth.rs:127-138`) has zero callers and drops `bend_ratio`.
  *Fix:* `phase = phase.fract()`; test pitch 127 saw @8 kHz for 1 s → bounded output.
- **P2 — `assert_no_alloc` coverage holes on the RT path.**
  Covered well (graph render incl. CLAP mount/retire, rack, master reverb, five kernels).
  Not covered: Compressor kernel (`daw-plugins/lib.rs:374-395` — the one kernel with
  per-sample smoothed params), `Synth::render_add` directly, `Metronome::render/mix_into`,
  `MonitorFeed::add_into`, `StereoDelay`/`StereoSvfFilter` standalone,
  `CompensationDelay::process`, `BuiltinProcessor::process` glue for
  Chorus/Reverb/Delay/FmKeys, the param-automation queue path, mono/>2-channel renders.
  Triangulated by Subagents 1, 6, 10. *Fix:* wrap one render loop per kernel/block in
  `assert_no_alloc` (the harness pattern exists); add mono/3-channel render tests.
- **P2 — Untested untrusted-input paths: malformed MIDI, non-WAV audio, `import_midi` adoption, recovery snapshot.**
  `midi.rs` has 2 tests (round-trip, rescale) — no truncated/SMPTE/absurd-delta fixture
  (`import_midi_bytes:68-73` error arms untested). `audio_file.rs` tests decode **only
  WAV** although symphonia ships wav/flac/mp3/ogg/vorbis/pcm (`Cargo.toml:27`) — a
  features typo passes CI and breaks users’ FLAC/MP3 clips at runtime.
  `Project::import_midi` (the historical rescale-bug site) has **no test at all**.
  Recovery snapshot has no corrupt-snapshot round-trip test. *Fix:* fuzz-lite corpus
  (truncated SMF, SMPTE header, `u28::MAX` deltas), one tiny FLAC/MP3/OGG fixture each,
  `import_midi` onto an audio-bearing project asserting `duration_secs` unchanged,
  corrupt recovery JSON → dialog error not panic. (Subagent 10.)
- **P2 — CI never compiles the feature-gated backends or macOS; lockfile not enforced.**
  `.github/workflows/ci.yml:30-32` runs fmt/clippy/test on Ubuntu+Windows only, floating
  `stable`, no `--locked`, no feature matrix. Features `asio`/`jack`/`pipewire`/
  `realtime`/`realtime-dbus` (`daw-engine/Cargo.toml:9-13`, forwarded in `daw-ui`) and
  the macOS `cfg` paths are never type/link-checked; a cpal upgrade breaking `jack`
  passes CI green. (There is no `cfg(feature=…)` in-tree, so the risk is cpal API drift,
  not dead branches.) *Fix:* feature-matrix jobs (jack+libjack-dev on Ubuntu, asio on
  Windows, at least `cargo check` on macOS), `--locked` everywhere, actions pinned by SHA.

## P3 findings (grouped; each item Verified unless marked)

**Recording / export / files**
- `AtomicFile` has no parent-directory fsync — a just-committed save/export can vanish
  on power loss despite a success status — persists 0600 permissions (owner-only in
  shared folders), and killed writers leave `.tmp*` staging orphans with no sweep
  (only recovery locks are swept). `file_io.rs:25-37`, `plugin_worker.rs:54-56`. *Fix:*
  fsync parent dir on Unix, umask-respecting mode, sweep stale OverDAW staging temps.
- WAV-export overwrite consent is frozen at picker time (`project_files.rs:691,749-753`):
  pick an existing file, wait while another app replaces it, click Export → the newer
  file is overwritten with no re-confirmation. The reverse direction is safely refused
  by `persist_noclobber`. Core `export_project_to_midi_file` hardcodes `overwrite: true`
  (`midi.rs:305-308`; the UI path does not). Likely (needs interleaving).
- Failed settings autosave is recorded as persisted and never retried
  (`main.rs:577-589,1322-1327`): set `persisted_settings` only on `Ok`. The write itself
  is atomic; the change is silently abandoned until another setting changes.

**Timing**
- `tick_delayed_by` returns the loop-*end* tick when delay is an exact multiple of the
  loop length (`sequencer.rs:359-362`); the congruence case is untested. Worked example
  (Subagent 2): loop 480..1440 ticks, playhead tick 490, delay 4850 → before: tick 1440;
  after (`behind==0 → start`): tick 480.
- Snap convention differs by gesture: create/paste floor (`snap_tick_floor`) vs
  move/quantize/resize/loop-edge nearest (`snap_tick`). Raw tick 400 on a 240-tick grid:
  created at 240, jumps to 480 on the next quantize (Δ = 125 ms @120 BPM/48 kHz).
- No triplet grid, no swing, no Ctrl snap-bypass (grep-verified absence); the 60-tick
  minimum note length is absolute in the piano roll and recording — a 10 ms staccato
  becomes 31 ms @120 BPM. 8th-triplet = 320 ticks vs nearest 240 grid = 80 ticks of
  error (41.7 ms @120 BPM).
- `Sequencer::set_bpm` silently no-ops on non-constant tempo maps (`sequencer.rs:126-136`);
  unreachable from the UI today (UI sends only `SwapTempoMap`) — remove it or rescale.
- Extreme tick values from hand-edited projects/clipboard are unclamped on load
  (display bars wrap via `as u32`, `main.rs:2832`; export silently compresses — see P2
  SMF item). *Fix:* clamp/saturate tick fields in `sanitized()`.

**CLAP / plug-ins**
- Frozen-track sends: the mixer disables send editing for frozen tracks claiming "the
  engine bypasses its filter and sends" (`mixer.rs:632-635`), but the engine taps sends
  unconditionally after fader gain (`graph.rs:720-753`) — existing send levels on a
  frozen track still feed returns. Wrong UI premise either way.
- No double-click-to-default reset in the CLAP parameter editor (`clap_ui.rs:642-659`)
  or for built-in synth/filter params (`theme.rs:1790-1799` → `reset=None`), although
  `ClapParamInfo.default_value` exists (`clap_host.rs:121`). Faders/sends/clip gain do
  reset correctly. (Subagents 3 and 7.)
- Editor show-failure leaves `gui_open=true` (`clap_host.rs:959-968` — set before
  `show`, never cleared on error); the next toggle closes instead of retrying.
- Export continues silently after a non-latency plug-in restart mid-render: any restart
  resets DSP history (reverb tails, oversampling state); only latency changes abort
  (`export.rs:402-404,441-490`).
- Capped-latency warning is a one-shot status expiring after 5 s with no persistent
  indicator; `list_params` trusts the plug-in’s count for `Vec::with_capacity`
  (`clap_host.rs:1042-1043` — ports are capped at 64, params are not); GM drum map is
  partial — 26 of 128 keys sound, GM 54/58/60–81 are silent no-ops despite "General
  MIDI drum map" claims (`drums.rs:64-82`). Metronome `clear_delay` fills 262,145
  samples on the audio thread at every stop/seek (`metronome.rs:95-96`).

**DSP**
- Soft-clip ceiling (`graph.rs:1556-1568`) is mathematically sound (0.85→0.85,
  1.0→0.964, 1.5→0.99995, ∞→1.0) but has **zero direct unit tests**; master peak is
  taken pre-clip (`:1086-1093`) while the meter latch only fires ≥0.999/1.0 and the bar
  clamps at 0 dB, so soft-clip distortion from −1.41 dBFS is invisible until late; and
  full-mix export `peak_amplitude` is post-clip/post-clamp (`export.rs:544-554`), so a
  +10 dB-hot render reports ≤1.0, indistinguishable from clean. *Fix:* direct table
  test; report pre-clamp peak alongside file peak.
- Reverb comb writes are unbounded: sustained resonant input at Size=1 is bounded only
  at ~36× full scale steady-state (Subagent 6’s worked DC arithmetic); only the impulse
  case is tested (<4.0 at defaults). Compressor makeup (+24 dB) and Drums Level (+6 dB,
  peaks ≈1.60×FS) feed the same unbounded family. *Fix:* clamp comb writes as Delay
  does; sustained-tone worst-case test.
- Denormal tangents: plug-in SVF (`dsp.rs:91-102`), chorus/delay lines and master-delay
  `tanh` writes never flush — silent tails can burn ~100× flops/sample pre-FTZ for
  minutes (delay fb≈0.9 needs ~830 repeats to reach 1e−38). The engine SVF, reverb combs
  and synth declick do flush correctly. Magnitude hardware-dependent (Unknown).
- Unsmothed parameters zipper at block boundaries: drums Drive/Level, delay
  Feedback/Ping-pong, reverb Size/Damping, chorus Rate/Spread/Feedback, FmKeys
  Brightness/Ratio/ADSR/tine/detune, engine waveform switch, metronome gain. FmKeys
  voice stealing also resets env/phases with no declick (engine synth declicks steals;
  the 9-note test only steals silent voices). Audibility Unknown (ear). Compressor gain
  smoothing and the graph 10 ms gain slew are the done-right contrasts.
- Host sends unclamped, possibly non-finite params to third-party plug-ins (see P2
  spec-clamp item; DSP lens’ framing). Built-ins are protected by framework clamping.
- `Smoothed` helper has no test at all; the spec-sanity test
  (`daw-plugins/lib.rs:184-189`) covers only 4 of 6 plug-ins — a bad Reverb/Delay spec
  (default out of range, duplicate id) passes CI today (both are in-range as written).

**UI / focus / DPI**
- Inspector track-name rename *commits* on Escape instead of cancelling
  (`track_inspector.rs:151-168`, via `lost_focus()`); every other rename cancels.
- CLAP param-filter text never clears on Escape, close, or plug-in switch
  (`clap_ui.rs:29,50,572,579`); `theme::search_field` is dead code implementing none of
  this either (`theme.rs:917-968`).
- Shortcuts window is non-resizable, centre-anchored, 3-column (`main.rs:1192-1208`) —
  wider than a 640 pt viewport (960 px @150%) with no horizontal scroll; palette modal
  has fixed width/height with no whole-modal scroll (`command_palette.rs:63-64,96-97`);
  Missing Media window has no `max_height` at all (`project_files.rs:1027-1036`).
  Confidence Unknown/Likely — needs a manual 960×600 @125%/150% capture run (the
  `OVERDAW_CAPTURE_*` harness exists, `capture.rs:78-85`). The recent viewport-based
  dialog heights are present and look correct at 100%.
- Palette can be queued behind a dialog and pop up later (`main.rs:1492-1495,1754` vs
  `command_palette.rs:51-53`); F1 toggles Shortcuts unconditionally — while typing and
  over the guard modal (`main.rs:1602-1604`); header search tooltip promises "commands,
  tracks, and plug-ins" but searches commands only; F1’s table groups Q-quantize under
  "both editors" though it is piano-roll only; the Audio Settings "Release All Notes
  (Esc)" tooltip names a key that is blocked while that window is open.
- Hover-only track delete button shifts the track name (`timeline.rs:992-1016` — R/In/
  M/S/A correctly always allocate); the conditional "Clear Clip Lights" row jumps the
  mixer layout ~28 pt when clipping first occurs (`mixer.rs:157-190`); transport
  captions at 9 pt contradict the theme’s "zero sub-10 pt text" rule (`theme.rs:153` vs
  `transport.rs:488,524,573,608`); widespread per-widget hardcoded `Color32::from_rgb`
  painters bypass the shared palette.

**Undo / clipboard / automation**
- Clearing all points (or deleting the last) leaves the lane `enabled` and showing
  "Read" (`timeline.rs:3872` et al.; inaudible but persisted); editing points on an Off
  lane never re-enables it except via empty-lane adds (`timeline.rs:3736-3758`).
- Typing in transport/note-editor value boxes creates one undo step per keystroke
  (`transport.rs:540-544,666-674,739-743`; `piano_roll.rs:1149-1156`) — the
  text-focus-as-gesture helper `track_slider_undo` (`main.rs:2717-2729`) exists but
  these sites don’t use it.
- Automation lane identity is positional (`AutoParam::Plugin(u8)` = vec index,
  `timeline.rs:52-53`); removing a plug-in shifts indices and the lane can silently
  retarget a different parameter. Key lanes by `(slot, param_id)`.
- History cost is count-capped (100) with no byte bound; dedup/dirty checks deep-compare
  whole projects after unsharing (`history.rs:11,66-73,150-155`; `main.rs:2755`).
  Fine for realistic projects (≤16 tracks); Likely only.
- No code shifts automation points on clip move/trim/split/delete, and there are no
  Touch/Latch/Write modes (binary Read/Off only). Whether points should follow clips is
  a design question the audit flags Unknown, not a defect per se. Paste-to-frozen
  statuses ("Pasted 0 clips") are misleading (`clipboard.rs:201-215`).

**RT thread / perf (small)**
- Redundant latency/automation recomputation per sub-chunk on the RT thread
  (`graph.rs:245-253,390-451,587,1068,1141-1144`): `latencies()` re-run per
  inter-event span; cache once per callback, recompute only when a `SetNode`/bypass
  drained. Bounded by `MAX_TRACKS=16` — headroom loss on small buffers, not a cliff.
- Degenerate tiny loops multiply per-callback sequencer work: each wrap of a 1-tick
  loop (25 samples) runs full release + resync + chase (`sequencer.rs:493-512`); a
  1024-frame block contains ~41 wraps. User-reachable via ruler drag. Likely; measure
  with the DSP-load meter.
- `monotonic_ns()` clock read three times per callback (`graph.rs:997,1113,1121`) —
  negligible individually; reuse the end-of-block read.
- O(n²) selection patterns: `selected_notes: Vec<u64>` with per-note `contains`
  (`piano_roll.rs:166,2145,2151`), per-id linear model searches inside drag loops
  (`model.rs:1788,1811,1833`), timeline `selection: Vec<ClipRef>` `contains` per clip
  per frame. Select-all-then-drag at 5,000 notes ≈ 25M compares/frame by arithmetic.
  *Fix:* `HashSet<u64>` selections; batch model ops scan once against a set.
- Always-on per-frame full-project scans (timeline clip loops, transport minimap,
  ghost notes, automation-lane point iteration + per-frame `Vec` allocation) even for
  off-screen content; bodies are culled, scans are not.
- Export renders from tick 0 discarding the prefix (`export.rs:388-416`), decodes all
  media fresh in the subprocess (`:308-311`), serialises the whole project JSON per job
  (`plugin_worker.rs:175-186`); bounce/clip-process are serial and single-threaded.
  CLAP scan is serial subprocess-per-bundle, 15 s worst per hung bundle, no overall
  deadline (runs off-thread, so UI stays responsive).

**Tests / build**
- Weak/brittle tests: `switch_and_dropdown_render_cleanly` asserts nothing
  (`theme.rs:2814-2834`); pixel-coordinate UI tests (`timeline.rs:5133-5134`,
  `piano_roll.rs` fixed `pos2(112,160)`) will churn at the next layout change — they sit
  exactly where the M3 port landed; `DawApp::new()` in tests starts a real audio device
  (`main.rs:335`) — passes headless CI only because failure is graceful.
- Build hygiene: floating `@v4`/`@stable` action/toolchain refs (`ci.yml:20-29`);
  theme-wide `#![allow(dead_code)]` (`theme.rs:13`) disables dead-code detection for the
  whole file under `-D warnings`; built-in descriptor URL is `https://github.com/overdaw`
  vs host `https://overdaw.local`; only `overdaw-clap` sets `publish = false`.
- `build-overdaw-clap.sh` creates `~/.clap` *before* the Darwin check (stray dir + error
  on macOS); neither build script passes `--locked` or verifies the artifact.
- Architecture: `daw-engine` exposes 13 `pub mod`s (`lib.rs:5-16`) so the UI imports
  `daw_engine::clap_host::{…}` internals directly; `timeline.rs` mixes hit-test/drag/
  paint in one `ui()` (the per-frame scans above are a consequence — no clip index can
  be maintained inside that flow); `main.rs` frame flags (`sequence_dirty`,
  `discrete_edited`, …) are scattered across panes — a pane forgetting a flag silently
  loses undo/sync (Subagent 8 verified every current setter; the mechanism is the risk).

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | At risk | Core alloc-free/lock-free paths verified under `assert_no_alloc`; but P0 panic isolation absent, unbounded drains, lazy plug-in start on RT |
| Timing & tempo | Healthy | Conversions round-trip, loop chasing exact, BPM clamped everywhere; P2 count-in/loop-record edges, P3 snap/triplet gaps |
| CLAP & built-in plugins / PDC | At risk | Steady-state PDC single-counted and tested; but P0 isolation, P1 latency-change silence, P2 tail/multi-port/failed-latency |
| Recording, export & file safety | At risk | Atomic core for projects/exports/settings is sound; takes are not (P1 guards, P1 atomicity), render watchdog missing (P1) |
| Persistence & formats | At risk | Sanitisation/migrations/missing-media strong; no load caps (P1), cache unbounded (P1), silent truncation (P2) |
| DSP correctness | At risk | In-app hardened by host sanitiser + clamping; standalone kernels poison on non-finite (P2), resampling/decimation and stale drums params (P2) |
| UI focus, shortcuts & DPI | At risk | Typing safety and most wiring verified; no Escape routing, stale-focus and dead-shortcut P2s, DPI overflow Unknown |
| Undo / clipboard / automation | At risk | Central snapshot mechanism verified across all panes; GUI-edit history hole, lane-Off missing (P1), clipboard overflow (P2) |
| Perf & scalability | At risk at scale | Bounded and clean at realistic sizes (≤16 tracks); drag-time recompiles/clones/labels are O(project) per frame (P2) |
| Tests & CI | Healthy, with gaps | 215 tests pass, fmt/clippy clean; `assert_no_alloc` holes, WAV-only audio tests, untested MIDI adoption, CI feature/macOS blind spot (all P2) |

## Checked and OK (consolidated — examined, no finding)

- **RT core:** CPAL callback does nothing but render; no locks/prints/IO/allocations on the
  callback path (grep-verified); garbage retirement never drops on RT (16-slot ring then
  intentional leak + counter); synth/sequencer/FX/metronome/input/MIDI callbacks all
  guarded; device/sample-rate switching rebuilds the engine per device.
- **Timing:** tick↔sample round-trips tested incl. extreme BPM; tempo-map boundary
  anchoring uniform; loop wrap fires loop-end NoteOff exactly once; audio clips keep
  exact seconds across tempo edits and MIDI import (historical bug fixed); playback
  metronome has zero cumulative drift.
- **PDC steady state:** track/return/master arithmetic single-counted with numeric
  impulse tests (`graph.rs:3077,3158,3203`); per-stage automation delays verified;
  bypass reports latency 0 matching its output; frozen tracks excluded consistently;
  no built-in limiter/EQ/oversampler latency sources exist to double-count (the
  architecture map’s Eq/Limiter/Sampler/`loudness.rs` entries are phantom).
- **File safety core:** `AtomicFile` stage-then-commit used for project save, recovery,
  settings, exports, scan blacklist (failure leaves the prior file intact, tested);
  export refuses project/media/plugin destinations incl. hardlinks; torn JSON never
  half-replaces the open project; unknown JSON fields ignored; legacy migrations
  (missing fields, legacy single `clap_effect`, track colours) present and tested.
- **Values on load:** BPM, tempo points, IDs (zero/duplicate repair), volumes/pans/ADSR/
  filter/master-FX/clip gains/fades/sends/param lanes all clamped to finite ranges.
- **Recording non-Escape paths:** Record/Space/Stop/palette all finish-or-cancel through
  one wrapper; count-in cancel creates no clip/WAV; empty/short takes create no clip;
  deleting or freeze-rendering the recording track is refused mid-take.
- **Undo mechanism:** per-frame `frame_before` clone + diff guard + gesture coalescing
  covers timeline, piano roll, mixer, inspector, transport, palette, tempo lane,
  automation, imports, clip-process and track-render completions; undo/redo resync
  engine, CLAP state and param caches correctly (subject to the P2 holes above).
- **Clipboard (non-forged):** return/deleted-track targets remapped or refused with
  tests; fresh IDs incl. trimmed-note linkage; cut copies before deleting.
- **Panic surface otherwise:** ~23 production `unwrap`/`expect` (vs ~481 in tests),
  zero production `panic!`/`todo!`, 2 justified `unsafe` blocks with SAFETY comments
  and a search-path trust check before the mount load; no `transmute`.
- **Dependencies:** `daw-core` depends only on serde/midly/tempfile/same-file (zero
  driver/UI deps, as designed); symphonia features minimal; `Cargo.lock` committed;
  both font licences present (SIL OFL 1.1).
- **UI typing safety:** DAW shortcuts are gated by `text_edit_focused()` with live-input
  release; focused sliders consume their own arrows; most renames cancel on Escape
  (inspector exception is the P3 above); save-guard and recovery modals cannot be
  bypassed by keyboard.

## Recommended sequence

1. **Batch A — stop losing takes (hours, contained).** Recording-session guards on
   project replacement/window-close/undo-Escape (P1 take guards, P2 Escape/discard,
   P2 auto-arm dirty+redo); atomic, retryable take writes via `AtomicFile` (P1 take
   atomicity). Add the guard tests Subagents 4/7/8 specified. Highest value per line.
2. **Batch B — render watchdog (hours).** Deadline from spawn + heartbeat progress +
   track-render cancel (P1 export watchdog). The plumbing (`child()` timeout, cancel
   polling) already exists; this is wiring, not design.
3. **Batch C — plug-in isolation (days).** `catch_unwind` around process/start on the
   audio thread + failed-node latching (P0), mount-path isolation decision documented
   (P1/P0 mount half), unbounded-drain budgets (P2). Prove with a panicking test
   plug-in. Expectation-setting: segfaults remain fatal in-process.
4. **Batch D — automation correctness (days).** Lane-Off on hand edit (P1), spec-clamp
   of outgoing param values (P2), native-GUI history steps + redo hygiene (P2s),
   multi-port mount warning and failed-effect latency (P2s).
5. **Batch E — latency-change silence + tail (days).** Cursor-adjust `CompensationDelay`
   instead of reset (P1); read/store/report `PluginTail`, built-in tail reporting,
   freeze-length fix (P2).
6. **Batch F — untrusted-input caps (days).** Project-load caps + decode-cache byte
   budget + instrument invariant + truncation warnings (P1×3, P2); SMF caps and exact
   long-delta export (P2); clipboard decode caps/sanitisation (P2); installer token +
   checksum pinning (P1, script-only, can land independently any time).
7. **Batch G — MIDI expression (days–weeks).** CC/pitch-bend/programme/time-signature
   through import→model→export, or honest dropped-events reporting as the interim step
   (P1). This is a data-model change; sequence it after the caps in Batch F.
8. **Batch H — drag/perf (measure first).** Instrument the three P2 drag costs with a
   32k-note fixture harness, then throttle sequence sync, cache undo labels, and take
   the gesture snapshot once at drag-start. Do **not** split `timeline.rs` /
   `piano_roll.rs` before the indexing work (HashSet selections, clip-interval index)
   that the split would enable — blast radius first, refactor last.
9. **Ear/device/manual passes (human).** Count-in desync, loop-record wrap, latency-
   change silence audibility, decimation aliasing, zipper noise, denormal CPU, DPI at
   960×600 @125–150%, plug-in start/stop spikes, device-switch pops. Several P2s stay
   `Unknown` until these happen.
10. **CI hardening (independent, any time).** Feature-matrix + macOS check jobs,
    `--locked`, pinned actions (P2 CI item).

## Not checked

- **No GUI/ear/device run was performed by any agent or the orchestrator.** All
  audibility, DPI/visual, focus-acquisition, and device-switch items are therefore
  `Likely`/`Unknown` as marked. In particular: decimation aliasing audibility, zipper
  noise, denormal CPU cost on target hardware, Shortcuts/palette overflow at
  125–150% scaling, ruler-focused arrow double-firing, and CPAL drop semantics on
  device switch (incl. the `jack`/`asio`/`realtime` paths).
- **No deliberately misbehaving plug-in was executed.** The P0 rests on verified
  absence of isolation (grep + call-site reads), not on a reproduced crash.
- **Feature-gated builds were not compiled** (`--features jack/asio/pipewire/realtime`)
  and **macOS was not built** — the same blind spot flagged as the P2 CI finding.
  Commands run cover default features on Linux only.
- **Prior-audit re-verification:** `AUDIT_FINDINGS.md` does not exist in this tree, so
  there was nothing to re-verify item-by-item. Untracked `audit/2026-12-08/` (00–11)
  and `DEEP_ANALYSIS-2026-12-08*.md` from earlier today were **not** used as evidence
  and not re-verified; this report supersedes neither — reconcile manually if wanted.
- **`Cargo.lock` and font binaries** were inventoried by name/size, not read entry by
  entry. Two font `LICENSE.txt` files were read (SIL OFL 1.1).
- **Test-module tails** of the god-files were grep-sampled rather than line-read by the
  perf lens (Subagent 9); the UI lens (Subagent 7) and safety lens (Subagent 10) did
  read them. Subagent 1 did not finish `timeline.rs` beyond line ~1111, `theme.rs`, or
  the `main.rs` remainder — covered by Subagents 7/10.
- Power-loss durability (P3 `AtomicFile` parent fsync) is filesystem-dependent and was
  reasoned, not tested.

## Appendix — metrics

`scripts/metrics.ps1` fails under Linux pwsh (see header). Equivalent regeneration
(Python, orchestrator, 2026-12-08). Counts are **leads**, not findings — the traced
sites behind them are the findings above.

```
tracked files=80 rs=60
daw-core       files= 10 LOC=  6209 tests=56
daw-engine     files= 14 LOC= 13019 tests=81
daw-plugins    files=  9 LOC=  2260 tests=12
daw-ui         files= 26 LOC= 25925 tests=67
overdaw-clap   files=  1 LOC=     6 tests=0

largest:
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

ALL:
  unsafe {               10
  lock()                 4
  Mutex|RwLock           5
  alloc-shaped           717
  unwrap                 504
  expect                 42
  panic/todo             10
  TODO/FIXME             0

RT crates (daw-engine + daw-plugins):
  unsafe {               10
  lock()                 4
  Mutex|RwLock           5
  alloc-shaped           136
  unwrap                 237
  expect                 9
  panic/todo             2
  TODO/FIXME             0
```

Production-code split (Subagent 10, splitting at `#[cfg(test)]`): ~23 production
`unwrap`/`expect` of the 504 total (≈481 in tests); **0** production `panic!` (all 10
hits are test assertions; the 2 RT panic/todo hits are `clap_host.rs:2939` and
`graph.rs:1891`, both test code); **2** production `unsafe` blocks, both
`PluginEntry::load` in `clap_host.rs:317,752` with SAFETY comments and a trust check.
The 4 `.lock()` calls are the `midi_in.rs` handoffs (`:126,130,282,283`) — `try_lock`
in the callback, plain `lock()` only on UI-side connect/disconnect. TODO/FIXME: none
in any `.rs` file.

Per-crate `#[test]` counts by file (grep): daw-core — model 30, time 8, tempo 7,
history 3, command 2, midi 2, shared 2, file_io 1, intervals 1. daw-engine — graph 24,
export 10, sequencer 9, clap_host 8, fx 7, audio_edit 6, audio_file 4, synth 4,
metronome 3, audio_input 3 (1 ignored: `live_input_captures_frames`, needs a device),
tempo_clip 2, midi_in 1, host 0, lib 0. daw-plugins — lib 8, dsp 2, compressor 1,
framework 1, all other kernels 0 (covered via lib.rs). daw-ui — timeline 18,
piano_roll 13, theme 9, clipboard 5, main 4, transport 4, mixer 3, engine_commands 2,
project_files 2, recording 2, app_settings/clap_ui/clip_edit/clip_process/track_render
1 each, and 0 in audio_settings, capture, clap_sync, command_palette, keyboard_input,
media, midi_input, plugin_worker, status_bar, tempo_lane, track_inspector.
overdaw-clap — 0 (packaging shim).

Git state at audit time: HEAD `9dbdb8e`; `git status --short` shows only untracked
`.opencode/`, `audit/`, `DEEP_ANALYSIS-2026-12-08*.md` (and this report). Recent
commits concentrate risk where they landed: the M3 UI port (`92727ab`, `4d15b0d` —
pixel-coordinate tests sit here), the `DawApp` split (`eb199bf`), COW track sharing
(`9256a32` — 1 unit test for a semantics change touching undo everywhere), per-stage
automation latency reads (`f534323`, well tested), monitor drift (`679f8e2`), and
Wayland plug-in windows (`e8f7ca3`, runtime-unverifiable in CI).

— End of report. Ten-subagent synthesis; P0/P1 re-verified by the orchestrator
against tree `9dbdb8e`; fmt/clippy/tests green at audit time (215 passed, 1 ignored).

---

# Part II — Full agent reports

The ten subagent reports below were produced for this audit and are reproduced in full, with headings shifted one level for nesting. Original per-agent paths are named in the provenance notes inside each report.

## Agent 01 — Real-time audio thread

- **Mode / scope:** `subsystem:realtime`, checklist 1 only (skill `daw-deep-analysis`). Deep audit of the CPAL output/input callback call graph (`host.rs`, `graph.rs`, `sequencer.rs`, `synth.rs`, `fx.rs`, `clap_host.rs`, `metronome.rs`, `audio_input.rs`, `midi_in.rs`, `daw-plugins/*`, `daw-core` lock-free types), plus lock-ordering/atomics with UI, plugin-worker, media/track-render, recording and MIDI threads. Other checklists (timing correctness, persistence, UI focus, undo) are other subagents' lenses; files were skimmed only where they touch the RT path.
- **Prompt/file-count discrepancy:** brief said 56 `.rs` files; the tree actually contains **60** (verified with `find crates -name '*.rs'`). All 60 were opened; list below.
- **Tree:** `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog scroll heights". `git status --short` at start (and unchanged at end, apart from other subagents' `audit/` outputs and cargo `target/`):
  ```
  ?? .opencode/
  ?? DEEP_ANALYSIS-2026-12-08-codex.md
  ?? DEEP_ANALYSIS-2026-12-08-synthesis.md
  ?? DEEP_ANALYSIS-2026-12-08.md
  ```
  The three untracked repo-root `DEEP_ANALYSIS-2026-12-08*.md` files were **not trusted and not overwritten**; one was spot-checked only for its header (it audits a different commit, `f8258ab` in a detached worktree, so its line numbers were not reused).
- **Commands run:**
  - `PATH="$HOME/.cargo/bin:$PATH" cargo test -p daw-plugins -p daw-engine --lib` → **pass**: daw-engine 80 passed / 0 failed / 1 ignored (`audio_input::tests::live_input_captures_frames`, needs a device); daw-plugins 12 passed. (shell `PATH` lacked cargo, hence the prefix.)
  - Systematic grep/python scans for alloc/lock/unwrap/log patterns over pre-test code in `daw-engine`, `daw-plugins`, `daw-core` (leads only; each hit traced by reading).
  - Read the installed `clack-host`/`clack-common` sources for `access_shared_handler`, `AudioPorts`, `EventBuffer` (external evidence, paths cited).
  - **Not run:** `cargo fmt --check`, `cargo clippy`, workspace-wide `cargo test`, `scripts/metrics.ps1` (PowerShell script; Linux session), any `--features jack/asio/pipewire/realtime` build, any live-device/ear check. See "Not checked".
- **References read:** `.opencode/skills/daw-deep-analysis/references/architecture-map.md`, `checklists.md`, `report-template.md`; root `Cargo.toml` and all five crate `Cargo.toml`s.

### Files read (60 `.rs` + 6 `Cargo.toml`)

Deep = read essentially all non-test code (tests read or skimmed as noted). Skim = opened, RT-relevant sections/greps read, rest skimmed for cross-links. Do not treat "Skim" as deep-read.

| File | Depth |
| --- | --- |
| `crates/daw-core/src/command.rs` | Deep |
| `crates/daw-core/src/file_io.rs` | Deep |
| `crates/daw-core/src/history.rs` | Skim (1–170) |
| `crates/daw-core/src/intervals.rs` | Deep |
| `crates/daw-core/src/lib.rs` | Deep |
| `crates/daw-core/src/midi.rs` | Skim (header + structure; not RT) |
| `crates/daw-core/src/model.rs` | Skim (constants, `automation_value`, `compile_sequence`, limit greps) |
| `crates/daw-core/src/shared.rs` | Deep |
| `crates/daw-core/src/tempo.rs` | Deep |
| `crates/daw-core/src/time.rs` | Deep |
| `crates/daw-engine/src/audio_edit.rs` | Skim (1–260) |
| `crates/daw-engine/src/audio_file.rs` | Skim (1–540) |
| `crates/daw-engine/src/audio_input.rs` | Deep |
| `crates/daw-engine/src/clap_host.rs` | Deep (1–3028; test-plugin impls ~2300–2600 skimmed) |
| `crates/daw-engine/src/export.rs` | Skim (1–600 deep-ish; tests skimmed) |
| `crates/daw-engine/src/fx.rs` | Deep |
| `crates/daw-engine/src/graph.rs` | Deep (all 3287 lines) |
| `crates/daw-engine/src/host.rs` | Deep |
| `crates/daw-engine/src/lib.rs` | Deep |
| `crates/daw-engine/src/metronome.rs` | Deep |
| `crates/daw-engine/src/midi_in.rs` | Deep |
| `crates/daw-engine/src/sequencer.rs` | Deep |
| `crates/daw-engine/src/synth.rs` | Deep |
| `crates/daw-engine/src/tempo_clip.rs` | Deep |
| `crates/daw-plugins/src/chorus.rs` | Deep |
| `crates/daw-plugins/src/compressor.rs` | Deep |
| `crates/daw-plugins/src/delay.rs` | Deep |
| `crates/daw-plugins/src/drums.rs` | Deep |
| `crates/daw-plugins/src/dsp.rs` | Deep |
| `crates/daw-plugins/src/framework.rs` | Deep |
| `crates/daw-plugins/src/keys.rs` | Deep |
| `crates/daw-plugins/src/lib.rs` | Deep |
| `crates/daw-plugins/src/reverb.rs` | Deep |
| `crates/daw-ui/src/app_settings.rs` | Deep |
| `crates/daw-ui/src/audio_settings.rs` | Deep |
| `crates/daw-ui/src/capture.rs` | Deep |
| `crates/daw-ui/src/clap_sync.rs` | Deep |
| `crates/daw-ui/src/clap_ui.rs` | Skim (1–140 + greps) |
| `crates/daw-ui/src/clipboard.rs` | Skim (header + greps) |
| `crates/daw-ui/src/clip_edit.rs` | Skim (header + greps) |
| `crates/daw-ui/src/clip_process.rs` | Deep |
| `crates/daw-ui/src/command_palette.rs` | Skim (header + greps) |
| `crates/daw-ui/src/engine_commands.rs` | Deep |
| `crates/daw-ui/src/keyboard_input.rs` | Deep-ish (1–240) |
| `crates/daw-ui/src/main.rs` | Skim (100–219, 600–779, 795–868, 1210–1299 + greps) |
| `crates/daw-ui/src/media.rs` | Deep |
| `crates/daw-ui/src/midi_input.rs` | Deep |
| `crates/daw-ui/src/mixer.rs` | Skim (header, meter greps) |
| `crates/daw-ui/src/piano_roll.rs` | Skim (header + greps) |
| `crates/daw-ui/src/plugin_worker.rs` | Deep |
| `crates/daw-ui/src/project_files.rs` | Skim (100–179, 380–439, 1060–1119 + greps) |
| `crates/daw-ui/src/recording.rs` | Deep |
| `crates/daw-ui/src/status_bar.rs` | Skim (header + greps) |
| `crates/daw-ui/src/tempo_lane.rs` | Skim (header + greps) |
| `crates/daw-ui/src/theme.rs` | Skim (header) |
| `crates/daw-ui/src/timeline.rs` | Skim (header + greps) |
| `crates/daw-ui/src/track_inspector.rs` | Skim (600–673 + greps) |
| `crates/daw-ui/src/track_render.rs` | Deep |
| `crates/daw-ui/src/transport.rs` | Skim (1–260 + greps) |
| `crates/overdaw-clap/src/lib.rs` | Deep (6 lines) |

Cargo: root, `daw-core`, `daw-engine`, `daw-plugins`, `daw-ui`, `overdaw-clap` — all read.

### Executive summary

1. The core render path is genuinely well-built: preallocated scratch (8192 frames), fixed voice/track/effect caps (16 tracks, 4 returns, 4 effects, 16 synth voices/track), `rtrb` queues everywhere, zero alloc/lock/log hits in pre-test code of the callback path, and `assert_no_alloc` coverage on the main graph/CLAP paths (tests pass).
2. Top risk 1: device switch / engine teardown drops still-mounted CLAP nodes without `stop_processing`/`deactivate` — a CLAP contract violation that can crash or leak with strict third-party plugins (P1).
3. Top risk 2: one callback can drain a whole sync burst (~130 commands incl. up to ~80 CLAP detachments, each calling third-party `stop_processing` on the RT thread) — unbounded work per block (P1).
4. Top risk 3: the sequencer splits rendering at every note-event boundary, multiplying fixed per-chunk costs and CLAP `process()`/`flush()` calls; dense MIDI is unbenchmarked (P1, Likely).
5. Secondary: quadratic legacy sequence-swap/chase paths (library-only today), multi-hundred-KB buffer fills triggered mid-block (seek/stop, FX bypass), no RT thread priority in the default build, and several callback blocks with no `assert_no_alloc` test.
6. No P0 found. Most important next fix: make CLAP detach/teardown bounded per block and stop-first on device switch.

### Callback call graph

Output callback (CPAL device thread), entry `crates/daw-engine/src/host.rs:279-284` (error callback: atomic increment only, `host.rs:282-284`):

```
host.rs build_stream closure
└─ graph.rs AudioEngine::render_interleaved_with (991-1116)
   ├─ monotonic_ns() x1 (997)                      [daw-core command.rs:24-27]
   ├─ flush_garbage_overflow (998, 1519-1536)      [bounded: 2×16 slots, break on first full]
   ├─ drain_commands (999, 1217-1413)              [rtrb cmd_rx pop-loop — UNBOUNDED, see P1-2]
   │  ├─ mixer.upsert/remove/routing, synth/filter param sets (fixed 16 slots)
   │  ├─ sequencer.swap_* / swap_tempo_map (1277-1410)
   │  ├─ retire_garbage / retire_clap_garbage (1491-1517) → node.stop_processing() (1506)
   │  └─ metronome cancel/start (1235-1264), mixer.reset_compensation (1268/1272)
   ├─ drain_clap_commands (1000, 1415-1481)        [rtrb clap_cmd_rx pop-loop — UNBOUNDED]
   │  ├─ ClapPluginRack::swap_node (clap_host.rs:1901-1925) → retire (stop_processing)
   │  ├─ refresh_instrument_notes → sequencer.restore_track_notes → chase_at (1483-1489)
   │  ├─ set_bypassed → node.reset() (clap_host.rs:1945-1954)
   │  └─ SetMonitor: replace Box<MonitorFeed>, old → monitor_garbage_tx or mem::forget (1467-1475)
   ├─ drain_midi_events (1001, 1147-1215)          [rtrb midi_rx pop-loop, ≤512 queued]
   ├─ per chunk (≤8192 frames, or ≤256 with automation, 1021-1025):
   │  ├─ TrackMixer::apply_automation (390-451)    [per lane; param_sent capped 128, early-return 419-421]
   │  └─ metronome.begin_block (1035) → inner loop split at count-in end (1039-1056)
   │     └─ Sequencer::process_block (sequencer.rs:375-518)
   │        ├─ chase_at on seek/play/loop (430-432, 553-592)
   │        ├─ events at exact samples → TrackMixer::note_on/off (516-567)
   │        │    ├─ Synth::note_on/off (synth.rs:190-305; fixed [Voice;16])
   │        │    └─ ClapPluginRack::queue_note_on/off (clap_host.rs:2032-2072; EventBuffer cap 256)
   │        └─ TrackMixer::render_chunk (graph.rs:569-774) — called PER EVENT GAP
   │           ├─ Metronome::render (metronome.rs:132-190)
   │           ├─ per track ×16: Synth::render_add (synth.rs:390-514)
   │           ├─ render_track_audio_clips → Prepared/Legacy visit → hermite_at (graph.rs:1580-1738)
   │           ├─ MonitorFeed::add_into (audio_input.rs:283-327) if monitored track
   │           ├─ StereoSvfFilter::process_block (fx.rs:128-197)
   │           ├─ ClapPluginRack::process_instrument_add / process_effect_in_place
   │           │    (clap_host.rs:2087-2169) → ClapAudioNode::process_block (1455-1575)
   │           │    ├─ ensure_processing_started() → plugin start_processing (1526)
   │           │    ├─ plugin process() with preallocated port buffers (1506-1545)
   │           │    └─ bypassed: flush_bypassed → params.flush_active (1427-1442)
   │           ├─ CompensationDelay::process ×3/track (fx.rs:31-49)
   │           └─ gain smoothing, sends→returns, peaks (734-768)
   ├─ StereoDelay::process_block (fx.rs:272-349), StereoReverb::process_block (494-543)
   ├─ Metronome::mix_into (metronome.rs:194-206)
   ├─ interleave + soft_clip + gain smoothing (1079-1104)
   └─ publish_telemetry (1118-1145) → SharedTelemetry::publish seqlock (command.rs:546-600)
      + monotonic_ns() (1121), record_dsp_load (1113-1114)
```

Adjacent RT-ish threads feeding/leaving the callback:

```
CPAL input callback (audio_input.rs:210) → Capture::push (157-185)
  → rtrb producer (recording ring, sr×2×4 s) → UI drains (recording.rs capture_audio_input)
  → rtrb monitor producer (8192 fr) → MonitorFeed consumed IN output callback (above)
OS MIDI thread (midir, midi_in.rs:243-275) → parse + monotonic_ns (260) → rtrb engine/record rings
  (try_lock handoff only, 248/253)
UI thread → EngineCommands/ClapCommands (engine_commands.rs, VecDeque pending + coalescing)
  → rtrb rings (512) → drained in callback (above); flush per frame (main.rs:1243-1244)
UI thread ← telemetry.read_and_reset_peaks seqlock read (command.rs:625-680), garbage_rx drains
          (main.rs:1247-1250, clap_sync.rs:16-43)
Worker threads (media decode media.rs:45, track-render track_render.rs:131, clip-process
  clip_process.rs:161, CLAP scan clap_ui.rs:115/+plugin_worker subprocess, recovery
  project_files.rs:398, export thread project_files.rs:1079 → plugin_worker subprocess →
  export.rs own AudioEngine offline) → std::mpsc to UI only; never touch callback state.
```

Per-block bounds that **do** hold (checked): scratch/clip/return/CLAP buffers sized `MAX_BLOCK_FRAMES=8192` (`graph.rs:26,189-240,230`); tracks ≤16 (`model.rs:15`), returns ≤4, effects ≤4/track, param lanes ≤8/track with `param_sent` capped at 128 (`graph.rs:237`); synth voices fixed `[Voice;16]` (`synth.rs:9,90`); CLAP events capped 256/node (`clap_host.rs:42,1285,1301,1339`); held sequencer notes capped 64/node (`clap_host.rs:1139,1304`); garbage overflow fixed 16+16 slots with `mem::forget` fallback instead of freeing on RT (`graph.rs:1491-1517`).

### Findings

#### P1 — Device switch drops mounted CLAP plugins without stop/deactivate

- **Where:** `crates/daw-ui/src/main.rs:615-631` (`audio_host = None` at 623, then `clap.mounted.clear(); clap.instances.clear()` at 629-631); contrast the correct path `crates/daw-ui/src/clap_sync.rs:16-43` + `crates/daw-engine/src/clap_host.rs:1092-1096` (`deactivate_node`), and the fallback comment at `clap_host.rs:1582-1591`.
- **Confidence:** Verified (code sequence + clack-host contract) for "stop/deactivate is skipped"; **Unknown** whether a given third-party plugin crashes on it (needs a device + a strict plugin).
- **Reachable path:** Audio & MIDI Settings → pick another backend/output, or Reconnect (`audio_settings.rs:51-53,81-83,95-98`) → `start_audio_device` → dropping `AudioHost` drops the CPAL stream and, with it, the callback-owned `AudioEngine` and every still-mounted `ClapAudioNode` **on the UI thread**. `PluginAudioProcessor::Started` is dropped without `stop_processing()`; then `LoadedClapPlugin`/`PluginInstance` are dropped. clack-host documents that a started processor must be stopped and handed to `deactivate` before the instance is dropped, otherwise the instance is never deactivated/destroyed cleanly (its `Drop for PluginInstance` leaks when the Arc is not sole-owned, and destroys raw otherwise). Nodes already retired into `clap_garbage_rx` *are* drained correctly at `main.rs:624` — only still-mounted nodes are lost. The same drop order applies on app exit (field order in `DawApp`).
- **Impact:** switching output device (or quitting) with third-party CLAP plugins mounted can crash the app, wedge the plugin's editor/audio state, or leak plugin resources/file handles; built-ins likely survive (their `destroy` is trivial), which is why this can pass manual testing.
- **Fix direction:** before `audio_host = None`, push `SetNode{None}` for every mounted slot, flush, wait for the callback to drain them into `clap_garbage_rx` (bounded poll using telemetry/garbage counts), during which `retire_clap_garbage` already calls `stop_processing` on the audio thread; only then drop the stream and deactivate instances. Prove with a test-plugin that records `stop_processing`/`deactivate` call order (the test harness in `clap_host.rs:2184+` can assert this), plus a manual device-switch run with a third-party plugin that has an editor open.

#### P1 — One callback drains an unbounded command burst, including many third-party `stop_processing` calls

- **Where:** `crates/daw-engine/src/graph.rs:1218` (`while let Ok(cmd) = self.cmd_rx.pop()`), `:1416` (CLAP queue), `:1504-1517` (`retire_clap_garbage` → `node.stop_processing()` per node); burst producer `crates/daw-ui/src/main.rs:795-858` (`sync_project_to_engine`).
- **Confidence:** Verified (code); Likely impact (dropout depends on plugin `stop_processing` cost — unmeasured).
- **Reachable path:** any project sync (load/new/undo/device restart) queues removals + ≤16 upserts + ≤16 routings + tempo/time-sig/loop/master commands + prepared sequence/audio swaps + CLAP detach/mount commands (`main.rs:799-858`, `engine_commands.rs:21-41` coalescing only collapses back-adjacent duplicates). At 16 tracks × (1 instrument + 4 FX) that is up to ~80 CLAP detachments. Commands flushed into the 512-slot ring between callbacks are all popped in the **first** command drain of the next callback, each detach running `refresh_instrument_notes` (`graph.rs:1431-1441`) and each retire calling the plugin's `stop_processing` synchronously (`clap_host.rs:1578-1580`). The same applies to `drain_midi_events` (`graph.rs:1149`, ≤512 events) and to mounts, whose cost is deferred to lazy `ensure_processing_started()` inside the first `process_block` (`clap_host.rs:1525-1532`).
- **Impact:** a single callback (10 ms at 512/48 kHz, 1.3 ms at 64 frames) absorbs dozens of third-party lifecycle calls plus swaps; user hears a click/gap/dropout exactly when switching projects/devices or undoing while playing. `stop_processing` is a CLAP audio-thread call, so it cannot simply move to the UI thread — but it must be budgeted.
- **Fix direction:** budget command draining per block (e.g. max N CLAP lifecycle ops and/or max total commands per callback, deferring the rest to a small fixed-size deferral queue in the engine, still drained in order); or spread sync bursts UI-side at a few commands per frame. Prove with a test plugin whose `stop_processing` counts calls per rendered block, asserting ≤ budget when a full 80-slot detach is queued, plus `assert_no_alloc` around the burst.

#### P1 — Sequencer splits rendering at every note event; fixed costs and CLAP calls multiply per tiny chunk

- **Where:** `crates/daw-engine/src/sequencer.rs:438-491` (render until next event, fire event, repeat); costs land in `crates/daw-engine/src/graph.rs:569-583` (metronome render, `any_solo`, `latencies()` per chunk), per-track work `graph.rs:611-769`, CLAP `process_instrument_add`/`process_effect_in_place` `clap_host.rs:2087-2169`, and bypassed-plugin `flush_bypassed` → `params.flush_active` `clap_host.rs:1427-1442` (called once per chunk per bypassed node).
- **Confidence:** Likely — the mechanism is Verified by reading; severity at real event densities is Unmeasured (no benchmark/test with dense events exists).
- **Reachable path:** playback of dense MIDI (fast arpeggios, dense imported MIDI, glissandi, many simultaneous tracks): `process_block` emits a `render_chunk` for every inter-event gap, including 1-frame gaps. Each chunk re-runs metronome rendering, solo scan (16 slots), latency computation (16 slots × linear rack scans), return binding/fills, per-track synth/filter/CLAP calls with 1-frame slices, and — for bypassed plugins with a params extension — a full `flush_active` plugin call. Automation does not help: the 256-frame automation chunk cap (`graph.rs:1021-1025`) only *adds* splits.
- **Impact:** callback CPU grows with event density, not frame count; small device buffers (64–128 frames) with dense notes can overrun even though average load looks fine. Third-party plugins also commonly perform poorly on 1–16-frame calls.
- **Fix direction:** measure first (add a benchmark/test rendering a callback with an event every 1–8 frames across 16 tracks, with and without a test CLAP plugin, asserting wall-time budget via the existing `record_dsp_load` telemetry); then coalesce: only split chunks at event boundaries for tracks that have events, render other tracks in full-chunk spans, and/or cap splits by merging sub-`N`-frame gaps while keeping events sample-accurate via the CLAP event `time` field (already plumbed: `queue_note_on(sample_offset…)` is always called with offset 0 today).

#### P2 — Legacy sequence swap and chase are quadratic on the audio thread

- **Where:** `crates/daw-engine/src/sequencer.rs:261-270` (`swap_sequence`: per active voice, linear scan of `new_sequence.events[next_idx..]`), `:576-591` (`chase_at` non-indexed branch: for each future NoteOff, reverse linear scan of all prior events).
- **Confidence:** Verified (code complexity); **app-unreachable today** — `grep` shows no UI sender of `Command::SwapSequence`/`SwapAudioClips` (UI uses `SwapPreparedSequence`/`SwapPreparedAudioClips`, `main.rs:719`, `media.rs:128`); reachable via the public `daw-engine` API and existing tests.
- **Reachable path:** library caller (or a future UI change) sends `Command::SwapSequence` → drained on RT thread → with V active voices (≤256) and E remaining events, O(V×E) comparisons in one callback; the resulting `notes_indexed=false` makes the next play/seek/loop-wrap `chase_at` O(E²/4) worst-case.
- **Impact:** multi-millisecond to tens-of-millisecond stall in a single callback on large projects — audible dropout for any embedder using the legacy command; also a trap for future maintainers.
- **Fix direction:** delete the legacy commands/paths, or make `swap_sequence` build/use `SequenceNoteIndex` like `swap_prepared_sequence` (`sequencer.rs:279-307`) and route legacy swaps through it. Prove with a test: 100k-event sequence swap completes within a small operation count (or simply assert the legacy variants are gone).

#### P2 — Large fixed-size buffer fills execute inside single callbacks (seek/stop, FX bypass)

- **Where:** `crates/daw-engine/src/fx.rs:298-303` and `:319-325` (master `StereoDelay` fills both 2-second delay lines — up to ~192k+ samples/channel at 48 kHz, more at 192 kHz — on the block where the smoothed mix first decays below threshold after bypass); `crates/daw-engine/src/fx.rs:504-510` + `480-491` (master `StereoReverb::clear`, smaller); `crates/daw-engine/src/metronome.rs:95-97` (`clear_delay` fills `MAX_CHAIN_LATENCY*2+1` = 262,145 samples, `graph.rs:49,236`) called from RT command drains on every stop/seek (`graph.rs:1265-1273`).
- **Confidence:** Verified (code + sizes).
- **Reachable path:** disable master delay while playing → the fill lands in whichever block crosses the threshold; press Stop or seek → `reset_compensation` fills ~1 MiB of metronome delay line in the drain phase of that callback.
- **Impact:** one-off CPU/cache spikes of roughly 0.4–1 MiB of memset inside a deadline-driven callback; at 64-frame buffers (1.3 ms) this is a measurable fraction of budget and evicts hot delay-line cache lines. Not a correctness bug.
- **Fix direction:** spread clears over blocks (clear a bounded slice per block), or clear lazily by generation counter (treat contents as stale until rewritten — `CompensationDelay::reset` at `fx.rs:26-29` already does cursor-only reset; apply the same trick to the metronome line, which already has a primed/cursor discipline via `mix_into`). Prove with `assert_no_alloc` + a time-instrumented test is hard in unit tests; at minimum assert the clear no longer touches the whole buffer in one call.

#### P2 — No real-time thread priority in the default build; heavy non-RT workers compete for cores

- **Where:** `crates/daw-ui/Cargo.toml:23-25` (`default = []`; `realtime`/`realtime-dbus` opt-in), `crates/daw-engine/Cargo.toml:11-13` (forwards to cpal features), `crates/daw-engine/src/host.rs:266-288` (stream built with no priority/thread configuration of its own).
- **Confidence:** Unknown (platform/backend dependent; needs a loaded-system listening test). Verified that nothing in-tree requests priority unless built with the features.
- **Reachable path:** default `cargo run -p daw-ui` on a busy machine while UI-triggered workers run: media decode thread (`media.rs:45`), track-render/clip-process threads (`track_render.rs:131`, `clip_process.rs:161`), recovery serialization thread (`project_files.rs:398`), CLAP scan threads + subprocesses (`plugin_worker.rs:35-79`, 20 ms poll loop), export subprocess (`plugin_worker.rs:130-186`). All are normal-priority and can saturate cores; the CPAL callback thread is only as prioritised as the backend default.
- **Impact:** dropouts under load (whole-project clones on undo still happen on the UI thread, decode/render/scan threads burn cores) despite the callback itself being allocation-free.
- **Fix direction:** decide per-platform policy (document/recommend `--features realtime` on Linux; check what cpal does by default on ALSA/PipeWire/WASAPI), and consider lowering worker thread priority or capping concurrency (single media loader thread already serialises decodes). Prove with a manual loaded-machine run (export + scan while playing back a dense project, watch `dsp_load`/overruns in Engine Diagnostics, `audio_settings.rs:242-246`).

#### P2 — Several callback blocks have no `assert_no_alloc` coverage (test-gap lead)

- **Where:** coverage exists at `graph.rs:1879,2003,2375,2451,2505,2532,2551,2833,2995,3056,3135,3267`, `clap_host.rs:2829,2844,2908,2989`, `fx.rs:611`, `daw-plugins/lib.rs:220,262,299,312`. **Missing** for: `Metronome::render/mix_into` + count-in path (`metronome.rs:125-206`, `graph.rs:2159` test is not wrapped); `MonitorFeed::add_into` (`audio_input.rs:283-327`, test `graph.rs:2387` not wrapped); input `Capture::push` (`audio_input.rs:157-185`, only an ignored live-device test); `Compressor` kernel render (`daw-plugins/src/compressor.rs:79-97`, test at `lib.rs:373-395` not wrapped); built-in framework param-event/mono/`flush` paths (`framework.rs:430-497,572-576` — stereo instrument+effect through the host *is* covered at `clap_host.rs:2989`, param events are not); bypassed-plugin `flush_active` with a real params extension (test plugins in `clap_host.rs:2226-2230` register no `PluginParams`, so `clap_host.rs:1431-1438` is unexercised); volume/pan/param automation render (`graph.rs:2214,1761` tests not wrapped); a single callback larger than `MAX_BLOCK_FRAMES` through `AudioEngine` (all graph tests use ≤512–2048-frame buffers per call).
- **Confidence:** Verified (grep + reading the tests); the underlying blocks look allocation-free on inspection, so this is a regression-coverage gap, not a known allocation — hence P2 as a lead, per skill rules.
- **Reachable path:** any future edit to those blocks (e.g. someone "simplifying" `MonitorFeed` or the metronome) can reintroduce allocation on the callback with no test failure.
- **Impact:** silent RT regressions; the first symptom would be user-reported crackle.
- **Fix direction:** add the missing `assert_no_alloc` wrappers listed above (they mostly need the existing test scaffolding) and one oversize-block test (e.g. 20,000-frame single callback, stereo and mono, asserting chunking + finite output + no alloc). Prove by running the new tests (they pass today, by inspection) so regressions trip them.

#### P2 — Overlapping audio clips per track have unbounded render cost, re-incurred per sub-chunk

- **Where:** `crates/daw-engine/src/graph.rs:1580-1718` (`render_track_audio_clips`: every overlapping clip is mixed per frame with Hermite interpolation, plus per-clip `tick_to_sample` conversions at `:1603-1639` on every visit); per-track clip counts are not capped at load (`crates/daw-core/src/model.rs:971,1119,1138` truncate tracks/effects/param-lanes only).
- **Confidence:** Unknown (cost is real but requires a pathological project: many clips stacked on the same track/ticks, e.g. from a hand-edited project file, clipboard paste, or import).
- **Reachable path:** project with N overlapping audio clips on one track → every render sub-chunk (see P1-3: sequencer splits multiply this) visits all N clips whose tick spans overlap the window and interpolates each per frame.
- **Impact:** linear-in-N CPU per frame on top of normal mixing; extreme stacks can overrun small buffers. Normal projects are unaffected.
- **Fix direction:** benchmark with N=100 stacked clips; if confirmed, cap or warn at load/paste, and hoist per-clip tick conversions out of the per-sub-chunk visit (cache clip sample spans in the prepared schedule the way `SequenceNoteIndex` caches note spans).

#### P3 — `monotonic_ns()` is called 3× per callback and its one-time init contract is app-only

- **Where:** `crates/daw-engine/src/graph.rs:997,1113,1121`; init contract `crates/daw-core/src/command.rs:19-27` (`OnceLock<Instant>`), satisfied by the app at `crates/daw-ui/src/main.rs:146-147` before audio/MIDI threads start.
- **Confidence:** Verified. The app path is safe (UI thread initialises first); a library embedder whose first call is the callback (or export's first `render_interleaved_f32`) pays one-time `Instant::now()` + `OnceLock` synchronisation on that thread.
- **Impact:** negligible in the app (three vDSO clock reads per block); a footgun for embedders/tests. Not a dropout risk in practice.
- **Fix direction:** compute `started_ns` once and reuse for the telemetry timestamp (or drop the per-block load measurement to once per N blocks). Prove with the existing dsp-load test (`command.rs:722-735`) still passing.

#### P3 — Telemetry seqlock reader spins without backoff; latency fields sit outside the seqlock

- **Where:** `crates/daw-core/src/command.rs:647-679` (UI reader `spin_loop` while writer generation is odd, no yield/backoff); peaks are swap-consumed *before* the seqlock read (`:626-646`, so a peak can be attributed to the adjacent snapshot — cosmetic); `publish_output_latency` stores are plain `Relaxed` outside the seqlock (`:604-607`) while readers pair them with seqlock-consistent playhead fields.
- **Confidence:** Verified (code). Writer is the RT thread; if it is preempted mid-publish, the UI thread burns a core spinning for that interval. On single-core systems this can delay the writer's rescheduling.
- **Impact:** wasted UI-thread CPU during contention; at most one-block-stale PDC value in recording-tick compensation (`recording.rs:922-934`). No torn reads/UB found — the seqlock pattern itself (Release fence + Release final increment, Acquire load + Acquire fence) is sound.
- **Fix direction:** bounded retry then yield (`std::thread::yield_now` is UI-side only, safe here), or return the previous snapshot on contention. Prove with a concurrent publish/read stress test asserting snapshot monotonicity.

#### P3 — Built-in framework panics if a kernel ever declares >16 params; the guard test omits two plugins

- **Where:** `crates/daw-plugins/src/framework.rs:200-206` (unchecked `self.values[index]`), `:436-438` (`self.params[index]` per declared param), `:84` in `drums.rs:340` (`params[..PARAMS.len()]` copy); guard test `crates/daw-plugins/src/lib.rs:184-206` checks only Drums/FmKeys/Chorus/Compressor.
- **Confidence:** Verified latent. Current counts are safe (Drums 8, FmKeys 10, Chorus 6, Compressor 7, Reverb 5, Delay 5 — read directly), so unreachable today; a future kernel with 17+ params would panic inside the host's `process()` on the audio thread.
- **Impact:** future regression becomes a callback panic (dropped device) instead of a load-time error.
- **Fix direction:** extend the test loop to all six plugins (or iterate the factory) and add a `debug_assert`/const check that `INFO.params.len() <= MAX_PARAMS` at activation. Prove by the extended test passing now and failing if a param is added beyond the cap.

#### P3 — Input-callback peak meter races UI reset (meter only)

- **Where:** `crates/daw-engine/src/audio_input.rs:181-184` (load-compare-store on `Relaxed`) vs `take_peak` swap at `:141-143`.
- **Confidence:** Verified. Single producer thread, so no lost-peak UB; worst case a taken peak is re-reported once or a new peak is masked for one read.
- **Impact:** input meter cosmetics only; recording path uses the ring buffer, not this atomic.
- **Fix direction:** use the same CAS-max loop as telemetry (`command.rs:684-706`) if it ever matters; otherwise leave.

### Checked and OK

- **Callback allocations/locks/logging (main path):** grep over pre-test code finds zero alloc-shaped calls, `.lock()`, or `println!/eprintln!` in `graph.rs` render/drain functions, `sequencer.rs`, `synth.rs`, `fx.rs`, `metronome.rs`, `audio_input.rs` callbacks, and `clap_host.rs` process/queue functions (hits are all in construction/load/scan code). All scratch/state is preallocated at engine/plugin construction (engine `graph.rs:216-241,891-949`; CLAP node buffers `clap_host.rs:1194-1230` with `EventBuffer::with_capacity(256)`). Garbage retirement never frees on RT: overflow slots + counted `mem::forget` (`graph.rs:1491-1517`).
- **Clack host shared-handler access is lock-free:** verified in installed `clack-host-0.2.0` (`plugin.rs:326-334`, `process.rs:80-90`) — direct reference + closure, no mutex; our handlers are atomics-only (`clap_host.rs:522-559,643-647`). `AudioPorts::with_input/output_buffers` reuses preallocated lists (`audio_buffers.rs:145-160`, capacity reserved +1 at `clap_host.rs:1202-1204`). `EventBuffer` is Vec-backed (`clack-common buffer.rs:51-58`): with the host's ≤256-event caps and standard-event sizes it should not grow, but this is best-effort (see Leads).
- **Bounded per-block work (normal operation):** fixed caps enumerated in the call graph; `drain_midi_events` ≤512 queued events; `apply_automation` stops at the 128-entry `param_sent` table instead of panicking (`graph.rs:419-421`); tempo lookups are `partition_point` binary searches (`tempo.rs:235-252`); prepared-sequence chase uses the interval tree (`command.rs:148-151`, `intervals.rs:36-61`, recursion depth O(log n)).
- **Panic paths on the RT path (traced reachable ones):** synth pitch clamped ≤127 before indexing (`synth.rs:191,197`), voice index from fixed array; mixer/rack slot finds use `get_mut`/position-checked indexing; CLAP output channel indexing is safe because channel counts are validated 1..=8 at activation (`clap_host.rs:1629`, mono handled at `:1553-1558`); sequencer indices maintained by `partition_point`/`get()` (`sequencer.rs:439,541-545`); `boundary - seg_start` is safe because `next_change_sample` returns the first boundary strictly after the sample (`tempo.rs:223-233` vs `sequencer.rs:410-419`); `tick_position_at_sample` subtraction is guarded by the same partition invariant (`tempo.rs:277`); float→int casts saturate rather than panic (debug == release) in tick/sample conversions (`time.rs:206-211` pattern). One `expect` pair on RT-adjacent code (`clap_host.rs:1919,1922`) is on a provably-`Some` value.
- **Block-size / sample-rate assumptions:** engine chunks any callback size into ≤8192-frame (or ≤256 with automation) sub-blocks (`graph.rs:1021-1109`); CLAP nodes clamp to their activation `max_frames` (`clap_host.rs:1464-1467,2157`); sample rate is fixed per engine instance and device switches recreate the engine (`host.rs:217`, `main.rs:615-689`); `Sequencer/Synth/filter::set_sample_rate` exist but have no callers (dead API, no mid-stream resync hazard). CLAP latency is capped at 65,536/node (`clap_host.rs:45,1181-1184`) and chain compensation clamped to preallocated delay sizes with a capped-telemetry flag (`graph.rs:245-283`).
- **Input callback:** `Capture::push` (`audio_input.rs:157-185`) does no allocation/locking/logging; ring pushes are result-ignored drops counted in `dropped` when full; channel fold uses `chunks_exact` + `get(1)` so mono/multi-channel devices cannot panic. `MonitorFeed::add_into` work per block is bounded by frames × step with backlog discard first (`:287-293`).
- **MIDI thread:** handoff `Mutex`es are only ever `try_lock`ed in the callback (`midi_in.rs:248,253`); parse indexes are length-guarded (`:61`); ring drops are counted (`:259-271`).
- **Lock ordering / deadlock:** apart from the MIDI handoff (try-lock, held only momentarily by UI connect/disconnect) there are no mutexes reachable from any audio/MIDI/input thread. UI→engine (rtrb + UI-side `VecDeque` backlog with coalescing, `engine_commands.rs:21-41`), engine→UI (telemetry atomics, garbage rings with forget-fallback) and worker→UI (`std::mpsc`, never RT) edges cannot form a wait cycle; the one implicit wait is CPAL stream drop on the UI thread during device switch, which waits for the callback to finish while the callback never waits for the UI (see P1-1 for its CLAP-lifecycle consequence, not a deadlock). `AudioBufferCache`/`Project` are never touched by the RT thread (immutable `Arc<DecodedAudio>` snapshots only).
- **Atomics:** telemetry seqlock is correctly ordered for its purpose (see P3 for polish); armed-track `Relaxed` routing is compensated by held-track note-off tracking (tested, `graph.rs:2571-2606`); plugin shared-handler atomics use Release/AcqRel consistently (`clap_host.rs:509-519,556-558`); built-in `SharedParams` relaxed atomics (`framework.rs:200-206`) can only delay a param by a block, never tear (single `AtomicU64` per slot).
- **Tests run:** `cargo test -p daw-plugins -p daw-engine --lib` passes (80 + 12, 1 ignored), including all existing `assert_no_alloc` graph/CLAP/plugin tests and the legacy audio-clip swap test — so the covered paths are allocation-free **today**, with the test plugins used there.

### Leads / Unknowns (not findings without a device, a benchmark, or a hostile plugin)

- Real third-party plugins may allocate/lock inside `process()`/`flush_active`/`start_processing`/`stop_processing` — inherent to hosting, unmeasurable here; P1-1/P1-2 quantify where OverDAW concentrates those calls.
- A plugin panic inside CLAP `process()` crosses the C ABI (abort) — no in-tree guard; standard host limitation.
- `EventBuffer` growth: clack-common warns capacity is best-effort; a plugin-side flood of output events is discarded via `OutputEvents::void()` (`clap_host.rs:1504`), input events are host-generated and capped, but a param-event size ≈ `TransportEvent` worst case should be verified by counting allocations in a soak test (never observed).
- Plugin capability inspection allocates up to 64 ports × 8 channels × 8192-frame buffers per node at activation (`clap_host.rs:1616-1634,1194-1201`) — a hostile/buggy plugin could force ~16 MiB per node on the UI thread. Activation-time only.
- `Smoothed::next` (`daw-plugins/src/dsp.rs:126-132`) latches NaN forever if a foreign host sends a NaN param (OverDAW's own host clamps via `ParamSpec::clamp`, `framework.rs:94-100`); affects chorus/delay/reverb/keys in other DAWs.
- `midi_in.rs:164-168` UI drain of the 1024-slot record ring into a `Vec` is theoretically unbounded under a sustained MIDI flood (producer refills during drain); UI thread only.
- `EngineCommands`/`ClapCommands` UI-side pending queues (`engine_commands.rs:10,71`) are unbounded `VecDeque`s if the callback wedges; coalescing covers continuous controllers but not note/clap-node floods. UI thread only.
- Metronome `first_beat_at_or_after` loop (`metronome.rs:218-221`) termination relies on `tick_to_sample` advancing per beat — true at clamped BPMs/rates; not proven for absurd inputs.
- Single-core systems: seqlock spin (P3) + normal-priority callback (P2) interact worst; untested here.

### Not checked

- `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, full-workspace `cargo test` (only `-p daw-engine -p daw-plugins --lib` ran), `daw-ui`/`daw-core` test suites, `scripts/metrics.ps1`.
- Feature builds `jack`, `asio`, `pipewire`, `realtime`, `realtime-dbus` (none compiled; CI parity is subagent 09's lens).
- Any live audio device, listening test, device-switch test with a third-party CLAP plugin, dense-MIDI benchmark, or loaded-machine run (all findings needing those are labelled Likely/Unknown above).
- Checklists 2–9 beyond RT adjacency (timing math correctness, PDC amounts, recording file safety, persistence, UI focus/DPI, undo coverage) — skimmed only for RT-touching code paths.
- The three untracked root `DEEP_ANALYSIS-2026-12-08*.md` reports (different tree; deliberately not used as evidence).

### Test recommendations (per finding)

- **P1-1 (teardown):** test-plugin lifecycle-order test — mount, start processing, drop engine via the device-switch sequence, assert `stop_processing`→`deactivate`→`destroy` order and thread; manual device-switch with a strict third-party plugin + open editor.
- **P1-2 (drain budget):** `assert_no_alloc` + call-count test queuing 80 detachments; assert per-block lifecycle-call budget once implemented; soak project-switch while playing (Engine Diagnostics overruns counter stays 0).
- **P1-3 (sub-chunking):** dense-event render benchmark (event every 1/4/16 frames × 16 tracks, small buffers) recording `dsp_load`; add as a regression test with a generous time budget or operation counter.
- **P2 (legacy quadratic):** delete legacy paths or add a 100k-event swap operation-count test.
- **P2 (big fills):** unit-test that seek/stop/bypass no longer memsets whole delay lines in one call (spy on touched range or timing-free structural assert).
- **P2 (priority):** manual loaded-machine protocol (export+scan+decode while playing dense project; watch overruns) per platform; record results in this file's successor.
- **P2 (coverage gaps):** add the listed `assert_no_alloc` wrappers + >8192-frame callback test + bypassed-with-params flush test (test plugin needs a `PluginParams` impl) + input-callback simulation test feeding `Capture::push` synthetic buffers.
- **P2 (clip stacking):** renderer benchmark with 100 stacked clips; cap/warn only if it overruns.
- **P3 items:** telemetry concurrent stress test; framework param-count test extended to all six built-ins; oversize/edge sample-rate (8 kHz/192 kHz) kernel smoke tests through the host rack.

## Agent 02 — Timing & tempo math

- **Mode / scope:** `subsystem:timing-tempo` (checklist 2). Deep: `daw-core/time.rs`, `tempo.rs`,
  `intervals.rs`, model tempo/loop/clip math; `daw-engine/sequencer.rs`, `tempo_clip.rs`,
  `metronome.rs`, `graph.rs` sample positioning, `audio_input.rs` drift; `daw-ui`
  timeline/piano_roll/tempo_lane/transport snap/swing/loop/nudge, `recording.rs` punch-in.
- **Tree:** HEAD `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog scroll heights".
- **git status --short (recorded first, before any reads):**
  ```
  ?? .opencode/
  ?? DEEP_ANALYSIS-2026-12-08-codex.md
  ?? DEEP_ANALYSIS-2026-12-08-synthesis.md
  ?? DEEP_ANALYSIS-2026-12-08.md
  ```
  Untracked prior analyses were **not** trusted or overwritten; every claim below was re-derived
  from current source. Recent relevant commit: `679f8e2` "Monitor input at any sample rate and
  follow clock drift" (touches `audio_input.rs`, `recording.rs`).
- **Commands run:** `cargo test -p daw-core` → 56 passed, 0 failed. `cargo test -p daw-engine -- sequencer:: metronome:: tempo_clip::` → 14 passed, 0 failed (67 filtered). `cargo test -p daw-ui -- transport:: recording::` → 6 passed, 0 failed (61 filtered). Numeric examples cross-checked with independent Python arithmetic replicating the exact formulas. Nothing else was run (see Not checked).
- **File count discrepancy:** brief says 56 `.rs` files; `find crates -name '*.rs' | wc -l` = **60**. All 60 were opened. Root `Cargo.toml` and all 5 crate `Cargo.toml`s were read.

### Files read (60)

Deep = read in full, or every timing-relevant section read plus targeted greps. Skim = opened
(head 250–440 lines) and covered by repo-wide timing greps; not every line read — claimed as skim only.

- **daw-core (10):** `time.rs` Deep, `tempo.rs` Deep, `intervals.rs` Deep, `midi.rs` Deep,
  `model.rs` Deep (timing/retime/sanitize/import/compile sections), `command.rs` Deep (timing/telemetry),
  `lib.rs` Full, `file_io.rs` Full, `history.rs` Full, `shared.rs` Full.
- **daw-engine (14):** `sequencer.rs` Full, `tempo_clip.rs` Full, `metronome.rs` Full,
  `audio_input.rs` Full, `audio_edit.rs` Full, `host.rs` Full, `lib.rs` Full, `midi_in.rs` Full,
  `graph.rs` Deep (sample positioning, automation-delay, audio-clip render, commands),
  `export.rs` Deep (bounds/tail/render loop), `audio_file.rs` Skim+schedule sections,
  `clap_host.rs` Deep (`transport_event` + skim rest), `fx.rs` Skim (1–300), `synth.rs` Skim (1–300).
- **daw-plugins (9):** `chorus.rs`, `compressor.rs`, `delay.rs`, `drums.rs`, `dsp.rs`,
  `framework.rs`, `keys.rs`, `lib.rs`, `reverb.rs` — all Full.
- **daw-ui (26):** `transport.rs` Full, `tempo_lane.rs` Full, `recording.rs` Full, `media.rs` Full,
  `clip_edit.rs` Full, `clipboard.rs` Deep (paste/move sections), `track_render.rs` Full,
  `app_settings.rs` Full, `audio_settings.rs` Full, `capture.rs` Full, `clap_sync.rs` Full,
  `clip_process.rs` Full, `command_palette.rs` Full, `engine_commands.rs` Full, `keyboard_input.rs` Full,
  `midi_input.rs` Full, `plugin_worker.rs` Full, `main.rs` Deep (tempo/transport sync sections),
  `timeline.rs` Deep (snap/drag/ruler/loop sections), `piano_roll.rs` Deep (snap/move/quantize sections),
  `status_bar.rs` Skim (1–300), `track_inspector.rs` Skim (1–300), `mixer.rs` Skim (1–250),
  `theme.rs` Skim (1–250), `clap_ui.rs` Skim (1–250), `project_files.rs` Skim (1–250).
- **overdaw-clap (1):** `lib.rs` Full.
- **Refs:** `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`, root + 5 crate `Cargo.toml`s.

### Executive summary

The core conversion layer (`time.rs`, `tempo.rs`) is unusually careful: nearest-sample rounding,
rounded tempo-boundary anchoring, monotone round-trips, and zero-drift loop tests all pass.
Risks are at the seams: a modulo-zero loop-wrap error in delayed-automation reads (verified),
count-in clicks frozen at a scalar BPM while the UI flash/tempo can move underneath them (likely),
and recorded-MIDI timestamps that never wrap if a loop is re-enabled mid-take (likely).
Snap conventions differ by gesture (floor vs nearest), there is no triplet grid or swing anywhere,
and several fixed-tick constants (60-tick minimums) are not tempo-scaled. No P0/P1 found.
Most important next fix: `tick_delayed_by` modulo-zero (P2-1) — two lines, one test.

### Conversion map

PPQ = 960 (`time.rs:7`). "Round" = `f64::round` (half away from zero) then `as u64` (Rust saturating cast). `clamp_bpm` = non-finite→120, else clamp 20..=300 (`time.rs:176-181`).

| Site | Formula | Rounding / guards |
|---|---|---|
| `daw-core/time.rs:201 tick_to_sample` | `tick*sr*60/(bpm*960)` | Round; sr0→0; bpm clamped |
| `daw-core/time.rs:216 sample_to_tick` | `sample*bpm*960/(sr*60)` | Round; sr0→0 |
| `daw-core/time.rs:231 sample_to_tick_floor` | same | Floor; sr0→0 |
| `daw-core/time.rs:185 samples_per_beat/_tick` | `sr*60/bpm`, `/960` | Exact f64; sr0→0 |
| `daw-core/time.rs:246 sample_to_beat_f64` | `sample/samples_per_beat` | Single BPM only, **ignores tempo map**; no prod callers found |
| `daw-core/time.rs:257 tick_to_musical_position` | div/mod by sig ticks | Integer; bar/beat `as u32` then saturating_add(1) |
| `daw-core/time.rs:43 ticks_per_beat` | `(960*4)/denominator` | **Integer truncating division** |
| `daw-core/time.rs:287/297 wrap_tick/sample_in_loop` | `start+((x-start)%len)` | Degenerate/pre-loop → identity |
| `daw-core/time.rs:324 next_loop_segment` | split at loop end | Exact-end → `hit_loop_end=true`, cursor=start |
| `daw-core/time.rs:153 snap_tick` | `(tick+step/2)/step*step` | Nearest, ties up; u128 intermediate, saturates `u64::MAX`; step≤1 identity |
| `daw-core/time.rs:167 snap_tick_floor` | `(tick/step)*step` | Floor |
| `daw-core/time.rs:125 GridDivision::ticks` | Bar/Beat sig-relative; 480/240/120 fixed | No triplet divisions exist |
| `daw-core/tempo.rs:174 TempoMap::tick_to_sample` | legacy round ≤first change; else `round(first+(elapsed)*sr)` | Unrounded cumulative elapsed, rounded once |
| `daw-core/tempo.rs:185 sample_to_tick` | anchor at rounded boundary + `round(offset)` | Clamped ≤ next change tick; last change wins shared sample |
| `daw-core/tempo.rs:199 sample_to_tick_floor` | anchored + `floor(offset)` | Clamped ≤ next−1 |
| `daw-core/tempo.rs:212 sample_to_tick_f64` | anchored + fractional offset | Clamped ≤ next tick |
| `daw-core/tempo.rs:115/124 bpm_at_tick/sample` | partition_point | Sample version uses rounded boundaries, sr0→base |
| `daw-core/tempo.rs:138 tick_to_seconds` | `first_change_time + segment.elapsed_at(tick)` | Unrounded f64 seconds |
| `daw-core/tempo.rs:146 tick_to_seconds_f64` | whole + `frac*60/(bpm_at_tick(whole)*960)` | Clamp `[0,2^64]`; non-finite→0 |
| `daw-core/tempo.rs:157 seconds_to_tick` | segment by elapsed ≤ s, `round(offset_ticks)` | Saturating add |
| `daw-core/tempo.rs:223 next_change_sample` | `round(unrounded_start_sample)` | Strictly after arg; sr0→None |
| `daw-core/midi.rs:311 rescale_tick` | `src*960/src_ppq` | Round per absolute tick (f64) |
| `daw-core/midi.rs:192/216 export us/beat` | `round(60e6/bpm)` | First clamped to u24; points normalised first |
| `daw-engine/sequencer.rs:109 set_sample_rate` | `playhead*new_sr/old_sr` | Round; `max(1)` rate |
| `daw-engine/sequencer.rs:126 set_bpm` | `playhead*(old/new)` | Round; **constant maps only** |
| `daw-engine/sequencer.rs:140 swap_tempo_map` | nearest-tick anchor ± `round(offset*old_bpm/new_bpm)` | Ratio at `tempo_tick` (anchored tick or tick−1 if before anchor) |
| `daw-engine/sequencer.rs:344 tick_delayed_by` | `end − ((delay−pos) % len)` in loop | **modulo-zero → loop end (P2-1)** |
| `daw-engine/metronome.rs:83 start_count_in` | `tick_to_sample(ticks_per_beat,bpm,sr) * beats` | Round per beat; saturating_mul; scalar BPM only |
| `daw-engine/metronome.rs:176 playback clicks` | `ctx.tick_to_sample(beat*ticks_per_beat)` per beat | No cumulative error |
| `daw-ui/recording.rs:922 heard_tick` | `playhead + elapsed*sr − block − latency`, trunc, `sample_to_tick` (round) | **No loop wrap (P2-3)** |
| `daw-ui/recording.rs:158/182 count-in flash/left` | `beat_secs` from `bpm_at_tick(start_tick)` | Live-recomputed; floor elapsed beats |
| `daw-ui/recording.rs:683 finish_audio_take` | `sample_to_tick(tick_to_sample(start)+frames) − start` at input sr | Round both ways |
| `daw-ui/media.rs:234 import audio length` | `seconds_to_tick(tick_to_seconds(tick)+duration)` | Round |
| `daw-ui/track_render.rs:194 freeze length` | `seconds_to_tick(duration)`, +1 if `tick_to_seconds(len)<duration` | Round then ceil-fix |
| `daw-ui/transport.rs:102 tap_tempo` | `60/avg(last ≤4 intervals)` | Clamp 20..=300 |
| `daw-ui/transport.rs:1022 format_clock` | `round(tick_to_seconds*1000) as u64` | Saturating cast |
| `daw-ui/transport.rs:413 loop fields` | start `tick/tpb`, end `div_ceil(tick/tpb)` | End sub-beat positions round up |
| `daw-ui/transport.rs:797 overview seek` | `round(frac*total_ticks)` | frac clamped 1.0 → can seek to `total_ticks` |
| `daw-ui/tempo_lane.rs:48 tick_at` | trunc px→tick, `snap_tick` nearest, clamp | — |
| `daw-ui/piano_roll.rs:2787 x_to_tick`, `timeline.rs:4196 pointer_tick` | px/`px_per_tick` | Round to nearest tick |
| `daw-engine/export.rs:279/291` | `tick_to_sample` bounds; `round(tail_secs*sr)` | sr clamp 8000..192000; tail clamp 0..10 s |
| `daw-engine/tempo_clip.rs:29 spans` | `tick_to_sample` start/end; `round(src_frames*frac)` | Per tempo segment |
| `daw-engine/graph.rs:1603 audio clips` | `tick_to_sample` start/end/fades per chunk | src_pos float ratio, Hermite interp |
| `daw-engine/clap_host.rs:1678 transport_event` | `sample_to_tick_f64/960`; secs=`sample/sr` | Bar = `floor(beats/beats_per_bar)` |
| `daw-engine/audio_input.rs:262 MonitorFeed` | step=`in_sr/out_sr`, drift ±0.1% prop. to backlog error | Resample+drift **monitor only** |
| `daw-plugins/delay.rs:93`, `reverb.rs:88/137`, `chorus.rs:83` | ms×sr (float) | No tempo sync; reverb comb scale rounds |

### Findings

#### P2 — `tick_delayed_by` returns the loop-end tick when the delay is a whole number of loops behind

- **Where:** `crates/daw-engine/src/sequencer.rs:359-362` (consumers `graph.rs:411,434`)
- **Confidence:** Verified — read the code path; existing test at `sequencer.rs:716-733` covers delay 300 and 50 but not delay ≥ loop length with zero remainder.
- **Reachable path:** Playing with loop on → any track/stage automation read behind plugin latency (`apply_automation`, `graph.rs:410-434`) calls `tick_delayed_by(delay)` each 256-frame chunk. Needs `delay > playhead−loop_start` and `(delay − (playhead−start)) % loop_len == 0` at a chunk start.
- **Impact:** That chunk reads automation at the loop-end tick instead of loop-start — e.g. a volume ramp over the loop jumps from its start value to its end value for 256 frames (5.3 ms @48 kHz), once per loop at the congruence sample.
- **Numeric example:** Existing test params: sr 9600, 120 BPM (5 samples/tick), loop ticks 480..1440 (samples 2400..7200), playhead tick 490 (sample 2450, pos-in-loop 50). Delay 4850 (=50+4800, exactly one loop + pos): code `behind=(4850−50)%4800=0`, `sample=end−0=7200` → tick **1440**. Expected wrapped sample 2400 → tick **480**. Delay 300 correctly gives 1390 both ways. Before fix: 1440. After fix (`behind==0 → start`): 480.
- **Fix direction:** In the wrap branch, `sample = if behind == 0 { start } else { end - behind }`. Add test extending `delayed_ticks_wrap_to_the_loop_end_just_after_the_loop_restarts` with delays 4850 and 9650 at playhead 490 expecting 480.

#### P2 — Count-in is frozen at one scalar BPM while tempo edits and the UI flash move on underneath it

- **Where:** `crates/daw-engine/metronome.rs:83-92`, caller `graph.rs:1255-1259`; flash/leftover recompute `daw-ui/recording.rs:158-166,182-188`; tempo field ungated `daw-ui/transport.rs:528-544`, applied live at `main.rs:1879-1883`.
- **Confidence:** Likely — frozen `beat_samples`, scalar `sequencer.bpm()` (=`bpm_at_sample(playhead)`, `sequencer.rs:184-187`), live-recomputed flash, and ungated BPM drag during count-in are all read directly. Whether musical pre-roll *should* follow the tempo map segment before the playhead is a design judgement (see example).
- **Reachable path:** Stop/record with count-in → during the 2–8 s count-in, drag the transport BPM (Play/Loop are disabled while counting, `transport.rs:258-259,433-434`; the BPM DragValue is not) or drag a tempo-lane point (`timeline.rs` tempo_changed → `main.rs:2065-2067`). Engine clicks keep the frozen beat; UI flash uses the new `bpm_at_tick(start_tick)`; playback then starts at the new tempo.
- **Impact:** Click train, flashing record button, and the music disagree; the performer is launched at the wrong pulse.
- **Numeric example:** Count-in 1 bar 4/4 at 120 BPM, 48 kHz: beat=24,000 samples (0.5 s). User drags BPM to 60 after 2 clicks (1.0 s): remaining 2 clicks still land 0.5 s apart, flash now periods at 1.0 s, first musical beat is 1.0 s — last count-in interval is half the musical beat (500 ms error). Related pre-roll case: playhead tick 3840 with map 120→60 at tick 2880 — the 4 preceding beats truly span 24,000+24,000+48,000+48,000 = 144,000 samples (3 s), but clicks use `bpm_at_sample(3840)=60` for all four (192,000 samples, 4 s).
- **Fix direction:** Either disable tempo edits (transport + tempo lane) while a count-in is pending, or restart the count-in at the new tempo; and drive `count_in_beats_left`/`count_in_flash` from engine state (`telemetry.count_in_beats_left`) rather than a recomputed wall-clock guess. Decide and document whether pre-roll clicks should integrate the tempo map backwards from `start_tick` (then `start_count_in` needs the `TempoMap`, not a scalar BPM).

#### P2 — Recorded MIDI timestamps never wrap in the loop; re-enabling the loop mid-take misplaces notes by one loop

- **Where:** `crates/daw-ui/recording.rs:922-934` (`heard_tick`); loop is disabled at record start (`recording.rs:349`) and restored on stop (`recording.rs:398-400`), but can be re-enabled mid-take via timeline/piano-roll ruler (`timeline.rs:2403-2411` LoopNew sets `enabled=true`; LoopEdge `timeline.rs:2375-2385`) → engine command `main.rs:2085-2089`. The transport loop toggle *is* gated (`transport.rs:433-434`), the rulers are not.
- **Confidence:** Likely — missing wrap in `heard_tick` is verified code; reachability needs a loop change during the take plus an event whose extrapolation window crosses the boundary.
- **Reachable path:** Record (loop auto-disabled) → Shift+drag a new loop on the timeline ruler → engine loops during the take → hardware/QWERTY note timestamps near each wrap are mapped by linear extrapolation from the last telemetry, crossing the loop end instead of wrapping.
- **Impact:** Notes played just after the wrap are stamped one loop-length late (placed after the loop end in the recorded clip); the audio-take first-drain trim (`recording.rs:594-603`) shares the same function.
- **Numeric example:** Loop ticks 0..15360 @120 BPM/48 kHz = samples 0..384,000. Telemetry playhead 383,900 published 200 frames ago, block 0 for clarity: `heard = 383,900+200 = 384,100` → linear `sample_to_tick` = tick **15364**. Wrapped sample is 100 → tick **4**. Error = 15,360 ticks = 2.0 s of song position. Before fix: 15364. After fix (wrap heard sample into `[loop_start,loop_end)` first): 4.
- **Fix direction:** In `heard_tick`, wrap the extrapolated sample with the project's loop region (tempo-map loop samples) when `t.loop_enabled`, mirroring `wrap_sample_in_loop`; also gate ruler loop edits while recording, matching the transport toggle.

#### P3 — A NoteOn exactly at the loop-end tick never fires while looping (semantics unverified)

- **Where:** `crates/daw-engine/src/sequencer.rs:442-445` (inner loop breaks at `ev_sample >= seg_end`), `:493-512` (loop-end drain fires NoteOffs, silently consumes NoteOns).
- **Confidence:** Unknown — the behaviour is verified code; whether tick==loop_end should be identified with loop_start (cyclic) or treated as outside `[start,end)` is a design decision the checklist only hints at ("events exactly at loop end fire once"). NoteOff at loop end fires once (existing test `sequencer.rs:736-779`, offset 5000).
- **Reachable path:** Loop 480..1320 ticks @8000 Hz, map 120→60 at 960 (existing test setup): loop samples 2000..7000. A note starting at tick 1320.
- **Impact:** If cyclic identification is intended, that note is silent on every loop pass (consumed by the drain each pass, reset by resync).
- **Numeric example:** NoteOn tick 1320 → sample 7000 = loop end. Expected (cyclic): fires at wrap, offset 5000 in the 9001-frame test buffer. Actual: 0 firings per pass. NoteOff at the same tick fires at offset 5000 today.
- **Fix direction:** Decide semantics; if cyclic, fire NoteOns with `ev_sample == loop_end_sample` in the drain (they start exactly at the wrap) and add a test next to `loop_crossing_a_tempo_change_splits_chunks_and_repeats_midi_on_exact_samples`. If exclusion is intended, document it at `sequencer.rs:493`.

#### P3 — Snap convention depends on gesture: creation floors, move/quantize/ruler round to nearest

- **Where:** Floor: `piano_roll.rs:1713,1771`, `timeline.rs:1370,1922,4329`, `media.rs:138`, `main.rs:2354`. Nearest: `piano_roll.rs:1331` (quantize), `:1856-1859` (move), `:1951,1955` (ruler loop), `timeline.rs:1976` (move), `:2074` (trim), `:2363` (loop edge, after truncating px→tick at `:2364`), `tempo_lane.rs:49-52`.
- **Confidence:** Verified — all sites read.
- **Impact:** The same pointer position produces different ticks depending on the gesture; quantize can move a just-drawn note one grid step.
- **Numeric example:** Grid 240 (1/16). Raw tick 400: create → `snap_tick_floor` = **240**; move/quantize → `snap_tick` = **480**. Tie raw 360: create 240, quantize 480. Difference 240 ticks = 125 ms @120 BPM, 250 ms @60 BPM.
- **Fix direction:** Pick and document one convention per gesture class (cell-floor for creation is defensible; then quantize/move of a created note should be stable under Q). Add a unit test pinning create-then-quantize idempotence at raw 360/400.

#### P3 — No triplet grid and no swing anywhere

- **Where:** `daw-core/time.rs:112-149` (`GridDivision` = Bar/Beat/1/8/1/16/1/32/Off only); repo-wide grep for `swing|triplet|shuffle` in `crates/` returns zero matches. No Ctrl/Cmd snap-bypass either (snap-off is only the `Off` division; piano-roll minimums still apply, see next finding).
- **Confidence:** Verified absence.
- **Impact:** Triplet parts cannot be snapped or quantized on-grid; swing must be hand-placed tick by tick.
- **Numeric example:** Eighth-triplet = 320 ticks. Nearest available grids: 240 (error 80 ticks = 41.7 ms @120 BPM, 83.3 ms @60) or 480 (error 160 ticks).
- **Fix direction:** Add `EighthTriplet`/`SixteenthTriplet` (320/160 ticks) to `GridDivision::ticks` and, if swing is wanted, a swing offset applied at quantize time only (not at scheduling, so playback ticks stay canonical).

#### P3 — Fixed 60-tick minimum note/clip durations are not tempo- or snap-scaled

- **Where:** `recording.rs:257,279,432,797` (`max(60)`), `piano_roll.rs:1496` (`snap_step.max(60)`), `timeline.rs:2079` (`snap_step.max(60)`).
- **Confidence:** Verified.
- **Impact:** At low BPM the floor stretches short notes several-fold; with snap Off (step=1) the piano roll still cannot create a note under 60 ticks.
- **Numeric example:** A 40 ms note @20 BPM is 12.8 ticks → recorded as 60 ticks = 187.5 ms (4.7×). The same floor is 31.25 ms @120 BPM and 12.5 ms @300 BPM.
- **Fix direction:** Express the minimum in seconds (e.g. 15 ms → ticks via current BPM) or drop it to 1 tick when snap is Off; keep a small absolute floor to avoid zero-length notes.

#### P3 — `Sequencer::set_bpm` silently no-ops on non-constant tempo maps

- **Where:** `crates/daw-engine/src/sequencer.rs:126-136` (doc says "constant project's tempo"; returns without change otherwise). Production UI never sends `Command::SetBpm` — it sends `SwapTempoMap` (`main.rs:713-715`) — so this is unreachable from the UI today; only engine tests/API callers hit it.
- **Confidence:** Verified (code + caller grep: `SetBpm` senders are tests only).
- **Impact:** Silent failure for any future/API caller: tempo and playhead unchanged, no signal.
- **Numeric example:** Map 120@0, 60@960; playhead tick 1920 @48 kHz = sample 72,000 (24,000 + 48,000). `set_bpm(120)`: actual playhead stays 72,000 and BPM at playhead stays 60. A caller expecting a base-tempo change gets neither.
- **Fix direction:** Either remove `Command::SetBpm`/`set_bpm` or make the non-constant case rescale via the same anchor logic as `swap_tempo_map`. At minimum return/log.

#### P3 — Drift-following exists only on the monitor path and only to ±0.1 %; recorded takes have no drift compensation

- **Where:** `crates/daw-engine/src/audio_input.rs:227-310` (`MONITOR_DRIFT_CORRECTION=0.001`, proportional-to-backlog correction, skip-to-prime past max backlog); take path is raw: `recording.rs:568-614` drain + `:683-689` placement at nominal input rate.
- **Confidence:** Unknown — caps and formulas are verified code; actual drift rates of user devices were not measured (no device in this audit). Labelled hypothesis for real-world magnitude.
- **Impact:** (a) Monitor: input clock faster than +0.1 % → periodic drops. (b) Takes: input/output clock mismatch stretches the take against the song grid increasingly over long recordings.
- **Numeric examples:** (a) +0.2 % drift @48 kHz = 96 excess frames/s; backlog 256→1024 fills in 8 s, then ~768 frames (16 ms) are skipped, repeating. (b) +100 ppm over a 60 s take = 288 samples (6 ms) end misalignment; +500 ppm = 1,440 samples (30 ms).
- **Fix direction:** Measure the realised in/out ratio during recording (e.g. from monitor backlog trend or input timestamps) and resample/compansate the take, or surface dropped/drifted frames in the take status the way dropped frames already are (`recording.rs:707-712`).

#### P3 — `Project::sanitized()` does not clamp tick fields; plain multiplication/addition sites can overflow on extreme values

- **Where:** `crates/daw-core/src/model.rs:970-1196` (BPM clamped `:1010`, signature max(1) `:1013-1015`, loop-end repaired `:1016-1022`, lengths `max(1)` — but clip/note/audio `start_tick`, note `duration_ticks` beyond `max(1)`, marker ticks, tempo-point ticks and loop start are unbounded). Plain arithmetic reachable from such values: `model.rs:1577` (`bars * bar_ticks` in `import_midi`), `model.rs:1941` (`note.start_tick + shift` in `join_clips`), `daw-ui/clipboard.rs:356` (`end.div_ceil(bar) * bar` in `paste_notes`), `recording.rs:449-450` (`bars * bar_ticks`).
- **Confidence:** Likely — sanitizer gaps verified by reading; overflow consequences are arithmetic facts, reachable only via hand-edited/corrupt project JSON (or a crafted import), i.e. the file `sanitized()` exists to defend against.
- **Impact:** Mostly absurd display positions (f32 px math, `as u32` bar counts truncate — `main.rs:2832`); in debug builds the plain `*`/`+` sites panic, in release they wrap to small ticks and misplace clips.
- **Numeric example:** `paste_notes` with `end = u64::MAX` (via saturating add): `new_length = (MAX.div_ceil(3840)) * 3840` overflows u64 (wraps in release, panics in debug) instead of saturating. Similarly `import_midi` with `length_ticks = u64::MAX`: `bars = MAX.div_ceil(3840)`, `bars*3840` overflows.
- **Fix direction:** Clamp tick fields in `sanitized()` to a sane song bound (e.g. ≤ 2^31 ticks) and convert the plain sites to `saturating_mul`/`checked_add` with rejection.

#### P3 — MIDI export silently clamps VLQ deltas and mis-encodes non-power-of-two denominators

- **Where:** `crates/daw-core/src/midi.rs:218` (conductor delta `.min(0x0fff_ffff)`), `:267-270` (note delta clamped, `prev_tick` still set to the true tick so all following events shift); `:194` (`denom_pow = trailing_zeros(denominator)`).
- **Confidence:** Verified code; realistic reachability is low (needs >38 h gaps or hand-edited signatures — UI signatures are 4/8 denominators only, `transport.rs:89-98`; import ignores time-signature meta entirely, `midi.rs:90-137`).
- **Impact:** Exported file's absolute timing is permanently shifted after a clamped gap; exported meter is wrong for odd denominators, and a round-trip loses the signature regardless.
- **Numeric example:** Tempo point at tick 300,000,000: delta written 268,435,455, error 31,564,545 ticks = 32,880 beats = **4.57 h @120 BPM** — every later event in that track plays that much earlier than the project. Denominator 6 → `trailing_zeros=1` → exported as `/2`; denominator 3 → `/1`.
- **Fix direction:** Split long deltas into multiple events (padding with no-ops/meta) or error; encode denominator only when it is a power of two, else omit/error. Note import should at least warn that time signature is dropped.

#### P3 — `ticks_per_beat` truncates for denominators that do not divide 3840

- **Where:** `crates/daw-core/time.rs:43-46`.
- **Confidence:** Verified math; unreachable via the UI signature menu (denominators 4 and 8 only), reachable via hand-edited JSON (sanitizer only applies `max(1)`).
- **Impact:** Bar lines, metronome accents and loop-by-bar edits drift from the quarter-note tempo grid cumulatively.
- **Numeric example:** Denominator 7: `3840/7 = 548` (true 548.57). A 4-beat bar is 2192 ticks instead of 2194.3 — off by −2.3 ticks/bar, −230 ticks after 100 bars (12 ms @120 BPM... in ticks: 230 ticks ≈ 0.12 s @120).
- **Fix direction:** Restrict sanitized signatures to the supported set (denominators 4/8, or powers of two), or compute bar positions from fractional beats (`tick * denom / (3840*num)` style) instead of a truncated ticks-per-beat.

### Checked OK

- **Core conversions:** `tick_to_sample`/`sample_to_tick[_floor]` round-trip monotonically at all tested BPMs/rates including 20/300 BPM extremes and `u64::MAX` anchors (`tempo.rs:402-470` tests pass). Rounded-boundary anchoring in `TempoMap` is consistent between `bpm_at_sample`, `sample_to_tick*` and `next_change_sample`, including shared-sample last-change-wins (`tempo.rs:375-388`).
- **Loop segmentation:** `next_loop_segment` exact-end, multi-wrap and past-end cases tested (`time.rs:466-541`); sequencer zero-drift over 10 loops with prime block size 317 tested (`sequencer.rs:871-914`, passes).
- **Tempo edits mid-playback:** `swap_tempo_map` anchor logic and dispatched-note retention tested (`sequencer.rs:781-815`); BPM drag sweep never double/dupe-triggers (`sequencer.rs:916-989`). Audio clips keep exact `duration_secs` across tempo edits and moves (`model.rs:2171-2201`), including across a tempo point inside the clip.
- **Metronome playback clicks** (not count-in) follow tempo changes per-beat via `tick_to_sample` with no cumulative drift (`metronome.rs:295-336`, passes).
- **Follow-tempo clip rendering** splits spans at tempo boundaries with exact frame totals (`tempo_clip.rs:164-183`, passes); non-follow clips keep source speed in `graph.rs:1647` regardless of tick length.
- **BPM clamping at every entry found:** transport DragValue range (`transport.rs:532`), tempo lane editor/drag (`tempo_lane.rs:106-107,200-201`), tap tempo (`transport.rs:109`), sanitizer (`model.rs:1010`), MIDI import (`midi.rs:94`), `import_midi` adoption (`model.rs:1561`), `TempoMap::new/constant`, `Sequencer::set_bpm`. Negative BPM clamps to 20 (non-finite → 120) via `clamp_bpm`.
- **Zero sample rate:** every conversion returns 0/None/base-BPM (`time.rs:186-242`, `tempo.rs:390-399` test passes); sample-rate changes rescale the playhead proportionately (`sequencer.rs:109-123`).
- **Sample-accurate scheduling:** sequencer splits chunks at event samples, tempo boundaries and loop ends (`sequencer.rs:402-517`); CLAP transport info uses fractional tick position and per-sample BPM (`clap_host.rs:1669-1711`). No swing exists to apply at the wrong point (see P3 absence).
- **Recording placement (non-loop case):** MIDI timestamps map through `heard_tick` with block+latency correction (tested `recording.rs:960-985`); audio takes trim to the start tick on first drain and derive clip length via the tempo map at the *input* rate (`recording.rs:594-603,683-689`); record offset converts ms→frames with round (`recording.rs:864`, tested).
- **Export lengths:** bounds from tick ranges, frames from `tick_to_sample` (rounded once per bound), tail rounded (`export.rs:272-291`); loop-region export pre-rolls from song start and discards `start+latency` (`export.rs:390-391`); full-song end is the max clip end (`export.rs:61-81`).
- **Overflow hygiene (main paths):** `snap_tick` uses u128 and saturates; clip/note end math in `compile_sequence` is saturating (`model.rs:2066-2073`); `next_loop_segment`, wrap helpers and event scheduling use saturating adds. Exceptions are the P3 extreme-value sites above.
- **Tests run:** daw-core 56/56, daw-engine timing subset 14/14, daw-ui transport+recording 6/6 (exact commands in header).

### Not checked

- No listening/device verification: count-in feel, monitor drift behaviour on real clocks, recorded-take alignment by ear, and CLAP plugin transport perception were not exercised.
- No GUI interaction was driven; drag/snap/count-in findings are code-path-proven, not mouse-proven.
- `cargo fmt --check`, `cargo clippy`, and the full workspace test suite were **not** run; only the three targeted test commands above. Feature-gated backends (`asio`, `jack`, `pipewire`, `realtime*`) were not compiled.
- Skim-read files (listed in Files read) were not line-by-line audited for timing; timing-relevant content there was covered by repo-wide greps for conversion/snap/loop/BPM symbols.
- Prior untracked `DEEP_ANALYSIS-2026-12-08*.md` files were not read for claims (only `git status` recorded); nothing in this report depends on them.

### Tests to add

1. `tick_delayed_by` with delay = pos + k·loop_len for k=1,2 (expect loop-start tick) — regression for P2-1.
2. Count-in with a tempo edit mid-count-in and with a tempo point inside the pre-roll span; pin whichever semantics is chosen (P2-2) — clicks should match the documented rule sample-exactly.
3. `heard_tick` across a loop wrap with `loop_enabled=true` telemetry (expect wrapped tick) — P2-3; a recording-session test that loop edits during recording are either gated or wrap-correct.
4. Loop-end NoteOn semantics: note at exactly loop-end tick under looping playback (pin fire-once-at-wrap or never, per decision) — P3 loop-end.
5. Snap idempotence: create at raw 360/400 on a 240 grid, then quantize — assert no move (or document the move) — P3 snap.
6. 60-tick floor at 20 BPM for recorded/piano-drawn notes (assert duration in ms, not ticks) — P3 minimums.
7. `set_bpm` on a non-constant map: assert the chosen behaviour (rescale or error) instead of silence — P3 set_bpm.
8. Sanitizer extremes: clip at `u64::MAX-10`, `paste_notes`/`import_midi`/`join_clips` at extreme ticks — assert saturating/clamped results, no panic in debug — P3 extremes.
9. MIDI export with a >2^28-tick gap and a 6/8→3/8 signature change — assert delta splitting and meter encoding — P3 MIDI export.
10. MonitorFeed with synthetic +0.2 % drift input — assert bounded backlog behaviour is documented/tested (drop count), and a take-drift simulation at +200 ppm over 60 s — P3 drift.

## Agent 03 — CLAP hosting, latency/PDC

- **Scope:** Lens 3 (checklist 3): `clap_host.rs` + `host.rs`, `fx.rs` graph routing / `graph.rs` delay compensation; `daw-ui` `clap_ui.rs`, `clap_sync.rs`, `plugin_worker.rs`; `crates/overdaw-clap` shim; `daw-plugins/framework.rs` as reference host behaviour. Read-only audit; this file is the only write.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`9dbdb8e Review fixes: contain status pill width…`), branch `polish/m3-ui-followups`.
- **Git status at start (verbatim summary):** clean tracked tree; untracked only: `.opencode/`, `DEEP_ANALYSIS-2026-12-08.md`, `DEEP_ANALYSIS-2026-12-08-codex.md`, `DEEP_ANALYSIS-2026-12-08-synthesis.md`. Prior analysis files were not read, trusted, or overwritten.
- **Commands run:** `PATH="$HOME/.cargo/bin:$PATH" cargo test -p daw-plugins -p daw-engine --lib` — **pass**: daw-engine 80 passed / 0 failed / 1 ignored; daw-plugins 12 passed / 0 failed. No other test, fmt, clippy, or manual DAW run was performed (see Not checked). `cargo` is not on the default PATH in this environment; resolved via `~/.cargo/bin`.
- **Reference docs read:** `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`.

### Files read (60 `.rs` files; brief said 56, disk has 60)

`wc -l crates/*/src/*.rs` = 60 files / 47,419 lines. All 6 Cargo.tomls read (root + 5 crates).

- **Deep — full read (21):** `daw-core/{lib,shared,file_io,intervals}.rs`; `daw-engine/{lib,clap_host,graph,fx,host}.rs`; `daw-plugins/{lib,framework,dsp,compressor,chorus,delay,reverb}.rs`; `daw-ui/{clap_ui,clap_sync,plugin_worker,engine_commands}.rs`; `overdaw-clap/lib.rs`.
- **Partial-deep — relevant sections read end-to-end (9):** `daw-core/{model (ClapPluginConfig §),command (head+telemetry)}`; `daw-engine/{export (1–500),sequencer (340–500),metronome (1–150)}`; `daw-plugins/{drums (1–120,310–357),keys (1–234 minus mid-voice DSP)}`; `daw-ui/{main (stream-restart §, queue-drain §),recording (offset/heard_tick §)}`.
- **Skim — head (30–40 lines) + targeted grep for `clap|latency|sample_rate|tail` (30):** `daw-core/{time,tempo,midi,history}`; `daw-engine/{audio_edit,audio_file,audio_input,midi_in,synth,tempo_clip}`; `daw-ui/{app_settings,audio_settings,capture,clipboard,clip_edit,clip_process,command_palette,keyboard_input,media,midi_input,mixer,piano_roll,project_files,status_bar,tempo_lane,theme,timeline,track_inspector,track_render,transport}`.

### Executive summary

PDC arithmetic is sound: per-track instrument/insert/return latencies are summed once, compensated with pre-allocated delay lines, and covered by numeric tests (cross-track, return, clamped-chain, automation-stage). Scan failure isolation is genuinely good (per-bundle subprocess + 15 s kill + mtime blacklist). The weak points are everything around the happy path: plugin `tail` is stored but never queried or honoured, sidechain/second ports are silently fed silence, changing effective latency resets every compensation line to silence, and load/process run in-process so one bad plugin crashes or hangs the DAW (scan isolation does not extend to load). No DAW-own-code audio-thread panic on valid plugin shapes was found (P0 = 0); the P1s below are silent-wrong-audio and trusted-plugin crash surfaces. Most important fix: honour `PluginTail` in export (use max plugin tail vs user tail) and feed/null-check auxiliary ports instead of silent zeros.

### Latency / PDC path trace

**Where latency enters.** `ClapAudioNode::activate_from_instance` (`crates/daw-engine/src/clap_host.rs:1177–1184`) reads the CLAP `latency` extension once, immediately after activation, and caches it in `latency_samples` (`clap_host.rs:1215`). `> MAX_PLUGIN_LATENCY (65_536)` rejects the load. `ClapAudioNode::latency()` (`clap_host.rs:1258–1264`) returns `0` when bypassed, else the cached value. It is never re-read except by full deactivate/reactivate (restart path, `clap_host.rs:889–892`, `clap_sync.rs:94`). Built-ins register no `PluginLatency` (`framework.rs:233–241`), so all built-ins report 0 — correct for the compressor (no lookahead) and for chorus/reverb (delay is in the wet/colour path only; dry path is sample-aligned).

**Where it is summed.** `ClapTrackSlot::effect_latency` sums inserts (`clap_host.rs:1817–1823`); `track_latencies` returns `(instrument, effects)` (`clap_host.rs:1876–1883`); `effect_input_latency(track, n)` = instrument + inserts before `n` (`clap_host.rs:1863–1874`). `TrackMixer::latencies` (`graph.rs:245–277`) takes the max instrument-chain over non-frozen instrument tracks and the max effect-chain over returns, each clamped to `MAX_CHAIN_LATENCY = 2 × 65_536 = 131_072` (`graph.rs:49`). `total_latency() = tracks + returns` (`graph.rs:280–283`), published via telemetry (`graph.rs:1141–1144`, `command.rs:604–606`) and consumed by recording `heard_tick` (`recording.rs:922–934`, subtracts `output_latency_frames`).

**Where it is compensated** (`TrackMixer::render_chunk`, `graph.rs:569–774`, per channel, per block):

1. Dry path (synth + audio clips + monitor) is delayed by `instrument_latency` via `dry_compensation` **before** the CLAP instrument is added (`graph.rs:681–693`) — aligns dry with the instrument's own output delay.
2. Track filter + CLAP inserts run in place (`graph.rs:696–706`).
3. `track_compensation` delays by `track_latency − (instrument + effects)` for instrument tracks, `return_latency − effects` for returns (`graph.rs:709–718`).
4. Post-fader sends are tapped **after** step 3 (`graph.rs:734–754`); instrument-track dry is then delayed by `return_latency` via `return_alignment` (`graph.rs:755–761`) so dry lines up with wet returns.
5. Metronome click is delayed by `total_latency` (`graph.rs:1068–1074`; delay line sized `MAX_CHAIN_LATENCY × 2`, `graph.rs:236`).

`CompensationDelay` (`fx.rs:9–50`) is a pre-allocated circular delay; on any delay-value change it resets cursor/`primed` and outputs silence until primed (see P1-3). Automation reads each lane at its stage delay (`graph.rs:390–451`; instrument params at 0, insert *n* behind earlier inserts, fader behind its chain, return fader behind `tracks+returns`), via `tick_delayed_by` with loop wrap (`sequencer.rs:344–363`).

**Worked examples (all at 48 kHz, verified by existing tests):**

- *Cross-track:* Track A plain (0), Track B with test effect reporting 37 samples. `track_latency = 37`; B compensates 0, A compensates 37; impulse at frame 256 appears at `256 + 37` on both channels, `output_latency_frames() == 37` (`graph.rs:3202–3286`, test passed).
- *Return:* dry track sends to return with 37-sample effect. `return_latency = 37`; dry `return_alignment = 37`, wet compensation 0; dry+wet coincide at frame 293 (`graph.rs:3076–3156`, test passed).
- *Automation stages:* two 37-sample inserts on a track + return insert: delays `[74, 0, 37, 111, 74]` for [track fader, insert1, insert2, return fader, return insert] (`graph.rs:1831–1833`, test passed).
- *Clamp:* 4 × 60,000 = 240,000 > 131,072 cap → compensated only 131,072; that track plays early by 108,928 samples ≈ 2.27 s at 48 kHz; `latency_capped` telemetry warns in UI (`graph.rs:3158–3200`, `main.rs:1267–1278`, test passed). Per-plugin `>65_536` never reaches the graph (load rejected).

**Export:** latency captured after one silent block + restart poll (`export.rs:381–390`), output skipped by `start + output_latency`, tail rendered for `tail_frames + output_latency` stopped (`export.rs:391`), any mid-render change aborts with `LatencyChanged` (`export.rs:401–404`). Tail length is the user setting only (default 1.5 s, clamp 0–10 s, `export.rs:286–291`) — see P1-1.

### Findings

#### P1 — Honour plugin tail; today it is collected, stored, signalled — and never used

- **Where:** `crates/daw-engine/src/clap_host.rs:457,505` (stored in `OnceLock`), `:635–647` (`HostTail::changed` sets `tail_changed`); no reader exists (grep: `tail_changed` is only written). No `tail.get(...)` call anywhere. Built-ins register no `PluginTail` (`framework.rs:233–241`). Export tail is user-fixed (`export.rs:286–291`).
- **Confidence:** Verified (code read + grep).
- **Reachable path:** Load any reverb/delay with tail > 1.5 s (or 0 s tail with user tail 10 s) → Export WAV. Live playback is unaffected (plugins keep processing while the engine runs, `sequencer.rs:387–395`).
- **Impact:** Exported tails truncated mid-ring (default 1.5 s) or padded with up to 10 s of silence; bounce/freeze (`track_render.rs` → same export path) inherits the error. "Render tail" does not mean the plugin's tail.
- **Fix direction:** Query `PluginTail::get` at activation (like latency, `clap_host.rs:1177–1180`); export tail = `max(user_tail, max plugin tail over mounted plugins)` (cap at the existing 10 s clamp + warn). Prove with the existing 37-sample test plugin extended to report a tail: export impulse, assert ring-out beyond old 1.5 s equivalent at test scale.

#### P1 — Auxiliary audio ports are silently fed silence; main-port flags ignored

- **Where:** `inspect_plugin_capabilities` collects only `channel_count` per port, ignoring `IS_MAIN`/`port_type`/`in_place_pair` (`clap_host.rs:1608–1635`). Buffers are allocated for every port (`clap_host.rs:1194–1204`), but `process_block` copies audio only into the **first** input port (`clap_host.rs:1489–1495`) and reads only the first output port's channels 0/1 (`clap_host.rs:1552–1564`); `latency: 0` is hard-coded for all ports (`clap_host.rs:1510,1520`).
- **Confidence:** Verified (zero-fill is by construction: non-first input buffers are allocated zeroed and never written).
- **Reachable path:** Mount a sidechain compressor/gate (2 input ports: main + sidechain), a >2-channel effect, or a plugin whose main output is not port 0.
- **Impact:** Sidechain hears permanent silence (compressor never ducks from the sidechain; no error, no warning). Channels ≥2 discarded; mono duplicated. Wrong audio with no diagnostic — the worst failure mode for a host.
- **Fix direction:** Either route track audio (or the previous insert) into sidechain-flagged input ports, or explicitly reject/warn at load for plugins with >1 input port, >2 output channels, or main port ≠ 0 (`ClapHostError::InvalidInput` + UI message, mirroring the existing channel-layout rejection at `clap_host.rs:1629–1632`). Prove with a two-input-port test plugin asserting non-zero sidechain buffer or load rejection.

#### P1 — Any effective-latency change silences the whole mix for up to the delay length

- **Where:** `CompensationDelay::process` resets on delay change and emits silence until primed (`fx.rs:31–49`, esp. `:42`). Mount/bypass/restart change latencies with no priming strategy (`graph.rs:1418–1454`); only seek/stop call `reset_compensation` (`graph.rs:1265–1273`).
- **Confidence:** Verified mechanism; audible duration Likely (needs a listen/measure pass — see Not checked).
- **Reachable path:** While playing, mount/unmount/bypass-toggle (or restart) any latent plugin. Every track whose compensation value changes (in the worst case all tracks, when the max chain changes) outputs zeros for `new_delay` frames — 37 samples ≈ 0.8 ms for the test plugin, but 65,536 samples ≈ 1.37 s for a max-reporting plugin.
- **Impact:** Audible hole/glitch on a routine edit (bypass a lookahead limiter mid-playback); the longer the plugin latency, the longer the silence. No crossfade exists.
- **Fix direction:** Prime changed delay lines from the audio already in flight (copy the tail of the old line / pre-roll), or ramp the switch over one block. Prove with the 37-sample test plugin: mount mid-stream, assert no zero-run longer than the block in rendered output (extend `graph.rs:3202` test with a mid-render mount).

#### P1 — Load and process run in-process: one crashing/hanging plugin kills or wedges the DAW (scan is isolated, load is not)

- **Where:** Scan: per-bundle subprocess, 15 s `SCAN_TIMEOUT` kill, mtime blacklist (`plugin_worker.rs:32–33,188–231`). Load: `LoadedClapPlugin::load_from_path` → `PluginEntry::load` + instantiate + activate on the **UI thread** (`clap_sync.rs:254–262`, `clap_host.rs:752–753,807–829`). Process: direct call on the audio thread (`clap_host.rs:1533–1544`); a hang misses every CPAL deadline, a segfault kills the process.
- **Confidence:** Verified (architecture read end-to-end).
- **Reachable path:** User installs a buggy/malicious `.clap` (passes scan — scan only calls descriptor enumeration in the worker, `clap_host.rs:343`) and mounts it; or any third-party plugin that faults in `activate`/`process`.
- **Impact:** DAW crash (possible loss of unsaved edits) or frozen UI/audio. The good scan isolation gives a false sense of coverage: discovery faults are contained, use faults are not.
- **Fix direction:** Short term: document the trust boundary in UI copy near Scan/Load; do not claim crash isolation. Medium term: load validation in the scan worker (instantiate+activate+process one silent block per bundle before listing as usable). Full out-of-process hosting is a large refactor — sequence after P1-1/P1-2. Prove: fixture `.clap` that aborts in `activate` stays loadable-listed only as "failed validation", DAW survives.

#### P1 — Plugins without the `state` extension lose every parameter edit on reload/restart

- **Where:** `save_state` returns empty `Vec` when no state extension (`clap_host.rs:850–856`); snapshot writes blobs only on change (`clap_sync.rs:142–152`), so empty==empty never records anything; `try_load_instance_state` silently succeeds with no extension (`clap_host.rs:1103–1106`). The host never persists parameter values itself.
- **Confidence:** Verified.
- **Reachable path:** Mount a third-party plugin lacking `state` → move a knob → restart plugin (latency/ports rescan, `clap_sync.rs:94`) or restart audio device (`main.rs:615–689`, reloads from `state_blob`) or reopen project.
- **Impact:** All edits revert to plugin defaults, silently. Built-ins unaffected (they implement state, `framework.rs:375–410`).
- **Fix direction:** When state is unavailable, persist `list_params()` values into the project config (new optional field) and replay via `queue_param_value` after activation; or warn "this plug-in does not save its settings" at mount. Prove with a stateless test plugin: edit → reactivate → value retained (or warning asserted).

#### P2 — Start/process failure is latched and silent

- **Where:** `start_failed` set once, never retried, never surfaced (`clap_host.rs:1131–1132,1525–1532`); `process()` error collapses to passthrough/silence (`clap_host.rs:1543–1546,1565–1574`). No path sets `clap.error` from the audio thread.
- **Confidence:** Verified.
- **Reachable path:** Plugin whose `start_processing`/`process` returns `Err` (e.g. wrong channel layout at runtime).
- **Impact:** Track silently dry/silent forever until remount; `ProcessStatus::Sleep` also ignored (plugin called every block — wasteful but safe, `clap_host.rs:1533–1545`).
- **Fix direction:** Publish a per-instance failure flag in telemetry (atomic, like `log_issue_count`, `clap_host.rs:493–495`); UI shows "plug-in failed — remount" and offers one retry via reactivate. Prove with test plugin failing `start_processing`: UI-visible error within one service tick.

#### P2 — State save/load and param listing run on the UI thread concurrently with `process()` on the audio thread

- **Where:** `snapshot_clap_states_into_project` calls `save_state()` (`clap_sync.rs:147`) from the per-frame service loop, bypass toggles, quit, and device restart; in-place `load_state` on blob change/undo (`clap_sync.rs:230–235`); `list_params()` refresh every 250 ms while the editor is open (`clap_ui.rs:506–525`). No quiesce/deactivate around any of them; the node keeps processing throughout.
- **Confidence:** Likely (host provides no synchronisation; whether a given plugin tolerates concurrent main-thread state access vs its audio processor is plugin-dependent — CLAP leaves this to plugin thread-safety).
- **Reachable path:** Playback running → open Parameters editor, undo across a plugin-state change, or any state-dirty tick.
- **Impact:** Plugin-dependent: torn reads, garbage blobs persisted to the project, or crashes inside the plugin. Built-ins are safe by construction (atomics, `framework.rs:188–207`).
- **Fix direction:** For `load_state`, deactivate → load → reactivate (the restart machinery already exists). For `save_state`, accept-if-plugin-declares-thread-safety or snapshot during a one-block mute; at minimum document. Prove with a test plugin asserting no concurrent save/process overlap (atomic in-process flag).

#### P2 — Unbounded `Vec::with_capacity(count)` from plugin-reported parameter count (UI-thread abort surface)

- **Where:** `list_params` trusts `params_ext.count()` (`clap_host.rs:1042–1043`); contrast audio ports capped at 64 (`clap_host.rs:1617–1621`).
- **Confidence:** Verified code; reachability needs a buggy plugin returning a huge count while already loaded (Likely).
- **Reachable path:** Open Parameters… for a plugin whose `params.count()` returns e.g. `u32::MAX`.
- **Impact:** Allocation abort on the UI thread (crash). Inconsistent with the port-count guard.
- **Fix direction:** Cap (e.g. 1024) with error → treat as 0 params + status message. Prove with test plugin returning `u32::MAX`: editor opens with capped/empty list, no abort.

#### P2 — Corrupt or version-skewed state blob fails the whole mount

- **Where:** `load_from_entry` propagates state errors with `?` (`clap_host.rs:816–820`); sync surfaces one error and mounts nothing for that slot (`clap_sync.rs:282–292`).
- **Confidence:** Verified.
- **Reachable path:** Project saved with plugin v2 state, opened with v1 (or hand-edited/truncated blob) → plugin slot empty until fixed.
- **Impact:** Total loss of the plugin (and its latency compensation) for what may be a recoverable preset mismatch. Built-in blobs are forward-tolerant (`framework.rs:394–403` skips unknown ids) but only for built-ins.
- **Fix direction:** On state-load failure, retry mount with no state, keep the plugin, warn "saved settings could not be restored". Prove: synth test fixture with `[0]` blob mounts with defaults + warning (the failing case already exists at `clap_host.rs:2775–2785` — flip its expectation).

#### P2 — Export child has no watchdog timeout; successful restart mid-render still aborts export

- **Where:** Render child spawned with `timeout: None` (`plugin_worker.rs:180`) vs scan's 15 s (`plugin_worker.rs:33,212`); only user cancel kills it (`plugin_worker.rs:54–60`). Mid-render restart succeeds (`export.rs:471–490`) but latency comparison then fails the export (`export.rs:401–404`).
- **Confidence:** Verified. (Note: architecture-map invariant claims a launch-time watchdog for export; the code has none — only cancel.)
- **Reachable path:** Export full song with a latent plugin that requests restart mid-render, or a plugin that hangs in `process`.
- **Impact:** Export aborts with `LatencyChanged` despite successful recovery; hung plugin wedges export until manual cancel (progress dialog is the only escape).
- **Fix direction:** Add idle/overall deadline to render child (with heartbeat extension, as the map intends); on restart-with-new-latency, adjust skip accounting instead of aborting (or restart the render from sample 0 automatically once). Prove with latency-changing test plugin: export completes, output aligned.

#### P2 — Shared 256-event buffer and 64-note tracking silently drop events

- **Where:** `CLAP_EVENT_CAPACITY = 256` (`clap_host.rs:42`) shared by params+notes+automation per block; drops at `:1285–1287,1301–1306`; overflow choke clears the whole buffer including pending params (`:1403–1404`); held sequencer notes capped at 64 (`:1139,1304–1306`) — the 65th simultaneous note is dropped with no synth fallback (`graph.rs:532–537` routes exclusively to CLAP when active).
- **Confidence:** Verified.
- **Reachable path:** Dense automation (8 lanes × tracks per 256-frame chunk, `graph.rs:1020–1032`) coinciding with a chord burst; or >64 overlapping sequencer notes on one CLAP instrument.
- **Impact:** Lost param moves / lost notes, no diagnostic. Stuck-note avoidance (choke-clears-all) is correct-by-design but collateral param loss is silent.
- **Fix direction:** Separate param and note queues (or reserve note slots, drop params first); count drops in telemetry (pattern exists: `log_issue_count`). Prove with 65-note chord test: either all notes sound or a drop counter increments visibly.

#### P2 — Garbage-overflow leaks retired plugin nodes forever (never deactivated)

- **Where:** `retire_clap_garbage`: ring full → 16 overflow slots → `std::mem::forget` + leaked-garbage counter (`graph.rs:1504–1517`); same for monitor feeds (`graph.rs:1467–1474`).
- **Confidence:** Verified.
- **Reachable path:** UI stops draining `clap_garbage_rx` (device stopped, app closing, UI wedged) while the engine keeps retiring nodes (>16 backlogged).
- **Impact:** Leaked `Box<ClapAudioNode>`s whose processors were stopped on the RT thread but whose plugin instances are never deactivated; repeated leaks accumulate instances/GUI state. Bounded and counter-visible, hence P2 not P1.
- **Fix direction:** Drain-or-teardown handshake: engine teardown path (device stop) must flush garbage before dropping channels (`main.rs:623–628` already drains once — extend to error paths). Prove: stop device with backlogged garbage, assert `leaked_garbage_count == 0`.

#### P2 — GUI: `set_scale` never called; editor polling stalls when audio is stopped

- **Where:** No host call to `Gui::set_scale` exists (grep: only the test plugin implements it, `clap_host.rs:2311`). `service_clap_instances` returns early without `audio_host`, skipping `poll_editor`/`poll_main_thread` (`clap_sync.rs:45–57`). `resize_hints_changed` is a no-op and `request_resize` returns `Ok` discarding the size (`clap_host.rs:533–538`) — fine for floating editors, noted for completeness.
- **Confidence:** Verified (absence by grep + read).
- **Reachable path:** HiDPI (125–150%) display → open native Wayland/X11 editor; or stop audio device with editor open, then plugin hides/closes its window.
- **Impact:** Editors may render at wrong scale (tiny/blurry) or ignore host scale; close requests unprocessed while audio stopped (zombie window state until restart). Focus itself is OS-owned (native windows, `clap_host.rs:2172–2182`) — egui key handling while a plugin window is focused is OS-dependent and was not exercised (Unknown).
- **Fix direction:** Call `set_scale` with the egui pixels-per-point after `create`/`show` (`clap_host.rs:950–969`); poll editors from a path not gated on `audio_host` (instances exist independently). Prove on a scaled display manually (device check) + unit test on the mock GUI log (`clap_host.rs:2705–2766` pattern).

#### P2 — `expect()` panics guarding CLAP command-ring reservations in sync/service

- **Where:** `clap_sync.rs:75,104,202` (`expect("reserved…")`); reservation relies on `slots()` pre-flush arithmetic (`engine_commands.rs:82–96`) staying in sync with subsequent `push` flushes.
- **Confidence:** Verified sites; Likely reachable only if backlog/pending interplay breaks the arithmetic (single UI thread today — fragile invariant, not yet a proven panic).
- **Reachable path:** Saturated CLAP ring (512, `graph.rs:898–901`) with pending `SetParam` backlog coinciding with a sync/restart burst.
- **Impact:** UI-thread panic = app crash (egui does not catch logic panics into recovery).
- **Fix direction:** Replace `expect` with graceful defer (`sync_pending = true`, already the mechanism at `clap_sync.rs:195–198`) and assert in debug. Prove with saturated-ring unit test in `engine_commands.rs` style forcing the Full path.

#### P2 — Parameter rescan invalidates the editor cache but not automation lanes

- **Where:** `take_params_rescan` only clears `param_cache` (`clap_sync.rs:53–55`); lanes keep stale `min/max/stepped/param_id` (`model.rs` `ParamLane`, `command.rs:80–98` maps via stored min/max). Removed params keep automating a dead id; changed ranges send out-of-spec values.
- **Confidence:** Verified.
- **Reachable path:** Plugin update mid-session changes param layout → rescan fires → existing lanes play back with old spec.
- **Impact:** Wrong automation values or dead lanes, silently. (Host does not clamp queued values — see P3.)
- **Fix direction:** On rescan, re-enumerate and drop/remap lanes whose id vanished or spec changed (mirror chain-edit lane handling in `clap_ui.rs:398–402`). Prove with mock plugin changing spec across restart.

#### P3 — Teardown fallback stops processing off the audio thread

- **Where:** `into_stopped` stops a started processor on the calling thread when the engine was torn down first (`clap_host.rs:1582–1591`, comment acknowledges). Normal path stops on RT (`graph.rs:1506`).
- **Confidence:** Verified. **Reachable:** quit/device-stop racing a mounted plugin that never reached the RT stop. **Impact:** CLAP thread-model violation on an error path; plugin-dependent crash risk. **Fix:** ensure engine-owned stop before channel teardown; keep fallback only as debug-assert. **Proof:** teardown-order test with started mock plugin.

#### P3 — Transport event carries constant fields; `is_last_block` is never signalled

- **Where:** `tempo_inc: 0.0`, header time `0` always (`clap_host.rs:1693–1701`); `process()` invoked via clack with no last-block indication (`clap_host.rs:1533–1542`). Built-ins ignore `_process` (`framework.rs:430–435`).
- **Confidence:** Verified for constants; Unknown for clack's internal `is_last_block` default (clack source not read).
- **Reachable path:** Third-party plugin using tempo-ramp or last-block flush. **Impact:** tempo-smoothing/last-block features inert. **Fix:** fill `tempo_inc` from adjacent tempo-map deltas if clack exposes it; document last-block limitation. **Proof:** mock plugin recording `Process` fields per block.

#### P3 — Host does not clamp queued parameter values to spec

- **Where:** `queue_param_value`/`push_param_event` pass `f64` through (`clap_host.rs:1270–1291`); clamping exists only inside built-ins (`framework.rs:94–100,277`) and implicitly via UI slider ranges (`clap_ui.rs:643–646`) / automation normalisation (`command.rs:93–97`).
- **Confidence:** Verified. **Reachable:** stale lane min/max (P2 above) or future callers. **Impact:** out-of-range values reach third-party plugins. **Fix:** clamp in `ClapAudioNode` against a cached spec range at activation; NaN → default. **Proof:** queue NaN/1e30, assert plugin receives clamped value.

#### P3 — Engine-side silent rejection of mounts (missing track slot / rack full)

- **Where:** `drain_clap_commands` returns the node as garbage when the track channel is absent (`graph.rs:1423–1439`); UI had already recorded it as mounted (`clap_sync.rs:267–280`), then removes it without setting `clap.error` (`clap_sync.rs:24–42`).
- **Confidence:** Verified. **Reachable:** mount racing track removal, or >`MAX_TRACKS` slots. **Impact:** plugin silently never sounds; user sees a configured plugin. **Fix:** surface rejection via telemetry/status. **Proof:** mount on removed track, assert status error.

#### P3 — Plugin path trust policy blocks projects referencing plugins outside CLAP folders (no relink flow)

- **Where:** load requires `.clap` extension + inside `default_clap_search_paths()` (`clap_host.rs:739–751`); scan likewise (`clap_host.rs:224`). Audio clips have relink (`media.rs`); plugins have no equivalent.
- **Confidence:** Verified (by-design security tradeoff). **Reachable:** open a project on a machine where the plugin lives elsewhere / portable project folder. **Impact:** "Install the plugin in a configured CLAP directory" — correct refusal, poor recoverability. **Fix:** guided relink that copies/registers the bundle into a search path with user consent. **Proof:** project fixture referencing /tmp bundle → relink → mounts.

#### P3 — Remaining polish: note-dialect fallback, channel truncation notes, builtin internal delays, compensation memory

- **Where:** dialect fallback assumes CLAP when preferred is absent (`clap_host.rs:1649–1653`); only note port 0 inspected (`clap_host.rs:1643–1654`); >2 output channels truncated, mono duplicated (`clap_host.rs:1552–1564`); built-in chorus wet delay ~11–19 ms and reverb predelay ≤100 ms unreported (`chorus.rs:20,82–105`, `reverb.rs:19,137–144` — dry-aligned by design, correct for PDC); per-track compensation preallocates 65,536 + 131,072 + 131,072 frames ≈ 2.5 MB × 16 tracks ≈ 40 MB (`graph.rs:106–108`).
- **Confidence:** Verified. **Impact:** edge-case silence for dialect-mismatched plugins; memory cost is fixed and bounded. **Fix:** log dialect choice at load; document builtin delays in plugin descriptions. **Proof:** dialect-mock load test.

### Lifecycle state diagram (as-is)

```
Discovered ──scan subprocess (15s kill, blacklist)──▶ Listed (builtins in-process always)
Listed ──Add Insert / Instrument (UI)──▶ Configured (Project: ClapPluginConfig{path,id,bypassed,state_blob})
Configured ──sync_clap_plugins_to_engine (UI thread)──▶ Loading
Loading ──dlopen+instantiate+state?+activate+latency.read (clap_host.rs:807–829)──▶ NodeReady(Stopped)
Loading ──any Err──▶ Error shown, slot unmounted (clap_sync.rs:282–292) [state Err: whole mount lost, P2]
NodeReady ──SetNode ring──▶ MountedOnRT (swap_node; lazily Started on first process_block, clap_host.rs:1526)
MountedOnRT ──SetParam/automation──▶ events queued (256-cap) ──▶ process() ──▶ params_applied ──▶ state snapshot (UI)
MountedOnRT ──request_restart | latency_changed | ports_rescan (take_restart_requested)──▶ Restarting:
    SetNode{None} ──▶ RT stop_processing ──▶ garbage ──▶ UI deactivate_node ──▶ Inactive ──▶ reactivate() ──▶ MountedOnRT (new latency read)
MountedOnRT ──SetBypassed──▶ Bypassed (latency→0, reset() on entry, flush_bypassed per block; instrument silent / effect passthrough)
MountedOnRT ──remove/replace/track-delete──▶ SetNode{None} ──▶ RT stop ──▶ garbage ──▶ UI deactivate ──▶ Dropped (Drop: close_editor hide+destroy)
Any ──audio device/sample-rate change──▶ snapshot states ──▶ drop host+instances+mounted ──▶ new engine ──▶ reload all from state_blob (main.rs:615–689)
Editor (orthogonal): has_editor ──open_editor(create+suggest_title+show)──▶ Open ──poll_editor: closed→destroy / hide / show──▶ Closed; Drop closes.
```

Removal-while-playing and bypass-while-playing are handled (RT stop before UI deactivate, `graph.rs:1504–1506` → `clap_sync.rs:29`); the hazards are the compensation reset (P1-3) and GUI destroy ordering on the replace path (old instance dropped at `clap_sync.rs:272` while its node may still be queued — CLAP permits main-thread GUI calls during processing, so Likely benign; marked Unknown, not a finding).

### Checked OK

- Latency summed once across instrument/inserts/returns/master-total; bypass zeroes that node's contribution; frozen tracks contribute 0 and carry no nodes (`graph.rs:261–277,651–655`; `clap_sync.rs:175–192`). Numeric tests pass (see trace).
- Automation stage delays incl. loop-wrap (`graph.rs:1761–1836` test passed); metronome aligned by total latency (`metronome.rs` test passed); recording timestamp mapping subtracts block + PDC (`recording.rs:922–934`, test passed).
- Scan isolation: per-bundle subprocess, timeout kill, output-file removal between bundles, mtime blacklist persisted atomically (`plugin_worker.rs:188–231`). Symlink-aware bundle collection, depth cap 8, search-path containment (`clap_host.rs:213–263,412–441`). Audio-port count capped at 64; channel counts validated 1..=8 (`clap_host.rs:1617–1634`).
- Load trust gate: only `.clap` inside configured search paths (or builtin pseudo-path) loads (`clap_host.rs:739–751`); sample-rate/block-size: activation always at engine rate with `MAX_BLOCK_FRAMES=8192`, graph chunks larger device blocks (`graph.rs:1026–1056`), plugin `max_frames` clamped per call (`clap_host.rs:1464–1467,2157`).
- Restart path re-reads latency (reactivate) and resends automation (`graph.rs:1440–1441`); note chase on instrument mount/bypass avoids stuck/double notes (`graph.rs:1483–1489`); sequencer splits chunks at note boundaries so offset-0 queueing is sample-accurate (`sequencer.rs:438–491`).
- RT hygiene of host wrappers: atomic-only log handler (`clap_host.rs:522–530`), pre-allocated ports/events (`:1194–1227`), non-finite sanitisation (`:1664–1667`), no drop of nodes on RT in the normal path (garbage ring + overflow). Built-in kernels: spec clamping on every entry (events, flush, state load), unknown state ids skipped, `assert_no_alloc` tests pass (12/12 daw-plugins).
- GUI lifecycle: floating-only with Wayland-first candidates (`clap_host.rs:2172–2182`), create/show/hide/destroy + close polling tested (`clap_host.rs:2705–2766` passed as part of daw-engine suite); editor param edits snapshot-then-record undo correctly (`clap_ui.rs:727–732`).
- Export: pre-roll from song start, latency skip, stopped tail render, atomic commit (`export.rs:377–424`); test suite passes including CLAP export tests.

### Not checked

- **Listening verification:** PDC numbers are test-verified; no human ear/device pass was done (latency-reset glitch duration, editor focus behaviour under Wayland/X11, HiDPI scale effect are Unknown until exercised).
- **Third-party plugins:** only in-repo test plugins (synth/half-gain/latency fixtures in `clap_host.rs:2184+`) exercised. No real-world `.clap` fixture (notably sidechain, >2ch, stateless, tail-reporting) was available in-tree to confirm P1-1/P1-2/P1-5 impact empirically.
- **Commands not run:** `cargo fmt --check`, `cargo clippy -D warnings`, full workspace tests, `daw-ui` tests, `--features jack/asio/pipewire/realtime`. Passed scope is exactly: `cargo test -p daw-plugins -p daw-engine --lib` (80 + 12 passed, 1 ignored in daw-engine).
- **Platform/feature code:** Windows/macOS GUI branches, `scripts/` packaging for `overdaw-clap`, CPAL device-rate-change-while-streaming behaviour, and clack internals (`is_last_block` default, `EventBuffer::sort` allocation-freedom) were read at call sites only, not verified in library source or on device.

### Tests needed

1. Tail: test plugin reporting tail=50,000; export asserts ring-out ≥ tail (today fails by P1-1 construction).
2. Sidechain/multiport: two-input-port plugin — assert sidechain buffer receives audio or load is rejected with error (P1-2).
3. Mid-playback mount of 37-sample plugin: assert no zero-run > 1 block (P1-3); companion bypass-toggle case.
4. Stateless mock plugin: edit param → reactivate → assert retention or warning (P1-5).
5. `params.count() = u32::MAX` mock: editor opens capped, no abort (P2).
6. Corrupt state `[0]`: mounts with defaults + warning (flip `clap_host.rs:2775` expectation) (P2).
7. Latency-changing mock in export: completes aligned or auto-restarts render (P2).
8. 65-note chord + automation flood: drop counter surfaced (P2).
9. Saturated CLAP ring + sync burst: no panic, deferred sync (P2).
10. Concurrency guard mock: atomic "in process" flag asserted clear during save/load (P2, Likely).

## Agent 04 — Recording, export & file safety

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

### Files read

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

### Executive summary

Project save, MIDI export, recovery snapshots and WAV export stage-then-commit correctly
(`AtomicFile`: `sync_all` + `persist`/`persist_noclobber`), and export refuses to clobber
protected media — that core is healthy. The losses are in lifecycles around it: a live
recording is invisible to the New/Open/Close/quit guards and to undo, so ordinary clicks
silently discard an entire take (P0-1); takes live only in RAM and are written
non-atomically on Stop, so a crash, kill, disk-full or OOM loses the whole performance
with no retry (P0-2). Export/bounce subprocesses have no timeout and bounce has no cancel
(P1-3). Most important fix: make `recording.session.is_some()` a first-class guard
predicate everywhere, and stage takes through `AtomicFile` with a parked-take retry.

### Data-flow traces

#### Record path (audio)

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

#### Export path (WAV mix / bounce / freeze)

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

#### Save path (project / MIDI / settings / recovery)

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

### Failure-sequence table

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

### Findings

#### P0-1 — Recording is invisible to project guards and window-close; ordinary clicks silently discard the whole take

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

#### P0-2 — Takes are RAM-only and written non-atomically; crash/disk-full at Stop loses the performance with no retry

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

#### P1-1 — Undo/redo/history-jump during recording replaces the project under the live session and silently fails the take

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

#### P1-2 — Recorded timeline integrity: ring overflow splices audio, stream death is silent, and input/output clock drift is uncompensated on the recorded copy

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

#### P1-3 — Export/bounce subprocesses have no timeout and bounce/freeze has no cancel or progress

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

#### P1-4 — Project-relative media resolution can silently bind the wrong file from the launch directory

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

#### P2-1 — Export overwrite consent is captured at pick time and goes stale; a successful export silently arms overwrite for the next run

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

#### P2-2 — No export progress, and the actionable MissingMedia list is erased by unrelated actions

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

#### P2-3 — Missing-media lifecycle: failures are cached forever, relink does no identity check, and there is no folder search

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

#### P2-4 — Recovery dialog does not identify the snapshot it offers

- **Where:** `crates/daw-ui/src/project_files.rs:100-104` (snapshot stores `origin` only,
  no timestamp), `:148-184` (newest across all projects selected), `:545-575` (dialog
  text names neither origin nor time).
- **Confidence:** Verified (F13).
- **Impact:** Wrong-project recovery; saving after recovery can overwrite an unrelated
  project file with another project's edits.
- **Fix direction:** Show origin path + snapshot mtime + project name; list candidates
  when several exist. Prove: two sessions' snapshots → dialog identifies each.

#### P2-5 — Take path selection is a racy exists-check feeding a truncating create, and long track names can make a take unsavable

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

#### P2-6 — There is no discard-take gesture; Escape only panics notes and held notes close inflated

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

#### P2-7 — Truncated audio files decode as silently-short clips (exports then bounce the hole)

- **Where:** `crates/daw-engine/src/audio_file.rs:110-138` (EOF/`IoError` breaks the loop;
  `DecodeError` packets skipped), `:209-222` (any non-empty prefix returns `Ok`).
- **Confidence:** Verified mechanism; **Likely** audible impact for MP3/FLAC truncations
  (WAV data-chunk length usually surfaces as a decode error/EOF — either way prefix wins).
- **Impact:** A half-downloaded or crash-truncated source plays/exports short with no
  MissingMedia warning; export `build_export_schedule` treats it as present.
- **Fix direction:** Compare decoded frames against the container's reported duration
  (where available) and surface a "truncated" warning distinct from missing. Prove:
  truncate a fixture mid-stream → load reports truncation instead of clean Ok.

#### P2-8 — Saving relativises CLAP bundle paths under the project folder, which the loader's trust gate then rejects on reopen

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

#### P2-9 — Tempo/arm mutations during a take are unguarded and rescale or misdirect the take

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

#### P2-10 — MIDI record ring overflow loses notes and strands note-offs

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

#### P3-1 — Atomic commits never fsync the parent directory; staged files keep restrictive temp permissions

- **Where:** `crates/daw-core/src/file_io.rs:29-37` (file `sync_all` only; `persist`
  retains `NamedTempFile`'s 0600 on Unix — **Likely**, tempfile's documented default).
- **Impact:** Post-commit power loss can lose the rename (F11, window Unknown);
  exported WAVs/projects may be unreadable by other local users/tools until chmod.
- **Fix direction:** fsync the parent dir after persist; set destination permissions
  (0644 umask-respecting) on the staging file before commit. Prove: `stat` on exported
  file; power-loss simulation is manual/VM-only (see recommendations).

#### P3-2 — Orphaned render/take/staging files are never garbage-collected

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

#### P3-3 — Smaller file-hygiene items (verified, low individual impact)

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

### Checked OK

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

### Not checked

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

### Tests / fault-injection recommendations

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

### Severity counts

- **P0:** 2 · **P1:** 4 · **P2:** 10 · **P3:** 3 (18 findings total; P3-3 bundles 5 minor items)

## Agent 05 — Persistence & format compatibility

- **Mode / scope:** `subsystem:persistence` — checklist 5. Project JSON serde,
  recovery snapshots, app settings, MIDI SMF, audio decode (untrusted files),
  WAV/MIDI export writing, CLAP state blobs, clipboard JSON, internal
  worker JSON. Out of scope: RT thread, DSP, UI focus (other subagents).
- **Tree:** branch `polish/m3-ui-followups`,
  HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0`
  ("Review fixes: contain status pill width, viewport-based dialog scroll heights").
  `git status` at start and finish: clean except pre-existing untracked
  `.opencode/skills/daw-deep-analysis/*` and root `DEEP_ANALYSIS-2026-12-08*.md`
  (not read for findings, not overwritten). `target/` is gitignored.
  No repo files were modified except this report.
- **Prompt count discrepancy:** the task says 56 `.rs` files under
  `crates/*/src`; the tree actually contains **60**. All 60 were read.
- **Files read — deep (40):**
  `daw-core`: `model.rs` (all 3166 lines), `command.rs`, `file_io.rs`,
  `midi.rs`, `shared.rs`, `time.rs`, `tempo.rs`, `history.rs`, `intervals.rs`,
  `lib.rs` (10/10).
  `daw-engine`: `audio_file.rs`, `export.rs`, `audio_edit.rs`,
  `audio_input.rs`, `midi_in.rs`, `tempo_clip.rs`, `host.rs`, `lib.rs` (8).
  `daw-plugins`: `framework.rs`, `lib.rs`, `chorus.rs`, `compressor.rs`,
  `delay.rs`, `drums.rs`, `dsp.rs`, `keys.rs`, `reverb.rs` (9/9).
  `daw-ui`: `project_files.rs`, `media.rs`, `app_settings.rs`,
  `audio_settings.rs`, `plugin_worker.rs`, `clipboard.rs`, `clip_process.rs`,
  `clip_edit.rs`, `track_render.rs`, `capture.rs`, `midi_input.rs`,
  `tempo_lane.rs` (12).
  `overdaw-clap/src/lib.rs` (1).
- **Files read — skim/partial (20):** `daw-engine`: `clap_host.rs`
  (persistence-relevant sections 120–339, 700–949 deep; rest skim + grep),
  `fx.rs`, `graph.rs`, `sequencer.rs`, `synth.rs`, `metronome.rs`
  (headers + persistence greps; no serde/file IO exists in them outside
  the sections noted). `daw-ui`: `clap_sync.rs` (90–308 plus head),
  `recording.rs` (finish/recording-path sections deep, rest skim),
  `main.rs` (settings/recovery/decode sections + greps),
  `clap_ui.rs`, `command_palette.rs`, `engine_commands.rs`,
  `keyboard_input.rs`, `mixer.rs`, `piano_roll.rs`, `status_bar.rs`,
  `theme.rs`, `timeline.rs`, `track_inspector.rs`, `transport.rs`
  (heads + persistence greps).
- **Manifests read in full (6):** root `Cargo.toml` + all five crate
  `Cargo.toml`. Serde-relevant facts: workspace pins
  `serde = { version = "1.0", features = ["derive", "rc"] }`,
  `serde_json = "1.0"`, `midly = "0.5"`, `hound = "3.5"`,
  `symphonia = 0.5, default-features = false, features = [wav, flac, mp3, ogg, vorbis, pcm]`;
  `daw-core` depends only on serde/serde_json/midly/tempfile/same-file;
  `daw-engine` adds the CPAL backend features (asio/jack/pipewire/realtime*
  forward to cpal; not compiled here). No `deny_unknown_fields` anywhere.
- **References read:** `.opencode/skills/daw-deep-analysis/references/
  {architecture-map,checklists,report-template}.md` (all).
- **Commands run (exact):**
  - `cargo test -p daw-core --lib` → **56 passed**.
  - `cargo test -p daw-engine --lib -- audio_file:: export::` → **14 passed**.
  - `cargo test -p daw-ui --bin daw-ui -- app_settings project_files` → **3 passed**.
  - Scratch repro crate at `/tmp/opencode/repro05` (path deps on
    `daw-core`/`daw-engine`, outside the repo) run twice with
    `cargo run` — results cited per finding as "repro05".
  - Not run: full workspace tests, `cargo fmt --check`, clippy, GUI/ear checks.
    See *Not checked*.

### Executive summary

Project files are written atomically, refuse to overwrite their own media,
and fail safe (current project preserved) on torn JSON — the plumbing is good.
What is missing is a *format*: there is no version field, `#[serde(default)]`
coverage is patchy, and `sanitized()` silently truncates/repairs on load, so
older/newer/hand-edited files either fail wholesale or lose data silently.
MIDI import silently discards CC/pitch-bend/programme/channel/time-signature
and mangles overlapping same-pitch notes; truncated audio files decode as
"OK" shortened clips. Settings never crash-loop (corrupt → defaults), but the
reset is silent and then persisted. No size caps exist on any untrusted
project/MIDI/audio read path or on the decoded-audio cache.

### Format inventory

| Format | Where | Versioning | Defaults / missing-field behaviour | Error handling |
|---|---|---|---|---|
| Project `.json` (`Project`) | `daw-core/src/model.rs:831-850,1198-1226`; save `daw-ui/src/project_files.rs:275-323` | **None.** No version/magic field anywhere (grep-verified); unknown fields ignored (no `deny_unknown_fields`) | Patchy: `Project.tempo_points/next_id/master_volume/master_delay/master_reverb/markers` defaulted, but `name/transport/tracks` required; `Track.patch/clips/volume/…` required; see P1-01 repro table | Torn/wrong-type JSON → `Err`, current project preserved (`project_files.rs:216-224`). Parseable-but-wrong values → silently sanitized/clamped/truncated (P1-02) |
| Recovery snapshot `session-<pid>-<nanos>.json` | `daw-ui/src/project_files.rs:100-184,379-437,545-614` | None | `RecoverySnapshot{origin, project}`: **no** field defaults — a snapshot missing `origin` fails entirely | Atomic write on worker thread; parse failure on Recover → status error only, file left on disk (P3-04) |
| App settings `settings.json` | `daw-ui/src/app_settings.rs:25-125` | None | Container `#[serde(default)]` (line 26): any missing field OK; any wrong-*typed* field fails the whole file → defaults | Corrupt/missing → `unwrap_or_default()` (line 79), no crash loop; numeric fields clamped on load (85-108); atomic save (123) |
| CLAP scan blacklist `clap-scan-failures.json` | `daw-ui/src/plugin_worker.rs:196-229` | None | `BTreeMap<PathBuf, SystemTime>`; corrupt → `unwrap_or_default()` | Atomic write; failures are best-effort (`let _ =`) |
| Plugin-worker job/result JSON (tempdir) | `daw-ui/src/plugin_worker.rs:13-30,81-186` | None (same binary both ends) | `Render.track_id` only default; `ExportConfig` all-required | Worker parse error → generic worker-exit error; result `Failed(String)` flattens error kind; **project is deserialized without `sanitized()`** (trusted self-generated input) |
| Discovered-plugin JSON (scan worker) | `daw-engine/src/clap_host.rs:129-140`, `plugin_worker.rs:95-96,214-219` | None; all fields required (internal) | — | Bad worker output → plugin silently skipped |
| System clipboard text | `daw-ui/src/clipboard.rs:14,44-55` | Text header `"OverDAW clipboard v2\n"` (string version only; inner JSON unversioned) | Inner `Clip/AudioClip/MidiNote` defaults as Project; `decode` → `None` on any mismatch | Foreign text ignored; pasted clips are **not** sanitized (P3-05) |
| MIDI SMF `.mid/.midi` | `daw-core/src/midi.rs` (whole file) | SMF header itself (format/PPQ); importer checks timing is metrical, otherwise ignores header format | n/a (binary) | Garbage/SMPTE → `Err`; truncated file can return `Ok` with fewer/zero tracks (P1-04) |
| Audio decode WAV/FLAC/MP3/OGG/Vorbis/PCM | `daw-engine/src/audio_file.rs:54-223` (symphonia features, root `Cargo.toml:27`) | Per-format headers via symphonia probe | n/a | Probe/garbage/empty → `Err`. **Truncated → `Ok` partial buffer** (P1-03) |
| WAV write (recordings) | `daw-engine/src/audio_input.rs:388-407` (hound Float32) via `daw-ui/src/recording.rs:617-721` | RIFF header | n/a | Direct `WavWriter::create` on final path — **not atomic** (P2-03) |
| WAV export | `daw-engine/src/export.rs:259-431` (hound PCM16/Float32) | RIFF header | `ExportConfig` has `Default` but serde requires all fields (internal job only) | Staged via `AtomicFile`, committed `overwrite`-aware; destination re-validated pre-commit (423) |
| CLAP plugin state blob in project | `daw-core/src/model.rs:451-467` (`Arc<[u8]>`, JSON number array); restore `daw-engine/src/clap_host.rs:816-820,1099-` | Opaque to host; built-ins use own `ODP1` magic (`daw-plugins/src/framework.rs:37,386-410`) | `state_blob` defaults to empty | Built-in loader: magic check, count capped 1024, values clamped, unknown param ids skipped. Third-party blobs fed to native code in-process (P2-05) |
| TOML | — | — | **No TOML data files in the app.** Only Cargo manifests. Settings/recovery/projects are all JSON | — |

### Round-trip fidelity matrices

#### Project JSON (save → load)

| Data | Verdict | Evidence |
|---|---|---|
| Name, transport, tempo points, tracks/clips/notes (within limits) | ✅ preserved | `model.rs:2607-2635` test; repro05 basic round-trips |
| `transport.playing` | 🔄 reset to `false` (by design) | `model.rs:1009`; test 2824-2841 |
| Tracks >16, effects >4/track, param lanes >8/track | ❌ **silently truncated** | `model.rs:971,1119,1138`; repro05: 20 tracks → loads as 16 |
| >4 return tracks | ❌ excess demoted to Instrument; their clips/sends already cleared | `model.rs:1145-1164` |
| Clips on return tracks, sends to non-returns, duplicate sends | ❌ silently dropped | `model.rs:1145-1153,1171-1185` |
| Invalid CLAP configs (blank path/id) | ❌ silently dropped | `model.rs:1108-1118` |
| Duplicate/zero IDs | 🔄 repaired (trimmed-note linkage preserved) | `model.rs:1031-1093,2158-2165`; tests 2862-2907, 2453-2469 |
| Out-of-range numbers (BPM 20–300, volumes, pan, pitch, velocity, gains, fades, offsets) | 🔄 clamped; non-finite → defaults | `model.rs:970-1196` |
| Unknown fields from a newer build | ❌ load OK, **dropped on next save** | repro05 F: `version`/`future_feature`/`new_field` absent after resave |
| New enum variants from a newer build (e.g. `Waveform::Triangle`) | ❌ whole file fails to load | repro05 G |
| Missing required fields (`patch`, `transport`, `clips`, …) | ❌ whole file fails to load | repro05 A,B,N,O,Q,R,S,T,U (next section) |
| Audio `file_path`, CLAP `bundle_path` | ⚠ relativized only on exact prefix match at save; else absolute paths baked in; missing files → MissingMedia flow | `project_files.rs:278-299,1122-1151` (P3-01) |
| Non-finite float field in memory at save time | ❌ serialized as `null`, file then **unloadable** | repro05 L (P2-02) |
| `state_blob` bytes | ✅ opaque round-trip | test `model.rs:2978-3008`; save-side errors swallowed (P2-05) |

#### MIDI SMF (import → export → re-import)

| Data | Verdict | Evidence |
|---|---|---|
| Note pitch/velocity/start/duration (non-overlapping) | ✅ | `midi.rs:322-359` test; repro05 basic case |
| Overlapping same-pitch notes | ❌ durations swapped: (vel100 dur1920 @0, vel80 dur480 @480) → (100 @0 dur960, 80 @480 dur1440) | repro05 overlap case; export sorts off-before-on (`midi.rs:257`), import pairs FIFO (`midi.rs:117-131`) |
| Base tempo + tempo points | ✅, clamped to 20–300 BPM | `midi.rs:91-101,168-171,190-222`; test 344-346 |
| Time signature | ❌ import **ignores it entirely** (`ImportedMidi` has no field, `midi.rs:22-28`); export quantizes denominator to a power of two (12→4, 3→1) | repro05 EXPORT denom12/denom3; Project::import_midi rounds clips using the *project's* sig (`model.rs:1566-1577`) |
| Track names | ✅ (invalid UTF-8 lossy-coerced, trimmed); empty → synthesized `"MIDI Track N"` | `midi.rs:102-107,161` |
| Channel | ❌ discarded on import; export assigns `track_idx % 16` | `midi.rs:109,231` |
| CC, pitch-bend, programme change, aftertouch | ❌ silently dropped (`_ => {}`) | `midi.rs:108-136`; repro05 MIDI1 (CC 1/99, bend, prog 42 all gone) |
| SysEx, other meta (key sig, markers, lyrics…) | ❌ dropped | same |
| Empty tracks / CC-only tracks | ❌ dropped on import | `midi.rs:156` (`if !notes.is_empty()`); repro05: `OnlyCC` track vanished; empty project track vanishes on re-import |
| Unclosed NoteOn at track end | ⚠ fabricated 1-tick note (`duration…max(1)`) even when start == track end | `midi.rs:140-154`; repro05: note 72 dur 1 at EOF |
| PPQ rescale (e.g. 480→960) | ✅ exact for 480; rounding via f64 `.round()` for odd PPQs | `midi.rs:311-316`; test 362-406 |
| SMPTE timing | ✅ rejected with typed error | `midi.rs:70-73`; repro05 SMPTE → `Err` |
| Format 2 (Sequential) | ⚠ **accepted** as parallel tracks (comment claims Format 0/1; format never checked) | `midi.rs:67` comment vs no check; repro05 Format2 → `Ok` |
| Audio clips, automation, synth/CLAP patch, markers, loop, playhead | ❌ not exported (MIDI file carries notes+tempo only), no UI caveat beyond track counts | `midi.rs:186-302` |
| Delta gaps > 0x0FFFFFFF ticks | ⚠ delta capped per event; later events shift earlier on re-import | `midi.rs:215-221,267-270` |
| Pitch >127 / velocity out of range (unsanitized Project) | 🔄 clamped silently on export | `midi.rs:250-251` |

#### Settings / recovery / clipboard / worker JSON

| Data | Verdict | Evidence |
|---|---|---|
| AppSettings field round-trip | ✅ | `app_settings.rs:131-166` test (passes) |
| AppSettings missing fields | ✅ defaults (container `#[serde(default)]`) | test line 163-164 |
| AppSettings one wrong-typed field | ❌ whole file → defaults, silently, then overwritten by autosave | `app_settings.rs:82-84,76-80`; `main.rs:1322-1326` (P2-04) |
| AppSettings out-of-range numbers | 🔄 clamped (zoom 0.5–2.5 prevents invisible-UI loop) | `app_settings.rs:85-108` |
| Recovery snapshot round-trip | ✅ within same build (currently) | `project_files.rs:394-405,581-602` |
| Recovery snapshot cross-version | ❌ no defaults/version; missing `origin` → total failure | `project_files.rs:100-104` (P3-04) |
| Clipboard notes | ✅ fresh IDs, pitch/velocity clamped via `add_note` | `clipboard.rs:361-375` |
| Clipboard clips | ⚠ pushed unsanitized (length 0, pitch 200, gain ∞, arbitrary `file_path` all survive paste) | `clipboard.rs:218-235` (P3-05) |
| Worker `Render` job | ⚠ internal-only; `track_id` defaulted, everything else required; project unsanitized in worker | `plugin_worker.rs:13-23,98-118` |

**repro05 missing-field results (all `Project::from_json`):** missing `patch` ❌,
missing `transport` ❌, `filter:{}` ❌, `master_delay:{}` ❌, `master_reverb:{}` ✅,
missing `clips` ❌, missing `name` ❌, missing `tempo_points` ✅, missing clip
`notes` ❌, missing track `volume` ❌, missing `transport.bpm` ❌, missing
`patch.gain` ❌, missing note `velocity` ❌. Unknown fields ✅ load (then dropped
on resave). Unknown `Waveform` variant ❌. Duplicate JSON keys ❌ (good).
Truncated JSON ❌ (good, current project preserved). 100 000-deep nested arrays
in an unknown field ✅ Ok (no stack crash). Empty `tracks:[]` → sanitized
invents one `"Track 1"`. NaN track volume → saved as `"volume": null` → reload ❌.

### Findings

Severity: **P0** = data loss/crash/RT violation · **P1** = wrong
audio/timing/recording behaviour or lost edits · **P2** = confusing UX,
perf cliff, untested risky area · **P3** = polish/tech-debt.
**P0: 0 · P1: 5 · P2: 5 · P3: 7** (17 findings).

#### P1 — Project JSON has no version and incomplete `#[serde(default)]` coverage

- **Where:** `crates/daw-core/src/model.rs:45-96,108-124,193-211,241-249,
  259-271,477-544,666-750,807-850` (struct definitions); load path
  `model.rs:1204-1226`. No `version` field exists on `Project` (grep-verified
  across `crates/`; the word appears only in a comment at `model.rs:522`).
- **Confidence:** Verified — repro05 (constructed and run): removing `patch`,
  `transport`, `clips`, `name`, `volume`, `bpm`, `patch.gain`, note
  `velocity`, or writing `filter:{}` / `master_delay:{}` each fails the
  **entire** load with `missing field …`, even though `SynthPatch`,
  `AdsrParams`, `FilterParams`, `MasterDelayParams`, `TransportState`,
  `LoopRegion`, `TimeSignature` all have `Default` impls that serde is never
  told to use. Only `MasterReverbParams` has container
  `#[serde(default)]` (`model.rs:150`) — repro05 confirms `master_reverb:{}`
  loads while `master_delay:{}` does not. The asymmetry proves the mechanism
  is accidental, not designed.
- **Reachable path:** open any project written by a build with a different
  field set — e.g. a future build adds a required-feeling field or renames
  one; or a hand-edited/merged JSON. The file opens in the *current* build
  fine today; the failure is guaranteed at the first schema change that
  touches a non-defaulted struct. This has already bitten once:
  `legacy_clap_effect` rename (`model.rs:522-524`) and the
  `projects_saved_before_master_reverb_load_with_it_off` test (2343-2355)
  exist precisely because a field was added without a full audit.
- **Impact:** whole-project open failure (user keeps current project, but the
  target file is bricked with only a serde `missing field` message), or —
  the mirror image — a newer file opened in this build loads with unknown
  fields silently dropped and **destroyed on the next save** (repro05 F:
  resaved JSON contains neither the future fields nor any marker they
  existed). Silent downgrade data loss.
- **Fix direction + proof:** add `#[serde(default)]` to every field whose
  containing struct implements `Default` (whole-struct
  `#[serde(default)]` on `SynthPatch`, `AdsrParams`, `FilterParams`,
  `MasterDelayParams`, `TransportState`, `LoopRegion`, `TimeSignature`,
  `TempoPoint`, `MidiNote` (field-level for `notes`/`clips`/`patch`), or a
  container default where the Default impl is the intended fallback).
  Introduce `format_version: u32` with `#[serde(default)]` (= legacy v0);
  current writer emits 1; loader rejects `> SUPPORTED` with an actionable
  "written by a newer OverDAW" error instead of silently dropping fields,
  and warns when unknown fields were dropped. Proof: golden-fixture tests —
  one JSON per historical shape (the legacy 5A fixture at
  `model.rs:2928-2954` is the pattern), plus a test that deletes each field
  in turn from a current save and asserts load still succeeds (catches the
  next missing default).

#### P1 — `sanitized()` silently truncates and repairs projects on load, with no report to the user

- **Where:** `crates/daw-core/src/model.rs:967-1196` (`Project::sanitized`,
  called by `from_json` at 1204-1207); UI open path
  `crates/daw-ui/src/project_files.rs:216-224` (status is only
  `Opened {path}`).
- **Confidence:** Verified — code + repro05 K (20-track project loads as
  `Ok` with 16 tracks). Silent-drop sites: `tracks.truncate(MAX_TRACKS)`
  (971), `clap_effects.truncate(MAX_TRACK_EFFECTS)` (1119),
  `param_automation.truncate(MAX_PARAM_LANES)` (1138), invalid CLAP configs
  dropped (1108-1118), excess returns demoted after their clips/sends were
  already cleared (1142-1164), return-track clips/audio/frozen/instrument
  cleared (1145-1153), empty `tracks` replaced by an invented track (972-997).
- **Reachable path:** open a project from a newer build with raised limits,
  a hand-merged JSON, or any file whose limits were legitimately exceeded;
  then save. The dropped tracks/lanes/effects are gone forever, and nothing
  in the UI ever said they were dropped. Combined with P1-01's missing
  version, an older binary cannot distinguish "my limits" from "corrupt".
- **Impact:** silent, permanent loss of musical content on a routine
  open→save round-trip. This is the worst kind of persistence bug: the save
  *succeeds* and reports `Saved …` (`project_files.rs:310`).
- **Fix direction + proof:** make sanitization accountable —
  `sanitized_with_report()` returning counts (tracks dropped, effects
  dropped, lanes dropped, clips cleared, IDs repaired, values clamped);
  `Project::from_json` keeps the simple signature, UI uses the reporting
  variant and shows a persistent status/warning ("Loaded with repairs: 4
  tracks dropped (limit 16)"). Proof: unit tests asserting report counts for
  the repro05 K case and each drop site; UI test that the warning appears.

#### P1 — Truncated/corrupt audio decodes as a successful shortened clip

- **Where:** `crates/daw-engine/src/audio_file.rs:110-138,209-223`;
  baked into the project at `crates/daw-ui/src/media.rs:234-252`
  (`duration_secs = buffer.duration_secs()` of the partial buffer).
- **Confidence:** Verified — repro05 (constructed and run): a valid 44 100-frame
  WAV truncated to 50% / 90% of its bytes decodes as
  `Ok(22044 frames)` / `Ok(39688 frames)`. Mechanism in code: packet
  `UnexpectedEof` breaks the loop as if at natural end (111-117), and a
  decoder `IoError` also breaks (132); anything decoded so far is returned
  as success (216-222). Garbage/empty files correctly `Err` (repro05).
- **Reachable path:** import (drag-drop, picker, `MediaLoader`) any
  truncated WAV/FLAC/MP3/OGG — copied incompletely, damaged card, partial
  download. Also every project referencing such a file at open/export:
  launch/playback and WAV export silently use the shortened audio;
  `MissingMedia` machinery never triggers because decode "succeeded".
- **Impact:** wrong audio and wrong clip duration with no warning; on
  import the truncation is cemented into the saved project
  (`duration_secs`), so even replacing the file later keeps the short
  window. Silent data loss of the tail of the recording.
- **Fix direction + proof:** symphonia's `CodecParameters` carries
  `n_frames: Option<u64>` (verified in symphonia-core 0.5.5
  `codecs.rs:267`). After the loop, if `n_frames` is `Some(expected)` and
  decoded frames < expected (allowing a small tolerance for formats whose
  header counts are approximate), return `Err(Decode("…truncated…"))` so
  the existing `MissingMedia`/relink flow engages; at minimum surface a
  partial-decode warning distinct from success. Proof: repro05's two
  truncated-WAV cases must become `Err`; add them as regression tests next
  to `decode_audio_bytes_and_file_extract_stereo_samples_and_peaks`
  (`audio_file.rs:604-630`), plus a mid-stream-corrupt FLAC/MP3 case.

#### P1 — MIDI import/export silently discards most of the SMF and mangles overlapping notes

- **Where:** `crates/daw-core/src/midi.rs:67-177` (import),
  `:186-302` (export); project adoption `model.rs:1547-1594`.
- **Confidence:** Verified — repro05 MIDI1/overlap/empty-track cases
  (constructed and run) plus code reading:
  - Only NoteOn/NoteOff, Tempo, TrackName are read; CC, pitch-bend,
    programme change, aftertouch, SysEx and all other meta hit `_ => {}`
    (133,136). Channel is used only to pair notes, then thrown away (109);
    export reassigns `idx % 16` (231).
  - Time signature is never imported (no field in `ImportedMidi`,
    22-28), so a 6/8 file imported into a 4/4 project gets clip lengths
    rounded to the wrong bar grid (`model.rs:1566-1577`).
  - Tracks with no notes (empty, CC-only) are dropped (156); repro05's
    `OnlyCC` track vanished.
  - Unclosed NoteOn at EOF becomes a fabricated 1-tick note (140-154).
  - Overlapping same-pitch/same-channel notes export→import with swapped
    durations (repro05: 1920/480 → 960/1440) because export emits
    off-before-on at equal ticks (257) and import pairs FIFO (117-131).
  - A half-truncated SMF returned `Ok` with 0 tracks (midly partial parse)
    — UI then reports the generic "file is empty or track limit reached"
    (`project_files.rs:776`), not "file is truncated".
  - Tempo adoption in `Project::import_midi` triggers when there are no
    existing *notes* — it does not consider existing audio clips
    (`model.rs:1551-1564`), so importing MIDI into an audio-only project
    changes BPM/tempo map (audio is retimed to keep seconds, follow-tempo
    clips change duration). Track-limit truncation *is* reported by the UI
    (`project_files.rs:769-773`), event-type loss is not.
- **Reachable path:** Import MIDI… / drag a `.mid` from any other DAW;
  Export MIDI…. Pitch-bend/CC-driven performances (vibrato, expression,
  sustain pedal — CC64 is just a controller here) come back as plain notes
  with no warning.
- **Impact:** silently wrong musical performance on import; meter errors;
  corrupted rhythms for repeated-note figures. Users cannot tell what was lost.
- **Fix direction + proof:** extend `ImportedMidi` with loss accounting
  (`dropped: {cc, pitch_bend, program, sysex, channels: HashSet<u8>,
  time_signature: Option<…>}`) and surface it in the import status
  ("Imported 3 tracks; dropped 41 CC, 12 pitch-bend events; file is 6/8,
  project is 4/4"). Adopt the file's time signature when the project is
  empty of musical content, mirroring the existing BPM rule (1556-1564).
  For same-pitch overlaps, assign overlapping notes distinct channels on
  export (≤16 voices) and group by channel on import — or document and
  test the limitation. Treat a truncated parse (midly track iterator
  ending mid-track) as an `Err` naming truncation. Proof: repro05 overlap
  case must round-trip durations; import-count assertions in
  `midi.rs` tests.

#### P1 — No size/count caps on any untrusted read path; decoded-audio cache is unbounded

- **Where:** project load `model.rs:1223-1226` (`read_to_string` whole file);
  recovery read `project_files.rs:581-583` (`fs::read` whole file);
  MIDI `midi.rs:180-183` (`fs::read` whole file); sanitization caps only
  track/effect/lane counts *after* full parse (`model.rs:971,1119,1138`) —
  notes per clip, clips per track, automation points, markers, tempo
  points and `state_blob` length are uncapped; audio cache
  `audio_file.rs:286-290,377-395` (per-clip cap 64M frames at 151-155, but
  `entries` + `tempo_audio` grow without a global budget);
  `compile_sequence` on open (`model.rs:2058-2147`, called from
  `replace_project` via `sync_project_to_engine`,
  `project_files.rs:264`) expands every note ×2 and sorts on the UI thread.
- **Confidence:** Verified (code) for unbounded reads/allocations; Likely
  for crash magnitude — no giant-file run was performed (see Not checked).
  serde_json's own recursion behaviour is safe (repro05: 100 000-deep
  nesting in an unknown field loads `Ok`, no stack overflow), so the
  exposure is breadth (object counts) and retained bytes, not depth.
- **Reachable path:** open a crafted/shared `.overdaw.json` (e.g. a project
  with a clip containing millions of notes, or a 100 MB `state_blob` number
  array), a large/crafted `.mid`, or a project referencing many distinct
  large media files. Parse allocations are several × file size before
  `sanitized()` truncates anything; the audio cache then retains every
  referenced buffer (512 MiB per clip × N clips) plus stretched
  follow-tempo copies.
- **Impact:** UI freeze or OOM-kill on open/import — with the current
  project in memory. Recovery snapshots (10 s, only while dirty) may or may
  not cover the loss window, so a crash-while-opening can cost unsaved edits.
- **Fix direction + proof:** reject regular files above a generous cap
  (e.g. project/MIDI/recovery > 256 MiB → actionable error) before reading;
  stream project JSON via `serde_json::from_reader(File)` to avoid the
  `String` copy; add count caps in `sanitized()` for notes/clips per track,
  automation points, markers, tempo points and `state_blob` bytes, with the
  P1-02 report surfacing drops; give `AudioBufferCache` a global byte
  budget with eviction (the per-clip 512 MiB guard at `audio_file.rs:151`
  stays as the local backstop). Proof: tests with a generated 1M-note clip
  asserting load is rejected/capped without multi-GB allocation; cache
  budget unit test.

#### P2 — Single media-loader thread has no timeout; a hung/panicked decode wedges all media loading and strands `pending` paths

- **Where:** `crates/daw-ui/src/media.rs:39-96` (one spawned thread,
  sequential `recv` loop at 45-58; session check only *between* jobs),
  send-failure handling at 80-95; callers ignore the `bool`:
  `sync_audio_clips_to_engine` inserts into `pending` *before* requesting
  (99-110), `import_audio_at`/`relink_audio` ignore it (160-167).
- **Confidence:** Verified (code) for the stuck-state logic; Unknown for
  the trigger (whether a specific crafted file hangs/panics symphonia
  0.5.5 — not fuzzed here).
- **Reachable path:** import/open a project referencing a pathological
  audio file ( crafted FLAC/MP3 that loops the decoder, or a FIFO/device
  path — `decode_audio_file`'s `File::open` at `audio_file.rs:56` blocks
  forever on a FIFO; **hypothetical repro**, not run). If the worker thread
  dies (panic) the channel closes: every later `request()` returns `false`,
  callers discard it, `pending` keeps the path forever (so it is never
  retried), and no status ever explains why media stopped loading. The
  CLAP scan path already solves this shape with a subprocess + 15 s timeout
  (`plugin_worker.rs:32-33,212`).
- **Impact:** permanent loss of audio import/playback loading for the
  session with no diagnosis; restart required.
- **Fix direction + proof:** apply the pending-set accounting only on
  successful send (or remove on failure + record a cache failure);
  run decodes behind a timeout (subprocess like scan, or a watchdog that
  abandons+respawns the loader thread — session counter already exists at
  `media.rs:43,69-74`); also `metadata().is_file()`-check paths before
  open in `decode_audio_file`/`import_midi_file`/`load_from_file`.
  Proof: unit test with a closed receiver asserting `pending` is cleared
  and a failure is recorded; FIFO-path test asserting prompt `Err`.

#### P2 — Non-finite floats poison the saved project file (serialized as `null`, then unloadable)

- **Where:** save path `model.rs:1215-1220` + `project_files.rs:275-302`
  (clones the in-memory project and serializes **without** `sanitized()`);
  serde_json writes `null` for NaN/±∞ f32/f64.
- **Confidence:** Verified for the serialization behaviour — repro05 L:
  `volume = NaN` → saved JSON contains `"volume": null` → reload fails
  `invalid type: null, expected f32`. Likely for reachability: normal UI
  sliders are finite and load-time sanitize cleans files, but
  `paste_clips` bypasses sanitize entirely (`clipboard.rs:218-235`, P3-05),
  so a crafted clipboard JSON with `"gain": 1e999` (→ ∞) pasted as an audio
  clip, then saved, bricks the project file. **Hypothetical end-to-end
  repro** (paste→save not driven through the GUI); the two halves
  (unsanitized paste, null-on-save) are each code/repro-verified.
- **Impact:** a project that saves "successfully" cannot be reopened —
  total loss of that file (current in-memory project still exists until
  restart, recovery snapshot has the same poisoned value if taken after).
- **Fix direction + proof:** sanitize (or at least finite-check every float
  field) in `finish_save`/`save_to_file_with_overwrite` before serializing,
  and/or custom `serialize` f32/f64 helpers mapping non-finite → the
  field's documented default. Proof: test that round-trips a project with
  NaN/∞ injected into each float-bearing struct (volume, pan, patch gain,
  ADSR, filter, master fxs, automation points/curves, param lanes, audio
  gain/offset/duration) and reloads it.

#### P2 — Recorded takes are written directly to their final path (not staged atomically)

- **Where:** `crates/daw-engine/src/audio_input.rs:388-407`
  (`WavWriter::create(path)` truncates/creates in place);
  `crates/daw-ui/src/recording.rs:660-680` (unique-name search, direct
  write, clip added only on success), `:690-698` (clip-add failure after
  the file is already written returns `false` with the WAV orphaned).
- **Confidence:** Verified (code). Mitigations already present: the
  per-take filename search (662-672) means an existing take is never
  truncated by a new one, and no project clip references the file until
  the write succeeds — so previous takes and the project file are safe.
- **Reachable path:** disk-full or kill during `finish_recording`, or the
  clip-add failure path. The take's samples exist only in memory; on write
  error the user gets a status message but the performance is gone and a
  partial WAV orphan sits in the Recordings folder (next take gets the
  `-1` suffix). Clip-process/render paths are better (see Checked-OK).
- **Impact:** lost take on transient I/O failure + on-disk partials;
  violates the stage-then-commit rule the rest of the app follows
  (`AtomicFile`, `daw-core/src/file_io.rs:25-37`).
- **Fix direction + proof:** write takes through `AtomicFile` with
  `commit(false)` (noclobber) inside the unique-name retry loop, so the
  suffix search and the commit are one atomic decision; keep the clip-add
  failure case from orphaning (delete or keep-and-reference the file).
  Proof: fault-injection test (read-only directory / full-device double)
  asserting no file appears at the take path and the error is surfaced
  with the take retained for retry.

#### P2 — Corrupt settings are silently reset to defaults and then overwritten (no crash loop, but silent loss)

- **Where:** `crates/daw-ui/src/app_settings.rs:76-84`
  (`load_from … .ok()?` → `load()` `unwrap_or_default()`); autosave
  `crates/daw-ui/src/main.rs:1322-1326,577-589`.
- **Confidence:** Verified (code + existing sanitize test passes).
  Explicitly **not** a crash loop: load has no panic path, `ui_zoom` is
  clamped to 0.5–2.5 (92-96) and `inspector_width` to 240–420 (97-101), so a
  corrupt file cannot wedge the UI invisible at startup.
- **Reachable path:** hand-edited or torn `settings.json`, or any single
  field with the wrong JSON type (container default only covers *missing*
  fields). `load_from` returns `None`, the app starts with defaults —
  recent projects, input device, record offset, zoom all gone — then the
  layout autosave writes defaults over the file. `save_settings` also
  records the *attempted* settings as persisted even on `Err` (main.rs:581),
  so a transient write failure is not retried until a setting changes again
  (status is shown once).
- **Impact:** silent loss of user preferences (recoverable only by
  re-doing them); no diagnostic anywhere.
- **Fix direction + proof:** on parse failure, rename the bad file to
  `settings.json.corrupt` (timestamped) before falling back, and surface a
  one-time status; or parse field-by-field from `serde_json::Value` so one
  bad field doesn't reset the rest. Proof: test with
  `{"metronome_gain": 0.7, "ui_zoom": "big", "record_offset_ms": 12}` —
  gain/offset survive, the corrupt file is preserved under the new name,
  and the app still starts.

#### P2 — CLAP state persistence: native restore is in-process, and save failures are swallowed

- **Where:** restore `crates/daw-engine/src/clap_host.rs:816-820`
  (`try_load_instance_state` → plugin `state` extension load),
  `crates/daw-ui/src/clap_sync.rs:253-262` (mounts happen in-process on
  the UI thread during project sync); capture
  `clap_sync.rs:147` (`&& let Ok(blob) = loaded.save_state()` — errors
  silently skipped); bundled path restriction
  `clap_host.rs:742-751` (good, see Checked-OK).
- **Confidence:** Verified (architecture/code); Unknown for exploitability
  (depends on an installed plugin's state parser tolerating a crafted blob).
  Contrast with scan/export, which are subprocess-isolated
  (`plugin_worker.rs:35-79,175-186`): mounting/restoring is not.
- **Reachable path:** open a foreign project referencing an *installed*
  plugin id with a crafted `state_blob` (JSON number array — size uncapped,
  P1-05). The blob is handed to native code in the DAW process; a parser
  bug there crashes the host (project + possibly unsaved edits in this
  session rely on the 10 s recovery snapshot). Separately, if a plugin's
  `save_state` errors during Save/recovery, the stale blob is written and
  the UI reports success — the preset change is lost on reload with no trace.
- **Impact:** crash on open (plugin-dependent) or silent preset loss.
- **Fix direction + proof:** cap `state_blob` size in `sanitized()` and
  surface blob-load failures per plugin in the rack (not just `first_err`,
  `clap_sync.rs:282-293`); make `snapshot_clap_states_into_project` return
  failures so Save can warn ("could not save state for X") instead of
  silently writing the stale blob. Long-term, mount/restore in the worker
  subprocess. Proof: a fake plugin whose state-save fails → Save warns and
  does not claim clean success; oversized-blob fixture is dropped with a
  report entry (ties to P1-02).

#### P3 — Media path portability: relativization is best-effort, no Collect-All, non-UTF8 names are lossy

- **Where:** save `project_files.rs:278-299`; open
  `project_files.rs:1122-1151`; path→string conversions
  `media.rs:241-246`, `recording.rs:693`, `track_render.rs`/`clip_process`
  render references, `model.rs:360` (`file_path: String`).
- **Confidence:** Verified (code); hypothetical repros not run through the
  GUI (symlinked project folder case).
- **Reachable path / impact:** (a) Relativization succeeds only when the
  stored string `strip_prefix`es the lexically-absolute project folder —
  symlinked folders (`/tmp`→`/private/tmp`), `.`/`..` components, or
  CWD-relative legacy refs leave **absolute paths** (host layout, usernames)
  baked into shared projects; there is no "Collect All & Save" to copy
  external media in, so moving the project breaks every external ref
  (MissingMedia flow is the only remedy). (b) On open, a missing
  project-relative file falls back to the *same relative path from the
  process CWD* if that exists (1128-1132) — a foreign project can silently
  bind to a same-named file in the launch directory. (c) All media/plugin
  paths pass through `to_string_lossy()`: a Linux file with non-UTF8 bytes
  in its name imports/decodes fine as `PathBuf`, but the stored clip path
  is corrupted with U+FFFD and the media is missing after reload.
- **Fix direction + proof:** canonicalize both sides before
  `strip_prefix` (resolve symlinks/`..` via `absolute`+component
  normalization or `canonicalize` when present); drop or explicitly warn on
  the CWD fallback; store paths as `PathBuf` (serde handles OsString on
  Unix) or reject lossy conversions at import with a clear error. Add a
  "collect media" action copying referenced files beside the project
  (tempfile+rename, noclobber). Proof: symlinked-folder save/load
  round-trip test; non-UTF8 filename test on Unix.

#### P3 — MIDI export quantizes time signatures and silently omits non-note data

- **Where:** `crates/daw-core/src/midi.rs:193-194` (denominator →
  `trailing_zeros` capped at 7), `:215-221,267-270` (per-event delta capped
  at `u28::MAX`), `:250-251` (pitch/velocity clamps), `:230-297` (audio,
  automation, patch, loop, markers never written); UI
  `project_files.rs:725-743` (status: `Exported MIDI to …`, no caveats).
- **Confidence:** Verified — repro05: denominator 12 exports as `2^2=4`,
  denominator 3 as `2^0=1` (in-app `ticks_per_beat` uses the raw value,
  `time.rs:43-46`, so a hand-edited 12-based sig plays one way in OverDAW
  and exports as a different meter); empty tracks export fine but vanish
  on any re-import.
- **Reachable path:** Export MIDI… on a project with a non-power-of-two
  denominator (only reachable via hand-edited JSON today — UI offers
  standard sigs), gaps >268M ticks, pitches >127 (unsanitized), or any
  expectation that audio/automation/patch travel along.
- **Impact:** wrong meter in other DAWs; silent omissions mislead users who
  treat the `.mid` as a project export.
- **Fix direction + proof:** reject or clearly map non-power-of-two
  denominators at export (error naming the track/sig), and add the export
  status caveat ("notes and tempo only; audio/automation not included").
  Proof: denom 3/6/12 unit tests asserting the chosen behaviour; conductor
  track should extend to the last note end so strict importers don't
  truncate the song at the last tempo point.

#### P3 — `AtomicFile` has no directory sync, owner-only mode, and no orphan cleanup

- **Where:** `crates/daw-core/src/file_io.rs:13-44` (staging +
  `sync_all` + persist; no parent-dir fsync); users:
  project save, settings, MIDI export, recovery, blacklist (`plugin_worker.rs:228`),
  WAV export staging (`export.rs:377,424`).
- **Confidence:** Verified (code) for missing dir-sync; Likely for the
  0600 mode (tempfile crate default on Unix — not stat-verified here).
- **Reachable path / impact:** power loss immediately after a successful
  save can lose the rename (old file reappears / new file vanishes) even
  though the data was synced — the UI already reported `Saved`. A kill -9
  mid-write leaves the staging temp file (a full copy of the project/WAV)
  in the destination directory; nothing sweeps project-dir staging files
  (only recovery-dir locks are swept, `project_files.rs:119-133`).
- **Fix direction + proof:** fsync the parent directory after persist
  (best-effort per-platform); sweep `.<name>*.tmp` staging leftovers next
  to recent projects on open, or stage in the data dir. Proof: kill-mid-write
  test asserting the destination is intact (already covered for the
  commit boundary by `file_io.rs:57-76` test) plus a dir-fsync presence
  check in code review; mode assertion test if 0644 is intended.

#### P3 — Export/render subprocess has no watchdog timeout (scan has one)

- **Where:** `crates/daw-ui/src/plugin_worker.rs:175-186`
  (`child("--render-wav", …, None, cancel)` — no deadline);
  `track_render.rs` render jobs have no cancel at all; WAV export dialog
  cancel exists (`project_files.rs:929-940`).
- **Confidence:** Verified (code).
- **Reachable path / impact:** a plugin that hangs in `process()` wedges
  the export (cancel button works) or a track freeze/bounce (no cancel —
  the `track_render` job slot stays occupied and further renders are
  refused) indefinitely. If the app is killed, the orphan child can still
  finish and commit the WAV to the user's destination (`export.rs:424`)
  after the app is gone. Scan timeout is 15 s (`plugin_worker.rs:33,212`)
  — renders legitimately run long, so this needs a heartbeat/idle timeout,
  not a fixed cap.
- **Fix direction + proof:** progress heartbeat from the worker (frames
  rendered) with an idle-progress watchdog that only fires when no frames
  advance; kill the child on parent exit paths already covered by `Drop`
  ordering. Proof: fake hanging plugin fixture → export aborts with a
  timeout error instead of spinning forever.

#### P3 — Clipboard clip paste bypasses `sanitized()`

- **Where:** `crates/daw-ui/src/clipboard.rs:52-55` (decode),
  `:218-235` (`paste_clips` pushes cloned `Clip`/`AudioClip` directly).
- **Confidence:** Verified (code). Note paste (`paste_notes` →
  `add_note`, 361-375) *does* clamp pitch/velocity/duration.
- **Reachable path:** paste OverDAW-header JSON from the system clipboard
  (another window is the intended source; any app/website that can write
  the clipboard is the untrusted source) carrying `length_ticks: 0`,
  pitch 200, velocity 0, `gain: 1e999`, arbitrary `file_path`, u64::MAX
  ticks. Playback clamps most of it at compile time
  (`model.rs:2077-2078`), but the values persist in the project and feed
  the P2-02 save-poisoning chain and unbounded-count issues (P1-05).
- **Impact:** malformed project state from a paste; mostly latent until save.
- **Fix direction + proof:** sanitize pasted clips individually (reuse the
  load-time clamps) or run `project.sanitized()` on the affected tracks
  after paste while keeping the fresh IDs `paste_clips` assigns. Proof:
  clipboard fixture with out-of-range values asserting clamped state after
  paste (pattern exists at `clipboard.rs:468-488`).

#### P3 — Recovery dialog does not identify the project or snapshot time, and snapshots are version-fragile

- **Where:** `crates/daw-ui/src/project_files.rs:100-104`
  (`RecoverySnapshot` no defaults), `:545-575` (dialog text is generic —
  `origin` path and snapshot mtime are never shown), `:576-613`
  (failed parse → status error, `previous` cleared in memory, corrupt file
  left on disk).
- **Confidence:** Verified (code).
- **Reachable path / impact:** after a crash with multiple projects in
  play, the modal offers "Recover / Discard" for the newest snapshot
  without saying which project it belongs to or when it was taken —
  Recover replaces the current project. A snapshot from another build
  missing `origin` (or any future required field) fails parse: editor keys
  stay blocked while the modal is up (`blocks_editor_keys`,
  `project_files.rs:62-73`), the user must Discard what might be their
  only copy of unsaved work, and if the app crashes again before a newer
  snapshot lands, the same corrupt file is offered again next launch.
- **Fix direction + proof:** show `origin` (or "unsaved new project") and
  the snapshot's modified time in the dialog (both are available:
  `snapshot.origin`, file mtime already computed in `discover` at
  162-168); add `#[serde(default)]` to `RecoverySnapshot` fields; on parse
  failure rename the file to `*.corrupt` and offer Discard-with-quarantine
  instead of leaving it as the newest candidate. Proof: fixture snapshot
  without `origin` loads (origin `None`); dialog text test.

#### P3 — Installer script executes downloads from a predictable temp path without integrity checks

- **Where:** `scripts/install-free-clap-plugins.ps1:47`
  (`$env:GITHUB_TOKEN` → `Authorization: Bearer …` header),
  `:55` (asset URL/name taken from the GitHub API response),
  `:86-95` (`Install-WithInstaller`: `Join-Path $env:TEMP $asset.Name` →
  `Invoke-WebRequest` → `Start-Process`), `:69` (`Expand-Archive`).
- **Confidence:** Verified (read the script; not executed — no PowerShell
  run in this Linux environment). Whether `Invoke-WebRequest` forwards the
  `Authorization` header across the redirect to the CDN asset host is
  PowerShell-version dependent: **Unknown**.
- **Reachable path / impact:** a user running the opt-in
  `-IncludeInstallers` flow downloads an `.exe` to a *predictable* shared
  temp path (another local user/process can pre-plant or swap it) and runs
  it with no hash/signature pinning against the manifest. The zip path is
  better (GUID work dir, `finally` cleanup at 61-81) but also unhashed.
  The token header is sent to `api.github.com` and passed along to the
  asset download request (line 66 uses the same `$headers` for the asset
  URL, which redirects off-origin).
- **Fix direction + proof:** GUID temp dir for installers too (mirror the
  zip path), pin expected SHA-256 per asset in
  `plugins/free-clap-plugins.json` and verify before `Start-Process`, and
  don't attach the `Authorization` header to asset downloads (only to the
  API calls). Proof: script-level test with a stubbed download asserting
  hash-mismatch abort; manual review on Windows (not done here).

### Checked OK (evidence-backed)

- **Torn/foreign project JSON fails safe:** `Project::from_json`
  (`model.rs:1204-1207`) → `load_from_file` wraps serde errors as
  `InvalidData` (1223-1226); the Open action only replaces the current
  project on `Ok` (`project_files.rs:216-224`), and dirty projects are
  guarded by the save-first modal before any replace
  (`project_files.rs:197-204,502-543`; test `dirty_project_is_preserved…`
  passes). repro05: truncated and duplicate-key JSON both `Err`.
- **Unknown fields / deep nesting do not crash:** no `deny_unknown_fields`
  anywhere; repro05 loaded unknown `version`/`future_feature` fields and a
  100 000-deep nested unknown value without error or stack overflow.
  (The *loss* side is P1-01/P1-02.)
- **Load-time value hygiene:** BPM clamped 20–300
  (`time.rs:176-181`, `model.rs:1010`), non-finite floats replaced,
  volumes/pans/gains/fades/offsets clamped, pitch ≤127, velocity 1–127,
  IDs de-duplicated with trimmed-note halves kept linked
  (`model.rs:1031-1093`), sends validated against return tracks
  (1155-1185), `next_id` repaired (1194, 898-916), `playing` forced off
  (1009). Existing tests cover each (`model.rs:2343-2365,2594-2604,
  2824-2841,2862-2907,2910-2954,2978-3008,3011-3071,3074-3094,3144-3154`).
- **Atomic user-data writes (project/settings/MIDI/recovery/blacklist/WAV
  export):** `AtomicFile` stages in the destination directory, `sync_all`s,
  then `persist`/`persist_noclobber` (`file_io.rs:14-44`, test 57-76);
  WAV export re-validates the destination after rendering, before commit
  (`export.rs:423-424`); destination-vs-input identity uses same-file
  checks (hardlink/symlink-aware, `file_io.rs:46-55`), with a passing test
  that a hardlinked alias of source media is refused (`export.rs:587-618`).
  Missing-media export requires explicit permission (test 732-775 passes).
- **Recovery mechanics:** dirty-only snapshots every 10 s on a worker
  thread (UI thread only snapshots CLAP state + clones the COW project),
  atomic write, per-session `try_lock` files so two instances don't fight,
  newest *acquirable* snapshot chosen, orphan-lock sweep, old file removed
  only after the replacement snapshot exists (`project_files.rs:119-184,
  367-447,580-602`). Gaps are dialog/version issues (P3-04), not mechanics.
- **Settings cannot crash-loop the app:** missing/corrupt file → defaults
  (`app_settings.rs:76-84`); zoom/width/count/offset clamped on load
  (85-108); container default covers missing fields (repro via existing
  test `settings_round_trip_and_sanitize`, passes). See P2-04 for the loss side.
- **MIDI basics:** SMPTE rejected (`midi.rs:70-73`), garbage → typed
  `Err`, 480→960 PPQ rescale exact (test 362-406), tempo µs=0 guarded
  (93), tick accumulation saturates (87), basic export→import round-trip
  test passes (322-359), export writes atomically (`midi.rs:305-309`).
- **Audio decode basics:** garbage/empty/wrong-RIFF files → `Err` (repro05
  + symphonia probe at `audio_file.rs:82-96`); zero-channel packets skipped
  then `EmptyAudio` (144-148, 212-214); zero sample rate → error (209-211);
  non-finite samples → 0, clamped ±16 (226-232); per-clip 64M-frame cap
  checked *before* copying samples (151-155); missing-media failures are
  cached (no 60 fps re-probing), relinkable, and reported as
  `MissingMedia` (`audio_file.rs:268-281,331-367,505-516`); tests pass
  (14/14 in the audio_file/export filter run).
- **CLAP bundle trust boundary:** project-referenced bundles outside the
  configured CLAP search paths (or without a `.clap` extension) are refused
  before any `dlopen` (`clap_host.rs:738-751`); discovery scanning runs in
  a subprocess with a 15 s timeout and an mtime blacklist
  (`plugin_worker.rs:188-231`); built-in `ODP1` state loader caps count at
  1024, clamps values, skips unknown param ids (`framework.rs:386-410`).
  (In-process *restore* is P2-05.)
- **WAV export guards:** sample rate clamped 8k–192k, tail 0–10 s, empty
  range and >u32 RIFF size rejected, NaN→0 and ±1 clamp (float32 track
  renders preserve headroom), latency-change during render aborts
  (`export.rs:271-306,389-416,524-570`); PCM16/Float32 outputs verified by
  tests 948-1007. Clip-process and track-render outputs are staged via
  `reserve_render_path` TempPaths and only committed to the project after
  a successful write+decode (`clip_process.rs`, `track_render.rs:283-293`
  poll paths) — the non-atomic direct write is confined to take staging
  there, unlike recorded takes (P2-03).
- **`Shared<T>` serde transparency:** serializes exactly like the inner
  value, no format-visible wrapper (`shared.rs:80-90`, test 108-115).
- **Clipboard foreign text:** decode requires the exact header and a full
  parse, else `None` and the in-app copy is forgotten
  (`clipboard.rs:52-55,173-181`, test 405-415).

### Not checked

- **Parser fuzzing/robustness corpora:** no fuzz runs of symphonia or
  midly. Only handcrafted cases were executed (repro05): garbage/empty/
  truncated WAV, garbage/truncated/SMPTE/Format-2 SMF. Truncated or
  mid-stream-corrupt FLAC/MP3/OGG/Vorbis, multi-channel/spec-changing
  audio packets, and decompression-bomb behaviour past the 64M-frame
  pre-copy check (the decoder's own packet allocation happens *before*
  that check, `audio_file.rs:129-155`) were **not** run.
- **Huge-input behaviour:** no oversized project/MIDI/audio file was
  actually loaded (P1-05 is code-verified unboundedness + Likely impact,
  not a measured OOM). FIFO/device-file blocking is a **hypothetical
  repro** from POSIX semantics + unchecked `File::open`/`read_to_string`,
  not executed.
- **Settings corrupt-file end-to-end:** inferred from the `Option` chain in
  `load_from` (code-verified) and the passing sanitize test; a
  wrong-typed-field file was not fed to the real binary (the `AppSettings`
  type is private to the `daw-ui` binary crate).
- **GUI interactions:** recovery modal, missing-media dialog, save-guard
  bypass via keyboard/palette/window-close, and the P2-02
  paste→save chain were code-read, not driven. No listening checks.
- **Native CLAP crash on crafted `state_blob`:** not attempted (would need
  a hostile/buggy plugin binary); P2-05 trigger is Unknown.
- **Windows/macOS path semantics:** symlink/hardlink destination checks,
  `persist` over symlinks, `\private\tmp` style prefix mismatches, and the
  0600 staging mode were reasoned from the shared code + crate behaviour,
  executed only on Linux.
- **Feature-gated backends:** `asio`/`jack`/`pipewire`/`realtime*` were not
  compiled (`cargo test` used default features); they forward to cpal and
  do not touch persistence formats, but a feature-only compile break would
  be invisible here.
- **Installer scripts:** `install-free-clap-plugins.ps1` read-only review
  (no PowerShell on this host; token-forwarding behaviour marked Unknown).
  The two `build-overdaw-clap.*` scripts (15 lines each) were inventoried
  but not deep-read.
- **Full test suite / fmt / clippy:** not run. Results claimed above are
  limited to the three exact commands in the header.

### Compatibility & test recommendations

1. **Freeze the current shape as golden fixtures before changing anything.**
   Check in one `Project` JSON per historical shape (starting from the
   legacy 5A fixture at `model.rs:2928`) plus the current writer's output,
   and assert they all load (with the P1-02 repair report where expected).
   Add a field-deletion sweep: for every field in a current save, assert
   removal still loads with a sensible default — this single test would
   have caught every repro05 A/B/N/O/Q/R/S/T/U failure mode and prevents
   the next one.
2. **Introduce the version field now, while v0 is the only version.**
   `format_version` defaulting to 0 on read, written as 1; loader:
   `>1` → actionable error, unknown fields → counted in the repair report.
   This converts both horns of P1-01/P1-02 into explicit, testable behaviour.
3. **Make `sanitized()` return a report** and thread it through
   `Project::from_json` callers (open, recovery) into a status-bar warning.
   Add the repro05 K case (20 tracks → report says 4 dropped) as a test.
4. **Truncated-audio tests:** truncated WAV (50%/90%), truncated FLAC
   header/data, and a WAV whose header promises more frames than the file
   holds must produce `Err`/warning, never a silent short clip. Generate
   fixtures with hound in-test like `audio_file.rs:530-549` does today.
5. **MIDI loss accounting tests:** SMF fixtures containing CC, pitch-bend,
   programme change, time-signature 6/8, overlapping same-pitch notes, an
   unclosed final note, and a CC-only track; assert the import report
   counts and the status text. Decide and pin the Format-2 and
   denominator-quantization behaviours with tests either way.
6. **Size/count caps with tests:** oversized project file rejected before
   parse; 1M-note clip capped with a report entry; `AudioBufferCache`
   global byte budget eviction test; `state_blob` byte cap.
7. **Save-path hardening tests:** NaN/∞ injection round-trip (P2-02);
   take-write failure leaves no file and retains the take (P2-03);
   settings with one bad-typed field preserves the rest and quarantines
   the corrupt file (P2-04).
8. **Subprocess isolation parity:** extend the existing scan timeout
   pattern to a render heartbeat watchdog (P3), and evaluate moving audio
   decode behind the same worker pattern used for CLAP scanning
   (15 s-class timeout, `plugin_worker.rs:188-231`) to close P2-01/P2-05's
   hang/crash wedges.
9. **CI:** add the above fixtures to the default `cargo test --workspace`
   run (they are fast, pure `daw-core`/`daw-engine` tests — the pattern at
   `midi.rs:318-407` and `audio_file.rs:524-700` already fits); consider a
   `cargo-fuzz` target for `import_midi_bytes` + `decode_audio_bytes` +
   `Project::from_json` once the caps in (6) land, since those three are
   the untrusted-input boundaries this audit exercised.
10. **Manual verification still owed:** open a pre-master-reverb-era file
    and a current file in the built app and confirm the repair-report UI;
    import a pitch-bend/CC-heavy MIDI file from another DAW and confirm
    the loss warning; play a project with a truncated WAV and confirm the
    media error instead of a shortened clip. None of these were driven
    through the GUI in this audit (headless environment).

## Agent 06 — DSP correctness

- **Lens:** DSP correctness (checklist 6), overlap 1 (DSP on the realtime thread) only where numeric behaviour is at stake.
- **Scope:** `crates/daw-plugins/src/*` (chorus, compressor, delay, drums, dsp, framework, keys, reverb, lib), `daw-engine` `fx.rs`, `synth.rs`, `metronome.rs`, `graph.rs` mixing/pan/metering (+ `export.rs`, `clap_host.rs` output sanitising, `audio_file.rs`/`audio_input.rs`/`audio_edit.rs` where they feed DSP), param sanitising in `daw-core/src/model.rs`, meter ballistics in `daw-ui` (`mixer.rs`, `transport.rs`, `main.rs`).
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e Review fixes: contain status pill width, viewport-based dialog scroll heights`. `git status` at start and finish: clean except pre-existing untracked `.opencode/`, `DEEP_ANALYSIS-2026-12-08*.md` (ignored/trusted for nothing, per brief) and this `audit/2026-12-08/` directory. No source files modified.
- **Commands run:** none of `cargo test/clippy/fmt` (read-only audit; no test pass is claimed). Numeric claims below were recomputed with inline `python3` heredocs (scratch only, nothing written into the repo) mirroring the Rust formulas; the worked numbers are quoted in each finding.
- **References read:** `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`. Note: architecture-map's plugin list (Eq, Limiter, Sampler, `loudness.rs`) is **stale** — the factory in `crates/daw-plugins/src/lib.rs:90-97` builds exactly six plugins (Drums, FmKeys, Chorus, Compressor, Reverb, Delay), there is no limiter/EQ plugin and no LUFS code in the tree. The only output limiter is the graph master soft-clipper (`graph.rs:1555-1568`).

### Files read

The brief said 56 `.rs` files; `find crates -path '*/src/*' -name '*.rs' | wc -l` = **60** in this tree. All 60 were opened; `Cargo.toml` root + 5 crate manifests read in full.

- **Deep-read (full file):** `daw-plugins/{dsp,chorus,compressor,delay,reverb,lib,framework,drums,keys}.rs` (all 9), `daw-engine/{fx,synth,metronome,graph,audio_edit,audio_input,host}.rs`.
- **Deep-section read (DSP-relevant ranges + tests skimmed):** `daw-engine/{export,clap_host,audio_file,sequencer,tempo_clip,midi_in}.rs`, `daw-core/{model,command,shared,time,tempo,midi,history,intervals,file_io,lib}.rs`, `daw-ui/{mixer,transport,main,clip_process,track_render,recording}.rs`, `overdaw-clap/src/lib.rs`.
- **Skimmed (header + fn inventory + DSP-pattern grep over the whole file):** remaining `daw-ui` files (`app_settings,audio_settings,capture,clap_sync,clap_ui,clip_edit,clipboard,command_palette,engine_commands,keyboard_input,media,midi_input,piano_roll,plugin_worker,project_files,status_bar,tempo_lane,theme,timeline,track_inspector`) and any tail sections of the deep-section files not listed above. No DSP state lives in the skimmed UI files beyond what is cited (meters and fader taper were deep-read).

### Executive summary

DSP foundations are mostly sound: sample-rate-scaled coefficients verified at 8k–192k, param sanitising at every entry point, master/track metering is post-fader peak with sane ballistics, and engine `fx.rs` is notably more defensive (finite-sanitising, denormal flush, tanh-bounded feedback) than the CLAP kernels. The serious defects are (1) built-in CLAP kernels permanently poison their state on a single non-finite sample — fatal on the standalone `.clap` path, mitigated in-app only by the host's between-plugin sanitiser; and (2) clip/monitor resampling decimates without an anti-alias filter, folding hi-res content into band. Around those sit metering honesty gaps (clip latch vs soft-clip knee), click risks from unsmoothed parameters and un-declicked voice stealing in the plugin synths, and a phase-wrap bug in the engine synth at very low sample rates. No P0 (no crash/data-loss/RT-violation found in this lens).

### Per-plugin / per-effect table

Legend: SR = sample-rate handling; Clamp = param/value clamping; Smooth = per-sample parameter smoothing; NaN = non-finite input handling.

| Effect | SR handling | Clamping | Smoothing | NaN/huge handling |
|---|---|---|---|---|
| **Chorus** (`chorus.rs`) | Buffers sized `40ms·sr` next-pow2 (`:60`); delay in ms×sr (`:83-94`). Verified fit at 8k/22.05k/44.1k/48k/96k/192k: max delay 38ms always < buffer (42.7–64ms). | Params clamped by framework; delay reads `.max(1.0)` (`:95`) but **no upper clamp** and **buffer write unclamped** (`:97-98`). | Delay/depth 50ms, mix 20ms (`Smoothed`). Rate/spread/feedback **unsmoothed** (`:84-86`). | **None.** NaN written to delay lines recirculates forever (P1-1). |
| **Compressor** (`compressor.rs`) | Attack/release via `smoothing_coefficient(ms,sr)` (`:80-81`), SR-independent (verified: 90% time = 2.303·τ at all SRs). | Framework clamps thr/ratio/attack/release/knee/makeup/mix. `gain_reduction` guards `ratio.max(1)` (`:37`), knee branch only if `knee>0` (`:38`). | Makeup/mix 20ms. Threshold/ratio/knee **unsmoothed** but slewed by attack/release state (`:85-90`). | **None.** Inf input → `reduction=Inf` → permanent NaN (P1-1). No output clamp: makeup +24dB = ×15.85 (`:22,92`). |
| **Delay** (plugin, `delay.rs`) | Buffer `2.05s·sr` (`:59`); tone SVF recomputed at `sr` (`:86-87`). | Buffer write clamped ±4 (`:110-111`); delay clamped `1..len-2` (`:93-94`); feedback param ≤0.95. | Time 80ms, mix 20ms. Feedback/ping-pong/tone **unsmoothed** (`:89-90`, tone set on >1Hz change `:84`). | **Good:** dry sanitised to 0 if non-finite (`:106-107`), writes clamped. Loop gain ≤0.95 stable. |
| **Reverb** (plugin, `reverb.rs`) | Combs/allpasses scaled `len·sr/44100` (`:88`); verified 1116→1215@48k, →4859@192k, →202@8k, times preserved ±0.1%. Predelay `0.1s·sr` (`:113`). | Params framework-clamped; feedback `size·0.28+0.7` ≤0.98 (`:134`), damp ≤0.4 (`:135`). **No wet output clamp** (`:168-169`). | Mix/width 20ms. Size/damping/predelay **unsmoothed**; predelay index truncates to int (`:137`). | Dry sanitised (`:141-142`), comb store flushed <1e-20 (`:42`), allpass delayed flushed <1e-20 (`:60`). Huge-finite input can overflow combs to Inf permanently (P1-1). |
| **Drums** (`drums.rs`) | All decays/pitches via `sr`-scaled coefficients (`:159-221`); phases `fract()` at `freq/sr`. | Velocity clamped 0..1 (`:154`); level −24..+6dB, drive param 0..1 → drive 1..6. | **None.** Level/drive applied per-block from raw params (`:342-354`); tune/decay sampled at trigger only. | Instrument (input ignored). Velocity NaN unreachable via framework (`velocity()>0` guard, `framework.rs:538`). Output `tanh/sqrt(drive)·level`: at defaults ≤0.605, at level+6dB/drive0 up to ×1.596. |
| **FmKeys** (`keys.rs`) | `freq/sr` phases with `fract()` (`:219-222`); `midi_to_hz` f32. | Velocity clamped (`:150`); ratio rounded ≥1 (`:177`). | Bend 10ms, level 20ms. Brightness/ratio/ADSR/tine/detune/velocity **unsmoothed** (`:177-186`). | Output `tanh()` bounded to (−1,1) for finite sums. NaN velocity unreachable via framework (see Drums). Steal/retrigger clicks (P2-5). |
| **Track SVF filter** (`fx.rs:56-208`) | `set_sample_rate` rescales smooth coeff + invalidates coef cache (`:111-117`); cutoff clamped `20..0.45·sr` (`:144,154`). At 8k, 20kHz request → 3600Hz. | `FilterParams::sanitized` cutoff 20..20000, res 0..0.95 (`model.rs:129-145`); per-sample re-clamp (`fx.rs:154-155`). | Cutoff/res/wet 10ms tau per-sample (`:149-152`); coef cache tolerance 1e-6 rel. (inaudible). | **Best in tree:** dry sanitised (`:173-174`), `step_svf` flushes non-finite/<1e-18 state to 0 (`:205-207,552-558`) and zeroes non-finite output — recovers next sample. |
| **Master delay** (`fx.rs:212-361`) | Buffer `2.0s·sr` (`:230`); delay ms×sr (`:280,328-329`). | `MasterDelayParams::sanitized` time 10..1500ms, fb ≤0.9, mix ≤1 (`model.rs:216-239`); delay clamped to buffer (`:328-329`). | Time/fb/mix 15ms per-sample (`:308-310`). Bypass fade-thenclear (`:294-305`). | Dry sanitised (`:312-313`); writes `tanh()`-bounded (−1,1) (`:336-337`) → unconditionally stable. |
| **Master reverb** (`fx.rs:419-544`) | Same 44.1k scaling as plugin (`:433`); **no `set_sample_rate`** — engine recreated per stream rate (`host.rs:217`), so unreachable. | `MasterReverbParams::sanitized` all 0..1 (`model.rs:175-190`); feedback ≤0.98. | Mix smoothed 20ms (`:519`); size/damping unsmoothed (`:513-514`). | Dry sanitised (`:520-522`), wet sanitised at output (`:540-541`), comb/allpass flush 1e-20 (`:382,404`) — but internal combs can still be Inf-poisoned by huge-finite input and then stay silent until disable/immediate-clear (P1-1). |
| **Engine synth** (`synth.rs`) | `set_sample_rate` rescales `phase_inc` + coeffs (`:127-138`) — **never called** (grep: definition only); engine recreated per rate. ADSR steps divide by `sr` (`:417-419`). | `AdsrParams::sanitized` times ≥2/2/5ms, sustain 0..1 (`model.rs:68-87`); voice gain finite-clamped 0..1 (`synth.rs:163-168`). | Sustain 10ms per-sample (`:425`); attack/decay/release are linear rates (continuous env). Waveform/voice-gain **unsmoothed**. | Finite by construction (sanitised params, bounded osc × gain 0.25). Phase single-subtract wrap breaks at `inc>1` (P2-3). Voice steal has declick tail (`:244-249,497-502`) — the model other synths lack. |
| **Metronome** (`metronome.rs`) | `env_decay`/`phase_inc` from actual `sr` (`:61,228`); click max 0.2s. | Gain finite-clamped 0..1 (`:77-79`); beat_samples ≥1 (`:84`). | Gain unsmoothed, but click is sine-from-phase-0 (`sin0=0`, `:239`) so retrigger starts at 0. | Finite by construction. Truncation at 0.2s leaves env `exp(−0.2/0.028)=7.9e-4` (−62dB) — click inaudible. Added pre-master-gain/pre-softclip (`graph.rs:1069-1093`). |
| **Graph mixer/master** (`graph.rs`) | All smoothing coeffs from engine `sr`; automation chunk = 256 frames when lanes active (`:1020-1025`) = 5.33ms@48k, 32ms@8k, 1.33ms@192k. | Volume sanitize 0..1.5, pan −1..1 (`:1539-1553`); master vol finite-clamp 0..1.5 (`:1293-1296`); sends finite-clamp 0..1 (`:314-318`); clip gain 0..2 (`model.rs:339-343`). | Track/master gains 10ms tau per-sample slew (`:735-736,1080-1081`); pan rides the same slew; sends same. | Master `soft_clip` zeroes non-finite (`:1556-1558`). Track peaks post-fader (`:738-765`), master peak **pre**-softclip (`:1083-1090`) — see P2-2. No DC blocker anywhere; DC passes to softclip. |

Framework-level (all built-in CLAP kernels, `framework.rs`): every param entry point clamps — CLAP events `spec.clamp` (`:277`, non-finite→default `:94-100`), state load (`:400-402`), text parse (`:136`), presets (`lib.rs:60`). `Smoothed::next` (`dsp.rs:126-132`) recovers from one NaN target in one sample (`is_nan` branch snaps to next finite target) — correct, and the contrast case for the compressor finding. `process()` reloads params from shared atomics each block (`:436-438`), splits rendering at param-event times (`:471-489`), and mono-ports sum `0.5·(l+r)` (`:493`).

### Findings

#### P1-1 — One non-finite sample permanently poisons Chorus, Compressor (and, for huge-finite input, both Reverbs)

- **Where:** `crates/daw-plugins/src/chorus.rs:97-98,103-104`; `crates/daw-plugins/src/compressor.rs:83-95`; `crates/daw-plugins/src/reverb.rs:143-169`; `crates/daw-engine/src/fx.rs:522-541` (master reverb internal state).
- **Confidence:** Verified (code + IEEE-754 arithmetic simulated step-by-step). Reachability in-app is **mitigated** (see path); standalone `.clap` path is unmitigated.
- **Reachable path:** The built-ins ship two ways: in-process via `ClapPluginRack` (where `clap_host.rs:1555-1563` sanitises each plugin's output sample — non-finite→0 — before the next node, so a third-party plugin's NaN never reaches Chorus/Compressor in-app), and as the standalone `overdaw-clap` bundle (`crates/overdaw-clap/src/lib.rs:6`) in any other host, where chained plugins/hosts commonly do **not** sanitise between nodes. A single NaN/Inf sample from an upstream plugin (a divide-by-zero in someone else's EQ, an uninitialised buffer) is enough.
- **Impact (worked):**
  - *Chorus:* `buffer[write] = *l + wet*feedback` (`chorus.rs:97`). If `*l`=NaN once, that slot is NaN; `NaN*0=NaN`, so even feedback=0 rewrites NaN forever. The slot is read every `len` samples (2048@48k = every 42.7ms) and written back NaN — periodic NaN bursts for the life of the instance (until host `reset()`). Worse, output `*l*dry + wet_l*wet` (`:103`) is NaN even at Mix=0 because `NaN*sin(0)=NaN`. The chorus is permanently broken, silently, with no recovery short of bypass/reset.
  - *Compressor:* one Inf sample: `level=gain_to_db(Inf)=+Inf` (`compressor.rs:83`, `dsp.rs:12`); target GR = `slope*Inf = Inf`; `reduction += (Inf−reduction)*attack = Inf` (`:90`). Next finite sample: `reduction += (finite−Inf)*coeff = −Inf`; `Inf + (−Inf) = NaN`. From then on `reduction` is NaN forever (no `is_nan` recovery branch, unlike `Smoothed`), `gain=db_to_gain(makeup−NaN)=NaN`, output NaN on every sample until reset. With Mix=100% the Inf sample itself already outputs `Inf*0=NaN` (`wet=1−mix+mix*gain`, `:93`). Simulated verbatim: `red: 0 → Inf → NaN → NaN …`.
  - *Reverbs (huge-finite variant):* the host sanitiser passes **finite** samples of any magnitude. Dry of ±1.7e38 (two channels summed `*0.015` in `reverb.rs:143`/`fx.rs:522`) overflows the predelay/comb input to Inf; comb buffers then hold Inf (`buf = input + store*fb`, Inf+Inf=Inf each trip) permanently. Plugin reverb outputs Inf forever (`:168-169`, unclamped); master reverb in `fx.rs` at least sanitises wet at the output (`:540-541`) so it degrades to *silently dead reverb* (dry passes) until toggled off (clear path `:504-510`) — still a stuck state with no user-visible cue.
- **Fix direction:** Sanitize once, centrally, in `BuiltinProcessor::process` (`framework.rs:441-467`) for effects: replace non-finite input samples with 0 before the kernel sees them (instruments already get silence). Independently, add the recovery guard the codebase already invented: in Compressor, `if !self.reduction.is_finite() { self.reduction = 0.0 }` before the update (mirroring `Smoothed::next`, `dsp.rs:127-129`); clamp Chorus buffer writes to finite (`is_finite`→0, or clamp ±4 as Delay already does, `delay.rs:110`). Proof: kernel-level tests feeding `[0.9, NaN, Inf, 1e38, 0.9…]` and asserting (a) output finite for all subsequent samples, (b) output returns to the no-NaN reference within N samples, (c) compressor `reduction_db()` finite after Inf. These tests fail on current code by construction above.

#### P1-2 — Clip and monitor resampling decimates without anti-alias filtering (hi-res sources fold into band)

- **Where:** `crates/daw-engine/src/graph.rs:1624-1657` (`render_track_audio_clips` + `hermite_at`, `:1725-1738`); `crates/daw-engine/src/audio_input.rs:283-327` (`MonitorFeed::add_into`, linear-interp).
- **Confidence:** Verified math; audible impact **Likely** (needs the listen test below — depends on how much >Nyquist content the source actually has).
- **Reachable path:** Any audio clip whose file sample rate exceeds the engine rate — e.g. a 96kHz or 192kHz WAV/FLAC played on a 48kHz device (the normal case; `host.rs:217` builds the engine at the device rate, clips keep their file rate in `DecodedAudio`, `audio_file.rs:217-222`). Same for monitoring a 96kHz input device into a 48kHz output.
- **Impact (worked):** The playback position advances by `ratio = buf_sr/eng_sr` per output sample (`graph.rs:1625,1647`). For integer ratios (96k→48k, 192k→48k) `frac==0` every sample, and `hermite_at` returns `y1` verbatim (`graph.rs:1728-1730`) — i.e. **plain decimation, zero filtering**. A 30kHz component in a 96k file (below the source Nyquist of 48k, above the engine Nyquist of 24k) folds to 48−30=18kHz at essentially full level; at 192k→48k a 40kHz component folds to 8kHz. Catmull-Rom interpolation is an *interpolator*; it has no decimation stopband. Existing tests only cover upsampling (44.1k→48k, `graph.rs:2771-2921`). `MonitorFeed` repeats the mistake with linear interpolation (step=2.0@96k→48k alternates phase 0,1,0… → decimation, `audio_input.rs:311-325`).
- **Fix direction:** When `ratio>1`, low-pass before decimation (windowed-sinc/polyphase in the schedule-preparation path is cleanest, since `PreparedAudioClips` already restructures clips offline; a one-pole/two-pole prefilter in `render_track_audio_clips` is the litter-patch). Proof: golden test — 96kHz file containing a 30kHz sine at −6dBFS played at 48k engine; measure 18kHz alias with a Goertzel/FFT assertion: currently ≈−6dB (fails), after fix <−60dB. Listen check: bright hi-res cymbal recording at 48k vs 96k device rate.

#### P2-1 — Delay ping-pong is asymmetric: right buffer never receives the left dry signal at write time

- **Where:** `crates/daw-plugins/src/delay.rs:108-109`.
- **Confidence:** Verified (algebra); audible impact Likely.
- **Reachable path:** Delay plugin with Ping-pong > 0 (default 0.5) on any track; `fully_wet_state` returns use it at Mix=100%.
- **Impact (worked):** `input_l = dry_l*(1−0.5c) + dry_r*0.5c` but `input_r = dry_r*(1−0.5c)` — the `dry_l*c*0.5` cross term is missing on the right. At the default c=0.5: left buffer gets `0.75L+0.25R`, right buffer gets `0.75R+0L`. A left-only source reaches the right buffer only after one feedback trip attenuated by feedback (default ×0.35, plus the tone low-pass), while a right-only source enters the left buffer immediately at ×0.25. Left-originating and right-originating ping-pong repeats therefore have different first-bounce level/image — the stereo picture depends on which side the note came from. At c=1.0: `input_l=0.5L+0.5R`, `input_r=0.5R`.
- **Fix direction:** `input_r = dry_r*(1.0−cross*0.5) + dry_l*cross*0.5` (mirror of line 108, matching the already-symmetric feedback crossfeed at `:98-105`). Proof: impulse test L-only vs R-only at cross=1, fb=0 — first echo levels in the opposite channel must match after the fix (currently differ by the feedback trip).

#### P2-2 — Metering/clip indication disagrees with the soft-clipper it monitors

- **Where:** `crates/daw-engine/src/graph.rs:1083-1093` (master peak taken pre-soft-clip), `:1555-1568` (`soft_clip`); `crates/daw-ui/src/main.rs:1258-1261` (latch at ≥1.0); `crates/daw-ui/src/mixer.rs:13,75` (latch at ≥0.999) and `:1550-1561` (display clamped to 0dBFS top); `crates/daw-engine/src/export.rs:544-554` (export peak taken post-soft-clip/post-clamp).
- **Confidence:** Verified (computed table below).
- **Reachable path:** Any hot master bus in live playback, and any PCM16 project export (`preserve_headroom=false`, `export.rs:213`).
- **Impact (worked):** `soft_clip` starts compressing at 0.85 = **−1.41dBFS** and reaches 0.9642 (−0.32dB) at input 1.0, 0.99995 at input 1.5. But the clip latch fires only at ≥0.999–1.0 **pre-clip**, and `paint_zoned_level` clamps the display at the 0dB top (`mixer.rs:1561`). So: input 0.90 (−0.92dB) is already being gain-reduced −0.017dB with no indication; input 0.99 (−0.09dB) is reduced −0.27dB, no latch; input 1.5 (+3.52dB) latches, but the meter bar looks identical to exactly 0dB. The user cannot tell *how much* over they are, and mild soft-clipping is silent on every indicator. In export the asymmetry flips: `peak_amplitude` is measured **after** soft-clip+clamp (`export.rs:545-554`), so a +10dB-hot render reports `peak_amplitude ≤ 1.0` — indistinguishable from a clean one (track Float32 renders are honest, `preserve_headroom` path `:546-547`).
- **Fix direction:** Publish pre-clip peak as its own telemetry (engine already computes it — it is what the latch uses), extend the meter scale top to +3dB or annotate the latch with the pre-clip dB value, and report export `peak_amplitude` pre-clamp (with the clamped peak kept for the file). Proof: unit test `soft_clip` table above + a telemetry test asserting master peak 1.5 with output sample 0.99995.

#### P2-3 — Engine synth phase wrap assumes `phase_inc < 1`; sawtooth amplitude grows without bound at low sample rates

- **Where:** `crates/daw-engine/src/synth.rs:490-494`; `poly_blep` `:73-86`.
- **Confidence:** Verified (arithmetic). Reachability: Likely-rare (needs engine sr ≲14k).
- **Reachable path:** Engine built at 8000Hz — allowed by the export clamp (`export.rs:271`: `clamp(8_000, 192_000)`; export tests themselves run at 8k) — with notes ≥120. At 8kHz, note 127 (12544Hz) gives `inc=1.568`; note 120 gives 1.047. Live devices could in principle default to 8kHz (telephony profiles) via `host.rs:184-214`. `set_sample_rate` (`synth.rs:127`) that would rescale is never called anywhere (grep: definition only) — rate changes rely on engine recreation, which is fine, but nothing guards `inc≥1`.
- **Impact (worked):** `phase += inc; if phase≥1 { phase−=1 }` (`:490-493`) subtracts only once. At inc=1.568 the phase **grows** by 0.568/sample: after 10s at 8kHz, phase≈45,440 and saw output `2·phase−1` ≈ 90,880×env×gain (`:477`) — a screeching, soft-clip-slammed artifact; `poly_blep` also returns 0 for `t>1` so the anti-aliasing correction vanishes. Sine/sine-oscillator voices merely alias (phase still wraps in `sin(phase·TAU)` f64 argument reduction). Export at 8k with top-octave saw notes would bake this in (Float32 track renders have soft-clip disabled, `export.rs:319-321`).
- **Fix direction:** `voice.phase = voice.phase.fract()` (f64) or a `while` loop, and clamp/skip `poly_blep` for `dt≥0.5`. Proof: unit test at sr=8000, note 127, saw: assert output bounded by env·vel·gain over 1s (currently ~1e5).

#### P2-4 — Unsmoothed parameters click/zipper: Keys Brightness, Chorus Spread, Drums Level/Drive, synth waveform switch

- **Where:** `keys.rs:213-216` (brightness), `chorus.rs:85,94` (spread), `drums.rs:342-354` (drive/level), `synth.rs:141-143,474-489` (waveform), engine voice gain `synth.rs:163-169`; automation delivered in 256-frame chunks (`graph.rs:1020-1025`).
- **Confidence:** Verified code paths (no smoother on these params); audibility Likely — needs the listen checks below.
- **Reachable path:** Automating (or hand-dragging) these params during playback. Graph automation re-targets every 256 frames (5.33ms@48k); built-in plugins receive the step at a sample-accurate split (`framework.rs:471-489`) but then apply it instantly.
- **Impact (worked):**
  - *FmKeys Brightness* 0→1 in one step (vel=1, tine=1): modulation index jumps 0→6.0 rad (`keys.rs:213-216`); carrier sample jumps up to `|sin(a+6)−sin(a)|≈1.9 × env × level(0.189 @ −4dB default) ≈ 0.36` — a full-scale-class click per voice, repeated every 5ms while a steep automation lane moves (classic zipper).
  - *Chorus Width/Spread* 0→1: right LFO offset jumps π; right delay jumps by up to `2·depth` = 16ms = **768 samples** @48k (`chorus.rs:90-94`) — the wet read position teleports, clicking at full wet amplitude (Mix=1 on returns worst case).
  - *Drums Level/Drive:* applied raw per block (`drums.rs:342-354`); an automation step of Δlevel multiplies the whole mix instantly (e.g. +6dB step = ×2 sample jump mid-waveform).
  - *Engine synth waveform:* switching saw↔sine at phase 0.25 jumps oscillator value −0.5→+1.0, i.e. up to `1.5·env·vel·0.25 ≈ 0.375` per voice (`synth.rs:477,141-143`); voice-gain changes are likewise unsmoothed (contrast: sustain *is* smoothed, `:425`).
  - By contrast the correctly-handled set: graph fader/pan/master (10ms slew), compressor threshold-family (slewed by ballistics), chorus delay/depth/mix, delay time/mix, reverb mix/width, track SVF cutoff/res/wet, master delay all params, master reverb mix, Keys bend/level. The pattern to copy already exists in-tree (`dsp.rs:118-132` `Smoothed`).
- **Fix direction:** Route the listed params through `Smoothed` (5–20ms) in each kernel; for synth waveform, crossfade or only switch at env≈0 (voice idle/retrigger). Proof: render a held note while stepping the param at t=0.5s; assert max |sample-to-sample delta| below a threshold (e.g. <0.05) — currently ~0.36 for Keys brightness. Listen: sweep Chorus Width and Keys Brightness automation on a sustained chord.

#### P2-5 — Plugin synth voice stealing/retriggering is not de-clicked (engine synth is)

- **Where:** `keys.rs:84-110,141-159` (steal: fresh `Voice{env:0, phases reset}`); `drums.rs:152-153,223-224` (retrigger: whole `Voice::idle` replacement). Contrast `synth.rs:244-249,261-266,497-502` (declick tail) and `keys.rs:152-157` (same-key retrigger *does* keep env/phase).
- **Confidence:** Verified paths; audibility Likely (needs listen).
- **Reachable path:** FmKeys: 9th simultaneous note (8 voices, `keys.rs:34`) steals the oldest held voice — its contribution vanishes instantly (`env` reset to 0, phases reset) while its last sample could be near peak. Drums: retriggering the same piece (every repeated kick/hat) replaces the voice state instantly.
- **Impact (worked):** Keys steal jump = stolen voice's current sample, up to ~env(sustain 0.3 default)·vel·level·tanh-slope ≈ 0.3·0.189·(≤1) ≈ 0.05–0.1 per steal, plus loss of the note. Drums kick at 16ths/120BPM (125ms): previous kick amp = `exp(−6.908·0.125/0.45)=0.147`; sine phase resets to 0 → output jump up to ~0.15·level, partially masked by the click transient but present on every repeat; snare/hat filter states reset similarly (`drums.rs:172,203-204`). The engine synth solves exactly this with `declick_level` decaying at 3ms tau (`synth.rs:96,117,499-502`) — Keys/Drums lack it. Existing tests assert only bounds/decay (`lib.rs:258-278,210-238`), never discontinuity.
- **Fix direction:** Give FmKeys a declick tail like `synth.rs` (stash stolen voice's last sample, decay 3ms into the mix), and Drums retrigger a short (2–5ms) amplitude ramp or keep rendering the old voice into a decay tail. Proof: max-delta discontinuity assertion across a steal/retrigger (the engine test at `synth.rs:623-645` is the template: jump <0.25 — tighten it).

#### P3-1 — FmKeys Detune is applied at half its labelled cents

- **Where:** `crates/daw-plugins/src/keys.rs:185` (`2^(detune/2400)`), param spec `:30` (0..25 "Cents", default 5).
- **Confidence:** Verified math; intent Unknown.
- **Impact (worked):** One semitone = 100 cents = ratio `2^(c/1200)`. Dividing by 2400 halves it: setting 25ct (“Detune 25.0 ct” in the UI format, `framework.rs:113`) produces ±12.5ct per side (L up, R down, `:221-222`), total spread 25ct; default 5 → ±2.5ct. If the intent was ±25ct per side, the divisor should be 1200 and the current sound is subtly narrower than labelled. If 25ct *total* spread was intended, the label/default are the bug. Either way label and math disagree by 2×.
- **Fix direction:** Decide intent; change divisor to 1200 (per-side) or relabel unit. Proof: measure L/R oscillator frequencies for Detune=25 (cents deviation ±25.0 vs ±12.5).

#### P3-2 — No flush-to-zero anywhere; Chorus/Delay tails run denormal arithmetic for seconds-to-minutes (CPU only)

- **Where:** grep over `crates/`: no MXCSR/FTZ/DAZ code exists. `dsp.rs:91-102` (plugin SVF, f32, no flush), `chorus.rs:97-98`, `delay.rs:98-111`.
- **Confidence:** Verified absence; CPU impact Unknown (no device measurement — see listen/test list).
- **Impact (worked):** Audible tails end long before denormals begin, so this is CPU, not sound. Chorus at fb=0.7: buffer values cross f32 subnormal range (1e-38) after ~245 trips × ~15ms ≈ 3.7s (audible part ends at −90dB after ~0.44s); fb=0.35: ~1.3s. Delay plugin at fb=0.95, 375ms: ~1700 trips ≈ 10min of denormal reads/writes + denormal SVF integrator states in the tone filter (500Hz tone: ic decays from 1e-4 to 1e-38 in ~25ms, but the *delay line* keeps feeding denormals). Per-sample cost is a handful of flops ×2 channels — on contemporary x86 with fast denormal handling this is ≪0.1% CPU; on targets without it, it can be 10–50× per-op. The reverbs already do this right (flush at 1e-20, `reverb.rs:42,60`, `fx.rs:382,404` — entries are zeroed within one extra trip), and the fx SVF flushes f64 state <1e-18 (`fx.rs:552-558`).
- **Fix direction:** Flush Chorus buffer writes and plugin-SVF state at <1e-20 (same threshold as the reverbs) or enable FTZ/DAZ around the audio callback. Proof: tail-CPU microbenchmark is device work; a unit test can assert buffer contents become exact 0.0 within N samples of silence.

#### P3-3 — Mono-device downmix loses 3dB at centre pan

- **Where:** `crates/daw-engine/src/graph.rs:1095-1096` (`0.5*(l+r)`); same law in `framework.rs:490-494` for mono CLAP ports.
- **Confidence:** Verified math; intent Unknown.
- **Impact (worked):** Equal-power pan (`graph.rs:168-179`) puts a centre mono source at 0.707/0.707. Mono downmix `0.5*(l+r)` returns 0.707× — a **−3.01dB** loss vs either stereo channel, and −6dB at hard pan (0.5×1.0). Users monitoring on a mono device (or a single-channel export path, though export is always stereo) hear the mix 3dB quieter than the stereo meters suggest. (Dual-mono content is the norm here: engine synth adds the same `mix` to L and R, `synth.rs:511-512`.)
- **Fix direction:** Use `0.5*(l+r)` only if −3dB is the intended mono-compatibility law; otherwise document or sum with 0.707 compensation and accept +3dB on correlated content. Proof: centre-panned sine → mono output amplitude assertion (currently 0.707).

#### P3-4 — Chorus LFO phase is f32; worst-case rate error ~1–3% at the slowest rate

- **Where:** `crates/daw-plugins/src/chorus.rs:92` (`lfo=(lfo+rate).fract()`, f32).
- **Confidence:** Verified bound; audibility almost certainly nil (listed for completeness).
- **Impact (worked):** At Rate=0.05Hz/48kHz the increment is 1.04e-6 cycles; f32 ulp near phase 1.0 is 5.96e-8, so each addition rounds by up to ~0.5ulp (2.9e-8) — up to ~2.8% rate error while phase sits in the top binade, ~1–2% averaged over a cycle (period 20s → ~20.3s). Phase itself stays bounded in [0,1) forever (no unbounded accumulation — the fract wrap is the saving grace, as in Drums/Keys/Metronome oscillators; engine synth uses f64, `synth.rs:36`). No fix needed unless tempo-synced chorus is ever added, at which point f32 phase vs sample-count drift would matter.
- **Fix direction:** None required now; if LFO sync is added, accumulate in f64 or integer samples.

#### P3-5 — Inconsistent mix laws across the three wet/dry effects (level steps when swapping effects)

- **Where:** Chorus equal-power `chorus.rs:101-104`; plugin Delay linear `delay.rs:114-115`; plugin Reverb additive-scaled `reverb.rs:168-169` (dry always ×(1−mix), wet ×3·mix); master delay `fx.rs:345-346` (dry ×(1−mix/2)); master reverb `fx.rs:540-541` (dry ×1 always).
- **Confidence:** Verified algebra.
- **Impact (worked):** At Mix=0.5 with uncorrelated dry/wet of equal power: Chorus preserves power (0.707²+0.707²=1); plugin Delay dips to 0.5× power (−3dB) from linear crossfade; master delay gives 0.75²+0.5²=0.81 (−0.9dB); plugin/master reverb keeps dry at 0.5 (plugin) or 1.0 (master) while wet is ×3·mix — by design for Freeverb's 0.015 input gain, but “50% mix” means four different loudness relationships depending on which reverb/delay is on the track. Not a correctness bug per se; a consistency/UX trap when comparing or swapping effects, and the plugin Delay dip will read as a loudness drop while sweeping its Mix knob.
- **Fix direction:** Document the law per effect in code/UI, or standardise plugin Delay on the Chorus/master-delay compromise. Proof: RMS measurement at Mix∈{0,0.5,1} for a noise input per effect (golden test).

### Checked OK (evidence)

- **Sample-rate independence of coefficients:** `smoothing_coefficient` / `decay_coefficient` (`dsp.rs:22-30`) verified numerically: 90% settling = 2.303·τ and −60dB decay = τ exactly at 8k/22.05k/44.1k/48k/96k/192k (matches the in-tree test `dsp.rs:158-163`, though that test only runs at sr=1000). SVF `tan()` arguments bounded by the 0.49·sr / 0.45·sr cutoff clamps (g≤31.8 / 6.31, finite) at every rate. Reverb comb/allpass scaling preserves times to ±0.1% across 8k–192k. Chorus buffer fit verified at six rates (table in P1-2 analysis; 38ms max delay < 42.7ms minimum buffer). No hardcoded 44.1/48k coefficient sneaks in: the only constants are the Freeverb *tunings* at 44.1k, correctly rescaled (`reverb.rs:88`, `fx.rs:433`).
- **Compressor static curve** (`compressor.rs:35-45`): continuous and C¹ at both knee edges (verified: at over=+knee/2 both branches give `slope·knee/2`; derivative matches). Worked points (thr−18, ratio4, knee6): −21dB→0dB GR, −18→0.56dB, −15→2.25dB, −6→9.0dB, 0→13.5dB — matches the in-tree test (`:105-111`). Ballistics are a one-pole on GR in the dB domain with attack/release selection by target direction (`:85-90`): attack 10ms → 63% in 10ms, 90% in 23ms; a 0→0.9 step overshoots to 0.897 on sample 1, 0.782@1ms, 0.354@10ms, 0.206 steady — normal feed-forward behaviour without lookahead, not a defect. `gain_to_db(0)` floors at −180dB via `.max(1e-9)` (`dsp.rs:12`) — no `log(0)`.
- **Feedback stability:** Chorus loop gain ≤0.7·(interp weights sum to 1) <1 (`chorus.rs:95-98`); plugin Delay row-sums ≤0.95 with ±4 clamp (`delay.rs:98-111`); master delay `tanh` writes bounded (−1,1) with fb≤0.9 (`fx.rs:336-337`, `model.rs:223`); both reverbs feedback ≤0.98 with damping one-pole in the loop (`reverb.rs:134-135`) — long but bounded tails (RT60≈8.7s worst-case size=1/damp=0 by the fb-only bound, less with damping). No path to self-oscillation at clamped params.
- **Param clamping/sanitising at every entry:** model `sanitized()` for ADSR/filter/master-FX (`model.rs:65-239`), project load (`model.rs:970-1206`), clip gain/offset (`:339-368`), automation lanes retain-finite+clamp (`:721-726`), framework `ParamSpec::clamp` non-finite→default (`framework.rs:94-100`) applied on CLAP events, state load, presets, and text parse. Graph `sanitize_volume/pan` (`graph.rs:1539-1553`), master volume finite-clamp (`:1293-1296`), send levels (`:314-318`). Audio decode clamps to ±16 and zeroes non-finite (`audio_file.rs:226-232`); live input sanitises/clamps ±1 (`audio_input.rs:188-195`); offline edit sanitises + range-checks pitch factor (`audio_edit.rs:77-82,198-202,245-250`).
- **Division/log/sqrt audit (all plugin `process()`):** no reachable div-by-zero (float division by sr=0 yields Inf/NaN, not panic, and engine/host SRs are ≥1 by construction `synth.rs:108`, `fx.rs:77`, `metronome.rs:52`); `log10` only via the floored `gain_to_db` or meter code with `amp>1e-5` guards (`mixer.rs:1316,1556`); `sqrt` only on `drive≥1` (`drums.rs:353`, framework-clamped) — negative only if a direct-API caller passes Drive<−0.2, unreachable via CLAP. One latent panic: plugin `Svf::set` (`dsp.rs:82`) calls `cutoff.clamp(10.0, sr*0.49)` which **panics if sr<20.4** (min>max). Unreachable with any real device/export rate (min 8k), and the fx twin uses `.max(20.0)` (`fx.rs:144`) — noted, not filed.
- **Integer overflow:** none reachable. Drums `elapsed.saturating_add` (`drums.rs:299`), synth `trigger_counter.saturating_add` (`synth.rs:200`), graph `sample_position.saturating_add` (`graph.rs:1106`), metronome u64 counters. Chorus/Delay `as usize` casts saturate in Rust semantics (negative float→0) and indices are `% len`-ed (`chorus.rs:44-45`, `delay.rs:43-44`) — wrong-sample reads at worst with out-of-spec direct-API params, never OOB (params are framework-clamped in-host; max chorus delay 38ms < buffer, verified above).
- **Phase accumulation:** every f32 oscillator wraps to [0,1) per sample (Chorus `:92`, Drums `:231` etc., Keys `:220-222`, Metronome `:240-243` with per-beat reset), so `sin(phase·TAU)` arguments stay ≤ ~12rad forever — no precision loss over hours beyond P3-4's rate quantization. Engine synth f64 phase: worst-case drift ~5e-7 cycles/day at 440Hz. FM `phase_mod` at ratio 8/note127 = 2.09 cycles/sample @48k wraps correctly via `fract()` (aliasing is inherent FM, not a wrap bug).
- **Metering topology:** track peaks are **post-fader/post-pan** (taken after `current_gain` application, `graph.rs:734-765`, matching `command.rs:415` docs) and sends are post-fader (`:744-751`, test `graph.rs:2437-2476`); telemetry `atomic_max_f32` rejects non-finite (`command.rs:684-692`). UI ballistics: peak decay τ=120ms (−72dB/s linear-domain fall; 1.0→−20dB in 276ms, →−60dB in 0.83s), hold 1.2s then τ=0.45s decay (`mixer.rs:41-58`); transport decay τ=120ms (`main.rs:1258-1260`). Peak-only (no RMS/LUFS exists in-tree) — appropriate for clipping detection, blind to loudness (noted, not filed). Frozen tracks ignoring fader/pan (`graph.rs:165-167`) is **intentional**: the mixer disables those controls for frozen tracks (`mixer.rs:424,549-550`) because bounce bakes them in.
- **Headroom by design:** fader taper unity at ~77% travel, max +3.5dB (`mixer.rs:1369-1379`, engine clamp 1.5× `:1541`); engine synth worst-case (16 saw voices ×0.25 ×track1.5×0.707×master1.5 ≈ 6.4×) is caught only by the master soft-clipper — there is intentionally no per-track limiter in the graph (and none exists as a plugin, contra architecture-map). Resonant track-filter peaks (res 0.95 → Q≈9.5, ≈+19dB at fc) likewise rely on the master soft-clip. Acceptable architecture; flagged only via P2-2's indication gap.
- **Export path:** PCM16 quantisation clamps before `as i16` (`export.rs:549,557`) — no wrap; Float32 track renders honestly preserve >1.0 (`:546-547`); tail handling and latency-change rejection (`:391-416`) interact correctly with the disabled soft-clip flag (`:319-321`).

### Needs a listen / device test (Unknown)

1. **Hi-res aliasing audibility (P1-2):** play a 96kHz bright recording (cymbals/strings) on a 48kHz device; A/B against rendering at 96kHz then externally downsampling. Confirms whether the fold-down is audible on real material.
2. **Ping-pong asymmetry (P2-1):** Delay Mix=100%, Ping-pong=100%, Feedback=0; hard-left vs hard-right impulses — first opposite-side echo should be equal; currently the left-origin one is one feedback trip quieter.
3. **Automation clicks (P2-4):** sustained FM-keys chord with a steep Brightness lane; chorus on a return with Width swept 0→100%; drum Level automated +6dB during a fill. Listen for zipper/clicks at 5.3ms steps.
4. **Steal/retrigger clicks (P2-5):** 9-note FM chord (9th note steals); 16th-note kicks at 120BPM. Listen for clicks at steal/retrigger moments.
5. **Soft-clip audibility below the latch (P2-2):** master peaks held at −0.5dBFS: meter shows near-full, no clip light, yet soft-clip is reducing peaks −0.12dB with new harmonics. Confirm audibility on program material.
6. **Denormal CPU cost (P3-2):** silent delay tail (fb=0.95, time=1500ms) after 60s on the slowest target machine (Windows laptop); watch DSP load meter (`graph.rs:1111-1114` telemetry) vs a flushed build.
7. **Detune intent (P3-1):** ears can't resolve ±12.5 vs ±25 cents reliably — resolve from design intent/spec, not listening.

### Not checked

- Third-party CLAP plugins' internal DSP (only the host's sanitising/bypass/latency handling around them, `clap_host.rs:1451-1575,1664-1667`).
- `audio-stretch` (Signalsmith) and `symphonia` internals — only OverDAW's guard rails around them (`audio_edit.rs:77-82,141-171`, `audio_file.rs:99-232`).
- Actual CPU cost of any kernel (no device/benchmark run in this read-only audit), and behaviour at live device rates >192kHz (cpal-dependent, untestable here).
- Whether `set_sample_rate` dead code (`synth.rs:127`, `sequencer.rs:109`, `fx.rs:111` — definitions with zero callers, confirmed by grep) matters if a future device-switch-without-recreate path appears.
- macOS/Windows-specific paths and feature-gated backends (`asio/jack/pipewire/realtime`) beyond reading the dispatch (`host.rs:187-246`).

### Tests to add (golden-output / property tests)

1. **Non-finite poison regression (P1-1):** for Chorus/Compressor/Reverb kernels, feed `[0.9×100, NaN, Inf, 1e38, 0.9×48000]`; assert all outputs finite and the final 1000 samples match a no-NaN reference render exactly. Fails today at the first NaN/Inf sample.
2. **Downsampling alias golden test (P1-2):** 96kHz buffer with 30kHz sine @−6dBFS rendered through `render_track_audio_clips` at 48k engine; Goertzel at 18kHz must be <−60dBFS. Repeat 192k→48k (40kHz→8kHz) and MonitorFeed 96k→48k.
3. **Ping-pong symmetry (P2-1):** Delay cross=1/fb=0/boosted mix; L-impulse vs R-impulse first-echo levels equal within 0.1dB.
4. **Soft-clip/meter telemetry table (P2-2):** assert `soft_clip` values from the worked table (0.85→0.85, 1.0→0.96424, 1.5→0.99995) and that published master peak for input 1.5 is 1.5 while output is 0.99995 — pinning the intended meter semantics once decided.
5. **Low-SR synth bound (P2-3):** sr=8000, note 127, saw, 1s render: max |sample| ≤ env·vel·gain.
6. **Param-step discontinuity property (P2-4/P2-5):** held-note renders with a mid-render step of Keys Brightness / Chorus Spread / Drums Level / synth waveform; assert max sample-delta < threshold (mirror `synth.rs:640-644`'s steal test). Also 9-note Keys steal and repeated-kick retrigger discontinuity bounds.
7. **SR-invariance golden renders:** impulse tails for Delay/Reverb/Chorus at 44.1k vs 96k rendered and time-aligned — assert tail energy envelopes match within tolerance (catches any future hardcoded-rate coefficient). The existing tests are all at 48k (`lib.rs:157`) except fx at 48k/8k smoke tests.
8. **Detune measurement (P3-1):** Detune=25 → measured per-side deviation in cents (assert the *intended* value once decided).
9. **Mix-law RMS table (P3-5):** noise input, Mix∈{0,0.5,1}, RMS per effect — pin current laws in a test so a future standardisation is a deliberate change.
10. **Denormal tail exactness (P3-2):** after 1s of silence post-impulse, Chorus/Delay buffer contents (via a test-only accessor or output) must be exact 0.0 — currently true only for the reverbs.

## Agent 07 — UI focus, shortcuts, DPI

- **Scope:** `crates/daw-ui/*` deep-read; egui focus ownership (Space/arrows/Escape/Delete under text field / piano roll / timeline / mixer / modal / plug-in editor / command palette), shortcut conflicts & duplication, Escape priority, DPI/small-window layout (re-verifying commits `9dbdb8e`, `92727ab`, `1cec442`), drag edge cases, per-frame polling, keyboard-only paths. Non-UI crates skimmed for UI-adjacent contracts (telemetry, commands, settings).
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog scroll heights". `git status` at start: clean except untracked `.opencode/` and root `DEEP_ANALYSIS-2026-12-08*.md` (pre-existing, not trusted/overwritten). No source files modified by this audit.
- **Commands run:** `cargo test -p daw-ui` (via `~/.cargo/bin/cargo`) — **67 passed, 0 failed**. `git show 9dbdb8e` inspected. Eg​ui 0.38 semantics verified in the vendored registry source (`input_state/mod.rs`, `memory/mod.rs`, `context.rs`, `containers/modal.rs`). One headless replica experiment (slider focus/arrow behaviour, §F3) run in `/tmp`, deleted afterwards; not a repo test. No GUI was launched — anything needing eyes/DPI/a display is marked **Unknown** with the exact manual test.
- **Files read:** 60 `.rs` files exist under `crates/*/src` (prompt said 56; `find` says 60). **Deep-read (26, all `daw-ui`):** `main.rs` (3024), `timeline.rs` (5650), `piano_roll.rs` (3441), `theme.rs` (2835), `mixer.rs`, `transport.rs`, `project_files.rs`, `recording.rs`, `clap_ui.rs`, `track_inspector.rs`, `keyboard_input.rs`, `clipboard.rs`, `clip_edit.rs`, `clip_process.rs`, `command_palette.rs`, `tempo_lane.rs`, `status_bar.rs`, `audio_settings.rs`, `app_settings.rs`, `capture.rs`, `clap_sync.rs`, `engine_commands.rs`, `media.rs`, `midi_input.rs`, `plugin_worker.rs`, `track_render.rs`. **Skimmed (34):** all of `daw-core` (10), `daw-engine` (14), `daw-plugins` (9), `overdaw-clap` (1) — module docs + public API + targeted greps for UI contracts (full reads of the small ones: both `lib.rs` files, `file_io.rs`, `intervals.rs`, `shared.rs`, `overdaw-clap/lib.rs`). **Skim ≠ deep** for `model.rs`/`graph.rs`/`clap_host.rs` interiors; flagged where relevant. Also read: root `Cargo.toml` + all 5 crate `Cargo.toml`s; `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`.

### Executive summary

Routing is better than its size suggests: a single `EditorFocus` enum plus a `dialog_keyboard_id` temp flag gate most pane shortcuts, text fields are reliably excluded, and the save-guard/recovery/palette cannot be bypassed from the keyboard. The weaknesses are mechanical, not architectural: toggle chords use repeat-inclusive `consume_key` (holding Space/Ctrl+Z repeats), arrow ownership depends on draw order and egui's cardinal focus navigation rather than explicit focus, and Escape has no router — every layer `key_pressed`-scans independently, so one Escape can close a window *and* cancel a rename *and* panic notes, while other windows ignore Escape entirely. Two advertised paths are dead or invisible (Ctrl+Shift+D outside Timeline focus; palette "Toggle volume automation" never reveals its lane), project replacement is blind to an in-progress take on a clean project, and the DPI fixes in `9dbdb8e` cover three dialogs but not the palette modal, Missing Media, or the 3-column Shortcuts grid. No P0s. Top fixes: repeat-proof toggle chords, a central `route_escape`, and including `recording.session` in the replacement guards.

### Focus / shortcut routing map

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

### Findings

#### P1 — Held Space / Ctrl chords repeat: playback flickers, undo overshoots, tracks multiply

- **Where:** `crates/daw-ui/src/keyboard_input.rs:48` (Ctrl+Shift+Z/Z/Y/S), `:65` (Space), `:36` (Ctrl+T, Mixer), `crates/daw-ui/src/timeline.rs:406` (Ctrl+T), `crates/daw-ui/src/main.rs:1602` (F1) — all `consume_key`. Contrast the repeat-proof helper already in-tree: `key_pressed_once` (`main.rs:2663`, `repeat:false`) used for Delete (`timeline.rs:2659`, `piano_roll.rs:938`) with an explicit regression test `held_delete_repeat_removes_only_one_clip` (`timeline.rs:4551`).
- **Confidence:** Verified — egui 0.38 `input_state/mod.rs:743` documents `consume_key` = "Includes key-repeat events"; `count_and_consume_key` (`:712`) matches any `pressed:true` event regardless of `repeat`. OS key-repeat therefore re-fires these handlers every repeat event.
- **Repro:** Click a clip in the arrangement → **hold Space ~1 s** → play/pause toggles repeatedly; final state depends on repeat-count parity. Hold **Ctrl+Z** → multiple undos. Hold **Ctrl+T** (arrangement or mixer) → tracks appended until `MAX_TRACKS`. Hold **F1** → shortcuts window flickers.
- **Impact:** Lost edits (undo overshoot), surprise track spam, unusable Space-hold. Piano-roll arrow stepping (`piano_roll.rs:900`, also repeat-inclusive consume) is the one place repeat is desirable — keep it there.
- **Fix direction:** Scan toggle-type chords with a `repeat:false` event test (mirror `key_pressed_once`, but still remove the event so focused widgets don't also act), keeping consuming semantics only for arrows/palette navigation. Add a held-Space / held-Ctrl+Z timeline-style test next to `held_delete_repeat_removes_only_one_clip`.

#### P1 — Project-replacement and window-close guards cannot see an in-progress take

- **Where:** `crates/daw-ui/src/project_files.rs:328` (close gate: `is_dirty || gesture_in_progress || export.is_running()`), `:198` (`request_project_action` same test), `:253` (`replace_project` sets `recording.session = None`). Take audio/notes live only in `RecordSession` (`recording.rs:32`) until `finish_recording` commits them — the project stays clean throughout a take.
- **Confidence:** Verified (code path).
- **Repro:** Open a saved (clean) project → arm a track → Record → play notes (or let an audio take run) → click the window **X**, or File ▸ New/Open/Demo, or **drop a `.json` project file** onto the window (`handle_dropped_files`, `project_files.rs:459`) → app exits / project is replaced with **no save prompt**; the buffered take is silently discarded. (On a dirty project the guard does prompt — the hole is specifically clean-project + active session.)
- **Impact:** Lost take with no warning — the exact failure the save guard exists to prevent.
- **Fix direction:** Add `recording.session.is_some()` to both gates (treat count-in as cancellable-without-prompt if desired, but a `Recording` phase must prompt or finish-and-keep). Route the drop path through the same check. Test: clean project + fake session → `request_project_action(New)` sets `pending_action`, doesn't replace.

#### P2 — Arrow-key ownership is draw-order dependent; a focused slider keeps focus for exactly one step

- **Where:** theme slider arrows consume only when focused (`crates/daw-ui/src/theme.rs:2148`); timeline arrows scan without consuming (`timeline.rs:2886` `key_pressed_once`, ruler `:2238`); piano arrows consume (`piano_roll.rs:900`); CLAP editor window drawn **last** (`main.rs:2496`, after both panes); egui cardinal focus navigation (`memory/mod.rs` `end_pass`: focus moves to the widget in the arrow direction unless a focus-lock filter is set — `theme::Slider` sets none, grep `set_focus_lock_filter` in `daw-ui`: 0 hits).
- **Confidence:** Verified for the slider-focus-loss half (headless replica of the theme-slider pattern against egui 0.38: click/focus slider → ArrowRight nudged value 0.50→0.51 **and** slider lost focus; second ArrowRight did nothing). Verified by draw order + egui source for the double-fire/starve halves; the piano-note variant (transpose then focus jumps to neighbouring note, whose `gained_focus` collapses selection at `piano_roll.rs:2139`) is Likely by the same mechanism.
- **Repro (three faces):** (a) Inspector ▸ Volume slider → click it → ArrowRight: nudges once, focus ring vanishes; ArrowRight again: nothing. (b) Open a CLAP **Parameters…** window, click a parameter slider, press ArrowUp with notes selected in the piano roll → notes transpose (piano consumed first; slider starved) — or with a clip selected in the arrangement → clip selection moves **and** slider nudges (timeline scan doesn't consume, slider sees the event second). (c) Tab-focus a piano note → ArrowUp: transposes, then focus/selection jumps.
- **Impact:** Keyboard parameter editing is effectively one-step; the checklist invariant "arrows on a focused slider must not also move clip selection" holds only for panes drawn *before* the control (inspector/transport, protected by order + consume), not for the CLAP window drawn after.
- **Fix direction:** Set a focus-lock filter (`EventFilter` excluding arrows) on `theme::Slider` (and piano note/clip widgets that handle arrows themselves), or check `ctx.text_edit_focused`/focused-widget ownership before pane arrow handlers. Centralising arrow dispatch in one place (see F4) prevents the order dependence.

#### P2 — Escape has no priority router: one press can do three things, or nothing

- **Where:** non-consuming `key_pressed(Escape)` at `keyboard_input.rs:68` (panic), `main.rs:1230` (shortcuts window, drawn last at `:2497`), `main.rs:1665` (title draft), `timeline.rs:958` (track rename), `:2780` (marker rename), `:2841` (clip rename), `mixer.rs:358` (strip rename); missing entirely in `tempo_lane.rs:185` (Tempo Change window), `audio_settings.rs:19`, `project_files.rs:792` (Export), `:1027` (Missing Media), `clap_ui.rs:555` (CLAP editor — also absent from every block list). `blocks_editor_keys` (`project_files.rs:62`) and the `dialog_keyboard_id` temp (`main.rs:1366`) omit `show_shortcuts` and `clap.editor_slot`.
- **Confidence:** Verified (code + egui Modal source: `should_close` *consumes* Escape — `containers/modal.rs:151` — which is why palette/save-guard behave; everything else scans).
- **Repro:** (i) F1 (shortcuts) → hold a computer-key/piano note → **Esc**: notes panic *and* help closes (expected: close help only). (ii) F2-rename a track → F1 → **Esc**: rename draft is discarded *and* help closes. (iii) Tempo lane ▸ double-click a point → **Esc**: notes panic, tempo window stays open. (iv) Audio & MIDI Settings / Export WAV / Missing Media → **Esc**: nothing happens (panic is correctly blocked, but the window doesn't close). (v) CLAP Parameters… → **Esc**: panic, window stays.
- **Impact:** Draft loss, surprising note-kill, windows that feel unresponsive to the universal "back out" key. Innermost-first order (checklist 7) currently emerges by accident from draw order and the text-focus gate.
- **Fix direction:** One `route_escape` pass at frame start: popover/menu → modal (`should_close`) → inline rename → floating window (shortcuts/audio/export/clap/tempo) → panic. Make each consumer consume. Add `show_shortcuts` and `clap.editor_slot` handling to the dialog flag so Esc in those windows can't also reach panes.

#### P2 — Ctrl+Shift+D ("Duplicate track") is dead everywhere except Timeline focus

- **Where:** sole handler `crates/daw-ui/src/timeline.rs:2636`, gated on `*editor_focus == EditorFocus::Timeline` (`:2632`). Advertised at `command_palette.rs:25`, `mixer.rs:318` (mixer strip menu's shortcut text), `timeline.rs:826`, shortcuts window `main.rs:1135`.
- **Confidence:** Verified (grep: one handler site; `keyboard_input.rs` handles only Ctrl+T in Mixer, `piano_roll.rs` parses Ctrl+D as duplicate-notes via `clipboard.rs:163` where `command_only()` excludes Shift).
- **Repro:** Mixer tab → **Ctrl+Shift+D**: nothing. Arrangement tab → click a piano-roll note (focus = PianoRoll) → **Ctrl+Shift+D**: nothing (Ctrl+D duplicates the notes instead).
- **Impact:** Advertised shortcut silently dead in two of three contexts; the mixer menu even prints it next to the button it annotates.
- **Fix direction:** Hoist to `keyboard_input.rs` beside Ctrl+T (Mixer path) with the same any-pane preconditions as timeline's Ctrl+T (`:403`), or drop the shortcut text from mixer/palette until wired. Note Ctrl+T's split implementation (Mixer-only in `keyboard_input.rs:33`, any-pane in `timeline.rs:403`) is the pattern to unify.

#### P2 — Stale `EditorFocus::Mixer` after opening a project via picker / drop / recovery

- **Where:** `replace_project` forces `bottom_tab = PianoRoll` but never touches `editor_focus` (`project_files.rs:263`, `192`); the rescue at `main.rs:2006` only fires when the tab changes *before* the central panel draws that frame. Picker completion (`main.rs:2513` end-of-frame), drag-drop (`:2512`), recovery restore and save-guard discard (both via `show_file_workflows`, end-of-frame) miss it. Menu/palette paths are rescued same-frame — verified by the ordering.
- **Confidence:** Verified (frame-order trace).
- **Repro:** Mixer tab → File ▸ Open… → pick a project (or drop a `.json`) → arrangement appears with **neither** pane focus dot lit (`theme.rs:1813`) → Delete / Ctrl+A / arrows do nothing until you click a clip or Tab to one (`register_clip` gained-focus sets `Timeline`, `timeline.rs:4262`).
- **Impact:** Keyboard dead until first click on the most common project-open path; looks like the app "ate" the keystrokes.
- **Fix direction:** Set `editor_focus = EditorFocus::Timeline` (or PianoRoll) inside `replace_project` itself; delete reliance on the tab-change rescue for this path.

#### P2 — Space hijacks activation of the focused button (keyboard-only friction)

- **Where:** `keyboard_input.rs:65` consumes Space at `main.rs:1378`, before every widget is drawn. Eg​ui activates a focused click-sense widget on Space via `input.key_pressed(Space)` at interact time (`context.rs:1780`) — the event is already removed.
- **Confidence:** Verified mechanism (egui source + call order).
- **Repro:** Tab to any toolbar button / segmented option / switch (e.g. Export) → **Space**: playback toggles, button doesn't activate. **Enter** works. Screen-reader and keyboard conventions both expect Space to activate.
- **Impact:** Keyboard-only users must discover Enter-only activation; focused-control workflows (menus, dialogs) feel broken. (Space-to-play is a legitimate DAW convention — the finding is that it wins even when a *control* has focus, contrary to checklist 7's "focused control first".)
- **Fix direction:** If `ctx.memory.focused()` is a click-sense control (not a clip/note/slider), let Space reach it and require click-away/Escape to return Space to transport; or document Enter. At minimum, don't consume Space while a popup menu is open.

#### P2 — Palette "Toggle volume automation" flips an invisible lane

- **Where:** `command_palette.rs:200` toggles `track.volume_automation.enabled` only. Revealing a lane requires `automation_view.insert(...)`, done by the header A-button (`timeline.rs:1109`), track menu (`:859`) and CLAP automate button (`clap_ui.rs:703`) — none used here. No status message either.
- **Confidence:** Verified (absence).
- **Repro:** Ctrl+K → "Toggle volume automation" → Enter: nothing visibly changes when the lane is hidden (the usual case); undo history *does* record it (`:207`), so an invisible edit entered the stack.
- **Impact:** Command appears broken; invisible undo steps confuse History.
- **Fix direction:** Insert `AutoParam::Volume` into `timeline.automation_view` (and switch tab to arrangement), mirroring the A-button.

#### P2 — CLAP Parameters window is not in any editor-key block list

- **Where:** `clap.editor_slot` window (`clap_ui.rs:555`) drawn at `main.rs:2496`; neither `blocks_editor_keys` (`project_files.rs:62`) nor the dialog temp (`main.rs:1366`) includes it. Only its filter TextEdit (`:572`) incidentally gates via `text_edit_focused`.
- **Confidence:** Verified.
- **Repro:** Open Parameters… for a plug-in → click a parameter slider (not the filter) → **Delete** with piano notes selected: notes are deleted behind the window; **Space** toggles playback; **Esc** panics notes (F4). Arrow behaviour is covered in F3.
- **Impact:** Destructive pane shortcuts fire while the user's focus is ostensibly in the plug-in window.
- **Fix direction:** Treat open `editor_slot` like audio settings in the dialog temp (block pane/global edits), or explicitly document it as a non-modal peer window and make its sliders win arrows (F3) — but Delete-behind-window should not survive either choice.

#### P2 — No keyboard path to delete/move tracks; automation points are mouse-only

- **Where:** track delete = hover-only ✕ (`timeline.rs:992`, gated `row_hovered`, absent in compact rows) or right-click menus (`timeline.rs:814`, `mixer.rs:309` — egui context menus open on secondary click only); track move = drag (`timeline.rs:1121`) or menu items; automation points = click/drag/double-click on the lane (`timeline.rs:3702`), with no focusable/accesskit widget per point (contrast clips `timeline.rs:4255` and notes `piano_roll.rs:2133`, which do expose widgets).
- **Confidence:** Verified (absence of keyboard openers/handlers).
- **Repro:** Keyboard-only: select a track, try to delete it — no key or Tab-reachable control exists (duplicate exists only per F5, move not at all). Try to add an automation point by keyboard — impossible (A-button reveals the lane, then mouse is required).
- **Impact:** Critical track operations and all automation editing are pointer-mandatory.
- **Fix direction:** Keyboard opener for the track context menu on focused headers (e.g. Menu key / Shift+F10 via egui `Secondary` keyboard equivalent) or a Track menu in the menu bar; long-term, focusable automation points. At minimum add a Delete-with-modifier for the selected track when the header has focus.

#### P2 (Unknown — needs a display) — Remaining fixed-height dialogs vs 150% + minimum window

- **Where:** fixed after `9dbdb8e` (viewport-based): Audio & MIDI (`audio_settings.rs:25`), Export (`project_files.rs:797`), Shortcuts scroll (`main.rs:1200`), status pill (`status_bar.rs:104`). **Not** updated: palette Modal scroll `max_height(320)` fixed (`command_palette.rs:97`, total modal ≈380pt vs a 480pt-min window at 150% zoom = 320pt of points); Missing Media window has **no** `max_height` (`project_files.rs:1027`) with fixed 300pt scroll (`:1036`); Shortcuts window uses `ui.columns(3)` (`main.rs:1202`) inside a vertical-only scroll — no horizontal escape at narrow widths; Edit ▸ History menu scroll `max_height(420)` fixed (`main.rs:976`); CLAP editor inner scroll has no `max_height` at all (`clap_ui.rs:580`, relies on window max `:560`); compact inspector window likewise (`track_inspector.rs:28` vs `:81`). Min window is 800×480 (`main.rs:123`); persisted zoom clamps to 2.5× (`app_settings.rs:93`). Eg​ui `Window` itself clamps on screen, so several of these may degrade gracefully — hence Unknown, not Verified.
- **Confidence:** Unknown — needs manual runs (no GUI launched in this audit).
- **Manual tests:** (1) Window 800×480, View ▸ Zoom In to 150%, Ctrl+K — is the search field and first/last command reachable/scrollable? (2) Same size/zoom, File ▸ Missing Media with ≥20 missing files — can the window be scrolled to its close button? (3) F1 at 800×480 @150% — is the third column (Computer keyboard group) reachable? (4) Edit ▸ History with ≥40 edits at minimum height. (5) Resize-to-minimum *while* audio settings / CLAP editor open (pivot-anchored at `audio_settings.rs:21`) — controls reachable?

#### P3 — Inspector rename commits on Escape; CLAP filter doesn't clear on Escape

- **Where:** inspector name `lost_focus` commit with no Escape check (`track_inspector.rs:161`); egui clears focus on Escape (`memory/mod.rs:614`), so Esc = commit — opposite of timeline/mixer/clip/marker/project-title renames which all check `cancel` first (`timeline.rs:958` etc.). CLAP param filter (`clap_ui.rs:572`) has no Escape handling; the themed `search_field` clear is button-only (`theme.rs:946`). Checklist 7: "search filters clear on Escape exactly as on close."
- **Repro:** Inspector: click track name, type junk, Esc → junk kept. CLAP editor: type filter text, Esc → focus drops, filter (and hidden params) remain.
- **Fix:** Mirror the rename `cancel` pattern in the inspector; clear `param_filter` on Escape in the CLAP window.

#### P3 — Shortcuts window documents behaviours that don't exist (and omits ones that do)

- **Where:** `main.rs:1164` lists Q under "Editing (both editors)" but Q exists only in piano roll (`piano_roll.rs:950`); Ctrl+L/Ctrl+E are parsed in piano roll (`clipboard.rs:165`) then ignored (`piano_roll.rs:940` handles neither) — dead keys pressed in PianoRoll focus. Piano arrow transpose/nudge (`piano_roll.rs:891`) and Alt+↑/↓ track-move (`timeline.rs:2927`) are undocumented. Tempo editor: Enter in its DragValue (`tempo_lane.rs:198`) doesn't Apply/close — only the Apply button (`:206`) commits.
- **Fix:** Correct the groups; either wire Ctrl+L (loop over selected notes' span) in piano roll or stop parsing it there.

#### P3 — Ctrl+K re-press clears the palette query instead of toggling it closed

- **Where:** `command_palette.rs:54` → `open()` resets `query`/`selected` (`:10`). Ctrl+K is also not text-gated (`:51` checks only `blocks_editor_keys`/audio settings), so it steals focus from a rename in progress — and its Escape then also cancels that rename (F4).
- **Repro:** Ctrl+K, type "export", Ctrl+K again → query wiped, palette stays open.
- **Fix:** Toggle: if palette open, close (query=None) instead of reopening.

#### P3 — Idle/playback repaint polling is constant-rate; recording allocates per frame

- **Where:** `main.rs:1348`: `request_repaint_after(16ms)` while playing/voices/meters/export/MIDI-recent, else **100ms forever** (10 fps idle wakeups, UI thread). `poll_recording` allocates `Vec::new()` every logic frame even idle (`recording.rs:729`); `theme::pulse` requests 33ms repaints while recording (`theme.rs:2629`, called `transport.rs:288`). Mitigating checked-OK: whole-project undo clone is skipped on hover-only frames (`main.rs:1383`, tested `hover_only_frames_skip_the_undo_snapshot`); CLAP param refresh throttled to 4 Hz (`clap_ui.rs:506`).
- **Confidence:** Likely (rates are code-verified; CPU impact unmeasured — no profiler run).
- **Fix:** `Vec::with_capacity` reuse / take-and-clear buffer in `poll_recording`; consider raising idle interval when nothing is dirty (status expiry already handles its own timing).

#### P3 — Piano roll refits row height on any window resize, discarding manual pitch zoom

- **Where:** `piano_roll.rs:692` — a height change alone re-runs the fit (`row_height = min(15, …)`, `:703`), even after Ctrl+Shift+wheel pitch zoom (manual intent only clears `fitted_height` on edit gestures, `:689`).
- **Confidence:** Verified (code; behaviour is codified by test `opening_or_resizing_a_clip_frames_both_extremes`, `piano_roll.rs:2908` — so this flags the UX trade-off, not a crash).
- **Repro:** Piano roll → Ctrl+Shift+wheel to enlarge rows → drag window border taller by a few px → rows snap back to fitted size.
- **Fix:** Only refit on clip change, or preserve a user-set row height once zoomed (track a `user_pinned` flag cleared on clip change).

#### P3 (Unknown — needs a display) — Drag/release outside the window and focus-loss note hangs

- **Where:** clip-move commits only on the release frame (`timeline.rs:2032`) and drag state resets when `!primary_down` (`:384`); QWERTY/on-screen held notes release via `release_all_live_inputs` (`keyboard_input.rs:15`, gated on the logic pass running) and piano audition via `!primary_down` (`piano_roll.rs:307`). Eg​ui pointer capture usually delivers releases outside, but a release while the OS window is unfocused (Alt+Tab mid-drag, release on another app) was not — and cannot be — exercised headlessly here.
- **Confidence:** Unknown.
- **Manual tests:** (1) Drag a clip toward the window edge, release the mouse *outside* the window on the desktop — does the clip land, revert, or vanish? (2) Computer Keys on: hold `A`, Alt+Tab away, release, Alt+Tab back — is the note still sounding? (3) Drag a piano-roll note or separator (`main.rs:2850`) fully outside and release. (4) Start a clip drag, press Esc — drag continues (no cancel path in `TimelineDrag` handling); confirm whether that's acceptable.

### Checked OK

- **Text-field exclusion is consistent:** global keys bail on `text_edit_focused` (`keyboard_input.rs:11`); pane Delete/arrows require `!text_edit_focused` or widget focus (`timeline.rs:2634`, `piano_roll.rs:877`) — covered by `delete_works_after_marquee_select_even_when_external_widget_or_text_edit_had_focus` (`piano_roll.rs:3147`). Typing Space/Delete/arrows in renames, DragValues (note editor `piano_roll.rs:1058` ff.) and the CLAP filter does not drive the DAW.
- **Palette cannot bypass modals:** Ctrl+K early-returns under `blocks_editor_keys`/audio settings (`command_palette.rs:51`); save-guard/recovery set the dialog temp so pane keys are inert; palette Play/Pause during recording routes through `toggle_play_or_finish_recording` (`command_palette.rs:121`), Record/Stop finish the take first (`:122`).
- **Save guard:** window-close is cancelled and routed to the same prompt (`project_files.rs:326`); drops are refused while it's open (`:456`); Escape/backdrop cancels (`:540`).
- **Delete repeat:** held Delete deletes once in both panes (`timeline.rs:4551` test).
- **Cross-pane double-delete prevented** by the exclusive `EditorFocus` enum (`main.rs:62`); opening a clip focuses PianoRoll (`main.rs:2076`), tab switches reset focus (`:2006`), heading clicks set it (`timeline.rs:397`, `piano_roll.rs:382`).
- **Ctrl+T works in both tabs** (two implementations, F5 notes the asymmetry with Ctrl+Shift+D); **Ctrl+Z/Y/S precedence over QWERTY piano/octave** is handled by checking chords first (`keyboard_input.rs:47`).
- **Drag robustness inside the window:** timeline clip drag below the lanes lands on the nearest lane (tested `timeline.rs:5164`); piano gutter/keyboard glissando clamps pitch (`piano_roll.rs:2283`, `keyboard_input.rs:193` sends NoteOff on leaving keys); edge autoscroll exists for grid drags (`piano_roll.rs:1235`).
- **Keyboard paths that do exist:** clips/notes are focusable accesskit widgets with Click actions (`timeline.rs:4255`, `piano_roll.rs:2133`); note focus opens the numeric Note Editor (`piano_roll.rs:2149`); palette is fully arrow+Enter operable (`command_palette.rs:87`); sliders expose `WidgetInfo::slider` labels (`theme.rs:2183`); double-click fader reset works for mixer/inspector/transport (`mixer.rs:560`, `track_inspector.rs:223`, `transport.rs:729`) but **not** CLAP param sliders, which are built without `.reset()` (`clap_ui.rs:643`) — minor inconsistency, noted here rather than as a finding.
- **Layout stability:** track-header R/In/M/S/A always occupy space (no hover-only shift except the delete ✕, F10); transport record button width is pinned and tested at 800×480 (`transport.rs:1081`); post-`9dbdb8e` status pill is contained (`status_bar.rs:104`) and audio/export/shortcuts scroll heights are viewport-based (F9 covers the leftovers).

### Manual tests needed (consolidated)

1. **DPI/small window:** the five sequences in F9 (palette, Missing Media, Shortcuts columns, History menu, anchored windows) at 800×480 with 125%/150%/200% interface zoom, and at OS scaling 150% on a ~1366×768 panel.
2. **Drag outside:** the four sequences in the last P3 finding above (clip drag release outside, held QWERTY + Alt+Tab release, piano note/separator drag outside, Esc mid-drag expectation).
3. **Focus navigation:** Tab order sanity — Tab from transport into arrangement clips: does focus land on clips (`register_clip`) before/after hundreds of buttons? Arrow-from-focused-clip behaviour vs F3's piano-note variant.
4. **Native CLAP editor windows** (separate Wayland/X11 windows, `clap_host`): do Space/Delete in the main window while a native editor has OS focus leak? (`editor_shortcuts_allowed` checks viewport focus, `main.rs:2656` — expected safe, unconfirmed.)
5. **Screen reader pass** (accesskit): announce-on-focus for clips/notes/sliders; verify palette list semantics.

### Not checked

- No GUI launched: all DPI, drag-outside-window, native-editor-window, screen-reader and visual-overlap behaviour is code-traced only and marked Unknown where it matters.
- No audio listening: stuck-note audibility, count-in timing feel, and CLAP editor audio-thread interaction are out of this lens (see 01/03/04 audits).
- Perf claims are rate-traced from code, not profiled (no `perf`/frame-time capture run).
- `daw-engine`/`daw-core` interiors skimmed, not deep-read; engine-side widget equivalents (e.g. CLAP GUI sizing in `clap_host.rs`) only checked for the UI-facing surface (`open_editor`/`poll_editor` call sites).
- Feature-gated backends (`jack`, `asio`, `pipewire`, `realtime*` in `daw-ui/Cargo.toml:19`) not compiled; `cargo test -p daw-ui` (default features) is the only test command run — 67 passed.
- Colour/spacing polish intentionally excluded beyond P3 (per instructions); the untracked root `DEEP_ANALYSIS-2026-12-08*.md` files were not read as evidence.

## Agent 08 — Undo, clipboard, automation

- **Lens:** checklist 8 (`daw-deep-analysis/references/checklists.md:166-180`) — every mutating path:
  undoable? via history or bypass? redo-safe? one drag = one step? coalescing? does undo restore engine state?
- **Scope:** `daw-core/{command,history,model,shared}.rs`; every mutating path in `daw-ui`
  (`clipboard.rs`, `clip_edit.rs`, `clip_process.rs`, `engine_commands.rs`, `command_palette.rs`,
  `piano_roll.rs`, `timeline.rs`, `mixer.rs`, `track_inspector.rs`, `transport.rs`, `tempo_lane.rs`,
  `clap_ui.rs`, `clap_sync.rs`, `recording.rs`, `track_render.rs`, `media.rs`, `project_files.rs`,
  `keyboard_input.rs`, `main.rs`); automation in `daw-engine/{graph,sequencer,clap_host}.rs` and
  `daw-plugins/framework.rs` state save/load. Read-only mode.
- **Tree:** branch `polish/m3-ui-followups` @ `9dbdb8e` ("Review fixes: contain status pill width…").
  `git status` at start/end: clean except pre-existing untracked `.opencode/` and
  `DEEP_ANALYSIS-2026-12-08*.md` (not trusted, not overwritten) plus this `audit/` file.
- **Commands run:** `cargo test -p daw-core` → 56 passed. `cargo test -p daw-ui` → 67 passed
  (incl. 5 clipboard, `track_render::freeze_and_bounce…are_undoable`, automation-lane UI test).
  No fmt/clippy run (out of lens; read-only audit).
- **Files read — 60 `.rs` under `crates/*/src`** (brief said 56; actual tree has 60, discrepancy noted):
  **Deep (23):** `daw-core/{command,history,model,shared}.rs` (full);
  `daw-ui/{clipboard,clip_edit,clip_process,engine_commands,command_palette,keyboard_input,tempo_lane,
  media,clap_ui,clap_sync,track_inspector,track_render}.rs` (full);
  `daw-ui/{main,timeline,piano_roll,mixer,transport,recording,project_files}.rs` (every mutating
  section + frame-undo wiring; purely cosmetic paint code skimmed).
  **Skim (37):** all remaining `daw-core` (`lib,midi,time,tempo,intervals,file_io`), `daw-engine`
  (13 files; `graph.rs` automation/sync and `clap_host.rs` state/param sections read targeted-deep,
  rest skimmed), `daw-plugins` (9 files; `framework.rs` state section read), `daw-ui`
  (`app_settings,audio_settings,capture,midi_input,plugin_worker,status_bar,theme` — theme Slider
  widget read), `overdaw-clap/lib.rs` (full, 6 lines).
  **Docs/tomls read:** 3 reference files (`architecture-map`, `checklists`, `report-template`),
  root `Cargo.toml` + all 5 crate `Cargo.toml`s.

### Executive summary

History is a snapshot stack (`history.rs`, cap 100, CoW `Shared<Track>`) fed by one frame-capture
mechanism in `main.rs:1383-1387,2481-2493,2734-2767` plus ~12 manual `record_snapshot` sites for
out-of-frame work — most paths are correctly undoable with one step per drag. The systematic risks
are PLUGIN-STATE bypasses: plug-in GUI edits enter the project with no history step (P1-2), and
param undo only works if the plug-in implements CLAP state (P1-1); key-repeat on sliders/piano
nudges floods the 100-entry stack (P1-3); crafted clipboard text can corrupt a clip with no undo
step (P1-4). Automation is Read/Off only (no Touch/Write), clipboard carries notes/clips but not
tracks/automation. Engine restore on undo is generally thorough (`sync_project_to_engine`).

### How undo actually works (mechanism, verified)

- `UndoHistory` (`history.rs:15-156`): stacks of full `Project` snapshots, normalized
  (`playing=false, playhead_tick=0`, `298-303`), so undo/redo preserve live transport
  (`restore_preserving_transport:305-310`). `record_snapshot(before)` dedups vs stack top and clears
  redo (`66-73`); gestures coalesce via `begin_gesture/end_gesture` (`76-98`, no-op drags dropped);
  capacity 100 with `pop_front` eviction (`150-155`). Labels are diff-derived (`describe_change:160-296`).
- **Frame capture (dominant path):** at `main.rs:1383` a `frame_before` clone is taken if
  `frame_may_edit` (any non-hover input) or a rename draft is active. Editors report only two booleans
  (`gesture_active`, `discrete_edited`); `commit_frame_undo:2734` then does `begin_gesture` /
  `end_gesture` / `record_snapshot(frame_before)` (suppressed when a gesture just ended, and gated by
  `projects_differ_ignoring_runtime:2769`). One drag = one step **iff** the editor sets those flags.
- **Manual sites** (outside the frame: `logic()` polls, palette, keyboard, CLAP editor window):
  grep-verified in `media.rs:228-288`, `clip_process.rs:185-222`, `track_render.rs:188-261`,
  `recording.rs:219-221`, `project_files.rs:761-764`, `clap_ui.rs:677-731`,
  `command_palette.rs:123-208`, `keyboard_input.rs:38`, `main.rs:1286,2505`.
- **Undo/redo restore engine state** via `perform_undo/redo/jump_history` (`main.rs:881-936`):
  undo first `snapshot_clap_states_into_project()` (so redo can restore live plug-in blobs), then
  `sync_project_to_engine` (`795-868`) re-upserts tracks/routing/tempo/master, swaps sequence +
  audio schedule, and `sync_clap_plugins_to_engine` (`clap_sync.rs:167-307`) reloads changed blobs
  (`load_state`), invalidates `param_cache` when state was loaded (`296-298`), and remounts/drops
  plug-ins whose config changed. Selection is clamped, not restored (`sync_selection_bounds:537`).

### Mutating-path inventory

`Hist` = goes through `UndoHistory` (frame capture or manual record). `Und` = undoable in practice.
Engine restore noted where undo must re-apply more than the model.

| # | Action | File:line | Hist | Und | Notes |
|---|--------|-----------|------|-----|-------|
| 1 | Timeline clip drag-move (single/group, cross-track) | `timeline.rs:2032-2056` | Y (gesture) | Y | Preview-only during drag, applied on release; group via `move_clips` pre-planned (`clipboard.rs:285`) |
| 2 | Timeline clip trim L/R | `timeline.rs:2095-2113`, `clip_edit.rs:134` | Y (gesture) | Y | Applied on release only |
| 3 | Audio fade drag | `timeline.rs:2117-2164` | Y (gesture) | Y | Mutates live per frame; one step via gesture |
| 4 | Timeline double-click empty lane → new MIDI clip | `timeline.rs:1372-1382` | Y discrete | Y | |
| 5 | Timeline double-click empty lane (toolbar path) → new clip | `timeline.rs:444-451` | Y discrete | Y | |
| 6 | Clip actions menu/shortcuts: copy | `timeline.rs:3124-3139` | N (no mutation) | — | Stores clipboard only |
| 7 | Cut clips | `timeline.rs:3131-3136` | Y discrete (`mark_group_edit`) | Y | Copy+delete in one step |
| 8 | Delete clips (Del/menu) | `timeline.rs:3141-3147` | Y discrete | Y | |
| 9 | Paste clips (Ctrl+V/menu) | `timeline.rs:3149-3166`, `clipboard.rs:192` | Y discrete (`select_edited`) | Y | Fresh ids; nearest accepting track; see P1-4 for crafted-input edges |
| 10 | Duplicate clips (Ctrl+D/menu) | `timeline.rs:3182-3188`, `clipboard.rs:255` | Y discrete | Y | `paste_clips` at group end |
| 11 | Split clip at playhead (Ctrl+E) | `timeline.rs:3190-3199`, `clip_edit.rs:66` | Y discrete | Y | Right half gets fresh note ids |
| 12 | Join MIDI clips (Ctrl+J) | `timeline.rs:3201-3215`, `model.rs:1914` | Y discrete | Y | Compiled sequence preserved (model test) |
| 13 | Loop selection (Ctrl+L) | `timeline.rs:3167-3180` | Y discrete | Y | Loop region is persistent+undoable |
| 14 | Follow-tempo toggle | `timeline.rs:3218-3233` | Y discrete | Y | `set_follow_tempo` retimes; empty target still flags discrete but commit diff-gates it |
| 15 | Clip rename (inline draft) | `timeline.rs:2807-2865` | Y discrete | Y | Applied on lost-focus; `frame_before` forced while renaming (`main.rs:1384`) |
| 16 | Track rename (header/inline draft) | `timeline.rs:952-970` | Y discrete | Y | Draft string, applied on commit |
| 17 | Track rename (inspector TextEdit) | `track_inspector.rs:151-168` | Y gesture | Y | Mutates name per keystroke; `has_focus⇒gesture`, trimmed on lost focus inside same gesture |
| 18 | Track color | `timeline.rs:877-880`; `mixer.rs:341-344`; `track_inspector.rs:137-142` | Y discrete | Y | All three sites flag it |
| 19 | Track arm toggle | `timeline.rs:1057-1058`; `mixer.rs:501-502,843-845`; `track_inspector.rs:188-189,627-629` | Y discrete | Y | Via `set_track_armed` (`recording.rs:833`, single-arm invariant) |
| 20 | Track monitor toggle | `timeline.rs:1070-1071`; `mixer.rs:513-514`; `track_inspector.rs:201-202` | Y discrete | Y | |
| 21 | Mute / Alt-mute-all | `timeline.rs:1079-1081`; `mixer.rs:846-848`; `main.rs:2570 click_mute` | Y discrete | Y | Engine via `SetTrackMute` cmd + undo upsert |
| 22 | Solo / Alt-solo-only | `timeline.rs:1089-1090`; `mixer.rs:850-852`; `main.rs:2593 click_solo` | Y discrete | Y | |
| 23 | Add track (`+` button, mixer/timeline) | `timeline.rs:3500-3512`; `mixer.rs:814-817` | Y discrete | Y | `append_track` (`main.rs:2700`) + Upsert cmd |
| 24 | Add track Ctrl+T (Mixer via keyboard, Arrange via timeline toolbar) | `keyboard_input.rs:33-44`; `timeline.rs:403-422` | Y (manual record / discrete) | Y | Keyboard path records pre-state itself (`:38`) because it runs before `frame_before` |
| 25 | Add return (reverb/delay) | `main.rs:755-793 add_return`; callers `mixer.rs:821-833`, `main.rs:2462-2464`, palette | Y discrete (frame) / manual (palette) | Y | `add_return` snapshots CLAP states first (see P1-2 collateral) |
| 26 | Duplicate track | `main.rs:723-751`; callers timeline/mixer/palette | Y discrete/manual | Y | Clones clips/notes/plugins/automation with fresh ids (`model.rs:1506`); engine full sync |
| 27 | Delete track (menu) | `main.rs:2126-2164` (delete+`RemoveTrack`+CLAP sync) | Y discrete (gated on success) | Y | Refused while recording that track; last track refused in model |
| 28 | Move/reorder track (drag, menus) | `timeline.rs:1121-1149`; `mixer.rs:854-857`; `model.rs:1491` | Y discrete (gated on `move_track` bool) | Y | Applied on release |
| 29 | Marker add (M key / ruler menu / palette) | `timeline.rs:2305-2317,2645-2647`; `command_palette.rs:197-199` | Y discrete/manual | Y | |
| 30 | Marker delete / rename | `timeline.rs:2301-2303,2786-2791` | Y discrete | Y | Rename via draft |
| 31 | Marker drag-move | `timeline.rs:2419-2428` | Y gesture | Y | `move_marker` per frame, gesture coalesced |
| 32 | Loop edge drag / loop-new drag (ruler) | `timeline.rs:2360-2417`; piano ruler `piano_roll.rs:1948-1974` | Y discrete-on-release | Y | Preview only during drag; applied on release |
| 33 | Tempo lane drag / add / delete / edit-dialog | `tempo_lane.rs:159-216,220-237`; caller `timeline.rs:2199-2211` | Y discrete | Y | Applied only on `drag_stopped`/Apply; `retime_audio_for_tempo` inside same step |
| 34 | Base BPM drag/type | `transport.rs:535-544` | Y gesture/discrete | Y | Main retimes audio same frame (`main.rs:1879-1883`); undo restores bpm+clip lengths from snapshot |
| 35 | Tap tempo | `transport.rs:554-565` | Y discrete **per tap** | Y | 2–5 steps per tap sequence — see P3-2 |
| 36 | Time signature change | `transport.rs:658-663` | Y discrete | Y | Sends `SetTimeSignature`; no retime (ticks reinterpreted) |
| 37 | Loop start/end fields | `transport.rs:665-702` | Y gesture/discrete | Y | |
| 38 | Loop enable toggle | `transport.rs:447-452` | Y discrete | Y | |
| 39 | Master volume (transport/mixer sliders) | `transport.rs:729-743`; `mixer.rs:919-960` | Y gesture/discrete | Y | Undo via `SetMasterVolume` in full sync |
| 40 | Master delay/reverb toggles+sliders (mixer, palette) | `mixer.rs:978-1068`; `command_palette.rs:149-162` | Y discrete/gesture; palette manual | Y | |
| 41 | Track volume/pan faders+value boxes (mixer) | `mixer.rs:421-628` | Y gesture/discrete | Y* | *Audible only when lane Off; with Read lane it edits fallback only (see Automation trace) |
| 42 | Track volume/pan (inspector) | `track_inspector.rs:208-310` | Y gesture/discrete (`track_slider_undo`) | Y* | Same Read-lane caveat; amber/blue outline communicates fallback |
| 43 | Sends (post-fader) mixer+inspector | `mixer.rs:701-739`; `track_inspector.rs:589-620` | Y gesture/discrete | Y | `SetTrackRouting` cmd; undo via routing in full sync |
| 44 | Filter busy/enable+cutoff+resonance | `mixer.rs:637-699`; `track_inspector.rs:545-587` | Y gesture/discrete | Y | |
| 45 | Synth patch: waveform, gain, ADSR (inspector) | `track_inspector.rs:485-539` | Y gesture/discrete | Y | Engine cmds per change; undo upsert |
| 46 | Project rename (title) | `main.rs:1656-1675` | Y discrete | Y | Draft-only until commit; `frame_before` forced (`:1386`) |
| 47 | Piano: click-create note | `piano_roll.rs:1777-1787` | Y discrete | Y | |
| 48 | Piano: Alt/Drag-create note + resize drag | `piano_roll.rs:1719-1731,1800-1812` | Y gesture | Y | Note added on drag-start frame, gesture captured same frame |
| 49 | Piano: move notes drag | `piano_roll.rs:1834-1893` | Y gesture | Y | From captured initial positions |
| 50 | Piano: resize notes drag | `piano_roll.rs:1814-1832` | Y gesture | Y | |
| 51 | Piano: erase-tool sweep | `piano_roll.rs:1578-1603,320,973-980` | Y gesture | Y | Correctly ONE step per sweep (Erasing ∈ gesture set; discrete only on release frame, suppressed) |
| 52 | Piano: velocity drag (EditingVelocity) | `piano_roll.rs:2442-2491` | Y gesture | Y | Discrete only for pure click |
| 53 | Piano: velocity line (Shift+drag release ramp) | `piano_roll.rs:2416-2440` | Y discrete-on-release | Y | Applied only on release frame |
| 54 | Piano: arrow-key nudge (pitch/time) | `piano_roll.rs:891-935` | Y discrete **per key event incl. repeat** | Y | **P1-3**: `consume_key` includes repeats (egui 0.38 `input_state/mod.rs:735`) |
| 55 | Piano: note-editor DragValues (pitch/start/len/vel) | `piano_roll.rs:1056-1180` | Y gesture+discrete | Y | Typing-commit grouping: Likely one step per commit; no text-focus gesture guard (cf. `main.rs:2723`) — Unknown |
| 56 | Piano: quantize / legato / humanize / transpose / clear | `piano_roll.rs:526-630,1310-1387` | Y discrete (gated on changed>0) | Y | |
| 57 | Piano: copy/cut notes | `piano_roll.rs:1293-1308` | Cut Y discrete; Copy N/A | Y | Via `delete_selected:1461` |
| 58 | Piano: paste/duplicate notes | `piano_roll.rs:1389-1459`; `clipboard.rs:338 paste_notes` | Y discrete | Y | Grows clip to bar if needed; crafted-input flaw P1-4 |
| 59 | Piano: delete notes (Del/menu/editor) | `piano_roll.rs:1182-1186,1461-1472,1562-1575` | Y discrete | Y | Also removes trimmed heads (`model.rs:1854`) |
| 60 | Audio clip gain slider (editor strip) | `main.rs:2233-2253` | Y gesture/discrete | Y | `set_audio_clip_gain` clamps 0..=2 |
| 61 | Audio clip delete (editor strip) | `main.rs:2319-2323` | Y discrete | Y | |
| 62 | New clip button (empty state) | `main.rs:2348-2370` | Y discrete (diff-gated) | Y | Return/frozen target silently no-ops (no status) |
| 63 | Drop-file audio import onto lane | `media.rs:147-162,220-258` | Y manual (poll) | Y | Async decode; records `before` at poll time, ends active gesture first |
| 64 | Import audio (menu/dialog, at playhead) | `media.rs:133-145` | Y manual (poll, as #63) | Y | |
| 65 | Import MIDI (dialog/drop) | `project_files.rs:757-781`; `model.rs:1550` | Y manual (guarded) | Y | One step for all imported tracks+tempo adoption; full restore if 0 tracks (tempo retime rolled back, `775`) |
| 66 | Relink missing audio | `media.rs:260-293` | Y manual (poll) | Y | Rewrites all clips incl. frozen with old path, one step |
| 67 | Record MIDI finish (transport/palette/Space/capture) | `recording.rs:452-476`; callers `main.rs:1895-1902,2503-2507`, `command_palette.rs:134-139`, `main.rs:1282-1288` | Y frame-discrete or manual | Y | Syncs sequence inside finish; callers record exactly once |
| 68 | Record audio finish | `recording.rs:617-721` | Y (as #67) | Y | WAV written before clip added; orphaned file if track rejects clip (see P2-4) |
| 69 | Recording start auto-arm / disarm return+frozen | `recording.rs:288-329` | **N** | **N** | **P2-2**: direct `track.armed=` with no record/dirty update in any caller |
| 70 | Count-in cancel (no notes) | `recording.rs:411-419` | N (no project change) | — | Correct: creates nothing |
| 71 | Freeze / Bounce to audio | `track_render.rs:201-263` (poll applies; request at `:73`) | Y manual (poll) | Y | Stale-source guard (`:157`); undo tested (`:292` test pass) |
| 72 | Unfreeze | `track_render.rs:74-85` | Y via caller discrete (`main.rs:2117`, `track_inspector.rs:74`) | Y | `request_track_render` returns true only when frozen clip existed |
| 73 | Clip process reverse/normalize/pitch | `clip_process.rs:119-235` | Y manual (poll, one step for batch) | Y | Stale-clip guard (`:199`); renders new WAV, undo swaps `file_path` back |
| 74 | CLAP rack: add/replace/bypass effects | `clap_ui.rs:127-402` | Y discrete via inspector return (`track_inspector.rs:665`) | Y | Drain/restore-each-frame is net-zero when untouched (test `clap_ui.rs:783`) |
| 75 | CLAP rack: remove/move insert | `clap_ui.rs:404-447` | Y discrete (as #74) | Y | `snapshot_clap_states` first; `remap_param_slots` keeps lanes with plug-ins |
| 76 | CLAP instrument swap (inspector picker) | `track_inspector.rs:385-397` | Y discrete | Y* | Drops slot-0 lanes on id change; old plug-in live state only as good as last snapshot (P1-2 collateral) |
| 77 | CLAP instrument bypass (inspector) | `track_inspector.rs:410-423` | Y discrete | Y | |
| 78 | CLAP editor window: bypass switch | `clap_ui.rs:563-568,677-687` | Y manual (reconstructed `before`) | Y | Window draws after frame commit, so self-records — correct but fragile pattern |
| 79 | CLAP editor: param slider drag | `clap_ui.rs:641-746` | Y manual-at-drag-start | **Conditional** | **P1-1** (stateless plug-ins), **P3-1** (press-no-move phantom step) |
| 80 | CLAP editor: param checkbox (stepped 0/1) | `clap_ui.rs:626-640` | Y manual (`edited_params`) | Conditional | One step; `param_held` not set but non-empty edits trigger record |
| 81 | CLAP editor: automate button (create/show lane) | `clap_ui.rs:610-622,688-726` | Y manual if lane added | Y | Existing lane → view-only, no step (correct); MAX_PARAM_LANES refused with status |
| 82 | Plug-in GUI window param/state changes | `clap_sync.rs:45-119` (`take_state_dirty`→`snapshot_clap_states_into_project`+dirty) | **N** | **N (own step)** | **P1-2**: blob captured silently; bundled into adjacent undo/redo, mislabels history |
| 83 | Slider arrow-key steps (all theme sliders: mixer/inspector/transport/CLAP editor) | `theme.rs:2148-2171` | Y discrete **per press incl. key-repeat** | Y | **P1-3**: `consume_key` includes repeats; floods/evicts 100-cap stack |
| 84 | Automation lane: click/drag-add point, drag point, Alt-bend | `timeline.rs:3701-3832` | Y gesture (drag) / discrete (click) | Y | Drag = one step; click-add on empty lane also sets Read (`3736,3755`) |
| 85 | Automation lane: Read/Off chip + menu checkbox | `timeline.rs:3674-3678,3857-3863` | Y discrete | Y | Sequence resync forgets sent params (`graph.rs:1395`) |
| 86 | Automation lane: delete point (dbl-click/menu), straighten, clear lane | `timeline.rs:3702-3709,3841-3874` | Y discrete | Y | Clear/delete-last leaves `enabled=true` stale — P3-3 |
| 87 | Automation lane: remove plug-in lane | `timeline.rs:3890-3902` | Y discrete | Y | View falls back to Volume |
| 88 | Automation: show/hide/cycle lane (chip name, A button, menus) | `timeline.rs:3670-3672,1102-1111` | N (view state only) | — | Correct: `automation_view` is UI state; but index-based — P3-3 |
| 89 | Command palette: master toggles, add track/return/marker/clip, vol-automation toggle, duplicate | `command_palette.rs:149-212` | Y manual (guarded `project != before`) | Y | Same helpers as direct UI; runs pre-`frame_before` so self-records |
| 90 | Command palette: stop/record-finish | `command_palette.rs:122-143` | Y manual if finish ok | Y | Mirrors `main.rs:1895-1912` |
| 91 | Command palette: play/undo/redo/open/save/import/export/view toggles | `command_palette.rs:121,226-238` | Same helpers as buttons/keys | Y | Parity checked — see Clipboard/Palette trace; shortcut-label gaps P3-6 |
| 92 | Save (Ctrl+S/menu/palette) | `project_files.rs:267-322` | N (not an edit; snapshots CLAP blobs `:276`) | — | **P2-1**: clears `gesture_in_progress` without ending history gesture |
| 93 | New/Open/Demo/Recover (project replace) | `project_files.rs:197-265,580-602` | N/A (history cleared `:241`) | N (by design) | Resets timeline/mixer/cache/media session, syncs engine; selection reset — checked OK |
| 94 | Engine restart (device/backend change) | `main.rs:615-689 start_audio_device` | N (snapshots CLAP `:620`, `playing=false` runtime) | — | Runtime-only fields normalized out of history |
| 95 | Undo/Redo/History jump (keys/menu/toolbar/palette/status) | `main.rs:881-936`; status `status_bar.rs:132-137` | — | — | Status-bar path lacks `skip_frame_undo` — P3-7 |
| 96 | Capture scenarios (dev env-gated) | `main.rs:340-513` | **N** | N | Direct mutations after `replace_project` clears history; dev-only (`OVERDAW_CAPTURE`), process exits — not user-facing |
| 97 | Playhead/seek/playing/telemetry writes | `transport.rs:116-215` | N (runtime, normalized) | — | Correctly excluded from snapshots and dirty checks |
| 98 | Metronome/count-in/record-mode settings | `transport.rs` via `main.rs:1887-1894`; palette `:145-148` | N (app settings) | — | Persisted via `save_settings` (palette relies on idle autosave `main.rs:1322`) |

Rows 3, 41–43, 54, 79, 83 are the grouping defects; rows 69, 82 are the outright bypasses;
row 58 is the only undoable-but-unsafe-under-crafted-input path.

### Clipboard trace

**Storage/lifetime.** Two slots (`clipboard.rs:118-131`): OS clipboard as `HEADER + JSON`
(`"OverDAW clipboard v2\n"`, `:14,44-55`) via `ctx.copy_text`, and an egui temp-data in-app slot
(`insert_temp`) for menu Paste. Temp data lives for the `Context` lifetime (app session), survives
project replace (cross-project paste works), and is explicitly forgotten when a foreign-text
`Paste` event is seen (`:173-181`) so menu state agrees with Ctrl+V. `ClipboardItem` has exactly
two variants — `Notes(Vec<MidiNote>)` and `Clips(Vec<CopiedClip>)` (`:33-39`): **no track copy and
no automation copy exist** (P3-5). Track duplication (`duplicate_track`) is the only whole-track
copy and it is in-place, not clipboard-mediated.

**Copy.** `from_clips:58-93` rebases to (top track index, earliest start), sets audio
`duration_secs` when absent (`:70-75`) so cross-tempo paste preserves seconds; `from_notes:96-115`
rebases to earliest note, drops `trimmed_notes` heads (visible notes are the musical content).
Copy never records history and never clears redo (correct). Cut = store + delete in the same
discrete step (rows 7, 57).

**Paste clips.** `paste_clips:192-239`: target must exist and non-frozen (top frozen → empty);
each row clamped to last track then retargeted to nearest `accepts_clips()` track (return/frozen
skipped, `:208-215`); start via `saturating_add` (`:216`); fresh clip ids, `reassign_note_ids`
keeps trimmed halves linked (`:222`); audio `retime` same-tempo (preserves `duration_secs`).
Undoable as one discrete step; engine resync picks up pasted clips (sequence/audio dirty flags).
Gaps: (a) if every track rejects, returns empty and timeline still announces
“Pasted 0 clips…” (P3-5); (b) pushed clips are **not sanitized** (length/fades/gain as decoded) —
only reachable with crafted clipboard text (P1-4 family).

**Paste notes.** `paste_notes:338-376`: grows clip to next bar if notes overrun
(`end.div_ceil(bar) * bar`, plain `*` at `:356`), then `add_note` (which sanitizes
pitch/velocity/duration, `model.rs:1767-1770`) with `checked_add` per note (`:364`). Anchor is
the snapped playhead inside the clip else clip start (`piano_roll.rs:2660-2665`); duplicate-notes
offsets by snapped span (`:1403-1416`). The resize happens **before** the checked adds, so the
overflow path can shrink/grow the clip and then place nothing — with no discrete flag set by the
caller because `place_notes` returns early on empty ids (`piano_roll.rs:1441-1443`). P1-4.

**Undo interaction.** Clipboard content is id-carrying but paste always allocates fresh ids, so
undo (which rolls back `next_id`) cannot collide in the live project: re-pasting after undo reuses
ids only after the redo entry holding them is discarded by the new `record_snapshot`. Redo of a
paste restores the exact pasted ids from the snapshot. No orphan-id issue found.

### Automation trace

**Model.** `AutomationLane { enabled, points }` (`model.rs:679-734`); active iff
`enabled && !points.is_empty()` (`is_active:689`). Volume/pan lanes are per-track; plug-in lanes
are `ParamLane { slot, param_id, name, min, max, stepped, lane }` with **normalized** points
(`752-770`), max 8/track (`MAX_PARAM_LANES`). There are exactly two modes — Read (enabled) and
Off — **no Touch/Latch/Write anywhere** (grep-verified; the only “latch” in tree is the meter clip flag).

**Engine path.** `compile_sequence` (`model.rs:2110-2145`) emits only active lanes into
`SequenceData.automation`; `graph.rs:390-451 apply_automation` writes vol/pan over faders and
queues param values (deduped via `param_sent` cache, forgotten on sequence swap `1395` and on
hand-edited `SetParam` `1464-1465` — i.e. “the lane wins again”). Undo/redo recompile via full sync,
so lane state, points, and engine sent-cache all restore together. **Checked OK.**

**Editing.** Timeline lane (`timeline.rs:3610-3939`): chip toggles Read/Off (discrete), name cycles
lanes (view-only), click adds (auto-enables only if lane was empty, `:3736,3755`), drag moves
(gesture = 1 step), Alt+drag bends curve (gesture), dbl-click/menu deletes, menu clears points,
straightens, toggles Read. Every mutation sets `sequence_dirty` (+discrete/gesture), and main
resyncs the sequence the same frame. Param lanes are created from the CLAP editor’s automate
button with one point at tick 0 (`clap_ui.rs:611-622`) and follow their plug-in through FX-chain
remove/move/replace (`remap_param_slots`, `model.rs:646`; rack retain `clap_ui.rs:398-402`;
inspector instrument swap drops slot-0 lanes `track_inspector.rs:389-393`). Sanitization on load
drops lanes for missing slots/dupes and truncates to 8 (`model.rs:1120-1141`).

**Semantic gaps.**
1. **No write/touch:** dragging a mixer/inspector fader or a CLAP param slider during playback
   never writes points and never switches the lane Off. For vol/pan the tooltips honestly say
   “switch the lane to Off…/fallback value” (`mixer.rs:412,553`); for CLAP params the editor
   slider has no such warning and the lane re-asserts within a chunk (P2-3).
2. **Stale Read:** clearing points or deleting the last point leaves `enabled=true`
   (`timeline.rs:3872,3707,3842` never touch `enabled`); `is_active()` hides it from the engine
   and the A-button, but the lane chip still renders “Read” selected. P3-3.
3. **View index vs undo:** `automation_view: HashMap<track, AutoParam::Plugin(u8)>` is a positional
   index into `param_automation` (`timeline.rs:49-54`) stored outside the project, so undo/redo of
   a chain edit or lane creation can silently retarget the visible lane to a different parameter
   (out-of-range is handled by `exists()` `3623`; wrong-but-in-range is not). P3-3.
4. No thinning exists (`thin_automation_points` absent — grep); points are only user-placed, so
   no curve-stepping risk. Automation does not “follow clips” by design (track-automation in
   absolute ticks); clip move/trim/delete never touches lanes — consistent with compile tests.

### Findings

#### P1 — Make plug-in param undo work for plug-ins without CLAP state (or refuse to record it)

- **Where:** `crates/daw-engine/src/clap_host.rs:850-855` (`save_state` → `Ok(vec![])` when no state ext);
  `crates/daw-ui/src/clap_sync.rs:142-152` (empty blob = no change recorded);
  `crates/daw-ui/src/clap_sync.rs:221-251` (equal blobs ⇒ no `load_state`, no cache invalidation);
  `crates/daw-ui/src/clap_ui.rs:727-746` (records step + sends `SetParam` regardless).
- **Confidence:** Verified (code path; conditional on the plug-in lacking the `state` extension —
  built-ins implement it, `daw-plugins/src/framework.rs:375-410`, and work).
- **Reachable path:** open Parameters… for a third-party CLAP without state, drag any slider
  (step recorded, status/undo-label say “Plug-in: …”), press Ctrl+Z.
- **Impact:** Undo (and redo) are silent no-ops: engine keeps the dragged value, `param_cache`
  stays stale so the slider also shows the wrong value, project save likewise loses the param.
  User believes the edit was reverted; it was not.
- **Fix direction:** track per-instance `supports_state`; when unsupported, either (a) snapshot all
  param values (`list_params`) into the history step’s config side-channel and replay via
  `SetParam` on undo/redo + invalidate cache, or (b) don’t record a step and warn “this plug-in
  doesn’t save state; parameter edits can’t be undone/saved”. Proof: unit test with a fake/instrument
  whose `save_state` returns empty asserting undo restores value (option a) or records nothing (b).

#### P1 — Plug-in GUI-window edits bypass history entirely

- **Where:** `crates/daw-ui/src/clap_sync.rs:49-119` (`take_state_dirty` → snapshot blobs into
  project + `update_dirty_state`, no `record_snapshot`, no redo clear); redo side
  `crates/daw-ui/src/main.rs:895-905` (no pre-redo snapshot, unlike undo `:883`).
- **Confidence:** Verified.
- **Reachable path:** open a plug-in’s own editor window, turn a knob (plug-in calls `mark_dirty`
  or params-applied fires, `clap_host.rs:594-597,895-901`), then Ctrl+Z / Edit ▸ History.
- **Impact:** The tweak has no undo step of its own. Ctrl+Z undoes the previous *unrelated* edit
  (tweak is captured into that step’s redo entry, so it is recoverable only by redoing that step);
  History labels misattribute the blob diff to that step (`history.rs:289`); a subsequent redo
  overwrites the tweak in the engine (preserved only in the pushed undo entry). Same silent-capture
  occurs on save (`project_files.rs:276`) and engine restart (`main.rs:620`).
- **Fix direction:** in `service_clap_instances`, when a *pre-existing* recorded state differs from
  the newly snapshotted blobs and no param gesture is active, push a discrete step (snapshot before
  writing blobs; clear redo) — or explicitly coalesce GUI tweaks into a gesture while the editor
  window is interacted with. Mirror the snapshot in `perform_redo`/`jump_history(+)`.
  Proof: headless test driving `snapshot_clap_states_into_project` with a changed blob asserting
  `undo_len` increments by 1 and redo clears; GUI-knob manual scenario.

#### P1 — Key-repeat floods undo history (sliders + piano nudges)

- **Where:** `crates/daw-ui/src/theme.rs:2148-2171` (focused Slider: `consume_key` arrows, no
  repeat filter — egui 0.38 documents `consume_key` “Includes key-repeat events”,
  `input_state/mod.rs:735`); consumers via `track_continuous_undo` (`mixer.rs:97-107`),
  `track_slider_undo` (`main.rs:2717-2729`, text-focus guard doesn’t cover slider focus),
  CLAP editor (`clap_ui.rs:653-663,727-732`); piano nudge `crates/daw-ui/src/piano_roll.rs:900`
  (`consume_key` at `:900`, discrete at `:935`).
- **Confidence:** Verified mechanism (egui source read locally); step counts not runtime-measured.
- **Reachable path:** click a fader/slider (focus retained), hold ←/→; or select notes in piano
  roll and hold an arrow. Contrast timeline (correct): `key_pressed_once` requires `repeat:false`
  (`main.rs:2663-2671`), and there is a regression test `held_delete_repeat_removes_only_one_clip`.
- **Impact:** One hold = dozens of discrete steps (each repeat frame records; CLAP editor also
  re-snapshots plug-in state each time), evicting real edits from the 100-entry stack
  (`history.rs:150-155`) and making “undo the tempo change” unreachable after a 3-second hold.
- **Fix direction:** gate arrow stepping/nudging on `!repeat` like `key_pressed_once`, or treat
  focused-slider arrow holds as a gesture (begin on first `changed` while focused, end on
  blur/release). Proof: egui-frame test feeding two `repeat:true` ArrowRight events asserting
  `undo_len` grows by ≤1 (model after `held_delete_repeat…` test); same for piano nudge and one
  mixer slider.

#### P1 — Crafted clipboard paste can resize a clip with no undo step (and overflow-panic in debug)

- **Where:** `crates/daw-ui/src/clipboard.rs:52-55` (decode = header + raw JSON, no validation),
  `:348-375` (`saturating_add` end, then `end.div_ceil(bar) * bar` with plain `*` at `:356`,
  resize **before** `checked_add` filtering at `:364`); caller early-return
  `crates/daw-ui/src/piano_roll.rs:1440-1443` (empty ids ⇒ no discrete/sequence flags).
- **Confidence:** Verified (code arithmetic).
- **Reachable path:** Ctrl+V any text starting `OverDAW clipboard v2\n` + JSON `Notes` with huge
  `start_tick` (attacker-crafted or a hostile app overwriting the clipboard; normal in-app copies
  cannot produce it). Paste clips analog: unsanitized clip pushed directly (`clipboard.rs:224`).
- **Impact:** Debug: `*` overflow panic crashes the UI thread. Release: wrap-around bar length
  shrinks/extends the clip, all notes then fail `checked_add`, caller records **no undo step and
  no engine sync** — silent, unrecoverable clip corruption (the resize is in no snapshot diff gate
  because flags were never set).
- **Fix direction:** validate on decode (sanitize like `Project::sanitized`: clamp ticks/durations,
  drop out-of-range notes), use `saturating_mul`, compute placement with `checked_add` **before**
  resizing, and only resize when ≥1 note will be placed. Proof: clipboard unit tests with
  `u64::MAX` ticks asserting no panic, clip length unchanged, no undo entry.

#### P2 — Saving mid-gesture can strand the history gesture snapshot

- **Where:** `crates/daw-ui/src/project_files.rs:308` (`gesture_in_progress = false` in
  `finish_save`, no `history.end_gesture`); flag lifecycle `main.rs:2734-2767`; Ctrl+S path
  `keyboard_input.rs:56-58,137-139` (runs before editors in that frame).
- **Confidence:** Likely (needs Ctrl+S batched into the pointer-release frame of a drag).
- **Reachable path:** drag a slider/fader, release it in the same egui frame that Ctrl+S is processed.
- **Impact:** `commit_frame_undo` sees `ended_gesture=false`, so `history.gesture_start` stays
  stale forever (until next undo/clear). The *next* gesture’s `begin_gesture` is ignored
  (`history.rs:76-79`) and its `end_gesture` pushes the stale pre-first-drag snapshot: one undo
  silently reverts two gestures, mislabeled.
- **Fix direction:** in `finish_save`, call `history.end_gesture(&project)` (and only then clear the
  app flag) or re-derive the flag from history state; audit other flag resets (`main.rs:886,898,923`
  are safe — `history.undo/redo` clears `gesture_start`). Proof: unit test around
  `commit_frame_undo` simulating flag cleared mid-gesture (pattern exists at `main.rs:2988`).

#### P2 — Recording start auto-arm/disarm bypasses history and dirty tracking

- **Where:** `crates/daw-ui/src/recording.rs:294-329` (direct `track.armed =` at `:297,310,325`);
  callers set no discrete flag: `main.rs:1901`, `command_palette.rs:141`, capture `main.rs:445`.
  (Contrast explicit arm buttons, inventory #19, which are undoable.)
- **Confidence:** Verified.
- **Reachable path:** press Record with nothing armed (active track auto-armed), abort count-in,
  close the app. Or select a return/frozen track and press Record (silently disarmed).
- **Impact:** `armed` changes with no undo step, no redo clear, and `is_dirty` not recomputed
  (frame commit sees no discrete/gesture), so the close guard can miss a genuinely dirty project;
  the arm change is then lost on reopen without any prompt. Next recorded edit’s snapshot silently
  absorbs the arm change (same bundling as P1-2).
- **Fix direction:** make `start_recording` return whether it changed `armed` and have callers
  record/`frame_discrete_edited` (or record inside `start_recording` when called outside a frame);
  always `update_dirty_state` after auto-arm. Proof: test `start_recording` with no armed track
  asserting one undo step + dirty.

#### P2 — Automation has no Touch/Write: Read lanes silently override manual edits

- **Where:** no write mode exists (`model.rs:679-690` binary `enabled`); fader edits while Read
  change only fallback (`mixer.rs:544-628`, `track_inspector.rs:209-310`, honestly tooltip’d);
  CLAP param edits while lane is Read queue `SetParam` then engine forgets sent-cache so lane
  re-wins (`graph.rs:1455-1466`, comment “the lane wins again”); CLAP editor gives no Read warning
  on the slider (`clap_ui.rs:595-663` only annotates the automate button).
- **Confidence:** Verified (design as coded).
- **Reachable path:** playback with a cutoff lane in Read; drag Cutoff in Parameters… (or ride the
  GUI knob). Value snaps back within ~a chunk; during stop it appears to “work” then jumps on play.
- **Impact:** Lost/illusory edits; undoing the param drag (P1-1 machinery) also appears broken
  because the lane immediately re-applies. Users cannot capture a performance into the lane at all.
- **Fix direction:** minimum viable honesty: while a param/volume/pan lane is Read-active, disable
  or badge the manual control (“automated — switch lane Off”, mirroring mixer tooltips) in the CLAP
  editor; proper fix is Touch/Write modes writing points at playhead during playback (thinned,
  one gesture per take). Proof: engine test that hand-set param is overridden next chunk (exists
  implicitly `graph.rs:2214`), plus UI test that editor slider is disabled/badged when lane active.

#### P2 — Undo/redo during an active recording session is unguarded

- **Where:** `main.rs:881-936` (no recording check); session consumption
  `recording.rs:401-476` (MIDI `add_clip` may fail) and `:690-698` (audio take: WAV already
  written at `:673`, `add_audio_clip` failure returns `false` with no status).
- **Confidence:** Likely (code-verified failure branch; needs undo-to-state where target track is
  frozen/return/deleted mid-take — e.g. undoing an unfreeze or track-delete, then finishing).
- **Reachable path:** record a take, press Ctrl+Z (or History-jump) to a state where the target
  track is frozen/absent, stop recording.
- **Impact:** Take is silently dropped (MIDI: notes lost; audio: orphan WAV on disk, no message,
  clip never appears). Also seek is guarded during recording (`main.rs:2167`) but undo is not —
  inconsistent.
- **Fix direction:** block undo/redo/history-jump while `recording.session.is_some()` (with status),
  mirroring seek/delete guards; and surface `add_clip/add_audio_clip` failure in finish paths.
  Proof: unit test undo during session asserting session/project unchanged + status.

#### P3-1 — Clicking a CLAP param slider without moving creates a phantom undo step (and clears redo)

- **Where:** `crates/daw-ui/src/clap_ui.rs:727-732` (records on `param_held` alone).
- **Confidence:** Verified. **Impact:** press+release with no value change pushes a duplicate-of-current
  snapshot (label “Edit Project”), clears redo; user must undo twice to reach the real previous edit.
  Fix: only record when `edited_params` non-empty that frame or blob actually differs after snapshot;
  proof: frame test press/release asserting `undo_len` unchanged. (Checkbox path unaffected.)

#### P3-2 — Tap-tempo records one step per tap

- **Where:** `transport.rs:554-565`. **Confidence:** Verified.
  **Impact:** a 4-tap tempo set = up to 3–4 undo steps (each fires `discrete_edited`), label
  “Change Tempo” ×N; undoing once lands on an intermediate tap value. Fix: coalesce taps within
  ~2 s into one manual step (record pre-tap-sequence BPM on first effective tap). Proof: transport
  test with synthetic tap times asserting single step after sequence.

#### P3-3 — (grouped with P2-3 evidence) Automation stale-Read + positional lane view after undo

- **Where:** clear/delete-last-point `timeline.rs:3707,3842,3872` (never clears `enabled`);
  view state `timeline.rs:49-54,3623-3626`; creation `clap_ui.rs:703-705`.
- **Confidence:** Verified. **Impact:** chip shows Read with zero points; after undo of a chain
  move/lane creation the lane pane can silently show a different parameter (in-range index).
  Fix: clearing points also `enabled=false` (or render chip from `is_active()`), and store the
  viewed lane by `(slot,param_id)` instead of index, resolving on draw. Proof: lane UI test
  (extend `timeline.rs:5423` test) asserting chip state after clear + after undo of lane creation.

#### P3-4 — Clipboard edges: empty-paste status, no track/automation clipboard

- **Where:** `timeline.rs:3159-3165` (status from `pasted` even when empty; `clips_label` of []
  ⇒ “0 clips”); variants `clipboard.rs:34-39`.
- **Confidence:** Verified. **Impact:** misleading “Pasted 0 clips” (all tracks frozen/return);
  feature gap: tracks/automation cannot be copied between tracks/projects (only in-place
  duplicate). Fix: status-error when `pasted.is_empty()`; optionally `ClipboardItem::Track(Track)`
  reusing `duplicate_track`’s fresh-id logic. Proof: extend `clipboard.rs` tests (all-frozen paste).

#### P3-5 — History labels misattribute multi-change and silent-blob steps

- **Where:** `history.rs:160-296` (project label trumps track changes `:195-197`; marker label
  trumps all `:168-171`; clip-count trumps note edits `:220-222`; blob-only diff ⇒ “Plug-in:” `:289`).
- **Confidence:** Verified by reading `describe_change`. **Impact:** Edit ▸ History / toolbar tips
  (`main.rs:1611-1640`) show the wrong name whenever a step bundles changes (e.g. GUI tweak absorbed
  into a volume step reads “Plug-in:” or vice versa; BPM+retime reads only “Change Tempo” — the
  latter is arguably right). Fix: join top-2 labels (“Change Tempo + Clip Gain”) and treat
  blob-only diffs explicitly. Proof: extend `history_labels_describe_each_step_in_order` test.

#### P3-6 — Command-palette parity/completeness gaps (actions themselves are correctly wired)

- **Where:** `command_palette.rs:16-47,120-240`; dead shortcut `mixer.rs:318` (labelled
  Ctrl+Shift+D, handler only in timeline `timeline.rs:2636-2644` — in Mixer tab the key does
  nothing; palette action itself works in both tabs via `duplicate_track`).
- **Confidence:** Verified (grep: no `Key::D` consume in `mixer.rs`/`keyboard_input.rs`).
  **Impact:** advertised shortcut dead in the Mixer view; palette also cannot delete/cut/paste,
  duplicate clips, freeze, or process clips (direct UI can) — and “Record MIDI” actually records
  audio when Record-Audio mode is on (`recording.rs:330`). Fix: add Mixer-tab Ctrl+Shift+D handler
  (or drop the label), rename palette item dynamically, consider palette entries for
  delete/duplicate-clip. Proof: mixer frame test with Ctrl+Shift+D event.

#### P3-7 — Status-bar Undo button doesn’t suppress frame-undo commit

- **Where:** `status_bar.rs:132-137` vs menubar/toolbar paths setting `skip_frame_undo=true`
  (`main.rs:1508,1520,1629,1651`); status bar draws at `main.rs:1920`, before commit at `:2481`.
- **Confidence:** Likely (needs a discrete edit batched in the same frame as the status-bar click).
  **Impact:** `commit_frame_undo` could record the pre-undo `frame_before`, clearing the redo just
  created by that undo. Fix: return a flag from `draw_status_bar` (or set a `skip` field) like other
  undo entry points. Proof: frame test clicking status Undo + simultaneous discrete edit asserting
  redo survives.

#### P3-8 — `record_snapshot` duplicate-suppression doesn’t clear redo (Unknown reachability)

- **Where:** `history.rs:66-73` (early return before `redo_stack.clear()`).
- **Confidence:** Unknown — no normal discrete path found that records a `before` equal to stack top
  while redo is pending (frame commit diff-gates first); the CLAP press path (P3-1) is the closest
  candidate. Listed for completeness; fix is one line (clear redo even on duplicate) if intended —
  but verify semantics first: a truly duplicate record means “no new edit”, and clearing redo would
  then be wrong if the edit was a no-op. Proof/teardown: add a history unit test for
  undo→record-same-before→redo behavior documenting the chosen semantics.

### Checked OK (evidence)

- **One drag = one step** for timeline move/trim (preview-then-apply), fades, piano
  create/move/resize/erase-sweep/velocity, automation point drag/bend, tempo-lane drag,
  marker drag, loop drags, all mixer/inspector/transport sliders (pointer drags). Release-frame
  double-record guarded (`main.rs:2743-2753`, test `:2988` passes).
- **Key-repeat immunity** where editors use `key_pressed_once`: delete, marker-M, quantize-Q,
  timeline Alt+arrow clip moves (no repeat; test `held_delete_repeat_removes_only_one_clip` passes).
- **Undo restores engine, not just model:** full sync on undo/redo (`main.rs:795-868`): tracks,
  routing, tempo map, time sig, loop, master fx, sequence (incl. automation lanes, sent-cache
  forgotten `graph.rs:1395`), audio schedule, CLAP mounts/`load_state`/bypass + `param_cache`
  invalidation (`clap_sync.rs:296-298`). Freeze/bounce undo has a passing test (`track_render.rs:292`).
- **Redo-stack discipline:** new recorded edits clear redo (discrete, gesture-end, manual sites);
  silent snapshots that *shouldn’t* clear redo (CLAP capture) are the P1-2 exception, not the norm.
- **Clipboard hygiene:** fresh ids on paste (notes+clips, trimmed halves linked), return/frozen
  retargeting tested (`clipboard.rs:470`), shape-preserving group paste/duplicate/move tested
  (`:491`), foreign-text rejection tested (`:405`); copy is history-neutral.
- **Automation link integrity:** param lanes follow plug-ins on remove/move/replace and drop on
  instrument swap; sanitized on load (`model.rs:1120-1141`, test `:3011` passes); undo of lane
  edits resyncs sequence same-frame.
- **Project replace:** history cleared, gesture cleared, timeline/mixer/cache/media-session/clip
  process state reset, engine fully resynced (`project_files.rs:232-265`) — no stale undo across projects.
- **Async apply guards:** clip-process/track-render/media polls re-validate the target
  (clip equality `clip_process.rs:199`, track+tempo equality `track_render.rs:157` — tweaks during
  render correctly abort), import-MIDI rolls back fully on zero tracks.
- **CoW snapshots:** `Shared<Track>` keeps 100-entry history cheap for untouched tracks
  (`shared.rs`, test `model.rs:3157`); mixer pan edits a copy to avoid unsharing on draw
  (`mixer.rs:422`).

### Not checked

- Runtime/ear verification: no DAW launched — slider-arrow repeat *counts*, CLAP GUI knob
  `mark_dirty` frequency per plug-in, and automation override audibility during playback are
  code-inferred (P1-3 mechanism is egui-source-verified, counts are not measured).
- `daw-engine`/`daw-plugins` internals beyond automation/state surfaces (graph dispatch,
  sequencer chasing, export) — other lenses own those; only their undo-relevant contracts were read.
- Theme.widget internals beyond `Slider` (`theme.rs:2115-2224`) and `param`/`param_with_reset`
  callers were verified at call sites via `track_slider_undo`; DragValue internal keyboard-repeat
  behavior inside egui was not source-checked (P3-1-adjacent note-editor typing grouping = Unknown).
- Feature-gated/platform code (ASIO/JACK/PipeWire paths in `audio_settings`/`host`) beyond the
  shared `start_audio_device` snapshot point.
- Perf of per-frame `frame_before` clones / `undo_labels` diffing — noted only where it interacts
  with correctness (history eviction).

### Tests to add (per bypass/gap above)

| Finding | Test |
|---|---|
| P1-1 stateless CLAP undo | daw-ui test: press/drag param on instance with empty `save_state` ⇒ undo restores (or records nothing + warns, per chosen fix) |
| P1-2 GUI tweak bypass | `clap_sync` test: mutate blob via `snapshot_clap_states_into_project` ⇒ exactly 1 new undo step, redo cleared; redo snapshots pre-state |
| P1-3 key-repeat flood | egui frame tests (theme Slider arrow, piano nudge, CLAP slider): second `repeat:true` event grows `undo_len` by 0 |
| P1-4 crafted clipboard | `clipboard.rs` tests: `u64::MAX` note ticks ⇒ no panic, clip length unchanged, no undo entry; unsanitized clip sanitized on paste |
| P2-1 save-mid-gesture | `main.rs` commit test: clear app gesture flag mid-gesture (save simulation) ⇒ next gesture still one correct step |
| P2-2 auto-arm | recording test: `start_recording` with none armed ⇒ armed change is one undo step and `is_dirty` true |
| P2-3 Read override honesty | UI test: CLAP editor slider disabled/badged when its lane is Read-active; (full Touch/Write later: playback-write integration test in `graph.rs` style) |
| P2-4 undo during recording | DawApp test: session active + `perform_undo` ⇒ refused/status, session intact |
| P3-1 phantom CLAP step | `clap_ui` frame test: press+release slider, no change ⇒ `undo_len` unchanged, redo preserved |
| P3-2 tap tempo | `transport.rs` test: 4 taps ⇒ 1 undo step to pre-tap BPM |
| P3-3 automation stale/index | extend `timeline.rs:5423` lane test: clear-points ⇒ chip Off; undo lane creation ⇒ view resolves by (slot,param_id) |
| P3-4 clipboard edges | `clipboard.rs` test: paste with all tracks frozen ⇒ empty result + caller status is error, no step |
| P3-5 labels | `history.rs` test: bundled step label names both changes; blob-only step labeled as plug-in state |
| P3-6 palette/mixer shortcut | mixer frame test: Ctrl+Shift+D in Mixer tab duplicates selected track |
| P3-7 status-bar undo | frame test: status-bar Undo + same-frame discrete edit ⇒ redo still available after |
| P3-8 duplicate-record/redo | `history.rs` unit test pinning chosen semantics for undo→record-duplicate→redo |

*End of audit 08. Counts: P0=0, P1=4, P2=4, P3=8. Inventory rows: 98. Files read: 60 `.rs` (23 deep / 37 skim) + 6 `Cargo.toml` + 3 reference docs.*

## Agent 09 — Architecture, build, CI, tests

- **Mode / scope:** subagent 09/10, lens = checklists Phase 1+2 (crate map vs reality,
  dependency direction, god-files with proven mechanisms, build/test/CI health,
  feature matrix, test counts/gaps, dead code/unused deps, `scripts/`+`plugins/`,
  cross-crate duplication). Read-only except this file; `cargo` writes to `target/` only.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0`
  ("Review fixes: contain status pill width, viewport-based dialog scroll heights").
  `git status --porcelain -u` at start and end: no tracked modifications; only untracked
  `.opencode/skills/daw-deep-analysis/**` (SKILL.md + 3 references + metrics.ps1) and
  root `DEEP_ANALYSIS-2026-12-08*.md` (3 files, pre-existing, not trusted/overwritten).
  Plus this report under `audit/2026-12-08/` (created by this audit).
- **Toolchain actually used:** `cargo`/`rustc` are **not on the default PATH** in this
  shell (first attempt: `cargo: command not found`, exit 127). All green runs below used
  `export PATH="$HOME/.cargo/bin:$PATH"` → `cargo 1.100.1 (3acc79c0c 2026-11-05)`,
  `rustc 1.100.1 (20ddd0171 2026-11-25)`. No `rust-toolchain.*` file pins this — see F‑P2‑4.

### Files read (count honestly)

- **60/60 `.rs` under `crates/*/src` skimmed** (the brief said 56; reality is 60:
  daw-core 10, daw-engine 14, daw-ui 26, daw-plugins 9, overdaw-clap 1; 47,419 lines total).
  Skim = module doc + pub surface + test/lock/unwrap counts per file via script, then
  targeted deep reads where this lens needs them.
- **Deep-read:** all 6 Cargo manifests (root + 5 crates), `crates/daw-core/src/lib.rs`,
  `crates/daw-engine/src/lib.rs`, `crates/daw-plugins/src/lib.rs` (head+tests),
  `crates/overdaw-clap/src/lib.rs` (whole, 6 lines), `.github/workflows/ci.yml` (whole),
  `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`,
  all 3 `scripts/*`, `plugins/README.md`, `plugins/free-clap-plugins.json` (17 entries, parsed),
  and mechanism sections of the god-files (`timeline.rs`, `piano_roll.rs`, `graph.rs`,
  `model.rs`, `main.rs`, `clap_host.rs`, `theme.rs`) plus every duplication pair cited below.
- **Not** deep-read line-by-line: the other ~45 mid-size `.rs` files (skim + grep evidence only).

### Executive summary (≤10 lines)

Build health is genuinely green as far as it goes: fmt, clippy `-D warnings`, and all
215 runnable workspace tests pass, and every non-default feature at least
`cargo check`s on Linux. The risk is what is *not* exercised: CI never compiles a
feature, a release/cdylib, or a pinned toolchain, and 8 high-risk files have zero tests.
Architecture is directionally clean (acyclic, daw-core has no driver/UI deps) but
encapsulation is nominal — daw-engine publishes every module and daw-ui reaches into
`clap_host` internals at 16 sites, while `DawApp` is a god-struct mutated from 13 files.
The one concrete audio-safety duplication is `sanitize_sample`: decode clamps ±16,
CLAP output does not clamp at all. Fix that first, then close the CI/test blind spots.

### Crate / dependency diagram — as-is vs intended

Intended (architecture-map.md:8-14, `daw-core/src/lib.rs:4-6`): core pure →
engine → ui; plugins leaf used by engine and by the overdaw-clap shim only.

As-is (verified from the 6 manifests + `cargo metadata --no-deps`, exit 0; actual imports grepped):

```
daw-ui ──► daw-engine ──► daw-core        (serde, serde_json[tests+model], midly, tempfile, same-file)
  │            │  ▲
  │            │  └──── daw-plugins (leaf: clack-plugin/ext only)   engine loads builtins:
  │            │        clap_host.rs:275,283-292 (OverDawEntry, DELAY_ID/REVERB_ID, fully_wet_state)
  ├──► daw-core (direct: model/time/command/file_io)
  └──► eframe/egui, rtrb, rfd, tempfile, serde[_json]
overdaw-clap ──► daw-plugins (+ clack-plugin)   [cdylib, 6-line shim: lib.rs:6 export macro]
daw-plugins ──► (nothing internal)  daw-core ──► (nothing internal)
```

Deviations from intended, with evidence:

1. **daw-engine publishes everything.** `crates/daw-engine/src/lib.rs:5-16` declares
   `pub mod audio_edit/audio_file/audio_input/clap_host/export/fx/graph/host/metronome/
   midi_in/sequencer/synth` (only `tempo_clip` is private, re-exported at :45). The curated
   root re-exports (:19-45) are therefore optional, and daw-ui uses the long path
   `daw_engine::clap_host::…` at **16 sites** (`engine_commands.rs:4,193`,
   `plugin_worker.rs:96,190,202`, `clap_sync.rs:9`, `clap_ui.rs:10,47,219,363`,
   `main.rs:401,772`, `project_files.rs:1126,1170`, `track_inspector.rs:4,355`,
   `recording.rs:10`) for symbols never re-exported at the root
   (`ClapTrackCommand`, `ClapPluginRole`, `LoadedClapPlugin`, `builtin_clap_plugins`,
   `is_builtin_bundle`, `BUILTIN_BUNDLE_PATH`, `builtin_return_effect`,
   `scan_clap_plugins_in`, `clap_bundle_paths`, `ClapPluginGarbage`).
   Renaming any `clap_host` internal breaks the UI; there is no API boundary to defend.
2. **daw-core is driver/UI-free but not dependency-pure.** `crates/daw-core/Cargo.toml`
   pulls `serde, serde_json, midly, tempfile, same-file`; `cargo tree -p daw-core` shows
   `midly → rayon → crossbeam-*` transitively. The `lib.rs:4-6` claim ("zero audio-driver
   or UI dependencies") is literally true — imports in core are only
   `std/core/serde/serde_json/midly/tempfile/same_file` (grepped) — but `file_io.rs:9,20,51`
   drags filesystem deps into every core consumer, and consumers reach it as
   `daw_core::file_io::{AtomicFile,write_atomically,paths_refer_to_same_file}`
   (`daw-engine/src/export.rs:6`, `daw-ui/src/plugin_worker.rs:228`,
   `daw-ui/src/app_settings.rs:123`, `daw-ui/src/project_files.rs:4`) because
   `file_io` is a `pub mod` (`daw-core/src/lib.rs:9`) with no root re-export.
3. **engine → plugins coupling is by design but one-way-hard:** daw-engine cannot be
   embedded/used without the built-in plugin crate (normal dep, `clap_host.rs:275` loads
   `daw_plugins::OverDawEntry` in-process). No cycle (plugins depends on nothing internal);
   flagged as coupling, not a violation. daw-ui correctly does **not** depend on
   daw-plugins directly — checked OK.
4. No dependency cycles, no ui→plugins, no core→engine/ui, no plugins→engine/core
   (manifests + import grep). DAG as intended in direction; only the *surface* is wider
   than intended (points 1-2).

### Build / test results (exact commands, exit, scope/duration)

All runs with `PATH="$HOME/.cargo/bin:$PATH"`, cwd `/home/haydend/over_daw`, tracked tree
unchanged. Durations are incremental/cache-warm (`target/` pre-populated; other audits ran
concurrently — one run printed "Blocking waiting for file lock on package cache"), so
treat durations as lower bounds; exit codes and test execution are real (cargo fingerprint
validates sources).

| # | Command (exact) | Exit | Duration / scope | Tail evidence |
|---|---|---|---|---|
| 1 | `cargo fmt --all -- --check` | **0** | 0.39s, whole workspace | (no diff output) |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | **0** | 0.26s (cached) | `Finished dev profile … in 0.23s` |
| 3 | `cargo test --workspace` | **0** | 1.27s wall; test exec: core 0.05s, engine 0.46s, plugins 0.27s, ui 0.16s | core 56 passed; engine 80 passed **1 ignored**; plugins 12 passed; ui 67 passed; overdaw-clap 0; doc-tests 0×3 suites |
| 4 | `cargo check -p daw-engine --features realtime` (and separately `realtime-dbus`, `jack`, `pipewire`, `asio`) | **0 each** | 0.34–0.77s each | `Finished dev profile` each time |
| 5 | `cargo check -p daw-engine --all-features` | **0** | 0.40s | `Finished … in 0.40s` |
| 6 | `cargo check -p daw-ui --all-features` | **0** | 1.70s | checked cpal/daw-engine/daw-ui |
| 7 | `cargo clippy -p daw-engine --all-features --all-targets -- -D warnings` | **0** | 0.99s | `Finished … in 0.99s` |
| 8 | `cargo build -p overdaw-clap` | **0** | 0.43s | produced `target/debug/liboverdaw_clap.so` (12M) |
| 9 | `cargo tree -d`; `cargo tree -p daw-core`; `cargo metadata --no-deps --format-version 1` | **0** | — | duplicate-version tree (bitflags 1.3.2+2.13.2, rustix, calloop — all transitive, none workspace-direct); metadata: 5 members, `rust_version=None` for every package |
| 10 | `sh -n scripts/build-overdaw-clap.sh` | **0** | — | syntax OK |
| 11 | `python3 -m json.tool plugins/free-clap-plugins.json` | **0** | — | valid JSON, 17 plugin entries |
| 12 | `pwsh -NoProfile -File scripts/install-free-clap-plugins.ps1 -List` (Linux pwsh) | **1** | — | fails at :34 `Join-Path $env:LOCALAPPDATA … cannot bind … null` — script is Windows-only by design (README), **not** counted as a product failure; Windows behaviour Not checked |

First-ever attempt without the PATH fix: exit 127 (`cargo: command not found`) — environment
note only, not a repo finding. **No check above was claimed without running it.** Release
profile, MSRV/older toolchain, macOS, Windows linking, and real-device tests were not run
(see Not checked).

#### vs `.github/workflows/ci.yml`

CI (`.github/workflows/ci.yml:30-32`) runs exactly commands 1–3 above on
`ubuntu-latest` + `windows-latest`, stable floating toolchain (`dtolnay/rust-toolchain@stable`
with rustfmt+clippy components), Linux apt deps `libasound2-dev libudev-dev libxkbcommon-dev`,
`Swatinem/rust-cache@v2`. Local parity confirmed for the default feature set. Gaps vs local
reality are findings F‑P2‑4/F‑P2‑5 below: CI enables **no** features, builds no release/
cdylib, pins no toolchain/MSRV, and never runs `cargo test --doc` explicitly (workspace test
includes doc-tests, but there are 0 doc examples in the tree — grepped `` ``` ``: none).

### Test counts per crate/file

Counted with `grep -c '#\[test\]'` per file (216 total `#[test]` attrs; 215 run, 1 ignored).
No `tests/` integration-test dirs, no benches/examples anywhere (`find` verified).

| Crate | #[test] | Run result | Files with 0 tests (prod lines) |
|---|---|---|---|
| daw-core | **56** | 56 passed | `lib.rs` (43, re-exports only — benign) |
| daw-engine | **81** | 80 passed, 1 ignored (`audio_input.rs:465` "opens the default audio input device") | **`host.rs` (288)**, `lib.rs` (45, benign) |
| daw-plugins | **12** | 12 passed | `chorus.rs`(107) `delay.rs`(118) `drums.rs`(357) `keys.rs`(234) `reverb.rs`(172) — but all 6 kernels *are* covered indirectly from `lib.rs` tests (see below) |
| daw-ui | **67** | 67 passed | **`audio_settings.rs`(254) `capture.rs`(120) `clap_sync.rs`(308) `command_palette.rs`(242) `keyboard_input.rs`(339) `media.rs`(310) `midi_input.rs`(65) `plugin_worker.rs`(231) `status_bar.rs`(367) `tempo_lane.rs`(265) `track_inspector.rs`(674)** |
| overdaw-clap | **0** | 0 tests (build verified #8) | `lib.rs` (6, shim — benign) |
| **Total** | **216** | **215 passed, 0 failed, 1 ignored** | 19 files with zero `#[test]` |

Per-file counts (nonzero): core — `model.rs` 30, `time.rs` 8, `tempo.rs` 7, `history.rs` 3,
`command.rs` 2, `midi.rs` 2, `shared.rs` 2, `file_io.rs` 1, `intervals.rs` 1.
Engine — `graph.rs` 24, `export.rs` 10, `sequencer.rs` 9, `clap_host.rs` 8, `fx.rs` 7,
`audio_edit.rs` 6, `synth.rs` 4, `audio_file.rs` 4, `metronome.rs` 3, `audio_input.rs` 3,
`tempo_clip.rs` 2, `midi_in.rs` 1. Plugins — `lib.rs` 8, `dsp.rs` 2, `compressor.rs` 1,
`framework.rs` 1. UI — `timeline.rs` 18, `piano_roll.rs` 13, `theme.rs` 9, `clipboard.rs` 5,
`main.rs` 4, `transport.rs` 4, `mixer.rs` 3, `engine_commands.rs` 2, `project_files.rs` 2,
`recording.rs` 2, `app_settings.rs`/`clap_ui.rs`/`clip_edit.rs`/`clip_process.rs`/
`track_render.rs` 1 each.

High-risk gaps paired with the failure they would miss — see F‑P2‑3. Note daw-plugins
per-kernel files look uncovered but `daw-plugins/src/lib.rs` tests exercise every kernel
(chorus dry/wet :299, compressor gain :312, GM drums+no-alloc, fm_keys polyphony,
reverb+delay tail), so plugins coverage is adequate for kernels; the gap is engine/ui glue.

### Cross-crate duplication pairs (with drift evidence)

| # | Logic | Sites (path:line) | Same or drifted? |
|---|---|---|---|
| D1 | `sanitize_sample` (non-finite→0) | `daw-engine/src/audio_file.rs:226-233` vs `daw-engine/src/clap_host.rs:1665-1667` | **DRIFTED (verified):** decode clamps finite to ±16.0; CLAP output passes any finite value through unbounded. Same name, different contract → F‑P1‑1 |
| D2 | `db_to_gain`/`gain_to_db` | `daw-plugins/src/dsp.rs:6-13` vs `daw-ui/src/mixer.rs:1353-1366` (+ inline reimplementations `mixer.rs:1316,1481,1557`, `status_bar.rs:262`) | **DRIFTED semantics:** plugins: `gain.max(1e-9).log10()*20`, unclamped, no silence special-case (≈−180 dB floor). Mixer: clamps to −60…+3.5 dB, `db_to_gain(≤−60)=0.0`, `gain_to_db(0)=−60`. Different domains (plugin LEVEL param vs fader), but identical names invite the wrong reuse |
| D3 | smoothing coefficient `1−exp(−1/τ·sr)` | `daw-engine/src/fx.rs:560-563`, `daw-engine/src/synth.rs:517-520` (identical `compute_smooth_coeff`), `daw-engine/src/graph.rs:1570-1573` (`compute_gain_smooth_coeff`, τ hardcoded 0.01s), `daw-plugins/src/dsp.rs:28-30` (`smoothing_coefficient`) | Formula same; guard differs: engine `τ_samples.max(1.0)` vs plugins `seconds.max(1e-5)` before ×sr. Two identical copies in one crate is pure duplication |
| D4 | MIDI note → Hz | `daw-engine/src/synth.rs:67-68` (`midi_note_to_freq`, f64, u8) vs `daw-plugins/src/dsp.rs:16-17` (`midi_to_hz`, f32, fractional keys) | Same formula `440·2^((n−69)/12)`, different types — benign today; a tuning change (A4) must be made twice |
| D5 | volume/pan sanitize (clamp 0…1.5 / −1…1, non-finite→0.8/0.0) | `daw-core/src/model.rs:1024,1054-1061` (master non-finite→`default_master_volume()`=0.8 at :864) vs `daw-engine/src/graph.rs:1539-1553` (`sanitize_volume`/`sanitize_pan`) | Currently **consistent** (same ranges and 0.8 fallback — verified); duplicated literals `1.5`/`0.8` in two crates with no shared constant |
| D6 | clip source window `(offset_secs·rate, source_duration·rate)` | `daw-ui/src/clip_process.rs:79-84` vs `daw-engine/src/tempo_clip.rs:29-33` | Near-identical formula; UI alone does `offset_secs.max(0.0)` (:80), engine relies on float→usize saturation. A rounding/offset fix in one silently misses the other (reverse/normalize vs tempo-stretch paths) |
| D7 | Ctrl+wheel zoom around pointer | `daw-ui/src/piano_roll.rs:1209-1231` vs `daw-ui/src/timeline.rs:3001-3039` | **DRIFTED:** px/beat clamp `32.0…240.0` (piano) vs `0.01…160.0` (timeline); anchor stored as float offset (piano) vs rounded tick `left_tick.max(0).round() as u64` (timeline :3038). Same gesture, different limits/rounding per editor |
| D8 | count-in beats remaining | `daw-engine/src/metronome.rs:113-118` (`count_in_beats_left`, sample-based) vs `daw-ui/src/recording.rs:140-167` (UI clock fallback `bpm_at_tick(start_tick)`) | Documented fallback (:149-151 "Prefer the engine's count…"), but fallback uses only the start-tick BPM — a tempo change during count-in is invisible to the UI flash/count until engine telemetry arrives (`recording.rs:176-188` repeats the same beat_secs formula) |
| D9 | tick↔sample wrappers | `daw-core/src/time.rs:201,216` (free fns) → `daw-core/src/tempo.rs:174,185,199` (methods delegate) → `daw-engine/src/sequencer.rs:22-24` **and** `:530-532` (two identical `tick_to_sample` wrappers on `AudioRenderContext` and `Sequencer`) | Delegation chain is clean/single-source in core (checked OK); the duplicated sequencer wrapper pair is cosmetic duplication |
| D10 | BPM clamping | single source `daw-core/src/time.rs:176-181` `clamp_bpm`, used at every entry (`model.rs:1010,1561`, `tempo.rs:28,96`, `midi.rs:94,191`, `sequencer.rs:127`); UI only references imported `MIN_BPM/MAX_BPM` (`transport.rs:532`, `tempo_lane.rs:42,106,201`) | **Checked OK — no duplication.** This is the pattern D1–D8 should follow |
| D11 | automation `value_at` | `daw-core/src/command.rs:93-99` (`ParamAutomation::value_at`) and `daw-core/src/model.rs:695-698` (`AutomationLane::value_at`) both delegate to `automation_value` | Checked OK (wrappers, not copies) |

### Findings (P0 → P3)

Severity per template: P0 data-loss/crash/RT violation · P1 wrong audio/timing/behaviour ·
P2 confusing UX/perf cliff/untested risky area · P3 polish/tech-debt.

#### P1 — Unify `sanitize_sample`: CLAP output is unbounded while decoded audio is clamped ±16

- **Where:** `crates/daw-engine/src/audio_file.rs:226-233` (`clamp(-16.0, 16.0)`, non-finite→0)
  vs `crates/daw-engine/src/clap_host.rs:1665-1667` (non-finite→0 only), used at
  `clap_host.rs:1555,1561-1562`.
- **Confidence:** Verified (code read, both sites) for the divergence; Likely for audible impact.
- **Reachable path:** scan+load any third-party CLAP effect/instrument (core feature,
  `clap_ui.rs` rack) whose `process()` emits large finite samples → `process_block`
  (`clap_host.rs:1455`) passes them into the track graph; only the master stage soft-clips
  (`graph.rs:1089-1090`, and that is bypassable via `disable_output_soft_clip` :983 for
  export). Feedback delay/reverb lines downstream store the unbounded values before any clip.
- **Impact:** a misbehaving/buggy plugin can poison tails with huge finite energy
  (clicks, stuck feedback) that the decode path would have bounded at ±16; the two paths
  disagree on what "sanitized" means, so fixing one (a past bug class in checklist §6
  "single NaN must not poison lines") does not fix the other.
- **Fix direction:** one shared helper (e.g. in `daw-engine/src/fx.rs` or `daw_core::command`)
  with one contract, called from both sites; add a test feeding `1e30`/`±inf` through a test
  CLAP effect (pattern exists: `clap_host.rs:2497-2534` test FX) asserting bounded output.
  Proof: `cargo test -p daw-engine sanitize` style test + existing 24 graph tests still pass.

#### P2 — daw-engine has no API boundary: every module is `pub`, daw-ui bypasses its own re-exports

- **Where:** `crates/daw-engine/src/lib.rs:5-16` (all `pub mod`), curated re-exports :19-45;
  16 `daw_engine::clap_host::` sites in daw-ui listed in the diagram section above.
- **Confidence:** Verified (manifests + grep).
- **Reachable path:** any future engine refactor (rename/split `clap_host.rs`, hide
  `LoadedClapPlugin`) breaks daw-ui in 6 files; conversely several root re-exports are
  unused by the only consumer — `StereoDelay/StereoReverb/StereoSvfFilter`, `Sequencer`,
  `AudioRenderContext`, `NoteSink`, `MAX_VOICES`, `ClapAudioNode`, `ClapPluginRack`,
  `scan_clap_plugins`, `write_audio_buffer_wav`, `decode_audio_bytes`, `parse_midi_bytes`
  have **0 occurrences in daw-ui** (counted; several are used internally via `crate::`).
  They are public API surface with no in-workspace consumer defending them.
- **Impact:** encapsulation theatre — "must go through public APIs" (architecture-map.md:14)
  is unenforceable; dead public surface will rot or silently constrain refactors.
- **Fix direction:** make engine modules `pub(crate)` except the re-exported types; add the
  missing root re-exports (`ClapTrackCommand`, `ClapPluginRole`, `LoadedClapPlugin`,
  `builtin_*`, `is_builtin_bundle`, `scan_clap_plugins_in`, `clap_bundle_paths`,
  `ClapPluginGarbage`, `BUILTIN_BUNDLE_PATH`) so ui stops using long paths; delete or
  `#[doc(hidden)]` unused re-exports. Proof: `cargo check --workspace` + grep
  `daw_engine::clap_host` in daw-ui returns 0.

#### P2 — God-struct + scattered focus/Escape: `DawApp` mutated from 13 files, `EditorFocus` assigned inline ~30×

- **Where:** struct `crates/daw-ui/src/main.rs:162` (~60 fields); `impl DawApp` in
  `main.rs:258` plus clip_process:117, command_palette:49, recording:94, media:98,
  track_render:71, keyboard_input:8, clap_sync:15, audio_settings:10, clap_ui:63,
  project_files:187, status_bar:51, track_inspector:12. Focus enum `main.rs:64`;
  inline `*editor_focus = EditorFocus::Timeline` at `timeline.rs:397,448,464,808,888,1011,
  1272,1292,1342,1387,1428,2327,2334,2357,2438,3511,4263` and PianoRoll assignments at
  `piano_roll.rs:382,401,418,525,558,597,628,683,775,1166` (+ a `focus_piano_roll` helper
  at :2535 that most sites bypass). Escape handled independently at
  `keyboard_input.rs:68` (panic-all-notes), `main.rs:1230,1665`, `mixer.rs:358`,
  `timeline.rs:958,2780,2841` — there is no `route_escape` (grep: absent).
- **Confidence:** Verified for scatter; Likely for user impact (shortcut-to-wrong-pane bugs
  are exactly checklist §7's invariant list).
- **Reachable path:** `main.rs:1378` calls `handle_keyboard_input` **before** the editors
  draw (:2052 timeline, :2387 piano roll), and it uses non-consuming `key_pressed(Escape)`
  (:68) — so one Escape press is seen by the global handler *and* later by whichever
  rename/dialog checks it that frame. Renames are triplicated in timeline
  (track/clip/marker state fields `timeline.rs:269-274`, cancel checks :958/:2780/:2841).
  Adding a focus side-effect (e.g. releasing held QWERTY notes on focus loss) requires
  editing every inline assignment — the ones missed become the bug.
- **Impact:** wrong-pane Delete/typing, double-handled Escape, stale focus after
  New/Open (checklist §7 items) — each fix must be re-applied at N sites inside
  5650/3441-line files; piano_roll alone suppresses `too_many_arguments` at 9 fns
  (:278,1274,1429,1481,1927,1984,2262,2382,2583) passing the whole editor state around.
- **Fix direction:** single `set_editor_focus()` on DawApp used by all sites; central
  Escape routing consumed once per frame (innermost dialog → editor → transport);
  extract timeline rename flows into one helper. Proof: new tests pressing Escape during
  each rename/dialog asserting exactly one consumer acts; grep `EditorFocus::` assignments
  collapses to the setter + tests. (God-file note: size alone is not the finding —
  `timeline.rs` prod is ~4,449 lines before its test mod at :4450, `piano_roll.rs` ~2,826
  before :2827; the mechanism above is why size hurts here.)

#### P2 — Zero tests in high-risk files: host, clap_sync, plugin_worker, keyboard_input & friends

- **Where:** `daw-engine/src/host.rs` (288 lines, 0 tests), `daw-ui/src/clap_sync.rs` (308, 0),
  `daw-ui/src/plugin_worker.rs` (231, 0), `daw-ui/src/keyboard_input.rs` (339, 0),
  `daw-ui/src/audio_settings.rs` (254, 0), `daw-ui/src/tempo_lane.rs` (265, 0),
  `daw-ui/src/media.rs` (310, 0), `daw-ui/src/track_inspector.rs` (674, 0),
  `daw-ui/src/command_palette.rs` (242, 0), `daw-ui/src/status_bar.rs` (367, 0),
  `daw-ui/src/midi_input.rs` (65, 0), `daw-ui/capture.rs` (120, 0, dev-only — lower risk).
- **Confidence:** Verified (per-file `#[test]` counts; full table above).
- **Reachable path / missed failures, concretely:**
  - `host.rs` — CPAL host/device resolution (`resolve_host` :76, `list_output_devices` :86,
    `AudioHost::start` :149) incl. all feature backends: a wrong-default-device or
    panic-on-no-device regression ships silently; the only device test in the crate is
    `#[ignore]`d (`audio_input.rs:465`).
  - `plugin_worker.rs` — subprocess scan/export with timeouts (`SCAN_TIMEOUT` :25,
    `child()` watchdog :34-75): architecture-map invariant "watchdog starts at launch"
    has no test; a hang regression = frozen export dialog, exactly checklist §4.
  - `clap_sync.rs` — mount/save/retire plugin state into the project: stale-state or
    leaked-instance regression corrupts saved projects invisibly.
  - `keyboard_input.rs` — Escape panic-all (:68), QWERTY note on/off pairing (:84-117),
    octave clamp: a missed `key_released` pairing = stuck notes.
  - `tempo_lane.rs` — y↔BPM mapping across MIN/MAX (:42,:106): off-by-range drag writes
    wrong tempo points; `transport.rs` tap-tempo *is* tested (:1164) but the lane is not.
  - `media.rs` — async decode/tempo-clip preparation queue (`MediaLoader`): race yields
    wrong/stale clip audio with no test to catch it.
- **Fix direction:** pure-function extraction + unit tests first (worker timeout with a
  fake child, keyboard pairing with synthetic input events — patterns already used in
  `timeline.rs` tests :4450+ and `engine_commands.rs` tests), device tests stay
  `#[ignore]` but get a CI-adjacent `cargo test -- --ignored` smoke job on a runner with a
  dummy device. Proof: per-file `#[test]` counts >0 for the 7 files above.

#### P2 — CI proves only the default configuration: no features, no release/cdylib, no pinned toolchain

- **Where:** `.github/workflows/ci.yml:30-32` (only `fmt`/`clippy -D warnings`/`test`,
  default features); features defined `daw-engine/Cargo.toml:9-14`, forwarded `daw-ui/Cargo.toml:17-22`;
  no `rust-toolchain.toml`, no `rust-version` in any manifest (`cargo metadata`: all `None`).
- **Confidence:** Verified for CI contents; Verified (locally) that the features are *not*
  currently broken at `cargo check` level on Linux (commands #4-7 all exit 0) — so this is a
  blind-spot finding, not a known breakage. **Not verified:** Windows ASIO linking/runtime,
  JACK/PipeWire runtime device open (check ≠ link ≠ open), release profile.
- **Reachable path:** a contributor breaks `--features jack` (e.g. cpal API change);
  CI stays green on both OSes; Windows ASIO users (the `asio` feature's only real target —
  on Linux `cargo check --features asio` passes while compiling no ASIO code path, since
  there is not one `cfg(feature)` in the tree: grepped, zero hits) discover it at release.
  Likewise `scripts/build-overdaw-clap.*` + the cdylib target are never built in CI
  (locally `cargo build -p overdaw-clap` works, command #8), and floating `stable` +
  floating rustfmt means a formatter update can flip `fmt --check` on an unchanged tree,
  while edition 2024 with no declared MSRV leaves the minimum compiler unstated.
- **Impact:** feature/release breakage reaches users undetected; non-reproducible CI.
- **Fix direction:** add a `features` job (`cargo check --workspace --all-features` +
  `cargo build -p overdaw-clap --release`) on ubuntu+windows; pin toolchain
  (`rust-toolchain.toml`) and set `rust-version` in `[workspace.package]`; consider
  `cargo test --workspace --locked` since `Cargo.lock` is tracked. Proof: CI run showing
  the new job green; deliberately breaking a feature cfg locally turns it red.

#### P2 — Free-plugin installer downloads and executes code with no integrity check (and reuses its auth header)

- **Where:** `scripts/install-free-clap-plugins.ps1:47` (GITHUB_TOKEN→`Authorization: Bearer`),
  `:67,:90` (same `$headers` passed to asset downloads), `:69` (`Expand-Archive` to temp),
  `:92` (`Start-Process` the downloaded installer exe), asset picked as newest release
  matching a regex (`Find-Asset` :50-58, `per_page=15`, draft-skipping only). Manifest:
  `plugins/free-clap-plugins.json` (17 entries; binaries correctly **not** in-repo).
- **Confidence:** Verified for code flow (read the script; JSON parses). Token-forwarding
  across GitHub's asset redirect (release-assets/S3 signed URL) is **Unknown** — whether
  `Invoke-WebRequest` forwards custom headers on redirect is PowerShell-version dependent;
  I did not run the Windows download path.
- **Reachable path:** user runs the documented installer (`plugins/README.md`); a compromised
  or typo-squatted upstream release matching the regex is downloaded, extracted, copied into
  the CLAP search folder (later loaded in-process by OverDAW), and for `installer`-type
  plugins executed immediately — with no checksum/signature pinning anywhere in the script
  or manifest. If `$env:GITHUB_TOKEN` is set (documented for rate limits), the credential
  rides the same header block used for the binary download.
- **Impact:** supply-chain code execution from a manual script; potential credential leak to
  a redirect target. Mitigating: entirely opt-in/manual, TLS 1.2 forced (:45), per-user
  destinations, no admin.
- **Fix direction:** pin expected SHA256 per asset in the manifest (or verify via GitHub
  release digest API field `digest` when present) and abort on mismatch; send
  `Authorization` only to `api.github.com`, never to asset URLs; print publisher+URL for
  installer exes and require explicit confirmation. Proof: tampered-hash fixture fails
  closed; `-List` output unchanged.

#### P3 — Duplicated helpers with quiet semantic drift (db/gain, smoothing, source-window, zoom, count-in)

- **Where:** duplication table D2–D8 above (`daw-plugins/src/dsp.rs:6-30` vs
  `daw-ui/src/mixer.rs:1353-1366`; `fx.rs:560`≡`synth.rs:517`; `clip_process.rs:79` vs
  `tempo_clip.rs:29`; `piano_roll.rs:1209` vs `timeline.rs:3001`; `metronome.rs:113` vs
  `recording.rs:140`).
- **Confidence:** Verified (both sides read). Impact Likely/minor per pair — e.g. zoom
  limits differ by editor (D7), UI count-in flash ignores mid-count-in tempo changes (D8),
  reverse/normalize window rounding can diverge from tempo-stretch window (D6).
- **Fix direction:** promote the shared kernels into `daw-core` (db↔gain with explicit
  floor policy parameter, smoothing coefficient, source-window calc) or at minimum pin the
  divergent constants side-by-side with a comment naming the intentional difference and a
  test per side. Proof: grep for `20.0 * …log10()` / `powf(db / 20.0)` returns one site.

#### P3 — `daw-core` purity caveat: filesystem + rayon transitively inside the "pure" crate

- **Where:** `crates/daw-core/Cargo.toml` (`tempfile`, `same-file`, `midly`);
  `crates/daw-core/src/file_io.rs:9,20,51`; `cargo tree -p daw-core` → `midly→rayon`.
- **Confidence:** Verified. No RT-path call into `file_io` was found in core itself
  (core imports are std/serde/midly/tempfile only), so this is a boundary-hygiene finding,
  not an RT violation.
- **Impact:** every consumer of daw-core links a thread-pool-capable dep tree and a
  filesystem layer; "unit-tests quickly in isolation" (lib.rs:5) still holds, but the
  crate is pure-*domain*, not pure-*dependency*. `file_io` also being `pub mod` without
  root re-export forces the long-path imports noted in the diagram section.
- **Fix direction:** either document the intended impurity in `lib.rs` (one sentence:
  "file_io is the deliberate exception") or move `file_io` to daw-engine (its heaviest
  user, export) and re-export. Proof: `cargo tree -p daw-core` shrinks / docs updated.

#### P3 — Theme blanket dead-code suppression hides unused kit

- **Where:** `crates/daw-ui/src/theme.rs:13` `#![allow(dead_code)]` (module-wide, comment
  admits "full kit is ported ahead of the surfaces"), plus per-item allows at
  :398,:410,:413,:1447,:1458 ("not drawn anywhere yet").
- **Confidence:** Verified.
- **Impact:** genuinely dead widgets/icons accumulate invisibly; a *newly* orphaned widget
  (lost its last call site in a refactor) produces no warning. Theme is 2,634 prod lines —
  the largest single UI module after timeline/piano_roll — with 9 tests covering tokens/
  contrast only (:2635+), 2 render tests.
- **Fix direction:** drop the blanket allow, keep per-item allows with the existing
  justifications; add the orphaned count to the PR description when intentionally unused.
  Proof: `cargo clippy -p daw-ui` still `-D warnings` clean with the blanket removed
  (may require trimming/repairing a few items — that list is the value).

#### P3 — Architecture-map / checklist documentation drift (phantom modules, stale sizes)

- **Where:** `.opencode/skills/daw-deep-analysis/references/architecture-map.md:3` ("~58k LOC"
  — actual 47,419 lines), :12 (plugins "Eq, Limiter, Sampler" + `presets.rs` — none exist;
  actual plugins are Drums/FmKeys/Chorus/Compressor/Reverb/Delay, `crates/daw-plugins/src/lib.rs:92-99`),
  :11 ("loudness" in daw-engine — no such module; checklist §6 `loudness.rs` likewise phantom),
  :24-27 hotspot sizes (timeline "~6.5k" actual 5,650 total / ~4,449 prod; model "~5k" actual
  3,166; piano_roll "~4.1k" actual 3,441; graph "~3.9k" actual 3,287). Also the audit brief's
  "56 files" vs actual 60.
- **Confidence:** Verified (`wc -l` + directory listings).
- **Impact:** future auditors (including subagents told to "re-verify before trusting")
  chase phantom files and misjudge which god-file dominates; metrics.ps1 in the same
  untracked skill dir was not run (PowerShell/Windows-oriented; Linux `wc`/grep used instead).
- **Fix direction:** update the three numbers/lists or replace absolutes with
  "re-measure with wc -l"; delete `loudness.rs`/`presets.rs`/Eq/Limiter/Sampler mentions
  until such modules exist. Note the whole skill dir is **untracked** in git — decide
  whether it is canonical (commit it) or scratch.
- **Fix proof:** re-run the counts in this report against the edited map.

#### P3 — No integration tests, benches, examples, or doc-tests anywhere

- **Where:** no `tests/`, `examples/`, `benches/` dirs in any crate (verified by `find`);
  all 216 tests are inline `#[cfg(test)]` unit tests; zero doc-test code fences in crates.
- **Confidence:** Verified.
- **Impact:** cross-crate contracts (serde project round-trip through engine export,
  cdylib entry loading in a foreign host, plugin_worker subprocess protocol) are only
  covered indirectly by unit tests inside one crate; public-API breakage like F‑P2‑1's
  long-path imports has no integration test to trip over it. `overdaw-clap` (the shipped
  foreign-host bundle) has 0 tests — its only proof today is that it links (command #8).
- **Fix direction:** one `crates/daw-engine/tests/` round-trip (project→export→decode),
  one `overdaw-clap` smoke test loading the cdylib entry via clack in a test harness,
  doc examples on `clamp_bpm`/`tick_to_sample` public fns. Proof: `cargo test --workspace`
  test count rises and `--doc` runs >0.

### God-files — size verdicts (only where a mechanism is proven)

| File | Total / prod* | Verdict |
|---|---|---|
| `daw-ui/src/timeline.rs` | 5,650 / ~4,449 | **Finding (F‑P2‑2):** 2 impl blocks (`TimelineView` :315–3293, :3604–4084), triplicated rename/Escape flows, ~17 inline focus assignments, own shortcut block (:2632) duplicating piano_roll's gate (:875) |
| `daw-ui/src/piano_roll.rs` | 3,441 / ~2,826 | **Finding (F‑P2‑2):** impl :221–2534, 9× `too_many_arguments`, focus helper bypassed by inline sites, zoom dup D7 |
| `daw-ui/src/main.rs` | 3,024 / ~2,888 | **Finding (F‑P2‑2):** god-struct `DawApp` :162 mutated from 13 files; `ui()` :1361–~2500 orchestrates palette→keyboard→panels in one fn |
| `daw-core/src/model.rs` | 3,166 / ~2,166 | Watch: 20 impl blocks (Project core + sanitize :721,1010 + compile + import) in one file, but single impl per type and 30 tests concentrated here; sanitize literals duplicated engine-side (D5, P3) |
| `daw-engine/src/graph.rs` | 3,287 / ~1,739 | Watch: ~47% of file is tests (24 tests, 13 `assert_no_alloc` sites :1753+) — healthy ratio; residual issue is helper duplication D3/D5, not size per se |
| `daw-engine/src/clap_host.rs` | 3,028 / ~2,183 | Watch: discovery+loading+RT rack+GUI in one file, 41 impl blocks (mostly trait/test impls), 8 tests incl. no-alloc (:2829+); becomes a finding only via F‑P2‑1 (everyone reaches into it) |
| `daw-ui/src/theme.rs` | 2,835 / ~2,634 | **Finding (P3):** blanket `#![allow(dead_code)]` :13 — size × suppression hides orphans |

\* prod ≈ lines before the first `#[cfg(test)] mod tests` (timeline's field-level
`#[cfg(test)]` at :277 ignored).

### Checked OK (examined, no finding)

- **Dependency DAG direction:** core→(nothing internal), plugins→(nothing internal),
  engine→core+plugins, ui→core+engine, overdaw-clap→plugins. Acyclic (all builds pass;
  `cargo metadata` confirms 5 members, deps as diagrammed). No ui→plugins direct dep.
- **daw-core driver/UI purity (literal claim):** grepped imports in all 10 core files —
  only `std/core/serde/serde_json/midly/tempfile/same_file`. Zero `cpal/egui/clack/rtrb`
  references. (Caveat filed as P3, not a violation of the stated claim.)
- **overdaw-clap shim:** 6 lines, `clack_export_entry!(daw_plugins::OverDawEntry)` (:6);
  builds and links a 12 MB `.so` locally (command #8). `publish=false`, cdylib type correct.
- **All declared direct deps are used** (static word-count evidence, Likely tier):
  every dep in all 5 manifests has ≥2 `name::` uses in its crate (lowest: same-file 1 use
  in `file_io.rs:51` + engine/ui re-uses; audio-stretch 1 use `audio_edit.rs` — both real).
  No dep is *provably* unused; `cargo-udeps`/`cargo machete` not run (marked Not checked).
- **BPM/tick single-sourcing:** `clamp_bpm` (time.rs:176) is the only clamp; UI/engine
  delegate to core `TempoMap` methods (D9/D10/D11 checked OK).
- **`cargo tree -d` duplicates are transitive-only** (bitflags/rustix/calloop via
  symphonia/egui/cpals) — no workspace crate pins two versions of one dep directly.
- **`plugins/` contains no binaries:** only `README.md` + `free-clap-plugins.json`
  (valid JSON, 17 entries); README accurately lists the 6 built-ins matching `lib.rs:92-99`.
- **`scripts/build-overdaw-clap.sh`:** `set -eu`, `sh -n` OK, Darwin explicitly refused.
  `.ps1` sibling uses `Push-Location`/`try/finally` correctly (read-only review).
- **fmt/clippy/tests green** on the default feature set locally, matching CI's three commands.

### Not checked

- **Windows/macOS builds at all** — including ASIO feature link/run (its only real target),
  `build-overdaw-clap.ps1`, and the installer script's Windows execution (Linux `pwsh`
  fails early on `$env:LOCALAPPDATA`, command #12 — expected, Windows-only script).
- **Runtime device behaviour** for jack/pipewire/asio/realtime (cpal host open, device
  enumeration): `cargo check` proves compilation only; the one device test is ignored.
- **Release profile** (`--release` build/test, LTO/panic settings — no profile overrides
  exist in the root manifest), **MSRV/older or newer-than-local toolchains**, and a cold
  (non-cached) full build timing.
- **`cargo-udeps` / `cargo-machete`** for formally unused deps (static evidence only, hence
  "Likely" above); `scripts/metrics.ps1` (Windows-oriented, not run — Linux equivalents used);
  `SKILL.md` in the untracked skill dir (references were read; the skill entry was not).
- **Listening/ear verification** of any audio consequence (P1's poisoned-tail impact is
  code-traced, not listened to); performance/scalability measurements (Phase 9 items
  beyond test/CI parity are other subagents' lens).
- Root `DEEP_ANALYSIS-2026-12-08*.md` files: deliberately not read/trusted per brief.

### Severity counts

**P0: 0 · P1: 1 · P2: 5 · P3: 5** (11 findings; P2 = API boundary, god-struct/focus scatter,
zero-test high-risk files, CI blind spots, installer supply-chain; P3 = duplicated-helper
drift, core purity caveat, theme dead-code blanket, doc drift, missing integration tests).

## Agent 10 — Performance, scalability, robustness

- **Mode / scope:** Subagent 10/10, checklist 9 (perf & scalability) + panic/unsafe/error-handling sweep across all crates (audio callback, plugin `process()`, untrusted file parsing, user input), plus threading. Read-only except this file.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"). `git status` at start and end: no tracked modifications; untracked only `.opencode/`, pre-existing `DEEP_ANALYSIS-2026-12-08*.md` ×3 (not touched/trusted), and `audit/` (parallel subagents). Recorded before and after writing.
- **Commands run:** `CARGO_TARGET_DIR=/tmp/opencode/audit10-target ~/.cargo/bin/cargo test -p daw-core --offline` → **56 passed, 0 failed**. No fmt/clippy/workspace tests/benchmarks (see Not checked). All other claims are analytic (complexity counts from `path:line`), marked Verified (code path traced) or Likely (scale-dependent).
- **Files read:** Prompt said 56 `.rs` under `crates/*/src`; actual count at this HEAD is **60** (daw-core 10, daw-engine 13, daw-plugins 9, daw-ui 27, overdaw-clap 1) — discrepancy recorded, all 60 covered. Plus 6 `Cargo.toml` (root + 5 crates) and the 3 skill references (`architecture-map.md`, `checklists.md`, `report-template.md`). **Deep-read** (prod code read in section): daw-core `shared/history/intervals/midi/file_io/tempo(1-200)/time(160-319)/model(production sections)/command(90-269+telemetry)`; daw-engine `graph/sequencer/clap_host/audio_file/audio_edit/tempo_clip/midi_in/host/audio_input/export(190-419)/synth/fx/metronome` (prod sections); daw-ui `main/media/track_render/clip_process/clip_edit/clipboard/keyboard_input/midi_input/engine_commands/clap_sync/recording/project_files` (prod sections) + `capture/app_settings/audio_settings/command_palette/status_bar/tempo_lane` (full); daw-plugins `framework/dsp/chorus/compressor/delay/reverb/keys` (full) + `drums(1-200)/lib(tests)`; both engine/core/ui `lib.rs`, overdaw-clap `lib.rs`. **Skim-all** (function inventory + panic/clone/unsafe/thread grep per file + targeted sections, tests not line-read): remainder of `timeline.rs`, `piano_roll.rs`, `theme.rs`, `mixer.rs`, `transport.rs`, `track_inspector.rs`, `clap_ui.rs`, `main.rs` middle, `graph.rs`/`clap_host.rs`/`model.rs` test bodies. Counts from greps exclude test code (lines after first `#[cfg(test)]` per file, manually spot-verified).

### Executive summary

1. The `Shared<Track>` copy-on-write change (commit `9256a32`) is real and effective: project snapshots are now O(tracks) pointer bumps, and prod explicit panics are remarkably few (24 lines, all dispositioned below).
2. Biggest risks are unbounded ingestion (no caps on notes/clips/points/file size in project/MIDI/clipboard loading → OOM/freeze on a crafted file), a non-retryable audio-take write path, and several per-frame O(N×S)/full-project scans on the UI thread.
3. The real-time thread itself is in good shape: no locks, bounded blocks, extensive `assert_no_alloc` tests; the remaining RT risk is volume (draining up to 512 queued commands in one block) if the UI floods it.
4. Bounce/freeze rendering has no timeout or cancel (unlike export/scan, which are properly subprocess-isolated), so one hung plug-in leaks a thread + subprocess permanently.
5. No P0 findings traced. **Counts: P0=0, P1=2, P2=7, P3=5** (14 findings; untraced leads listed separately and not counted).

### Clone / hot-path inventory

Verified mechanism: `Shared<T>` (`crates/daw-core/src/shared.rs:15-58`) clones are `Arc` bumps; `DerefMut` unshares via `Arc::make_mut` only on first mutable access. `Project.tracks: Vec<Shared<Track>>` (`crates/daw-core/src/model.rs:838`). `Shared` `PartialEq` fast-paths on `ptr_eq` (`shared.rs:66-69`), so `projects_differ_ignoring_runtime` (`crates/daw-ui/src/main.rs:2769-2800`) and history duplicate checks are cheap for unchanged tracks. Per-frame `frame_before` clone (`main.rs:1383-1387`) is gated by `frame_may_edit` (hover-only frames skip it, `main.rs:2632-2649`, test at `main.rs:2919`).

| Site | What is cloned | Complexity / cost | Frequency | Verdict |
|---|---|---|---|---|
| `daw-core/src/history.rs:299,306` | `Project` (normalize/restore) | O(T) Arc bumps + O(markers/tempo_points) deep Vec clone (marker `String`s) | Per discrete edit, gesture end, undo/redo | OK now; markers/tempo unbounded → see F1 |
| `daw-ui/src/main.rs:1387` | `Project` `frame_before` | Same as above | Per edit-capable frame | OK; gated |
| `daw-ui/src/main.rs:273,250,306` (`project_files.rs`) | `saved_project` retained copy | O(T) bumps, but retains one full old track-set version alive | Continuous | Memory: see F5 |
| `daw-ui/src/track_render.rs:113` | **`Track::clone()` deep** (all notes/clips/state blobs) for `job.source` | O(track notes+blobs), e.g. 1M-note track ≈32MB+ copy, retained for whole render, then deep-compared at `:157` | Per bounce/freeze (discrete) | **Outlier vs Shared design — should be `Shared<Track>` clone (pointer). Folded into F8** |
| `daw-core/src/model.rs:2117,2133` (`compile_sequence`) | Automation `points.clone()` per lane | O(total automation points) | Per compile (see F6) | Part of F6 |
| `daw-ui/src/plugin_worker.rs:179` | Whole `Project` → `serde_json` temp file for export **and single-track render** | O(whole project JSON) even to bounce one track; subprocess re-parses + `export.rs:232` clones again | Per export/bounce (discrete) | Part of F8 |
| `daw-ui/src/clipboard.rs:66,69,219,228` | `Clip` deep clone on copy, again on paste | O(clip notes) ×2; copy also JSON-encodes to OS clipboard (`:123-124`) | Per copy/paste (discrete) | Acceptable for humans; 1M-note clip = ~32MB×2 + ~50MB JSON on UI thread. Note in F1 |
| `daw-ui/src/clip_edit.rs:74,92` | Right-half `Clip` clone on split | O(notes) | Per split (discrete) | OK |
| `daw-ui/src/main.rs:566,572,593` via `current_settings()` | `recent_projects` Vec + `input_device` String | O(8) allocs | **Per `logic()` wake** (`main.rs:1322-1327` compares vs persisted) | P3, folded into F13 |
| `daw-ui/src/clap_sync.rs:151,226-241,277` | `state_blob` clones | O(blob) each (plug-in state, usually KBs) | Per snapshot/sync | OK; bounded by plug-in state size (untrusted plug-in could return huge blob — see Leads) |
| `daw-engine/src/export.rs:232` | `project.clone()` then `retain` + per-track mutation | O(T) bumps + unshare retained tracks (deep) in subprocess | Per export | OK (off-thread) |
| `daw-ui/src/piano_roll.rs:1695` | `selected_notes.clone()` | O(S) | Once per marquee drag start | OK |

Everything else `.clone()` in prod (163 sites) is names/paths/small strings; the table above is the complete list of owning-collection clones that matter. Grep method: all `.clone()` outside `#[cfg(test)]` bodies, dispositioned by hand.

### Quadratic-risk table

| # | Site (`path:line`) | Algorithm | Concrete scale example | Finding |
|---|---|---|---|---|
| Q1 | `daw-ui/src/main.rs:1611-1640` → `daw-core/src/history.rs:119-148,214-296` | `undo_labels`+`redo_labels` recomputed **every frame** for tooltip text; per label `describe_change` does track-id Vec alloc + per-clip linear `find` in other track O(C²) + notes Vec compare O(N) | 100 history entries × 1 changed track with 50k-note clip: up to ~100×(50k) compares/frame before mismatch ≈ millions/frame at 60fps repaint | F3 |
| Q2 | `daw-ui/src/piano_roll.rs:166,2151,2507` | `selected_notes: Vec<u64>` `.contains()` per visible note, two loops per frame | Select-all on 20k visible notes: 20k×20k = **400M u64 compares/frame** (~0.1s+/frame → UI drops to single-digit fps while playing) | F4 |
| Q3 | `daw-ui/src/piano_roll.rs:2584-2630` (`paint_ghost_notes`) | Scans **all tracks×clips×notes** per frame when ghost notes on, culling per note only after window check per clip | 1M-note imported project + ghosts on: 1M iterations/frame even though one clip is open | F4 |
| Q4 | `daw-ui/src/piano_roll.rs:1039-1047` | Note-editor dropdown builds a labelled widget + `format!` per note while open | 100k-note clip: opening dropdown instantiates 100k widgets in one frame | F4 |
| Q5 | `daw-ui/src/timeline.rs:1557,1700` + `367` | Iterates **all clips per track per frame**, culls after rect math; plus `TempoMap::new` clones+sorts tempo points every frame (`daw-core/src/tempo.rs:70-71`) | 16 tracks × 1k clips = 16k rect computations/frame off-screen; 100k crafted tempo points: clone 1.6MB + O(P log P) sort **per frame** | F4 |
| Q6 | `daw-ui/src/timeline.rs:133-144` | Tempo lane paints a line + `format!` text per tempo point per frame, no x-cull (ruler marks at `:248` do cull) | 10k tempo points (draggable in UI): 10k texts/frame | F4 |
| Q7 | `daw-core/src/model.rs:1852,1898,1971,2015` (+ `clipboard.rs:106`, `piano_roll` filters) | `note_ids.contains()` (slice, linear) per note in delete/transpose/legato/humanize/copy | Delete-all on 100k-note clip with 100k ids: up to **10¹⁰** compares in one discrete action (UI freeze, not per-frame) | F4 (discrete variant) |
| Q8 | `daw-core/src/model.rs:2058-2146` (`compile_sequence`) + `command.rs:124-146` (`SequenceNoteIndex::new` HashMap) | Build O(N) + sort O(N log N) + index O(N); called **per drag frame** when dirty (`main.rs:2328-2442` gates: `timeline_dirty\|\|sequence_dirty`) | Dragging a note in a 1M-note project: ~2M-event sort + HashMap rebuild + automation clone **every frame** (~0.5-2s/frame analytic) | F6 |
| Q9 | `daw-engine/src/audio_file.rs:506-514` | Missing-media warning dedup: `warnings.iter().any(...)` per missing clip | 10k clips sharing missing paths: ~50M string compares per `build_schedule` — but failures are cached, so effectively once per path set per sync burst | F13 |
| Q10 | `daw-engine/src/sequencer.rs:576-591` | Legacy `chase_at`: for each NoteOff after cursor, reverse linear search in before-events = O(E²) | 100k events → 10¹⁰ ops **if** reached. Prod UI never sends legacy `SwapSequence` (only `SwapPreparedSequence`, `notes_indexed=true`); reachable only via public API/tests | **Lead L1, not a finding** |
| Q11 | `daw-ui/src/engine_commands.rs:102-108` | `ClapCommands::send` linear `rposition` scan + `VecDeque::remove(index)` shift per coalesced param | Pending queue is normally tiny (ring drains per block); pathological only if callback stalls with thousands of queued params → O(Q²) on UI thread | Folded into F6 |

Checked non-quadratic hot paths (bounded): waveform peaks precomputed once at decode, ≤1024 bins (`audio_file.rs:19-20,234-260`), drawn with ≤512 columns and guarded slicing (`timeline.rs:3444-3472`); automation evaluation is binary search (`model.rs:780`); interval index visit is pruned (`intervals.rs:36-61`); RT per-block loops are bounded by `MAX_TRACKS=16` slots (`model.rs:15`), `MAX_BLOCK_FRAMES=8192` (`graph.rs:26`), 16 synth voices/track (`synth.rs:9`).

### Unsafe inventory

Only **2 production `unsafe` sites in the whole workspace**, both in `crates/daw-engine/src/clap_host.rs`, both with `// SAFETY:` comments:

| Site | Code | Invariant stated? | Sound? |
|---|---|---|---|
| `clap_host.rs:317` | `unsafe { PluginEntry::load(&bundle_path) }` in `scan_bundles` | Partially: comment says loading "invokes external dynamic library entrypoints per CLAP spec" — does not state *which* bundles are trusted | Sound w.r.t. Rust UB as far as auditable here: paths come from `clap_bundle_paths(default_clap_search_paths())` (user's own CLAP dirs + `CLAP_PATH` env, `clap_host.rs:144-223`), `MAX_SCAN_DEPTH=8` recursion bound (`:418`), and scanning now runs **one subprocess per bundle** with a 15s timeout + blacklist (`plugin_worker.rs:188-230`), so a crashing/hanging entry point kills only the scan child. Residual risk is inherent: `dlopen` of a user-installed bundle executes its constructors — trust decision, documented in F12/Leads. Test-only `load_from_raw` sites (`:2592,2597,2602,2604,2771-2773,2865-2867`): static in-tree test entries, fine. |
| `clap_host.rs:752` | `unsafe { PluginEntry::load(&path) }` in `load_from_path` | Partially (same comment) **plus** enforced gate: path must be lexically normalized, exist, have `.clap` extension, and be inside search paths (`:738-751`) | Sound as above; the gate prevents a project file from pointing the loader at an arbitrary library on disk (only at already-installed bundles). Live `process()` still runs plug-in code in-process on the audio thread — see Lead/design note F12. |

No other `unsafe` blocks, `unsafe fn`, or `unsafe impl` exist in production code (grep `unsafe` = 10 lines total, 8 in tests).

### Findings (traced reachable paths only)

#### P1 — Unbounded ingestion: projects, MIDI, and clipboard pastes have no size/count caps (OOM / multi-second UI freeze)

- **Where:** `crates/daw-core/src/model.rs:1223-1226` (`load_from_file`: `read_to_string` whole file, no size cap), `:1204-1206` (`from_json` → `sanitized()`), `sanitized()` truncations only at `:971` (tracks), `:1119` (effects), `:1138` (param lanes) — **no caps** on clips, notes, automation points, markers, tempo points, or string lengths anywhere in `:970-1196`; `crates/daw-core/src/midi.rs:180-182` (`import_midi_file`: `fs::read` whole file, notes unbounded `:86-166`); `crates/daw-ui/src/clipboard.rs:52-55` (OS clipboard text → `serde_json::from_str` unbounded, then `paste_notes`/`paste_clips` insert all).
- **Confidence:** Verified (code) / Likely (impact scale).
- **Reachable path:** File ▸ Open or drag-drop a `.json` onto the window (`project_files.rs:216,459`) → full parse + sanitize; or import a large `.mid` (`media.rs`/picker); or paste forged `OverDAW clipboard v2` text.
- **Impact:** A shared/crafted project (e.g. 500MB JSON, 10M notes, 1M tempo points) allocates multiple GB during parse, then `compile_sequence` sorts it, `TempoMap::new` re-sorts tempo points per frame (Q5), and the first edit to a huge track deep-clones it via `Arc::make_mut` (`shared.rs:56`). Result: OOM kill or a frozen UI with no error and no partial load (parse is all-or-nothing before `replace_project`). `MAX_TRACKS=16` bounds tracks but nothing else.
- **Fix direction:** Cap at the boundaries, with tests: file-size cap in `load_from_file`/`import_midi_file` (e.g. reject >256MB with an actionable error), and count caps in `sanitized()` (clips/track, notes/clip, points/lane, markers, tempo points — choose generous-but-finite values, truncate +repair ids as existing code does for tracks). Prove with a crafted fixture (10M-note JSON string built in test) asserting load is rejected/truncated quickly and memory stays bounded; add a `paste_notes` count/tick sanity cap.

#### P1 — A failed audio-take write loses the take (session already taken, write is neither atomic nor retryable)

- **Where:** `crates/daw-ui/src/recording.rs:392` (`session.take()` before commit), `:421` → `finish_audio_take` `:673-680` (`write_recording_wav` error ⇒ status + `return false`, `samples` dropped); write itself `crates/daw-engine/src/audio_input.rs:402-406` (`WavWriter::create` directly on the destination — truncates/creates in place, partial file left on failure).
- **Confidence:** Verified.
- **Reachable path:** Record audio ▸ Stop (Space/button) on a full/unwritable disk, or any I/O error mid-take (e.g. 1-hour take = 1.38GB f32 in RAM, `:568-603` accumulation) ⇒ take is gone; only a status message remains. This breaks the stated invariant "a failed/interrupted write … leaves the take retryable" (`.opencode/skills/daw-deep-analysis/references/architecture-map.md:36-38`).
- **Impact:** Permanent loss of a performance the user just played, despite the audio existing in memory at stop time. Partial `.wav` orphan also remains at the chosen path (next take picks a different path via `:662-672` existence scan, masking the stub).
- **Fix direction:** Write via `AtomicFile` (`daw-core/src/file_io.rs:8-44`, already used for projects/MIDI) to a staging name beside the destination and commit on success; on error keep the `AudioTake` in the session as a retryable "failed take" (status with Retry) instead of dropping it. Prove by injecting a failing destination (read-only dir / `/dev/full`-style) in a test: session retained, no partial file at final path, retry succeeds after fixing the path.

#### P2 — Undo/redo tooltip recomputes every history label on every frame

- **Where:** `crates/daw-ui/src/main.rs:1611-1640` (calls `undo_labels().last()` / `redo_labels().first()` just for tooltip strings, every `ui()` frame) → `crates/daw-core/src/history.rs:119-148` (builds all labels) → `:160-204,214-296` (`describe_change`/`describe_track_change`: track-id Vec alloc per label, per-clip linear `find` O(C²) per changed track, note Vec equality).
- **Confidence:** Verified (path) / Likely (severity at scale).
- **Reachable path:** Always — menu bar is drawn every frame; repaint is forced at 16ms while playing (`main.rs:1348-1358`).
- **Impact:** O(H × (T + C² + N_changed)) per frame with H≤100. Demo-scale projects: negligible. Dense project (100 edits, 50k-note clips): millions of comparisons + up to 200 Vec/String allocations per frame on the UI thread — measurable jank during playback/editing, scaling with exactly the project sizes the `Shared` change was meant to help.
- **Fix direction:** Add `last_undo_label(&project)` / `first_redo_label(&project)` to `UndoHistory` computing only the needed entry (the history menu at `main.rs:965-994` keeps the full version, and only runs when the menu is open). Prove with a unit test that labels match the full-list version, plus a micro-benchmark over a synthetic 100-entry/50k-note history.

#### P2 — Editor per-frame scans are quadratic or full-project (piano roll, timeline, tempo lane)

- **Where:** Q2-Q7 in the table above: `piano_roll.rs:166` (`selected_notes: Vec<u64>`), `:2151,:2507` (per-note `contains` ×2 loops/frame), `:2584-2630` (ghost scan over all tracks/clips/notes), `:1039-1047` (note-editor dropdown widget per note), `timeline.rs:1557,1700` (all clips every frame), `timeline.rs:367` + `tempo.rs:70-71` (`TempoMap::new` clone+sort per frame), `tempo_lane.rs:133-144` (text per tempo point per frame), `model.rs:1852,1898,1971,2015` (slice `contains` per note in discrete ops).
- **Confidence:** Verified (code) / Likely (frame-time impact at scale).
- **Reachable path:** Open a dense clip in the piano roll and select-all (Q2: 20k×20k = 400M compares/frame); enable ghost notes on a multi-track imported project (Q3); open the note editor dropdown on a huge clip (Q4); long timeline with many clips/tempo points (Q5/Q6); select-all + Delete/transpose on a 100k-note clip (Q7, one-off freeze).
- **Impact:** UI frame time grows linearly-to-quadratically with notes/clips/tempo-points that are mostly off-screen. The `Shared` optimisation removed clone cost but these scans now dominate large-project frame time.
- **Fix direction:** (a) Back `selected_notes` membership with a `HashSet<u64>` rebuilt when selection changes (or sort+ binary-search the Vec once per frame); (b) cull clips/notes by tick-range *before* per-item work using the already-sorted event/clip order (binary search on `start_tick` — clips are not sorted today, so at minimum skip via bounding tick checks before `clip_rect`); (c) cache `TempoMap` in `Project` and rebuild only when bpm/points change (also fixes the per-frame clone+sort — `TempoMap::new` is called from ~15 sites, several per frame); (d) tempo lane: cull points outside the visible x-range like `ruler_marks` does. Prove with a synthetic 100k-note clip frame-time test (egui headless harness exists in `capture.rs` scenarios) asserting frame cost stays sub-linear in selection size.

#### P2 — History retains unbounded bytes: 100 entries × edited-track versions, no byte budget

- **Where:** `crates/daw-core/src/history.rs:11` (capacity 100 entries), `:150-155` (evicts only by count), `:298-310` (snapshots are `Shared` clones); unsharing on mutation `crates/daw-core/src/shared.rs:54-57`; plus the retained `saved_project` (`main.rs:273`, `project_files.rs:250,306`) and `gesture_start` (`history.rs:19,76-80`).
- **Confidence:** Verified (mechanism) / Likely (scale).
- **Reachable path:** Make 100 discrete edits touching the same large track (e.g. repeatedly nudging notes in a 1M-note imported clip). Each snapshot shares the other 15 tracks but retains its own deep copy of the edited track (MidiNote ≈32B ⇒ ~32MB/version ⇒ **~3.2GB retained** at the extreme; 100k notes ⇒ ~320MB). Alternating edits across tracks multiplies distinct versions further.
- **Impact:** Long sessions on large projects bloat RAM until OOM risk; no warning. Capacity-by-count is the wrong budget for variable-size snapshots.
- **Fix direction:** Track an approximate retained-bytes budget in `UndoHistory` (sum over snapshots of unshared-track sizes, computable via `Arc::strong_count`/ptr-change detection on push) and evict oldest entries past e.g. 256MB; or store per-track diffs. Prove with a test: 200 snapshots of a synthetic 100k-note track edit, assert retained bytes bounded and undo still correct for retained entries.

#### P2 — `compile_sequence` + index rebuild per drag frame, and unbounded UI-side command backlog behind it

- **Where:** `crates/daw-core/src/model.rs:2058-2146` (build+sort+automation point clones), `crates/daw-core/src/command.rs:106-146` (`PreparedSequence::new` HashMap index), called from `daw-ui/src/main.rs:717-720` whenever `timeline_dirty || sequence_dirty` (`main.rs:2328-2442`; drag paths set it every frame — `piano_roll.rs:1781,1811,1828,1890`, `timeline.rs:3825`). Queueing: `crates/daw-ui/src/engine_commands.rs:21-41` (unbounded `VecDeque`, coalescing only against the *back* element, so interleaved NoteOn/Off commands defeat swap coalescing); RT drain `crates/daw-engine/src/graph.rs:999-1001,1218,1416` (while-pop *all* queued commands, up to ring capacity 512, in one callback; each swap does `partition_point` + `forget_all_sent_params` O(128) + garbage retire).
- **Confidence:** Verified (paths) / Likely (stall scenario).
- **Reachable path:** Drag notes/automation in a large project while playing (compile per frame on UI thread, Q8). If the audio callback stalls (device hiccup, 512-deep ring fills), UI keeps compiling and queueing full sequences in `pending`; memory grows by one compiled sequence per un-coalesced frame (~64MB per 1M-note sequence analytic) with no cap and no back-pressure signal.
- **Impact:** UI freeze during drags on dense projects even with a healthy engine; unbounded queued payloads if the engine stalls. On the RT side, a single block may process 512 swaps (each retiring the previous sequence to the garbage ring; overflow slots are `mem::forget`-leaked by design, `graph.rs:1491-1501`, counted in telemetry) — bounded, but a block-time spike exactly when the device is already struggling.
- **Fix direction:** Debounce/coalesce sequence syncs during gestures (sync on gesture end + throttled preview at e.g. 10Hz, or compile only the edited track's events and merge); cap `EngineCommands::pending` by dropping/coalescing superseded `Swap*` commands anywhere in the queue (scan-and-replace, like `ClapCommands::send` already does) and surface a telemetry counter when drops occur. Prove: unit test on `EngineCommands` with a capacity-1 ring asserting at most one pending swap after N sends (extends existing test `engine_commands.rs:150-187`); frame-time test for a 1M-note drag.

#### P2 — Decoded-audio caches have no total budget (per-clip cap only)

- **Where:** `crates/daw-engine/src/audio_file.rs:150-155` (per-clip limit 64M frames = 512MiB stereo f32), `:286-290,338-395` (`entries`/`failed`/`tempo_audio` HashMaps; `retain_project_media` keeps everything still referenced — correct — but there is no byte budget or eviction), `tempo_audio` retains a full stretched copy per follow-tempo clip (`:316-323,469-485`).
- **Confidence:** Verified / Likely.
- **Reachable path:** Project referencing many distinct long files (16 tracks × several 20-minute stems, or one track with many takes — recordings are inserted into the same cache, `recording.rs:702`). Each 20-min stereo file at 48kHz ≈ 460MB resident; ten such files ≈ 4.6GB, plus stretched duplicates for follow-tempo clips. Cache is only pruned when the *project* stops referencing a path.
- **Impact:** RAM grows without bound as a session accumulates media; long-form projects OOM long before the per-clip cap matters. No streaming/paging exists — full PCM is held per clip by design (`command.rs:160-166`).
- **Fix direction:** Add a total cache budget (e.g. 1-2GB) with LRU eviction of `entries`/`tempo_audio` (evicted clips reload on demand via the existing `load_or_get`/`pending_tempo_render` paths — degraded but correct), and count/report bytes in the diagnostics panel (`audio_settings.rs:242-246` already surfaces engine diagnostics). Prove with a test inserting synthetic buffers past budget and asserting eviction + reload.

#### P2 — Bounce/freeze has no timeout or cancel; hung plug-in leaks thread + subprocess, whole project serialized for one track

- **Where:** `crates/daw-ui/src/track_render.rs:111-133` (deep `Track` clone `:113` — see inventory; detached `thread::spawn`, `let _ = send.send(...)`), `crates/daw-ui/src/plugin_worker.rs:153-173,175-180` (`render_track` → `run_render(..., None, None)`: `child()` with **no deadline, no cancel flag** — contrast export `:130-151` with cancel and scan `:188-220` with 15s timeout), `crates/daw-ui/src/project_files.rs:260` (`replace_project` drops the receiver job but the worker thread + its child subprocess keep running).
- **Confidence:** Verified.
- **Reachable path:** Freeze/Bounce a track whose chain contains a plug-in that hangs in `process()` (or a pathological project that makes the subprocess spin): worker polls `try_wait` forever (`plugin_worker.rs:50-71`), UI shows "Rendering track…" and repaints at 100ms forever (`main.rs:1310-1313`), all future renders refused ("already running", `track_render.rs:90-93`). Switching projects doesn't stop it; each new attempt after reopen spawns another leaked thread/subprocess pair. Separately, every bounce serializes the *entire* project to JSON (`plugin_worker.rs:179`) and the subprocess clones+retains (`export.rs:232-244`) — O(whole project) to render one track.
- **Impact:** Permanent leak + wedged feature until app restart; wasted CPU/IO. (Export does not have this problem: cancel flag is checked every 20ms and the child is killed, `plugin_worker.rs:54-61`.)
- **Fix direction:** Mirror export: thread an `Arc<AtomicBool>` cancel + overall deadline through `render_track`/`run_render`, wire a Cancel affordance (status bar) and `clear` semantics in `replace_project` (set cancel, don't just drop the receiver); store `Shared<Track>` in the job instead of deep clone. Prove with the existing fake-plug-in test harness in `clap_host.rs` tests (a process() that sleeps): render times out, subprocess reaped, job slot freed.

#### P2 — Finishing a recording freezes the UI (per-sample WAV write + deinterleave copy on the UI thread)

- **Where:** `crates/daw-ui/src/recording.rs:673,681` (called from `poll_recording` on the UI thread) → `crates/daw-engine/src/audio_input.rs:367-407` (`write_stereo_wav`: one `hound::write_sample` call per sample) and `:350-364` (`recording_to_decoded`: full deinterleave into two new Vecs + peaks scan).
- **Confidence:** Verified (path) / Likely (duration).
- **Reachable path:** Stop any audio recording. A 10-minute stereo take at 48kHz = 57.6M `write_sample` calls + 460MB of copies on the UI thread ⇒ multi-second freeze at the exact moment the user presses stop (and the same pattern, off-thread, in `clip_process.rs:101-108` builds an interleaved Vec doubling memory before writing).
- **Impact:** Apparent hang after every long take; invites force-quit (compounding P1-2's loss path). Short takes are fine.
- **Fix direction:** Move write+decode to the existing worker pattern (media loader thread or a take-finalize thread with progress status), write via a buffered iterator over the interleaved slice directly (no deinterleave copy for the file; deinterleave only for the cache insert, also off-thread). Prove with a synthetic 10-minute take timing test asserting `finish_audio_take` returns in <16ms and completion arrives via poll.

#### P3 — Clipboard paste arithmetic overflow (`div_ceil * bar` unchecked)

- **Where:** `crates/daw-ui/src/clipboard.rs:348-360`: `end` saturates at `u64::MAX` via `saturating_add` (`:350`, `end_tick` saturates `model.rs:254-256`), then `end.div_ceil(bar) * bar` (`:356`) overflows. Numeric proof (computed): `end=u64::MAX, bar=3840` ⇒ product mod 2⁶⁴ = **3584**. Forged notes are reachable because `decode` (`:52-55`) does no tick validation and decks' `pitch`/`velocity` come straight from JSON (clamped later in `add_note`, ticks are not).
- **Confidence:** Verified (arithmetic) — severity limited by release-mode wrap (no overflow-checks profile in root `Cargo.toml:1-36`).
- **Reachable path:** Paste forged `OverDAW clipboard v2` text (Ctrl+V with a clip/tick target) containing a note with `start_tick` near `u64::MAX`.
- **Impact:** Debug builds panic on the UI thread (crash); release builds wrap to a small clip length (3584) and then drop most notes via `checked_add` (`:364`) — silent project corruption rather than a crash. Self-inflicted paste, hence P3.
- **Fix direction:** `end.div_ceil(bar).saturating_mul(bar)` and reject/sanitize notes with ticks above a sane project bound in `decode`/`paste_notes`. Prove with a unit test pasting `start_tick=u64::MAX-10, duration=20` asserting no panic and bounded clip length.

#### P3 — Recovery snapshots serialize the whole project every 10s while dirty; project switch/close joins the writer on the UI thread

- **Where:** `crates/daw-ui/src/project_files.rs:391` (`next_save = ui_time + 10.0`), `:398-405` (thread does `serde_json::to_vec(&backup)` full project), `:442-444` (`clear_recovery` joins in-flight writer — called from `replace_project:239` and save `:309`).
- **Confidence:** Verified / Likely.
- **Reachable path:** Any dirty session: every 10s a full JSON serialize+atomic write (80MB project ⇒ ~8MB/s sustained + a core busy serializing); New/Open/Close during a write blocks the UI until it lands.
- **Impact:** Constant background CPU/disk churn proportional to project size (worse exactly on the huge projects from F1); switch/close stalls up to one full serialize+write duration.
- **Fix direction:** Debounce by dirty-version (only rewrite if project changed since last snapshot — track a cheap version counter bumped on edit commits), lengthen interval adaptively with project size, and on `clear_recovery` detach-with-cancel-token instead of joining (the atomic write makes a late landing harmless if the path is session-unique — it is, `:174`). Prove: test that an unchanged dirty=False→True→idle project triggers exactly one snapshot write.

#### P3 — Media loader is a single serial thread with an unbounded queue; loading forces 60fps repaints

- **Where:** `crates/daw-ui/src/media.rs:40-67` (one detached thread, unbounded `mpsc`, sequential decode/render; session check only *before* decode at `:47`), `:80-95` (unbounded queueing), `crates/daw-ui/src/main.rs:1343-1355` (`media_loader.is_loading()` counts as `export_running` ⇒ repaint every 16ms for the whole load).
- **Confidence:** Verified.
- **Reachable path:** Open a project with many uncached media files: one 512MiB-cap decode (`audio_file.rs:151`) or a large tempo-stretch render blocks every later file (head-of-line); stale-session (reopened project) jobs still decode fully before being discarded at poll (`media.rs:177-179`). UI burns 60fps repaints (plus Q1's per-frame label work) for the entire load duration.
- **Impact:** Slow project open with no per-file progress/cancel; wasted CPU/battery; a single pathological file (e.g. a FIFO/special file if a project references one — `File::open` at `audio_file.rs:56` would block the thread indefinitely) wedges all media loading with no recovery short of restart.
- **Fix direction:** Small worker pool (2-4) or at least skip stale-session *before* decode by re-checking after open; cap queue length with dedup already present (`pending` HashSet) plus a visible "loading N files" status with cancel (session bump already exists — expose it); drop `is_loading` from the 16ms repaint condition (poll at 100ms like other workers, `main.rs:1310-1313` pattern). Prove with a test project of N synthetic files asserting bounded open time and repaint requests.

#### P3 — Assorted per-frame/per-sync linear allocations (settings compare, schedule rebuilds)

- **Where:** `main.rs:559-575,1322-1327` (`current_settings()` clones `recent_projects`+`input_device` and compares **every logic wake**, 16-100ms cadence); `media.rs:99-131` (`sync_audio_clips_to_engine` rebuilds two HashSets in `retain_project_media` (`audio_file.rs:377-395`) + full cached schedule per call, called on every sync/audio-dirty frame); `audio_file.rs:506-514` (Q9).
- **Confidence:** Verified.
- **Reachable path:** Always (settings check), and on every audio-clip sync (dragging fades, relinks, imports).
- **Impact:** Individually tiny (≤8-entry Vec, ≤16-track HashSets); listed for completeness because they are pure overhead at 60fps and scale with clip count (Q9) — they will be the next jank source once F3/F4 are fixed.
- **Fix direction:** Dirty-flag the settings comparison (compare scalar fields first, only clone on change — `PartialEq` already derives, the cost is the clone inside `current_settings`); memoize `retain_project_media` sets keyed by a project-version counter. No proof needed beyond a grep-level before/after on allocs in a frame profile.

#### P3 — Live third-party plug-in `process()` runs in-process on the audio callback (no isolation possible by design, undocumented trust boundary)

- **Where:** `crates/daw-engine/src/clap_host.rs:1525-1545` (`processor.process(...)` on the RT thread; a plug-in panic/crash/hang/alloc there propagates into the CPAL callback). Mitigations that *do* exist: load gate (`:738-751`, search-paths + `.clap` only), scan isolation (`plugin_worker.rs:188-220`), offline render isolation (subprocess, `plugin_worker.rs:130-186`), output sanitization (`clap_host.rs:1664-1667`), event-capacity guards (`:1284-1291`).
- **Confidence:** Likely (inherent to in-process hosting; not a code defect per se).
- **Reachable path:** Install any `.clap` bundle into a search path and use it live; a buggy `process()` crashes/hangs the DAW (callback thread), losing unsaved edits (recovery snapshot bounds the loss to ≤10s of edits — see F11 interval).
- **Impact:** Crash/data-loss risk accepted implicitly by using third-party plug-ins; currently nowhere stated to the user that live plug-ins run in-process (scan/render *are* isolated, which may mislead).
- **Fix direction:** Document the trust boundary in-app (settings/diagnostics text next to plug-in load errors) and keep the existing crash-blacklist learnings surfaced (scan blacklist is already persisted, `plugin_worker.rs:196-229` — extend to live-process crashes via the existing `start_failed` path at `clap_host.rs:1526-1532` so a plug-in that fails to start is bypassed + reported rather than wedging the callback). No benchmark proof applicable; manual test with the fake test plug-ins in `clap_host.rs` tests.

### Untraced leads (NOT findings — no reachable path traced in this audit)

| # | Site | Suspicion | Why untraced |
|---|---|---|---|
| L1 | `sequencer.rs:576-591` legacy `chase_at` O(E²) | Quadratic only when `notes_indexed=false` (legacy `SwapSequence`) | Prod UI sends only `SwapPreparedSequence` (`main.rs:717-720`); `Sequencer::new` indexes (`sequencer.rs:88-92`). Reachable via public API/tests only (`graph.rs:1984,2084` are in `#[cfg(test)]`). |
| L2 | `daw-plugins/src/dsp.rs:82` `cutoff.clamp(10.0, sample_rate*0.49)` | `clamp` panics if `min>max`, i.e. `sample_rate < ~21Hz` | No caller passes such a rate (devices/export ≥8kHz, `export.rs:271`); a foreign host loading `overdaw-clap` could in theory activate at a pathological rate — not traced. Engine's own filter guards with `.max(20.0)` (`fx.rs:144`). |
| L3 | `daw-plugins/src/framework.rs:436-438` `self.params[index]` with `MAX_PARAMS=16` (`:33`) | Future kernel with >16 params panics in `process()` | Current max is 10 (`keys.rs`); runtime test asserts ≤16 (`lib.rs:191`). No `const` assertion exists — suggest one, but nothing reachable today. |
| L4 | `daw-ui/src/theme.rs:1727-1749` `parse_unit` accepts `"inf"`/`"NaN"` (`parse::<f64>` succeeds) | Non-finite could reach a parameter | Downstream is egui `DragValue` with `.range(...)` which clamps; egui internals not audited here. Framework's own parser (`daw-plugins/src/framework.rs:118-137`) rejects non-digit starts and clamps non-finite to default (`:94-100`) — checked OK. |
| L5 | `audio_file.rs:156` `n_frames * n_channels`; `:246` `bin * total_frames` | Integer overflow panic (debug) on 32-bit | `n_frames` is bounded ≤64M by `:151`, channels by symphonia spec; products fit 64-bit `usize` (the shipped/audited platform). 32-bit builds not verified. |
| L6 | `audio_edit.rs:197,235,243` `channels[channel]` (AudioStretch callbacks) | Panic if library ever passes channel ≥2 | `stretch.configure(2, ...)` (`:165`) fixes 2 channels; second index is `.get()`-guarded. Library internals not audited. |
| L7 | `clap_sync.rs:266` `loaded.save_state().ok()` + `:147` snapshot skip on `Err` | Plug-in state silently not saved to project (stale blob restored on undo/reopen) | Failure requires a plug-in whose state extension errors; no surfacing exists (`first_err` pattern at `:282-306` shows the intended reporting route, unused here). Plausible but plug-in-dependent — Unknown. |
| L8 | `clap_host.rs:351-376` descriptor strings via `to_string_lossy` on plug-in C strings | A hostile bundle could return non-terminated/oversized strings | `clack-host` `CStr` handling bounds reads; scan is subprocess-isolated with timeout. Not traced to a panic. |
| L9 | `graph.rs:1149,1218,1416` unbounded `while pop()` drains | One callback processes up to 512 commands (ring cap) + all MIDI (1024-record ring separate) | Bounded by ring capacity; byte-cost per command varies (F6 covers the swap-heavy case). No unbounded-work path found beyond that. |
| L10 | `timeline.rs:111` `param_automation[i]` indexing in `AutoParam::lane` | Panic if lane index stale | All callers gate on `exists()` (`timeline.rs:70,374,3622-3623`) or enumerate from the track itself (`:61-94`). Traced safe; listed here only because the indexing pattern looks bare. |

### Checked OK (examined, no issue found)

- **Explicit panic surface is tiny.** Prod `unwrap/expect/panic!/unreachable!` outside tests = 24 lines total, every one dispositioned: `audio_file.rs:164` (buffer just created `:157-162`), `clap_host.rs:1919,1922` (`expect` after `Some` check on `new_node`), `clap_sync.rs:75,104,202` (slot-reservation logic traced in F-notes: checked `slots()` ≥ sends, single UI thread, `mounted+desired ≤ 80 < ring 512`), `clip_edit.rs:147,152` (`bounds()` proved existence earlier in the same call), `clip_process.rs:184,214` (`take().expect("checked job")` after `try_recv` guard; clip compared equal at `:199`), `main.rs:2702-2703` (track just added, `MAX_TRACKS` pre-checked by callers), `media.rs:219` (`unreachable!` — Tempo arm always `continue`s at `:181-195` before the match), `project_files.rs:682` (`take().unwrap()` after `is_some` guard in picker poll), `theme.rs:962` (response assigned unconditionally in closure), `track_render.rs:113,147,204,231,236,237,246,251,274` (each preceded by an existence/capacity check in the same function — brittle but traced; `:231` `position().unwrap()` relies on the equality check at `:157` proving the track still exists).
- **Indexing/slicing sample verified safe:** synth `sustained[pitch]` after `pitch.min(127)` (`synth.rs:191,283`); graph `out_slice[base+1]` within `total_frames=output.len()/channels` (`graph.rs:1094-1103`); clap `main[0]/main[1]` guarded by channel-count validation 1..=8 (`clap_host.rs:1629`) and `len()==1` branch (`:1553`); waveform `peaks[b0..b1]` clamped (`timeline.rs:3465-3468`); automation drag `lane.points[drag.index]` guarded by `index < len` (`timeline.rs:3770`), menu point filtered (`:3840`); piano-roll note editor index from `position().unwrap_or(0)` on a checked non-empty clip (`piano_roll.rs:1002-1049`); tempo-lane `tick_at` clamps to `[snap, end_tick]` (`tempo_lane.rs:48-57`, division by `px_per_tick` which is clamped ≥0.01 at zoom sites); `tap_tempo` saturating slice (`transport.rs:103`).
- **Arithmetic guards:** time conversions early-return at sample_rate 0 and clamp BPM (`time.rs:176-242`); `snap_tick_floor` guards `step<=1` (`:167-171`); loop wraps guard empty ranges (`:287-303`); sequencer saturating playhead (`graph.rs:1106`); `div_ceil` in transport/recording uses `max(1)` divisors (grep-verified; the one unguarded product is F10).
- **Real-time thread hygiene:** no `Mutex`/`RwLock` reachable from the callback (the only mutexes in the workspace are `midi_in.rs:109-111` handoff slots, taken with `try_lock` on the MIDI thread `:248,253` — never blocking); UI↔engine is `rtrb` only; garbage is retired off-thread and `mem::forget`-leaked rather than freed on overflow (`graph.rs:1491-1517,1467-1474`); `assert_no_alloc` tests cover graph render (`graph.rs:1879,2003,2375…`), CLAP node process (`clap_host.rs:2829,2844,2908,2989`), built-in kernels (`daw-plugins/src/lib.rs:220,262,299,312`), fx reverb (`fx.rs:611`). Event queues are capacity-guarded before push (`clap_host.rs:1285,1301,1339,1351`).
- **MIDI input parsing:** `parse_midi_bytes` length-checks before indexing (`midi_in.rs:50-67`), masks data bytes to 7 bits, maps vel-0 NoteOn→NoteOff, handles SysEx/clock by ignoring; drops are counted (`:269-271`) and surfaced (`midi_input.rs:51-64`, status at `main.rs:1317-1319`). Keyboard input clamps pitch via i16 (`keyboard_input.rs:87-89`); on-screen keyboard always has white keys for the width division (`:151-165`).
- **File safety where it exists:** project save is atomic staged-then-commit with no-clobber option and error surfaced (`project_files.rs:275-323`, `file_io.rs:29-44`); settings save is atomic and failure is status-reported once without retry-spamming (`main.rs:577-589`, `app_settings.rs:118-124`); recovery writes are atomic on a worker thread with panic-to-error conversion (`project_files.rs:404,431-436`); export destination checks run before render (`export.rs:267-270,304-306`); the swallowed-error sites audited (`recording.rs:457` `add_note`, `export.rs:379-396` command pushes on a fresh engine ring, `audio_input.rs:171-179` push-after-slot-check on SPSC) are each traced safe in context.
- **Threading inventory (complete):** detached workers — media loader (`media.rs:45`, long-lived, session-discarded), track render (`track_render.rs:131`, see F8), clip process (`clip_process.rs:161`, finite work, receiver-guarded), CLAP scan ×2 sites (`clap_ui.rs:115`, `track_inspector.rs:641` → `plugin_worker::scan`, per-bundle subprocess + 15s timeout + persisted blacklist), export (`project_files.rs:1079` → subprocess with cancel), recovery writer (`project_files.rs:398`, `JoinHandle` stored and reaped); owned threads — CPAL output/input streams (`host.rs:279-286`, `audio_input.rs:210`), `midir` connection (`midi_in.rs:243-275`, closed on `disconnect`/`Drop:309-313`). No other `thread::spawn` exists in prod code. Join/error propagation: recovery joins are handled (`:431-433`); detached workers report via `mpsc` with `Disconnected` mapped to an error status (`project_files.rs:356-360`, `track_render.rs:145`, `clip_process.rs:180-182`).
- **`Shared` correctness spot-check:** `make_mut` unshare (`shared.rs:54-57`), `ptr_eq` fast path (`:66-69`), serde transparency (`:80-90`) — plus the commit's own test (`model.rs` `project_copies_share_every_track_they_do_not_change`). One subtlety checked: `sanitized()` mutates every track through `&mut **track` (`model.rs:1050-1051`) — post-load there are no shared snapshots yet, so no accidental deep-copy storm.

### Not checked

- `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, and workspace-wide `cargo test` — not run (only `cargo test -p daw-core --offline`, 56 passed, isolated target dir; the repo `target/` was left untouched). Feature-gated builds (`asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus` — see `crates/daw-engine/Cargo.toml:7-13`) were not compiled; CI parity (.github workflows) not re-verified (out of lens).
- No profiling/benchmarks were executed: all frame-time and memory figures are analytic extrapolations from the cited lines (complexity × stated scale), not measurements. No listening checks, no audio-device checks (callback timing/underrun behaviour on real hardware unverified), no macOS/Windows paths exercised.
- Third-party CLAP plug-in code, and the internals of `clack-host`, `symphonia`, `midly`, `audio-stretch`, `egui` (notably `DragValue` clamping assumed in L4) were not audited — only this repo's call sites.
- `scripts/metrics.ps1` (PowerShell) not run on this Linux host; giant test-module bodies and the purely presentational bulk of `theme.rs`/`timeline.rs` paint code were skimmed via inventories, not read line-by-line.

### Benchmark / test recommendations

1. **Caps regression tests (F1, F10):** build a 10M-note project JSON in-test and assert `load_from_file` rejects/truncates under a size+time bound; `paste_notes` with `start_tick=u64::MAX-10` asserting no panic and bounded length. These two tests would have caught the only traced arithmetic panic and the ingestion hole.
2. **Frame-cost harness (F3, F4):** using the existing egui test patterns in `timeline.rs`/`piano_roll.rs` test modules, drive one `ui()` frame each for: 100-entry history + 50k-note clip (assert no full label rebuild — e.g. via a counter or elapsed bound), select-all 20k notes, ghosts on with 1M notes across tracks. Assert frame time scales sub-quadratically (ratios at 2× scale < 3×).
3. **Drag-compile benchmark (F6):** criterion-style loop over `compile_sequence` + `PreparedSequence::new` at 10k/100k/1M notes; record allocation counts. Pair with the `EngineCommands` coalescing unit test described in F6 (capacity-1 ring, N sends ⇒ ≤1 pending swap).
4. **History budget test (F5):** synthetic repeated edits to a 100k-note track; assert retained snapshot bytes plateau under the budget while undo correctness holds for retained entries.
5. **Cache budget test (F7):** insert synthetic `DecodedAudio` buffers past a test-sized budget; assert eviction order and transparent reload via `load_or_get`.
6. **Render watchdog test (F8):** reuse the fake plug-ins in `clap_host.rs` tests (`:2381,2534` process impls) with a sleeping `process()`; assert bounce/freeze times out, child is reaped (no lingering process), job slot frees, and a second render can start.
7. **Take-failure test (P1-2):** point `finish_audio_take` at a read-only directory (tempdir + permissions) or a file-size limit; assert session retained for retry and no partial WAV at the final path (atomic staging). This is the concrete regression the architecture invariant already describes.
8. **Long-session soak (manual, complements F5/F11):** 1M-note MIDI import + 30-minute dirty session; watch RSS and recovery-write frequency. Expected today: history + cache + 10s full serializes dominate; re-run after F1/F5/F7/F11 fixes to confirm plateau.

---

*Counts: P0=0 · P1=2 · P2=7 · P3=5 · Leads (untraced, uncounted)=10. Files: 60 `.rs` + 6 `Cargo.toml` read (deep/skim split above), 3 reference docs. Commands: `cargo test -p daw-core --offline` (isolated target) = 56 passed; all other commands listed under Not checked.*

---
