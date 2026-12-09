# OverDAW Deep Analysis — 2026-12-08 (10-subagent synthesis)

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
