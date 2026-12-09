# OverDAW Deep Analysis — 2026-12-09 — independent 10-agent pass

> **Consolidated 2026-12-09:** Part II reproduces the ten subagent reports in full; the original per-agent files were removed after merging. Git history retains the pre-consolidation copies.

- **Mode / scope:** `full` — all five crates, scripts, packaging, CI and checklists 1–9.
  Ten independent read-only auditors (A1–A10), one lens each, each instructed to inventory
  the whole tree and follow every cited call path into neighbouring modules. The parent
  reconciled the reports, de-duplicated cross-lens findings, and personally re-read or
  independently traced every P0/P1 anchor below against the source at this commit.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status
  pill width, viewport-based dialog scroll heights"), branch `polish/m3-ui-followups`.
  `git diff` is empty; the only untracked files are `.opencode/`, `audit/`, and prior
  `DEEP_ANALYSIS-*.md` artifacts (including concurrent audits from other sessions, used
  only as leads). No source, manifest, script or tracked file was modified by this pass.
- **Commands run by the parent (mirror of CI):**
  - `cargo fmt --all -- --check` → **exit 0**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings` → **exit 0**
  - `cargo test --workspace --locked` → **exit 0**, **215 passed, 1 ignored**
    (`daw-core` 56, `daw-engine` 80 + 1 ignored device test, `daw-plugins` 12, `daw-ui` 67,
    `overdaw-clap` 0; 0 doc-tests).
  No feature-gated build, release build, macOS build or runtime device test was run.
- **Metrics:** 60 `.rs` files / 47,419 lines; 216 `#[test]` attributes; 25
  `assert_no_alloc` sites; 497 `unwrap()` / 42 `expect()` / 10 `panic!` lines workspace-wide
  (mostly tests; production anchors were read in context); 4 `.lock()` calls (MIDI handoff,
  all non-RT `try_lock`); 2 production `unsafe` blocks (`PluginEntry::load`).
- **Prior audits:** `AUDIT_FINDINGS.md` is absent. The `audit/DEEP_ANALYSIS-2026-12-08*.md`
  files audit `f8258ab`, a newer line; their looped-clip/Sampler/EQ/Limiter/Note-FX/stem
  findings are **Obsolete (feature absent)** here, not "Done". The prior ten-lens reports
  (now consolidated in `DEEP_ANALYSIS-2026-12-08-10agents.md`) are at this HEAD and are
  re-verified below.

**Severity basis.** **P0** = loss or crash reachable in ordinary use. **P1** = data loss
under a realistic fault, severe wrong audio/timing, or a real-time/lifecycle risk.
**P2** = silently wrong, risky or confusing behaviour without immediate loss.
  **P3** = polish, hardening and tech debt. P0/P1 items were re-read or independently traced
  by the parent; P2/P3 items are agent-traced and parent-spot-checked where marked.

## Executive summary

The default build gate is genuinely green, and the healthy parts are real: `daw-core` is
dependency-pure, tick↔sample and tempo-map math survived an independent 400,000-case probe,
steady-state PDC is summed and compensated exactly once, project/export writes stage and
commit atomically, and the first-party audio callback is free of allocation, locks and
logging on the traced paths. The risk is concentrated where state outlives a single frame:
**an in-progress take is not part of the project model**, third-party CLAP code still runs
in-process on the audio callback, and untrusted/large inputs are accepted before limits are
applied.

**Top three risks**

1. **A live take is invisible to every project guard, window close, and undo/redo path.**
   A clean project prompts nothing when File ▸ New/Open/Demo, a dropped `.json`, or the
   window X arrives; guard-Save writes the *pre-take* project and then applies the action.
   The take is RAM-only and written non-atomically at Stop, so a crash/disk-full also loses
   it. (P0-1, P0-2.)
2. **Third-party CLAP lifecycle is not isolated.** Load, activate, `process()`, GUI and
   teardown all execute in-process; a panic/segfault/hang is the DAW's problem. A project
   switch can also make one callback drain ~80 `stop_processing()` calls and deactivate
   instances from the UI thread. (P1-2, P1-3.)
3. **Persistence trust boundaries.** `sanitized()` silently truncates over-limit projects
   and the UI marks the result clean, so open→save destroys content; a non-finite plug-in
   value or pasted float can be serialized as JSON `null`, making the saved project
   unopenable; project/MIDI/recovery reads are unbounded before validation. (P1-4, P1-5,
   P2-1.)

**Single most important next fix:** add `self.recording.session.is_some()` to
`request_project_action`, the window-close predicate, and `perform_undo/perform_redo/
jump_history`, with an explicit Finish/Discard flow and a guard-Save that finishes the take
before saving. Then stage takes through `AtomicFile` with retry. This is a small diff that
removes the only silent-loss chain reachable by ordinary clicks.

---

## Findings

### P0

#### P0-1 — A live recording is invisible to every project guard, window close and undo path; the take is silently discarded

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards
  only `is_dirty || gesture_in_progress`), `:232-253` (`replace_project` sets
  `recording.session = None`), `:275-323` (`finish_save` never finishes the take; sets
  `gesture_in_progress = false` and `is_dirty = false`), `:325-340` (window close uses the
  same predicate); `crates/daw-ui/src/main.rs:242-256` (`Drop` clears recovery and drops the
  session), `:881-936` (`perform_undo`, `perform_redo`, `jump_history` have no session
  check); `crates/daw-ui/src/recording.rs:32-48` (`AudioTake` is only a `Vec<f32>` in
  `RecordSession`), `:391-476` (finish paths), `:690-698` (audio clip-add failure returns
  `false` with no status). Entry points: menu New/Open/Demo/Recent, palette Open/Undo,
  dropped `.json`, Open picker, window X. Auto-arm on record start (`recording.rs:288-329`)
  changes `Track.armed` without dirty/undo bookkeeping.
- **Confidence:** **Verified** — static trace of every entry point; parent re-read the guard,
  `replace_project`, `finish_save`, `Drop`, and undo/redo/jump. A clean project is
  reproducible from the stock demo (Track 1 is already armed).
- **Reachable path:** Open Demo (clean) → Record (MIDI or audio; count-in or immediate) →
  File ▸ New/Open/Open Demo/Recent, drop a `.json`, or click the window X. `is_dirty` is
  still false, so `apply_project_action` runs immediately and `replace_project` drops the
  session. On a dirty project the guard appears, but **Save** writes the project without
  the take, reports "Saved", then applies the action and drops the session; only Cancel is
  safe. Ctrl+S mid-take has the same effect and also clears recovery. Ctrl+Z / Edit ▸
  History can remove or freeze the target track; Stop then returns `false` silently (MIDI)
  or writes an orphan WAV (audio).
- **Impact:** Unrecoverable loss of the entire performance since Record (MIDI notes or
  ~0.37 MB/s of stereo f32 audio, ~1.3 GB/hour) with no prompt, no WAV, no clip, no undo
  entry, and no recovery copy. In the guard-Save case the UI explicitly says the user's work
  was saved. This is the highest-impact defect in the tree.
- **Fix direction:** Make `recording.session.is_some()` a first-class predicate in both
  project guards and in `perform_undo/perform_redo/jump_history` (refuse with a status, or
  finish first). Guard-Save must call `finish_recording(true)` through the existing
  before-clone/`history.record_snapshot` wrapper **before** saving/applying; guard-Discard
  must call `finish_recording(false)`. Add an explicit Finish/Discard dialog for a live take
  and make `Drop` finish or park it. Test: clean + fake live session → New/Open/Close prompts
  and Cancel preserves the session; dirty + live session → Save writes a project containing
  the committed clip; Ctrl+S mid-take does not report a take-less save.
- **Agents / status:** A4 (P0-1), A5 (P0), A7 (P1), A8 (P1-3), A10 (P0-1); parent-verified.
  Same class as prior synthesis P1-1/P1-2, still open and now reproduced by five independent
  lenses.

#### P0-2 — Takes are RAM-only and written non-atomically to their final path; a failed write destroys the performance

- **Where:** `crates/daw-engine/src/audio_input.rs:388-407` (`write_stereo_wav` calls
  `hound::WavWriter::create(path)` directly at the final path, unbuffered per-sample writes);
  `crates/daw-ui/src/recording.rs:391-392` (`session.take()` consumes the take before the
  write), `:647-680` (racy `!path.exists()` scan, then on a write error the samples are
  dropped with only a status), `:690-698` (`add_audio_clip` failure leaves an orphan WAV and
  no status), `:879-892` (recordings directory selection).
- **Confidence:** **Verified** for the direct/truncating write, the racy name scan and the
  drop-on-error path; **Likely** for the crash/disk-full consequences (static trace, no
  fault injection).
- **Reachable path:** Record audio → Stop when the destination is full/quota-limited/
  read-only, or kill/crash during the take. A truncated, unfinalised WAV remains at a
  plausible take name; the next retry takes a `-1` suffix. Two instances recording the same
  track name in the same second can collide. A file created between the `exists()` scan and
  `WavWriter::create` is truncated. Crash *during* recording loses the RAM buffer entirely;
  recovery snapshots serialize only `Project` and only when dirty
  (`project_files.rs:379-397`), so they can never contain a take.
- **Impact:** Unrecoverable loss of the performance precisely in the long-take/full-disk
  case; a failed write can also leave a truncated WAV at a usable-looking path. Long takes
  grow RAM unbounded and the de-interleave copy at Stop doubles peak memory.
- **Fix direction:** Write takes like project files: stage through `AtomicFile` in the
  recordings directory, wrap in `BufWriter`, `sync_all`, and commit with `overwrite=false`;
  iterate suffixes on `AlreadyExists` at commit rather than by a pre-scan. Retain the take
  (samples + rate + intended path + offset) in a parked/retryable state on failure; never
  drop the only copy. Stream long takes to a staging WAV or spill chunks. Test with a
  read-only directory/full device: no file at the final name, any existing destination
  byte-identical, retry after freeing space produces identical PCM.
- **Agents / status:** A4 (P0-2), A10 (P0-2), A5 (P2), A1, A9; parent-verified. Prior
  synthesis P1-3 still open.

### P1

#### P1-1 — Clip processing panics if the track is frozen while its render is running

- **Where:** `crates/daw-ui/src/clip_process.rs:199-214`: the staleness check uses
  `project.audio_clip(...)`, which still finds the original clip under a frozen track
  (`crates/daw-core/src/model.rs:1658-1663`), then `audio_clip_mut(...).expect("checked
  clip")` returns `None` because `audio_clip_mut` filters `!track.is_frozen()`
  (`model.rs:1666-1672`). `crates/daw-ui/src/track_render.rs:73-109` does not refuse Freeze
  while `clip_process.is_some()`; undo of an Unfreeze (`track_render.rs:75-85`) restores the
  frozen state and is a second trigger.
- **Confidence:** **Verified** — deterministic branch, parent re-read both accessors and the
  poll path. No runtime test was run, but the `expect` is unconditional once the equality
  check passes.
- **Reachable path:** Right-click an audio clip → Reverse/Normalize/Pitch (worker runs for
  seconds) → freeze that track, or unfreeze → Ctrl+Z to the frozen state, before the worker
  finishes. The clip remains in `track.audio_clips`, so the equality check passes;
  `audio_clip_mut` returns `None`; the UI thread panics on the next poll.
- **Impact:** Application crash; unsaved edits since the last save/recovery snapshot are at
  risk, and the processed temp file is lost.
- **Fix direction:** Treat `None` from `audio_clip_mut` as stale (drop the temp, increment
  `stale`, continue) instead of `expect`; additionally block Freeze while
  `clip_process.is_some()` or while the track is the recording target. Test: start a stub
  job, freeze the track, deliver its result, assert no panic and an unchanged project.
- **Agents / status:** A8 (P1-8), A10 (P1-1), A4 (adjacent stale-job path), parent-verified;
  prior synthesis P1-4 still open. Prior audits also caught the manual-Freeze trigger; the
  undo-of-Unfreeze trigger is an additional path.

#### P1-2 — Third-party CLAP instruments and effects load/process/GUI/teardown in-process; one bad plug-in can kill or wedge the DAW

- **Where:** Load: `crates/daw-ui/src/clap_sync.rs:253-262` (UI thread) →
  `crates/daw-engine/src/clap_host.rs:752` (`unsafe { PluginEntry::load(&path) }`),
  `:807-829` (`PluginInstance::new`, `activate`, latency read). Process: CPAL callback
  `host.rs:279-284` → `graph.rs:687-705` → `clap_host.rs:1525-1545`
  (`ensure_processing_started` / `processor.process`; the `Result` is `.ok()`-discarded).
  No `catch_unwind` exists in the workspace. GUI open is also on the UI thread
  (`clap_host.rs:949-969`). `start_failed` is latched and never reset/surfaced
  (`:1528-1531`); `log_issue_count` has no caller.
- **Confidence:** **Verified** mechanism (code + grep); crash/hang occurrence is
  plug-in-dependent (**Likely** for any buggy native `.clap`). A native segfault has P0
  consequence but is a known in-process-hosting limitation.
- **Reachable path:** Install any `.clap` under a search path, mount it, play. A panic in
  `process()` unwinds through the callback; a segfault kills the process; a hang blocks the
  audio thread forever. A returned start/process error silently renders dry or silent with
  no telemetry. Scan isolation (subprocess + 15 s kill + mtime blacklist) covers discovery
  only, which is false confidence.
- **Impact:** One plug-in can lose unsaved edits (recovery bounds, not prevents), freeze the
  UI/audio, or kill the app.
- **Fix direction:** Short term: `catch_unwind(AssertUnwindSafe(..))` around process/start/
  stop, latch a per-node failure flag, surface it in the track/insert UI, and make export
  refuse a failed node. Validate by instantiating + activating + one silent block in the
  scan worker. Long term: out-of-process hosting for third-party `.clap`. Document that
  native segfaults cannot be made safe in-process.
- **Agents / status:** A1 (P1-2), A3 (P1-2), A10 (P1-4), A5 (P2), A9; parent-verified.
  Prior synthesis P1-7 still open; the earlier "deferred by design" wording is not a fix.

#### P1-3 — CLAP lifecycle work is unbounded on the audio callback and partly moved to the UI thread

- **Where:** `crates/daw-engine/src/graph.rs:1217-1218` and `:1415-1416` drain the 512-slot
  command/CLAP queues with `while pop().is_ok()`; `:1504-1517` calls `stop_processing()` on
  the callback before retiring a node. `crates/daw-ui/src/clap_sync.rs:194-215` sends one
  detach per old slot and `:253-272` one mount per new slot; a full 16-track project with
  one instrument + four effects can queue ~80 detaches/mounts. `crates/daw-ui/src/main.rs:
  623-630` and `:249-254` drop `AudioHost` and clear `clap.mounted/instances`.
- **Confidence:** **Verified** code and queue sizes; dropout severity **Likely** for a
  plug-in whose `stop_processing` is non-trivial. No RT measurement was run.
- **Reachable path:** Open/close a project, undo/redo, load the demo, or reconnect audio
  while playback is running. The first callback pops the whole burst and can execute ~80
  third-party lifecycle calls before rendering a frame. Device switch/app exit drops the
  stream first; on ALSA/WASAPI the stream drop joins the worker, then
  `PluginInstanceInner::drop` calls `stop_processing` from the UI thread. On an asynchronous
  teardown, `PluginInstance::drop` can leak the Arc.
- **Impact:** Click/dropout at project switches; a plug-in that blocks in `stop_processing`
  stops audio. A thread-affine plug-in can crash/wedge on device switch or quit; an
  asynchronous teardown leaks plugin resources.
- **Fix direction:** Budget lifecycle work per callback (N node swaps/detaches, M total
  commands, fixed-size deferral queue preserving order) and spread UI sync over frames.
  Before dropping `AudioHost`, enqueue `SetNode{None}` for every mounted slot, drain with a
  bounded wait until the audio thread returns each node, and only then drop the stream. Add
  a test plugin that records the thread/order of start/stop/deactivate/destroy.
- **Agents / status:** A1 (P1-1 and P1-2), A10 (P1-5/P2-9), A3, parent-verified. Prior
  P2-3/P1-7 overlap; the ~80-call worst case and the UI-thread teardown are new evidence.

#### P1-4 — Project load silently truncates over-limit content and marks the truncated result clean and saved

- **Where:** `crates/daw-core/src/model.rs:970-1196` (`Project::sanitized`):
  `tracks.truncate(MAX_TRACKS)` `:971`; invalid CLAP configs dropped `:1108-1119`;
  `param_automation.truncate(MAX_PARAM_LANES)` `:1138`; return-track clips/audio/frozen/
  instrument/sends cleared `:1145-1153`; excess returns demoted after that clearing
  `:1156-1164`. `from_json` sanitizes and returns no report (`:1204-1207`). The UI Open path
  (`crates/daw-ui/src/project_files.rs:216-224`) calls `replace_project(..., dirty=false)`,
  which sets `saved_project = Some(project.clone())` and `is_dirty = false`
  (`:250-251`), then the next Save rewrites the file without the dropped content.
- **Confidence:** **Verified** — every limit is a silent mutation; the Open path passes
  `dirty = false`.
- **Reachable path:** Open a project saved by a build/configuration with higher limits (the
  sibling `f8258ab` line), a hand-merged/foreign JSON, or any file that legitimately exceeds
  16 tracks / 4 inserts / 8 param lanes / 4 returns, or has clips on a return. Status says
  "Opened", the title has no `*`, and Ctrl+S permanently deletes the dropped content. There
  is no `format_version` field to warn on newer files.
- **Impact:** Silent, permanent arrangement loss on a routine Open→Save; the save reports
  success.
- **Fix direction:** Return a repair report from `sanitized()` (counts of tracks/effects/
  lanes/returns dropped, clips cleared, IDs repaired, values clamped); surface it in a
  persistent warning and mark the project dirty when anything was dropped. Add
  `format_version` (default 1, warn/refuse when newer). Test: 17-track JSON opens with a
  warning and a dirty title, and a 5-return/5-effect/9-lane fixture reports each count.
- **Agents / status:** A5 (P1), A10 (P1-2), A4 (P2-7), A9, parent-verified. Prior synthesis
  P1-5 still open; the no-version/forward-compat half is A5's separate P1 (also covered by
  P2-1).

#### P1-5 — A non-finite plug-in value or pasted float can be saved as JSON `null`, producing a project that cannot be reopened

- **Where:** `crates/daw-core/src/model.rs:739-749` (`ParamLane.min/max` are `f64`),
  `:1215-1219` (`save_to_file_with_overwrite` serializes without sanitizing);
  `crates/daw-ui/src/clap_ui.rs:610-622` copies `p.min_value`/`p.max_value` straight from
  the plug-in and `lane.normalize(p.value)` can be NaN; `crates/daw-engine/src/clap_host.rs:
  1060-1072` does not finite-check plug-in-supplied bounds/values. Clipboard audio clips
  bypass sanitization (`crates/daw-ui/src/clipboard.rs:227-233`); serde parses `"gain":
  1e39` as a finite f64 and casts it to `f32::INFINITY`.
- **Confidence:** **Verified** mechanism — `serde_json` writes NaN/±∞ as `null` and
  deserializing `null` into `f32`/`f64` fails with "invalid type: null". Reachability is
  **Likely** (needs a misbehaving/malicious plug-in or crafted clipboard). No repro binary
  was run in this pass; the serialization/deserialization behaviour is from the pinned
  `serde_json` source.
- **Reachable path:** Mount a plug-in reporting NaN/∞ for a parameter range/value → click
  its automation button → Ctrl+S reports "Saved"; the file contains `null`. On restart the
  project fails to open, and a recovery snapshot taken afterwards has the same null. Or
  paste an audio clip whose `gain`/offset was `inf`/NaN and save. The in-memory project
  survives only until restart.
- **Impact:** Total project loss on the next open, from a save that reported success.
- **Fix direction:** Validate every float before serialization (`Project::sanitized_for_
  save` or a pre-write pass), mapping non-finite to the field default or aborting the save
  with an actionable field name. Sanitize pasted clips and plug-in-supplied param bounds/
  values at creation. Add save→reload round-trip tests injecting NaN/±∞ into volume, pan,
  ADSR/filter, master FX, automation points/curves, param lanes, audio gain/offset/duration,
  plus a clipboard `gain: 1e39` fixture.
- **Agents / status:** A5 (P2, full mechanism), A9 (adjacent `sanitize_sample`), parent and
  a concurrent audit independently flagged it. New at this level of severity.

#### P1-6 — Export/bounce/freeze have no watchdog, progress or bounce cancel; plug-in tails are collected but ignored

- **Where:** `crates/daw-ui/src/plugin_worker.rs:175-186` calls
  `child("--render-wav", ..., None, cancel)`; `render_track` passes `cancel: None`
  (`:153-173`), while scans get a 15 s deadline (`:33,212`). `crates/daw-ui/src/
  track_render.rs:90-93` holds a single job slot, `:124-133` spawns a thread with no abort
  handle; `:115-122` uses `ExportConfig::default()` (tail 1.5 s), and `:193-218` makes that
  tail the clip length. `crates/daw-engine/src/export.rs:95-104` defaults 1.5 s, `:286-291`
  clamps 0–10 s, `:391` renders exactly `tail + output_latency`. `PluginTail` is stored
  (`clap_host.rs:457,505`) and `tail_changed` is set (`:643-647`) but never read; no
  `PluginTail::get` exists; built-ins register no tail (`daw-plugins/src/framework.rs:
  233-241`).
- **Confidence:** **Verified** for the missing deadline/read/registration and the length
  arithmetic; audible cut **Likely** (needs a render/listen).
- **Reachable path:** Any plug-in that hangs in `process()`/activation during a mix export
  or Bounce/Freeze; the parent spins forever with only a spinner. Closing the export dialog
  removes the only Cancel; window-close is refused while the render runs. Freeze/bounce has
  no Cancel at all, holds the slot, and switching projects drops the receiver but leaves the
  worker child running. Separately, export a song with a 100 %-wet built-in Reverb/Delay:
  the default 1.5 s tail cuts the decay; a freeze/bounce adds 1.5 s of tail into the
  arrangement, and a later FullSong export is 1.5 s longer (8.0 s song → 9.5 s / 18,240
  ticks at 120 BPM).
- **Impact:** App wedge/force-kill; exported/frozen audio ends mid-decay; freeze redefines
  the song end by +0.75 bar and propagates the error into later exports. The destination
  WAV itself stays intact (`AtomicFile`), but staging orphans remain.
- **Fix direction:** Pass a real launch/idle deadline (reset by a progress heartbeat), have
  the child write `{frames_written,total}` atomically, show real progress, and kill on
  no-progress. Thread the cancel flag through bounce/freeze with a Cancel button reachable
  while the dialog is closed. Implement `PluginTail` for Reverb/Delay and take
  `max(user_tail, built-in decay, reported tail)`; for bounce default to 0 tail and for
  freeze do not let the tail extend `FullSong` bounds. Test with a hanging mock worker and
  a 3 s reverb: no hang, non-zero output beyond the old 1.5 s point, exact final length.
- **Agents / status:** A3 (P1-1), A4 (P1-2), A6 (P2-3), A10 (P2-2/P2-6), A9; parent-verified.
  Prior synthesis P2-1/P2-2; A3 elevates the tail cut to P1 because the stock reverb at
  Size 1.0 is cut at −7.2 dB. A10 re-rates the pair P2; the watchdog and stock-reverb cut
  are retained as P1 here.

#### P1-7 — Any latency change or seek resets every compensation line to silence, dropping up to the new delay length of audio

- **Where:** `crates/daw-engine/src/fx.rs:31-49` (`CompensationDelay::process` resets
  cursor/`primed` whenever `delay != frames`; emits zeros until primed);
  `crates/daw-engine/src/graph.rs:709-718` (`track_compensation`),
  `:755-760` (`return_alignment`), `:328-335` (`reset_compensation`);
  `:1265-1273` calls `reset_compensation` on `StopAndRewind`/`SeekTick`. Mounting/removing/
  bypassing a node changes `latencies()` (`graph.rs:245-283`) with no priming/crossfade;
  `drain_clap_commands` `:1415-1455` and `SetBypassed` `:1443-1453` apply the change.
- **Confidence:** **Verified** code; audible duration **Likely** (needs a listen). At 37
  samples the gap is 0.8 ms; at 4,096 it is 85 ms; at the 65,536 per-plugin cap it is
  1.365 s; at the 131,072 chain cap it is 2.73 s.
- **Reachable path:** While playing, add/bypass/remove a latent insert or instrument, or
  seek/stop then play with one mounted. `SetNode` is drained on the next callback; the
  compensation values change and every affected line resets; the mix loses the new delay
  length at the transition. On seek, every line is reset even if the latency is unchanged.
- **Impact:** An audible hole on a routine edit, and up to seconds of silence on
  play-after-seek with a high-latency plug-in; a bypass toggle can make the mix jump
  forward/back by L. The UI only warns when the chain exceeds the cap, not for this.
- **Fix direction:** On a latency change, pre-roll the new delay from audio already in
  flight (copy the tail of the old line / render L frames and discard), or crossfade old/new
  alignment over one block. On seek/play, render `total_latency` frames of pre-roll before
  exposing output, or prime from audio before the seek point. Keep bypassed plug-in latency
  in the PDC total to avoid a change on bypass. Test with a 37-sample fixture: mount
  mid-render and assert no zero-run longer than one block on a non-plugin track; seek with
  4,096 and compare the first block to a dry reference.
- **Agents / status:** A3 (P1-3), A2 (adjacent latency-cap export), parent-verified. Prior
  audits reported the reset behaviour as P2; the worst-case listenable gap and the
  bypass/seek paths justify P1 here.

#### P1-8 — Undo/redo/history-jump during a take is unguarded; the take can be lost or placed against a different project

- **Where:** `crates/daw-ui/src/main.rs:881-936` (`perform_undo`, `perform_redo`,
  `jump_history` have no `recording.session` check; only seek is guarded at `:2167` and
  `piano_roll.rs:2416`). Loss paths: `recording.rs:392` (`session.take()` consumes the
  session), `:452-476` (MIDI `add_clip` → `None` → bare `return false`), `:673-698`
  (audio writes the WAV **before** `add_audio_clip`; failure returns `false` with no
  status, leaving an orphan). `perform_undo` also calls `release_all_live_inputs`
  (`main.rs:887`), which clears held keys without recording matching note-offs.
- **Confidence:** **Verified** code; final loss requires the undo target to be absent/frozen
  at Stop.
- **Reachable path:** Record a MIDI/audio take → Ctrl+Z / Edit ▸ History / palette Undo
  while recording → Stop/Space. Undoing an "add track" removes the target; undoing an
  "unfreeze" restores `frozen`; both make `add_clip`/`add_audio_clip` return `None`. Undoing
  an unrelated edit changes the tempo map under the session.
- **Impact:** Silent loss of the MIDI take; an orphan WAV and no clip/message for audio;
  takes placed on the wrong content or timed against a different map.
- **Fix direction:** Refuse undo/redo/jump while `session.is_some()` with a status (mirror
  the seek/delete guards), or finish the take first. Always surface `add_clip`/
  `add_audio_clip` failures in the finish paths. Test: fake session + one history entry +
  `perform_undo` → session/project unchanged and status set; finish with a deleted target
  asserts an error and no silent orphan.
- **Agents / status:** A4 (P1-1), A7 (P1), A8 (P1-2), A10 (P0-1); parent-verified. Prior
  synthesis P1-2 still open.

#### P1-9 — Loop and tempo can be re-enabled/changed mid-take, destroying the take's timing

- **Where:** `crates/daw-ui/src/recording.rs:349` disables only the **engine** loop
  (`Command::SetLoopEnabled(false)`); `project.transport.loop_region.enabled` stays true.
  `crates/daw-ui/src/main.rs:846-852` sends the saved loop flag on every
  `sync_project_to_engine`; `:881-936` (undo), `:723-793` (duplicate track/add return),
  `project_files.rs:757-768` (MIDI import), `track_render.rs:262` (freeze/bounce poll) and
  `command_palette.rs:207-210` call it. `timeline.rs:2403-2411` (ruler Shift+drag),
  `piano_roll.rs:1958-1971` (piano ruler) and `timeline.rs:3167-3173` (Ctrl+L Loop
  Selection) re-enable the loop directly; only the transport toggle is disabled during
  recording. `recording.rs:922-934` (`heard_tick`) extrapolates linearly and never wraps.
  Tempo edits: `transport.rs:528-544` (BPM DragValue) and tempo-lane point drags are not
  gated; `recording.rs:682-689` computes the take length from the **final** map, and
  `:922-934` maps event time with the current map.
- **Confidence:** **Verified** mechanism; audible/timing impact **Likely** for a live take.
  A4/A8 independently traced the loop path; A2 supplied the numeric wrap example.
- **Reachable path:** Default demo (loop enabled) → Record → Ctrl+Z / duplicate a track /
  add a return / import MIDI / freeze another track, or Shift+drag a new loop / Ctrl+L.
  Full sync re-sends `SetLoopEnabled(true)`; the engine wraps. MIDI notes after the wrap get
  `rel = now_tick.saturating_sub(start_tick) == 0` and cluster at the take start; audio
  after the wrap is spliced end-to-end and no longer aligns. A tempo drag during the take
  makes the committed audio clip's tick length reflect the final BPM (10 s at 120 BPM then
  10 s at 60 BPM = 30 beats heard, but the final-map length is 20 beats; 9,600 ticks short).
  Count-in uses one scalar BPM (`metronome.rs:83-92,145-166`) while the UI flash uses the
  live map, so a tempo change during count-in desynchronises clicks and flash.
- **Impact:** The take is recorded but musically wrong: notes pile at the start or land
  past the loop, audio is time-shifted, and exports bake the error. No warning.
- **Fix direction:** Make the session authoritative for loop state: set
  `loop_region.enabled = false` in the model at record start without a history step, or make
  `sync_project_to_engine` emit `SetLoopEnabled(false)` while `session.is_some()`, restoring
  at finish. Gate ruler/Ctrl+L loop edits and BPM/tempo-lane edits during a session. If
  looping during recording is intentional, make `heard_tick` wrap and split the take at the
  wrap. Test: start a fake session, call sync/undo, assert the queued loop command is false;
  record across a wrap, assert notes/audio land at the heard position or the action is
  refused.
- **Agents / status:** A4 (P2-1/P2-2), A8 (P1-1), A2 (P2-3/P2-4), A7; parent-verified. New
  depth; prior synthesis only noted the armed-only CC64 path and loop re-enable indirectly.

#### P1-10 — Input stream death and 4-second ring overflow silently truncate or splice a take; `AudioInput::error_count` is never read

- **Where:** `crates/daw-engine/src/audio_input.rs:15-16` (`BUFFER_SECONDS = 4`),
  `:174-177` (ring full → count `dropped` and skip the frame; no silence inserted),
  `:130-138` (`dropped_frames`), `:134-138`/`:197-215` (stream error callback increments an
  atomic; `error_count()` has no production caller — parent grep: zero callers);
  `crates/daw-ui/src/recording.rs:630-635` reads only `dropped_frames` at Stop,
  `:707-712` reports the total only in the final status. Count-in simply `discard()`s
  (`:588-590`), so an overflow there is invisible until the post-take count.
- **Confidence:** **Verified** for the unread error counter and skip-not-pad overflow;
  **Likely** for the audible effect of a real unplug/driver death (device-dependent, not
  reproduced).
- **Reachable path:** UI stall >4 s during an audio take (large Save, clip normalize/export
  snapshot, OS pause) → the ring overflows, later audio is spliced earlier and the take is
  permanently shorter/shifted with only a final "N frames lost" message. Unplug the input
  or hit a driver error mid-take → the callback stops, no frames arrive, the take ends short
  and `error_count` is never inspected. Engine/output death leaves the UI session running
  against a stale playhead while input keeps being captured.
- **Impact:** Missing segments become a permanent timing shift of everything after the gap;
  a dead input produces a silently short take; no in-flight warning.
- **Fix direction:** On each drain, compare `dropped_frames()` with the last seen value and
  insert that many stereo silence frames before the new audio (preserves timeline
  position), and surface a live warning. Read `error_count()` in `poll_recording`; on an
  increase abort or mark the take damaged, and stop automatically if no frames arrive for a
  timeout. Route the error to Audio & MIDI Settings, not only a transient status. Test by
  filling the ring past 4 s without draining; the committed PCM must contain silence for the
  missing interval and keep its timeline position.
- **Agents / status:** A4 (P1-3), A2 (P3 monitor-only drift), A10 (P2-1 re-rated), parent-
  verified. Prior synthesis P2-8 (memory) and P2-16 (Escape) overlap; the error-count and
  splice mechanisms are new. Retained as P1 because a silent short/spliced take is data
  corruption, not just a UX warning.

#### P1-11 — `replace_project` leaves an in-flight clip-process job running; an old edit can be applied to a newly opened project

- **Where:** `crates/daw-ui/src/project_files.rs:259-260` resets `media_loader` and
  `track_render` but **not** `self.clip_process`; `crates/daw-ui/src/clip_process.rs:168`
  stores the job, `:173-235` polls it and applies outputs by matching
  `self.project.audio_clip(track_id, clip_id) == Some(&output.clip)` (`:199-202`), then
  `keep()`s the file and rewrites `file_path` (`:203-218`). The job is otherwise only
  initialized in `DawApp::new` (`main.rs:211-212,313`) and polled every logic frame
  (`main.rs:1309`).
- **Confidence:** **Verified** static trace; the collision condition is content/ID equality
  in the new project, which is easy to hit by reopening the same file or the stock demo.
- **Reachable path:** Select an audio clip → Reverse/Normalize/Pitch → immediately File ▸
  Open the same project (clean, so no guard), or Open Demo after processing a demo clip.
  The old worker finishes after `replace_project`; the new project contains a clip with the
  same `(track_id, clip_id)` and identical `AudioClip`, so the stale check passes and the
  new project's clip is rewritten to the old render, with an undo snapshot and a dirty flag.
- **Impact:** A project the user just opened is silently modified by an edit requested for
  the previous project; saving persists the wrong audio. The only signal is a normal
  "Reversed …" status after the switch.
- **Fix direction:** Clear `self.clip_process` in `replace_project` (drop the receiver; the
  worker's send fails and its `TempPath` is deleted), or stamp every async job with a
  project/session generation and ignore outputs whose generation differs. Apply the same
  token to future async edits (`track_render` is cleared today but has no token). Test:
  inject a job, replace the project with one containing the same clip, poll, assert the new
  project is unchanged and the temp is cleaned.
- **Agents / status:** A4 (P1-4), A8 (P2-4), parent-verified. New this pass.

#### P1-12 — Stateless CLAP parameters lose edits and undo silently; native-GUI edits bypass history and redo lacks a pre-snapshot

- **Where:** `crates/daw-engine/src/clap_host.rs:850-863` (`save_state` returns `Ok(empty)`
  when the plug-in has no CLAP `state` extension); `crates/daw-ui/src/clap_sync.rs:142-152`
  records only non-empty/different blobs, `:221-251` short-circuits equal/empty blobs before
  `load_state`; `crates/daw-ui/src/clap_ui.rs:727-746` records a step and sends `SetParam`
  regardless. Native GUI changes: `clap_sync.rs:49-57` takes `state_dirty`,
  `:116-119` calls `snapshot_clap_states_into_project()` + `update_dirty_state()` with no
  `record_snapshot`; `main.rs:895-905` (`perform_redo`) does not snapshot live state, unlike
  undo (`:883`).
- **Confidence:** **Verified** for the stateless no-op and the missing history call;
  occurrence of native `mark_dirty` and of stateless third-party plug-ins is plug-in-
  dependent (**Likely**).
- **Reachable path:** Mount a stateless CLAP → drag a parameter → Ctrl+Z: the engine keeps
  the dragged value, the cache stays stale, and save loses it. Or open a plug-in's own
  editor → turn a knob → Ctrl+Z: the tweak has no step; undo absorbs it into the previous
  step, and undo → GUI tweak → redo discards the tweak. A plug-in that never marks dirty
  can lose GUI edits on close without the project becoming dirty.
- **Impact:** Undo/redo lie about plug-in state; parameter edits and presets silently
  revert or persist incorrectly.
- **Fix direction:** Track per-instance `supports_state`; when unsupported, snapshot all
  `list_params` values into the history side-channel and replay them on undo/redo (or
  refuse to record and warn). When a live state blob changes, snapshot the pre-change
  project and push a discrete step (clearing redo). Mirror the pre-redo snapshot in
  `perform_redo` and positive `jump_history`. Test with a mock stateless instrument and a
  fake state-changing instance.
- **Agents / status:** A8 (P1-5/P1-6), A3 (P1-4), parent-verified. Prior synthesis P2-14
  still open; A8/A3 elevate the user-visible loss.

#### P1-13 — Hardware All-Notes-Off / sustain never correctly reaches CLAP instruments; built-ins ignore CC64

- **Where:** `crates/daw-engine/src/graph.rs:1199-1212` (hardware `AllNotesOff`: clears the
  synth damper and sends note-offs for still-held pitches only; no CC64=0/choke to the
  CLAP rack), contrast UI panic `graph.rs:1231-1234` → `queue_all_notes_off`
  (`clap_host.rs:1398-1418`, choke + CC64-up, MIDI-dialect only). CC64-down is forwarded to
  the **armed** track only (`graph.rs:1179-1188`) while note-offs route to the originating
  track (`:1167-1176`); the built-in framework has no CC64 case
  (`daw-plugins/src/framework.rs:553-566`) while the built-in synth sustains
  (`synth.rs` damper). `midi_in.rs:82` maps CC120/123/System Reset to `AllNotesOff`.
- **Confidence:** **Verified** code; audible outcome **Likely**.
- **Reachable path:** Pedal-latched note in a third-party instrument → hardware CC120/123/
  System Reset → latched voices ring until pedal-up. Arm-switch between note-on and
  pedal-down misroutes sustain. On FM Keys/Drums sustain does nothing.
- **Impact:** The emergency stop fails for exactly the stuck-note cases users panic about;
  mounting FM Keys breaks a working sustain workflow.
- **Fix direction:** On hardware `AllNotesOff`, send per-instrument latched note-offs +
  `CC64=0` **without** choke (sequencer notes must survive), broadcast CC64-down to tracks
  holding live notes, and add a framework damper latch. Test: CC64 + key-up + hardware
  CC123 → silence, sequenced drone unaffected.
- **Agents / status:** A1 (P1-6), A3 (P2-10), A10 (P1-3), parent-verified. Prior synthesis
  P1-6 still open.

#### P1-14 — Freeze/bounce audio is committed with `follow_tempo: false`, so a later tempo change makes the frozen track drift against the project

- **Where:** `crates/daw-ui/src/track_render.rs:206-218` (freeze creates an `AudioClip` with
  `follow_tempo: false`), `:243-249` (bounce uses `add_audio_clip`, whose default is also
  `follow_tempo: false`); `crates/daw-core/src/model.rs:415-440` (`AudioClip::retime` keeps
  `duration_secs` and recomputes the tick length from the **new** tempo), `:880-894`
  (`retime_audio_for_tempo` includes `track.frozen`).
- **Confidence:** **Verified** code and arithmetic; audible outcome **Likely** (needs a
  listen).
- **Reachable path:** Freeze/Bounce a track, then drag BPM or add/move a tempo point. At
  120→60 BPM the frozen 4-bar performance still plays in 9.5 s (1×) while the project 4 bars
  now take 16 s; it is 2× the project tempo and ends early. The same track unfreezes
  correctly, so the error is silent while frozen.
- **Impact:** Silent wrong audio after a common tempo edit; any export bakes the misaligned
  mix. (Freeze also bakes the 1.5 s default tail; see P1-6.)
- **Fix direction:** Mark frozen/bounced clips `follow_tempo: true` when committing the
  render (the render already reflects the tempo map), or invalidate/warn on tempo edits
  while frozen and prompt to unfreeze. Test: freeze 4 bars @120, change to 60, assert the
  frozen clip's musical span remains 4 bars/16 s, not 9.5 s/9,120 ticks.
- **Agents / status:** A2 (P2-1), parent-verified. New this pass; A2 rated it P2, elevated
  here because the drift is silent wrong audio on a routine tempo edit and propagates into
  export. Overlaps the freeze-tail arithmetic in P1-6.

#### P1-15 — One non-finite or huge-finite sample can permanently poison built-in Chorus/Compressor/Reverb

- **Where:** `crates/daw-plugins/src/chorus.rs:97-98,103-104` (buffer write/read, no finite
  guard); `compressor.rs:83-95` (`reduction` update, no finite recovery);
  `reverb.rs:143-169` (predelay/comb/allpass state, no finite clamp);
  `crates/daw-engine/src/fx.rs:522-541` (master reverb input/comb state). Host sanitizer:
  `clap_host.rs:1552-1566` only maps non-finite to 0; finite magnitudes pass through.
  `audio_file.rs:226-232` clamps decoded audio to ±16, so the two `sanitize_sample` helpers
  disagree.
- **Confidence:** **Verified** code + IEEE-754 transition trace. In-app reachability is
  mitigated for NaN from CLAP nodes; standalone `.clap` is unmitigated, and huge finite
  output from any CLAP node is preserved in-app.
- **Reachable path:** A third-party CLAP effect emits `1e38`; the built-in Reverb's
  `(dry_l + dry_r) * 0.015` overflows the comb loop to `Inf`, and the master reverb's wet
  output is zeroed while its comb store stays dead. A single NaN in Chorus (standalone or a
  future graph change) recirculates forever even at Feedback/Mix 0; one `Inf` in Compressor
  turns `reduction` into `NaN` permanently (`Inf − Inf`), silencing the track.
- **Impact:** A track/return or master reverb becomes permanently silent/NaN until the
  instance is reset/removed; float exports can carry huge finite values. This is a
  wrong-audio/lifecycle defect, not a crash.
- **Fix direction:** Sanitize once centrally in `BuiltinProcessor::process` before the
  kernel: non-finite → 0 and clamp effect input to a sane finite ceiling (e.g. ±4). Add
  state recovery (`if !reduction.is_finite() { reduction = 0.0 }`), finite-clamp Chorus/
  Reverb stores, and use one shared sanitize policy for decode, CLAP output and effects.
  Test a stream `[0.9, NaN, Inf, 1e38, 0.9, …]` followed by 1 s of finite audio; assert
  every output finite and identical to a no-event reference.
- **Agents / status:** A6 (P1-1), A9 (P1), A3 (P3 partial), A10 (P3 re-rated), parent-
  verified. Prior synthesis P3 rated this lower because in-app ingress was narrow; A6/A9
  show the huge-finite path and the master reverb overflow.

#### P1-16 — MIDI import/export silently discards controllers, pitch-bend, meter/channel identity, and swaps durations of overlapping same-pitch notes

- **Where:** `crates/daw-core/src/midi.rs:108-136` (only NoteOn/NoteOff and Tempo/TrackName
  read; CC, pitch-bend, programme change, aftertouch, SysEx and time signature hit
  `_ => {}`), `:140-154` (unclosed NoteOn fabricated as 1 tick), `:156` (tracks with no
  notes dropped), `:117-131` (FIFO same-key pairing), `:186-302` (export writes notes/
  tempo/time signature only), `:193-194` (denominator → `trailing_zeros`: 12→4, 6→2, 3→1),
  `:231` (channels reassigned by track index). Tempo adoption
  (`model.rs:1550-1594`) checks only existing notes and tempo points, not audio.
- **Confidence:** **Verified** code; prior repro confirmed CC1/99, bend, program 42 are
  gone and overlapping 1920/480 become 960/1440. Round-trip test covers only non-overlap
  notes and tempo.
- **Reachable path:** Import a `.mid` with sustain/CC/pitch-bend/program changes or a 6/8/
  12/8 meter; the performance imports as plain notes, the meter is ignored, and overlapping
  same-pitch durations are swapped. Export then re-import changes durations and drops
  meter/audio/automation with no caveat.
- **Impact:** Silently wrong musical performance/meter on import; an exported `.mid` is not
  a faithful project representation; users cannot tell what was lost.
- **Fix direction:** Add loss accounting to `ImportedMidi` (CC/bend/program/SysEx counts,
  source time signature) and surface it; adopt the file's meter when the project has no
  musical content (notes or audio); pair same-key overlaps LIFO or assign voices to distinct
  channels; reject/quantize non-power-of-two denominators explicitly. Test CC/pitch-bend,
  6/8 and 12/8, CC-only track, and an overlap round-trip.
- **Agents / status:** A5 (P1), A2 (P3-6), A10 (P2-8), parent-verified. Prior synthesis
  P2-6 still open; A5's overlap-duration swap is new evidence.

#### P1-17 — `same_file` I/O errors on any referenced media/plugin path block Save, Save As and export even when the destination is fine

- **Where:** `crates/daw-ui/src/project_files.rs:1153-1181` (`check_destination` does
  `if paths_refer_to_same_file(destination, input)?` for every media/plugin input);
  `crates/daw-core/src/file_io.rs:46-55` (only `NotFound` becomes `Ok(false)`; every other
  `same_file` error propagates); `crates/daw-engine/src/export.rs:505-530` (same shape);
  `project_files.rs:300-301` (`check_destination(...).and_then(save)`).
- **Confidence:** **Verified** code; trigger **Likely** for a permission/offline-share/EIO
  error on an existing path.
- **Reachable path:** A project references media or a CLAP bundle on a network/FUSE share
  that goes offline, or a file whose read permission was removed. Ctrl+S fails with
  "Permission denied"; Save As to a different directory also fails because the same input
  list is checked. Missing files are handled (`NotFound`), so this is specifically
  "exists but cannot be stat/opened".
- **Impact:** An unrelated unreadable reference prevents committing any project edits;
  quitting loses edits (recovery only if dirty and recent).
- **Fix direction:** Treat any `same_file` error other than `NotFound` as "not the
  destination" and continue (optionally warn once), or only compare inputs whose metadata
  opened successfully; keep hardlink/symlink protection for readable files. Test a
  `chmod 000` reference must not make `finish_save` fail.
- **Agents / status:** A5 (P1), parent-verified. New this pass.

#### P1-18 — Fader/pan automation is read at the global longest chain latency for every track, shifting automation on shorter-latency tracks

- **Where:** `crates/daw-engine/src/graph.rs:390-451`: `latencies()` returns the global
  `(track_latency, return_latency)` maxima (`:399`); every non-return track's fader/pan
  automation uses `fader_delay = track_latency` (`:405-409`) and every return uses
  `track_latency + return_latency`, regardless of that track's own chain. The fader is
  applied after the track chain but before `track_compensation` (`:709-760`), so its input
  content is at `S − own_chain`, not `S − global_max`. The existing latency test
  (`graph.rs:1761-1836`) uses only a track and return whose chains *are* the maxima, so it
  cannot see the discrepancy.
- **Confidence:** **Likely** — deterministic arithmetic, mechanism Verified by tracing the
  render-stage order; audibility depends on a latent plug-in and the automation shape.
- **Reachable path:** Mount a CLAP plug-in reporting 65,536 samples of latency on one track;
  leave another track with no/short inserts and put a volume/pan fade on it. The short
  track's fader reads the lane 65,536 frames (1.37 s at 48 kHz) away from its content, so
  the fade starts/completes 1.37 s late relative to its audio. A return fader is offset by
  `return_latency − its own effects`; the error grows with `MAX_CHAIN_LATENCY` (131,072) and
  track+return total (up to 262,144).
- **Impact:** Volume/pan automation is out of time with the audio on every track whose chain
  is shorter than the longest one; freeze/stem/export renders inherit the shift. A 1.37 s
  automation error is clearly audible on a fade.
- **Fix direction:** Compute the fader delay from that track's own `track_latencies`
  (`instrument + effects` for instrument tracks; `effects` for returns) instead of the
  global maxima, while leaving insert-stage delays as they are. Test two tracks, one with
  37 samples and one with none, and assert the no-chain track's requested delay is 0 (or
  render a ramp and compare it to a no-plugin project); add the analogous return case.
- **Agents / status:** A10 (P1-8), parent-verified mechanism. New this pass; distinct from
  the compensation-reset gap (P1-7).

### P2

#### P2-1 — Project/recovery/MIDI reads are unbounded before validation; decoded-audio and take memory have no aggregate budget

- `crates/daw-core/src/model.rs:1223-1226` reads the whole project with `read_to_string`;
  `project_files.rs:581-583` reads the whole recovery snapshot; `midi.rs:180-183` reads the
  whole `.mid`. `sanitized()` caps only tracks/effects/lanes/returns after full parse; notes
  per clip, clips per track, automation points, markers, tempo points and `state_blob` bytes
  are uncapped (`model.rs:970-1196`). `AudioBufferCache` (`audio_file.rs:286-290,377-395`)
  retains every referenced decoded buffer (512 MiB per-clip cap, no global budget) plus
  tempo-stretched copies; `compile_sequence` (`model.rs:2058-2147`) expands/sorts all notes
  on open. **Impact:** OOM/freeze on opening a crafted/shared project or a project with many
  large media files, with the previous project's unsaved edits at risk. **Fix:** reject
  files above a generous size cap before reading; add count caps to `sanitized()` with a
  repair report; byte-budget/LRU the audio caches; test a 1M-note clip and a 5 MB
  `state_blob` are rejected/capped without multi-GB allocation. (A5, A9, A10; parent-
  verified.)

#### P2-2 — The “at least one instrument track” invariant is broken by load and by track deletion

- `model.rs:972-997` adds a track only when `tracks` is empty; `:1155-1164` converts only
  returns **beyond** `MAX_RETURNS`; `delete_track` (`:1531-1544`) refuses only `len <= 1`.
  A JSON with one return track loads with zero instrument tracks; in-app, 1 instrument + 1
  return → delete the instrument (UI caller `main.rs:2126-2131` has no instrument guard).
  `add_clip`/`add_audio_clip` then refuse everywhere, recording to the only track is dead,
  and the state round-trips. **Fix:** if no instrument track exists, convert the first
  return or append one; refuse deleting the last instrument. **Impact:** unusable project
  until the user manually adds a track. (Concurrent audit + parent-verified.)

#### P2-3 — Saving a project deep-clones every `Shared<Track>`, defeating the CoW design

- `project_files.rs:277-299`: `let mut saved = self.project.clone()` (Arc bumps), then
  `&mut **track` for every track to rewrite paths → `Shared::deref_mut` → `Arc::make_mut`
  (`shared.rs:54-57`) clones every track even when no path changes. The cloned project is
  then serialized to a second full JSON string while the live project is alive. **Impact:**
  peak memory roughly doubles on Save; 16×100k-note tracks ≈ 51 MB of notes alone, plus
  clips/strings/state blobs; Save is synchronous on the UI thread. **Fix:** rewrite paths
  without owning the project (or clone only tracks that contain a path under the
  destination), and test a 16×100k-note save's peak allocation. (A9 P2; parent-verified.)

#### P2-4 — Always-on per-frame work: status-bar selection summary is O(notes × selected); arrangement previews paint every note of every visible clip

- `status_bar.rs:220,234-238` calls `piano_roll.selection_summary` every frame;
  `piano_roll.rs:230-239` scans every note in the open clip and runs
  `selected_notes.contains(&n.id)` per note, then allocates a pitch `Vec`. With 100k notes
  and select-all this is 10^10 comparisons per frame. `timeline.rs:1655-1688` folds every
  visible MIDI clip twice (min/max pitch, then one `line_segment` per note) with no note
  culling; a 100k-note clip is 100k segments/frame, 16 clips = 1.6M/frame before
  tessellation. **Impact:** dense imported MIDI makes the always-on status bar / arrangement
  the primary UI cost; frame rate collapses. **Fix:** maintain selection membership/
  summary incrementally; precompute per-clip note-preview bins or cull by x-range; cache
  min/max pitch; add headless paint-count/frame-time tests. (A9 P2; parent-verified.)

#### P2-5 — Drag-time sequence recompilation and UI command backlogs are unbounded

- Every dirty frame during a piano-roll/timeline drag sends `SwapPreparedSequence`
  (`main.rs:717-720`); `model.rs:2058-2146` compiles/sorts the whole project, and
  `engine_commands.rs:10-42` coalesces only against `pending.back()`, so interleaved
  `SetTrack*`/notes can retain a whole-project event Vec per frame. `graph.rs:1218` drains
  the 512-slot ring in one callback. **Impact:** a transient audio stall turns a drag into
  unbounded UI memory growth, then a burst of 512 whole-sequence swaps; even healthy
  playback recompiles all notes per frame. **Fix:** coalesce any queued sequence swap, cap
  the pending queue by count/bytes, throttle sequence compilation during gestures with a
  final sync, and add a stalled-ring test. (A1, A9; parent-verified.)

#### P2-6 — Held keys repeat into toggles and can flood the 100-entry undo history

- `keyboard_input.rs:36,48-65`, `timeline.rs:406,2636-2640`, `main.rs:1602` use
  `consume_key`/`count_and_consume_key`, which include OS key-repeat events; holding Space
  toggles playback, Ctrl+Z undoes repeatedly, Ctrl+T appends tracks to `MAX_TRACKS`, and
  Ctrl+Shift+D duplicates. `theme.rs:2148-2171` sliders consume repeat-inclusive arrows;
  each `resp.changed()` frame sets `discrete_edited`, recording one snapshot per repeat and
  evicting older history (`history.rs:150-155`). **Impact:** surprise track spam, undo
  overshoot, and loss of the user's older undo steps after a few seconds of holding an
  arrow. **Fix:** gate toggles/stepping on a single `repeat: false` event or treat a
  focused-slider hold as one gesture (`begin_gesture`/`end_gesture` on blur/release); add
  held-Space/Ctrl+Z/arrow tests. (A8 P1-4, A7 P2; parent-verified.)

#### P2-7 — Crafted clipboard text can overflow/panic and bypass model clamps

- `clipboard.rs:52-55` decodes a header plus raw `serde_json::from_str` with no validation;
  `:209` does `(top + entry.track_offset).min(last)` unchecked; `:218-233` pastes copied
  `Clip`/`AudioClip` directly, bypassing `Project::sanitized` limits and gain/fade/length
  clamps; `:348-374` computes `tick.saturating_add(note.end_tick())` then
  `end.div_ceil(bar) * bar` with plain `*`. **Impact:** debug-build panic on the UI thread;
  release wraps and can leave a 1-tick clip with no undo step/engine sync; raw pasted clips
  can carry non-finite gain/fades. **Fix:** validate on decode against the same clamps,
  use checked/saturating arithmetic, cap track offsets/counts, and only resize when at
  least one note will be placed. (A8 P1-7; parent-verified.)

#### P2-8 — Read→Off has no fallback value for CLAP parameters; a Read lane silently stomps manual edits

- `ParamLane` (`model.rs:736-770`) has points/min/max/stepped but no fallback value;
  `graph.rs:384-451` resets volume/pan `auto_*` to `None` each pass but has no equivalent
  for parameter lanes, and `clap_host.rs:1278-1282` leaves `param_pending` false. Clicking
  a lane chip Off/clearing/undoing a lane leaves the plug-in at the last automated value.
  Separately, `clap_ui.rs:727-746` sends `SetParam` without touching the lane; the engine's
  `SetParam` calls `forget_sent_params` (`graph.rs:1455-1466`, "the lane wins again") and the
  next automation pass re-sends the lane value. **Impact:** "Off" is undefined for plug-in
  params; manual edits appear to stick while stopped and snap back when playing; no
  Touch/Write mode exists. **Fix:** store a fallback value per lane, send it when the lane
  becomes inactive (and invalidate `param_cache`), and disable/badge a Read-active parameter
  or switch its lane Off on manual edit. (A8 P2-1/P2-2, A3 P2-2; parent-verified.)

#### P2-9 — Audio settings teardown/honesty: a failed device switch loses the working output; input lists are stale; closing via the toolbar can leave the mic hot

- `main.rs:615-644` sets `audio_host = None` and clears channels/CLAP state **before**
  `AudioHost::start`; on failure the old output is already gone. `:656-658` refreshes only
  output devices after a backend change; `inputs_listed` (`audio_settings.rs:112-116`) is a
  one-way latch, so the input dropdown keeps the old backend's devices. Output errors only
  increment `AudioHost.error_count` and are shown only in collapsed diagnostics; the status
  bar still says online whenever `audio_host.is_some()` (`status_bar.rs:188-195`). Toolbar
  close (`main.rs:1776`) sets `show_audio_settings = false`; `audio_settings.rs:11-14`
  returns before the cleanup at `:249-252`, so `input_testing` stays true and
  `recording.rs:545-553` keeps the input stream open. **Impact:** losing a working output
  on a failed switch; a lying input list; a dead stream looks online; the microphone stays
  live with no settings UI after a toolbar close (privacy/battery). **Fix:** open the new
  host first and swap only on success; clear/refresh `inputs_listed` on backend change;
  surface error-count deltas and dead-stream state; clear `input_testing` on every close
  path. (A4 P2-4/P2-5, A7 P3; parent-verified.)

#### P2-10 — Export result lifecycle can lose errors, erase the missing list, or render the wrong project

- `project_files.rs:341-355` sets `Finished` but only success sets a status;
  `:783-787` returns early when the export window is closed, so a later MissingMedia/
  disconnect has no visible status. `:920-922` resets any `Finished` state to `Idle` on a
  settings tweak; `:188-195` clears the whole missing error after **any** successful
  relink. `:256-258` preserves the running dialog across a project switch, so "Export
  Anyway" (`:952-990`) calls `start_wav_export` with the **current** project, and "Locate
  File…" acts on the current project. `overwrite` is captured at pick, auto-armed after
  success, and used at commit. **Impact:** silent export failures; the actionable missing
  list disappears before all files are fixed; a cross-project click can commit the wrong
  project's audio over the intended destination; stale overwrite consent can destroy a file
  replaced during the render. **Fix:** keep results independent of dialog visibility; store
  the missing list separately and remove only the relinked path; bind follow-up actions to
  a project generation/snapshot; re-check destination identity at commit and re-prompt.
  (A4 P2-3; parent-verified.)

#### P2-11 — WAV export ignores `latency_capped`, so an over-long plug-in chain exports misaligned without a warning

- `export.rs:383-404` reads `engine.output_latency_frames()` and skips that many frames;
  `graph.rs:245-259` clamps each side to `MAX_CHAIN_LATENCY = 131,072` while
  `latency_capped()` knows the true chain is longer. A 3×65,536 chain is 196,608 samples
  but is compensated only 131,072; other tracks are delayed 131,072, so the long track is
  65,536 samples (1.365 s at 48 kHz) late. Live UI warns once (`main.rs:1267-1277`); export
  never reads the flag. **Impact:** a successful-looking export with a 1.365 s offset and
  wrong tail math. **Fix:** fail with a clear error when `latency_capped`, or export with
  the uncapped sum after sufficient buffers; test a 3×65,536 mock chain. (A2 P2-5;
  parent-verified.)

#### P2-12 — Missing-media lifecycle: cached failures never revalidate, relink keeps old timing, truncated decode is a short success, and one loader thread can wedge

- `audio_file.rs:458-466` serves a cached failure forever; `retry_path`/`clear_failures`
  have no production callers (except relinking the exact path). `media.rs:260-292` rewrites
  `file_path` but not `duration_secs`/`length_ticks`; `:45-58` decodes every request on one
  thread with no timeout, and `:99-131` ignores a failed send while keeping `pending`.
  `audio_file.rs:110-138,209-222` returns any non-empty prefix as `Ok` on EOF/I/O errors
  (and chained OGG only keeps the first chain). **Impact:** late-mounted media stays
  "missing" until relaunch; relinking a shorter/different file leaves the clip window
  wrong; a truncated file imports as a shorter clip with no MissingMedia warning; a FIFO/
  hung network path blocks all later imports. **Fix:** revalidate failures by mtime/size,
  add Retry/Refresh and recursive filename search, update clip timing on relink, compare
  decoded frames to the container duration and flag truncation, and move decode behind a
  timeout/worker or check `is_file()` before open. (A4 P2-6, A5 P2/P3; parent-verified.)

#### P2-13 — Stock DSP defects: Delay ping-pong loses the left cross-feed; GM drum map drops 30 keys; reverbs amplify DC; clip/monitor decimation has no anti-alias filter

- **Delay:** `daw-plugins/src/delay.rs:108-111` computes
  `input_r = dry_r * (1.0 - cross * 0.5)` and omits `+ dry_l * cross * 0.5`; at cross=0.5 a
  centered mono impulse is L=1.0, R=0.75 (right first echo −2.5 dB), at cross=1.0 L=1.0,
  R=0.5 (−6 dB). **Fix:** add the missing term and test centered/hard-left impulses at cross
  0/0.5/1. (A3 P2-7, A6 P3-5.)
- **GM map:** `drums.rs:64-83` maps 35–53 and 56–59 only; 54, 58, 60–87 return `None` and
  `note_on` silently ignores them. The test (`lib.rs:210-237`) covers 20 keys and certifies
  "every drum on the GM map". **Impact:** a GM part loses tambourine/vibraslap/bongos/
  congas/timbales/agogo/woodblocks/cuica/maracas/shaker/jingle/castanets/triangles. **Fix:**
  map the missing keys or document a supported list; test 35..=87. (A3 P2-8, A6 P2-5.)
- **Reverb DC:** `reverb.rs:37-47,133-169` and `fx.rs:377-391,513-541` have no high-pass/DC
  blocker; comb DC gain is 1/(1−fb), up to 35.75× at Size 1/Mix 1, and a 1 kHz 0.9 sine
  peaks at 1.209 at default settings (2.96 at max). **Impact:** DC thump/rumble, lost
  headroom, soft-clip distortion on hot returns. **Fix:** one-pole DC blocker before the
  input/feedback and a wet headroom policy; test a 0.5 DC step and a 0.9 sine. (A6 P2-1.)
- **Decimation:** `graph.rs:1624-1657,1725-1738` uses Hermite/linear source-rate conversion
  with no low-pass; 96k→48k with a sample-aligned offset returns `y1` verbatim (pure
  decimation), so a 30 kHz component folds to 18 kHz at ~−6 dBFS; `audio_input.rs:283-327`
  repeats it for monitoring. **Fix:** prefilter before decimation (polyphase in schedule
  preparation or a one/two-pole prefilter in the block renderer); golden test a 30 kHz sine
  at 96k→48k must be <−60 dBFS at 18 kHz. (A6 P2-4; prior P1-2 still open.)

#### P2-14 — Replacing a project leaves old engine DSP state running; a new project inherits the old tail

- `project_files.rs:232-265` rebuilds the model/history/media/UI mixer but not the audio
  engine; `main.rs:795-868` sends `UpsertTrack`/`SetMasterDelay`/`SetMasterReverb` but no
  reset. `graph.rs:351-375` updates an existing slot in place (`hard_reset` only on a
  frozen-state change or a fresh slot); `fx.rs:247-249,465-467` only updates targets;
  `clap_sync.rs:221-250` reuses a mounted CLAP node with matching bundle/id/state. A master
  delay at 1500 ms/feedback 0.9 has RT60 ≈ 98 s; a master reverb at Size 1.0 ≈ 12.5 s; a
  synth release can be 5 s. **Impact:** the new project plays its first bars over the old
  project's reverb/delay/synth tail (potentially loud). **Fix:** add `Command::ResetDsp`
  that hard-resets synth/filter/compensation, clears master delay/reverb buffers and
  retires/resets CLAP nodes; send it on `replace_project` before the first new block; test
  impulse → replace with silence → 2 s must be exact zero. (A6 P2-2; parent-verified.)

#### P2-15 — UI focus and Escape routing are order-dependent: arrows double-act, destructive shortcuts fire behind floating windows, and Escape has no innermost-first path

- `timeline.rs:2879-2888` arrow scan plus `:2987-2997` `request_focus` after selecting the
  next clip; `theme.rs:2148-2171` sliders consume arrows but never set a focus-lock filter;
  `piano_roll.rs:891-900,2133-2148`; egui derives cardinal focus from raw arrows before
  consumption (`memory/mod.rs:590-622`). A focused slider nudges and then moves focus to
  the next widget; timeline navigation can skip a clip. `main.rs:1366-1372,1378,
  2495-2513` runs keyboard input before panels/windows and excludes Help/CLAP Parameters/
  Tempo Change/context menus from the dialog block; Delete/Space can edit/play behind them,
  and one Escape can close Help and cancel a save prompt (`project_files.rs:540`).
  `keyboard_input.rs:65-70` has no router. **Impact:** wrong-item edits/deletes, dead
  focused controls, a save guard bypassable by keyboard. **Fix:** one consume-based
  dispatcher per frame (popup/modal → focused control → focused editor → transport), with
  `set_focus_lock_filter` on sliders/clips/notes and `route_escape`; test each sequence.
  (A7 P2s, A9 P2, A8 P1-4; parent-verified.)

#### P2-16 — CI/tests/security: CI never compiles the declared backends, macOS or the release CLAP bundle; high-risk modules have zero tests; installer/build scripts are unsafe

- `.github/workflows/ci.yml:17,30-32` runs only Ubuntu+Windows default features; `asio/
  jack/pipewire/realtime*` (`daw-engine/Cargo.toml:8-13`), macOS and
  `cargo build --release -p overdaw-clap` are never built. 20 files have no tests, including
  `host.rs`, `plugin_worker.rs`, `clap_sync.rs`, `media.rs`, `keyboard_input.rs`,
  `audio_settings.rs`, `tempo_lane.rs`, `track_inspector.rs`, `status_bar.rs`,
  `command_palette.rs`, `midi_input.rs`, and `overdaw-clap/lib.rs`; `recording.rs` and
  `project_files.rs` have two each. `scripts/install-free-clap-plugins.ps1:46-47,67,90`
  forwards `GITHUB_TOKEN` to asset URLs, `:77-78` deletes the destination before copying,
  `:88-92` runs installers without a hash/signature/exit check; `build-overdaw-clap.*`
  hard-codes `target/release` and overwrites the installed `.clap` in place.
  `plugin_worker.rs:188-222` also appends scanned entries with no ID dedup, duplicating
  every built-in when the repo's own `OverDAW.clap` is installed. **Impact:** green CI can
  hide feature/macOS/bundle breakage; zero-test lifecycle modules are where the P0/P1 bugs
  live; installer can destroy a working install or execute an unverified download.
  **Fix:** add `--all-features` Linux, macOS `cargo check`, release `overdaw-clap` build +
  dlopen smoke test; pin the toolchain; add the highest-value tests (worker timeout, media
  session race, keyboard pairing, tempo-lane, path round-trip); stage/verify installer
  assets, send `Authorization` only to `api.github.com`, and check installer exit codes.
  (A9 P2, A3 P3-5, A5 P3; parent-verified.)

#### P2-17 — `daw-engine`'s public surface is unpruned; `clack-extensions` is not workspace-pinned; every engine preallocates ~40 MiB of latency buffers

- `daw-engine/src/lib.rs:5-16` makes every module `pub`; `daw-ui` uses
  `daw_engine::clap_host::…` at 16 sites for symbols never re-exported at the root.
  `daw-plugins/Cargo.toml:10` repeats `version = "0.2"` while the root owns the version
  (`Cargo.toml:29`), a latent type split on a future bump. `graph.rs:49,106-108,218-220`
  gives each of 16 `TrackChannel`s three `CompensationDelay`s (65,536 + 131,072 + 131,072
  frames × 8 B ≈ 2.62 MB/channel), so an empty one-track project pays ~40 MiB; export
  builds another engine. **Impact:** API erosion and memory paid by every session/export.
  **Fix:** re-export the used surface and make unexported modules `pub(crate)`; use
  `clack-extensions.workspace = true`; size delay lines lazily from the actual chain
  latency and measure RSS. (A9 P3; parent-verified.)

#### P2-18 — A slow audio import can land on a different track after Undo reuses its ID

- **Where:** `crates/daw-ui/src/media.rs:12-17` (`MediaUse::Import { track_id, tick }`
  captures only the ID), `:160-162` (request), `:220-258` (reply checks only
  `track.accepts_clips()`); `crates/daw-ui/src/main.rs:881-936` (undo/redo/jump never reset
  the media loader); `crates/daw-core/src/history.rs:101-114` (undo restores `next_id`).
- **Confidence:** **Verified** by trace; reachability requires a slow decode plus an
  ID-reusing Undo/New track.
- **Reachable path:** Import a large audio file onto track B (worker decodes it) → Undo the
  edit that created B (or undo back to before B) → create track C, which reuses B's ID
  because Undo restored `next_id` → the completed import adds its clip to C. There is no
  project generation or track-identity check on the reply.
- **Impact:** Audio appears on the wrong track, with the wrong name/color, after an ordinary
  Undo/create sequence; undoable but confusing and easy to miss.
- **Fix direction:** Tag requests with a project revision and the track's creation
  generation (or cancel imports on any project mutation); validate the target's identity,
  not only `accepts_clips`. Test with a mock loader that completes after an undo and track
  recreation.
- **Agents / status:** A10 (P2-4), parent-verified. New this pass.

#### P2-19 — Auxiliary CLAP audio ports are silently fed silence and `IS_MAIN` is ignored

- **Where:** `crates/daw-engine/src/clap_host.rs:1608-1635` (`inspect_plugin_capabilities`
  keeps only channel counts per port; `IS_MAIN`, `port_type` and `in_place_pair` are
  discarded), `:1489-1495` (process copies audio only into input port 0), `:1552-1564`
  (reads only output port 0's channels 0/1). The DAW has no sidechain feature
  (`sidechain` grep = 0), but it accepts a sidechain compressor/gate as an ordinary effect.
- **Confidence:** **Verified** by construction (zero-filled buffers + port-0-only copy).
- **Reachable path:** Mount a sidechain compressor/gate with two input ports, a multi-out
  drum sampler, or a plug-in whose main port is not index 0. The loader accepts it and shows
  no warning; the sidechain hears permanent silence, extra outputs vanish, and a non-port-0
  main output can make the track silent/misrouted.
- **Impact:** Silent wrong audio on third-party multi-port plug-ins, with no diagnostic.
- **Fix direction:** Select the port flagged `IS_MAIN` for the track feed/output; route
  sidechain ports explicitly or reject/warn at load for >1 input port, >2 output channels or
  main port != 0. Add a two-input-port test that asserts the sidechain buffer receives audio
  or the load is rejected with a visible error.
- **Agents / status:** A3 (P2-1), A10 (P1-6), parent-verified. New depth; prior synthesis
  P2-9 rated it P2 because no sidechain feature exists.

### P3

- **Atomic-file/recovery hygiene:** `AtomicFile` does not fsync the parent directory,
  staging keeps tempfile's 0600 mode, and `persist` replaces a symlink rather than writing
  through it (`file_io.rs:13-44`); recovery snapshots accumulate forever and the dialog
  shows neither origin nor time (`project_files.rs:119-184,545-614`); generated
  freeze/bounce/clip-process/take WAVs are never garbage-collected after undo/delete
  (`track_render.rs:177-187`, `clip_process.rs:203-218`, `recording.rs:660-703`).
- **Path portability:** Save relativizes lexically with `strip_prefix` and
  `to_string_lossy`, so symlinked/`.`/case-differing project folders keep absolute paths;
  Open can bind a missing project-relative path to a same-named file in the CWD
  (`project_files.rs:278-299,1122-1151`); non-UTF8 paths break settings/recovery; there is
  no Collect All & Save. (A5 P3, A4 P2-8.)
- **History/automation polish:** save-mid-gesture strands the history gesture (no
  `end_gesture`; next drag swallows two edits); auto-arm on record start bypasses history/
  dirty; typed numeric fields create one undo step per keystroke; history labels miss
  arm/monitor/frozen/kind/rename; undo restores `next_id` and can reuse IDs; lane removal
  leaves Read enabled with zero points; `AutoParam::Plugin(index)` can retarget after chain
  edits. (A8 P2-5/P3s, A7.)
- **DSP polish:** denormal tails in master/plugin delay, chorus, compressor reduction,
  `Smoothed`, FmKeys `tine`; unsmoothed drums/chorus/reverb pre-delay/FmKeys brightness;
  FmKeys voice-steal and same-key release; Drums first-hit-after-load uses previous params;
  `NoteChoke` ignores key; state loader accepts zero-count/foreign blobs; low-SR synth saw
  phase wrap (`synth.rs:490-493`); UI slider ranges narrower than model ranges silently
  clamp restored ADSR/cutoff values on first draw and mark dirty (`theme.rs:2172-2179`,
  `track_inspector.rs:519-530,574-579`). (A6 P3s, A3 P3s.)
- **Build/docs:** `clack-extensions` pin; `metrics.ps1` is Windows-oriented/absent;
  architecture-map docs claim Eq/Limiter/Sampler/LUFS and ~58k LOC that do not exist;
  `theme.rs` has a module-wide `#![allow(dead_code)]`; no integration tests/benches/doc-
  tests; `overdaw-clap` has no smoke test. (A9 P3, A6 prelude.)
- **Project model edges:** IDs at `u64::MAX` can persist duplicates (`model.rs:898-916,
  1047,1229-1233,2158-2165`); dropping an invalid insert effect shifts automation slots
  without remapping lanes (`:1108-1119`); extreme tick values are not clamped and
  `transport.rs:1053-1073` loop-field parsers overflow on typed max values (debug panic).
  (A5 P3, A2 P3-5.)

- **Recording peaks survive a take/project switch:** `recording.rs:284-389` and
  `:568-613` never clear `timeline.recording_peaks`; `project_files.rs:232-265`/`timeline.rs:
  332-346` do not reset it, so a new take draws the previous take's waveform prefix. (A10
  P3; new, Verified.)
- **Cancelled export can leave a complete file:** `project_files.rs:925-941` sets the
  cancel flag; `plugin_worker.rs:54-61` kills the child, but a child that committed just
  before the kill leaves the destination while the UI says "nothing is written". Low-impact
  race; P3. (A10 P3.)
- **Low-rate foreign-host edges:** `Svf::set` can panic when a host activates below ~20.4 Hz
  (`dsp.rs:81-83`; `Delay::new` reaches it at `delay.rs:68-69`), and Drums'
  `is_multiple_of(burst)` can divide by zero at sample rates below ~91 Hz
  (`drums.rs:245-249`). In-app rates are ≥8 kHz; standalone `.clap` hosts can hit these.
  (A10 P3, A6 P3.)

---

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | **At risk** | First-party callback is alloc/lock/log-free; unbounded lifecycle bursts (P1-3) and in-process CLAP (P1-2) are the risks. |
| Timing & tempo | **Healthy (edges)** | 400k-case probe: 0 mismatches at realistic rates; freeze-tempo drift (P1-14), count-in BPM, loop re-enable (P1-9) are edges. |
| CLAP & built-in plugins / PDC | **At risk** | PDC arithmetic correct and tested; tail ignored (P1-6), latency resets (P1-7), stateless state (P1-12), DSP poison (P1-15), aux-port routing (P2-19). |
| Recording, export & file safety | **Broken at the guard** | Project/export writes atomic; take lifecycle (P0-1/P0-2), watchdog/tail (P1-6), input capture (P1-10). |
| Persistence & formats | **At risk** | Atomic writes and sanitization exist; silent truncation (P1-4), non-finite save corruption (P1-5), no version/caps (P2-1), MIDI loss (P1-16). |
| DSP correctness | **At risk** | Kernels stable at legal params; non-finite poison (P1-15), DC gain/decimation/delay/GM edges (P2-13). |
| UI focus, shortcuts & DPI | **At risk** | Recording guard (P0-1); arrow double-act/popup routing (P2-15); DPI and small-window feel Unknown. |
| Undo / clipboard / automation | **At risk** | Snapshot core and engine re-sync sound; recording guards (P1-8), stateless/native GUI (P1-12), held-key history (P2-6), Read→Off (P2-8). |
| Perf & scalability | **At risk** | Save CoW clone (P2-3), per-frame note scans (P2-4), drag recompiles/backlog (P2-5), ~40 MiB latency buffers (P2-17). |
| Tests & CI | **At risk** | 215 pass + clippy/fmt clean; CI feature/macOS/release blind spots and 20 zero-test files (P2-16). |

## Prior audit re-verification (P0/P1 focus)

`AUDIT_FINDINGS.md` is absent. The `audit/DEEP_ANALYSIS-2026-12-08*.md` files audit `f8258ab`
(36+ commits ahead); their looped-clip/Save-Take-As/Sampler/EQ/Limiter/Note-FX/stem/group/
sidechain/Touch-Latch items are **Obsolete at 9dbdb8e (feature absent)**, not "Done". The
prior ten-lens reports (consolidated in `DEEP_ANALYSIS-2026-12-08-10agents.md`) are at this
HEAD.

| Prior item | Verdict at 9dbdb8e | Current evidence |
| --- | --- | --- |
| Live take invisible to guards/close/Save/undo | **Still open (worse: Save-mid-take clears dirty)** | `project_files.rs:197-204,253,275-323,325-340`; `main.rs:881-936`; P0-1/P1-8. |
| Takes RAM-only/non-atomic, no retry | **Still open** | `audio_input.rs:388-407`; `recording.rs:391-392,647-680`; P0-2. |
| In-process third-party CLAP; no isolation | **Still open** | `clap_host.rs:752,1525-1545`; no `catch_unwind`; P1-2. |
| Unbounded callback drains/lifecycle burst | **Still open** | `graph.rs:1218,1416,1504-1517`; P1-3. |
| Plugin tail collected but ignored | **Still open** | `clap_host.rs:457,505,643-647`; `export.rs:95-104,286-291,391`; P1-6. |
| Latency change resets compensation | **Still open** | `fx.rs:31-49`; `graph.rs:709-718,1265-1273`; P1-7. |
| Undo/redo during recording | **Still open** | `main.rs:881-936`; `recording.rs:452-476,690-698`; P1-8. |
| Loop re-enabled during a take | **Still open; more paths** | `recording.rs:349`; `main.rs:846-852`; Ctrl+L/ruler paths; P1-9. |
| Hardware panic/CC64 does not reach CLAP | **Still open** | `graph.rs:1199-1212,1179-1188`; `midi_in.rs:82`; P1-13. |
| Stateless CLAP state/undo; native GUI bypass | **Still open** | `clap_host.rs:850-863`; `clap_sync.rs:116-119,142-152`; P1-12. |
| Clip-process freeze panic | **Still open** | `clip_process.rs:199-214`; `model.rs:1666-1672`; P1-1. |
| Load silent truncation marked clean | **Still open** | `model.rs:971,1108-1164`; `project_files.rs:250-251`; P1-4. |
| Non-finite save → null / sanitize divergence | **Still open (new repro)** | `clap_ui.rs:610-622`; `model.rs:739-749,1215-1219`; `audio_file.rs:226-232` vs `clap_host.rs:1665-1667`; P1-5/P1-15. |
| SMF CC/bend/meter/channel loss | **Still open; overlap-duration swap added** | `midi.rs:108-136,117-131,186-302`; P1-16. |
| Truncated/chained audio decodes as short success | **Still open** | `audio_file.rs:110-138,209-223`; P2-12. |
| CWD media decoy / project-local CLAP rejection | **Still open** | `project_files.rs:1122-1151`; `clap_host.rs:739-751`; P3 path. |
| Export/bounce no watchdog/cancel/progress | **Still open** | `plugin_worker.rs:175-186`; `track_render.rs:90-93`; P1-6. |
| CI feature/macOS/release blind spots; zero-test modules | **Still open** | `.github/workflows/ci.yml:17,30-32`; P2-16. |
| Installer destructive/unverified/token reuse | **Still open** | `scripts/install-free-clap-plugins.ps1:46-47,67,77-78,88-92`; P2-16. |
| Mixer frozen-rack short-circuit, slot-0 lane remap, inactive-take relink, indexed chase | **Done (equivalents)** | `track_inspector.rs:67-79,389-393`; `recording.rs:304-328`; `media.rs:270-287`; `intervals.rs`/`sequencer.rs:570-575`. |
| Fader/pan automation read at the global max chain latency | **New (P1-18)** | `graph.rs:399-409`; parent-verified; the existing latency test only covers the max-chain track. |
| Slow audio import can land on a reused track ID after Undo | **New (P2-18)** | `media.rs:12-17,160-162,220-258`; `history.rs:101-114`. |
| Auxiliary CLAP ports / `IS_MAIN` ignored | **Still open (P2-19)** | `clap_host.rs:1608-1635,1489-1495,1552-1564`. |
| Recording peaks survive take/project switch | **New (P3)** | `recording.rs:284-389,568-613`; `project_files.rs:232-265`. |
| `AUDIT_FINDINGS.md` | **Not present** | Not verified. |
| Regressed relative to 9dbdb8e | **None** | No tracked file changed; only new evidence/severity. |

## Recommended sequence

1. **Recording guard family (P0-1, P1-8):** add `recording.session.is_some()` to
   `request_project_action`, close poll, `perform_undo/redo/jump_history`, and the drop
   path; guard-Save finishes the take through the existing undo wrapper. Smallest diff,
   removes the only ordinary-click silent-loss chain.
2. **Clip-process freeze guard (P1-1):** replace the `expect` with stale handling, and block
   Freeze while `clip_process.is_some()` or the track is the recording target.
3. **Take staging (P0-2):** `AtomicFile` + `BufWriter` + no-clobber commit + parked-take
   retry; stream long takes. Fault-injection test before/after.
4. **CLAP lifecycle isolation (P1-2/P1-3):** budget lifecycle work, move detach/stop to a
   safe order, add `catch_unwind`/failure badges, plan out-of-process hosting, and fix the
   per-track automation delay (P1-18).
5. **Persistence trust (P1-4/P1-5, P2-1):** accountable `sanitized_with_report()` +
   `format_version`; pre-serialization finite validation; size/count caps and cache budget.
6. **Render/export contract (P1-6/P1-7):** launch/idle watchdog + heartbeat + bounce
   cancel; tail authority (`max(user, built-in, reported)`); prime/crossfade compensation
   on mount/seek.
7. **Mid-take protection (P1-9/P1-10/P1-14):** make the session authoritative for loop/
   tempo/undo; pad input-ring gaps and surface `error_count`; keep frozen/bounced audio
   tempo-following or invalidate it.
8. **Async edit generation (P1-11):** clear or generation-stamp `clip_process` (and
   `track_render`) on project replacement, and generation-stamp media imports (P2-18).
9. **DSP edges (P1-15, P2-13):** one sanitize contract, fix Delay ping-pong/GM map/reverb
   DC/decimation and aux-port `IS_MAIN` selection (P2-19); add NaN/Inf, DC, SR and GM tests.
10. **UI input router (P2-15, P2-6):** one consume-based dispatcher, Escape ordering,
    repeat-proof toggles, focus locks; then the perf items (P2-3/P2-4/P2-5) and CI/security
    (P2-16).

## Coverage

All 60 `.rs` files were inventoried; the ten reports are independent and their depth is
recorded honestly rather than papered over:

- **A1:** all 60 opened; engine/core/plugins full, `main.rs` partial, `timeline/piano_roll/
  theme` inventory-only. **A2:** all source files read/traced; timing core line-by-line,
  UI consumers targeted. **A3:** all 60 opened; `timeline/piano_roll/theme/main/mixer/
  transport` head/targeted regions. **A4:** 37 `.rs` full, 4 targeted, 19 non-lens files
  grep-inventoried (all 60 listed with line counts in its report). **A5:** full persistence
  set; large non-lens files targeted plus `serde/fs/path` greps. **A6:** all 60 opened; DSP
  set line-by-line, rest for DSP-relevant paths. **A7:** all 26 UI modules full; non-UI
  crates targeted. **A8:** 55 files end-to-end or full production. **A9:** all 60 opened;
  `timeline/piano_roll/theme` targeted. **A10:** adversarial full-tree pass; its report is
  the final independent verdict source.
- Collectively, every file was read in full by at least one agent and every P0/P1 anchor
  below was re-read by the parent. This is not a claim that each agent read every line of
  every 3k–5k-line file; the per-agent coverage is listed above.
- Sub-reports: reproduced in full in Part II of this file, `Agent 01` …
  `Agent 10`.

## Not checked

- No GUI run, manual DPI/125–150% pass, small-window render, ear/listen test, real audio
  device, input unplug, or CLAP plug-in fixture was executed. All "audible/Likely" items
  remain **Unknown** until played.
- No feature-gated build (`asio`, `jack`, `pipewire`, `realtime*`), macOS/Windows binary,
  release/LTO build, or `cargo build -p overdaw-clap` was run. `cargo audit`, fuzzing,
  fault injection (disk full/kill mid-write), and frame-time/allocation profiling were not
  run. No `metrics.ps1` (Windows-oriented/absent); no `.ttf` or `Cargo.lock` semantic audit.
- Third-party plug-in behaviour (panic/hang/latch/non-finite values) is a code-path
  verdict, not a reproduced event. Native segfaults cannot be made safe in-process.
- `AUDIT_FINDINGS.md` does not exist in this tree; the prior root reports audit a newer
  branch. Concurrent audit artifacts from other sessions were treated as leads only.

## Appendix A — agent reports

| Agent | Report | Size |
| --- | --- | ---: |
| A1 realtime | Part II, Agent 01 | 47 KB |
| A2 timing | Part II, Agent 02 | 51 KB |
| A3 CLAP/PDC | Part II, Agent 03 | 60 KB |
| A4 recording/export | Part II, Agent 04 | 74 KB |
| A5 persistence | Part II, Agent 05 | 54 KB |
| A6 DSP | Part II, Agent 06 | 39 KB |
| A7 UI | Part II, Agent 07 | 45 KB |
| A8 undo/clipboard | Part II, Agent 08 | 53 KB |
| A9 architecture/perf | Part II, Agent 09 | 36 KB |
| A10 adversarial | Part II, Agent 10 | 52 KB |

## Appendix B — metrics

- Files: 60 `.rs`; 47,419 lines. Per crate: `daw-core` 10/6,209; `daw-engine` 14/13,019;
  `daw-plugins` 9/2,260; `daw-ui` 26/25,925; `overdaw-clap` 1/6.
- Tests: 216 attributes; 215 run, 1 ignored (device test in `audio_input.rs`); zero-test
  files include `host.rs`, `plugin_worker.rs`, `clap_sync.rs`, `media.rs`,
  `keyboard_input.rs`, `audio_settings.rs`, `tempo_lane.rs`, `track_inspector.rs`,
  `status_bar.rs`, `command_palette.rs`, `midi_input.rs`, five plugin kernels and
  `overdaw-clap/lib.rs`.
- Patterns: 25 `assert_no_alloc`; 4 `.lock()` (MIDI `try_lock` handoff); 2 production
  `unsafe` load sites; 497 `unwrap`/42 `expect`/10 `panic!` mostly tests; 0 `todo!`.
- CI: `.github/workflows/ci.yml` 32 lines, Ubuntu+Windows default features only; scripts:
  3 files; plugin manifest: 17 entries.

---

# Part II — Full agent reports

The ten subagent reports below were produced for this audit and are reproduced in full, with headings shifted one level for nesting. Original per-agent paths are named in the provenance notes inside each report.

## Agent 01 — Real-time audio-thread safety

- **Mode / scope:** `subsystem:realtime`, checklist 1 only. Traces the CPAL output callback in
  `crates/daw-engine/src/host.rs` through `graph.rs` (`AudioEngine::render_interleaved_with` /
  `TrackMixer::render_chunk`), `sequencer.rs`, `synth.rs`, `fx.rs`, `metronome.rs`, `clap_host.rs`
  (`ClapAudioNode::process_block`), every built-in `daw-plugins` kernel reachable from it, and the
  engine's host/device lifecycle and UI↔engine `rtrb`/atomic channels. Offline `export.rs` is
  treated as an offline path (allocations allowed) except where it feeds the same engine code.
- **Tree:** `9dbdb8e` “Review fixes: contain status pill width, viewport-based dialog scroll
  heights”, branch `polish/m3-ui-followups`. `git status --short` is dirty only with untracked
  `.opencode/`, four root `DEEP_ANALYSIS-2026-12-08*.md` files, and `audit/` (other agents'
  outputs). I did not modify source, config, git state, or `target/`.
- **Commands run:** none. The brief forbids `cargo` (parent owns build gates/shared `target/`) and
  this is a read-only audit. Static checks used: `find`/`wc` inventory, `grep` over pre-test code,
  `git log`/`git status`/`git rev-parse`, and reading the installed `clack-host`/`clack-common`
  sources for the external contract claims. No test result is claimed as mine; the prior
  parent-run gate at this tree is quoted only as context in “Prior audit re-verification”.
- **Metrics:** `scripts/metrics.ps1` does not exist in this tree; the skill copy
  (`.opencode/skills/daw-deep-analysis/scripts/metrics.ps1`) is PowerShell/Windows-oriented and
  was not executed. Counts below are from `grep`/`wc`, not from that script.

### Executive summary

The first-party callback is in good shape: all state is pre-allocated, the callback performs no
heap allocation, deallocation, lock, logging, or file I/O on the paths I could reach, and the
fixed caps (`MAX_TRACKS=16`, 16 voices/track, 4 returns, 4 effects, 256 CLAP events) hold. I found
**no P0** (no allocation/lock/panic proven reachable in first-party callback code).

The risks are lifecycle and work-budget risks around that sound core:
1. **P1** — one callback drains the 512-slot command and CLAP queues without a budget; a project
   switch queues ~160 CLAP commands, ~80 of them detaches that call a third-party
   `stop_processing()` synchronously before any audio is rendered (`graph.rs:1218,1416,1504-1517`,
   `clap_sync.rs:195-215`). A routine project switch/undo can therefore overrun a small buffer.
2. **P1** — device switching and app exit drop the running engine first and let `clack-host`
   deactivate the remaining `PluginInstance`s on the UI thread; the plugin `stop_processing` call
   is made from the UI thread, and for an asynchronous stream teardown the instance can additionally
   leak (`main.rs:623-630,249-254`; external clack-host 0.2.0 `plugin.rs:392-402`,
   `plugin/instance.rs:232-254`). The old audit's “always leaks/never deactivates” wording is too strong;
   the thread contract is the verified part.
3. **P2** — the sequencer calls every mounted CLAP `process()` once per note-event gap, with an
   event offset of always 0 (`sequencer.rs:438-491`; `graph.rs:534,687-705`), so plugin call count
   scales with note density rather than block size. This is unbenchmarked but mechanistically real.

Single most important next fix: make CLAP lifecycle work (mount/detach/stop) budgeted and
teardown-ordered, not a whole-queue synchronous burst. Everything else can follow.

### Callback call graph (verified at this commit)

```
CPAL output callback (host.rs:279-284; error callback only fetch_add at :282-284)
└─ AudioEngine::render_interleaved_with (graph.rs:991-1116)
   ├─ monotonic_ns (997; command.rs:24-27)              [P3]
   ├─ flush_garbage_overflow (998,1519-1536)            [fixed 16+16 slots]
   ├─ drain_commands (999,1217-1413)                    [unbounded pop loop -> P1-1]
   │  ├─ UpsertTrack/RemoveTrack/SetRouting/params      [fixed 16 slots]
   │  ├─ SwapTempoMap/PrepSequence/PrepAudioClips       [move + retire]
   │  └─ retire_garbage / retire_clap_garbage           [stop_processing at :1506]
   ├─ drain_clap_commands (1000,1415-1481)              [unbounded pop loop]
   │  ├─ ClapPluginRack::swap_node (clap_host.rs:1901-1925)
   │  ├─ refresh_instrument_notes -> Sequencer::restore_track_notes/chase_at (1483-1489)
   │  └─ SetMonitor Box replace / garbage ring (1467-1475)
   ├─ drain_midi_events (1001,1147-1215)                [<=512 queued]
   ├─ per chunk (<=8192 frames, or <=256 with automation, 1021-1025):
   │  ├─ TrackMixer::apply_automation (390-451)         [lanes + param_sent <=128]
   │  ├─ Metronome::begin_block (1035)
   │  └─ inner count-in split (1038-1056)
   │     └─ Sequencer::process_block (sequencer.rs:375-518)
   │        ├─ next_loop_segment / tempo boundary split (402-423)
   │        ├─ chase_at on seek/play/wrap (425-432,553-592)
   │        ├─ per event gap -> TrackMixer::render_chunk (438-491)
   │        │  ├─ Metronome::render (graph.rs:583)
   │        │  ├─ any_solo + latencies() (585-588)
   │        │  ├─ per track <=16: Synth::render_add (663-665)
   │        │  │  ├─ render_track_audio_clips (667-675; 1580-1718)
   │        │  │  ├─ MonitorFeed::add_into (677-679)
   │        │  │  ├─ dry_compensation.process (681-686)
   │        │  │  ├─ clap_rack.process_instrument_add (687-693)
   │        │  │  ├─ filter.process_block (696-698)
   │        │  │  ├─ clap_rack.process_effect_in_place x<=4 (699-705)
   │        │  │  │  └─ ClapAudioNode::process_block (clap_host.rs:1455-1575)
   │        │  │  │     ├─ ensure_processing_started (1525-1532)
   │        │  │  │     ├─ plugin process() (1533-1545)
   │        │  │  │     └─ bypassed: params.flush_active (1427-1442)
   │        │  │  ├─ track_compensation.process (714-718)
   │        │  │  └─ gain smoothing/sends/peaks (721-768)
   │  ├─ StereoDelay::process_block (1058-1062; fx.rs:272-349)
   │  ├─ StereoReverb::process_block (1063-1067; fx.rs:494-543)
   │  ├─ Metronome::mix_into (1069-1074; metronome.rs:194-206)
   │  └─ interleave/soft clip/master gain (1076-1104)
   └─ publish_telemetry (1118-1145) + record_dsp_load (1113-1114)
```

Adjacent producers/consumers (not the callback): CPAL input callback (`audio_input.rs:210`,
`Capture::push` :157-185) → 4 s recording ring + 8192-frame monitor ring; OS MIDI thread
(`midi_in.rs:246-273`, `try_lock` handoff only) → 512-slot MIDI ring; UI side
`EngineCommands`/`ClapCommands` (`engine_commands.rs:8-121`) with UI-side `VecDeque` backlogs;
garbage/monitor garbage rings drained on the UI thread (`main.rs:1235-1254`,
`clap_sync.rs:16-43`). Worker threads (media decode, track render, clip process, CLAP scan,
recovery, export subprocess) never touch callback state.

### Findings

#### P1 — One callback drains an unbounded command burst, including up to ~80 third-party `stop_processing()` calls

- **Where:** `crates/daw-engine/src/graph.rs:1218` (`while let Ok(cmd) = self.cmd_rx.pop()`),
  `:1416` (same for `clap_cmd_rx`), `:1504-1517` (`retire_clap_garbage` calls
  `node.stop_processing()` at `:1506` before retiring); burst producers
  `crates/daw-ui/src/main.rs:795-858` (`sync_project_to_engine`) and
  `crates/daw-ui/src/clap_sync.rs:194-215` (`sync_clap_plugins_to_engine` reserves
  `mounted.len() + desired.len()` slots and sends one command per slot; `:253-272` mounts, and
  `:205-215` detaches every old slot).
- **Confidence:** Verified (code + queue sizes). Dropout severity is **Likely**, depending on
  third-party `stop_processing` cost; not measured (no device/plugin run).
- **Reachable path:** open/close a project, undo/redo, load the demo, or reconnect audio while
  playback is running. `sync_project_to_engine` emits ~60 engine commands (up to 16
  `RemoveTrack`, 16 `UpsertTrack`, 16 `SetTrackRouting`, tempo/signature/loop/master/sequence/audio
  swaps) plus `sync_clap_plugins_to_engine`, which on a full 16-track project with one instrument
  and four effects per track can emit 80 detach + 80 mount commands. All fit in the 512-slot
  `rtrb` rings and are popped in the **first** drain of the next callback. Each detach reaches
  `retire_clap_garbage`, which synchronously calls the plugin's `stop_processing`, then pushes the
  node to the garbage ring; up to 80 lifecycle calls can precede the first audio frame of that
  callback.
- **Impact:** a single 64/128/512-frame deadline can absorb an unbounded number of plugin
  lifecycle calls. With a plugin whose `stop_processing` takes ~1 ms, 80 calls exceed a 10 ms
  callback before DSP even starts: click/dropout at project switch/undo/device restart. If a plugin
  blocks in `stop_processing`, the entire engine stops producing audio.
- **Fix direction:** budget lifecycle work per callback (e.g. at most N CLAP node swaps/detaches
  and M total commands, with a fixed-size pre-allocated deferral queue inside the engine, preserving
  order), and/or spread the UI sync over frames. Keep note/transport commands prioritised over
  snapshot swaps. Prove with the existing test-plugin harness: a plugin that counts
  `stop_processing` per rendered block; queue an 80-slot detach and assert the first rendered block
  performs <= budget calls and still produces audio. Add an `assert_no_alloc` around the burst.

#### P1 — Device switch / app exit deactivates CLAP instances from the UI thread; asynchronous teardown can leak one

- **Where:** `crates/daw-ui/src/main.rs:623` (`self.audio_host = None;`), `:624`
  (`drain_clap_garbage`), `:628-630` (`self.channels = None; self.clap.mounted.clear();
  self.clap.instances.clear();`); app-exit equivalent `main.rs:249-254`. Correct retire path for
  comparison: `clap_sync.rs:16-43` + `clap_host.rs:1092-1096` (`deactivate_node`).
  External contract: clack-host 0.2.0 `src/plugin/instance.rs:232-254` (`PluginInstanceInner::drop`
  deactivates if still active, which calls `stop_processing`), and
  `src/plugin.rs:392-402` (`PluginInstance::drop` deliberately leaks the Arc unless it is the sole
  owner: “prevents accidentally transferring ownership to the audio thread”).
- **Confidence:** Verified for the call sequence and thread. **Likely** for a strict third-party
  plugin objecting to `stop_processing` on the UI thread; **Unknown** whether a given plugin
  crashes/hangs. The old report's blanket “drops mounted nodes without stop/deactivate and leaks”
  is **not accurate for ALSA/WASAPI**: `cpal 0.18` `Stream::drop` joins its worker
  (`cpal-0.18.2/src/host/alsa/mod.rs:1389-1402`, `wasapi/stream.rs:479-504`), so the engine and its
  `StartedPluginAudioProcessor` Arcs are dropped before `clap.instances.clear()`; the inner
  `PluginInstanceInner::drop` then deactivates on the UI thread. On a backend whose stream teardown
  does not join, or if the engine outlives the instance map, `PluginInstance::drop` leaks the
  instance (and with it the plugin resources).
- **Reachable path:** Audio & MIDI Settings → Backend, Output device, or Reconnect
  (`audio_settings.rs:51-53,81-83,95-98`) → `start_audio_device` → drop `AudioHost`; or close the
  app. `snapshot_clap_states_into_project` runs first, so project state is saved, but the live
  plugin lifecycle is not stopped in audio-thread order.
- **Impact:** a plugin that asserts/maintains thread-affine state in `stop_processing` can crash or
  wedge the app on every device switch/quit; an asynchronous teardown leaks plugin instances and
  their resources. Built-ins are unaffected in practice, which is why manual testing with them can
  pass.
- **Fix direction:** before dropping `AudioHost`, enqueue `SetNode{None}` for every mounted slot,
  render/drain with a bounded wait until `clap_garbage_rx` returns each node (the audio thread
  already calls `stop_processing` in `retire_clap_garbage`), and only then drop the stream and the
  `LoadedClapPlugin`s; on timeout, report “device busy” rather than dropping live instances. Add a
  test plugin that records the thread id/order of `start_processing`, `stop_processing`,
  `deactivate`, `destroy`; assert stop on the audio thread and deactivate on the main thread, and
  that no instance is leaked after device-switch teardown. This also fixes the same order at
  `Drop for DawApp`.

#### P2 — Sequencer renders one chunk per note-event gap; every mounted CLAP `process()` is called once per gap with offset 0

- **Where:** `crates/daw-engine/src/sequencer.rs:438-491` (loop: render up to next event, fire
  event, repeat); per-gap cost `crates/daw-engine/src/graph.rs:569-590` (`Metronome::render`,
  `any_solo`, `latencies()`), `:651-705` (per-track synth/filter/CLAP), and
  `crates/daw-engine/src/clap_host.rs:2087-2169` (`process_instrument_add` /
  `process_effect_in_place` → `ClapAudioNode::process_block`). Note that
  `graph.rs:534,544` always queue CLAP note events with `sample_offset = 0`, so the only way the
  engine currently preserves sample accuracy is to split the render at each event.
- **Confidence:** Likely — mechanism Verified by reading; audible severity is unmeasured, because
  no dense-MIDI benchmark exists. This is a perf-cliff finding, not a proven dropout for normal
  material.
- **Reachable path:** play dense MIDI (fast arpeggios, imported glissandi, many tracks) with any
  CLAP instrument/effect mounted. Each distinct event sample causes a new `render_chunk`; each
  `render_chunk` re-scans solo/latency state over 16 tracks, runs the metronome, re-enters the
  mixer per track, and calls every mounted plugin's `process()` with the tiny gap length. The
  `AUTOMATION_BLOCK_FRAMES=256` cap (`graph.rs:1021-1025`) adds splits even without notes.
- **Impact:** callback CPU and third-party `process()` call count scale with note density, not
  frame count. Small device buffers (64–128 frames) plus a dense 16-track project can overrun even
  when average “load” looks low; plugins with high per-call overhead are worst. This is a real
  architectural cost that the current tests do not exercise.
- **Fix direction:** pass real `sample_offset` values into `queue_note_on/off` (the fields already
  exist) and render full-sized chunks; only split for tempo/loop boundaries. If a split is still
  needed, cap minimum sub-chunk size and merge adjacent event gaps. Benchmark: event every
  1/4/16 frames × 16 tracks with and without a counting test plugin, using `record_dsp_load`; add a
  regression test with a generous operation-count bound.

#### P2 — CLAP event/held-note caps silently drop notes and automation; the automation “sent” cache then suppresses resend

- **Where:** `crates/daw-engine/src/clap_host.rs:42` (`CLAP_EVENT_CAPACITY=256`), `:1139`
  (`held_seq_notes: [Option<(u64,u8)>;64]`), `:1284-1291` (`push_param_event` returns `false` when
  full), `:1301-1306` (note-on dropped when full or when 64 held slots are full), `:1339-1342`
  (note-off on saturation escalates to `queue_all_notes_off`), `:1398-1418` (which may clear all
  pending events, including params, and pushes a choke). Automation path:
  `crates/daw-engine/src/graph.rs:435-448` marks `param_sent` **before**
  `queue_automation_value`, and ignores the queue result.
- **Confidence:** Verified mechanism; audibility **Likely** under dense playing/automation, not
  measured.
- **Reachable path:** a block with many simultaneous note events plus many moving automation
  lanes, or a sequence with >64 simultaneously held notes on one CLAP instrument. Note-ons vanish;
  parameter values are not delivered; because `param_sent` was updated, the same value is skipped
  on subsequent chunks until it changes by >1e-9, so a dropped value can stick for a long time. A
  saturated note-off can clear pending parameter events and choke all notes, cutting a sustained
  sequenced note. No telemetry distinguishes this from “plugin ignored the event”.
- **Impact:** wrong audio (missing notes, stale automation, unexpected all-notes choke) precisely
  in dense material; behaviour is silent, so it is hard for the user to attribute.
- **Fix direction:** reserve event budget by class (notes vs params), or grow the pre-allocated
  event capacity during activation and cap the number of automation lanes per block; only update
  `param_sent` after a successful queue, and expose a dropped-event counter/telemetry field. Add a
  test plugin that accepts events and counts them; drive 300 notes + 128 moving params through one
  block and assert note count and final param value.

#### P2 — Legacy `SwapSequence`/`SwapAudioClips` paths are quadratic on the audio thread (latent; UI never sends them today)

- **Where:** `crates/daw-engine/src/sequencer.rs:255-275` (`swap_sequence`: for each active voice,
  a linear scan of `new_sequence.events[next_idx..]`), `:576-591` (non-indexed `chase_at`: for each
  future `NoteOff`, a reverse linear scan of all prior events); legacy clip path
  `graph.rs:1698-1705` (`AudioClips::Legacy` filters all clips per track per chunk);
  command handling `graph.rs:1384-1410`.
- **Confidence:** Verified code complexity. **App-unreachable at this commit:** grep shows no UI
  sender of `Command::SwapSequence` or `Command::SwapAudioClips` (UI uses
  `SwapPreparedSequence`/`SwapPreparedAudioClips` at `main.rs:719`, `media.rs:128`). It is public
  `daw-engine` API and is exercised by tests.
- **Reachable path:** a library embedder (or a future UI change) sends `SwapSequence` during
  playback: with V active voices (<=256) and E remaining events, O(V×E) comparisons in one
  callback; the resulting `notes_indexed=false` makes the next play/seek/loop-wrap `chase_at`
  O(E²/4) worst case. The legacy clip schedule is O(total clips) per track per render chunk.
- **Impact:** multi-millisecond stalls and dropouts on large projects for any embedder using the
  legacy command; a trap for future maintainers.
- **Fix direction:** delete the legacy commands/paths, or rebuild a `SequenceNoteIndex` in
  `swap_sequence` and route `SwapAudioClips` through `PreparedAudioClips`. Prove with a 100k-event
  swap operation-count test, or assert the legacy variants are gone.

#### P2 — Whole-buffer memsets run inside one callback (stop/seek, delay/reverb bypass)

- **Where:** `crates/daw-engine/src/metronome.rs:95-97` (`clear_delay` fills the entire
  `delay_line`; allocated at `graph.rs:236` with `MAX_CHAIN_LATENCY * 2 + 1` = 262,145 `f32` ≈ 1
  MiB), called from `graph.rs:328-335` (`reset_compensation`) on every `StopAndRewind`/`SeekTick`
  (`graph.rs:1265-1273`); `crates/daw-engine/src/fx.rs:298-303` and `:319-325` fill both master
  delay buffers (`StereoDelay::new` capacity ≈ 2 s × sample rate per channel, `fx.rs:228-244`);
  `fx.rs:480-510` clears all reverb comb/all-pass lines on bypass (`:504-509`).
- **Confidence:** Verified (sizes and call sites).
- **Reachable path:** press Stop or seek while playing (metronome clear), disable master delay
  while audio is running (the first block whose smoothed mix falls below 1e-5 performs the fill),
  disable master reverb. At 192 kHz the master delay fill is ~3 MB and the metronome line ~1 MiB;
  this happens in the command-drain or FX block of one callback.
- **Impact:** one-off CPU/cache spikes of ~0.4–3 MiB of memset inside a deadline; at 64-frame
  buffers (1.3 ms at 48 kHz) this is a measurable fraction and evicts hot delay-line cache lines.
  Not a correctness bug.
- **Fix direction:** clear lazily with a generation counter (the cursor/primed discipline already
  exists), clear a bounded slice per block, or stop the stream before a device-level clear. Add a
  test that asserts a Stop/seek does not touch the whole buffer in one call (spy on the cursor or
  touched range).

#### P2 — Overlapping audio clips per track have unbounded render cost, re-incurred per sub-chunk

- **Where:** `crates/daw-engine/src/graph.rs:1580-1718` (`render_track_audio_clips`: every
  overlapping clip is mixed per frame with Hermite interpolation and per-clip
  `tick_to_sample` conversions at `:1603-1639`); `PreparedAudioClips::visit` in
  `crates/daw-core/src/command.rs:226-236`; no clip-count cap in `Project::sanitized`
  (`model.rs:970-1196` truncates tracks/effects/lanes only).
- **Confidence:** Unknown (cost is real; requires a pathological project — many stacked clips on
  one track, e.g. hand-edited JSON, clipboard stack, or import).
- **Reachable path:** project with N overlapping audio clips on one track → each render sub-chunk
  visits all N whose tick spans overlap and interpolates each per frame; the per-event splitting in
  the previous finding multiplies the visits. Normal projects have 1–2 clips per track.
- **Impact:** linear-in-N CPU per frame on top of normal mixing; extreme stacks can overrun small
  buffers.
- **Fix direction:** benchmark with N=100 stacked clips; if confirmed, cap or warn at
  load/paste; hoist per-clip tick conversions into the prepared schedule (cache sample spans the
  way `SequenceNoteIndex` caches note spans).

#### P2 — No real-time thread priority in the default build; UI/worker threads compete for cores

- **Where:** `crates/daw-ui/Cargo.toml:18-25` and `crates/daw-engine/Cargo.toml:7-13` (`default =
  []`; `realtime`/`realtime-dbus`/`jack`/`pipewire` are opt-in), `crates/daw-engine/src/host.rs:266-288`
  (stream built with no priority/thread configuration of its own).
- **Confidence:** Unknown (platform/backend dependent; needs a loaded-system listening test).
  Verified only that nothing in-tree requests priority unless built with a feature.
- **Reachable path:** default `cargo run -p daw-ui` while the UI does per-frame whole-project work
  (`sync_sequence_to_engine` on note drags, inspector rack cloning, `undo_labels`), media decode,
  track render, clip process, CLAP scan, or recovery writing; all are normal-priority threads and
  can saturate cores. The CPAL callback thread is only as prioritised as the backend default.
- **Impact:** dropouts under load (whole-project clones and recompiles still happen on the UI
  thread) even though the callback itself is allocation-free. Single-core systems are worst
  (see the telemetry spin loop).
- **Fix direction:** decide/document per-platform policy (recommend `--features realtime` on Linux,
  verify what cpal does on ALSA/PipeWire/WASAPI), lower or cap worker priority/concurrency, and add
  a CI feature job so the code is at least compiled. Prove with a manual loaded-machine run
  (export + scan while playing a dense project; watch `dsp_load`/overruns in Engine Diagnostics,
  `audio_settings.rs:242-246`).

#### P2 — Several callback blocks have no `assert_no_alloc` coverage (test-gap lead)

- **Where:** coverage exists at `graph.rs:1879,2003,2375,2451,2505,2532,2551,2833,2995,3056,3135,3267`,
  `clap_host.rs:2829,2844,2908,2989`, `fx.rs:611`, `daw-plugins/lib.rs:220,262,299,312`.
  **Missing:** `Metronome::render/mix_into` and the count-in path (`metronome.rs:125-206`;
  `graph.rs:2159` test not wrapped); `MonitorFeed::add_into` (`audio_input.rs:283-327`;
  `graph.rs:2387` test not wrapped); input `Capture::push` (`audio_input.rs:157-185`; only an
  ignored live-device test); `Compressor` kernel (`daw-plugins/src/lib.rs:374-395` not wrapped);
  built-in framework param-event/mono/`flush` paths (`framework.rs:430-497,572-576`); bypassed
  plugin `flush_active` with a real `PluginParams` extension (the test plugins at
  `clap_host.rs:2222-2231` register no `PluginParams`); volume/pan/param automation render
  (`graph.rs:2214,1761` not wrapped); and a single callback larger than `MAX_BLOCK_FRAMES` (all
  graph tests use <=2048-frame buffers).
- **Confidence:** Verified (grep + reading tests); the blocks look allocation-free on inspection,
  so this is regression coverage, not a known allocation. Also note `graph.rs` installs the
  `AllocDisabler` only under `#[cfg(debug_assertions)]` (`graph.rs:1756-1758`), so release-mode
  tests cannot catch an allocation (daw-plugins' allocator is unconditional, `lib.rs:154-155`).
- **Reachable path:** any future edit to those blocks can reintroduce allocation/lock on the
  callback with no test failure; the first symptom would be user-reported crackle.
- **Fix direction:** add the missing wrappers (the existing scaffolding is enough for most) and a
  >8192-frame single-callback test (e.g. 20,000 frames, stereo and mono, asserting chunking, finite
  output, no alloc). Add a bypassed-with-params flush test and a counting test plugin for the event
  caps. Prove by running the new tests (they should pass today by inspection).

#### P3 — `monotonic_ns()` is called three times per callback and its one-time init contract is app-only

- **Where:** `graph.rs:997,1113,1121`; `crates/daw-core/src/command.rs:19-27` (`OnceLock<Instant>`),
  satisfied by the app at `main.rs:147` before audio starts. A library embedder whose first call is
  the callback pays one-time `Instant::now()`/`OnceLock` synchronization on that thread.
- **Confidence:** Verified. Negligible in the app (three vDSO clock reads per block); a footgun for
  embedders/tests.
- **Fix direction:** compute `started_ns` once and reuse it for the telemetry timestamp, or measure
  DSP load once per N blocks. Prove with the existing `record_dsp_load` test.

#### P3 — Telemetry seqlock reader spins without backoff; latency fields sit outside the seqlock

- **Where:** `crates/daw-core/src/command.rs:647-679` (UI reader `spin_loop` while the writer
  generation is odd, no yield/backoff); peaks are `swap`-consumed before the seqlock read
  (`:626-646`, so a peak can be attributed to the adjacent snapshot — cosmetic);
  `publish_output_latency` stores `Relaxed` outside the seqlock (`:604-607`) while readers pair
  them with seqlock-consistent playhead fields.
- **Confidence:** Verified. Writer is the RT thread; if preempted mid-publish the UI thread burns a
  core spinning, and on single-core systems that can delay the writer's rescheduling. At most one
  block of PDC staleness in recording tick compensation (`recording.rs:920-934`).
- **Fix direction:** bounded retry then `std::thread::yield_now` (UI-side only, safe), or return
  the previous snapshot on contention. Prove with a concurrent publish/read stress test asserting
  snapshot monotonicity.

#### P3 — Built-in framework panics if a kernel ever declares >16 params; the guard test omits two plugins

- **Where:** `crates/daw-plugins/src/framework.rs:200-206` (unchecked `self.values[index]`),
  `:436-438` (`self.params[index]` per declared param), `crates/daw-plugins/src/drums.rs:340`
  (`params[..PARAMS.len()]` copy); guard test `daw-plugins/src/lib.rs:184-206` checks only Drums,
  FmKeys, Chorus, Compressor. Current counts are safe (Drums 8, FmKeys 10, Chorus 6, Compressor 7,
  Reverb 5, Delay 5), so unreachable today.
- **Confidence:** Verified latent. A future kernel with 17+ params would panic inside `process()`
  on the audio thread.
- **Fix direction:** extend the test loop to all six plugins (or iterate the factory) and add a
  `debug_assert`/const check `INFO.params.len() <= MAX_PARAMS` at activation. Prove by the extended
  test passing now and failing if a param is added beyond the cap.

#### P3 — Input-callback peak meter races the UI reset (meter only)

- **Where:** `crates/daw-engine/src/audio_input.rs:181-184` (load-compare-store on `Relaxed`) vs
  `take_peak` swap at `:141-143`. Single producer thread, so no lost-peak UB; worst case a taken
  peak is re-reported once or a new peak is masked for one read.
- **Confidence:** Verified. Input meter cosmetics only; the recording path uses the ring buffer,
  not this atomic.
- **Fix direction:** use the same CAS-max loop as telemetry (`command.rs:684-706`) if it ever
  matters; otherwise leave.

#### P3 — Latent callback edge cases (not reachable on a normal device/project)

- **Confidence:** Verified latent (code paths and sizes); reachability **Unknown** for a real
  CPAL device, app-unreachable for the current callers. Grouped because each needs unusual input
  (a 1 Hz engine, a future rack activation size, a note-generating plugin, or a failed start), not
  because they are speculative about the code.
- **`Metronome::new(max_latency + 1)`** (`metronome.rs:51-70`): the public constructor adds 1 to a
  caller-supplied `usize`; `usize::MAX` panics in debug before any audio. Current callers pass
  `MAX_CHAIN_LATENCY * 2` (262,144), safe.
- **`Metronome::first_beat_at_or_after`** (`metronome.rs:208-223`): the `while sample <
  start_sample` loop termination relies on `tick_to_sample` advancing per beat; at an absurd
  sample rate (e.g. 1 Hz) with a high BPM it can take a very large number of iterations. Real
  CPAL device rates are >=8 kHz; a library embedder could construct `AudioEngine::new(1, …)`.
- **Effect tail when `fx.max_frames < frames`** (`clap_host.rs:2140-2167`): `process_effect_in_place`
  clamps the per-effect frame count and only copies the processed prefix back, leaving the tail of
  `io_l/io_r` dry. UI/export always activate with `MAX_BLOCK_FRAMES` (`clap_sync.rs:260`,
  `export.rs:361`), so this is only reachable if a future caller activates a rack node with a
  smaller maximum than the engine chunk.
- **CLAP output events are discarded** (`clap_host.rs:1503-1504`,
  `OutputEvents::void()`): a note-generating plugin (arpeggiator) cannot feed another plugin;
  self-rendering instruments are unaffected. Feature gap, not a thread-safety issue.
- **`queue_note_on` 64-held-note cap** (`clap_host.rs:1139,1304-1306`): a legitimate >64-note
  overlap on one instrument silently drops note-ons (covered by the P2 event-cap finding).
- **`param_pending` is acknowledged even when `start_processing` failed** (`clap_host.rs:1420-1425,
  1525-1549`): UI may report a param as applied although no `process()` ran. Plugin-failure path,
  not RT safety.
- **`SwapSequence` leaves `notes_indexed = false`** (`sequencer.rs:273`), forcing the non-indexed
  `chase_at` O(E²) path until the next prepared swap (covered by the legacy finding).
- **`assert_no_alloc` is debug-only for daw-engine tests** (`graph.rs:1756-1758`); release test
  runs do not assert allocation freedom. CI runs debug today, but a release-only gate would be
  blind.

### Checklist coverage (checklist 1, each sub-question)

| Question | Verdict |
| --- | --- |
| Allocation on the callback: `Vec` growth, `Box`, `String`/`format!`, owning clones, HashMap inserts, serde, allocating channel sends | **OK for first-party code** — preallocated scratch (8192), voices `[Voice;16]`, CLAP buffers/EventBuffer, garbage rings; no alloc-shaped calls in non-test `graph.rs`/`sequencer.rs`/`synth.rs`/`fx.rs`/`metronome.rs` process paths; `monotonic_ns`/telemetry are atomics. **P2** for CLAP event-cap drops (no allocation, but lost events). |
| Locking/blocking: Mutex/RwLock, file I/O, logging, syscalls, waits, priority inversion | **OK on the callback** — no `.lock()` in `daw-engine`/`daw-plugins` callback path; the only `Mutex` is `midi_in.rs:109-111` and is `try_lock` only on the OS MIDI thread (`:248,253`), never in the callback. No logging/prints in the audio path (`audio_input.rs:471` is an ignored device test). **P2** for no RT priority / UI work competing. |
| Panic paths: unwrap/expect/panic/todo, unchecked indexing, overflow debug vs release, truncating casts | **OK for reachable first-party paths** — synth pitch clamps to 127 before indexing; voice/rack/clip indexes are `get`/position-checked; tempo boundaries are strict; float→int conversions saturate; `MAX_BLOCK_FRAMES` clamps all scratch. **P3** latent framework >16-param panic and `Metronome::new` overflow. |
| Unbounded work per block: loops scaling with project/note/plugin/file size, >MAX_BLOCK_FRAMES handling | **Findings:** P1 drain burst; P2 per-event plugin splits; P2 legacy quadratic swap/chase; P2 overlapping clips; P2 big memsets. **Oversized device blocks are handled**: `render_interleaved_with` chunks any callback into <=8192-frame (<=256 with automation) sub-blocks (`graph.rs:1021-1109`), CLAP nodes clamp to activation `max_frames` (`clap_host.rs:1464-1467,2157`). Engine tests never exercise >2048 frames (coverage gap). |
| Format assumptions: sample-rate/block-size/channel changes mid-stream, mono/stereo | **OK** — engine sample rate is fixed per stream; a device/backend change recreates the engine (`host.rs:217`, `main.rs:615-689`); no caller of the dead `set_sample_rate` methods; mono output is averaged (`graph.rs:1095-1096`), >2 channels get L/R + zeros (`:1097-1102`); CLAP channel counts validated 1..=8 and mono ports handled (`clap_host.rs:1553-1564`, `framework.rs:451-495`). |
| Priority inversion/wakeups: UI work, recovery scans, waveform rendering stalling the callback | **P2** no RT priority; **P3** telemetry spin; per-frame whole-project sequence compile/UI work is adjacent (prior synthesis P2-20) but not a direct callback wait. |
| Host/device lifecycle, stream rebuilds | **P1** teardown thread/leak (above). Stream rebuild itself recreates the engine and re-attaches MIDI/CLAP; old stream is dropped before `clap.instances.clear()`. |
| UI↔engine ring buffers | **OK** — `rtrb` SPSC rings (`graph.rs:897-902`) + atomics; no mutex. **P3** UI-side `EngineCommands`/`ClapCommands` pending `VecDeque`s are unbounded if the callback stops draining (`engine_commands.rs:10,71`) — UI memory, not RT. |
| Feature-gated code (`asio`/`jack`/`pipewire`/`realtime*`) | **Not compiled/not checked.** Code path is the same CPAL callback; features only forward to cpal (`daw-engine/Cargo.toml`). CI does not build them (prior synthesis P2-22). |
| Offline/export distinction | **OK** — `export.rs` constructs its own `AudioEngine` on a worker/subprocess and may allocate; it does not share the live callback. Same code is exercised offline with plugins active; no callback-only assumption is violated. |

### Subsystem health (this lens)

| Area | Verdict | Basis |
| --- | --- | --- |
| Real-time thread & engine | **At risk** | First-party callback alloc/lock/log-free and bounded; P1 drain burst + teardown thread/leak; P2 per-event plugin calls, event-cap drops, big memsets, overlapping clips. |
| Host/device lifecycle | **At risk** | P1: engine dropped before CLAP instances, so clack deactivates on the UI thread; async teardown can leak. |
| UI↔engine channels | **Healthy with a UI-side caveat** | `rtrb`/atomics everywhere; pending backlogs unbounded only if the callback wedges. |
| Built-in DSP RT safety | **Healthy** | Kernels preallocate; per-frame work bounded by fixed voice/effect counts; no alloc/lock in `daw-plugins` render; P3 param-cap and latent short-slice issues. |
| Timing & tempo, persistence, recording file safety, UI focus/DPI, undo | **Not checked here** — other lenses; only callback-adjacent interactions were traced. |

### Prior audit re-verification (realtime items)

Sources: `audit/2026-12-08/01-realtime-thread-safety.md` (same `9dbdb8e` tree),
`DEEP_ANALYSIS-2026-12-08-synthesis.md` (same tree, ten-agent synthesis), and the root
`DEEP_ANALYSIS-2026-12-08*.md` files (different `f8258ab` tree — **not** used as evidence for
features absent here).

| Prior item | Verdict at `9dbdb8e` |
| --- | --- |
| P1-1 device switch drops mounted CLAP without stop/deactivate; leaks | **Still open, corrected.** Sequence at `main.rs:623-630,249-254` is unchanged. The blanket “leaks and never deactivates” is wrong for ALSA/WASAPI because cpal joins its worker and clack's `PluginInstanceInner::drop` deactivates in `Drop`; the verified defect is that `stop_processing`/deactivate run on the **UI** thread (external clack-host `plugin/instance.rs:232-254`), and an asynchronous backend can still leak (`plugin.rs:392-402`). |
| P1-2 one callback drains an unbounded command burst including many `stop_processing` | **Still open.** `graph.rs:1218,1416,1504-1517`; `clap_sync.rs:195-215`. Kept P1 here because a project switch can queue ~160 CLAP commands/80 stops before the first audio frame; prior synthesis called it P2 “perf cliff” — the mechanism is identical, severity unmeasured. |
| P1-3 sequencer splits at every note event; fixed per-chunk costs and CLAP calls multiply | **Still open, P2.** Mechanism re-read at `sequencer.rs:438-491`, `graph.rs:569-590,687-705`, `clap_host.rs:2087-2169`; all note events still use offset 0 (`graph.rs:534,544`). No benchmark, so prior P1 was inflated to P2 here. |
| P2 legacy sequence swap/chase quadratic | **Still open (latent).** `sequencer.rs:255-275,576-591`; UI uses prepared sequence (`main.rs:718-719`), so app-unreachable. Prior synthesis's “chase Done/mitigated” applies only to the indexed path; the legacy non-indexed path remains. |
| P2 large fixed buffer fills inside a callback | **Still open.** `metronome.rs:95-97` + `graph.rs:236,328-335,1265-1273`; `fx.rs:294-325,480-510`. |
| P2 no RT thread priority; workers compete | **Still open.** Default features empty (`daw-ui/Cargo.toml`, `daw-engine/Cargo.toml`); no priority in `host.rs:266-288`. |
| P2 missing `assert_no_alloc` coverage | **Still open.** List expanded above (metronome, MonitorFeed, Capture, Compressor, framework param/flush, automation-active, oversize block). |
| P2 overlapping audio clips unbounded | **Still open.** `graph.rs:1580-1718`; no clip cap in `model.rs` sanitize. |
| P3 `monotonic_ns` 3×/callback + app-only init | **Still open.** `graph.rs:997,1113,1121`; `command.rs:24-27`; UI pre-init `main.rs:147`. |
| P3 telemetry seqlock spin; latency outside seqlock | **Still open.** `command.rs:604-607,647-679`. |
| P3 framework >16 params / guard test omits two plugins | **Still open.** `framework.rs:200-206,436-438`; `drums.rs:340`; test `lib.rs:184-206`. |
| P3 input peak race | **Still open.** `audio_input.rs:141-143,181-184`. |
| “Checked and OK” items (no alloc/lock/log in first-party callback, clack handler lock-free, bounded caps, panic trace, block/format, input/MIDI, atomics) | **Re-verified by reading**, with the caveats above: clack's `EventBuffer` is Vec-backed and our capacity/guards are best-effort but arithmetically safe for standard events; `AudioPorts` capacity is `sum(channels)+1` and matches the allocated buffers; no third-party process behavior can be proven. |
| Prior synthesis P2-4 CLAP event/held-note caps; automation “sent” bookkeeping | **Confirmed and extended:** add `graph.rs:435-448` marks `param_sent` before queueing, so a failed `push_param_event` sticks until the value moves; `queue_note_off` saturation can clear pending params (`clap_host.rs:1339-1342,1398-1418`). |
| Prior synthesis P1-6 hardware All-Notes-Off/sustain not reaching CLAP | **Still open (adjacent callback correctness).** `graph.rs:1199-1212` (hardware AllNotesOff only synth damper/held pitches), `:1179-1188` (CC64 only to armed track), contrast UI panic path `:1231-1234` → `clap_host.rs:1398-1418`; built-in framework has no CC64 (`framework.rs:553-566`). Not re-ranked here because it is MIDI/CLAP correctness, not RT memory safety; included for the parent's cross-lens table. |
| Prior “Done” for prepared chase/indexed | **Confirmed for prepared paths** (`intervals.rs`, `sequencer.rs:570-575`, `command.rs:123-156`); legacy path exception noted. |

### Recommended sequence

1. **Teardown order (P1):** detach/stop every mounted CLAP node before dropping the stream, drain
   `clap_garbage_rx` with a bounded wait, then clear instances. Add a plugin lifecycle-order/thread
   test. This removes the strict-plugin crash/leak class at every device switch and app exit.
2. **Command-drain budget (P1):** cap CLAP lifecycle ops and total commands per callback with a
   fixed deferral queue; spread project sync over frames. Add a counting test plugin and an
   `assert_no_alloc` burst test. Then re-measure `dsp_load` on project switch.
3. **CLAP event budget (P2):** reserve note/param capacities, check queue results before updating
   `param_sent`, add dropped-event telemetry; test with >64-note and 128-param bursts.
4. **Per-event plugin calls (P2):** pass real event offsets and render full chunks; benchmark
   dense MIDI before/after; this also reduces the fixed `latencies()`/`any_solo` rescans.
5. **Large memsets (P2):** generation-based lazy clears or bounded slices for metronome/delay/
   reverb; test Stop/seek/bypass does not touch whole buffers.
6. **Legacy paths and clip stacking (P2):** delete the legacy commands or route through prepared
   indexes; cap/warn stacked clips after a 100-clip benchmark.
7. **Priority/CI (P2):** document `--features realtime`/backend policy, compile feature builds in
   CI, and consider worker-priority caps. This is a policy decision, not a code bug.
8. **Test gaps (P2/P3):** add the missing `assert_no_alloc` wrappers, the >8192-frame callback test,
   the bypassed-with-params flush test, and the telemetry stress test.

Do not start the god-file splits (`timeline.rs`/`graph.rs`) before 1–3; they would obscure the
lifecycle changes.

### Not checked

- No `cargo` command was run (brief bans it; parent owns build gates). No test result is claimed
  by me.
- No live audio device, listening test, device-switch test with a third-party CLAP plugin, dense-
  MIDI benchmark, loaded-machine run, or callback profiling. All impact magnitudes are code-based
  and labelled Likely/Unknown.
- Feature builds `asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus` were not compiled; macOS
  and Windows binaries were not built. CI parity is another lens (prior synthesis P2-22).
- Third-party plugin behavior (`process`/`start_processing`/`stop_processing` allocating, blocking,
  asserting, or panicking across the C ABI) cannot be verified from the tree; it remains the
  inherent hosting risk. No hostile plugin was loaded.
- `scripts/metrics.ps1` is absent; the skill copy was not executed (PowerShell on Linux).
- Checklists 2–9 (timing math correctness, PDC amounts, recording file safety, persistence, UI
  focus, undo, DSP audibility, CI) were read only where they touch the callback; their findings
  belong to the other lenses.
- The root `DEEP_ANALYSIS-2026-12-08*.md` reports audit a different tree and were not used as
  evidence; the synthesis at `9dbdb8e` was used as a lead only and re-verified where cited.

### Files read

All 60 `.rs` files under `crates/` were opened and read end-to-end (tests included; tests were not
executed). Line counts from `wc -l`. Also read: root `Cargo.toml`, all five crate `Cargo.toml`s,
`.github/workflows/ci.yml`, `scripts/*.ps1|sh`, `plugins/README.md`,
`plugins/free-clap-plugins.json`, root `DEEP_ANALYSIS-2026-12-08-synthesis.md`,
`audit/2026-12-08/01-realtime-thread-safety.md`, and the skill reference files. `Cargo.lock` was
read structurally (versions only). The four `.ttf` assets were not decoded.

| File | Lines |
| --- | ---: |
| `crates/daw-core/src/command.rs` | 818 |
| `crates/daw-core/src/file_io.rs` | 76 |
| `crates/daw-core/src/history.rs` | 457 |
| `crates/daw-core/src/intervals.rs` | 87 |
| `crates/daw-core/src/lib.rs` | 43 |
| `crates/daw-core/src/midi.rs` | 407 |
| `crates/daw-core/src/model.rs` | 3166 |
| `crates/daw-core/src/shared.rs` | 116 |
| `crates/daw-core/src/tempo.rs` | 471 |
| `crates/daw-core/src/time.rs` | 568 |
| `crates/daw-engine/src/audio_edit.rs` | 447 |
| `crates/daw-engine/src/audio_file.rs` | 700 |
| `crates/daw-engine/src/audio_input.rs` | 483 |
| `crates/daw-engine/src/clap_host.rs` | 3028 |
| `crates/daw-engine/src/export.rs` | 1094 |
| `crates/daw-engine/src/fx.rs` | 816 |
| `crates/daw-engine/src/graph.rs` | 3287 |
| `crates/daw-engine/src/host.rs` | 288 |
| `crates/daw-engine/src/lib.rs` | 45 |
| `crates/daw-engine/src/metronome.rs` | 359 |
| `crates/daw-engine/src/midi_in.rs` | 364 |
| `crates/daw-engine/src/sequencer.rs` | 1278 |
| `crates/daw-engine/src/synth.rs` | 646 |
| `crates/daw-engine/src/tempo_clip.rs` | 184 |
| `crates/daw-plugins/src/chorus.rs` | 107 |
| `crates/daw-plugins/src/compressor.rs` | 112 |
| `crates/daw-plugins/src/delay.rs` | 118 |
| `crates/daw-plugins/src/drums.rs` | 357 |
| `crates/daw-plugins/src/dsp.rs` | 164 |
| `crates/daw-plugins/src/framework.rs` | 600 |
| `crates/daw-plugins/src/keys.rs` | 234 |
| `crates/daw-plugins/src/lib.rs` | 396 |
| `crates/daw-plugins/src/reverb.rs` | 172 |
| `crates/daw-ui/src/app_settings.rs` | 167 |
| `crates/daw-ui/src/audio_settings.rs` | 254 |
| `crates/daw-ui/src/capture.rs` | 120 |
| `crates/daw-ui/src/clap_sync.rs` | 308 |
| `crates/daw-ui/src/clap_ui.rs` | 813 |
| `crates/daw-ui/src/clipboard.rs` | 542 |
| `crates/daw-ui/src/clip_edit.rs` | 251 |
| `crates/daw-ui/src/clip_process.rs` | 303 |
| `crates/daw-ui/src/command_palette.rs` | 242 |
| `crates/daw-ui/src/engine_commands.rs` | 212 |
| `crates/daw-ui/src/keyboard_input.rs` | 339 |
| `crates/daw-ui/src/main.rs` | 3024 |
| `crates/daw-ui/src/media.rs` | 310 |
| `crates/daw-ui/src/midi_input.rs` | 65 |
| `crates/daw-ui/src/mixer.rs` | 1682 |
| `crates/daw-ui/src/piano_roll.rs` | 3441 |
| `crates/daw-ui/src/plugin_worker.rs` | 231 |
| `crates/daw-ui/src/project_files.rs` | 1264 |
| `crates/daw-ui/src/recording.rs` | 986 |
| `crates/daw-ui/src/status_bar.rs` | 367 |
| `crates/daw-ui/src/tempo_lane.rs` | 265 |
| `crates/daw-ui/src/theme.rs` | 2835 |
| `crates/daw-ui/src/timeline.rs` | 5650 |
| `crates/daw-ui/src/track_inspector.rs` | 674 |
| `crates/daw-ui/src/track_render.rs` | 368 |
| `crates/daw-ui/src/transport.rs` | 1212 |
| `crates/overdaw-clap/src/lib.rs` | 6 |
| **Total** | **47,419** |

### Appendix — measurement notes

- Inventory: **60 `.rs` files, 47,419 lines**; 5 crates; `cpal 0.18.2`, `rtrb 0.4.1`,
  `clack-host`/`clack-common` 0.2.0 (from `Cargo.lock`).
- Static scan: no `println!`/`eprintln!`/`dbg!` in non-test engine/plugin/core code (the only hit
  is the ignored `audio_input.rs:471` device test). No `.lock()` in the callback path; the only
  `Mutex` uses are `midi_in.rs:126,130,282,283` (handoff, `try_lock` in the MIDI callback, normal
  lock on UI connect/disconnect).
- `assert_no_alloc` sites: 13 in `graph.rs` tests, 4 in `clap_host.rs` tests, 1 in `fx.rs`, 4 in
  `daw-plugins/lib.rs`; missing blocks are listed in the P2 coverage finding.
- `MAX_BLOCK_FRAMES = 8192` (`graph.rs:26`); `MAX_PLUGIN_LATENCY = 65,536` (`clap_host.rs:45`);
  `MAX_CHAIN_LATENCY = 131,072` (`graph.rs:49`); metronome delay line = 262,145 `f32` (~1 MiB);
  command/MIDI/clap/garbage rings = 512 slots (`graph.rs:30,897-902`); CLAP event cap 256 and
  held-note cap 64 (`clap_host.rs:42,1139`); voices 16/track (`synth.rs:9`); tracks 16, returns 4,
  effects 4, param lanes 8 (`model.rs:15-22`).
- No commit was made; no source/config file was edited. Only this report was written.

## Agent 02 — Timing & tempo

- **Mode / scope:** `subsystem:timing-tempo` (checklist 2), independent adversarial re-audit of HEAD `9dbdb8e`. Deep: `daw-core/{time,tempo,intervals,model}` timing/retime/loop fields; `daw-engine/{sequencer,tempo_clip,metronome,graph,export,audio_file,audio_input}` scheduling; `daw-ui/{transport,tempo_lane,recording,media,timeline,piano_roll,track_render,clip_edit,clipboard}` snap/tempo/loop/record math.
- **Tree:** `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog scroll heights", branch `polish/m3-ui-followups`. `git status --short` at intake and at write time: untracked `.opencode/`, prior `DEEP_ANALYSIS-2026-12-08*.md` analyses, and `audit/`. No tracked file changed by this audit.
- **Commands run:** **none — parent owns build gates and the shared `target/`**. This audit used read-only `git`/`rg`/`find`/`wc` and an independent Python replica of the exact `time.rs`/`tempo.rs`/sequencer formulas for numeric probing (400,000 random tick↔sample conversions across 8–192 kHz and 20–300 BPM: 0 mismatches at realistic rates; a second probe found ±1 tick only above tick 9×10¹⁵, discussed in P3). No `cargo` command, no test execution.
- **Metrics:** not run (`scripts/metrics.ps1` is Windows-oriented and was outside this agent's read-only remit). Inventory: 60 `.rs` files, 47,419 lines; all are listed with depth in “Files read”.

### Executive summary

The core conversion layer is genuinely strong: nearest-sample tick↔sample conversion, rounded tempo-boundary anchoring, monotone round-trips at every realistic rate, and zero-drift loop segmentation all held up under independent probing. No P0 and no new P1 was found. The real risks are at feature seams where tempo and rendered audio meet: **freeze/bounce audio is retimed as fixed-speed audio after a tempo edit, so a frozen track plays at the old tempo against the new grid (new P2)**; the known `tick_delayed_by` modulo-zero automation spike, count-in BPM freezing, and loop re-enable during a take remain unfixed; and **WAV export never checks `latency_capped`, so an over-long plugin chain exports misaligned without a warning (new P2)**. Snap/triplet gaps and fixed 60-tick minimums remain polish-level. Most important next fix: make frozen/bounced audio follow tempo (or invalidate it on tempo edits), then the two-line `tick_delayed_by` guard.

### Conversion map (re-derived, not trusted)

PPQ = 960 (`time.rs:7`); `clamp_bpm` = non-finite→120, else 20..=300 (`time.rs:176-181`). “Round” is `f64::round` (half away from zero) then `as u64` (saturating).

| Site | Formula | Rounding / guards |
|---|---|---|
| `time.rs:201 tick_to_sample` | `tick*sr*60/(bpm*960)` | Round; sr 0→0; BPM clamped |
| `time.rs:216 sample_to_tick` | `sample*bpm*960/(sr*60)` | Round; sr 0→0 |
| `time.rs:231 sample_to_tick_floor` | same | Floor |
| `time.rs:185 samples_per_beat/_tick` | `sr*60/bpm`, `/960` | f64; sr 0→0 |
| `time.rs:246 sample_to_beat_f64` | `sample/samples_per_beat` | **ignores tempo map**; no production callers found |
| `time.rs:257 tick_to_musical_position` | div/mod by signature ticks | bar/beat `as u32` then saturating_add |
| `time.rs:43 ticks_per_beat` | `(960*4)/denominator` | **integer truncation** for non-divisors |
| `time.rs:287/297 wrap_tick/sample_in_loop` | `start+((x-start)%len)` | invalid/pre-loop → identity |
| `time.rs:324 next_loop_segment` | split at loop end | exact-end → `hit_loop_end=true`, cursor=start |
| `time.rs:153 snap_tick` | `(tick+step/2)/step*step` | u128, saturates u64::MAX; step≤1 identity |
| `time.rs:167 snap_tick_floor` | `(tick/step)*step` | Floor |
| `time.rs:125 GridDivision::ticks` | Bar/Beat sig-relative; 480/240/120 fixed | no triplet divisions |
| `tempo.rs:174 TempoMap::tick_to_sample` | legacy round ≤ first change; else `round(first+elapsed*sr)` | unrounded elapsed, rounded once |
| `tempo.rs:185 sample_to_tick` | rounded boundary anchor + `round(offset)` | clamped ≤ next change tick |
| `tempo.rs:199 sample_to_tick_floor` | anchor + `floor(offset)` | clamped ≤ next−1 |
| `tempo.rs:212 sample_to_tick_f64` | anchor + fractional offset | clamped ≤ next tick |
| `tempo.rs:115/124 bpm_at_tick/sample` | partition_point | sample version uses rounded boundaries |
| `tempo.rs:138/146 tick_to_seconds(_f64)` | first-change time + segment elapsed | f64; `_f64` clamps/non-finite |
| `tempo.rs:157 seconds_to_tick` | segment by elapsed ≤ s, `round(offset)` | saturating add |
| `tempo.rs:223 next_change_sample` | `round(unrounded start)` | strictly after argument |
| `midi.rs:311 rescale_tick` | `src*960/src_ppq` | round per absolute tick |
| `midi.rs:192/216 export us/beat` | `round(60e6/bpm)` | base to u24; points normalized |
| `sequencer.rs:109 set_sample_rate` | `playhead*new/old` | round; max(1) rate |
| `sequencer.rs:126 set_bpm` | `playhead*old/new` | round; constant maps only |
| `sequencer.rs:140 swap_tempo_map` | nearest tick ± `round(offset*old/new)` | ratio at tempo_tick |
| `sequencer.rs:344 tick_delayed_by` | wrap at loop end; `end−((delay−pos)%len)` | **modulo zero → loop end (P2-2)** |
| `sequencer.rs:442/493` event dispatch | split at event sample; loop-end drain | NoteOffs only drained |
| `metronome.rs:83 start_count_in` | `tick_to_sample(tpb,bpm,sr)*beats` | scalar BPM, saturating |
| `metronome.rs:176 playback clicks` | `tick_to_sample(beat*tpb)` per beat | no cumulative error |
| `graph.rs:1603 audio clips` | tick start/end/fades per chunk; source ratio | per-chunk rounding |
| `graph.rs:1710 schedule query` | `sample_to_tick_floor(sub_start)−1 .. +2` | rounding pad |
| `recording.rs:922 heard_tick` | `playhead + elapsed*sr − block − latency` | **no loop wrap (P2-4)** |
| `recording.rs:683 finish_audio_take` | `sample_to_tick(tick_to_sample(start,@input sr)+frames)−start` | round both ways |
| `media.rs:234 audio import length` | `seconds_to_tick(tick_to_seconds(tick)+duration)` | round |
| `track_render.rs:194 freeze length` | `seconds_to_tick(duration)`, +1 if short | round then ceil-fix |
| `transport.rs:102 tap_tempo` | `60/avg(last ≤5 intervals)` | clamp 20..300 |
| `transport.rs:1022 format_clock` | `round(tick_to_seconds*1000)` | saturating |
| `transport.rs:413 loop fields` | start floor, end div_ceil | sub-beat end rounds up |
| `transport.rs:797 overview seek` | `round(frac*total_ticks)` | frac 1.0 reaches total_ticks |
| `tempo_lane.rs:48 tick_at` | trunc px→tick, `snap_tick`, clamp to [step, canvas] | — |
| `piano_roll.rs:2787 x_to_tick` | px / px_per_tick | round |
| `timeline.rs:4196 pointer_tick` | px / px_per_tick | round |
| `export.rs:279/291` | `tick_to_sample` bounds; `round(tail*sr)` | sr 8k..192k; tail 0..10 s |
| `export.rs:383-391` | skip `start+output_latency`; stopped tail `tail+latency` | no `latency_capped` check (P2-5) |
| `clap_host.rs:1678 transport_event` | `sample_to_tick_f64/960`; secs=`sample/sr` | bar = floor(beats/beats_per_bar) |

### Findings

#### P2-1 — Freeze/bounce audio is retimed as fixed-speed audio, so tempo edits make it drift

- **Where:** `crates/daw-ui/src/track_render.rs:206-218` (freeze creates an `AudioClip` with `follow_tempo: false`, line 213), `:243-249` (bounce uses `add_audio_clip`, whose default is also `follow_tempo:false`), `crates/daw-core/src/model.rs:415-440` (`AudioClip::retime` keeps `duration_secs`, recomputes tick length from the **new** tempo), `:880-894` (`retime_audio_for_tempo` includes `track.frozen` in the retime chain).
- **Confidence:** Verified — every step read; audible outcome Likely (needs a listen, but the arithmetic is exact).
- **Reachable path:** Right-click a track → Freeze/Bounce (or Track Inspector → Freeze) → drag the transport BPM or add/move a tempo point (`main.rs:1879-1883`, `timeline.rs:2064-2067`). `swap_tempo_map` moves the playhead but the frozen/bounced clip is treated as imported audio and only its tick length is rescaled to keep its wall-clock seconds.
- **Impact:** The frozen/bounced track no longer matches the project. At 120→60 BPM it plays the old 120-BPM performance at 1× while the rest of the project runs at 60, i.e. twice as fast musically; it also ends early. Any export made after the tempo edit bakes the misaligned mix. The same track unfreezes correctly, so the error is silent while frozen.
- **Numeric example:** 4-bar 4/4 song at 120 BPM = 8.0 s / 15,360 ticks. Freeze with the default 1.5 s export tail renders 9.5 s; frozen clip length = `seconds_to_tick(9.5)@120` = **18,240 ticks** (4.75 bars). Change BPM to 60: `retime` keeps 9.5 s and sets length = `seconds_to_tick(9.5)@60` = **9,120 ticks** (2.375 bars), while the project’s 4 bars now take 16 s. The frozen audio’s 4 bars of material play in 9.5 s = **2× the project tempo**, then stop 6.5 s before the MIDI tracks. A bounce of the same track behaves identically.
- **Fix direction:** Mark frozen/bounced clips `follow_tempo: true` when committing the render (the render already reflects the tempo map, and stretching preserves the musical span), or block/invalidate freeze while a tempo edit is possible and prompt “Unfreeze to change tempo”; at minimum show a stale badge and warn on export. Test: freeze 4 bars @120, change to 60, assert the frozen clip’s `tick_to_seconds(length)` equals the rendered musical span (16 s, 15,360 ticks) rather than 9.5 s/9,120 ticks, and compare a live render against a fresh engine.

#### P2-2 — `tick_delayed_by` returns the loop-end tick when the delay is a whole number of loops behind

- **Where:** `crates/daw-engine/src/sequencer.rs:344-363`; the modulo branch is line 359, `let behind = (delay - (self.playhead_sample - start)) % (end - start);` and line 360 uses `sample = end - behind`. Consumers: `graph.rs:411` (fader/pan) and `graph.rs:434` (plugin parameter lanes), called per 256-frame automation chunk (`graph.rs:390-451`, `1021-1035`).
- **Confidence:** Verified — code path read; the existing test (`sequencer.rs:716-733`) covers delays 300 and 50 but not a delay that lands exactly on a loop multiple.
- **Reachable path:** Play with a loop; any track/return with automation and a plugin latency (or chain) whose reported delay satisfies `delay = pos_in_loop + k·loop_len` at a 256-frame chunk boundary. Fader delay is `max track latency (+ max return latency for returns)` (`graph.rs:399-409`); stage delay for insert `n` is upstream chain latency (`graph.rs:423-434`).
- **Impact:** For that chunk, the automation lane is read at the loop-end value instead of the loop-start value. A ramp/curve jumps to its end value for 256 frames (5.33 ms at 48 kHz), once per loop at the congruence sample; with a short loop and large latency this can recur every pass.
- **Numeric example:** At 9,600 Hz / 120 BPM / 960 PPQ one tick = 5 samples; loop ticks 480..1,440 = samples 2,400..7,200; playhead tick 490 = sample 2,450 (pos 50). Delay 4,850 = 50 + 4,800 (exactly one loop + pos): `behind = (4,850−50) % 4,800 = 0`, so code returns `sample = 7,200` → tick **1,440** (loop end). The audio at that stage is from the loop start, so expected is sample 2,400 → tick **480**. Delay 300 correctly returns tick 1,390.
- **Fix direction:** `let sample = if behind == 0 { start } else { end - behind };` and add test delays `pos + k·loop_len` (4,850 and 9,650 at playhead 490) expecting 480. This is the prior A2 P2-1, still open.

#### P2-3 — Count-in is frozen at one scalar BPM while tempo edits and the UI flash move underneath it

- **Where:** `crates/daw-engine/src/metronome.rs:83-92` (`start_count_in` stores `beat_samples` from a scalar `bpm`), `:145-166` (clicks at fixed `elapsed % beat_samples`), caller `graph.rs:1255-1259` passes `sequencer.bpm()` (BPM at the playhead only); UI flash/leftover recompute uses the live project map (`daw-ui/src/recording.rs:155-165,182-187`), and the BPM DragValue (`transport.rs:528-544`) plus tempo-lane point drags (`timeline.rs:2064-2067`, `tempo_lane.rs:220-236`) are not gated during count-in.
- **Confidence:** Likely — all read; the musical judgement (should pre-roll follow the map segment before the playhead?) is explicit in the prior audit and still applies.
- **Reachable path:** Stop/Record with count-in → during the 2–8 s count-in drag the transport BPM or a tempo-lane point. The engine keeps the original `beat_samples`; the UI flash uses `bpm_at_tick(start_tick)` from the new map; playback then starts at the new tempo.
- **Impact:** Click train, flashing record button, and the music disagree; the performer is launched at the wrong pulse.
- **Numeric example:** One bar 4/4 at 120 BPM, 48 kHz: beat = 24,000 samples. Drag to 60 BPM one second in: the remaining two clicks still land 0.5 s apart (playback starts at 2.0 s), while the UI flash immediately switches to 1.0 s periods — the last count-in interval is half the musical beat (500 ms error). Pre-roll with a 120→60 tempo point at tick 1,920 and playhead 3,840: the four real preceding beats span 24,000+24,000+48,000+48,000 = 144,000 samples (3 s), but `start_count_in` uses `bpm_at_sample(3,840)=60` for all four and schedules 192,000 samples (4 s instead of 3 s).
- **Fix direction:** Either disable tempo edits (transport + tempo lane) during a pending count-in, or restart the count-in at the new tempo and drive `count_in_beats_left`/flash from engine state. If pre-roll should integrate the map backwards from `start_tick`, pass the `TempoMap` into `start_count_in` instead of one BPM. This is prior A2 P2-2.

#### P2-4 — MIDI/audio takes are misplaced when a loop is re-enabled mid-take (rulers and Ctrl+L are not gated)

- **Where:** `crates/daw-ui/src/recording.rs:922-934` (`heard_tick` extrapolates a linear sample position and never wraps it into the loop), `:349` (record start disables the engine loop) and `:398-400` (restores it on stop). Re-enable paths that are **not** blocked while `recording.session.is_some()`: timeline ruler Shift+drag `timeline.rs:2403-2411`, piano-roll ruler Shift+drag `piano_roll.rs:1958-1971`, and the “Loop selection” clip action (Ctrl+L / menu) `timeline.rs:3167-3173`; main forwards all of them as `SetLoopEnabled(true)`/`SetLoopRange` (`main.rs:2085-2092`, `2421-2428`). Only the transport loop toggle is disabled while recording (`transport.rs:433-434`). Audio takes are affected too: `capture_audio_input` appends wall-clock frames (`recording.rs:568-614`) and `finish_audio_take` places them contiguously from `start_tick` (`:683-701`), so a wrap splices unrelated song positions into one clip.
- **Confidence:** Likely — missing wrap is verified; reachability requires a loop edit during a take plus an event near the wrap.
- **Reachable path:** Record (loop auto-disabled) → Shift+drag a new loop on either ruler or press Ctrl+L on a selected clip → engine loops during the take → hardware/QWERTY note timestamps near the wrap are mapped by linear extrapolation past the loop end; audio after the wrap is time-shifted in the take.
- **Impact:** Notes played just after the wrap are stamped one loop-length late and land after the loop end; an audio take after the wrap is offset against the song by the loop jump. The audio/WAV is not lost, but the edit is wrong and undo does not fix the timeline placement.
- **Numeric example:** Loop ticks 0..15,360 at 120 BPM/48 kHz = samples 0..384,000. Telemetry playhead 383,900, published 200 frames ago, block 0 for clarity: `heard = 383,900+200 = 384,100` → linear `sample_to_tick` = tick **15,364**; the wrapped sample is 100 → tick **4**. Error = 15,360 ticks = 8.0 s of song position (16 beats at 120 BPM). Audio: if the take began 1.0 s before the wrap, the next 1.0 s of captured audio is appended after it while the song jumped back to the loop start, so post-wrap audio is misplaced by loop length − 1.0 s = 7.0 s in song time.
- **Fix direction:** In `heard_tick`, wrap the extrapolated sample into `[loop_start,loop_end)` using the tempo map when `t.loop_enabled`; for audio, either stop the take at the wrap or record the loop splice and split the clip. Gate ruler loop edits and `LoopSelection` while recording exactly as the transport toggle is gated. Test: recording-session loop edit + telemetry across a wrap; audio take across a wrap should either be gated or split. This is prior A2 P2-3, with the additional Ctrl+L path found here.

#### P2-5 — WAV export ignores `latency_capped`, so an over-long plugin chain exports misaligned without warning

- **Where:** `crates/daw-engine/src/export.rs:383` (`output_latency = engine.output_latency_frames()`), `:390-404` (skip and `LatencyChanged` check), `crates/daw-engine/src/graph.rs:245-259` (`latencies()` clamps each side to `MAX_CHAIN_LATENCY = 2×65,536 = 131,072`; `latency_capped()` knows the true chain is longer), `crates/daw-engine/src/clap_host.rs:45,1181` (per-plugin latency ≤65,536 accepted), `graph.rs:1141-1143` publishes the cap flag, `main.rs:1267-1277` warns only in the live UI. Export never reads `latency_capped` (grep: no reference in `export.rs`).
- **Confidence:** Verified code (arithmetic and missing check); reachability Likely — requires a chain whose per-side latency exceeds 131,072 samples.
- **Reachable path:** Mount three insert effects each reporting 65,536 samples of latency (the accepted maximum), or an instrument + two such effects, then Export WAV any range. The live mixer warns “plays early”; export does not.
- **Impact:** Exported audio is not sample-aligned between tracks: the over-long track starts 65,536 samples (1.365 s at 48 kHz) after the compensated tracks, and any range/tail math uses the capped value. The file looks successful and the summary reports the normal duration.
- **Numeric example:** At 48 kHz, 3 × 65,536 = 196,608 samples (4.096 s) of actual insert latency; `MAX_CHAIN_LATENCY` = 131,072 (2.731 s). `latencies()` reports 131,072, other tracks are delayed 131,072, so the long track is 65,536 samples late; `export.rs` skips `start+131,072` and writes the track 1.365 s into the file relative to the others. Tail pass also assumes the capped latency.
- **Fix direction:** Make `render_to_wav` fail with a clear `ExportError` (or extend `ExportError::LatencyChanged`/add `LatencyCapped`) when `engine` reports `latency_capped`, or export with the uncapped sum after pre-allocating sufficient compensation; never silently use the capped number. Test with a mock chain of three 65,536-latency nodes: export must either reject with an actionable message or align sample-exactly.

#### P3-1 — A NoteOn exactly at the loop-end tick never fires; semantics still undecided

- **Where:** `crates/daw-engine/src/sequencer.rs:442-445` (inner loop breaks when `ev_sample >= seg_end_sample`), `:493-512` (loop-end drain fires only NoteOffs, then resyncs to loop start). A NoteOn whose tick equals the loop-end tick maps to the same sample and is consumed without dispatch on every pass.
- **Confidence:** Unknown — code is verified; whether a loop-end tick should be identified with the loop start (cyclic) or treated as outside `[start,end)` is a design decision the checklist hints at (“events exactly at loop end fire once”). NoteOffs at that tick do fire once (test `sequencer.rs:736-779`).
- **Reachable path:** Loop ticks 480..1,320 at 8,000 Hz with a 120→60 tempo map (the existing test setup); a note starting at tick 1,320 (sample 7,000).
- **Impact:** If cyclic identification is intended, that note is silent on every pass; a note ending exactly at the loop end is not.
- **Numeric example:** NoteOn tick 1,320 → sample 7,000 = loop end. Expected (cyclic) at wrap, offset 5,000 in the 9,001-frame test buffer; actual 0 firings per pass.
- **Fix direction:** Decide semantics; if cyclic, dispatch NoteOns with `ev_sample == loop_end_sample` in the drain (they start at the wrap) and add a test beside `loop_crossing_a_tempo_change...`. If exclusion is intended, document it at `sequencer.rs:493`.

#### P3-2 — Snap convention still depends on gesture; timeline grid is only Bar/Beat/Off; no triplet or swing anywhere

- **Where:** Floor: `piano_roll.rs:1713,1771` (create), `:1496` min length; `timeline.rs:1370` (double-click clip), `:1922` (file drop), `:4329` (paste at playhead), `main.rs:2354` (create MIDI clip), `media.rs:138` (audio import). Nearest: `piano_roll.rs:1331` (quantize), `:1856-1859` (note move), `:1951,1955` (ruler loop); `timeline.rs:1976` (clip move), `:2074` (trim), `:2363-2367` (loop edge), `tempo_lane.rs:49-52`. `GridDivision` has only Bar/Beat/Eighth/Sixteenth/ThirtySecond/Off (`time.rs:112-149`), the timeline menu exposes only Bar/Beat/Off (`timeline.rs:469-490`), the piano roll exposes Beat..1/32/Off (`piano_roll.rs:404-424`), and repo-wide `rg -i 'swing|triplet|shuffle' crates` returns zero matches.
- **Confidence:** Verified — all sites read; absence greps clean.
- **Reachable path:** Draw a note at raw tick 400 on a 240 (1/16) grid, then press Q; clip creation floors to 240 while quantize rounds to 480. The timeline cannot snap to 1/8 or 1/16 at all, only to a beat/bar or `Off`.
- **Impact:** The same pointer position produces different ticks depending on gesture; a just-drawn note can jump one grid step on quantize; arrangement clip edits cannot be snapped to sub-beat musical positions; triplet/shuffle parts must be hand-placed at single ticks.
- **Numeric example:** Grid 240: raw 400 create → `snap_tick_floor` = **240**; move/quantize → `snap_tick` = **480** (difference 240 ticks = 125 ms @120 BPM, 250 ms @60). Eighth-triplet = 320 ticks; nearest available grids 240/480, errors 80/160 ticks = 41.7/83.3 ms @120 BPM.
- **Fix direction:** Pick and document one convention per gesture class (cell-floor creation is defensible), make quantize/move of a created note stable, and add `EighthTriplet`/`SixteenthTriplet` (320/160 ticks) plus a swing offset applied only at quantize time (not at scheduling). Add a timeline grid menu with the same divisions as the piano roll. Prior A2 P3-4/P3-5, still open; the timeline menu restriction is an additional finding.

#### P3-3 — Fixed 60-tick minimum note/clip durations are not tempo- or snap-scaled

- **Where:** `recording.rs:257,279,432,797` (`duration_ticks.max(60)`), `piano_roll.rs:1496` (`snap_step.max(60)`), `timeline.rs:2079` (`snap_step.max(60)`).
- **Confidence:** Verified.
- **Reachable path:** Record a short MIDI note, draw a short note with snap Off, or trim a clip at low BPM.
- **Impact:** At low BPM the floor stretches short notes several-fold; with snap Off the piano roll still cannot create a note under 60 ticks.
- **Numeric example:** A 40 ms note @20 BPM = 12.8 ticks → recorded as 60 ticks = 187.5 ms (4.7×); the same floor is 31.25 ms @120 BPM and 12.5 ms @300 BPM.
- **Fix direction:** Express the minimum in seconds (e.g. 15 ms converted via the current BPM) or use 1 tick when snap is Off, keeping a small absolute floor to avoid zero-length notes. Prior A2 P3-6.

#### P3-4 — Engine tempo/sample-rate setters are silent or index-unsafe; no production UI caller

- **Where:** `crates/daw-engine/src/sequencer.rs:126-136` (`set_bpm` returns without change on any non-constant map), `:109-123` (`set_sample_rate` rescales the playhead but does not resync `next_event_idx`), `graph.rs:1274-1276` is the only production `SetBpm` consumer (UI never sends it; `main.rs:714` sends `SwapTempoMap`). `SetBpm` senders are tests only (`rg`).
- **Confidence:** Verified code + caller grep.
- **Reachable path:** API/test callers only today. A future caller changing base BPM on a tempo-mapped project gets neither a tempo change nor a signal; a future device-rate change (or `AudioEngine` reused at a new rate) can place an already-fired event at the new playhead after double rounding, firing it again one sample late/early.
- **Impact:** Silent failure for any future/API caller; rare duplicate/late event on a rate change.
- **Numeric example:** Map 120@0, 60@960; playhead tick 1,920 @48 kHz = sample 72,000. `set_bpm(120)` leaves playhead 72,000 and BPM-at-playhead 60. For rate 48,000→24,000, event tick 1 sits at old sample 25; if the playhead has just passed it at old sample 26, the new playhead is `round(26×0.5)=13` and the new event sample is `round(25×0.5)=13`, so the already-fired event is at the playhead and will be dispatched again.
- **Fix direction:** Remove `Command::SetBpm`/`set_bpm` or make the non-constant case rescale through `swap_tempo_map`; in `set_sample_rate` resync `next_event_idx` (and chase if needed) or document that it may only be called while stopped with a fresh sequence. Add tests for both. Prior A2 P3-7; expanded with the `set_sample_rate` index invariant.

#### P3-5 — Extreme tick values are still not clamped by `sanitized()`; new untrusted loop-field parser overflows in debug builds

- **Where:** `crates/daw-core/src/model.rs:970-1196` clamps BPM, signature, lengths, gains and IDs but not clip/note/audio `start_tick`, note `duration_ticks`, marker ticks, tempo-point ticks or loop start. Plain arithmetic reachable from such values: `model.rs:1576-1577` (`bars*bar_ticks` in `import_midi`), `:1941` (`note.start_tick + shift` in `join_clips`, caller `join_clips`); `daw-ui/clipboard.rs:356` (`end.div_ceil(bar)*bar`), `piano_roll.rs:1403-1414` (`start + offset` in Duplicate), `timeline.rs:3801` (`previous.tick + 1` in automation drag), `main.rs:2832` (`div_ceil(... ) as u32` truncation). **New:** `transport.rs:1053-1073` `parse_loop_start`/`parse_loop_end` do `(bar−1)*beats_per_bar` / `bar*beats_per_bar` on an unbounded parsed `u64`; these run inside the loop `DragValue` custom parsers at `:623-625,642-644`.
- **Confidence:** Verified static arithmetic; reachability needs hand-edited/crafted JSON or typing a huge number into a loop field.
- **Reachable path:** Type `18446744073709551615` into the transport “From” loop field (debug/dev build) → `(u64::MAX−1)*4` overflows and panics at `transport.rs:1065`; release wraps. Or load a JSON project with `clip.start_tick` near `u64::MAX`, then Join clips / Duplicate notes / drag an automation point at that tick.
- **Impact:** Debug-build UI crash from an ordinary text field; release-build silently wrong positions/loop; absurd display values from hand-edited files (f32 px math, `as u32` bars truncate). No memory unsafety.
- **Numeric example:** `parse_loop_start("18446744073709551615", 4)` computes `(18,446,744,073,709,551,614 × 4)` = 73,786,976,294,838,206,456 > u64::MAX; debug panic at the `*`. `paste_notes` with `end = u64::MAX`: `u64::MAX.div_ceil(3840)*3840` overflows instead of saturating. A tick above 2⁵³ also loses exact round-trip: my probe found ±1 tick at tick ≈9.0×10¹⁵ (≈1.5×10⁵ years at 120 BPM / 960 PPQ), so normal sessions are unaffected.
- **Fix direction:** Clamp tick fields in `sanitized()` to a sane bound (e.g. ≤2³¹ ticks) and convert the plain sites to `saturating_mul`/`checked_add`; use `checked_mul`/`saturating_mul` and clamp bar input in `parse_loop_start/end` before converting to f64. Test: u64::MAX tick in each site; typed max bar in both loop fields (debug and release). Prior A2 P3-8, extended with the loop-field parser.

#### P3-6 — SMF export still clamps VLQ deltas and mis-encodes non-power-of-two meters

- **Where:** `crates/daw-core/src/midi.rs:218` (conductor delta `.min(0x0fff_ffff)`), `:267-270` (note delta clamped while `prev_tick` advances to the true tick), `:194` (`denom_pow = trailing_zeros(denominator)`); import ignores TimeSignature and CC/pitch-bend (`:90-137`), adoption only for note-less projects (`model.rs:1556-1564`) and clip length rounds against the **existing** meter (`:1566-1578`).
- **Confidence:** Verified code; realistic reachability low (needs >38 h gaps or hand-edited signatures; UI signatures are 4/8 denominators only, `transport.rs:89-98`; import drops the meter).
- **Impact:** After a clamped gap every later event in that track plays earlier than the project; odd meters export as /1 or /2; MIDI import silently loses meter, controllers and channel identity and can make a 3/4 file a 4/4-length clip.
- **Numeric example:** Tempo point at tick 300,000,000: delta written 268,435,455, error 31,564,545 ticks = 32,880 beats = 4.57 h @120 BPM. Denominator 6 → trailing_zeros 1 → exported `/2`; denominator 3 → `/1`. A 3/4 file of 2,880 ticks imported into 4/4 becomes a 3,840-tick clip.
- **Fix direction:** Split long deltas across no-op/meta events or error; encode a denominator only when it is a power of two, else omit/error; on import, preserve meter and warn that CC/bend are dropped. Test with >2²⁸-tick gaps and 6/8→3/8. Prior A2 P3-9 and synthesis P2-6; still open.

#### P3-7 — `ticks_per_beat` truncates for denominators that do not divide 3,840

- **Where:** `crates/daw-core/src/time.rs:43-46`; `TimeSignature` numerator/denominator are only `max(1)` in `model.rs:1013-1015` and the sanitizer does not restrict to the UI set (4/8).
- **Confidence:** Verified math; unreachable via the UI signature menu, reachable via hand-edited JSON.
- **Impact:** Bar lines, metronome accents and loop-by-bar edits drift from the quarter-note tempo grid cumulatively.
- **Numeric example:** Denominator 7: `3,840/7 = 548` (true 548.57). A 4-beat bar is 2,192 ticks instead of 2,194.3 — −2.3 ticks/bar, −230 ticks after 100 bars (≈0.12 s @120 BPM).
- **Fix direction:** Restrict sanitized signatures to the supported set (or powers of two), or compute bar positions from fractional beats without a truncated tick unit. Prior A2 P3-10.

#### P3-8 — Follow-tempo clips play the previous stretch at the wrong length while a new tempo render is pending

- **Where:** `crates/daw-engine/src/audio_file.rs:469-489`: when `TempoClipRender::new` differs but `pending_tempo` blocks a new request, `build_schedule_for` falls back to `self.tempo_audio.get(&clip.id)` and uses the **stale** buffer regardless of whether its `matches(request)` (line 476-482); the graph then places that fixed-length buffer over the new `start_tick..end_tick` span (`graph.rs:1603-1647`). The test at `audio_file.rs:552-578` asserts only “not silenced”, not correct length.
- **Confidence:** Verified code; audibility Likely during a BPM drag; transient (one worker render).
- **Reachable path:** Follow-tempo audio clip → drag the BPM (each frame requests a new `TempoClipRender`; the worker is single-threaded). While the new stretch renders, the previous buffer is played over the new tick span.
- **Impact:** The clip’s audio runs at the old stretch ratio for the duration of the render; if the new span is longer than the stale buffer (tempo slower), the tail is silent; if shorter, it is cut. After the first change a stale buffer exists, so this is not only a first-load gap.
- **Numeric example:** 4-beat 2.0 s source at 48 kHz = 96,000 frames. At 120 BPM the tick span is 96,000 frames (no render). Change to 60 BPM: required render = 192,000 frames; while pending, a stale 120-BPM 96,000-frame buffer is played over 192,000 frames, so the second half (48,000 frames = 1.0 s) is silent. If the previous render was at 90 BPM (128,000 frames), the last 64,000 frames (1.33 s) are silent.
- **Fix direction:** When a cached render does not `matches(request)`, either stretch the stale buffer to the new target length with a cheap resampler or drop the clip (silence is at least predictable) and surface “stretching…” in the status; alternatively cancel/supersede the in-flight render in the worker so the newest tempo wins. Test: build a 120-render, change to 60 with the worker blocked, assert the schedule either omits the clip or has the new target length.

#### P3-9 — Recorded MIDI timestamps use software callback arrival, not the hardware/driver timestamp

- **Where:** `crates/daw-engine/src/midi_in.rs:246-272`: the `midir` callback ignores its `_timestamp_us` and stamps every event with `monotonic_ns()` at callback entry; `daw-ui/recording.rs:922-934` then extrapolates from the last telemetry. There is no input-latency compensation analogous to `output_latency_frames` (only the audio take has `offset_ms`, `recording.rs:863-873`).
- **Confidence:** Unknown — code is verified; actual USB/driver buffering delay was not measured without hardware.
- **Reachable path:** Record MIDI from a USB keyboard/driver that batches or timestamps events (common on Windows/WASAPI or class-compliant USB). Events may be delivered several milliseconds after the physical key press and are stamped at delivery.
- **Impact:** Recorded notes can be consistently late by the driver/callback delay (and keyboard scan), independent of the PDC compensation; quantize can hide it, but unquantized takes are shifted relative to audio.
- **Numeric example:** A 5 ms callback/driver delay at 120 BPM = 4.8 ticks (10 ms = 9.6 ticks); a 10 ms delay is 9.6 ticks, enough to move a 1/32-grid note (120 ticks) by 8% and a flam by a full 10 ms.
- **Fix direction:** Use the `midir` `timestamp_us` where the backend supplies it (translate to `monotonic_ns` origin if possible), or expose a MIDI input offset in Audio & MIDI Settings and subtract it in `heard_tick`/`record_note_*`; at minimum measure and document the software-arrival assumption. This is a new lead, not a prior-audit item.

### Checked OK (evidence)

- **Core conversions:** `tick_to_sample` → `sample_to_tick` round-trips monotonically for every realistic rate/BPM/tempo map tested by the existing tests (`tempo.rs:402-470`, `time.rs:378-567`) and by my independent 400,000-case probe (8/11.025/16/22.05/32/44.1/48/88.2/96/192 kHz, 20–300 BPM, 0–8 tempo points, ticks 0–300,000): 0 mismatches. Floor/nearest variants are monotone and floor ≤ nearest. Shared rounded tempo boundaries resolve to the last change consistently (`tempo.rs:375-388`).
- **Zero sample rate / extreme BPM:** every conversion returns 0/None/base BPM (`time.rs:186-242`, `tempo.rs:390-399`); `clamp_bpm` handles NaN/±Inf/negative (`time.rs:176-181`).
- **Loop segmentation:** `next_loop_segment` exact-end, multi-wrap, past-end and disabled-loop cases are tested (`time.rs:466-541`); the sequencer has a 10-loop, prime block-size zero-drift test (`sequencer.rs:871-914`). `wrap_sample_in_loop` invalid/pre-loop guards are correct.
- **Tempo edits mid-playback:** `swap_tempo_map` preserves the sub-tick anchor and clamps the playhead below a looping end; dispatched-note retention and BPM-drag no-duplicate tests pass by inspection (`sequencer.rs:140-180,781-815,916-989`). Audio clips keep exact `duration_secs` across tempo edits and moves (`model.rs:2171-2201`), including when a tempo point sits inside the clip.
- **BPM clamping at every entry found:** transport DragValue (`transport.rs:532`), tempo-lane editor/drag (`tempo_lane.rs:106-107,200-201`), tap (`transport.rs:109`), sanitizer (`model.rs:1010`), MIDI import (`midi.rs:94`), MIDI adoption (`model.rs:1561`), `TempoMap::new/constant`, `Sequencer::set_bpm`, clip render (`tempo_clip.rs`).
- **Sample-accurate sequencing:** event chunks split at each event sample, tempo change and loop end (`sequencer.rs:402-517`); CLAP receives notes/automation at chunk boundaries (`graph.rs:589`, `clap_host.rs:1669-1711`); no swing exists to apply at the wrong point.
- **Metronome playback clicks (not count-in):** per-beat `tick_to_sample` has no cumulative drift (`metronome.rs:295-336`); loop wraps re-anchor at the wrapped song sample.
- **Follow-tempo rendering when no drag is in flight:** `TempoClipRender` splits each tempo segment at rounded change samples and telescopes frame counts exactly to the clip’s tick span (`tempo_clip.rs:20-70,164-183`; test 165-183).
- **Export lengths/atomicity:** bounds from tick ranges, frames from `tick_to_sample` once per bound, tail rounded and clamped (`export.rs:272-291`); loop-region pre-roll and latency skip are internally consistent, including when `start+latency > end` (the stopped pass drains the compensation lines and supplies the range); export writes through `AtomicFile` (`export.rs:377-424`, `file_io.rs:29-37`).
- **Automation latency stages:** fader and per-insert delays are derived from the same latency numbers the mixer compensates (`graph.rs:390-451`); the only arithmetic defect is the modulo-zero (P2-2). Automation is evaluated per 256-frame chunk by design (`graph.rs:28,1021-1035`), i.e. ~5.3 ms at 48 kHz, not sample-by-sample; that resolution is below the audible step threshold for typical parameter smoothing, so I did not report it as a bug.
- **Recorded placement, non-loop case:** MIDI timestamps map through `heard_tick` with block + PDC correction (`recording.rs:960-985`); audio takes trim the first drain to the start tick and size the clip through the tempo map at the input rate (`recording.rs:594-603,683-689`); `apply_record_offset` rounds ms→frames once (`:863-873`).
- **MIDI export order/duration when no clamp occurs:** `(tick, order, pitch)` sorting emits NoteOff before NoteOn at equal ticks and clamps note ends to clip ends (`midi.rs:232-288`).
- **Tests:** The source contains boundary tests for loop wrap, tempo boundaries, quantization, retime, count-in, export lengths and recording timestamps. They were **read, not run** (parent owns `cargo`).

### Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Not checked (A1 lens) | Only the sequencer/mixer timing path was read here. |
| Timing & tempo | **At risk** | Core conversions Healthy; freeze/bounce drift, count-in, loop-mid-take, `tick_delayed_by`. |
| CLAP & built-in plugins / PDC | Not checked except export cap | `latency_capped` not consulted by export (P2-5). |
| Recording, export & file safety | **At risk** | Loop re-enable during takes; export cap; freeze tail (prior). |
| Persistence & formats | Not checked (A5 lens) | SMF timing/meter observations only. |
| DSP correctness | Not checked (A1/A3 lens) | Not this lens. |
| UI focus, shortcuts & DPI | Not checked (A6 lens) | Only grid/snap UI math examined. |
| Undo / clipboard / automation | Not checked (A7 lens) | Automation point tick collision arithmetic noted only. |
| Perf & scalability | Not checked (A8/A10 lens) | Extreme tick/parser arithmetic only. |
| Tests & CI | Parent gates | Timing tests exist but were not executed here. |

### Prior audit re-verification (timing items)

The prior `audit/2026-12-08/02-timing-tempo-math.md` describes this exact HEAD, so its timing findings are directly re-checkable. Verdicts are against current source.

| Prior item | Verdict | Current evidence |
|---|---|---|
| Core conversions / boundary anchoring / round-trip | **Done (still true)** | `time.rs:201-242`; `tempo.rs:174-233,402-470`; independent 400k-case probe 0 mismatches at realistic rates. |
| `next_loop_segment` / sequencer zero drift | **Done** | `time.rs:324-371,466-541`; `sequencer.rs:871-914`. |
| Tempo edits mid-playback / audio duration preserved | **Done, except freeze** | `sequencer.rs:140-180,781-815`; `model.rs:2171-2201`; frozen clips are retimed as fixed-speed audio (new P2-1). |
| Metronome playback clicks follow tempo | **Done** | `metronome.rs:295-336`. |
| Follow-tempo clip rendering spans | **Done when no render is pending**; stale path P3-8 | `tempo_clip.rs:165-183`; stale fallback `audio_file.rs:476-485`. |
| BPM clamps at entry | **Done** | Sites listed in Checked OK. |
| Zero sample rate | **Done** | `time.rs:186-242`; `tempo.rs:390-399`. |
| Sample-accurate event scheduling | **Done** | `sequencer.rs:402-517`; `graph.rs:589`. |
| Export lengths / loop pre-roll | **Done**; cap not checked (new P2-5) | `export.rs:272-291,383-404`; `graph.rs:256-259`. |
| `tick_delayed_by` modulo-zero (prior P2-1) | **Still open** | `sequencer.rs:359-360`; unchanged (P2-2). |
| Count-in frozen BPM (prior P2-2) | **Still open** | `metronome.rs:83-92`; `graph.rs:1255-1259`; `recording.rs:155-165,182-187` (P2-3). |
| Loop re-enable during recorded MIDI (prior P2-3) | **Still open; more paths** | `recording.rs:922-934`; rulers `timeline.rs:2403-2411`/`piano_roll.rs:1958-1971`; **Ctrl+L `timeline.rs:3167-3173`** (P2-4). |
| NoteOn exactly at loop end (prior P3) | **Still open (semantics)** | `sequencer.rs:442-445,493-512` (P3-1). |
| Snap convention differs by gesture (prior P3) | **Still open** | Create floors vs quantize/move nearest; P3-2. |
| No triplet grid / swing (prior P3) | **Still open** | `time.rs:112-149`; `rg swing|triplet|shuffle` = 0; timeline menu also only Bar/Beat/Off (P3-2). |
| 60-tick minimums (prior P3) | **Still open** | `recording.rs:257,279,432,797`; `piano_roll.rs:1496`; `timeline.rs:2079` (P3-3). |
| `set_bpm` no-op on non-constant maps (prior P3) | **Still open**; `set_sample_rate` risk added | `sequencer.rs:109-136`; no UI callers (P3-4). |
| Monitor-only drift compensation (prior P3) | **Still open; not re-measured** | `audio_input.rs:227-310`; take path raw `recording.rs:568-614`; no device in this audit. |
| Sanitizer does not clamp extreme ticks (prior P3) | **Still open; new parser overflow** | `model.rs:970-1196`; `transport.rs:1053-1073` (P3-5). |
| MIDI export delta clamp / non-power-of-two meter (prior P3) | **Still open** | `midi.rs:194,218,267-270` (P3-6). |
| `ticks_per_beat` truncation (prior P3) | **Still open** | `time.rs:43-46` (P3-7). |
| Freeze length includes export tail (synthesis P2-2, not in 02 findings) | **Still open** | `track_render.rs:115-122,193-218`; 8.0 s song → 9.5 s/18,240 ticks (+0.75 bar) at 120 BPM. |
| SMF meter/CC/channel loss (synthesis P2-6) | **Still open** | `midi.rs:90-137`; P3-6. |

No prior timing item was found **Regressed**. Items whose features are absent on this branch (looped/warped clips, Note FX, section ops, etc.) are **Obsolete** here and were not evaluated.

### Recommended sequence

1. **Freeze/bounce tempo semantics (P2-1) and export cap (P2-5):** both are small, high-signal fixes at the render/export boundary. Freeze should either set `follow_tempo:true`, invalidate on tempo edit with a prompt, or refuse tempo edits while frozen; export should reject/warn on `latency_capped` instead of silently skipping the capped latency.
2. **Automation modulo-zero (P2-2):** two lines plus two test delays; cheap and removes a recurring 5 ms automation spike for latency-compensated tracks.
3. **Count-in (P2-3) and recording-loop gate (P2-4):** disable tempo/loop edits while a count-in/take is live (or make them take effect correctly), and wrap `heard_tick`/audio at loop boundaries; one predicate family covers the transport toggle, both rulers, Ctrl+L, and the BPM/tempo lane.
4. **Grid polish (P3-2/P3-3):** unify snap conventions, add triplet divisions and the missing timeline divisions, and express minimum note lengths in seconds.
5. **Overflow hardening (P3-5):** clamp tick fields in `sanitized()`, use checked arithmetic in paste/import/duplicate/join, and guard the loop-field parsers; this also protects the UI from crafted project/clipboard input.
6. **Transient stretch and input timestamp (P3-8/P3-9):** make the stale follow-tempo path length-correct or visibly pending, and use/offset hardware MIDI timestamps; both need a listening/hardware pass before changing behaviour.

### Not checked

- **No listening/device/manual pass:** count-in feel, freeze/bounce drift by ear, loop-mid-take audio, export cap audibility, monitor drift on real clocks, MIDI input latency, plugin transport during PDC, and all ear-verification items remain **Unknown** until played. No audio device was opened.
- **No GUI interaction was driven.** Drag/snap/loop/count-in findings are code-path-proven, not mouse-proven; the `parse_loop_start` panic was reasoned from Rust debug-overflow semantics, not reproduced in a running app.
- **No build/test commands run.** `cargo fmt --check`, `cargo clippy`, and `cargo test --workspace` were deliberately left to the parent because this agent must not touch the shared `target/`; the parent’s green gate is not re-claimed here. Feature-gated backends (`asio`, `jack`, `pipewire`, `realtime*`) were not compiled.
- **Coverage depth:** all 60 `.rs` files are listed; every file was inventoried and its timing-relevant content read or grepped, but the timing-irrelevant paint/menu/test scaffolding in `timeline.rs` (5,650 lines), `piano_roll.rs` (3,441), `main.rs` (3,024), `clap_host.rs` (3,028), `graph.rs` (3,287), `theme.rs` (2,835), `mixer.rs` (1,682), `project_files.rs` (1,264), `clap_ui.rs` (813), `track_inspector.rs` (674) was not read line-by-line; `clip_process.rs` was covered only through its call sites/grep. The exact per-file depth is in “Files read”.
- **No fuzzing** of project JSON, SMF, clipboard, or extreme tick fields; the overflow findings are static arithmetic. No profiling/frame-time measurement; no third-party plugin behaviour testing; `Cargo.lock` was inspected structurally only, and `.ttf` assets were not decoded.
- **Prior files:** I read `DEEP_ANALYSIS-2026-12-08.md`, `-codex.md`, `-synthesis.md`, and the old `audit/2026-12-08/02-timing-tempo-math.md` as leads only. I did **not** read the sibling files created during this run (`audit/2026-12-08-10agent/01,03,04,07,08,09` or the `DEEP_ANALYSIS-2026-12-08-10*`/`-2026-12-09-opencode` files) to keep this audit independent.

### Files read

Depth key: **Full** = every line read in this audit; **Deep** = all timing/scheduling/retime/render sections plus nearby tests read, other regions sampled; **Partial** = opened (head and/or named sections) and covered by repo-wide timing greps, not line-by-line. Line counts from `wc -l`.

**daw-core (10 files, 6,209 lines):** `time.rs` 568 Full; `tempo.rs` 471 Full; `intervals.rs` 87 Full; `model.rs` 3,166 Full (four chunks through tests); `midi.rs` 407 Full; `command.rs` 818 Full; `shared.rs` 116 Full; `history.rs` 457 Full; `file_io.rs` 76 Full; `lib.rs` 43 Full.

**daw-engine (14 files, 13,019 lines):** `sequencer.rs` 1,278 Full; `tempo_clip.rs` 184 Full; `metronome.rs` 359 Full; `audio_input.rs` 483 Full; `audio_edit.rs` 447 Full; `host.rs` 288 Full; `lib.rs` 45 Full; `midi_in.rs` 364 Full; `graph.rs` 3,287 Deep (process/automation/audio-clip/transport/count-in tests); `export.rs` 1,094 Deep (bounds/render/atomicity/tests); `audio_file.rs` 700 Deep (decode/schedule/cache/tempo tests); `clap_host.rs` 3,028 Partial (transport_event, latency, note/param queues, process, scan; not all mock scaffolding); `fx.rs` 816 Partial (compensation/SVF/master delay; reverb/tests sampled); `synth.rs` 646 Partial (note on/off/release/bend/render; envelope inner loop/tests sampled).

**daw-plugins (9 files, 2,260 lines):** `lib.rs` 396 Full; `framework.rs` 600 Full; `dsp.rs` 164 Full; `drums.rs` 357 Full; `keys.rs` 234 Full; `delay.rs` 118 Full; `reverb.rs` 172 Full; `chorus.rs` 107 Full; `compressor.rs` 112 Full.

**daw-ui (26 files, 25,925 lines):** `transport.rs` 1,212 Deep (all UI/field/parse sections read; last three test lines sampled); `tempo_lane.rs` 265 Full; `recording.rs` 986 Full; `clip_edit.rs` 251 Deep (split/trim/source-seconds sections and tests; head sampled); `clipboard.rs` 542 Deep (paste/notes/clip flows; tail tests sampled); `track_render.rs` 368 Deep (freeze/bounce commit and tests; head sampled); `app_settings.rs` 167 Full; `audio_settings.rs` 254 Full; `capture.rs` 120 Full; `engine_commands.rs` 212 Full; `midi_input.rs` 65 Full; `media.rs` 310 Deep (loader/import/schedule/waveform; head 1–79 scanned); `clip_process.rs` 303 Partial (clip processing entry points and pickup/trim interactions via grep); `main.rs` 3,024 Deep (transport/tempo sync, timeline/piano-roll dispatch, undo/redo, recording, device restart, tests; menu/dialog paint sampled); `timeline.rs` 5,650 Deep (toolbar/snap, ruler/loop, move/trim/fade, tempo lane, automation, overview, tests; remaining paint/test scaffolding sampled); `piano_roll.rs` 3,441 Deep (toolbar/snap/tools, grid edit/move/resize/quantize, ruler loop, note editor, grid/painting, tests; remaining helpers sampled); `project_files.rs` 1,264 Partial (guard/save/export/import/recovery paths); `mixer.rs` 1,682 Partial (head, meter/fader machinery, timing-relevant grep); `theme.rs` 2,835 Partial (head, slider/focus machinery, timing-relevant grep); `clap_ui.rs` 813 Partial (rack header, param/automation interactions); `clap_sync.rs` 308 Partial (lifecycle/restart); `track_inspector.rs` 674 Partial (head/frozen short-circuit; automation UI sampled); `status_bar.rs` 367 Partial (load/selection plumbing); `command_palette.rs` 242 Partial (command list/flows); `plugin_worker.rs` 231 Partial (worker/timeout/cancel); `keyboard_input.rs` 339 Partial (shortcuts/note input; on-screen keyboard sampled).

**overdaw-clap (1 file, 6 lines):** `lib.rs` 6 Full.

**Manifests / CI / scripts / docs:** root `Cargo.toml` Full; `crates/{daw-core,daw-engine,daw-plugins,daw-ui,overdaw-clap}/Cargo.toml` Full; `.github/workflows/ci.yml` Full; `scripts/build-overdaw-clap.sh` Full; `scripts/build-overdaw-clap.ps1` and `scripts/install-free-clap-plugins.ps1` heads/flows; `plugins/free-clap-plugins.json` 205 lines (head/manifest structure) and `plugins/README.md` 41 lines; `Cargo.lock` structural only; root Markdown (`DEEP_ANALYSIS-2026-12-08.md`, `-codex.md`, `-synthesis.md`) and `audit/2026-12-08/02-timing-tempo-math.md` read as leads. `AUDIT_FINDINGS.md` is absent from this tree.

### Checklist 2 coverage

- **Round-trip / floor-vs-round / PPQ / extremes / bar-loop off-by-one:** checked; core clean; one P3 extreme-tick precision note.
- **Tempo map edits: what rescales / audio lengths / fades / adoption:** checked; MIDI clip ticks and automation ticks correctly stay musical; audio seconds preserved; **freeze/bounce exception P2-1**; import adoption/meter still P2-6 prior.
- **Loop wrap (tick/sample/next segment): events at loop end, zero-length/nested loops, jumps + chasing/CC/bend:** wrap/segment arithmetic clean; NoteOn-at-end P3-1; MIDI note chasing implemented via `chase_at`/`SequenceNoteIndex`; CC/pitch-bend are not part of the sequence model (live bend only), so CC/bend chasing after a jump is **not implemented** (feature absence, noted under SMF/P3-6 rather than re-reported as a new bug).
- **Snap/grid/swing: triplet divisions, bypass, minimum length, quantize:** P3-2/P3-3; no triplet/swing/bypass exists.
- **Overflow in u64/usize from paste/import/huge projects; BPM clamps at every entry:** BPM clamps verified at all entries; overflow P3-5 (new loop parser); paste/duplicate/join still unsafe.
- **Sample-accurate automation/MIDI across loop jumps and tempo changes:** event scheduling is sample-accurate; automation is intentionally 256-frame-chunked and PDC-delayed (P2-2 arithmetic bug); MIDI loop chasing is implemented and tested; CC/bend absent.

## Agent 03 — CLAP hosting & PDC

- **Mode / scope:** Independent adversarial lens 3 (checklist 3; checklist 6 where it touches kernels): `daw-engine/src/clap_host.rs`, `graph.rs` latency compensation, `fx.rs` `CompensationDelay`, `export.rs`; `daw-ui/src/clap_sync.rs`, `clap_ui.rs`, `plugin_worker.rs`, `track_render.rs`; `daw-plugins/src/{framework,lib,dsp,drums,keys,chorus,compressor,delay,reverb}.rs`; `overdaw-clap`; CLAP build/install scripts and manifests. Read-only: no source/config edit, no cargo, no destructive git.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"), branch `polish/m3-ui-followups`. Tracked tree clean; untracked are `.opencode/`, prior `DEEP_ANALYSIS-*.md`, and `audit/`. This file is the only write.
- **Commands run:** none — the brief forbids cargo and the parent owns gates. All claims are static-read claims; where a listen/device is required the finding says so. A prior/parallel gate of 215 passed + 1 ignored is quoted only as context, not re-verified here.
- **Metrics:** 60 `.rs` files / 47,419 lines: `daw-core` 10/6,209; `daw-engine` 14/13,019; `daw-plugins` 9/2,260; `daw-ui` 26/25,925; `overdaw-clap` 1/6. Six `Cargo.toml`s (root + five crates), root/plugin/CI/script/manifests read.

### Executive summary

The **steady-state PDC arithmetic is correct**: every plug-in latency is read once at activation, summed per chain, delayed once per track/return, and the master bus has no CLAP rack at all — only latency-free built-in delay/reverb. The compensation chain is covered by real numeric tests (37-sample cross-track, latent return, clamped chain, per-stage automation). The failures are all around the steady state: plug-in tails are never read, live third-party CLAP still runs bare on the audio callback, a latency change or seek resets every compensation line to silence, and plug-ins without CLAP state lose all edits without dirtying the project.

Top 3 risks: (1) exported/frozen reverb/delay tails are cut at the fixed user tail (default 1.5 s) while `PluginTail` is registered and ignored; (2) one native `.clap` can crash or freeze the DAW because load/process/GUI all run in-process; (3) mounting/bypassing/removing a latent plug-in or seeking with one blanks the mix for the new delay length — up to 1.365 s for a maximum-latency plug-in, 85 ms for a typical 4096-sample linear-phase EQ. The single most important next fix is the tail contract plus compensation priming, followed by failure isolation.

The built-in kernels are allocation-free and mostly finite/clamped, but the Delay ping-pong arithmetic is subtly wrong, the GM map silently drops 30+ keys, and non-finite/denormal/smoothing gaps remain in Chorus/Compressor/Drums/Reverb.

### Latency / PDC path trace (re-verified line by line)

#### Where latency enters

- `ClapAudioNode::activate_from_instance` (`crates/daw-engine/src/clap_host.rs:1156-1231`) activates the instance, reads the CLAP `latency` extension once at `:1177-1184`, caches it in `latency_samples` (`:1215`), and rejects `> MAX_PLUGIN_LATENCY = 65_536` (`:45,1181-1184`). `legacy`/`reactivate` uses the same path (`:904-919`).
- `ClapAudioNode::latency()` (`:1258-1264`) returns `0` while bypassed, else the cached value. It is not re-read until a full `reactivate` (restart path; `clap_sync.rs:82-115`).
- Built-ins register **no** `PluginLatency` (`crates/daw-plugins/src/framework.rs:233-241`): Drums/FmKeys and all effects have no lookahead/oversampling and their dry path is sample-aligned, so 0 is correct. This tree has **no limiter, EQ, or oversampling plug-in**; prior findings about those in `f8258ab` are Obsolete here.
- There is **no master CLAP rack**: `Project` has no `master_effects` (grep of `daw-core`/`daw-ui`/`daw-engine` finds none); `master_delay`/`master_reverb` are built-in mix effects (`graph.rs:781-782,1058-1067`) with dry paths, so they contribute no PDC source.

#### Where it is summed

- `ClapTrackSlot::effect_latency` sums all insert nodes (`clap_host.rs:1817-1823`).
- `effect_input_latency(track, n)` = instrument latency + every insert before `n` (`:1863-1874`).
- `track_latencies` returns `(instrument, effects)` (`:1876-1883`).
- `TrackMixer::latencies` takes `max(instrument+effects)` over non-frozen instrument tracks and `max(effects)` over returns, each clamped to `MAX_CHAIN_LATENCY = 2 × 65_536 = 131_072` (`crates/daw-engine/src/graph.rs:49,245-253`); `uncapped_latencies` is `:261-277`; `total_latency() = tracks + returns` (`:280-283`).
- Published via `publish_output_latency` (`:1141-1144`; `crates/daw-core/src/command.rs:604-606`) and consumed by recording `heard_tick` (`crates/daw-ui/src/recording.rs:920-934`, which subtracts `output_latency_frames` and `block_frames`).

#### Where it is compensated, once per path

`TrackMixer::render_chunk` (`graph.rs:569-774`):

1. Dry synth/audio/monitor is delayed by `instrument_latency` with `dry_compensation` **before** the CLAP instrument is added (`:681-693`). This aligns the dry path with the instrument's own output delay.
2. Track filter + all CLAP inserts run in place (`:696-706`).
3. `track_compensation` delays by `track_latency − (instrument+effects)` on instrument tracks and `return_latency − effects` on returns (`:709-718`). Total per track = `track_latency`; per return = `track_latency + return_latency`.
4. Post-fader sends are tapped after step 3 (`:720-754`), so returns receive audio already aligned to `track_latency`.
5. Instrument-track dry is then delayed by `return_latency` with `return_alignment` (`:755-760`), so dry and wet coincide at `track_latency + return_latency`.
6. The metronome is delayed by the total (`metronome.mix_into`, `crates/daw-engine/src/metronome.rs:194-205`; call `graph.rs:1068-1074`; delay line `MAX_CHAIN_LATENCY*2+1`).

Automation reads each lane at its stage delay (`graph.rs:390-451`): instrument at 0; insert *n* behind earlier inserts (`:423-433`); return inserts behind `track_latency` (`:426-432`); track fader behind `track_latency` (`:405-409`); return fader behind `track_latency+return_latency`. `tick_delayed_by` wraps across the loop (`sequencer.rs:340-363`).

#### Worked examples (48 kHz; existing tests pass)

- **Cross-track:** effect reports 37 samples on B; `track_latency=37`; B compensates 37; A compensates 0; impulse at frame 256 appears at 293 on both; `output_latency_frames()==37` (`graph.rs:3203-3286`).
- **Return:** effect 37 on the return; dry `return_alignment=37`, wet return compensation 0; dry+wet coincide at 293 (`graph.rs:3077-3156`).
- **Automation stages:** two 37-sample inserts + return insert give `[74,0,37,111,74]` for [track fader, insert1, insert2, return fader, return insert] (`graph.rs:1761-1836`).
- **Instrument + inserts + return:** instrument 37 + insert 37 + return 37: `track_latency=74`, `return_latency=37`, total 111; a track with no plug-ins is delayed 74+37=111; the instrument track is 37 (dry comp) + 37 (instrument) + 37 (insert) + 0 (track comp) + 37 (return align) = 111; the return is 74 (send) + 37 (effect) + 0 = 111. Export skips 111 and appends `tail+111`; written length is exactly `end-start+tail` (`export.rs:383-416,525-570`; verified arithmetically).
- **Clamp:** 4 × 60,000 = 240,000 > 131,072; that side is compensated only 131,072, plays early by 108,928 samples ≈ 2.27 s; telemetry warns once (`graph.rs:3159-3200`; `main.rs:1267-1278`).

#### Verdict on "reported once, summed once, compensated once"

- **No double or zero compensation found in the steady state.** Instrument latency is included in both dry alignment and `track_latency`, but `track_compensation` subtracts the same `instrument+effects`, so each path ends at `track_latency` exactly once. Bypassed nodes report 0 and pass audio directly. Frozen tracks contribute 0 and carry no nodes. Returns are fed after track compensation and aligned to `return_latency` exactly once; dry tracks get `return_alignment` exactly once.
- **No master-bus CLAP PDC is missing** because no master CLAP rack exists in this tree. Built-in master delay/reverb are parallel wet adds with a dry path; they are not latency-compensated and do not need to be.
- **The defect is transition state, not arithmetic** — see P1-3.

### Tail / export-length trace

- `PluginTail` is queried and stored in `OverDawSharedHandler.tail` (`clap_host.rs:457,505`) and the host registers `HostTail` (`:678`). The audio-thread `HostTailImpl::changed` only sets a bool on `OverDawAudioProcessorHandler` (`:636-647`); **grep across the workspace finds no `tail.get(...)` and no reader of `tail_changed`**. This is dead plumbing.
- Built-ins register only audio ports, params, state, and (instruments) note ports — no `PluginTail` (`framework.rs:233-241`).
- Export length is **user `tail_secs` only**: default 1.5 s (`export.rs:95-104`), clamped 0–10 s (`:286-291`), rendered as `tail_frames + output_latency` after stop (`:391`). Live playback rings correctly because processing continues (`sequencer.rs:387-395`); export/freeze is where it is cut.
- Freeze/bounce inherits the 1.5 s default because `TrackRenderJob` uses `ExportConfig::default()` (`crates/daw-ui/src/track_render.rs:115-122`) and then derives the clip length from the rendered duration (`:193-218`). A 4-bar 120 BPM (8 s, 15,360 tick) track freezes to 9.5 s / 18,240 ticks (+0.75 bar); a later FullSong export includes that extra tail and then appends its own 1.5 s.
- Numeric tail loss for the stock reverb (`reverb.rs:16-29,134-135`): `feedback = size*0.28+0.7`; at default size 0.7, fb=0.896, longest comb 1617 samples @44.1k (36.7 ms), RT60 ≈ 2.31 s; a 1.5 s cut is ≈ −39 dB. At size 1.0, fb=0.980, RT60 ≈ 12.5 s; a 1.5 s cut is ≈ −7.2 dB (audible chop), and even the 10 s maximum cuts at ≈ −48 dB. Stock Delay at Time 375 ms / Feedback 0.35 has echoes past 1.5 s; at Time 2 s a note at the song end has its first echo entirely outside the default tail (`delay.rs:16-21,89-104`).
- `ExportRange::FullSong` bounds are musical content only (`export.rs:54-83`); the tail is added after. The written length is exact; the problem is what is omitted, not extra/missing frames.
- Master built-in reverb/delay are also cut by the same user tail; they have no `PluginTail` either. A 100 %-wet built-in return is the default "add return" workflow (`main.rs:755-773`; `clap_host.rs:274-294`), so this is the common case.

### Findings

#### P1-1 — Plugin tail is collected, signalled, and never honoured; exports and freezes cut reverb/delay tails

- **Where:** `crates/daw-engine/src/clap_host.rs:457` (`tail: OnceLock<Option<PluginTail>>`), `:505` (queried), `:643-647` (`HostTailImpl::changed` writes an unread bool), `:678` (registered); no `PluginTail::get` anywhere (grep). `crates/daw-plugins/src/framework.rs:233-241` registers no `PluginTail`; `crates/daw-engine/src/export.rs:95-104` default 1.5 s, `:286-291` clamp 0–10 s, `:391` tail phase; `crates/daw-ui/src/track_render.rs:115-122,193-218` freeze/bounce length.
- **Confidence:** Verified for the missing read/registration and length arithmetic; **Likely** for the audible cut (needs a render/listen).
- **Reachable path:** New project → add return track (built-in Reverb/Delay at 100 % wet) or insert built-in Delay → File ▸ Export full song with defaults, or Freeze/Bounce a track with reverb. `render_to_wav` renders the song and then exactly `tail_secs + output_latency` (`export.rs:389-416`), so the decay past 1.5 s is not written.
- **Impact:** Exported WAVs and frozen renders end mid-decay; a 0 s tail with a 5 s reverb loses almost everything, and the UI gives no hint that a plug-in reported a longer tail. Bounce adds a 1.5 s silent tail into the arrangement; freeze redefines the song length by +0.75 bar at 120 BPM.
- **Fix direction:** Implement `PluginTail` for Reverb and Delay (reverb: `ceil(ln(0.001)/ln(fb) * comb_seconds)`; delay: `time * ln(0.001)/ln(feedback)` for feedback > 0, plus one delay time; cap at e.g. 30 s). Read it at activation/restart, keep per-project `max(plugin_tail)`, export `max(user_tail, plugin_tail)` with a UI note when the plugin wins, and use the same authority for freeze/bounce. For bounce, default to 0 tail or trim to source content; for freeze, do not let the tail extend `ExportRange::FullSong` bounds. Prove with a mock `PluginTail` returning 50,000 samples: export a click and assert non-zero output after the old 1.5 s point and exact final length; add a 100 %-wet stock reverb at Size 0.9/1.0 and assert the file end is below −60 dB, not −7 dB.

#### P1-2 — Live third-party CLAP is loaded and processed in-process; one bad plug-in crashes or freezes the DAW

- **Where:** load: `crates/daw-ui/src/clap_sync.rs:254-262` (UI thread) → `crates/daw-engine/src/clap_host.rs:752` (`unsafe PluginEntry::load`), `:807-829` (`PluginInstance::new` + `activate` + latency read). Process: `crates/daw-engine/src/graph.rs:991-1001` (CPAL callback) → `graph.rs:2116-2123`/`:2158-2165` → `clap_host.rs:1525-1545` (`ensure_processing_started`/`processor.process` bare; only `Err` is `.ok()`-discarded). No `catch_unwind` in the workspace (grep). GUI open also runs on the UI thread (`clap_host.rs:950-969`).
- **Confidence:** Verified mechanism (code read and grep); occurrence is plugin-dependent (**Likely** for any buggy native .clap). A native segfault has P0 consequence but is a known in-process hosting limitation, so rated P1 as prior audit A3/P1-7.
- **Reachable path:** Install any `.clap` under `~/.clap` (scan only calls descriptor enumeration in a subprocess, `plugin_worker.rs:188-231`), mount it, play. A hang in `process()` blocks the CPAL callback forever; a segfault kills the process. A returned `start_processing`/`process` error sets `start_failed` (never reset) or falls through to dry passthrough / silent instrument (`clap_host.rs:1528-1531,1565-1574`), with no telemetry and no retry. `log_issue_count` (`:493-495`) has no caller.
- **Impact:** Loss of unsaved edits / frozen UI / dead audio from one plug-in. The good scan isolation (per-bundle subprocess + 15 s kill + mtime blacklist) creates false confidence: discovery faults are contained, use faults are not.
- **Fix direction:** Short term: wrap the Rust-visible calls in `catch_unwind(AssertUnwindSafe(..))` (or rely on clack-plugin's wrapper for built-ins), latch a per-node failure flag, surface it in the track/insert UI, and make export fail instead of silently rendering dry. Medium term: load-validation in the scan worker (instantiate + activate + one silent block), and out-of-process hosting for third-party plug-ins. Native segfaults cannot be made safe in-process; document that. Prove with a fixture that panics in `process`: DAW survives, node reports failure, export refuses; a fixture that hangs: scan/load path reports timeout rather than freezing the app.

#### P1-3 — Any latency change or seek resets every compensation line to silence (no pre-roll)

- **Where:** `CompensationDelay::process` resets cursor/`primed` whenever `delay != frames` and emits zeros until primed (`crates/daw-engine/src/fx.rs:31-49`, esp. `:33-35,42`); `TrackMixer::reset_compensation` (`graph.rs:328-335`) is called on `StopAndRewind`/`SeekTick` (`:1265-1273`); mounting/removing/bypassing a node changes `latencies()` (`graph.rs:245-283`) with no priming/Crossfade (`drain_clap_commands` `:1415-1455`; `SetBypassed` `:1443-1453`; `clap_host.rs:1258-1264`). The `dry_compensation` (`:681-686`), `track_compensation` (`:709-718`) and `return_alignment` (`:755-760`) all share this class.
- **Confidence:** Verified code; audible duration **Likely** (needs a listen). With 37 samples it is 0.8 ms; with 4096 samples 85 ms; with 65,536 samples 1.365 s; with the 131,072 cap 2.73 s.
- **Reachable path:** While playing, add/bypass/remove a latent insert or instrument, or seek/stop then play with one mounted. `SetNode` is drained on the next callback; `latencies()` rises from 0 to L; every other track's `track_compensation` changes 0→L and resets; the new plugin's own output is also silent for its internal L. The whole mix loses L samples (not merely delayed): the first L samples of every track are discarded.
- **Impact:** An audible hole on a routine edit, and up to seconds of silence on play-after-seek with a high-latency plug-in. A bypass toggle can also make the mix jump forward/back by L. The UI only warns once if the chain *exceeds* the cap, not for this.
- **Fix direction:** On any latency change, pre-roll the new delay from audio already in flight (copy the tail of the old line / render L frames and discard before output), or crossfade old/new alignment over one block. On seek/play, render `total_latency` frames of pre-roll before exposing output (or prime from the audio before the seek point). Alternatively, keep a bypassed plug-in's latency in the PDC total to avoid the change on bypass. Prove with the 37-sample fixture: mount mid-render and assert no zero-run longer than one block on a non-plugin track; seek with 4096 and assert the first block matches the dry reference; add a bypass on/off case.

#### P1-4 — Plug-ins without CLAP `state` lose every parameter edit and may not even dirty the project

- **Where:** `crates/daw-engine/src/clap_host.rs:850-856` returns `Ok(Vec::new())` when no `state` extension; `try_load_instance_state` silently returns `Ok(())` with no extension (`:1103-1106`). `ClapPluginConfig` stores only `state_blob` (`crates/daw-core/src/model.rs:453-467`). `snapshot_clap_states_into_project` writes a blob only when it differs (`crates/daw-ui/src/clap_sync.rs:122-165`, condition `:142-152`), so empty==empty never records anything. The editor sets `is_dirty = true` (`clap_ui.rs:733-745`), but the next service tick recomputes dirty from project bytes (`main.rs:870-878`) and flips it back because the project did not change.
- **Confidence:** Verified code; reachability **Likely** for any third-party plug-in that omits the optional CLAP `state` extension.
- **Reachable path:** Mount a stateless plug-in → move a parameter → close/reopen the project, restart the audio device, or restart the app. `sync_clap_plugins_to_engine` sees both blobs empty and skips (`clap_sync.rs:224-241`); the new instance starts at defaults. A close/New may not prompt because `is_dirty` is false.
- **Impact:** All knob/preset edits revert silently, and the normal "unsaved changes" guard does not protect them. Built-ins are unaffected (they implement state); this is a third-party compatibility hole.
- **Fix direction:** When `state` is unavailable, persist the enumerated `list_params()` values in `ClapPluginConfig` (new optional field), replay them after activation, and mark the project dirty when they change. Warn once at mount. Prove with a stateless mock: edit → reactivate → value retained (or warning asserted); clean project + edit → File ▸ New prompts.

#### P2-1 — Auxiliary audio ports are silently fed silence and `IS_MAIN` is ignored

- **Where:** `inspect_plugin_capabilities` collects only channel counts per port and ignores `AudioPortFlags::IS_MAIN`, `port_type`, and `in_place_pair` (`crates/daw-engine/src/clap_host.rs:1608-1635`). Buffers are allocated for every port (`:1194-1204`), but `process_block` copies audio only into the first input port (`:1489-1495`) and reads only the first output port's channels 0/1 (`:1552-1564`); all other ports stay zeroed for the node's lifetime. No sidechain feature exists in the DAW (grep `sidechain` = 0 hits), but a third-party sidechain compressor/gate is accepted as a normal effect.
- **Confidence:** Verified by construction (zero-fill) and code read.
- **Reachable path:** Mount a sidechain compressor/gate with 2 input ports, a multi-out drum sampler, or a plug-in whose main output is not port 0. The loader accepts it; no warning.
- **Impact:** The sidechain hears permanent silence (never ducks), extra outputs vanish, and a non-port-0 main output can make the track silent/misrouted. This is silent wrong audio, the worst host failure mode. Rated P2 here because the DAW has no sidechain routing feature to satisfy; prior A3 rated the same code P1. At minimum it must warn/reject rather than misroute.
- **Fix direction:** Select the port flagged `IS_MAIN` for the track feed/output; route sidechain ports explicitly or reject/warn at load for >1 input port, >2 output channels, or main port != 0. Add a two-input-port test asserting the sidechain buffer receives audio or the load is rejected with a visible error.

#### P2-2 — Editing a Read-automated parameter is reverted within one chunk; `params.clear`/`request_flush` are ignored

- **Where:** Manual edit path: `clap_ui.rs:727-746` sends `ClapTrackCommand::SetParam` and never touches the lane's `enabled`; engine `SetParam` calls `forget_sent_params` (`graph.rs:1455-1466`, comment "the lane wins again"), and the next automation pass re-sends the lane value (`:390-451`). No UI code sets `ParamLane.lane.enabled = false`. `HostParamsImplMainThread::clear` is a no-op (`clap_host.rs:632`); `request_flush` only sets an atomic (`:555-559`) and is consumed only in `flush_bypassed` (`:1427-1442`), so an active plug-in's flush request is never honoured.
- **Confidence:** Verified code; audible fight **Likely** when the lane has points.
- **Reachable path:** Add an automation lane for a CLAP parameter, play, drag the same parameter in Parameters…; the audio follows the lane within ≤256 frames (~5.3 ms at 48 kHz), the slider snaps back on the next 250 ms refresh, and nothing explains why. A plug-in that loads a preset and calls `params->clear()` keeps being re-sent the old lane.
- **Impact:** User edits of automated parameters are impossible without first finding and disabling the lane; preset/clear semantics are defeated. This is exactly the checklist's "editing a param switches its lane Off" failure.
- **Fix direction:** On a manual param edit, switch that lane Off (and optionally arm Write) or show a "Read is controlling this" badge with an explicit override. Implement `params.clear` by dropping the cached lane/value; call `params.flush` at the next block whenever requested, active or bypassed. Prove: lane with a point + drag → value stays at the edit and lane is Off; a clear/flush mock asserts one flush after request.

#### P2-3 — Parameter rescan clears the editor cache but not automation lanes; stale IDs/ranges reach plug-ins

- **Where:** `service_clap_instances` only clears `param_cache` on rescan (`crates/daw-ui/src/clap_sync.rs:53-55`); `take_params_rescan` collapses all flags (`clap_host.rs:880-883`). Existing `ParamLane`s keep old `param_id`/`min`/`max`/`stepped` (`crates/daw-core/src/model.rs:739-760`); `apply_automation`/`ParamAutomation::value_at` use those stored ranges (`graph.rs:418-449`; `command.rs:90-98`). The host does not clamp queued `SetParam` values to a cached spec (`clap_host.rs:1270-1291`).
- **Confidence:** Verified code.
- **Reachable path:** Update/replace a plug-in whose parameter layout changes while a project with lanes is open; the `params.rescan` flags fire, the editor refreshes, but lanes continue to automate the old ID and map through the old range.
- **Impact:** Dead lanes (silent automation), out-of-spec values sent to third-party plug-ins, or wrong values after a range change. No UI signal.
- **Fix direction:** On rescan, re-enumerate and drop/remap lanes whose ID vanished or spec changed (mirror the chain-edit remap in `clap_ui.rs:404-447`), and clamp/host-validate queued values against the current spec (NaN → default). Prove with a mock plugin changing a param range across restart: lane either remaps or is removed, and no out-of-range value is received.

#### P2-4 — Freeze/bounce extends the clip by a fixed 1.5 s tail; FullSong export then inherits it

- **Where:** `TrackRenderJob` builds `ExportConfig::default()` with `tail_secs: 1.5` (`crates/daw-ui/src/track_render.rs:115-122`); `render_track` calls `export_tracks_to_wav` with that config; the result length becomes the clip length (`:193-218`). `ExportRange::FullSong` bounds use clip lengths (`export.rs:54-83`), so the frozen/bounced tail is now musical content.
- **Confidence:** Verified mechanism/arithmetic; audible silence **Likely**.
- **Reachable path:** Freeze or bounce a 4-bar 120 BPM (8 s) track with any reverb/delay or with no tail at all. Frozen clip length becomes 9.5 s = 18,240 ticks instead of 15,360 (+0.75 bar); a later FullSong export is 1.5 s longer and then appends the user tail again. Bounce creates a new track with a 1.5 s audio tail.
- **Impact:** The song's end moves after a freeze/bounce; silence is baked into the arrangement; subsequent exports carry the error forward. It also silently truncates any real tail longer than 1.5 s (see P1-1).
- **Fix direction:** Pass an explicit tail policy: bounce = 0 unless the user asks; freeze = `max(plugin_tail, 0)` but do not let it extend `FullSong` bounds (trim the musical clip or exclude the frozen tail from the project end). Add a test: freeze an 8 s 4-bar track with no reverb → clip length exactly 15,360 ticks; with a 3 s reverb → rendered audio rings but project end remains 4 bars (or the user explicitly opts in).

#### P2-5 — Render children have no deadline; bounce/freeze cannot be cancelled; a latency-changing plug-in aborts export after a successful restart

- **Where:** `plugin_worker::child` is spawned with `timeout: None` for renders (`crates/daw-ui/src/plugin_worker.rs:175-180`); `render_track` passes `cancel: None` (`:153-173`); only full export passes a cancel flag (`project_files.rs:929-940`). `export.rs:401-404` returns `LatencyChanged` if `output_latency` changes, even though `poll_offline_plugins` succeeded in restarting the node (`:433-493`).
- **Confidence:** Verified code.
- **Reachable path:** A plug-in hangs in `process()` during bounce/freeze → the worker thread blocks forever, `poll_track_render` never completes, and the job slot stays occupied (`track_render.rs:90-93`). Full export can be cancelled manually but has no automatic idle/overall deadline. A plug-in that requests restart mid-export is successfully reactivated, then the next latency comparison aborts the render.
- **Impact:** Bounce/freeze wedges the app until restart; full export can hang until the user notices; a legitimate restart aborts an otherwise successful export with a generic error.
- **Fix direction:** Give render children a launch/idle deadline with heartbeat extension (mirror scan's 15 s), and a cancel flag for bounce/freeze. On restart-with-new-latency, adjust skip accounting/restart the render from sample 0 once instead of aborting. Prove with a hanging mock: bounce returns an error/cancel within the deadline; a latency-changing mock export completes aligned.

#### P2-6 — Shared 256-event buffer and 64 held-note table silently drop notes and automation

- **Where:** `CLAP_EVENT_CAPACITY = 256` (`clap_host.rs:42`) shared by params, notes, and automation per node; drops at `:1284-1291` (params), `:1301-1306` (note-on when held table full), `:1339-1342` (note-off overflow escalates to all-notes-off); `queue_all_notes_off` clears the whole buffer including pending params when saturated (`:1403-1405`); `held_seq_notes: [..; 64]` (`:1139`).
- **Confidence:** Verified.
- **Reachable path:** Dense parameter automation (up to 8 lanes per track) plus a chord burst in one 256-frame chunk, or >64 overlapping sequencer notes on one CLAP instrument. The 65th note is dropped with no synth fallback (`graph.rs:532-537` routes exclusively to CLAP when an instrument is active); a dropped param event is marked "sent" before queueing (`graph.rs:438-448`) so it sticks until the value changes.
- **Impact:** Missing notes/automation with no diagnostic. The choke-clears-all path is correct for stuck-note avoidance but collateral param loss is silent.
- **Fix direction:** Separate param and note queues or reserve note slots; return a bool from `queue_note_on` and surface a drop counter in telemetry; make `apply_automation` only mark sent after a successful push. Prove with a 65-note chord and an 8-lane automation flood: either everything sounds or a visible drop counter increments.

#### P2-7 — Built-in Delay ping-pong omits the left channel from the right delay line

- **Where:** `crates/daw-plugins/src/delay.rs:108-111`:
  ```rust
  let input_l = dry_l * (1.0 - cross * 0.5) + dry_r * cross * 0.5;
  let input_r = dry_r * (1.0 - cross * 0.5); // missing + dry_l * cross * 0.5
  ```
- **Confidence:** Verified arithmetic.
- **Reachable path:** Any track using `org.overdaw.delay` as an insert/return; Ping-pong defaults to 0.5. A centered mono impulse writes L=1.0, R=0.75 at cross=0.5 (right first echo −2.5 dB); at cross=1.0 L=1.0, R=0.5 (−6 dB); a hard-left source writes 0 into the right line at cross=1.
- **Impact:** A stock stereo effect is audibly lopsided on the first echo and shifts the image left for centered/left-panned material. No crash.
- **Fix direction:** `let input_r = dry_r * (1.0 - cross * 0.5) + dry_l * cross * 0.5;`. Add a centered-impulse test rendering past one delay time and asserting L/R echo peaks within 0.1 dB at cross 0/0.5/1, plus a hard-left case.

#### P2-8 — GM drum map is incomplete; keys 54, 58, 60–87 silently do nothing while the test claims full coverage

- **Where:** `crates/daw-plugins/src/drums.rs:64-83` maps 35–53 and 56–59 to 12 pieces, with `_ => return None`; `note_on` ignores unmapped keys (`:333-337`). The test `every_drum_on_the_gm_map_sounds…` (`crates/daw-plugins/src/lib.rs:210-237`) iterates only 20 keys and omits implemented 52/53/55.
- **Confidence:** Verified.
- **Reachable path:** Assign OverDAW Drums, import/create GM percussion notes at 54 (tambourine), 58 (vibraslap), 60–87 (bongos/congas/timbales/agogo/woodblocks/cuica/maracas/shaker/jingle bell/bell tree/castanets/triangles). Notes are visible in the piano roll but produce no audio.
- **Impact:** A GM MIDI drum part loses whole percussion lines; the unit test certifies a map it does not cover.
- **Fix direction:** Map the missing GM keys (or explicitly document a supported-key list), and make the test iterate 35..=87 asserting each key either sounds and decays or is on the documented unsupported list; add 52/53/55 to the level/decay loop.

#### P2-9 — Scan duplicates built-ins and strands failed bundles; there is no clear-blacklist or plug-in relink flow

- **Where:** `plugin_worker::scan` seeds `builtin_clap_plugins()` and appends every scanned entry with no ID dedup (`crates/daw-ui/src/plugin_worker.rs:188-222`); the host dedups only per `(bundle_path, id)` (`clap_host.rs:332-401`). The mtime blacklist is read/written at `plugin_worker.rs:196-213` with no UI to clear it (`clap-scan-failures.json` appears only there). `load_from_path` requires `.clap` inside `default_clap_search_paths()` (`clap_host.rs:739-751`); save relativizes bundle paths under the project folder (`project_files.rs:275-299`), making a portable project fail the trust gate on reopen; no relink flow exists.
- **Confidence:** Verified.
- **Reachable path:** Install the repo's own `OverDAW.clap` (scripts do this) → Scan → two entries per `org.overdaw.*`; choosing the disk copy bakes an absolute path into the project. A plug-in that timed out once (slow disk/AV) stays hidden until its mtime changes, with no message. A project whose `.clap` was saved relative to the project folder silently fails to mount on reopen.
- **Impact:** Duplicate/ambiguous plug-ins, a project that depends on a non-portable path, and an invisible forever-blacklist. Not audio corruption, but repeatable "my plug-in disappeared".
- **Fix direction:** Filter scanned IDs already provided by built-ins (or skip the packaged bundle); add "Rescan all / clear failures" and show blacklisted bundles; either allow project-contained bundles with a warning or add a guided relink/install that copies/registers the bundle in a search path with consent. Add tests: one entry per built-in ID; a cleared blacklist rescans; a project-relative bundle mounts after relink.

#### P2-10 — Hardware All-Notes-Off and sustain do not correctly reach CLAP instruments

- **Where:** `graph.rs:1199-1212` (`LiveMidiEvent::AllNotesOff` clears only the built-in synth damper and sends live note-offs for still-held pitches; no CLAP `CC64=0`/choke). Contrast UI panic `Command::AllNotesOff` → `TrackMixer::all_notes_off` → `clap_rack.queue_all_notes_off` (`graph.rs:475-482,1231-1234`; `clap_host.rs:1398-1418`). `CC64-down` is forwarded to the **armed** track only (`graph.rs:1178-1188`), while note-offs route to the originating track (`:1167-1176`). Built-in instruments have no CC64 case (`framework.rs:553-566`).
- **Confidence:** Verified code; audible outcome **Likely**.
- **Reachable path:** Pedal down on a CLAP instrument → key up (latched) → hardware CC120/CC123/System Reset (`midi_in.rs:56-83`). The synth damper clears and live note-offs send, but the CLAP instrument never sees CC64-up or a choke; latched voices ring. Arm-switch between note-on and pedal-down misroutes sustain.
- **Impact:** The emergency stop fails for exactly the stuck-note cases users panic about; a mounted CLAP instrument changes a working sustain workflow. Prior audits P1-6 still open.
- **Fix direction:** On hardware `AllNotesOff`, send per-instrument live note-offs plus `CC64=0` (and optionally a key-scoped choke) without killing sequencer notes; broadcast CC64-down to every track holding a live note; add a framework damper latch. Test with a mounted FmKeys: CC64=127 + key-up + hardware CC123 → silence, while a sequenced drone survives.

### P3 — polish / tech-debt (grouped)

#### P3-1 — GUI scale, editor polling, and per-frame editor probing

- **Where:** No host call to `Gui::set_scale` exists (grep: only the test mock, `clap_host.rs:2311`); `request_resize` is an acknowledged no-op (`:533-538`); `service_clap_instances` returns early without `audio_host`, so `poll_editor`/`poll_main_thread` stop when audio is stopped (`clap_sync.rs:45-57`); the rack calls `has_editor()` every frame per slot (`clap_ui.rs:149-157`), which calls into the plug-in.
- **Confidence:** Verified absence; visual/focus impact **Unknown** (needs a scaled display / device stop).
- **Fix:** Call `set_scale` with egui pixels-per-point after editor create/show; poll editors from a path not gated on `audio_host`; cache `has_editor` per instance. Prove with the mock GUI log and a 150 % display pass.

#### P3-2 — Latency cap leaves one side playing early by up to seconds; only a one-time status message

- **Where:** `MAX_CHAIN_LATENCY = 2 × 65_536 = 131_072` (`graph.rs:49`); `latencies()` clamps each side (`:245-253`); a chain of 3 × 60,000 = 180,000 is compensated only 131,072 and plays early by 48,928 samples (≈1.02 s at 48 kHz); the test uses 4 × 60,000 and 108,928 samples (`graph.rs:3159-3200`). `main.rs:1267-1278` shows one status when the flag rises; no per-track badge.
- **Confidence:** Verified.
- **Fix:** Show a persistent per-track warning and disable/refuse the over-limit mount, or raise the buffer cap (memory cost) and document it. Test the UI flag per track, not just the engine boolean.

#### P3-3 — Built-in DSP non-finite, denormal, and smoothing gaps

- **Non-finite:** Chorus has no `is_finite` guard and writes input into its feedback lines (`chorus.rs:88-104`, writes `:97-98`); with Feedback > 0 one non-finite sample recirculates forever. Delay/Reverb sanitize input (`delay.rs:106-107`; `reverb.rs:141-142`). Compressor passes NaN for the current sample; a **+Inf** sample is worse: `gain_to_db(Inf)=Inf` (`dsp.rs:11-13`), `target=Inf`, `reduction` becomes Inf (`compressor.rs:82-92`); the next finite sample computes `Inf - Inf = NaN`, so `reduction` and `wet` stay NaN and the track is silent forever (in-app ingress is narrow; standalone hosts can feed it). No test feeds NaN/Inf.
- **Denormals:** Reverb flushes comb/allpass state below `1e-20` (`reverb.rs:39-44,60`); Delay feedback/delay SVF, Chorus feedback, and FmKeys `tine` do not (`delay.rs:95-111`; `chorus.rs:95-99`; `keys.rs:217`); no FTZ/DAZ anywhere (grep). Long feedback tails can spend seconds in subnormals.
- **Zipper:** Drums Level/Drive (`drums.rs:342-343,353-354`), Chorus Spread (phase jump, `chorus.rs:85,93-94`), Reverb Pre-delay (integer read jump, `reverb.rs:137,144`), Delay Feedback (`delay.rs:89,110`) step at block rate; the smoothed counterparts are the done-right pattern.
- **Confidence:** Verified code; audible/CPU impact **Likely/Unknown**.
- **Fix:** Mirror Delay/Reverb's finite guards in Chorus and Compressor output; flush feedback/tine state below 1e-20 or enable FTZ centrally; wrap the four unsmoothed controls in `Smoothed` (and interpolate pre-delay). Add NaN/Inf-in/silence-out and parameter-ramp tests; add 44.1/96 kHz construction tests (today only 48 kHz, `lib.rs:157`).

#### P3-4 — Built-in note/state edge cases: stale Drums params, same-key release, keyless choke, non-atomic state load

- **Where:** Drums `trigger` reads its cached `self.params` (`drums.rs:149-151`) refreshed only at `render` start (`:339-343`), while `framework::process` dispatches events before rendering the next span (`framework.rs:436-481`); the first note after load/preset at t=0 uses defaults/previous values. `FmKeys::note_off` releases every voice with the same key (`keys.rs:161-169`). `NoteChoke(_) => kernel.choke()` silences all voices regardless of key (`framework.rs:549`); OverDAW's own host sends `match_all`, so this affects other hosts. State load applies entries incrementally and accepts empty/foreign blobs (`framework.rs:386-409`).
- **Confidence:** Verified code; audible effects small/plugin-host-dependent.
- **Fix:** Add a `Kernel::set_params` hook after param events and before note dispatch; match note-off by `(key, id)` or voice; implement key-scoped choke; parse state into a fixed array and validate magic/count/identity before applying. Add tests: first-hit-after-load uses loaded params; two same-key overlapping notes release correctly; a one-key choke leaves other drums; truncated/zero-count/foreign blobs are rejected without partial application.

#### P3-5 — Installer/build scripts can destroy a working install; no integrity/exit checks

- **Where:** `scripts/install-free-clap-plugins.ps1:77-78` deletes the destination bundle *before* copying the replacement; `:90-92` downloads installer `.exe` to a predictable `%TEMP%\<asset>.exe` and runs it with no hash/signature check and no exit-code check; `:47,67,90` passes `Authorization: Bearer $env:GITHUB_TOKEN` to asset URLs that redirect off `api.github.com` (whether PowerShell forwards it is **Unknown**); `scripts/build-overdaw-clap.sh:11-14` and `.ps1:13` hardcode `target/release` (breaks under `CARGO_TARGET_DIR`) and overwrite the installed `.clap` in place; macOS is a hard error (`build-overdaw-clap.sh:10`).
- **Confidence:** Verified by reading; token/redirect behaviour **Unknown**.
- **Fix:** Stage into a GUID temp dir and atomically replace only after a successful copy; pass `-NoNewWindow -PassThru` and check `ExitCode`; add SHA-256 pins to `plugins/free-clap-plugins.json`; use separate headers for API vs asset downloads; resolve `CARGO_TARGET_DIR`/query cargo metadata; add a macOS `.clap` bundle layout. Prove with a failing copy and a nonzero installer exit.

#### P3-6 — Test and CI gaps in this lens

- **Where:** `daw-plugins/src/lib.rs:184-207` checks param IDs/defaults for only four of six plug-ins and uses `dedup()` without sorting (a non-adjacent duplicate survives); the GM test covers 20 keys (`:210-237`) and omits implemented 52/53/55; no tail, mid-stream latency mount, seek pre-roll, sidechain/multi-port, stateless state, rescan-lane, export-PDC, NaN/Inf, or 44.1/96 kHz test. CI is default-features Ubuntu+Windows only (`/.github/workflows/ci.yml:17,30-32`), so `asio/jack/pipewire/realtime` and macOS are never built and no CI job packages or dlopen-smoke-tests the `overdaw-clap` bundle; `plugins/README.md:17` claims clap-validator coverage with no CI evidence.
- **Confidence:** Verified.
- **Fix:** Add the tests named in each finding (max 3–4 high-value fixtures: a tail-reporting plug-in, a latency-changing plug-in, a stateless plug-in, a two-input-port plug-in); sort+dedup param IDs and include all six INFO tables; run a feature/macOS CI job and a `dlopen`/`nm -D` smoke test for the built `.so`. Pair each test with the regression it prevents.

#### P3-7 — Residual CLAP hosting polish (grouped; all still open)

- **State/param thread safety:** `snapshot_clap_states_into_project` calls `save_state` on the UI thread while `process()` runs (`clap_sync.rs:122-165,230-235`); `load_state` is in-place without deactivate (`:230-235`). This is plugin-dependent (**Likely**) and is also a per-frame whole-state serialization cost on every param edit (`:116-119`; `clap_host.rs:1271-1276,1420-1425`). Fix: throttle snapshots (250 ms / drag-end) and deactivate-load-reactivate for state restore; accept-if-thread-safe otherwise.
- **Unbounded plugin-reported counts:** `list_params` allocates `Vec::with_capacity(count)` from `params_ext.count()` (`clap_host.rs:1042-1043`); a buggy plugin returning `u32::MAX` aborts the UI. Cap at 1024 with an error; prove with a mock.
- **Corrupt state fails the whole mount:** `load_from_entry` propagates state errors (`clap_host.rs:816-820`), `sync` removes the slot (`clap_sync.rs:282-292`); retry with defaults + warning instead.
- **`expect` panics:** `clap_sync.rs:75,104,202` panic if the reservation arithmetic breaks; replace with graceful defer (`sync_pending` exists).
- **Garbage overflow leak:** `retire_clap_garbage` / monitor feed `mem::forget` on a full 16-slot overflow (`graph.rs:1467-1474,1504-1517`); a stopped UI leaks retired processors. Make engine teardown flush garbage; prove `leaked_garbage_count == 0` after stop with a backlog.
- **Teardown stop thread:** `into_stopped` stops a started processor on the UI thread when the engine was torn down first (`clap_host.rs:1582-1591`); keep the fallback only as debug-assert and add an engine shutdown handshake.
- **Mount rejection silent:** engine returns the node if the track slot vanished (`graph.rs:1426-1439`) and `clap_sync` removes the record without setting `clap.error`; surface it.
- **Transport constants:** `tempo_inc: 0.0`, header time 0, no last-block indication (`clap_host.rs:1693-1707`); document or fill from adjacent tempo-map deltas if clack exposes it.
- **Unclamped queued values / duplicate IDs / path trust:** `queue_param_value`/`queue_automation_value` pass f64 through (`clap_host.rs:1270-1291`); external duplicate param IDs are not rejected; `load_from_path` requires a search-path bundle with no relink (`:739-751`). Clamp/validate and add a guided relink.

### Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | At risk | First-party callback is alloc/lock-free under test; live CLAP `process()` runs bare on it (P1-2). |
| Timing & tempo | Not checked (out of lens) | Only PDC/automation stage delays traced; `tick_delayed_by` loop edge remains a P3 lead. |
| CLAP & built-in plugins / PDC | At risk | Steady-state PDC is single-counted and tested; tail, in-process execution, latency transitions, aux ports, state lose (P1/P2). |
| Recording, export & file safety | At risk | Export length/skip math is exact; tails and render deadlines are wrong; recording alignment uses the same PDC total. |
| Persistence & formats | At risk | State blobs are the only plug-in persistence; stateless/corrupt blobs lose or unmount settings. |
| DSP correctness | At risk | Kernels are allocation-free and bounded by default, but Delay stereo, GM map, NaN/Inf/denormal/zipper gaps. |
| UI focus, shortcuts & DPI | Not checked (out of lens) | CLAP editor scale/polling only (P3). |
| Undo / clipboard / automation | At risk | Param cache/engine sent-cache invalidate on undo via `SwapPreparedSequence`; manual edits still fight Read lanes (P2). |
| Perf & scalability | At risk | Per-frame whole-state snapshots and per-frame `has_editor`/list refresh on the UI thread; magnitudes unmeasured. |
| Tests & CI | At risk | 215-test gate is green per parent, but this lens has no tail/mid-mount/seek/aux/stateless/export-PDC tests; CI skips features/macOS. |

### Prior-audit re-verification (CLAP/PDC only)

The prior `audit/2026-12-08/03-clap-hosting-pdc.md` was written at the same HEAD. Every claim below was re-read against current lines; it is quoted only to avoid re-reporting as new.

| Prior item | Verdict | Current evidence |
| --- | --- | --- |
| P1-1 plugin tail ignored | **Still open** | no `PluginTail::get`; `framework.rs:233-241`; export `:286-291,391`; see P1-1. |
| P1-2 auxiliary ports silent | **Still open** | `clap_host.rs:1489-1495,1552-1564,1608-1635`; see P2-1. |
| P1-3 latency change silences mix | **Still open** | `fx.rs:31-49`; `graph.rs:709-718,1265-1273`; see P1-3. |
| P1-4 in-process load/process | **Still open** | `clap_host.rs:752,807-829,1533-1545`; no `catch_unwind`; see P1-2. |
| P1-5 stateless plugins lose edits | **Still open** | `clap_host.rs:850-856`; `clap_sync.rs:142-152`; see P1-4. |
| P2 start/process failure latched & silent | **Still open** | `clap_host.rs:1132,1528-1531,1543-1545,1565-1574`; `StartProcessingFailed` never constructed. |
| P2 state save/load on UI thread | **Still open (Likely)** | `clap_sync.rs:147,230-235`; no quiesce; residual P3. |
| P2 unbounded `Vec::with_capacity(params.count())` | **Still open** | `clap_host.rs:1042-1043`; residual P3. |
| P2 corrupt state fails whole mount | **Still open** | `clap_host.rs:816-820`; `clap_sync.rs:282-292`. |
| P2 export child watchdog / latency abort | **Still open** | `plugin_worker.rs:180`; `export.rs:401-404`; see P2-5. |
| P2 256/64 event caps | **Still open** | `clap_host.rs:42,1139,1284-1306,1339-1342`; see P2-6. |
| P2 garbage overflow leaks | **Still open** | `graph.rs:1504-1517`; residual P3. |
| P2 GUI scale/poll | **Still open** | no `set_scale`; `clap_sync.rs:45-57`; residual P3. |
| P2 `expect` reservation panics | **Still open** | `clap_sync.rs:75,104,202`; residual P3. |
| P2 rescan clears cache not lanes | **Still open** | `clap_sync.rs:53-55`; see P2-3. |
| P3 teardown stop off audio thread, transport constants, unclamped queue, silent mount rejection, path trust/no relink, dialect/channel notes | **Still open** | `clap_host.rs:1582-1591,1693-1707,1270-1291,739-751`; `graph.rs:1426-1439`; residual P3. |
| f8258ab limiter/EQ/oversampling, Sampler, Groups, sidechain routing, master FX rack, Note FX, Save-Take-As | **Obsolete here** | Those files/fields do not exist at `9dbdb8e`; no master CLAP rack, no sidechain, no limiter/EQ/oversampling. |
| f8258ab tail/PDC/in-process/CC64 panic/CI/installer/test gaps | **Still open where applicable** | Tail/PDC/in-process/CC64/CI/installer above; no regressions found. |
| Concurrent sibling A6 delay ping-pong / GM map | **Independently confirmed** | `delay.rs:108-111`; `drums.rs:64-83`; both reported as P2 here. |

### Checked OK (evidence-backed, not silence)

- **PDC arithmetic:** per-track delay is `instrument + effects + (track_latency − instrument − effects) = track_latency`; returns add `return_latency` once; dry is aligned by `return_alignment` once; total = tracks+returns. Cross-track/return/clamp/automation tests pass in the prior gate; the code paths and test expectations were re-read (`graph.rs:3077-3286,1761-1836`).
- **Master bus:** no CLAP rack; built-in master delay/reverb are parallel wet effects with dry paths, so no PDC source is omitted. No double compensation from the master path.
- **Export length:** `start_sample + output_latency` skip and `tail_frames + output_latency` tail produce exactly `end−start+tail` written frames; the existing `frames_written` test at `export.rs:1065-1092` pins 18.25 s for a 9-bar song.
- **Built-in latency:** no lookahead/oversampling; chorus/delay/reverb wet delays are part of the effect, dry is aligned; compressor has no lookahead. Reporting 0 is correct.
- **Bypass:** `latency()` returns 0 and `process_block` passes audio through (`clap_host.rs:1258-1264,1473-1487`); frozen tracks are excluded from latency and mounts (`graph.rs:261-277,651-655`; `clap_sync.rs:175-192`).
- **Automation stages:** instrument 0, insert at `effect_input_latency`, track fader `track_latency`, return fader `track_latency+return_latency`; test pins `[74,0,37,111,74]` (`graph.rs:390-451,1761-1836`).
- **Metronome:** click delayed by total latency; 700-sample test pins the onset (`metronome.rs:194-205,338-350`).
- **Recording:** `heard_tick` subtracts block+PDC once (`recording.rs:920-934`); the audio-take first-buffer path uses the same tick (`recording.rs:594-603`).
- **Scan isolation:** per-bundle subprocess, 15 s `SCAN_TIMEOUT`, output-file removal, mtime blacklist, symlink-aware bundle discovery (`plugin_worker.rs:32-33,188-231`; `clap_host.rs:213-263,412-441`). Load-path isolation is the gap, not scan.
- **RT hygiene of host wrappers:** atomic-only log/restart/callback/flush flags; pre-allocated ports/events; `process_block` no allocation in the tested path; `assert_no_alloc` rack test (`clap_host.rs:2829-2850`).
- **Built-in kernel allocation/clamping:** every kernel allocates in `new` only; built-in param events/state/preset/text parse all clamp (`framework.rs:94-100,266-284,386-403`; `lib.rs:40-63`); param IDs/defaults manually checked for all six; max params 10 ≤ 16.
- **Limits:** `MAX_TRACKS=16`, `MAX_RETURNS=4`, `MAX_TRACK_EFFECTS=4`, `MAX_PARAM_LANES=8` enforced at UI construction, model `sanitized`, graph arrays, and exporter `.take(...)` sites (`model.rs:15-22,970-1195`; `graph.rs:218-237,864-877`; `export.rs:326-341`; `clap_ui.rs:134-141`; `track_render.rs:103-107`).
- **State cache invalidation on the reachable undo path:** `sync_project_to_engine` sends `SwapPreparedSequence` (`main.rs:856,717-720`), whose engine handler calls `forget_all_sent_params` (`graph.rs:1384-1396`), and state loads clear `param_cache` (`clap_sync.rs:224-241,296-298`). No stale engine sent-cache bug was found on undo/redo/history-jump; the residual state issues are stateless/save-error/corrupt-blob, above.
- **GUI lifecycle:** create/show/hide/destroy/close-poll tested; editor destroyed on `Drop` (`clap_host.rs:695-700,950-1017`; test `:2705-2766`). Open failure sets an error when `create` fails.
- **Sanitisation:** plugin output is `sanitize_sample`d (`clap_host.rs:1664-1667`), decoded audio and soft clip map non-finite to 0 (`audio_file.rs:174-190`; `graph.rs:1555-1568`), so in-app ingress is narrow; the NaN/Inf kernel gaps are standalone-host/low-reachability P3.

### Recommended sequence

1. **Tail contract (P1-1):** implement `PluginTail` in Reverb/Delay, read it at activation/restart, export `max(user_tail, plugin_tail)`, and apply the same policy to freeze/bounce. This is the highest audible correctness win and removes the freeze-length side effect.
2. **Compensation priming (P1-3):** pre-roll/crossfade on latency change, mount/unmount/bypass, and seek. Use the existing 37-sample fixture plus a 4096-sample fixture; assert no zero-run longer than one block and no missing samples after seek.
3. **Failure isolation (P1-2):** add `catch_unwind` around the Rust-visible process/start/stop calls, latch and surface `start_failed`/process errors, make export fail rather than render dry, and validate load in the scan worker. Document that native segfaults require out-of-process hosting.
4. **State/data loss (P1-4, P2-3):** persist param values for stateless plug-ins, stop ignoring `save_state` errors, remap/drop lanes on rescan, and switch the edited lane Off on manual edit.
5. **Aux ports (P2-1):** select `IS_MAIN` and either route or explicitly reject/warn on sidechain/extra outputs before accepting a mount.
6. **Length/watchdog (P2-4, P2-5):** zero/plugin-tail policy for bounce, keep FullSong bounds musical, add render deadlines and bounce/freeze cancel, and handle latency-changing restarts instead of aborting.
7. **Event caps / Delay ping-pong / GM map (P2-6…P2-8):** separate queues or telemetry, fix the missing crossfeed, complete or document the GM map, extend the tests.
8. **P3 hygiene:** GUI scale/poll, latency-cap badge, DSP finite/denormal/smoothing, installer staging/integrity, and the feature/macOS/bundle CI jobs. Sequence these after the P1/P2 fixes so the tests land with the behavior.

### Not checked

- **No cargo/build/test run:** the brief forbids cargo and the parent owns the shared target. No fmt/clippy/test/feature build was performed here; the 215-pass gate is quoted from the parent, not independently verified.
- **No listening/ear/device pass:** tail audibility (P1-1), latency-reset duration (P1-3), ping-pong stereo (P2-7), zipper/denormal CPU (P3), GUI scale/DPI, and CLAP editor focus are **Unknown** until played on hardware.
- **No real third-party `.clap` fixture:** all plug-in behaviour is from in-tree test fixtures (37/60,000-sample latency, synth/gain) and code; sidechain, >2-channel, stateless, tail-reporting, malformed, crashing, and hanging external plug-ins were not exercised. Crash/hang impact is mechanism-Verified, occurrence-Likely/Unknown.
- **No Windows/macOS or feature-gated build:** `asio`, `jack`, `pipewire`, `realtime`, Windows/macOS GUI branches, and a loaded `overdaw-clap` bundle were read at call sites only; CI never compiles them (P3-6). No PowerShell run, so installer token/redirect behaviour is **Unknown**.
- **No fuzzing:** project JSON, SMF, clipboard, `.clap` metadata/state, and audio decode were not fuzzed. No malformed `.clap` or fault-injection run.
- **Coverage depth:** all 60 `.rs` files were opened; the large UI files (`timeline.rs` 5,650, `piano_roll.rs` 3,441, `theme.rs` 2,835, `main.rs` 3,024, `mixer.rs` 1,682) were read at their head plus CLAP/PDC/editor-relevant regions and greps, not every line; `graph.rs`/`export.rs`/`model.rs`/`project_files.rs`/`recording.rs` were read deep but not line-1-to-end. `Cargo.lock` and the four `.ttf` binaries were not semantically audited (names/sizes only). No claim is made that every line of every large file was read.
- **Out-of-lens correctness:** timing/tempo math, recording take lifecycle, persistence schema, UI focus/Escape, and clipboard limits were only cross-checked where they touch PDC/CLAP; they are not adjudicated here.

### Files read (all 60 `.rs`, with `wc -l`)

Depth key: **Full** = every line read; **Deep-partial** = head + all CLAP/PDC-relevant regions + test inventory; **Partial** = head + targeted regions/greps. Counts are from `find crates -name '*.rs' | xargs wc -l`.

#### daw-core (10 files, 6,209 lines)

| File | Lines | Depth |
| --- | ---: | --- |
| `crates/daw-core/src/command.rs` | 818 | Partial (60–479, telemetry/command enums) |
| `crates/daw-core/src/file_io.rs` | 76 | Full |
| `crates/daw-core/src/history.rs` | 457 | Partial (1–180) |
| `crates/daw-core/src/intervals.rs` | 87 | Full |
| `crates/daw-core/src/lib.rs` | 43 | Full |
| `crates/daw-core/src/midi.rs` | 407 | Partial (1–80) |
| `crates/daw-core/src/model.rs` | 3,166 | Deep-partial (445–789, 960–1224, 595–654; sanitize/CLAP/routing) |
| `crates/daw-core/src/shared.rs` | 116 | Full |
| `crates/daw-core/src/tempo.rs` | 471 | Partial (1–80) |
| `crates/daw-core/src/time.rs` | 568 | Partial (1–80) |

#### daw-engine (14 files, 13,019 lines)

| File | Lines | Depth |
| --- | ---: | --- |
| `crates/daw-engine/src/audio_edit.rs` | 447 | Partial (1–60) |
| `crates/daw-engine/src/audio_file.rs` | 700 | Partial (380–559, schedule) |
| `crates/daw-engine/src/audio_input.rs` | 483 | Partial (1–80) |
| `crates/daw-engine/src/clap_host.rs` | 3,028 | Full |
| `crates/daw-engine/src/export.rs` | 1,094 | Deep-partial (40–159, 200–449, 500–640, 830–899, 1,035–1,093) |
| `crates/daw-engine/src/fx.rs` | 816 | Partial (1–419; `CompensationDelay`, master FX) |
| `crates/daw-engine/src/graph.rs` | 3,287 | Deep-partial (1–1,594, 1,758–3,287; routing/PDC/automation/tests) |
| `crates/daw-engine/src/host.rs` | 288 | Full |
| `crates/daw-engine/src/lib.rs` | 45 | Full |
| `crates/daw-engine/src/metronome.rs` | 359 | Full |
| `crates/daw-engine/src/midi_in.rs` | 364 | Partial (1–100) |
| `crates/daw-engine/src/sequencer.rs` | 1,278 | Partial (320–539; automation tick/event split) |
| `crates/daw-engine/src/synth.rs` | 646 | Partial (1–70) |
| `crates/daw-engine/src/tempo_clip.rs` | 184 | Full |

#### daw-plugins (9 files, 2,260 lines)

| File | Lines | Depth |
| --- | ---: | --- |
| `crates/daw-plugins/src/chorus.rs` | 107 | Full |
| `crates/daw-plugins/src/compressor.rs` | 112 | Full |
| `crates/daw-plugins/src/delay.rs` | 118 | Full |
| `crates/daw-plugins/src/drums.rs` | 357 | Full |
| `crates/daw-plugins/src/dsp.rs` | 164 | Full |
| `crates/daw-plugins/src/framework.rs` | 600 | Full |
| `crates/daw-plugins/src/keys.rs` | 234 | Full |
| `crates/daw-plugins/src/lib.rs` | 396 | Full |
| `crates/daw-plugins/src/reverb.rs` | 172 | Full |

#### daw-ui (26 files, 25,925 lines)

| File | Lines | Depth |
| --- | ---: | --- |
| `crates/daw-ui/src/app_settings.rs` | 167 | Full |
| `crates/daw-ui/src/audio_settings.rs` | 254 | Full |
| `crates/daw-ui/src/capture.rs` | 120 | Full |
| `crates/daw-ui/src/clap_sync.rs` | 308 | Full |
| `crates/daw-ui/src/clap_ui.rs` | 813 | Full |
| `crates/daw-ui/src/clipboard.rs` | 542 | Partial (1–80) |
| `crates/daw-ui/src/clip_edit.rs` | 251 | Partial (1–60) |
| `crates/daw-ui/src/clip_process.rs` | 303 | Partial (1–60) |
| `crates/daw-ui/src/command_palette.rs` | 242 | Partial (200–234) |
| `crates/daw-ui/src/engine_commands.rs` | 212 | Full |
| `crates/daw-ui/src/keyboard_input.rs` | 339 | Partial (1–70) |
| `crates/daw-ui/src/main.rs` | 3,024 | Deep-partial (600–689, 795–949, 1,150–1,317, 2,145–2,169, 2,380–2,515; CLAP/PDC/undo paths) |
| `crates/daw-ui/src/media.rs` | 310 | Partial (1–70) |
| `crates/daw-ui/src/midi_input.rs` | 65 | Full |
| `crates/daw-ui/src/mixer.rs` | 1,682 | Partial (1–45 + master/insert greps) |
| `crates/daw-ui/src/piano_roll.rs` | 3,441 | Partial (1–45) |
| `crates/daw-ui/src/plugin_worker.rs` | 231 | Full |
| `crates/daw-ui/src/project_files.rs` | 1,264 | Deep-partial (75–114, 190–364, 920–949, 1,120–1,169; save/open/export/guard) |
| `crates/daw-ui/src/recording.rs` | 986 | Deep-partial (1–55, 900–984; heard-tick/PDC) |
| `crates/daw-ui/src/status_bar.rs` | 367 | Partial (1–60) |
| `crates/daw-ui/src/tempo_lane.rs` | 265 | Partial (1–60) |
| `crates/daw-ui/src/theme.rs` | 2,835 | Partial (1–45, 1,976–2,252; Slider) |
| `crates/daw-ui/src/timeline.rs` | 5,650 | Partial (1–45) |
| `crates/daw-ui/src/track_inspector.rs` | 674 | Deep-partial (1–45, 310–459, 635–674; CLAP instrument/rack) |
| `crates/daw-ui/src/track_render.rs` | 368 | Full |
| `crates/daw-ui/src/transport.rs` | 1,212 | Partial (1–45) |

#### overdaw-clap (1 file, 6 lines)

| File | Lines | Depth |
| --- | ---: | --- |
| `crates/overdaw-clap/src/lib.rs` | 6 | Full |

#### Manifests / CI / scripts / docs read (line counts from disk)

`Cargo.toml` (root, 32), `crates/daw-core/Cargo.toml` (13), `crates/daw-engine/Cargo.toml` (28), `crates/daw-plugins/Cargo.toml` (13), `crates/daw-ui/Cargo.toml` (26), `crates/overdaw-clap/Cargo.toml` (14), `.github/workflows/ci.yml` (32), `scripts/build-overdaw-clap.sh` (15), `scripts/build-overdaw-clap.ps1` (14), `scripts/install-free-clap-plugins.ps1` (150), `plugins/free-clap-plugins.json` (read head + structure), `plugins/README.md` (41), plus the skill reference docs and prior audit reports named in the brief.

### Appendix — inventory

```
daw-core        files=10  lines=6209
daw-engine      files=14  lines=13019
daw-plugins     files=9   lines=2260
daw-ui          files=26  lines=25925
overdaw-clap    files=1   lines=6
Total           files=60  lines=47419
```

Largest: `timeline.rs` 5650, `piano_roll.rs` 3441, `graph.rs` 3287, `model.rs` 3166, `main.rs` 3024, `clap_host.rs` 3028, `theme.rs` 2835, `mixer.rs` 1682, `transport.rs` 1212, `project_files.rs` 1264.

## Agent 04 — Recording, export & file safety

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

### Executive summary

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

### Data-flow traces

#### Audio/MIDI record path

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

#### Project guard / save / close path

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

#### Export path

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

#### Recovery and media path

- Recovery writes `RecoverySnapshot { origin, project }` atomically every 10 s **only while
  `is_dirty`** (`project_files.rs:379-419`); the take is not part of `Project`. `clear_recovery`
  joins the writer before deleting (`:439-447`). `discover` takes the newest snapshot across
  all projects and locks it (`:148-184`); the dialog shows neither origin nor time
  (`:545-575`).
- Media is decoded on a single loader thread (`media.rs:39-58`); failures are cached
  (`media.rs:196-213`, `audio_file.rs:458-466`); relink rewrites `file_path` for every
  matching clip but not `duration_secs` (`media.rs:260-292`).

### Findings

#### P0-1 — A live take is invisible to every project guard, Save and window-close; the whole performance is silently discarded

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

#### P0-2 — Takes are RAM-only and written non-atomically to their final path; any write failure or crash loses the performance and can damage an existing file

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

#### P1-1 — Undo/redo/history-jump during a take replaces the project under the live session; the finished take fails silently or becomes an orphan WAV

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

#### P1-2 — Export/bounce/freeze subprocesses have no watchdog or progress; bounce/freeze cannot be cancelled and a hung plugin wedges the app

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

#### P1-3 — Input stream death and 4-second ring overflow silently truncate or splice takes; `AudioInput::error_count` is never read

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

#### P1-4 — `replace_project` leaves `clip_process` running; an old async edit can be applied to the newly opened project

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

#### P2-1 — Loop can be re-enabled mid-take through the ruler, Ctrl+L, or any project-wide sync; MIDI recording then wraps and misplaces notes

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

#### P2-2 — Tempo edits during a take rescale the committed audio clip and make MIDI timestamp extrapolation use the wrong map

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

#### P2-3 — Export result lifecycle: errors vanish when the dialog is closed, one relink erases the whole missing list, and follow-up actions can target a different project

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

#### P2-4 — Audio settings/backend reporting is not honest for input lists, failed device switches and stream errors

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

#### P2-5 — Closing Audio & MIDI Settings with the toolbar button leaves “Test Input” running; the microphone stays hot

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

#### P2-6 — Missing-media lifecycle: cached failures never revalidate, relink does not update clip timing, truncated audio loads as a short clip, and one loader thread can wedge all media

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

#### P2-7 — Project load silently truncates higher-ceiling projects and reads unbounded files; the truncated result is marked clean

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

#### P2-8 — Path resolution can bind a CWD decoy, Save-As keeps absolute paths, and project-local CLAP bundles are rejected on reopen/export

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

#### P2-9 — Export ignores plugin-reported tail; freeze/bounce inherit the 1.5 s default tail and extend the clip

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

#### P2-10 — Recovery dialog does not identify the snapshot it offers; newest across all projects wins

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

#### P2-11 — Escape cannot cancel a count-in or discard a take; release/panic/dialog paths drop engine note-offs without closing recorded notes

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

#### P3-1 — Atomic commits never fsync the parent directory; staged files keep restrictive temp permissions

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

#### P3-2 — Orphan takes, renders and staging files are never garbage-collected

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

#### P3-3 — Smaller file/undo hygiene items (verified, low individual impact)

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

### Checked OK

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

### Subsystem health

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

### Checklist 4 coverage

| Checklist item | Verdict | Evidence |
| --- | --- | --- |
| Every user-data write stages then commits; overwrite at commit; disk-full/kill leaves previous intact | **Project/MIDI/settings/recovery/export OK; takes FAIL** | `file_io.rs:29-44` and passing test; takes P0-2. |
| Take lifecycle: count-in/Escape cancellation, failed-take discard only clears take, recovery identifies project/time | **FAIL** | Count-in cancel via Record/Stop OK; Escape/discard absent P2-11; no failed-take park P0-2; recovery unidentified P2-10. |
| Guards: New/Open/Demo/Close, palette Play/Pause, dropped JSON, window X all through same guard | **FAIL** | Play/Pause/Stop/Record finish correctly; New/Open/Demo/Close/dropped JSON/window X/undo do not (P0-1/P1-1). |
| Export: watchdog from launch, real progress heartbeat, actionable missing media, bound to origin project, tail, offline reset, overwrite policy | **PARTIAL** | Watchdog/progress fail P1-2; missing/bound/overwrite P2-3; tail P2-9; offline engine reset and destination protection OK. |
| Backend honesty: actual opened backend/device incl. fallback, device-list invalidation, input errors to Settings, stream cleanup on all close paths | **PARTIAL** | Successful output actual + output list refresh OK; input list/errors/output errors/failed switch P2-4; toolbar close hot mic P2-5; X cleanup OK. |

### Prior audit re-verification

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

### Recommended sequence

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

### Not checked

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

### Appendix — files and line counts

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

## Agent 05 — Persistence & format compatibility

- **Mode / scope:** `subsystem:persistence` — checklist 5, adversarial malformed-input pass. Project JSON serde/evolution/sanitisation, recovery snapshots, settings, MIDI SMF, audio decode (untrusted files), paths/relink/Collect-All, install scripts and credentials. Other subsystems are other agents' lenses.
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"). Read-only: no source, manifest, config or target changes were made. `git status` is dirty only with pre-existing untracked `.opencode/skills/`, root `DEEP_ANALYSIS-2026-12-0*.md`, other agents' reports and `audit/`.
- **Commands run:** none — the parent owns build/test gates and this inspection was read-only. Verified by reading source plus the exact registry sources of the pinned dependencies (`serde`, `serde_json`, `midly 0.5.3`, `symphonia-format-ogg 0.5.5`, `tempfile 3.27`) where the finding depends on dependency behaviour. `scripts/metrics.ps1` was not run (PowerShell unavailable; read-only). Line-count inventory in the appendix.
- **Prior audits as leads only:** `audit/2026-12-08/05-persistence-formats.md` is at this same HEAD and was re-verified line-by-line; root `DEEP_ANALYSIS-2026-12-08*.md` describe an older branch with features absent here (`looped` clips, parked takes, per-note chord IDs) and are marked **Obsolete** where they do not map. `AUDIT_FINDINGS.md` is not present in this working tree.

### Executive summary

The write plumbing is good: project/MIDI/settings/recovery exports stage atomically, torn JSON fails without replacing the current project, and recovery uses per-session `try_lock` files plus a worker-thread snapshot. The *format and trust boundaries* are not: there is no format version and required-field defaults are accidental, so a newer or hand-merged project silently loses unknown data on the next save or refuses to open. Worse, `sanitized()` silently truncates tracks/effects/returns/lanes on load and the UI then marks that truncated project clean, so a routine open→save destroys content. Untrusted audio and MIDI are also silently shortened: any truncated WAV/FLAC/MP3/OGG, a valid chained OGG, or a single malformed SMF event imports as a successful partial file. Separately, an in-progress take exists only in RAM outside `Project`, is ignored by every New/Open/Close/undo guard and by recovery, and is lost by ordinary clicks (prior A4 P0-1; still open). The single most important next fix is the recording-session guard predicate; the single most important format fix is an accountable `sanitized_with_report()` plus `format_version`.

### Findings

#### P0 — An in-progress take is invisible to save, recovery and every project guard; New/Open/Demo/Close discards it

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards only `is_dirty || gesture_in_progress`), `:326-340` (window close guards only dirty/gesture/export), `:232-265` (`replace_project` sets `recording.session = None` at `:253`); `crates/daw-ui/src/main.rs:243-256` (`Drop` clears recovery and drops the session); `crates/daw-ui/src/recording.rs:32-48` (audio take is a `Vec<f32>` inside `RecordSession`, not `Project`), `:617-721` (the WAV is written only in `finish_audio_take`); recovery writer `crates/daw-ui/src/project_files.rs:379-405` serialises only `Project` and only while `is_dirty`.
- **Confidence:** Verified — static trace of every entry point; prior A4 F1–F4 / P0-1 reproduced the same paths. Cross-lens but included because checklist 5 asks whether recovery covers in-progress recording.
- **Reachable path:** clean project → Record (audio or MIDI) → File ▸ New / Open Demo / Open Recent / drag a `.json` / palette “Open demo” / window X: no prompt, `replace_project`/`Drop` drops the whole take. On a dirty project the guard appears, but **Save saves the project without the take** and then applies the action (`finish_save` clones the project at `:277`; `:311-313`), so choosing Save loses it too.
- **Impact:** the entire performance since Record — up to 1.3 GiB/hour of stereo f32 capture plus de-interleaved copies — is lost with no WAV, no project clip, no recovery file. Ordinary clicks, not corruption.
- **Fix direction:** add `self.recording.session.is_some()` to both guard predicates; guard-Save must call `finish_recording(true)` through the existing before-clone/undo wrapper *before* `finish_save`; Discard explicitly cancels. Long-term, stream takes to a staged WAV while recording and write a take sidecar so recovery can offer it. Proof: clean+dirty guard tests for New/Open/Demo/close (Cancel preserves the session; Save persists the committed clip); crash fixture with a parked/recording take.

#### P1 — `sanitized()` silently truncates and repairs projects on load, then the app marks the truncated project clean and saves over the original

- **Where:** `crates/daw-core/src/model.rs:970-1196` (`Project::sanitized`): `tracks.truncate(MAX_TRACKS)` `:971`, invalid CLAP configs dropped `:1108-1119`, `param_automation.truncate(MAX_PARAM_LANES)` `:1138`, return-track clips/audio/frozen/instrument cleared `:1145-1153`, excess returns demoted after that clearing `:1156-1164`; `from_json` `:1204-1206`; UI open path `crates/daw-ui/src/project_files.rs:216-224`, clean marker `:250-251`, save `:275-323`, status only “Opened …” `:221` and “Saved …” `:310`.
- **Confidence:** Verified — code + prior repro05 K (20-track project loads as `Ok` with 16). The sanitizer returns only `Self`; there is no repair count or warning anywhere.
- **Reachable path:** open a project written by a build with higher limits, a hand-merged JSON, or any file that legitimately exceeds a limit; then Ctrl+S. `replace_project` sets `saved_project = Some(project.clone())` and `is_dirty = false` at `project_files.rs:250-251`, so the open→save round-trip rewrites the file without the dropped tracks/effects/lanes/returns and reports success. Additional silent changes: `normalize_armed_tracks` at `:245`, invalid CLAP configs (blank path/id) dropped, return instruments/clips cleared before demotion.
- **Impact:** permanent, silent loss of musical content on a routine open→save. The save *succeeds*; the user is never told. This is the worst persistence failure shape here.
- **Fix direction:** make sanitisation accountable — `sanitized_with_report()` returning counts (tracks/effects/lanes/returns dropped, clips cleared, IDs repaired, values clamped); `Project::from_json` keeps the simple signature, UI uses the report and shows a persistent warning (“Loaded with repairs: 4 tracks dropped (limit 16)”). Consider refusing to overwrite the source file until the user acknowledges truncation. Proof: 20-track / 5-return / 5-effect / 9-lane fixtures assert the report counts and the UI warning; verify recovery uses the same report.

#### P1 — Project JSON has no format version and required-field/default coverage is accidental

- **Where:** `crates/daw-core/src/model.rs:830-850` (`Project` has no version/magic field); non-defaulted fields include `Project.name/transport/tracks`, all of `TransportState`, `Track.id/name/volume/pan/muted/solo/patch/clips`, `Clip.id/name/start_tick/length_ticks/notes`, all of `MidiNote`, `AudioClip.id/name/file_path/start_tick/length_ticks`, `SynthPatch`/`AdsrParams`, and partial `FilterParams`/`MasterDelayParams`. No `#[serde(deny_unknown_fields)]` anywhere. Load/save at `:1204-1226`.
- **Confidence:** Verified — code plus serde semantics read from the pinned crates. **Correction to prior audit:** missing `Option<T>` fields do **not** fail; serde’s `missing_field` deserialiser makes `Option` fields `None` (verified in `serde_core`/`serde_derive`). So `RecoverySnapshot.origin`, `Track.frozen/clap_instrument/color`, `AudioClip.duration_secs` may be absent; the failure cases are non-`Option` fields such as `patch`, `transport`, `clips`, `volume`, `bpm`, `notes`, `velocity`.
- **Reachable path:** open a project written by a newer build that added a required field: the whole load fails with only a serde `missing field` message (no file path, no “written by a newer version”). Open a newer file that only *added* fields: this build ignores them and the next save drops them silently (deterministic downgrade loss). A future enum variant (e.g. `TrackKind`, `Waveform`) fails the whole file.
- **Impact:** racked edits from another build are destroyed on the first save; a future schema change bricks every old file or silently strips new data. No migration hook exists.
- **Fix direction:** add `format_version: u32` defaulting to 0 (current) and written as 1; reject `> SUPPORTED` with “written by a newer OverDAW” and warn/count unknown fields. Add container `#[serde(default)]` to every struct with a `Default` impl (`TransportState`, `SynthPatch`, `AdsrParams`, `FilterParams`, `MasterDelayParams`, `TempoPoint`, `MidiNote`, etc.) or explicit field defaults where the current Default differs. Proof: one golden fixture per historical shape; a field-deletion sweep over a current save asserting each field removal still loads; an unknown-field round-trip preserving or explicitly reporting the unknown data.

#### P1 — Truncated or chained audio decodes as a “successful” shortened clip, and the short duration is stored in the project

- **Where:** `crates/daw-engine/src/audio_file.rs:110-138` (packet `UnexpectedEof` breaks as natural EOF `:113-117`; any decoder `IoError` also breaks `:132`), `:209-223` (returns whatever `left` holds as `Ok`), `:98`/`:125-127` (one `track_id` fixed for the whole file), `:118-121` (`ResetRequired` only resets the decoder); baked into the project at `crates/daw-ui/src/media.rs:234-252` and `crates/daw-ui/src/recording.rs:681-701`.
- **Confidence:** Verified (code trace) for truncated WAV/FLAC/MP3/OGG — prior repro decoded a WAV cut to 50%/90% as `Ok(22044)`/`Ok(39688)` frames. For **chained OGG**, mechanism Verified from the pinned `symphonia-format-ogg 0.5.5` source (`demuxer.rs:47-65,224-338`): a new physical stream clears `tracks`/`streams` and returns `ResetRequired`; the new packet's track id no longer equals the captured id, so every later packet is skipped; the first chain is returned as success. End-to-end chained file not executed.
- **Reachable path:** import or open any incompletely copied/downloaded/cut WAV/FLAC/MP3/OGG, or a valid concatenated OGG (common for mixes/voice exports). Playback and WAV export silently use the short buffer; `MissingMedia` never fires because the decode “succeeded”, and `clip.duration_secs` is written from the partial buffer so replacing the source later keeps the short window.
- **Impact:** silent loss of the whole tail of a take/reference and a wrong clip length; for chained OGG a valid file loses every segment after the first.
- **Fix direction:** after the loop, compare decoded frames with `codec_params.n_frames` (and/or the container's declared duration) and return a distinct `PartialDecode`/`Err` when materially short; treat decoder `IoError` as a warning/error, not EOF. On `ResetRequired`, re-probe the format/track and recreate the decoder for the new physical stream, or reject chained streams explicitly. Proof: truncated-WAV/FLAC/MP3 tests next to `decode_audio_bytes_and_file_extract_stereo_samples_and_peaks` (`audio_file.rs:604-630`) and a two-chain OGG fixture; both must never return a silent short clip.

#### P1 — MIDI import/export discards most SMF data and swaps durations of overlapping same-pitch notes

- **Where:** `crates/daw-core/src/midi.rs:108-136` (only NoteOn/NoteOff and Tempo/TrackName read; CC, pitch-bend, programme change, aftertouch, SysEx and time signature hit `_ => {}`), `:140-154` (unclosed NoteOn fabricated as 1 tick), `:156` (tracks with no notes dropped), `:117-131` (FIFO same-key pairing), `:186-302` (export writes notes/tempo/time signature only), `:193-194` (denominator → `trailing_zeros`, 12→4, 6→2, 3→1), `:231` (tracks get channel `idx % 16`), `:257` (NoteOff sorts before NoteOn at equal ticks); tempo adoption `crates/daw-core/src/model.rs:1550-1594` checks only existing *notes* and tempo points, not audio.
- **Confidence:** Verified — code + prior repro (CC1/99, bend, program 42 all gone; overlap 1920/480 → 960/1440; time signature ignored). Round-trip test `midi.rs:322-359` covers only non-overlap notes and tempo.
- **Reachable path:** Import MIDI… / drag a `.mid` from any DAW. A pitch-bend/CC64 sustain performance imports as plain notes; a 6/8 or 12/8 file imports into the current project meter; repeated same-pitch overlaps change rhythm. Export MIDI… then re-import changes durations for the same overlap and drops meter/audio/automation with no caveat.
- **Impact:** silently wrong musical performance/meter on import; a `.mid` exported from OverDAW is not a faithful project representation. Users cannot tell what was lost.
- **Fix direction:** add loss accounting to `ImportedMidi` (CC, pitch-bend, program, SysEx counts; source time signature) and surface it in the status; adopt the file's time signature when the project is empty of musical content (notes *or* audio), mirroring the BPM rule; pair same-key overlaps LIFO or assign voices to distinct channels on export; reject/ quantise non-power-of-two denominators explicitly. Proof: fixtures with CC/pitch-bend, 6/8 and 12/8, a CC-only track, and an overlap round-trip asserting original durations.

#### P1 — `same_file` I/O errors block project save (and Save As/export) even though only the destination needs checking

- **Where:** `crates/daw-ui/src/project_files.rs:1153-1181` (`check_destination` does `if paths_refer_to_same_file(destination, input)?` for every media/plugin input), `crates/daw-core/src/file_io.rs:46-55` (only `NotFound` becomes `Ok(false)`; every other `same_file` error propagates), `crates/daw-engine/src/export.rs:505-530` (same shape), `project_files.rs:300-301` (`check_destination(...).and_then(save)`).
- **Confidence:** Verified (code); trigger Likely (permissions/offline share). `std::fs`/`same_file` return `PermissionDenied`, `EIO`/`ESTALE` etc. for an existing path whose directory/file cannot be opened; those are not `NotFound`.
- **Reachable path:** a project references media or a CLAP bundle on a network/FUSE share that goes offline, or a file whose read permission was later removed. Ctrl+S fails with “Permission denied”; **Save As to a different directory also fails** because the same input list is checked. The current project remains unsaved; quitting loses edits (recovery only if dirty and a snapshot is recent).
- **Impact:** an unrelated unreadable reference prevents committing any project edits. Missing files are handled (`NotFound`), so this is specifically the “exists but cannot be stat/opened” case.
- **Fix direction:** treat any `same_file` error other than `NotFound` as “not the destination” and continue (optionally warn once), or only compare inputs whose metadata opened successfully; keep the hardlink/symlink protection for readable files. Proof: a temp file chmod 000 (or a stub `same_file` failure) must not make `finish_save` fail; export likewise.

#### P2 — Non-finite floats can be written successfully as JSON `null`, producing a project that cannot be reopened

- **Where:** save path `crates/daw-core/src/model.rs:1215-1219` + `crates/daw-ui/src/project_files.rs:275-301` (clone is serialised without `sanitized()`); `serde_json` serialises NaN/±∞ as `null` (verified in `serde_json-1.0.145/src/ser.rs`), and deserialising `null` into `f32`/`f64` fails with `invalid type: null`.
- **Confidence:** Verified (code/source) for serialisation; trigger Likely. Two concrete entry points:
  - **Clipboard audio clip:** `crates/daw-ui/src/clipboard.rs:227-233` pushes a decoded `AudioClip` without sanitising. `AudioClip.gain` is `f32` (`model.rs:370-371`). `serde_json` parses `"gain": 1e39` as a finite f64 then casts to f32 `inf` (serde’s f32 `visit_f64` uses `as`, verified); paste stores `inf`, save writes `"gain": null`, reload fails. **Correction to prior audit:** `1e999` is rejected by serde_json (`NumberOutOfRange`) before the cast, so that exact repro does not work; `1e39` does.
  - **CLAP parameter automation:** `crates/daw-ui/src/clap_ui.rs:610-618` copies `p.min_value`/`p.max_value`; `:701-708` normalises `p.value`; `crates/daw-engine/src/clap_host.rs:1060-1072` does not finite-check plugin-supplied bounds/values. A buggy/malicious plugin reporting NaN/±∞ makes a `ParamLane` whose `min`/`max`/point is non-finite; save writes `null` and the file is unloadable.
- **Reachable path / impact:** save reports “Saved …”, the file on disk cannot be opened on restart, and a recovery snapshot taken afterwards has the same null and also fails to load. The in-memory project survives only until restart.
- **Fix direction:** validate every float immediately before serialisation in `Project::save_to_file_with_overwrite` (or a `Project::sanitized_for_save()`), and either map non-finite to the field default or abort the save with an actionable error naming the field. Sanitize pasted clips. Proof: round-trip tests injecting NaN/±∞ into volume, pan, patch gain/ADSR/filter, master FX, automation points/curves, param lanes, audio gain/offset/duration, plus a clipboard `gain: 1e39` fixture that either clamps or refuses to paste/save.

#### P2 — No size/count caps on project, recovery or MIDI reads, and the decoded-audio cache has no global bound

- **Where:** `crates/daw-core/src/model.rs:1223-1226` (`read_to_string` whole project), `crates/daw-ui/src/project_files.rs:581-583` (`fs::read` whole recovery snapshot), `crates/daw-core/src/midi.rs:180-183` (`fs::read` whole `.mid`); sanitisation caps only tracks/effects/lanes/returns after full parse (`model.rs:971,1118-1119,1138`) — notes per clip, clips per track, automation points, markers, tempo points and `state_blob` bytes are uncapped; `crates/daw-engine/src/audio_file.rs:286-290,377-395` caches every referenced decoded buffer (per-clip 512 MiB cap, no global budget) and every tempo-stretched copy; `model.rs:2058-2147` (`compile_sequence`) expands and sorts all notes on open.
- **Confidence:** Verified (code) for unbounded allocation; impact Likely (no giant file run). Deep nesting is *not* a stack risk: serde_json skips unknown fields iteratively and limits known-field recursion to 128, so the exposure is breadth (object counts) and retained bytes.
- **Reachable path:** open a crafted/shared `.overdaw.json` with a clip of millions of notes or a 100 MB `state_blob` (JSON number array), a large `.mid`, or a project referencing many large media files. Parsing allocates several × file size before sanitisation truncates anything; the UI thread then compiles the sequence and the audio cache retains every buffer.
- **Impact:** OOM-kill or multi-second freeze while opening/importing, with the current project in memory; recovery may be stale. A 16-track frozen project can retain gigabytes (source + frozen render + stretched copies).
- **Fix direction:** reject regular files above a generous cap before reading; stream project JSON via `from_reader`; add count caps in `sanitized()` (notes/clips/points/markers/tempo/state_blob) surfaced through the repair report; give `AudioBufferCache` a global byte budget with eviction. Proof: generated 1M-note clip rejected/capped without multi-GB allocation; cache budget unit test; oversized `state_blob` fixture.

#### P2 — Corrupt settings silently reset and a failed settings write is remembered as persisted

- **Where:** `crates/daw-ui/src/app_settings.rs:76-84` (read/parse failure → defaults via `.ok()?`/`unwrap_or_default`), `:118-124` (atomic save), `:26-48` (container default); `crates/daw-ui/src/main.rs:577-589` (`save_settings` assigns `persisted_settings = settings` *before* checking `result`).
- **Confidence:** Verified (code). Explicitly not a crash loop: zoom/width/offset are clamped (`app_settings.rs:85-108`), so a bad file cannot make the UI invisible.
- **Reachable path:** hand-edited/torn `settings.json` or one wrong-typed field: the whole file falls back to defaults (recent projects, input device, zoom, layout, record offset gone), then the next layout change writes defaults over it. A non-UTF8 recent-project path (see P3 paths) instead makes every settings write fail at `serde_json` serialisation. On a write failure (full/read-only disk, non-UTF8 path) the attempted settings are marked persisted, so the save is not retried until another setting changes; the status appears once.
- **Impact:** silent loss of user preferences and layout; no diagnostic, no quarantine.
- **Fix direction:** rename a bad file to `settings.json.corrupt-<timestamp>` and surface one status; parse field-by-field from `serde_json::Value` so one bad field does not reset the rest; only set `persisted_settings` after `save()` succeeds (or keep a retry flag). Proof: a wrong-typed field preserves the other values and quarantines the file; a forced save error retries on the next change.

#### P2 — CLAP state-save failures are swallowed; native state restore runs in-process

- **Where:** `crates/daw-ui/src/clap_sync.rs:142-152` (`let Ok(blob) = loaded.save_state()` silently skips errors), `:253-262` (mount/restore via `load_from_path`/`try_load_instance_state` in the UI thread); `crates/daw-engine/src/clap_host.rs:816-820` (`state_ext.load` in-process). Project save snapshots this stale blob and reports “Saved”.
- **Confidence:** Verified (code); exploitability of a crafted `state_blob` depends on the installed plugin parser — Unknown.
- **Reachable path:** a plugin’s `save_state` fails (or a plugin GUI change is not captured) during Save/recovery; the project writes the previous blob and the user sees success, so the preset is lost on reload. Opening a foreign project hands an uncapped native blob to the plugin in the DAW process; a plugin parser bug crashes the app and relies on the ≤10 s recovery snapshot.
- **Impact:** silent preset loss, or a project-open crash with unsaved edits at risk.
- **Fix direction:** return save failures from `snapshot_clap_states_into_project` and make Save warn (“could not save state for X”), not claim clean success; cap `state_blob` size in `sanitized()`; move mount/restore to the existing worker-subprocess pattern. Proof: fake plugin whose state save fails → Save warns; oversized blob is dropped with a report entry; crash-isolation test.

#### P2 — Recorded WAVs are written directly to their final path; a failed write leaves a partial take and the performance is gone

- **Where:** `crates/daw-engine/src/audio_input.rs:388-407` (`hound::WavWriter::create(path, spec)` on the final path), `crates/daw-ui/src/recording.rs:660-703` (unique-name search then direct write at `:673`; clip add at `:690-701` can fail after the file exists).
- **Confidence:** Verified (code); prior A4/05 P2. No project clip references the file until the write succeeds, so existing takes/projects are safe — this is a take-loss/partial-file finding, not a project-file corruption.
- **Reachable path:** disk full/quota/permissions change/kill during `finish_audio_take`; the take’s samples exist only in RAM, the write returns an error and the samples are dropped. Or the WAV writes but `add_audio_clip` fails (track deleted/frozen), leaving an orphan and losing the take. The next take gets a `-1` suffix.
- **Impact:** lost performance on transient I/O failure, plus truncated/orphan WAVs in the Recordings folder.
- **Fix direction:** write through `AtomicFile` with `commit(false)` (noclobber) inside the unique-name retry loop; on clip-add failure keep/delete the file deliberately and report it. Proof: read-only directory/full-device double leaves no file at the take path and the status says the take can be retried.

#### P2 — The single media-loader thread has no timeout and can strand `pending` paths forever

- **Where:** `crates/daw-ui/src/media.rs:39-96` (one thread, sequential `recv`/decode, session check only between jobs), `:80-95` (`request` false is ignored by import/relink), `:99-131` (`pending.insert` before request), `:160-167` (callers ignore the bool); `crates/daw-engine/src/audio_file.rs:55-60` (`File::open` before any regular-file check).
- **Confidence:** Verified (code) for the stuck-state logic; Unknown for a specific crafted file hanging symphonia 0.5.5 (not fuzzed). Prior 05 P2-01.
- **Reachable path:** import/open a project referencing a FIFO/character device (open blocks forever), a pathological FLAC/MP3 that loops the decoder, or a path on a hung network mount. The worker wedges; every later media import/relink is queued behind it. If the worker panics, the channel closes, `request` returns false, `pending` keeps the path (never retried), and no status explains why loading stopped. A panic in the worker also leaves `jobs > 0`, so the UI keeps requesting repaints.
- **Impact:** permanent loss of audio import/playback for the session; restart required. No actionable error.
- **Fix direction:** check `metadata().is_file()` before open; run decode behind a watchdog or the existing worker-subprocess pattern; only add to `pending` after a successful send and clear on failure with a recorded failure; respawn a panicked loader. Proof: closed-receiver test asserts `pending` cleared and a failure recorded; FIFO path returns promptly.

#### P3 — Dropping an invalid insert effect shifts automation slots without remapping lanes

- **Where:** `crates/daw-core/src/model.rs:1108-1119` (`clap_effects.retain(ClapPluginConfig::is_valid)` then `truncate(MAX_TRACK_EFFECTS)`), `:1123-1139` (lanes validated by `usize::from(p.slot) <= effects`); contrast the correct UI remap in `crates/daw-ui/src/clap_ui.rs:404-446` (`ChainEdit::Remove`/`MoveUp`/`MoveDown` call `remap_param_slots`). The legacy `clap_effect` insert at `model.rs:1115-1117` likewise shifts slots without remapping existing lanes.
- **Confidence:** Verified (code); trigger requires a malformed/foreign project with an invalid effect config (UI cannot create one) — external-only.
- **Reachable path:** effects `[invalid A, valid B]` with param lanes for slots 1 (A) and 2 (B). Load: A is dropped, B becomes slot 1; the lane for A is retained and now drives B; B's lane at slot 2 is dropped. The user sees automation move to the wrong plugin parameter.
- **Impact:** wrong parameter automation on load, silently; potentially large audible changes.
- **Fix direction:** remap lanes while removing effects (drop the removed slot, shift later slots down), and shift all slots by +1 when inserting a legacy effect; only then validate. Proof: fixture above asserts lanes `[]` for A and `[(1,B)]`, plus a legacy+lanes fixture.

#### P3 — ID allocator saturation persists duplicate IDs when `next_id`/an entity ID is `u64::MAX`

- **Where:** `crates/daw-core/src/model.rs:898-916` (`ensure_valid_next_id` uses `saturating_add`), `:1047` (`next_fresh = max_id.saturating_add(1)`), `:1229-1233` (`allocate_id` saturates), `:2158-2165` (`repair_unique_id` inserts an assigned ID even when `next_fresh` can no longer advance).
- **Confidence:** Verified by arithmetic: a hand-edited `"next_id": 18446744073709551615` (valid JSON) loads; `sanitized` keeps it; every new clip/note/track gets `u64::MAX`. With an entity at `u64::MAX`, a duplicate/zero ID is also assigned `u64::MAX` and remains a duplicate, contradicting the sanitizer’s “repairs any zero or duplicate entity IDs” contract.
- **Reachable path:** shared/hand-merged project or a future bug; then ordinary editing: `delete_notes` removes every note sharing the ID, `move_note` moves the first, `SequenceNoteIndex` pairs wrong, and selection/undo target multiple entities.
- **Impact:** corrupted editing semantics in a project that otherwise opens; difficult to diagnose.
- **Fix direction:** reject IDs at/above a safe bound (e.g. `i64::MAX`) in `sanitized`, or allocate by scanning `seen_ids` until a free ID (with a hard cap) instead of relying on the counter; clamp `next_id`. Proof: `next_id=u64::MAX` and max-ID duplicate fixtures load with unique IDs and a usable allocator.

#### P3 — Media path portability is best-effort; no Collect All & Save; non-UTF8 paths break settings/recovery

- **Where:** save relativisation `crates/daw-ui/src/project_files.rs:278-299` (lexical `strip_prefix`, `to_string_lossy`), open resolution `:1122-1151` (falls back to the same relative path from the process CWD if it exists), media import `crates/daw-ui/src/media.rs:237-246`, recording `crates/daw-ui/src/recording.rs:693`, model `crates/daw-core/src/model.rs:360` (`file_path: String`); settings `crates/daw-ui/src/app_settings.rs:36` (`Vec<PathBuf>`), recovery `crates/daw-ui/src/project_files.rs:100-104` (`origin: Option<PathBuf>`).
- **Confidence:** Verified (code) for path handling and serde `PathBuf` serialisation (“path contains invalid UTF-8”); end-to-end GUI cases not driven.
- **Reachable path / impact:** (a) symlinked project folders, `.`/`..` or case-differing prefixes make `strip_prefix` fail, so absolute host paths are shared; moving the project breaks every external media ref. (b) A missing project-relative path silently binds to a same-named file in the launch CWD. (c) Non-UTF8 media names are corrupted by `to_string_lossy` and missing after reload. (d) A project opened from a non-UTF8 path cannot be serialised into `AppSettings.recent_projects` or `RecoverySnapshot.origin`, so the settings save fails and recovery snapshots are disabled for that session. There is no “Collect All & Save” action.
- **Fix direction:** canonicalise/lexically normalise both sides before relativising; drop the CWD fallback or warn; store paths as `PathBuf` (serde supports `OsString` on Unix) or reject lossy conversions at import; add Collect All copying referenced media beside the project atomically. Proof: symlinked-folder and non-UTF8 filename tests on Unix, plus a settings/recovery round-trip with a non-UTF8 project path.

#### P3 — `AtomicFile` keeps tempfile's 0600 mode, does not fsync the parent directory, and replaces symlinks

- **Where:** `crates/daw-core/src/file_io.rs:13-44` (`NamedTempFile::new_in` → `sync_all` → `persist`/`persist_noclobber`), used by project save, settings, recovery, MIDI export, blacklist and WAV export. `tempfile 3.27` documents tempfiles as `0o600`; the rename preserves that mode. No parent-directory sync; `persist` replaces a symlink at the destination rather than writing through it; a kill between create and drop leaves a full staging copy in the destination directory (no sweep).
- **Confidence:** Verified for 0600 from the pinned `tempfile` docs; Verified (code) for missing dir sync/symlink replacement; orphan cleanup is code-level.
- **Reachable path / impact:** a project saved into a shared folder is unreadable by other users (project/MIDI/WAV exports 0600, while recorded WAVs created by hound inherit the process umask, typically 0644); power loss immediately after “Saved” can lose the rename without a parent fsync; saving a project opened through a symlink replaces the link and leaves the real target stale; kill-mid-write leaves multi-MB `.tmp` files beside the destination forever.
- **Fix direction:** set the staging mode to `0o666 & !umask` on Unix (or preserve the destination's mode), fsync the parent after persist on Unix, document/handle symlink destinations, and sweep stale staging files on open. Proof: permission/mode assertions, a symlinked-project save round-trip, and a kill-mid-write test asserting the destination is intact and no staging file remains.

#### P3 — Recovery snapshots accumulate forever, the newest is chosen without validation, and the dialog hides project/time

- **Where:** `crates/daw-ui/src/project_files.rs:119-133` (only lock files without a JSON are swept), `:148-184` (`discover` selects the newest by mtime and locks it; other valid snapshots are never deleted), `:367-447` (`clear_recovery` removes only the current session path; removal errors ignored), `:545-614` (generic dialog; parse failure clears `previous`, leaves the corrupt file, no fallback to older snapshots).
- **Confidence:** Verified (code). Prior 05 P3-04, but its “missing `origin` fails” claim is wrong: `origin` is `Option`, so a snapshot without it loads as `None`; only a missing required `project`/Project field fails.
- **Reachable path / impact:** repeated crashes while dirty leave one full project JSON (including CLAP blobs) per crash in the data directory; a corrupt newest snapshot makes Recover fail and is re-offered on every launch until the user Discards it (which deletes it), only then can a later launch offer the older valid one. Older snapshots (including valid ones from long-past sessions) remain and can be offered later and mistaken for the current session. The dialog does not say which project or when, so recovering the wrong project can overwrite another on save.
- **Fix direction:** keep the newest N snapshots and delete older ones after a successful save/discard (with locks held); validate/parse before offering; on parse failure quarantine as `*.corrupt` and fall back to the next older valid snapshot; show `origin` or “unsaved new project” and the snapshot mtime. Proof: fixtures with three snapshots and a corrupt newest assert the chosen/offered order and cleanup; dialog text test.

#### P3 — Generated audio (freeze/bounce/clip-process/take) is never garbage-collected after undo/delete

- **Where:** `crates/daw-ui/src/track_render.rs:177-187` (`render.file.keep()` on success), `:260-263` (cache/reference), `crates/daw-ui/src/clip_process.rs:203-218` (kept output path), `crates/daw-ui/src/recording.rs:660-703` (take WAV). Undo restores the previous clip/path; deleting a clip removes only the project reference. No code deletes unreferenced generated WAVs.
- **Confidence:** Verified (code); no GC function exists in `daw-ui`/`daw-engine`.
- **Reachable path / impact:** freeze a track, undo (or unfreeze); bounce, undo; reverse/normalize a clip, undo; delete a recorded clip. The new WAV stays in the project's Recordings folder forever, often several hundred MB each. Repeated experimentation grows the folder without bound and leaves project audio after the project is discarded.
- **Fix direction:** a reference-counted media registry with safe GC on project open/close/save (never delete a file still referenced by undo history or a recovery snapshot), or keep generated renders in a per-session temp directory and “collect” only on explicit save. Proof: undo/delete tests assert no unreferenced generated file remains after the history entry is evicted.

#### P3 — Relinking missing media keeps the old clip duration/offset

- **Where:** `crates/daw-ui/src/media.rs:260-293` rewrites `clip.file_path` only; `crates/daw-core/src/model.rs:385-389` (`source_duration_secs` prefers the stored `duration_secs`).
- **Confidence:** Verified (code).
- **Reachable path / impact:** “Locate File…” on a missing clip and choose a different-length file (or a re-export). The clip keeps the old `duration_secs`/offset/length, so the new source is cut or padded with silence; follow-tempo stretches the old window. The media is “found” but plays the wrong region.
- **Fix direction:** after a successful decode in the Relink branch, recompute `duration_secs` from the decoded buffer, clamp `offset_secs`/`length_ticks`, and record it in the same undo step. Proof: relink a 1 s clip to a 2 s file and assert the clip duration/window updates.

#### P3 — MIDI export quantises time signatures and silently omits non-note data

- **Where:** `crates/daw-core/src/midi.rs:193-194` (denominator → power of two via `trailing_zeros`), `:230-297` (only notes/tempo/time signature; audio, automation, patch/CLAP state, loop, markers never exported), UI status `crates/daw-ui/src/project_files.rs:725-743` (“Exported MIDI to …” with no caveat). The conductor track ends at the last tempo point, not the last note.
- **Confidence:** Verified — prior repro (12→4, 3→1); code.
- **Reachable path / impact:** a hand-edited 12/8 or 6/8 project exports the wrong meter; a user expecting a project export gets only notes/tempo and does not know audio/automation are absent.
- **Fix direction:** reject or map non-power-of-two denominators with a named error, end the conductor track at the last note end, and state in the export dialog/status “notes and tempo only; audio/automation/markers not included”. Proof: denominator 3/6/12 tests asserting the chosen behaviour and round-trip; status snapshot test.

#### P3 — Installer downloads to a predictable temp path and sends the GitHub token to asset URLs with no integrity check

- **Where:** `scripts/install-free-clap-plugins.ps1:47` (`$env:GITHUB_TOKEN` → `Authorization: Bearer`), `:55` (asset URL/name from the GitHub API response), `:86-95` (`Install-WithInstaller`: `Join-Path $env:TEMP $asset.Name` → `Invoke-WebRequest` → `Start-Process`), `:69` (`Expand-Archive`); `plugins/free-clap-plugins.json` has no hashes.
- **Confidence:** Verified (script read; not executed — no PowerShell). Whether `Invoke-WebRequest` forwards `Authorization` across a CDN redirect is **Unknown** (PowerShell-version dependent).
- **Reachable path / impact:** `-IncludeInstallers`: another local user/process can pre-plant or swap a file at the predictable shared-temp path between download and `Start-Process`; `.exe` and `.zip` installers are run without SHA-256/signature pinning. The token header is attached to asset download requests that redirect off `api.github.com`; if forwarded, the token leaks to the CDN/asset host. Repo compromise or a malicious asset would execute code.
- **Fix direction:** use a GUID temp directory for installers too (mirror the zip path's `finally` cleanup), pin expected SHA-256 per asset in the manifest and verify before execution, and send the token only to `api.github.com` (not asset downloads). Proof: stubbed download/hash-mismatch test; manual Windows review still required.

### Checked OK (evidence-backed)

- **Torn/foreign project JSON fails safe:** `Project::load_from_file` wraps serde errors as `InvalidData` (`model.rs:1223-1226`); `ProjectAction::Open` replaces only on `Ok` (`project_files.rs:216-224`), and the save-first modal guards dirty/gesture (`:197-204,502-543`; test `dirty_project_is_preserved_until_the_pending_action_is_saved`). Duplicate known keys and wrong-typed fields error; unknown fields are ignored without panic.
- **Atomic project/MIDI/settings/recovery/WAV-export writes:** `AtomicFile` stages in the destination directory, `sync_all`s, then persist/no-clobber (`file_io.rs:13-44`, test `:61-75`); WAV export re-validates the destination after rendering before commit (`export.rs:423-424`); same-file protection is hardlink/symlink-aware (`file_io.rs:46-55`, export test `:587-618`). Gaps are mode/dir-sync/symlink/cleanup (P3), not torn writes.
- **Load-time value hygiene (finite values):** BPM 20–300 (`time.rs:176-181`, `model.rs:1010`), volumes/pans/gains/fades/offsets/pitch/velocity clamped, non-finite floats replaced, IDs de-duplicated with trimmed-note halves kept linked (`model.rs:1031-1093,2158-2165`), sends validated against returns (`1155-1185`), `next_id` repaired (`1194,898-916`), `playing` forced off (`1009`), loop repaired (`1016-1022`), empty tracks replaced (`972-997`). Existing tests: `model.rs:2343-2365,2594-2604,2824-2841,2862-2907,2910-2954,2978-3008,3011-3071,3074-3094,3144-3154`.
- **Recovery mechanics:** dirty-only snapshots every 10 s on a worker thread, atomic write, per-session `try_lock` files, newest *acquirable* snapshot, orphan-lock sweep, old file removed only after a replacement snapshot exists (`project_files.rs:119-184,367-447,580-602`). Gaps are dialog/version/accumulation (P3) and take coverage (P0).
- **MIDI basics:** SMPTE timing rejected (`midi.rs:70-73`), garbage → typed error, µs=0 tempo guarded (`:93`), tick accumulation saturates (`:87`), 480→960 rescale tested (`:362-406`), basic export→import test (`:322-359`), export writes atomically (`:305-309`), notes clamped to clip bounds on both sides (`:239-254,240-248`).
- **Audio decode basics:** garbage/empty/wrong-RIFF → `Err`; zero-channel packets skipped then `EmptyAudio` (`audio_file.rs:144-148,212-214`); zero sample rate → error (`:209-211`); non-finite samples → 0 and ±16 clamp (`:226-231`); per-clip 64M-frame cap checked before copying (`:151-155`); channel counts are bounded by format parsers (RIFF `try_channel_count_to_mask` accepts 1–32/known masks); per-packet decoder allocations are bounded by codec block sizes (FLAC ≤65535, Vorbis ≤8192, MP3 1152, WAV packet from file bytes) — giant header frame counts are not trusted for allocation here. Missing-media failures are cached, relinkable, and reported (`:268-281,331-367,505-516`); tests 14/14 in the prior run.
- **CLAP bundle trust boundary:** project-referenced bundles outside configured CLAP search paths or without `.clap` are refused before `dlopen` (`clap_host.rs:738-751`, path components checked); scan runs in a subprocess with a 15 s timeout and mtime blacklist (`plugin_worker.rs:32-33,188-231`); built-in `ODP1` state checks magic, caps count at 1024, clamps values and skips unknown ids (`daw-plugins/src/framework.rs:368-410`); a full state round-trip test exists (`clap_host.rs:2800,2858,3006`).
- **Settings cannot crash-loop:** missing/corrupt file → defaults, zoom 0.5–2.5 and widths clamped (`app_settings.rs:76-108`; test `:131-166`). See P2 for the loss side.
- **Paths as write destinations:** every write path is user-picked (project/export/import) or derived from the project's own file path (recordings/renders); no `AudioClip.file_path`, `ClapPluginConfig.bundle_path`, track/clip/plugin name or GUI name is used to write outside those roots. Project-controlled paths are read/decode/load only. `capture.rs` writes only `OVERDAW_CAPTURE` (developer env).
- **`Shared<T>` / history:** `Shared<T>` serialises exactly like the inner value (`shared.rs:80-90`, test 108-115); undo history is in-memory only (no serde/file IO in `history.rs`) — no persistence path.
- **Intervals / command index:** `Intervals` recursion is `O(log n)` in depth (`intervals.rs:36-73`) and only built in memory; no persistence input reaches it directly.
- **WAV export guards:** sample rate 8k–192k clamped, tail 0–10 s, empty range and >u32 RIFF size rejected, NaN→0/clamp, destination re-validated before commit (`export.rs:271-306,389-416,505-530`); PCM16/Float32 verified by tests `:948-1007`.

### Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Not checked | A1's lens; persistence review found no project-file path on the callback. |
| Timing & tempo | Not checked | A2's lens; tempo adoption/audio interaction noted in P1 MIDI. |
| CLAP & built-in plugins / PDC | At risk | State-save failures swallowed, native in-process restore, param bounds unvalidated (P2, P2). |
| Recording, export & file safety | At risk | Takes invisible to guards/recovery (P0) and written non-atomically (P2). |
| Persistence & formats | At risk | No version, silent sanitise truncation, partial audio/MIDI accepted, unbounded reads. |
| DSP correctness | Not checked | A6's lens; only state/format paths inspected. |
| UI focus, shortcuts & DPI | Not checked | A6/A7's lens. |
| Undo / clipboard / automation | At risk | Clipboard pastes bypass sanitise (P2 save poison); load drops effects without lane remap (P3). |
| Perf & scalability | At risk | Unbounded project/state/audio-cache memory and open-time compile (P2). |
| Tests & CI | At risk | No fixtures for limits/version, malformed MIDI, truncated/chained audio, save-side non-finite, same-file errors, recovery cleanup or ID saturation; CI does not compile feature backends. |

### Prior audit re-verification

`audit/2026-12-08/05-persistence-formats.md` at this HEAD: **no source fix landed between that report and HEAD**, so every item is Still open unless noted. Root `DEEP_ANALYSIS-2026-12-08*.md` describe an older branch and are Obsolete where their features are absent.

| Prior item | Status | Evidence / correction |
| --- | --- | --- |
| 01 P1 no version / incomplete defaults | **Still open** | `model.rs:830-850,1204-1226`; correction: missing `Option` fields (incl. `RecoverySnapshot.origin`) are `None`, not errors. |
| 02 P1 `sanitized()` truncates silently | **Still open** | `model.rs:971,1118-1119,1138,1145-1164`; UI marks clean `project_files.rs:250-251`. |
| 03 P1 truncated audio as success | **Still open** | `audio_file.rs:110-138,209-223`; chained OGG is an additional valid-file variant (`:98,118-127`). |
| 04 P1 MIDI discards most data / overlap | **Still open** | `midi.rs:108-136,117-131,156,186-302`; `model.rs:1551-1564` ignores audio for tempo adoption. |
| 05 P1 no size/count caps; cache unbounded | **Still open** (rated P2 here) | `model.rs:1223-1226`, `project_files.rs:581-583`, `midi.rs:180-183`, `audio_file.rs:286-395`; no giant-file run. |
| 06 P2 media loader no timeout / pending stranded | **Still open** | `media.rs:39-96,99-131,160-167`; FIFO path still unchecked `audio_file.rs:55-60`. |
| 07 P2 non-finite save poisoning | **Still open; repro corrected** | `model.rs:1215-1219`; `1e999` is rejected by serde_json, `1e39` into f32/gain is the working clipboard example; CLAP param bounds are the other entry. |
| 08 P2 takes written non-atomically | **Still open** | `audio_input.rs:388-407`, `recording.rs:660-703`; clip-add failure still orphans. |
| 09 P2 corrupt settings silently reset | **Still open** | `app_settings.rs:76-84`; `main.rs:577-589` marks attempted settings persisted. |
| 10 P2 CLAP restore in-process / save failures swallowed | **Still open** | `clap_sync.rs:142-152,253-262`, `clap_host.rs:816-820`; in-process restore is the trust boundary. |
| 11 P3 media path portability/no Collect All | **Still open; extended** | `project_files.rs:278-299,1122-1151`; non-UTF8 project paths additionally break `settings.json` and recovery `origin` (P3 paths). |
| 12 P3 MIDI export quantises meter/omits data | **Still open** | `midi.rs:193-194,230-297`; UI caveat still absent `project_files.rs:725-743`. |
| 13 P3 AtomicFile no dir sync/0600/no cleanup | **Still open; 0600 confirmed** | `file_io.rs:13-44`; tempfile docs confirm 0600; symlink replacement is an extra case. |
| 14 P3 export/render no watchdog | **Still open** | `plugin_worker.rs:175-186` (`None` timeout); `track_render.rs:131-133` has no cancel. |
| 15 P3 clipboard paste bypasses sanitise | **Still open; repro corrected** | `clipboard.rs:227-233`; use `gain: 1e39`, not `1e999`. |
| 16 P3 recovery dialog generic / version-fragile | **Dialog part Still open; fragility claim partly wrong** | `project_files.rs:545-614`; missing `origin` is `None`, not a parse failure; old valid snapshots still accumulate. |
| 17 P3 installer predictable temp/token | **Still open** | `install-free-clap-plugins.ps1:47,55,86-95`; token redirect behaviour remains Unknown. |
| Cross-lens A4 P0-1 recording guards | **Still open** (P0 here) | `project_files.rs:197-204,253,326-340`; recovery serialises only `Project` (`:379-405`). |
| Older-branch looped-clip/parked-take/chord-ID findings | **Obsolete** | No `looped`/parked-take/chord-ID fields/code at HEAD; not re-reported. |

### Recommended sequence

1. **P0 recording predicate and take durability first.** Add `recording.session.is_some()` to both guards, make guard-Save commit the take, and stream takes to a staged WAV/sidecar. This is the only routine-click data-loss chain and the cheapest high-value fix.
2. **Make load accountable before any schema work.** Add `sanitized_with_report()`, thread the counts into Open/Recover status, and stop marking truncated projects clean (or refuse to overwrite until acknowledged). Add a 20-track/5-return/5-effect/9-lane fixture. This also defines the surface that `format_version` and count caps need.
3. **Add `format_version` and complete serde defaults.** Freeze golden fixtures per historical shape; add a field-deletion sweep; reject newer versions with an actionable error and count unknown fields. Do this before adding any new project field.
4. **Harden save/load trust boundaries.** Finite-check before serialise; ignore `same_file` errors other than NotFound; cap project/MIDI/recovery sizes, note/clip/point counts and `state_blob`; global audio-cache budget. These are independent and testable in `daw-core`/`daw-engine` without GUI.
5. **Finish audio/MIDI completeness.** Compare decoded frames with declared counts, handle chained OGG, enable midly strict parsing, report CC/pitch/meter loss and fix overlap round-trip. Add the fixture set from the prior recommendations.
6. **P3 cleanup batch.** AtomicFile mode/dir-sync/symlink, Collect All & Save, recovery retention/quarantine/old-snapshot cleanup, generated-audio GC, relink duration, installer hashing. These can wait until the P0/P1/P2 fixes ship, but the recovery accumulation and orphan-audio growth compound over time.

Do **not** split `model.rs`/`project_files.rs` in the same batch as the P1 fixes: the sanitise-report signature change touches every `from_json` caller and the golden-fixture work depends on the current field order; sequence it after the fixes it enables.

### Not checked

- **No cargo/fmt/clippy/test runs** (read-only prompt; parent owns gates). No claim here is based on executing the current tree; prior repro results are cited as prior evidence, not re-run.
- **No fuzzing/ASAN/valgrind.** Truncated/mid-stream-corrupt FLAC/MP3/OGG, decompression bombs, and multi-channel/spec-changing packets were traced by code only. Chained OGG was not executed end-to-end. Giant project/MIDI/audio files were not loaded; unbounded-input findings are code-verified with Likely impact.
- **No GUI drive:** recovery modal/Recover/Discard, save picker cancel, missing-media/relink, guard-Save, clipboard paste→save, non-UTF8 paths, and Settings corruption were code-traced or source-verified, not clicked through. No listening/ear checks.
- **No Windows/macOS execution.** 0600 is a Unix/tempfile fact; symlink/hardlink/rename and recovery-lock deletion semantics on Windows were reasoned, not run. Installer was read, not executed (no PowerShell).
- **Feature-gated backends (`asio`, `jack`, `pipewire`, `realtime*`) not compiled.** They do not touch persistence formats, but a feature-only compile break is invisible here.
- **Large non-lens files were inventoried and read in targeted sections/heads + serde/fs/path greps,** not line-by-line end-to-end: `graph.rs`, `fx.rs`, `sequencer.rs`, `synth.rs`, `clap_host.rs`, `main.rs`, `timeline.rs`, `piano_roll.rs`, `theme.rs`, `mixer.rs`, `transport.rs`, `track_inspector.rs`, `clap_ui.rs`, `clap_sync.rs`, and the plugin kernels. Their persistence-relevant sites were read in full; RT/DSP/UI behaviour is A1/A3/A6/A7's scope.
- **`scripts/metrics.ps1` not run** (PowerShell unavailable). The appendix is a line-count inventory, not the metrics output.

### Appendix — file inventory

All 60 `.rs` files under `crates/*/src` were inventoried; `†` = read in full for persistence review, `*` = read in targeted sections/head plus `serde`/`fs`/`path` greps. Total 47,419 lines.

```
daw-core (10)            command.rs 818*   file_io.rs 76†    history.rs 457†   intervals.rs 87†
                         lib.rs 43†       midi.rs 407†      model.rs 3166†    shared.rs 116†
                         tempo.rs 471†    time.rs 568†
daw-engine (14)          audio_edit.rs 447*   audio_file.rs 700†   audio_input.rs 483†
                         clap_host.rs 3028*   export.rs 1094*      fx.rs 816*
                         graph.rs 3287*       host.rs 288†         lib.rs 45†
                         metronome.rs 359*    midi_in.rs 364*      sequencer.rs 1278*
                         synth.rs 646*        tempo_clip.rs 184†
daw-plugins (9)          chorus.rs 107†   compressor.rs 112†  delay.rs 118†    drums.rs 357*
                         dsp.rs 164*      framework.rs 600*   keys.rs 234*     lib.rs 396*
                         reverb.rs 172*
daw-ui (26)              app_settings.rs 167†   audio_settings.rs 254†  capture.rs 120†
                         clap_sync.rs 308*      clap_ui.rs 813*         clipboard.rs 542*
                         clip_edit.rs 251†      clip_process.rs 303†    command_palette.rs 242†
                         engine_commands.rs 212† keyboard_input.rs 339*  main.rs 3024*
                         media.rs 310†          midi_input.rs 65†       mixer.rs 1682*
                         piano_roll.rs 3441*    plugin_worker.rs 231†   project_files.rs 1264†
                         recording.rs 986†      status_bar.rs 367*      tempo_lane.rs 265†
                         theme.rs 2835*         timeline.rs 5650*       track_inspector.rs 674*
                         track_render.rs 368†   transport.rs 1212*
overdaw-clap (1)         lib.rs 6†
```

Manifests read in full (6): root `Cargo.toml` and `crates/{daw-core,daw-engine,daw-plugins,daw-ui,overdaw-clap}/Cargo.toml`. Pinned formats: `serde` 1.0 (`derive,rc`), `serde_json` 1.0, `midly` 0.5 (default features; **no `strict`**), `hound` 3.5, `symphonia` 0.5 (`wav,flac,mp3,ogg,vorbis,pcm`), `tempfile` 3.27, `same-file` 1.0. CI: `.github/workflows/ci.yml` (`fmt --check`, `clippy -D warnings`, `test --workspace`; Ubuntu+Windows; default features). Scripts: `build-overdaw-clap.{ps1,sh}`, `install-free-clap-plugins.ps1`. Read-only docs/manifests: `plugins/README.md`, `plugins/free-clap-plugins.json` (head), `.gitignore`.

## Agent 06 — DSP correctness

- **Mode / scope:** DSP correctness (checklist 6), plus the DSP-relevant parts of checklist 1 (audio-thread kernels), checklist 3 (built-in CLAP kernels, tails, params), checklist 4 (export/monitor sample-rate paths) and checklist 5 (restored parameter state). All built-in kernels and the engine's own DSP were read end to end.
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"). `git status` is clean except pre-existing untracked `.opencode/`, the audit reports, and `target/`; **no source, config, or script was modified**.
- **Commands run:** none of `cargo test`, `cargo clippy`, `cargo fmt`, or any build was run — this is a read-only audit and the parent owns gates/shared target. All numeric work below was recomputed with throwaway `python3` (no repository writes). No claim of a passing test/build is made.
- **References read:** `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`; `audit/2026-12-08/06-dsp-correctness.md`; `audit/10x-2026-12-08/A6-plugins.md`; the DSP/limiter/tail sections of `audit/2026-12-08/03-clap-hosting-pdc.md`, `05-persistence-formats.md`, `10-perf-scalability-robustness.md`, and the root synthesis/codex reports. Prior findings are re-verified against this tree, not assumed fixed.
- **Stale references:** the architecture map's Eq, Limiter, Sampler and `daw-engine/src/loudness.rs` entries are **Obsolete** in this tree: the factory (`crates/daw-plugins/src/lib.rs:90-97`) exposes exactly Drums, FmKeys, Chorus, Compressor, Reverb and Delay; there is no EQ/limiter/sampler plugin and no `loudness.rs` or LUFS code. `scripts/metrics.ps1` named by the map also does not exist.

### Files read

All **60 `.rs` files** were opened. The DSP set was read line-by-line; the remaining files were read for their DSP-relevant paths and DSP tests (process/param/state/tail/export/clip/meter paths), with the non-DSP sections read where the file was small. `Cargo.toml` (root + five crates), CI, scripts, plugin manifest and README were read in full.

| File | Lines | File | Lines |
| --- | ---: | --- | ---: |
| `daw-core/src/command.rs` | 818 | `daw-core/src/file_io.rs` | 76 |
| `daw-core/src/history.rs` | 457 | `daw-core/src/intervals.rs` | 87 |
| `daw-core/src/lib.rs` | 43 | `daw-core/src/midi.rs` | 407 |
| `daw-core/src/model.rs` | 3166 | `daw-core/src/shared.rs` | 116 |
| `daw-core/src/tempo.rs` | 471 | `daw-core/src/time.rs` | 568 |
| `daw-engine/src/audio_edit.rs` | 447 | `daw-engine/src/audio_file.rs` | 700 |
| `daw-engine/src/audio_input.rs` | 483 | `daw-engine/src/clap_host.rs` | 3028 |
| `daw-engine/src/export.rs` | 1094 | `daw-engine/src/fx.rs` | 816 |
| `daw-engine/src/graph.rs` | 3287 | `daw-engine/src/host.rs` | 288 |
| `daw-engine/src/lib.rs` | 45 | `daw-engine/src/metronome.rs` | 359 |
| `daw-engine/src/midi_in.rs` | 364 | `daw-engine/src/sequencer.rs` | 1278 |
| `daw-engine/src/synth.rs` | 646 | `daw-engine/src/tempo_clip.rs` | 184 |
| `daw-plugins/src/chorus.rs` | 107 | `daw-plugins/src/compressor.rs` | 112 |
| `daw-plugins/src/delay.rs` | 118 | `daw-plugins/src/drums.rs` | 357 |
| `daw-plugins/src/dsp.rs` | 164 | `daw-plugins/src/framework.rs` | 600 |
| `daw-plugins/src/keys.rs` | 234 | `daw-plugins/src/lib.rs` | 396 |
| `daw-plugins/src/reverb.rs` | 172 | `daw-ui/src/app_settings.rs` | 167 |
| `daw-ui/src/audio_settings.rs` | 254 | `daw-ui/src/capture.rs` | 120 |
| `daw-ui/src/clap_sync.rs` | 308 | `daw-ui/src/clap_ui.rs` | 813 |
| `daw-ui/src/clipboard.rs` | 542 | `daw-ui/src/clip_edit.rs` | 251 |
| `daw-ui/src/clip_process.rs` | 303 | `daw-ui/src/command_palette.rs` | 242 |
| `daw-ui/src/engine_commands.rs` | 212 | `daw-ui/src/keyboard_input.rs` | 339 |
| `daw-ui/src/main.rs` | 3024 | `daw-ui/src/media.rs` | 310 |
| `daw-ui/src/midi_input.rs` | 65 | `daw-ui/src/mixer.rs` | 1682 |
| `daw-ui/src/piano_roll.rs` | 3441 | `daw-ui/src/plugin_worker.rs` | 231 |
| `daw-ui/src/project_files.rs` | 1264 | `daw-ui/src/recording.rs` | 986 |
| `daw-ui/src/status_bar.rs` | 367 | `daw-ui/src/tempo_lane.rs` | 265 |
| `daw-ui/src/theme.rs` | 2835 | `daw-ui/src/timeline.rs` | 5650 |
| `daw-ui/src/track_inspector.rs` | 674 | `daw-ui/src/track_render.rs` | 368 |
| `daw-ui/src/transport.rs` | 1212 | `overdaw-clap/src/lib.rs` | 6 |

Supporting files: root `Cargo.toml` 36; `daw-core/Cargo.toml` 12; `daw-engine/Cargo.toml` 31; `daw-plugins/Cargo.toml` 13; `daw-ui/Cargo.toml` 25; `overdaw-clap/Cargo.toml` 14; `.github/workflows/ci.yml` 32; `scripts/build-overdaw-clap.sh` 15; `scripts/build-overdaw-clap.ps1` 15; `scripts/install-free-clap-plugins.ps1` 141; `plugins/README.md` 41; `plugins/free-clap-plugins.json` 205.

### Executive summary

The DSP kernels remain small, allocation-free in `render`, numerically stable at legal parameter ranges, and consistently sample-rate-scaled; the engine's own filter, master delay, master reverb and synth are more defensive than the CLAP kernels. The serious issues are unchanged: **one non-finite sample still permanently poisons Chorus and Compressor and can kill the plugin/master Reverb** (standalone `.clap` is unmitigated; in-app only third-party output non-finite values are sanitised). Two new correctness issues stand out: **the reverbs have no DC/low-frequency blocker and their comb loop amplifies DC to ~2.8–36×**, and **replacing a project does not reset any engine DSP state**, so the old project's synth releases, return reverb/delay and master FX tails ring into the new project. Export tails remain user-fixed and are cut mid-ring for the built-in delay/reverb. Around these sit the previously reported aliasing resampler, incomplete GM drum map, denormal tails and narrower UI ranges that silently rewrite restored synth/filter values. No P0 (crash/data-loss/RT-violation) was found in this lens.

### Checklist coverage

| Item | Result |
| --- | --- |
| Non-finite → out | **Fail**: P1-1. NaN/Inf poisons Chorus/Compressor; huge finite poisons both reverbs. |
| Outputs bounded / limiter ceiling | Partial: master `soft_clip` is finite and ≤1; plugin Reverb/Delay/Chorus have no output clamp; no limiter plugin exists. |
| Denormals / CPU tails | Partial: reverbs and engine SVF flush; master/plugin delay, chorus, compressor-reduction, `Smoothed` and FmKeys tine do not. P3-1. |
| Parameter clamp at every entry | Pass for model/framework/graph/audio decode/input; **partial fail at UI draw** (P3-2). |
| Sample-rate independence | Pass for all kernel coefficients (recomputed 8k–192k); rate changes rely on engine/kernel recreation. `set_sample_rate` methods are dead (P3-3). |
| Block-size independence | Pass for graph chunking/MAX_BLOCK_FRAMES; automation chunk is 256 frames (rate-dependent, not a coefficient bug). |
| Aliasing / oversampling | Engine synth PolyBLEP; no oversampling anywhere. Clip/monitor downsampling has no anti-alias filter (P2-4). |
| Filter/delay/reverb stability | Loop gains <1 at legal params; TPT SVF stable; delay read indices bounded. Reverb DC gain is excessive (P2-1). |
| Compressor attack/release / knee | Pass: one-pole dB ballistics; continuous C¹ knee. |
| Synth voice steal/glide | Engine synth declicks; FmKeys does not (prior P3). |
| Metering/loudness | Peak-only; master peak is pre-soft-clip; no LUFS implementation. |
| Test gaps | Many: no NaN/Inf, DC/step, project-switch, SR-invariance, denormal-exact, GM 35–87 or max-level bound tests. |

### Findings

#### P1-1 — A non-finite sample still permanently poisons Chorus and Compressor; huge finite input kills both reverbs

- **Where:** `crates/daw-plugins/src/chorus.rs:97-98,103-104` (buffer write/read, no finite guard); `crates/daw-plugins/src/compressor.rs:83-95` (`reduction` update, no finite recovery); `crates/daw-plugins/src/reverb.rs:143-169` (predelay/comb/allpass, no finite clamp on state); `crates/daw-engine/src/fx.rs:522-541` (master reverb input/comb state). Host sanitiser: `crates/daw-engine/src/clap_host.rs:1552-1566` (only non-finite → 0, finite magnitudes pass through).
- **Confidence:** Verified (code + IEEE-754 transition trace). In-app reachability is *mitigated* for NaN from CLAP nodes; standalone `.clap` is unmitigated, and huge finite output from any CLAP node is preserved in-app.
- **Reachable path:** (a) Standalone `OverDAW.clap` (`crates/overdaw-clap/src/lib.rs:6`) in another host: an upstream plugin or host buffer emits one NaN/Inf → Chorus/Compressor receive it. (b) In-app: a third-party CLAP effect can output a finite value of e.g. `1e38`; the node sanitiser (`clap_host.rs:1552-1566`) only replaces non-finite, so the built-in Reverb's `(dry_l + dry_r) * 0.015` overflows to Inf in its predelay/comb loop. (c) Any path that stops sanitising (future graph change) re-exposes the kernels.
- **Impact (worked):**
  - **Chorus:** `buffer_l[write] = *l + wet_l * feedback` at `chorus.rs:97`; one NaN slot stays NaN (`NaN*0 = NaN` even at Feedback=0 because `wet_l * 0.0` is NaN), is read every buffer pass, and the output `*l = *l * dry + wet_l * wet` at `:103` is NaN even at Mix=0 (`NaN*0`). The track is silent/NaN for the life of the instance until reset/removal; the master soft clip hides it as digital silence rather than an error.
  - **Compressor:** an Inf input makes `gain_to_db(Inf)=+Inf`, target GR `= +Inf`, and `reduction = Inf` (`compressor.rs:83-90`). The next finite sample computes `Inf + (finite − Inf) * release = Inf + (−Inf) = NaN`; `reduction` is NaN forever (no `is_nan` branch, unlike `Smoothed::next`, `dsp.rs:126-132`). `gain = db_to_gain(makeup − NaN) = NaN`; `wet = 1−mix + mix*NaN` is NaN even at Mix=0, so every subsequent output is NaN.
  - **Reverbs (huge-finite variant):** eight combs with feedback `size*0.28+0.7` (up to 0.98) hold an input of `(1e38+1e38)*0.015 = 3e36`; each comb's steady state is `input/(1−fb) = 1.5e38`, and summing eight combs overflows `f32` to `Inf`. The plugin then outputs `Inf` (`reverb.rs:168-169`, no clamp); the master reverb sanitises the *wet output* (`fx.rs:540-541`) so it becomes a **silently dead reverb while dry passes**, until disabled/immediate-cleared.
- **Fix direction:** Sanitize once centrally in `BuiltinProcessor::process` (`framework.rs:441-467`) before the kernel: map non-finite to 0 and clamp effect input to a sane finite ceiling (e.g. ±4, matching the Delay's existing ±4 store clamp). Independently add state recovery: `if !self.reduction.is_finite() { self.reduction = 0.0 }` before the compressor update; finite-clamp Chorus buffer writes; finite-clamp/zero reverb predelay and comb writes. Prove with kernel tests feeding `[0.9, NaN, Inf, 1e38, 0.9, …]` then 1 s of finite audio and asserting every output sample finite and identical to a no-event reference render within 20 ms.
- **Regression test that currently fails:** `Chorus::render` after a single NaN with Feedback=0 still emits NaN; `Compressor::render` after one Inf emits NaN for all later samples; `Reverb` after 100 ms of `1e38` outputs Inf/dead.

#### P2-1 — Reverbs have no DC/low-frequency blocker and the comb loop amplifies DC/sub-bass by up to ~36×

- **Where:** `crates/daw-plugins/src/reverb.rs:37-47` (comb state), `:133-169` (feedback and output); `crates/daw-engine/src/fx.rs:377-391`, `:513-541` (master reverb). No high-pass/DC blocker exists in either path.
- **Confidence:** Verified algebra and a direct f64 replica of the exact recurrences; audibility **Likely** (needs the listen/measure test below). This is distinct from the huge-finite overflow in P1-1: the input here is ordinary finite DC or sub-bass.
- **Reachable path:** Any built-in Reverb on an insert/return, or master Reverb enabled, fed by material with DC offset (a hot recording, a synth with DC, a clip whose decode retains offset), a sustained very-low-frequency tone, or a step/fade ending at a non-zero value. The built-in return effect is 100 % wet (`clap_host.rs:274-294`), so there is no dry path to mask it.
- **Impact (worked):** With `input = (dry_l + dry_r) * 0.015`, each comb's DC gain is exactly `1/(1−fb)`; with `fb = size*0.28+0.7` and eight combs summed before `WET_SCALE=3`:
  | Setting | DC gain (output/input per channel) |
  | --- | ---: |
  | Plugin, default size 0.7 / mix 0.3 | **2.78×** |
  | Plugin, size 1.0 / mix 1.0 | **35.75×** |
  | Master, default size 0.6 / damping 0.45 / mix 0.2 | **2.09×** (dry + wet) |
  | Master, size 1.0 / mix 1.0 | **36.75×** |
  A DC of 0.5 both channels at plugin max settings produces ~17.9 in the return; the master soft clip then hard-limits it. At default plugin mix a 1 kHz 0.9 sine peaks at **1.209** (before any fader) in the same replica, and at size 1/mix 1 at **2.96**; the path has no wet output clamp. Result: DC thump/rumble, loss of headroom, soft-clip distortion on hot sends, and an apparently broken/loud reverb when Size is raised.
- **Fix direction:** Put a one-pole DC blocker (cutoff ~5–20 Hz) before the reverb input and preferably inside the feedback path (state `y = x − x_prev + 0.995 y_prev`), and give the wet output an explicit headroom policy (wet normalisation or a soft limiter) so a 0.9 sine cannot exceed 1.0 at default settings. Add a regression test: constant 0.5 (and 1 kHz 0.9 sine) for 5 s at size=1/mix=1; assert output stays within a chosen bound (e.g. |out| ≤ 1.5) and decays to the dry path when the input stops.
- **Note:** The DC gain is also why a single step into the reverb can leave a long DC-charged comb tail; this is not a loop-stability failure (loop gain <1) but a wrong low-frequency response.

#### P2-2 — Replacing a project does not reset engine DSP: old project audio tails bleed into the new project

- **Where:** `crates/daw-ui/src/project_files.rs:232-265` (`replace_project` rebuilds the project model, history, media cache and UI mixer, but not the audio engine); `crates/daw-ui/src/main.rs:795-868` (`sync_project_to_engine` sends `UpsertTrack`, `SetMasterDelay`, `SetMasterReverb` but never a reset); `crates/daw-engine/src/graph.rs:351-375` (`upsert_track_with_mode` updates an existing slot in place; `hard_reset` only runs on a frozen-state change or a fresh slot); `crates/daw-engine/src/fx.rs:247-249,465-467` (`set_params` only updates targets; buffers are not cleared); `crates/daw-ui/src/clap_sync.rs:221-250` (a mounted CLAP node with matching bundle/id/state is reused as-is).
- **Confidence:** Verified code path; audibility **Likely** depending on the old tail's level at switch time (needs one project-switch listen).
- **Reachable path:** Play a project with an enabled master Delay/Reverb or a reverb/delay return (or a long synth release), then File ▸ Open / New / Demo / Open Recent. `replace_project` stops/rewinds but the engine object survives. Old master-delay/reverb buffers and old track synth/filter state remain; if the new project has the same return plugin config (a new project's default Reverb return has the same `ODP1` fully-wet state), `clap_sync` reuses the same instance. The new project then plays its first bars over the old tail.
- **Impact (worked):** Master delay at Time 1500 ms / Feedback 0.9 has RT60 ≈ **98 s**; at 1.5 s it is still only −0.9 dB (numbers below). Master reverb at Size 1.0 has RT60 ≈ **12.5 s**; a track synth release can be 5 s (`model.rs:68-87` release max 5 s). Even when the new project disables master FX, the wet mix glides out over ~20 ms but the old comb/delay buffers take ~230 ms to clear; with the new project's FX enabled, the tail rings for seconds. This is audible bleed, not just a cosmetic meter issue; it can be a loud burst if the old delay was driven hard.
- **Fix direction:** Treat a project replacement as a DSP reset: stop and recreate the engine (safe here because the host is already restarted on device changes), or add `Command::ResetDsp` that calls `Synth::hard_reset`, `StereoSvfFilter::reset`, clears every compensation line, clears `StereoDelay`/`StereoReverb` buffers, and resets/retires all CLAP nodes. On `replace_project`, send it before the first new-project block. Prove with an engine test: render an impulse through a long master delay/reverb, replace the project with a silent one, render 2 s, and assert the output is exact zero (currently non-zero).
- **Related prior issue (not duplicated):** `replace_project` also does not cancel `clip_process`; that is a file/edit bug previously reported in `audit/10x-2026-12-08/A7-ui-arrangement.md`, not this DSP-state finding.

#### P2-3 — Export tail is a user-fixed 0–10 s and ignores the built-in master delay/reverb decay

- **Where:** `crates/daw-engine/src/export.rs:95-104` (default tail 1.5 s), `:286-291` (clamp 0–10 s), `:391` (render `tail_frames + output_latency` after song end); built-in plugins register no `PluginTail` (`crates/daw-plugins/src/framework.rs:233-241`); the host stores `PluginTail` but never reads it (`crates/daw-engine/src/clap_host.rs:457,505,635-647`).
- **Confidence:** Verified for the missing tail contract and length arithmetic; audible cut **Likely** (needs one export listen).
- **Reachable path:** File ▸ Export WAV with the default config while master Reverb/Delay is enabled, or while a return track is a 100 % wet built-in Reverb/Delay. Export renders exactly `tail_frames + latency` extra frames and stops; the plugin has no way to contribute a length and the host ignores a third-party one.
- **Impact (worked):**
  - Master delay at max UI/model settings (1500 ms, feedback 0.9) has RT60 ≈ **98.3 s**; after the maximum 10 s tail the remaining echo is still **−6.1 dB** — the exported file ends with a loud, truncated echo (a click at the end). At the default 1.5 s it is only 0.9 dB down.
  - Master reverb Size 1.0: RT60 ≈ **12.5 s**; at the default 1.5 s cut the tail is **−7.2 dB**; at the 10 s maximum it is still **−47.9 dB**.
  - Plugin Reverb Size 0.9: RT60 ≈ **5.15 s**; at 1.5 s cut **−17.5 dB**.
  - This is a live/export mismatch: live playback keeps ringing, the export does not. (Default master reverb size 0.6 / mix 0.2 has RT60 1.79 s and is mostly done at 1.5 s, but a user who turns Size up is affected; built-in returns default to Size 0.7, RT60 2.31 s, cut at −39 dB, audible on quiet material.)
- **Fix direction:** Compute a tail from the active effect settings (reverb: `ln(0.001)/ln(fb) * longest_comb_seconds`; delay: `time_secs * ln(0.001)/ln(feedback)` plus one delay time; cap with a safety limit and warn above it), and take `max(user_tail, built-in_decay, reported PluginTail)`. Implement `PluginTail` for the built-in Reverb/Delay and wire the existing dead `HostTail` field. Add an export test with a 0.9/1.0 wet reverb: one note, assert non-zero output beyond 2.5 s and a smooth decay to silence before EOF.
- **Prior status:** This exact contract was previously reported as P1 in `audit/2026-12-08/03-clap-hosting-pdc.md` and P2 in `audit/10x-2026-12-08/A6-plugins.md`; it is **still open** at this HEAD. The master-delay numeric example above is added here because the previous reports focused on the plugin reverb.

#### P2-4 — Clip and monitor resampling still decimates with no anti-alias filter

- **Where:** `crates/daw-engine/src/graph.rs:1624-1657` (`ratio = buf_sr/eng_sr` playback position) and `:1725-1738` (`hermite_at`); `crates/daw-engine/src/audio_input.rs:283-327` (linear monitor resampler).
- **Confidence:** Verified math; audible impact **Likely** (depends on source content; needs the 96 kHz listen test).
- **Reachable path:** Any audio clip whose file rate is above the engine rate (96/192 kHz files on a 48 kHz device; the normal case), or a 96 kHz input device monitored through a 48 kHz output.
- **Impact (worked):** At 96k→48k, `ratio=2.0`; with a sample-aligned offset (the normal offset 0 case) every output sample has `frac=0` and `hermite_at` returns `y1` verbatim (`graph.rs:1728-1730`), i.e. pure decimation with **zero** anti-alias filtering. A 30 kHz component in a 96 kHz file (below the source Nyquist, above the engine's 24 kHz) folds to **48−30 = 18 kHz** at essentially full level; 192k→48k maps 40 kHz to 8 kHz. `MonitorFeed` repeats this with linear interpolation (`step=2`, phase alternates 0/1 → decimation, `audio_input.rs:311-325`). Existing tests only cover upsampling (44.1→48).
- **Fix direction:** Low-pass before decimation (polyphase/windowed-sinc in the offline schedule-preparation path is cleanest; a one/two-pole prefilter in the block renderer is the minimal fix). Prove with a golden test: 96 kHz file containing a 30 kHz sine at −6 dBFS rendered at 48k; Goertzel at 18 kHz must be <−60 dBFS (currently ≈−6 dBFS). Repeat 192k→48k and the monitor path.
- **Prior status:** **Still open**; previously P1-2 in `audit/2026-12-08/06-dsp-correctness.md`.

#### P2-5 — General MIDI drum map still silently drops 30 keys

- **Where:** `crates/daw-plugins/src/drums.rs:64-83` (`_ => return None`), `:333-337` (`note_on` ignores unmapped keys); test `crates/daw-plugins/src/lib.rs:210-237` (20 keys).
- **Confidence:** Verified.
- **Reachable path:** Assign OverDAW Drums to a track and import/create GM percussion notes. Keys 54 (tambourine), 58 (vibraslap), 60/61 (bongos), 62–65 (congas/timbales), 66–69 (agogo/cabasa), 70–81 (woodblocks/cuica/maracas) and 82–87 (shaker/jingle bell/bell tree/castanets/triangles) return `None` and produce silence with no log/UI indication. The test exercises only 20 keys and misses implemented 52/53/55.
- **Impact:** A GM drum part loses those percussion lines; the piano roll shows notes that never sound. CI's "every drum on the GM map" test certifies a map it does not cover.
- **Fix direction:** Map the missing keys (reusing toms/rim/hats is fine) or expose a documented supported-key list; make the test iterate `35..=87` and assert each key either sounds or is explicitly unsupported; add 52/53/55.
- **Prior status:** **Still open**; previously P2-3 in `audit/10x-2026-12-08/A6-plugins.md`.

#### P3-1 — Denormal tails remain in the master delay, plugin delay/chorus, compressor reduction and `Smoothed`/FmKeys tine

- **Where:** Master delay `crates/daw-engine/src/fx.rs:336-341` (tanh writes, no flush; read at `:352-361`); plugin delay buffer `crates/daw-plugins/src/delay.rs:110-111` and tone SVF; chorus line `chorus.rs:97-98`; compressor reduction `compressor.rs:90`; `dsp.rs:126-132` (`Smoothed`); `keys.rs:217` (`tine`).
- **Confidence:** Verified absence of any flush at these sites; CPU impact **Unknown** (no device/benchmark run). The reverbs already flush stores (`reverb.rs:42,60`, `fx.rs:382,404`) and the engine SVF flushes its f64 state (`fx.rs:552-558`), so the prior "no flush anywhere" wording in 06 P3-2 is too broad.
- **Impact (worked):** Master delay at the default 375 ms / feedback 0.35 enters the f32 subnormal range after about `ln(1e35)/ln(1/0.35) ≈ 77` echo trips ≈ **29 s** of silence; at Time 1500 ms / Feedback 0.9 it is ~**19 min** (RT60 98 s, then 35 more decades). Plugin Delay at 375 ms / 0.95 is ~**118 s** (prior report); Chorus at 0.7 / 15 ms ~0.5–3.7 s; FmKeys `tine` per voice ~1.6 s. Audible tails end long before this, so this is CPU/denormal risk, not a sound bug.
- **Fix direction:** Flush feedback stores and SVF state at <1e-20 (matching the reverbs), or enable FTZ/DAZ once around the audio callback. Add a test that a silent 1 s tail after an impulse leaves exact 0.0 in the delay/chorus buffers (via a test accessor) or output.
- **Prior status:** **Still open**; 06 P3-2 and A6 P3-3, refined here.

#### P3-2 — UI slider ranges are narrower than the model sanitiser and silently rewrite restored synth/filter values

- **Where:** `crates/daw-ui/src/theme.rs:2172-2179` (`Slider::ui` clamps `*value` on every enabled draw and calls `response.mark_changed()` when that changed it); call sites `track_inspector.rs:519-530` (Attack/Decay/Sustain/Release ranges 1 s/2 s/1/2.5 s) and `:574-579` (Cutoff 40–18 000 Hz, Resonance 0–0.9), `mixer.rs:656-685` (same filter ranges). Model accepts wider ranges: `model.rs:68-87` times up to 5 s and `:129-145` cutoff 20–20 000 Hz / resonance up to 0.95.
- **Confidence:** Verified code; reachability needs a hand-edited/older/forward project with values in the model-only band.
- **Reachable path:** Open a project/JSON containing `attack_secs: 3.0`, `decay_secs: 3.0`, `release_secs: 3.0`, `resonance: 0.95`, or `cutoff_hz: 19_000`. `Project::sanitized` retains them. The first time the inspector/mixer filter card draws, the themed slider clamps the live project value to its narrower UI range and marks a change; the inspector then sends `SetTrackAdsr`/`SetTrackFilter`, records an undo snapshot, and marks the project dirty even though the user never touched a control. The engine previously used the wider value, so the same project sounds different after merely opening the inspector. (If this clamp happens on an input-free frame, `commit_frame_undo` hits its `debug_assert!("an edit happened in a frame with no input")` at `main.rs:2753-2763` in debug builds; typical project-open frames contain input, so release builds just mutate.)
- **Fix direction:** Align the UI ranges with `AdsrParams::sanitized`/`FilterParams::sanitized`, or clamp once during project load to the documented UI range. More generally, do not write through a slider's `&mut f32` merely to display it; draw the clamped position and only assign on interaction. Add a test that loading a project with model-only values and drawing the inspector leaves the project byte-identical until edited.
- **Prior status:** New (not in 06 or 10x A6; 05-persistence only verified load-time clamping).

#### P3-3 — `set_sample_rate` is dead code and the delay/reverb/metronome have no setter; current paths only work because the engine is recreated

- **Where:** `crates/daw-engine/src/synth.rs:127-138`, `crates/daw-engine/src/fx.rs:111-117`, `crates/daw-engine/src/sequencer.rs:109-123` define setters with **no callers** (grep across `crates/`); `StereoDelay`, `StereoReverb` and `Metronome` have no sample-rate setter at all. `AudioHost::start` builds a new engine at `config.sample_rate` (`host.rs:217`), device changes call `start_audio_device` which drops/recreates the engine (`main.rs:615-689`), and export creates a new engine at the export rate.
- **Confidence:** Verified.
- **Impact:** No live defect on current paths. If a future device-switch path reuses `AudioEngine` instead of recreating it, every delay/reverb length, metronome envelope/phase, synth oscillator and filter coefficient stays at the old rate (wrong pitch/timing; e.g. 48k→96k would halve all effect times); the existing synth setter also drops live pitch bend when rescaling (`synth.rs:132-137`). The dead setters invite exactly that mistake.
- **Fix direction:** Either remove the dead setters and document "recreate the engine", or implement full `set_sample_rate` for every kernel/stateful node and call it from one place. Add a test that constructs an engine at 44.1k, changes to 96k in place, and asserts a 100 ms master delay and a 1 kHz click keep their real-time durations and pitch.
- **Prior status:** 06 noted the dead definitions; re-verified.

#### P3-4 — Low-sample-rate engine synth saw wrap and PolyBLEP assumption (still open)

- **Where:** `crates/daw-engine/src/synth.rs:490-493` (`if phase >= 1.0 { phase -= 1.0 }`), `poly_blep` `:73-86`.
- **Confidence:** Verified arithmetic; reachable only at engine rates ≲12.5 kHz (export clamps to ≥8 kHz; host devices can be 8 kHz).
- **Impact:** At 8 kHz, note 120 gives `phase_inc=1.047`, note 127 =1.568; the single subtraction leaves phase growing by `inc−1` each sample, so saw output `2*phase−1` grows without bound (after 10 s ≈45,440 at note 127) and `poly_blep` returns 0 for `t>1`. Sine/square voices alias; an 8 kHz export of top-octave saw tones can bake this in.
- **Fix direction:** `phase = phase.fract()` (or a `while` loop), clamp/skip PolyBLEP when `dt ≥ 0.5`, and add the prior low-SR bound test (`sr=8000`, note 127, 1 s, assert |out| ≤ env·vel·gain).
- **Prior status:** **Still open**; 06 P2-3.

#### P3-5 — Grouped prior DSP polish (still open, not re-litigated here)

These were already reported at this HEAD and are unchanged; they are listed so the parent can merge them without treating them as new:

- Delay ping-pong asymmetry (`delay.rs:108-109`) — up to 6 dB lopsided first echo; prior 06 P2-1 / A6 P2-1.
- Master/track meter vs soft-clip mismatch (`graph.rs:1083-1093,1555-1568`, `export.rs:544-554`) — peak taken pre-clip for live/UI, post-clamp for export; prior 06 P2-2.
- Unsmoothed Drums Level/Drive, Chorus Spread, Reverb Pre-delay, FmKeys Brightness, synth waveform; prior 06 P2-4 / A6 P3-2.
- FmKeys voice-steal and Drums retrigger clicks; prior 06 P2-5 / A6 P3-1.
- FmKeys Detune applied at half its labelled cents (`keys.rs:185`, param `:30`); prior 06 P3-1.
- Mono-device downmix `0.5*(l+r)` loses 3.01 dB at centre and 6 dB hard-panned; prior 06 P3-3.
- Chorus LFO f32 rate quantisation, and four different wet/dry mix laws across Chorus/Delay/Reverb; prior 06 P3-4/P3-5.
- Built-in state loader is incremental/accepts zero-count/wrong-plugin blobs (`framework.rs:386-409`); prior A6 P3-4.
- Framework `NoteChoke` ignores the key and Drums params lag one event span; prior A6 P3-5.
- `Svf::set` panics if a host supplies a sample rate < ~20.4 Hz (`dsp.rs:82` `clamp(10, sr*0.49)` with min>max); previously noted as latent, no real device path.
- Missing/weak tests listed below.

### Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | At risk | Kernels allocate only in `new` and graph is no-alloc tested; but P1-1 means a single bad sample can silence a track/return permanently, and P2-2 lets old DSP state cross projects. |
| Timing & tempo | Not checked (other lens) | Only sequencer/chunk boundaries were read as DSP context. |
| CLAP & built-in plugins / PDC | At risk | Built-in kernels are stable at legal params; no `PluginTail` (P2-3), P1-1 poison, GM map gap. |
| Recording, export & file safety | At risk | Export tail cut (P2-3); monitor resampler aliases (P2-4); atomic file behaviour not this lens. |
| Persistence & formats | At risk | Model/framework clamps are good; UI ranges silently mutate restored values (P3-2); project load does not reset DSP (P2-2). |
| DSP correctness | At risk | P1-1 non-finite poison, P2-1 reverb DC gain, P3-1 denormals. |
| UI focus, shortcuts & DPI | Not checked | Other lens. |
| Undo / clipboard / automation | Not checked | Parameter automation values are clamped/denormalised on the engine path (checked only for DSP reachability). |
| Perf & scalability | Not checked | Denormal CPU impact unmeasured; no benchmarks. |
| Tests & CI | Weak | No NaN/Inf, DC/step, project-switch, SR-invariance, exact-denormal, GM 35–87 or max-level-bound tests; CI runs default features only. |

### Prior audit re-verification (DSP)

| Prior item | Status at 9dbdb8e | Current evidence |
| --- | --- | --- |
| 06 P1-1 — non-finite poisons Chorus/Compressor/Reverb | **Still open** | `chorus.rs:97-98`, `compressor.rs:83-95`, `reverb.rs:143-169`, `fx.rs:522-541`; no finite guard added in `framework.rs:441-467`. |
| 06 P1-2 — clip/monitor decimation without anti-alias | **Still open** | `graph.rs:1624-1657,1725-1738`, `audio_input.rs:283-327`. |
| 06 P2-1 — Delay ping-pong missing right cross-feed | **Still open** | `delay.rs:108-111`. |
| 06 P2-2 — meter/clip indication vs soft-clip | **Still open** | `graph.rs:1083-1093,1555-1568`, `export.rs:544-554`. |
| 06 P2-3 — synth phase wrap at `inc≥1` | **Still open** (re-assessed P3 here: needs an 8–12.5 kHz engine rate) | `synth.rs:490-493`; P3-4 here. |
| 06 P2-4 — unsmoothed params | **Still open** | `drums.rs:342-354`, `chorus.rs:85,94`, `reverb.rs:137,144`, `keys.rs:213-216`, `synth.rs:141-143`. |
| 06 P2-5 — FmKeys/Drums steal/retrigger clicks | **Still open** | `keys.rs:95-109,141-158`, `drums.rs:152-153,223-224`. |
| 06 P3-1 — FmKeys Detune half cents | **Still open** | `keys.rs:185` (`/2400`) vs spec `:30`. |
| 06 P3-2 — no FTZ / denormal tails | **Still open, refined** | `fx.rs:336-341` master delay has no flush; reverbs/SVF do (`reverb.rs:42,60`, `fx.rs:382,404,552-558`). |
| 06 P3-3 — mono downmix −3 dB | **Still open** | `graph.rs:1095-1096`; `framework.rs:490-494`. |
| 06 P3-4 — Chorus LFO f32 | **Still open** | `chorus.rs:92`. |
| 06 P3-5 — inconsistent mix laws | **Still open** | `chorus.rs:101-104`, `delay.rs:114-115`, `reverb.rs:168-169`, `fx.rs:345-346,540-541`. |
| 06 "Checked OK" sample-rate math / compressor knee / feedback stability / parameter clamps / metering topology | **Done / still clean** | Re-derived: `dsp.rs:22-30` gives 2.303τ and −60 dB at all tested rates; compressor curve continuous at both knee edges (`compressor.rs:35-45`); loop gains <1; framework/model/graph/decode clamps unchanged. |
| A6 P2-2 — no built-in CLAP tail; export truncates | **Still open** | `framework.rs:233-241`; `clap_host.rs:457,505,635-647`; `export.rs:95-104,286-291,391`; P2-3 here adds master-delay numbers. |
| A6 P2-3 — GM drum map incomplete | **Still open** | `drums.rs:64-83`; P2-5 here. |
| A6 P3-1..P3-7 (steal, smoothing, NaN/denormal, state loader, framework note handling, tests, standalone helper) | **Still open** | Same line anchors; none of the kernels/framework were changed at this HEAD. |
| Architecture map `loudness.rs`, Eq, Limiter, Sampler | **Obsolete** | No such files/plugins in this tree (`daw-plugins/src/lib.rs:90-97`). |
| Newer-branch items in `DEEP_ANALYSIS-2026-12-08.md` (limiter derivative, LUFS export, master mono, note_fx, sampler one-shot) | **Obsolete / not in this tree** | Those features are absent at HEAD 9dbdb8e; do not re-report them against this branch. |
| `scripts/metrics.ps1` claims | **Obsolete** | Script is absent; `scripts/` contains only build/install helpers. |

### Tests to add (each paired with the regression it catches)

1. **Non-finite kernel regression (P1-1):** Chorus/Compressor/Reverb: feed `[0.9, NaN, Inf, 1e38, …]`, assert every output finite and that the final 1000 samples match a no-event reference exactly; assert `reduction_db()` finite after Inf. Fails today at the first NaN/Inf.
2. **Reverb DC/step and headroom (P2-1):** constant 0.5 step for 5 s at size=1/mix=1, then silence; assert max |out| below the chosen ceiling and the tail decays; repeat a 1 kHz 0.9 sine at default settings.
3. **Project-replacement DSP reset (P2-2):** render a long master delay/reverb tail, call `replace_project` with a silent project, render 2 s, assert exact zero; currently non-zero.
4. **Export tail authority (P2-3):** a 100 % wet Reverb Size 0.9 + one note; assert non-zero output ~2.5 s after the note and a smooth decay before EOF; repeat master Delay 1500 ms/0.9.
5. **Decimation alias golden (P2-4):** 96k 30 kHz sine @−6 dBFS → 48k render; Goertzel at 18 kHz <−60 dBFS; repeat 192k→48k and MonitorFeed.
6. **GM drum map completeness (P2-5):** iterate 35..=87; each key either produces a decaying finite signal or is on an explicit documented unsupported list; include 52/53/55.
7. **SR-invariance golden renders:** Delay/Reverb/Chorus impulse tails at 44.1k vs 96k, time-aligned within tolerance; catches any hardcoded-rate coefficient.
8. **Denormal exactness (P3-1):** after 1 s of silence, Delay/Chorus buffers (test accessor) and output must be exact 0.0.
9. **Restored UI-range state (P3-2):** load a project with attack 3 s / resonance 0.95 / cutoff 19 kHz; draw inspector; assert the project is unchanged until an edit.
10. **Max-level output bounds:** Drums Level +6 dB (max ≈1.596 before downstream fader) and Compressor Makeup +24 dB; pin the intended bound or add a limiter/normalisation policy.

### Recommended sequence

1. **Stop the poison (P1-1).** Add central finite input sanitisation for effects in `BuiltinProcessor::process`, plus per-kernel state recovery (compressor reduction, chorus buffer writes, reverb stores). This is the only P1 and the cheapest high-value fix; it also protects the standalone `.clap` users.
2. **Make the reverbs low-frequency-safe (P2-1)** and choose an explicit wet-headroom policy; then **reset DSP on project replacement (P2-2)** and **derive export tails from the active effects (P2-3)**. These three are independent of the effect kernels but share the same master-bus state.
3. **Fix the aliasing resampler (P2-4)** and **complete or explicitly document the GM map (P2-5)**; both are bounded changes with clear golden tests.
4. **Then the P3s:** denormal flushes/FTZ, UI range alignment, dead sample-rate setters, and the grouped prior polish (ping-pong, meter, smoothing, steal, detune, mono/mix laws, state loader, framework note handling).
5. **Human ear/device pass:** reverb DC thump and headroom, export tail cut, project-switch bleed, hi-res clip fold-down, denormal CPU. Schedule after the code fixes; none of these were listened to here.

### Not checked

- No `cargo test`, `cargo clippy`, `cargo fmt`, build, benchmark, or `scripts/metrics.ps1` run (read-only audit; parent owns gates/shared target; metrics script absent).
- No listening/ear tests: reverb DC/headroom, export tail cut, project-switch bleed, hi-res aliasing, zipper/steal clicks, denormal CPU are `Unknown` audibly/device-wise even where the mechanism is Verified.
- Third-party CLAP internal DSP, real-world `.clap` fixtures, and host-specific tail semantics; only the in-tree test plugins and the built-in kernels were read.
- Feature-gated backends `asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus` (CI compiles default features only); macOS/Windows-specific paths; device rates >192 kHz; live stream-rate changes without engine recreation.
- Loudness/LUFS: no implementation exists in this tree, so LUFS calibration, -inf/silence handling and true-peak metering cannot be checked; only peak metering was verified. The architecture-map references are stale.
- Audio-stretch and symphonia internals; only OverDAW's guards around them were read.
- Non-DSP UI/undo/recording/export behaviour (other agents' lenses) beyond the DSP state and parameter paths cited here.

### Appendix — inventory and numeric method

- 60 Rust source files, 47,419 lines total (`find … -name '*.rs' | xargs wc -l`); the table above lists every file and count.
- The numeric tables were produced with a scratch `python3` replica of the exact Rust recurrences (comb `store = out*(1−damp) + store*damp`, `buf = input + store*feedback`, allpass `delayed−input`, `WET_SCALE=3`, `INPUT_GAIN=0.015`) plus closed-form one-pole/RT60 arithmetic. They are arithmetic proofs, not listening measurements. The code remains the source of truth at the cited lines.

## Agent 07 — UI focus, shortcuts, DPI

- **Mode / scope:** independent UI deep-dive of `crates/daw-ui` (all 26 modules), plus UI-facing contracts in `daw-core`/`daw-engine`; focus ownership, shortcut dispatch/duplication, Escape and popup ordering, modal guards, small-window/DPI layout, CLAP parameter UI, and the 9dbdb8e follow-up claims. Read-only; no source/config changes.
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog scroll heights"; working tree dirty only with untracked audits/logs (`.opencode/`, root `DEEP_ANALYSIS-*`, `audit/`). `git status` showed no modified tracked source.
- **Commands run:** **none — see Not checked.** The brief forbade `cargo` (shared target) and destructive git. Egui 0.38 event/focus semantics were checked in the vendored registry source (`~/.cargo/registry/.../egui-0.38.0/src/{memory,context,interaction,response,widgets/slider_core}.rs`); no headless GUI run this pass.
- **Metrics:** not run — `scripts/metrics.ps1` referenced by the skill/architecture map is absent from this tree; inventory below from `find`/`wc`.

### Executive summary

Routing is still order-dependent rather than owned: there is no `route_escape`, no popup/modal gate for floating windows, and directional keys are both consumed by handlers and reinterpreted by egui's cardinal focus navigation. No P0 in this lens. **P1:** an in-progress take is invisible to every project-replacement/close/undo guard, so ordinary clicks, drops and even Save-mid-take discard the performance. The highest-value P2s are the arrow/focus double-act (timeline navigation skips clips; slider focus jumps to the editor), shortcuts firing behind Help/CLAP/Tempo/context menus, repeat-inclusive toggle chords (Space, Ctrl+Z, Ctrl+T, Ctrl+Shift+D), stale `EditorFocus::Mixer` after async loads, dead `Ctrl+Shift+D`, and the palette's invisible automation toggle. The 9dbdb8e dialog-height fixes are present; the top chrome/status budgets and fixed-height palette/Missing Media still need a 960×600 @150% pass. **Single most important fix:** one input dispatcher plus a live-session predicate in every project guard.

### Findings

#### P1 — Active recording is invisible to every project guard; a take is lost by ordinary clicks

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards only `is_dirty || gesture_in_progress`), `:325-340` (window-close guard same plus export), `:253` (`replace_project` sets `recording.session = None`), `:306-309` (Save clears `is_dirty`), `crates/daw-ui/src/main.rs:242-255` (`Drop` stops audio without finishing the take), `:881-936` (`perform_undo`/`perform_redo`/`jump_history` have no session check), `crates/daw-ui/src/recording.rs:32-48` (take RAM-only until finish), `:391-476` (finish path).
- **Confidence:** Verified — static trace of every replacement entry point and frame order. (Same class as prior synthesis P1-1/P1-2; still open at this HEAD.)
- **Reachable path:**
  1. Clean saved project → arm a track → Record (0- or 1-bar count-in) → play/let audio run → click the window **X**. `poll_file_jobs` sees `is_dirty == false`, does not cancel the close, and `Drop` discards `RecordSession`. No prompt.
  2. Dirty project + active take → File ▸ New/Open/Demo (or palette Open, Open Recent, dropped `.json`) → guard → **Save**. `finish_save` writes the pre-take project, sets `is_dirty = false` (`:307`), then applies the pending action; `replace_project` drops the session. The take is gone even though the user chose Save.
  3. Record → Ctrl+S (saves and marks clean) → File ▸ New: no prompt at all; the take dies.
  4. Record → Ctrl+Z / palette Undo / Edit ▸ History. Undo can remove the recorded track or change tempo under the live session; `finish_recording` then fails silently (`recording.rs:452-476`, audio `:690-698`, orphan WAV).
- **Impact:** Unrecoverable loss of a just-performed MIDI/audio take through the exact dialogs and shortcuts meant to protect unsaved work. Count-in can be cancelled safely, but an actual `Recording` phase has no discard/finish-on-replace policy.
- **Fix direction:** Add `recording.session.is_some()` to `request_project_action` and the close poll; treat CountIn as safely cancellable, but a `Recording` phase must prompt (Finish & keep / Discard / Cancel). Guard-Save must `finish_recording(true)` inside the normal `before = project.clone(); … history.record_snapshot(&before); update_dirty_state()` wrapper **before** saving/applying. Refuse undo/redo/history while a session exists (or finish first). Route the drop path through the same predicate. Test: clean + live session ⇒ New prompts and leaves the session intact; dirty + live session ⇒ Save keeps the take; X does not exit.

#### P2 — Arrow keys both edit and move egui focus; timeline navigation skips clips and slider focus jumps into the editor

- **Where:** `crates/daw-ui/src/timeline.rs:2879-2888` (arrow scan), `:2987-2997` (`request_focus(clip_widget_id(next))` after selecting the next clip); `crates/daw-ui/src/theme.rs:2148-2171` (custom slider consumes arrows but never sets a focus-lock filter); `crates/daw-ui/src/piano_roll.rs:891-900` (consumes arrows), `:2133-2148` (`gained_focus` collapses the selection to the newly focused note); `crates/daw-ui/src/main.rs:2663-2671` (`key_pressed_once` scans raw events and does not consume).
- **Confidence:** Verified by code plus egui 0.38 source. `Memory::begin_pass` derives `focus_direction` from raw arrow events before any widget consumes them (`memory/mod.rs:590-622`); `end_pass` moves focus in that direction (`:651-657`). Egui's built-in slider installs an arrow focus lock (`widgets/slider_core.rs:484-497`); grep `set_focus_lock_filter` in `daw-ui` = 0 hits.
- **Reachable path:**
  - Arrangement: three adjacent clips → select the first → **ArrowRight**. `navigate_clips` selects C2 and requests focus on it; `end_pass` then applies the same raw ArrowRight to the newly requested widget. If the next focusable to the right is C3, C3 gets focus and selects itself next frame, so one press lands on C3 rather than C2 (the same displacement can cross tracks for Up/Down). The requested clip therefore does not reliably survive its own focus request.
  - Keyboard-focus an inspector/mixer/CLAP slider (Tab/accesskit), press **ArrowRight**: the themed slider consumes and nudges once, then `end_pass` moves focus to the next focusable to the right. If that is a clip, the next frame changes the clip selection; the user's next arrow now edits the editor, not the slider.
  - Tab-focus a piano note, press **ArrowUp**: the note transposes; egui can then move focus to a neighbouring note, whose `gained_focus` clears the multi-selection (`piano_roll.rs:2139-2148`). Piano-roll arrows only leak when a note widget (or another focusable) owns focus; the timeline path leaks because it explicitly requests focus.
- **Impact:** Keyboard selection and keyboard parameter editing target the wrong clip/note/track; a following Delete edits the wrong item. The checklist invariant “arrows on a focused slider must not also move clip selection” holds only for by luck draw order, not ownership.
- **Fix direction:** One consume-based dispatcher: directional keys route to the focused editor/control first, and handlers either consume or are not consulted. Add `response.set_focus_lock_filter` with arrows excluded to `theme::Slider`, clip widgets (`timeline.rs:4255`) and note widgets (`piano_roll.rs:2133`); remove `request_focus` from `navigate_clips` (selection is already explicit), or set it after clearing the focus direction. Add tests: slider-focused + ArrowRight ⇒ value changes and selection unchanged; clip-focused + ArrowRight ⇒ exactly one clip moves.

#### P2 — Shortcuts fire behind floating windows, menus and popups; Escape has no innermost-first router

- **Where:** `crates/daw-ui/src/main.rs:1366-1372` (dialog temp = file workflows / audio settings / compact inspector only), `:1378` (keyboard runs before every panel/window), `:2495-2497` (audio settings, CLAP editor and Help draw after the editors), `:2513` (file workflows draw last); `crates/daw-ui/src/keyboard_input.rs:65-70` (Space consumed, Escape panics, non-consuming); `crates/daw-ui/src/main.rs:1230` (Help closes on raw `key_pressed(Escape)`); `crates/daw-ui/src/project_files.rs:540` (save guard `should_close` consumes the same Escape later); no handlers in `crates/daw-ui/src/audio_settings.rs:19` (window), `crates/daw-ui/src/project_files.rs:792` (Export), `:1027` (Missing Media), `crates/daw-ui/src/tempo_lane.rs:185` (Tempo Change), `crates/daw-ui/src/clap_ui.rs:555` (CLAP Parameters). No `any_popup_open`/menu check exists in the shortcut path.
- **Confidence:** Verified (frame order + egui `Modal::should_close` consuming Escape at `containers/modal.rs:151-156`).
- **Reachable path:**
  1. Select a clip → **F1** → **Delete**: the clip is deleted behind the Help window (Help is not in the dialog temp); **Space** starts playback behind it.
  2. Open a CLAP **Parameters…** window, click a parameter slider (no text focus) → **Delete**: selected notes/clips are deleted behind the window; **Escape** panics all notes and leaves the window open.
  3. Open **Tempo Change** (double-click a tempo point) → **Escape**: notes panic, window stays.
  4. Right-click a clip to open its context menu → **Delete**: the clip is deleted while the menu is still open.
  5. Hold a Computer-Keys note, press **F1**, then **Escape**: Help closes and the note is panicked. Inline renames are not a shield either: egui clears text focus at frame start on Escape, so `handle_keyboard_input` no longer sees `text_edit_focused()` and also panics (`memory/mod.rs:607-615`).
  6. Save-guard open → **F1** → **Escape**: Help (drawn earlier) closes and the guard (drawn later) consumes the same Escape, cancelling the pending New/Open prompt with one key. Audio Settings / Export / Missing Media ignore Escape entirely.
- **Impact:** Destructive edits happen while the user's attention is in a plug-in/help/tempo window; the universal “back out” key either does nothing to the innermost window or performs a second action. Modal prompts can be dismissed by closing an unrelated help window.
- **Fix direction:** A single frame-start `route_escape` and modal gate: popup/menu → top Modal (`should_close`) → inline rename → Help/CLAP/Tempo/Audio/Export/Missing Media → panic. Include `show_shortcuts`, `clap.editor_slot` and the tempo editor in the destructive-shortcut block set; gate editor shortcuts on no open popup and no focused control from another window. Make each consumer consume exactly one Escape. Test each sequence above.

#### P2 — Held toggle chords repeat: playback flickers, undo overshoots, tracks multiply

- **Where:** `crates/daw-ui/src/keyboard_input.rs:36` (Mixer Ctrl+T), `:48-65` (Ctrl+Shift+Z/Y/Z/S, Space); `crates/daw-ui/src/timeline.rs:406` (Ctrl+T), `:2636-2640` (Ctrl+Shift+D duplicate track); `crates/daw-ui/src/main.rs:1602` (F1). Contrast the repeat-proof helper `key_pressed_once` (`main.rs:2663-2671`, `repeat: false`) used by Delete.
- **Confidence:** Verified — egui 0.38 documents `consume_key`/`count_and_consume_key` as “Includes key-repeat events” (`input_state/mod.rs:702-750`); OS repeats therefore re-fire one action per repeat event.
- **Reachable path:** Click a clip → hold **Space** ~1 s: play/pause toggles repeatedly (final state depends on repeat parity). Hold **Ctrl+Z**: multiple undos. Hold **Ctrl+T** in Arrangement/Mixer: tracks append until `MAX_TRACKS`. Hold **Ctrl+Shift+D** with Timeline focus: duplicate after duplicate. Hold **F1**: Help flickers.
- **Impact:** Surprise track spam, undo overshoot, unusable Space-hold. Undo is recoverable via redo, but a subsequent edit makes the overshoot permanent.
- **Fix direction:** For toggles, match one `Event::Key { repeat: false }` and remove all matching events (repeat-proof consume); keep repeat-inclusive consumption only for arrows/palette navigation. Add held-Space/held-Ctrl+Z regression tests next to `held_delete_repeat_removes_only_one_clip` (`timeline.rs:4551`).

#### P2 — Global Space/Enter run before focused controls

- **Where:** `crates/daw-ui/src/keyboard_input.rs:65` (Space consumed), `crates/daw-ui/src/main.rs:1378` (input runs before the menu/toolbars/panels at `:1394`); `crates/daw-ui/src/timeline.rs:2710` (`Enter` opens the clip editor with non-consuming `key_pressed_once`). Egui activates a focused click-sense widget on Space/Enter via `input.key_pressed(Space|Enter)` (`context.rs:1775-1785`).
- **Confidence:** Verified mechanism (consumption order + egui source). Whether a given widget is focusable by Tab is standard.
- **Reachable path:** Tab to the Export/Audio/Arrange button or a dialog button → **Space**: playback toggles and the button does not activate (Space was consumed). **Enter** works. Conversely, with a clip selected and a toolbar button focused, **Enter** can both activate that button and open the clip editor (timeline's Enter is non-consuming). A focused context-menu item also never sees Space.
- **Impact:** Keyboard-only users must discover Enter-only activation; focused-control workflows feel broken, contrary to checklist 7's “focused control first”. Enter can double-act.
- **Fix direction:** If `ctx.memory.focused()` is a click-sense control, let Space/Enter reach it (and consume only once); return Space to transport only when the focused widget is an editor/clip/note. Consume Enter when the clip editor is opened.

#### P2 — `Ctrl+Shift+D` (“Duplicate track”) is dead outside Timeline focus

- **Where:** sole handler `crates/daw-ui/src/timeline.rs:2632-2644` (gated on `*editor_focus == EditorFocus::Timeline`); advertised at `crates/daw-ui/src/command_palette.rs:25`, `crates/daw-ui/src/mixer.rs:318`, `crates/daw-ui/src/timeline.rs:826`, `crates/daw-ui/src/main.rs:1135`. `crates/daw-ui/src/keyboard_input.rs:33-44` handles only Ctrl+T in Mixer; `clipboard::edit_shortcuts` uses `modifiers.command_only()` (`clipboard.rs:162`) so Ctrl+Shift+D is not duplicate-notes.
- **Confidence:** Verified (one handler; grep of all `Key::D` sites).
- **Reachable path:** Mixer tab → **Ctrl+Shift+D**: nothing. Arrangement tab, click a piano-roll note (focus PianoRoll) → **Ctrl+Shift+D**: nothing (Ctrl+D duplicates notes). The mixer strip menu still prints the shortcut next to Duplicate Track.
- **Impact:** Advertised command silently dead in two of three contexts; the menu text is wrong.
- **Fix direction:** Hoist duplicate-track to `keyboard_input.rs` with the same preconditions as timeline's Ctrl+T (any pane when not text editing), or remove the shortcut text until wired. Add a test that dispatches from Mixer and PianoRoll focus.

#### P2 — Stale `EditorFocus::Mixer` after async project/media replacement kills editor shortcuts

- **Where:** `crates/daw-ui/src/project_files.rs:232-264` (`replace_project` sets `bottom_tab = PianoRoll` but never `editor_focus`); `crates/daw-ui/src/media.rs:255-258` (audio import completion sets the tab only); rescue at `crates/daw-ui/src/main.rs:2006-2012` only runs when `previous_tab` (captured at `:1376`) differs from the current tab. Picker completion/drop/recovery happen at end of frame (`:2512-2513`); media import completes in `logic` before `ui`.
- **Confidence:** Verified (frame-order trace).
- **Reachable path:** Mixer tab → File ▸ Open… → pick a project (or drop a `.json`, or recover a snapshot) → Arrangement appears with neither pane focus dot lit. Delete/Ctrl+A/arrows/Ctrl+Shift+D do nothing until a clip or pane is clicked. Same after File ▸ Import Audio from the Mixer: completion switches to Arrange with focus still Mixer.
- **Impact:** Keyboard appears “eaten” on the most common project-open paths and after audio import.
- **Fix direction:** Set `editor_focus = EditorFocus::Timeline` (or PianoRoll when a clip is selected) inside `replace_project` and the media-import completion; remove reliance on the tab-change rescue for async paths. Test open-via-picker/drop/recovery and import-audio.

#### P2 — Palette “Toggle volume automation” flips an invisible lane (and can target the wrong track)

- **Where:** `crates/daw-ui/src/command_palette.rs:200-203` toggles `track.volume_automation.enabled` only. Revealing a lane requires `timeline.automation_view.insert(...)`, done by the header A button (`timeline.rs:1109`), track menu (`:859`) and CLAP automate button (`clap_ui.rs:703`); none is used here, and no status message is set. `active_track_mut()` falls back to the first non-frozen track when the selected track is frozen (`main.rs:521-535`).
- **Confidence:** Verified (absence).
- **Reachable path:** Ctrl+K → “Toggle volume automation” → Enter: nothing visibly changes when the lane is hidden (the normal case); undo history still records it (`command_palette.rs:207-210`). Select a frozen track first: the command silently toggles another track's automation.
- **Impact:** Command looks broken; invisible undo steps; edits the wrong track in a frozen-selection state.
- **Fix direction:** Use the selected track only, insert `AutoParam::Volume` into `automation_view`, switch to the Arrangement tab, and set a status message; mirror the A-button semantics.

#### P2 (Unknown — needs a display) — Top chrome/status budgets do not reflow at 960×600 @150% or the minimum window

- **Where:** `crates/daw-ui/src/main.rs:122-123` (min inner 800×480 points), `:1401` (`egui::MenuBar::new().ui` = non-wrapping `ui.horizontal`), `:1727-1755` (single-line search/reserve arithmetic with `right_reserve` 280/336/360), `:1757-1838` (right-to-left cluster: Audio, Export, keyboard, inspector, Arrange/Mixer, title, dirty dot); `crates/daw-ui/src/status_bar.rs:104-106` (message pill max = `available - 380`) and `:178-186` (fixed 240-point device label + DSP meter + optional input meter + selection summary).
- **Confidence:** Unknown — no GUI launched. Arithmetic makes overlap likely: at 960×600 physical @150% the content is ~640×400 points, while the menu row's fixed items plus the right cluster conservatively exceed 700 points; at 800×480 + 150% UI zoom it is ~533×320. The status row adds a 240-point label + 84-point DSP meter + up to 84-point input meter + selection summary to a 160-point-minimum message pill.
- **Reachable path:** OS scale 150% + resize to 960×600 physical (or View ▸ Zoom In to 150% at 800×480) → inspect the top-right Arrange/Mixer segmented control, Audio/Export pills, and a long status message with a selected clip/recording input meter.
- **Impact:** Overlapping/clipped chrome can hide or mis-hit the view switch, Audio, Export or the status dismiss/Locate buttons. (The 9dbdb8e changes did fix the dialog scroll heights and the status pill's child max-width; this is the residual row budget.)
- **Fix direction:** Collapse the right cluster into an overflow menu below a measured threshold, or use a wrapping/second row; compute the reserve from the actual measured widths rather than constants. Test with `OVERDAW_CAPTURE_SCALE=1.5`, `OVERDAW_CAPTURE_SIZE=960x600`, and at 800×480/150% zoom. Also convert the palette/Missing Media fixed heights (see P3).

#### P3 — Text-field and parameter polish: CLAP reset/filter, inspector Escape, built-in resets

- **Where:** CLAP parameter sliders are built without `.reset(...)` (`crates/daw-ui/src/clap_ui.rs:643-648`) even though `ClapParamInfo.default_value` is available (`daw-engine/src/clap_host.rs:1067`); built-in synth/filter rows use `theme::param`, which passes `reset: None` (`theme.rs:1790-1798`, `track_inspector.rs:508-532`, `:574-577`); the CLAP filter is a persistent `String` field (`clap_ui.rs:29`, `:572-579`) never cleared on close/Escape/instance change; the inspector track-name `TextEdit` is bound directly to `track.name` and commits on `lost_focus` with no Escape-cancel branch (`track_inspector.rs:151-168`), unlike every other rename.
- **Confidence:** Verified.
- **Reachable path:** Double-click a CLAP parameter: nothing resets. Double-click built-in Level/ADSR/Cutoff: nothing. Filter “cutoff” in one plug-in, close with X, open another: only “cutoff” parameters are shown (and the empty message says the plug-in has none). Inspector: type junk in the name, press Esc: junk is kept (and, per P2, all notes are panicked on the Escape frame).
- **Impact:** Checklist 7's “double-click param reset for built-ins and CLAP” is unmet; stale filters hide parameters; the only rename that cannot be cancelled is the inspector's.
- **Fix direction:** Add `.reset(p.default_value as f32)` to CLAP sliders and use `param_with_reset` for built-in synth/filter defaults. Clear `param_filter` when the editor opens/closes/changes instance and on Escape. Mirror the timeline/mixer draft + `cancel` pattern in the inspector.

#### P3 — Palette Ctrl+K re-press wipes the query and steals focus from text edits; shortcuts help is inaccurate

- **Where:** `crates/daw-ui/src/command_palette.rs:10-13` (`open()` resets query/selection) and `:51-55` (Ctrl+K consumed while open, not text-gated); `crates/daw-ui/src/main.rs:1602` (F1 not text- or dialog-gated); docs at `main.rs:1131-1165` (Q listed under “Editing (both editors)” but only exists in the piano roll `piano_roll.rs:950`; Ctrl+L/Ctrl+E are documented under Arrangement but `clipboard::edit_shortcuts` parses them in PianoRoll and `piano_roll.rs:940-955` ignores both); missing Alt+Up/Down, missing Ctrl+K; hardcoded “Ctrl+K” tooltip/tip on macOS (`main.rs:1751`, TIPS `:2845`).
- **Confidence:** Verified (code + absence).
- **Reachable path:** Ctrl+K, type “export”, Ctrl+K again: query is wiped, palette stays open. Click the inspector name/CLAP filter, press Ctrl+K: palette opens and the text edit loses focus. F1 while a save guard is open: Help opens over the prompt (and Escape then cancels the prompt, see P2). On macOS the shortcut help still says Ctrl+K.
- **Impact:** Focus is stolen from active edits; help teaches dead/misgrouped keys; platform labels are wrong.
- **Fix direction:** Toggle instead of reopen when the query is open; gate Ctrl+K/F1 on `!text_edit_focused` and no modal; fix the shortcut table and use `ctx.format_shortcut` for every label.

#### P3 (Unknown — needs a display) — Residual fixed heights: palette and Missing Media

- **Where:** `crates/daw-ui/src/command_palette.rs:96-97` (`ScrollArea::max_height(320)` fixed; modal ≈ heading + search + 320) and `crates/daw-ui/src/project_files.rs:1027-1036` (Missing Media window has no `max_height`; 300-point scroll). The 9dbdb8e viewport-based heights for Audio (`audio_settings.rs:25-29`), Export (`project_files.rs:797-801`) and Shortcuts (`main.rs:1197-1200`) are present and verified.
- **Confidence:** Unknown — needs the manual pass; at ~533×320 points (800×480 @150%) the palette content is taller than the viewport and Missing Media is ~330 points tall before the title bar.
- **Manual tests:** (1) 800×480 with View ▸ Zoom In to 150%, Ctrl+K: can the last command be reached and the modal moved/dismissed? (2) Same size/zoom, File ▸ Missing Media with ≥20 entries: is the scroll area's bottom reachable, and the close X? (3) 960×600 physical @150%: palette + status bar with a selected clip.
- **Fix direction:** Base both heights on `ctx.content_rect().height()` with a minimum that still fits the smallest supported viewport; give Missing Media a window `max_height` and a scroll that shrinks with it.

#### P3 — Audio & MIDI Settings keeps the old backend's input-device list

- **Where:** `crates/daw-ui/src/audio_settings.rs:112-116` (`inputs_listed` latch set once, never reset); `start_audio_device` refreshes only `available_devices`/outputs (`crates/daw-ui/src/main.rs:656-658`); Refresh updates inputs (`audio_settings.rs:86-93`) but a backend switch does not.
- **Confidence:** Verified (grep: declaration/init/set only).
- **Reachable path:** Open Audio & MIDI Settings → switch Backend → reopen/observe Input: the dropdown still lists the previous backend's devices; selecting one fails with a transient status. Restart required to fix.
- **Impact:** Backend honesty/UX; users cannot select a valid input after switching backends.
- **Fix direction:** Clear `inputs_listed` (and optionally `available_inputs`) whenever `start_audio_device` changes the host; refresh input devices alongside outputs.

#### P3 — Recovery prompt is not protected against OS file drops

- **Where:** `crates/daw-ui/src/project_files.rs:449-460` (`handle_dropped_files` refuses only when `pending_action.is_some()`), `:545-575` (recovery modal has no `should_close` and no drop guard), `:197-204` (clean startup ⇒ immediate Open).
- **Confidence:** Verified.
- **Reachable path:** Launch with a recovery snapshot → drag a `.json` project onto the window. The project is loaded/replaced behind the recovery modal; the prompt then offers Recover/Discard against the new context. No save prompt because the dropped project is clean.
- **Impact:** A modal that exists to protect unsaved work can have the current project changed underneath it; recovery context is lost/confused, though the previous snapshot itself is not deleted.
- **Fix direction:** Block drops while `recovery.previous.is_some()`, or queue the drop and apply it only after Recover/Discard.

#### P3 (Unknown — needs a display) — Third-party CLAP editors are never told the DPI scale

- **Where:** `crates/daw-engine/src/clap_host.rs:949-969` (`open_editor` creates/shows the GUI but never calls `gui.set_scale`); `:535-538` (`request_resize` is a no-op). The only `set_scale` implementation is a test mock at `:2311`.
- **Confidence:** Verified absence; visual impact Unknown (needs 125–150% display + a third-party editor).
- **Reachable path:** Load any external `.clap` with a floating editor on a 150% display → its window opens at the plug-in's default scale, typically 1.0 (tiny/clipped controls on a HiDPI screen).
- **Impact:** Third-party editor UI unusable at high DPI; first-party UI scales via egui.
- **Fix direction:** Call the CLAP GUI `set_scale(host_scale)` before `create/show` and re-apply on scale changes; implement `request_resize` or document it.

#### P3 — No discard-take gesture; Escape only panics notes

- **Where:** `crates/daw-ui/src/recording.rs:391-419` (`finish_recording(commit: bool)`), but every caller passes `true` (grep `finish_recording(`: only true at `main.rs:1285/1897/1905/2504`, `command_palette.rs:124/136`, `recording.rs:220`); `crates/daw-ui/src/keyboard_input.rs:68-70` maps Escape to `AllNotesOff`.
- **Confidence:** Verified (no `finish_recording(_, false)` caller).
- **Reachable path:** Record a take → press Escape: notes panic but recording continues; the only exit is Stop/Record (which commits) then Undo, or the P1 discard paths.
- **Impact:** No way to abort a bad take without creating a clip/undo step; Escape in count-in does nothing (Record/Stop cancels it).
- **Fix direction:** Escape during `Recording` should finish with `commit=false` after a confirmation/status, and during CountIn should send `CancelCountIn`. Keep “Release all notes” on a different chord or only when not recording.

#### P3 — Mixer strip row shifts when clip lights appear; compact track names are over-reserved

- **Where:** `crates/daw-ui/src/mixer.rs:157-190` (`if compact || any_clipped` adds the “Clear Clip Lights” row + 4 px, pushing every strip down/up as overloads latch/clear); `crates/daw-ui/src/timeline.rs:945-947` (compact header reserves 134 px for the controls row, leaving `inner_width - 134` for the name; at 800 px width the gutter is ~176 px, so ~24 px of name).
- **Confidence:** Verified geometry (display pass needed for feel).
- **Reachable path:** Play a loud project until the master/track clip latch lights, then click Clear Clip Lights: all mixer strips jump vertically. Alt+wheel the arrangement to the 40 px row height at the minimum window: track names truncate to one or two characters.
- **Impact:** Pointer targets move under the cursor during a clip event; compact rows cannot identify tracks.
- **Fix direction:** Reserve the clip-light row permanently (or overlay it) and measure the compact name width against the actual controls; consider a two-line name or larger minimum gutter.

### Checklist 7 coverage

| Item | Verdict | Evidence |
| --- | --- | --- |
| Shortcuts to focused editor, not another pane | Partial | Exclusive `EditorFocus` prevents two-pane Delete; but stale Mixer focus (P2) and no focused-control gating (P2) break the full invariant. |
| Opening a clip focuses Piano Roll | OK | `main.rs:2075-2077` sets `EditorFocus::PianoRoll` and stops text input; `piano_roll.rs:382` heading click too. |
| New/Open/Demo reset stale Mixer focus | **Fails** for async paths | P2; menu/palette same-frame rescue works, picker/drop/recovery/media import do not. |
| Arrows on focused slider must not move clip selection | **Fails** | P2; no focus-lock filter on `theme::Slider`; `end_pass` moves focus, next arrow drives editor; raw scans/non-consuming handlers. |
| Text fields swallow shortcuts | Mostly OK, with exceptions | `keyboard_input.rs:10-17`, timeline `:2632-2634`, piano `:875-877` gate on `text_edit_focused`; exceptions: Ctrl+K/F1, Escape after egui clears focus (P2/P3). |
| Escape order innermost-first | **Fails** | P2; no `route_escape`; Help closes and guard cancels on one Esc; CLAP/Tempo ignore; context menus don't consume first. |
| Search filters clear on Escape as on close | Partial | Palette query clears on close; CLAP filter persists (P3). |
| Hover-only controls do not shift neighbours | OK for R/In/M/S/A | Reserved in `timeline.rs:1018-1112`; the hover-only delete ✕ (`:992-1015`) sits in its own right-to-left slot (a display check of long names is still advisable). |
| Floating dialogs scroll/reachable at 960×600/150% | Partial/Unknown | 9dbdb8e fixed Audio/Export/Shortcuts; palette/Missing Media/top bar/status remain (P2/P3). |
| Material 3 via shared `theme.rs` | OK (functional) | `theme::install` + shared widgets; `workspace_focus` is uncalled (`theme.rs:1894-1904`) but the heading dot still communicates focus; no per-widget functional break found. |
| Double-click param reset built-in + CLAP | **Fails** | P3; CLAP sliders and `theme::param` synth/filter rows have no reset; mixer/inspector faders/sends/transport do. |
| Every advertised command wired | **Fails** | `Ctrl+Shift+D` dead outside Timeline; palette automation unseen; docs list Q/Ctrl+L/E where dead. |
| Modal correctness (unsaved/recovery/overwrite) | **Fails for recording**, otherwise OK | Save guard cannot be bypassed by palette/keys/close/drop; recovery modal has no backdrop/Escape bypass; but both omit a live take (P1), and drops can replace a project behind the recovery modal (P3). |

### Checked OK (non-findings worth knowing)

- **Exclusive selection/focus enum:** `EditorFocus` prevents cross-pane Delete; clip/note focus selection is exclusive; Delete is repeat-proof (`timeline.rs:2659`, `piano_roll.rs:938`, test `timeline.rs:4551`).
- **Palette command set:** all 30 `COMMANDS` entries have match arms; record/stop commands go through `toggle_play_or_finish_recording`/`finish_recording`, so palette transport during a take does not bypass it.
- **Save guard:** window X is cancelled and routed to the prompt (`project_files.rs:325-340`); palette and editor keys are blocked (`:62-73`, `main.rs:1366-1372`); drops are refused while `pending_action` is set (`:456-458`); Escape/backdrop cancel safely.
- **Recovery modal:** no `should_close`, so backdrop/Escape cannot dismiss it without Recover/Discard; `blocks_editor_keys` covers it. (Drops are the exception, P3.)
- **Clip-open focus:** double-click/Enter sets PianoRoll and stops text input; tab changes via menu/palette are rescued in the same frame.
- **Track headers:** R/In/M/S/A have reserved width in normal and compact rows; return tracks pad the missing R/In slots (`timeline.rs:1034-1091`).
- **Dialog scroll fixes from 9dbdb8e:** Audio (`audio_settings.rs:25-29`), Export (`project_files.rs:797-801`) and Shortcuts (`main.rs:1197-1200`) now use viewport height; status pill max-width is set on the frame child and the device label has a fixed 240-point budget (`status_bar.rs:99-106`, `:178-186`). Fader label gap widened (`mixer.rs:1214`).
- **Palette keyboard operability:** arrow/Enter selection, `scroll_to_me`, Escape close via `Modal::should_close`, accesskit labels; the palette cannot open over save/export/missing-media/picker dialogs.
- **Accessibility basics:** clips/notes are focusable accesskit widgets with Click actions; sliders expose `WidgetInfo::slider`; transport record button width is pinned and tested at minimum width (`transport.rs:1081`).

### Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Not checked (other lens) | Read for UI contracts only; no audio/device run. |
| Timing & tempo | Not checked (other lens) | Not exercised in this pass. |
| CLAP & built-in plugins / PDC | At risk (UI surface) | CLAP Parameters window is not a dialog for shortcuts (P2), no reset/DPI scale (P3); hosting/PDC itself not re-audited. |
| Recording, export & file safety | **At risk** | Live take invisible to guards (P1); no discard gesture (P3); export/save dialogs otherwise correctly gated. |
| Persistence & formats | Not checked (other lens) | UI open/save plumbing read; model sanitization not re-audited. |
| DSP correctness | Not checked (other lens) | Not in scope. |
| UI focus, shortcuts & DPI | **At risk** | Arrow/focus double-act, no Escape/popup router, repeat chords, stale focus, dead Ctrl+Shift+D, layout budgets. |
| Undo / clipboard / automation | At risk (UI surface) | Undo during recording (P1), invisible automation toggle (P2); full history audit belongs to lens 08. |
| Perf & scalability | Not checked | Repaint/alloc rates noted below but not profiled. |
| Tests & CI | Not checked | No cargo/test run by this agent; UI has tests for Delete repeat, accesskit, export dialog and focus retention, but none for the P2 key-routing cases. |

### Prior audit re-verification (UI items only)

The two root `DEEP_ANALYSIS-2026-12-08*.md` files audit `f8258ab` (36+ commits ahead); their looped-clip, Note FX, Sampler/EQ/Limiter, groups, sidechain, touch/latch and stem items are **Obsolete here — features absent**, not “Done”. `AUDIT_FINDINGS.md` is absent from this tree.

| Prior UI claim (audit/2026-12-08/07 and 10-agent synthesis) | Verdict at 9dbdb8e | Current evidence |
| --- | --- | --- |
| Held Space/Ctrl chords repeat | **Still open** | P2; `keyboard_input.rs:36,48-65`, `timeline.rs:406,2636`, `main.rs:1602`; egui `consume_key` includes repeats. |
| Recording/project-replacement guard blind to a take | **Still open (worse: Save-mid-take clears dirty)** | P1; `project_files.rs:198,253,307,328`; `main.rs:881-936`; no guard in `Drop`. |
| Arrow ownership/focused-slider one-step | **Still open, refined** | P2; timeline `request_focus` + egui `end_pass` skip; no focus-lock filters. |
| Escape has no router / dialogs ignore it | **Still open** | P2; `keyboard_input.rs:68`, `main.rs:1230`, missing handlers; no `route_escape`. |
| `Ctrl+Shift+D` dead outside Timeline | **Still open** | P2; sole handler `timeline.rs:2632-2644`. |
| Stale `EditorFocus::Mixer` after picker/drop/recovery | **Still open** | P2; `replace_project` line 263, media 257, rescue 2006. |
| Space hijacks focused-button activation | **Still open** | P2; Space consumed before widgets. |
| Palette “Toggle volume automation” invisible | **Still open** | P2; `command_palette.rs:200`. |
| CLAP Parameters window not in editor-key block list | **Still open** | P2; `clap_ui.rs:555`, dialog temp 1366 excludes `editor_slot`. |
| CLAP param filter persists / no double-click reset | **Still open** | P3; `clap_ui.rs:572`, `:643`; inspector/built-in resets also partial. |
| Inspector rename commits on Escape | **Still open** | P3; `track_inspector.rs:151-168`. |
| Ctrl+K re-press wipes query / steals text focus | **Still open** | P3; `command_palette.rs:10-13,51-55`; F1 line 1602. |
| Shortcut help documents dead/misgrouped keys | **Still open** | P3; `main.rs:1164` Q, Ctrl+L/E parsed-ignored (`piano_roll.rs:940-955`), missing Alt+Up/Down/Ctrl+K. |
| Small-window dialog heights | **Partially Done** | Done: Audio/Export/Shortcuts viewport-based (`audio_settings.rs:25-29`, `project_files.rs:797-801`, `main.rs:1197-1200`). Still open: palette 320 (`command_palette.rs:96-97`), Missing Media 300/no max (`project_files.rs:1027-1036`), top/status budgets (P2/P3). |
| Status pill width containment | **Done** | `status_bar.rs:99-106` child max-width; device label fixed at `:178-186`; residual whole-row budget remains P2. |
| Drag release outside window / Alt+Tab note hang | **Unknown/unverified** | No display run; code unchanged (`timeline.rs:2032`, `recording.rs:807-829`). |
| Idle 100 ms repaint / `poll_recording` Vec per frame | **Still open (P3)** | `main.rs:1348-1359`; `recording.rs:729`; not measured. |
| Piano roll refits row height on window resize | **Still open (P3)** | `piano_roll.rs:692-705`. |
| Keyboard-only track delete/move, automation points | **Still open (P3)** | No keyboard opener in `timeline.rs:883-891`/`:992`; automation is pointer-only. |
| Synthesis cross-lens P1-4: clip-process freeze panic | **Still open** | `clip_process.rs:199-214` `expect` after `audio_clip` passes on a frozen track; `track_render.rs:73-109` does not block freeze during `clip_process`. Verified static; not counted as a UI-lens finding. |
| Synthesis cross-lens P2-12: native CLAP editor scale | **Still open** | P3; `clap_host.rs:950-969`, `:535`. |
| Regressed items | **None found** | Same HEAD as the prior UI audit; substantive items remain open, none newly broken here. |

### Recommended sequence

1. **Recording guards (P1):** one predicate family in `request_project_action`, the close poll, `perform_undo/redo/jump_history`; Guard-Save finishes the take with normal snapshot/dirty bookkeeping; CountIn cancellable; test clean/dirty/save-mid-take/X.
2. **One input dispatcher (arrow/focus, Escape routing, repeat chords, Space/Enter):** consume-based routing for arrows/Space/Enter; repeat:false for toggles; focus-lock filters on sliders/clips/notes; remove `request_focus` from arrow navigation; `route_escape` (popup → modal → rename → floating window → panic) and include Help/CLAP/Tempo in the destructive-shortcut block. This fixes the largest class with one refactor and enables reliable tests.
3. **Focus lifecycle + advertised commands (stale focus, Ctrl+Shift+D, palette automation):** set `editor_focus` in `replace_project`/media import; hoist Ctrl+Shift+D; make palette automation reveal its lane; test each from Mixer/PianoRoll/Arrange.
4. **Text/parameter polish (CLAP reset/filter, inspector cancel, Ctrl+K/help):** CLAP `.reset(default)` and filter clearing; inspector cancel; built-in param resets; correct the shortcut table and Ctrl+K behavior.
5. **Small-window/DPI (top chrome, residual dialog heights, native CLAP scale):** replace fixed top/status/palette/Missing Media budgets with measured/reflowed layouts; capture at 960×600@150% and 800×480@150%; pass `set_scale` to native CLAP editors.
6. **Manual/ear checks** after the above: drag release outside, Alt+Tab note release, screen-reader pass, long-name hover delete, mixer clip-light row feel.

### Files read

All 60 `.rs` files were opened. Depth is stated honestly: “full” means line-read in chunks (tests may be skimmed); “targeted” means the module was read around the UI-facing handlers/contracts plus grep for all references, not every paint helper line. No file is omitted.

**daw-ui (26):** `main.rs` 3024 full · `timeline.rs` 5650 targeted (toolbar 340-520, headers 700-1459, ruler 2215-2284, shortcut/rename 2600-2886, navigate/zoom 2860-3059, clip registration/menu 4230-4329, test inventory 4450+) · `piano_roll.rs` 3441 targeted (toolbar 270-470, grid/interactions 660-1205, zoom/actions 1207-1316, note paint/focus 2100-2179, test inventory 2827+) · `theme.rs` 2835 targeted (search 900-1019, param/reset 1735-1845, focus widgets 1880-1905, Slider 1973-2220, test inventory 2635+) · `mixer.rs` 1682 targeted (strip 109-1088, sliders/fader 1091-1209, test inventory 1586+) · `transport.rs` 1212 targeted (record 220-400, master 690-790, test inventory 1080+) · `project_files.rs` 1264 full · `recording.rs` 986 targeted (state 1-260, start/finish 280-476, input 482-568, take write 610-721, poll/panic 723-839, helper/test inventory 839-935) · `clap_ui.rs` 813 full · `track_inspector.rs` 674 targeted (1-659; tail/tests) · `keyboard_input.rs` 339 full · `clipboard.rs` 542 targeted (120-349; opening/test tail) · `command_palette.rs` 242 full · `tempo_lane.rs` 265 full · `status_bar.rs` 367 full · `audio_settings.rs` 254 full · `app_settings.rs` 167 full · `capture.rs` 120 full · `clip_edit.rs` 251 full · `clip_process.rs` 303 full · `engine_commands.rs` 212 full · `media.rs` 310 full · `midi_input.rs` 65 full · `plugin_worker.rs` 231 full · `clap_sync.rs` 308 full · `track_render.rs` 368 full.

**daw-core (10):** `model.rs` 3166 full (1-2166 + tests inventory) · `command.rs` 818 full · `time.rs` 568 full · `tempo.rs` 471 full · `history.rs` 457 full · `midi.rs` 407 full · `shared.rs` 116 full · `intervals.rs` 87 full · `file_io.rs` 76 full · `lib.rs` 43 full.

**daw-engine (14):** `graph.rs` 3287 targeted (channels 1-120, mixer/AudioEngine 778-1027, command/MIDI drains 1140-1519; tests inventory) · `clap_host.rs` 3028 targeted (host handlers 445-680, instance/UI 684-1123, node params 1116-1305, rack commands 1714+; tests inventory) · `sequencer.rs` 1278 full (1-595 + tests inventory) · `export.rs` 1094 full (1-572 + tests inventory) · `audio_file.rs` 700 full (1-524 + tests inventory) · `synth.rs` 646 full (1-527 + tests inventory) · `fx.rs` 816 full (1-565 + tests inventory) · `audio_input.rs` 483 full (1-338 + tests inventory) · `audio_edit.rs` 447 full (1-255 + tests inventory) · `midi_in.rs` 364 full · `metronome.rs` 359 full · `host.rs` 288 full · `tempo_clip.rs` 184 full · `lib.rs` 45 full.

**daw-plugins (9):** `framework.rs` 600 full · `lib.rs` 396 full · `drums.rs` 357 full · `keys.rs` 234 full · `reverb.rs` 172 full · `dsp.rs` 164 full · `delay.rs` 118 full · `compressor.rs` 112 full · `chorus.rs` 107 full.
**overdaw-clap (1):** `lib.rs` 6 full.

**Manifests/build/docs:** root `Cargo.toml` 36; `crates/{daw-core,daw-engine,daw-ui,daw-plugins,overdaw-clap}/Cargo.toml` 12/31/25/13/14; `.github/workflows/ci.yml` 32; `scripts/build-overdaw-clap.ps1` 15, `.sh` 15, `scripts/install-free-clap-plugins.ps1` 141; `plugins/README.md` 2618 bytes, `plugins/free-clap-plugins.json` 205; skill refs `architecture-map.md` 70, `checklists.md` 196, `report-template.md` 74; root `DEEP_ANALYSIS-2026-12-08.md` 347, `-codex.md` 299, `-synthesis.md` 215. `Cargo.lock`, fonts/assets and `.ttf` glyph contents were not semantically audited.

### Not checked

- **No GUI, no cargo, no tests run by this agent.** All findings are static code/egui-source traces; the parent owns fmt/clippy/test gates. No headless egui replica was run this pass.
- **DPI/visual pass:** exact 960×600/125–150% overlap, top-bar hit targets, status-bar collision, palette/Missing Media reachability, hover paint, long track names and focus rings are marked Unknown/Likely with explicit manual tests.
- **Input/device pass:** real OS key-repeat rate, drag release outside the window, Alt+Tab held-note release, native CLAP editor DPI/scale, screen-reader (accesskit) announcements, and audio monitoring are not exercised.
- **Cross-lens:** engine/CLAP/PDC, persistence, undo internals, DSP and performance were only read as far as UI contracts require; the clip-process freeze panic and native CLAP scale are re-verified only statically. Feature-gated backends (`jack/asio/pipewire/realtime*`) and macOS/Windows builds were not compiled.
- `scripts/metrics.ps1` (referenced by the skill/architecture map) is **absent** in this tree, so no metrics run; `Cargo.lock` structure, font binaries and third-party plug-in binaries not inspected. Root prior audits target `f8258ab`; their absent-feature items are marked Obsolete rather than re-tested.

### Appendix — metrics

Not run. Repository inventory from `find`/`wc`: 60 `.rs` files, 47,419 lines (workspace source; 87 files / ~49k lines including tests/docs per prior synthesis). Largest: `timeline.rs` 5650, `piano_roll.rs` 3441, `graph.rs` 3287, `model.rs` 3166, `clap_host.rs` 3028, `main.rs` 3024, `theme.rs` 2835, `mixer.rs` 1682, `sequencer.rs` 1278, `project_files.rs` 1264, `transport.rs` 1212.

## Agent 08 — Undo, clipboard, automation

- **Mode / scope:** `full` for checklist 8, read-only; independently re-verifies this lens at
  `9dbdb8e`. Every mutating path in `daw-ui` and every mutating `daw-core::Project`/`Track`
  method was cross-checked against a history call and an engine-refresh call.
- **Tree:** `9dbdb8e` “Review fixes: contain status pill width, viewport-based dialog scroll
  heights”, branch `polish/m3-ui-followups`. `git status` dirty only with pre-existing
  untracked `.opencode/`, `audit/`, and several untracked `DEEP_ANALYSIS-2026-12-08*.md`
  files. No tracked file was modified.
- **Commands run:** none. This agent was barred from `cargo` (shared target) and ran no
  build/test gate. Prior parent runs at this HEAD: `cargo fmt --check` pass, clippy
  `-D warnings` pass, `cargo test --workspace` 215 passed / 1 ignored (daw-core 56,
  daw-engine 80, daw-plugins 12, daw-ui 67). Those are inherited claims, not re-run here.
- **Metrics:** no `metrics.ps1` run (Windows-oriented). Line inventory below was produced
  with `find`/`wc -l`; 60 `.rs` files, 47,419 lines.

### Executive summary

The history *core* is sound: full-project CoW snapshots, normalized transport, gesture
coalescing, 100-entry cap, redo clearing on new recorded edits, and a genuinely complete
engine re-sync on undo (tracks, routing, tempo, loop, master FX, sequence/automation,
audio schedule, CLAP mounts/state, armed/frozen state). The defects are at the seams:
**recording is invisible to history and to the project guards**, and any full re-sync during
a take re-enables the project loop and destroys the take’s timing; **CLAP state and
automation are only partially represented in history**, so stateless plug-ins and native-GUI
edits make undo lie; **key-repeat and typed field editing fragment/evict history**; and
**crafted clipboard data can corrupt a clip with no undo step**. Real-time engine restore and
CLAP param-cache invalidation are otherwise thorough.

Top risks: (1) full re-sync during recording re-enables looping (P1), and undo/redo is
unguarded during a take and can delete/freeze its target (P1, data loss); (2) stateless CLAP
param undo is a silent no-op and native-GUI edits bypass history entirely (P1); (3)
held keys / crafted clipboard text can flood or corrupt history (P1). **Single most important
next fix:** make `recording.session.is_some()` a first-class guard in
`request_project_action`, the close poll, and `perform_undo/perform_redo/jump_history`, and
force the engine loop off (and the project loop state preserved but overridden) for the
session’s duration.

### Mutation-site inventory (checklist 8)

`H` = recorded through `UndoHistory` (frame capture or a manual `record_snapshot`); `E` =
undo re-applies engine-visible state through `sync_project_to_engine`. All rows were read at
the cited site.

| # | Mutation | Site | H | E / notes |
|---|----------|------|---|-----------|
| 1 | Frame-capture commit (`begin/end_gesture`, discrete gate) | `main.rs:1383-1389,2481-2493,2734-2767` | yes | pre-edit clone skipped on hover; release-frame double-record suppressed |
| 2 | Manual out-of-frame snapshots | `media.rs:228-288`, `clip_process.rs:185-225`, `track_render.rs:188-263`, `recording.rs:219-223`, `project_files.rs:761-765`, `clap_ui.rs:677-731`, `command_palette.rs:122-212`, `keyboard_input.rs:38`, `main.rs:1284-1288,2503-2507` | yes | each records its own before/after |
| 3 | Timeline new clip / toolbar Clip | `timeline.rs:444-451,1372-1382` | yes discrete | `sequence_dirty` |
| 4 | Clip move (single/group), trim, fades | `timeline.rs:2032-2056,2082-2113,2117-2165` | yes gesture / release | applied on release except fades |
| 5 | Clip delete/cut/paste/duplicate/split/join | `timeline.rs:3124-3215`; `clipboard.rs:192-239,255-268` | yes discrete | fresh IDs; group selection |
| 6 | Clip rename / track rename / marker rename | `timeline.rs:952-970,2786-2791,2807-2865` | yes discrete | `frame_before` forced while renaming |
| 7 | Clip follow-tempo / process-audio request | `timeline.rs:3218-3240` | yes discrete / manual job | job result separately snapshotted |
| 8 | Loop selection, loop edges, loop fields, loop enable | `timeline.rs:2360-2418,3167-3181`; `transport.rs:447-453,665-702` | yes | Ctrl+L and ruler paths are **not** recording-guarded (P1-1) |
| 9 | Markers add/delete/drag | `timeline.rs:2301-2317,2419-2428` | yes | |
| 10 | Tempo lane add/move/delete/edit dialog | `tempo_lane.rs:159-216,220-237`; `timeline.rs:2198-2212` | yes on release/Apply | retimes audio in same step |
| 11 | Base BPM, tap tempo, time signature | `transport.rs:528-544,554-565,658-664`; `main.rs:1879-1883` | yes (tap = per tap) | retime in same frame |
| 12 | Track add/duplicate/delete/move | `main.rs:723-751,2126-2164,2700-2715`; `timeline.rs:1121-1149,3500-3513`; `mixer.rs:806-858` | yes | delete refused for recording target |
| 13 | Return add | `main.rs:755-793`; callers `mixer.rs:820-835`, palette | yes | full sync (P1-1 trigger) |
| 14 | Arm / monitor / mute / solo / color | timeline headers, mixer strips, inspector; `recording.rs:833-848` | yes for explicit controls | record-start auto-arm is the exception (P2-6) |
| 15 | Mixer vol/pan/filter/sends, master vol/delay/reverb | `mixer.rs:421-740,916-1073` | yes gesture/discrete | commands sent; undo full sync |
| 16 | Inspector rename/color/arm/monitor/vol/pan/synth/filter/sends/CLAP picker | `track_inspector.rs:122-668` | yes via `synth_gesture/synth_discrete` | text-focus treated as one gesture |
| 17 | CLAP rack add/replace/remove/move/bypass | `clap_ui.rs:127-473` | yes via inspector return + frame discrete | replaces can use a stale blob (P1-3) |
| 18 | CLAP editor param/bypass/automate-lane | `clap_ui.rs:563-746` | yes manual / gesture | press-only phantom step; keyboard repeats re-record |
| 19 | Native plug-in GUI state/param change | `clap_sync.rs:45-119,122-165` | **no** | silent blob capture (P1-3) |
| 20 | Audio clip gain/delete, clip create | `main.rs:2233-2323,2348-2370` | yes | |
| 21 | Audio import / relink | `media.rs:147-162,220-293` | yes manual poll | target re-validated |
| 22 | MIDI import | `project_files.rs:757-781` | yes manual | rolls back on zero tracks |
| 23 | Freeze / bounce / unfreeze | `track_render.rs:73-263` | yes manual poll | full sync; unfreeze trigger is undoable |
| 24 | Clip reverse/normalize/pitch | `clip_process.rs:119-235` | yes manual poll | only clip equality guard (P2-4) |
| 25 | Recording start (auto-arm/disarm) | `recording.rs:284-389` | **no** | direct `armed` writes; no dirty flag (P2-6) |
| 26 | Recording finish (MIDI/audio) | `recording.rs:391-477,617-721`; callers `main.rs:1284-1288,1895-1912,2503-2507`; palette | yes when it succeeds | failure path silent (P1-2) |
| 27 | Piano create/draw/move/resize/erase/velocity | `piano_roll.rs:1578-1920,2382-2530` | yes gesture/click | one step per gesture |
| 28 | Piano quantize/legato/humanize/transpose/clear | `piano_roll.rs:526-633,1310-1388` | yes discrete if changed | |
| 29 | Piano copy/cut/paste/duplicate/delete | `piano_roll.rs:1293-1472` | yes | paste early-return loses flags (P1-8) |
| 30 | Piano note-editor fields / arrow nudge | `piano_roll.rs:1049-1204,891-936` | yes per change / **per key-repeat** | P1-4 |
| 31 | Project name/title | `main.rs:1656-1675` | yes discrete | label “Edit Project” (P3-5) |
| 32 | New/Open/Demo/Recover/Close | `project_files.rs:197-265,502-614` | history cleared by design | **clears a live session** (P1-2) |
| 33 | Save / Save As | `project_files.rs:267-323` | not an edit | captures CLAP blobs; clears gesture flag (P2-5) |
| 34 | Undo / redo / history jump | `main.rs:881-936`; status bar; palette; keyboard | — | no session guard (P1-1); redo lacks pre-snapshot (P1-3) |
| 35 | Device restart | `main.rs:615-689` | runtime only | snapshots CLAP state; finishes take |

Rows 8 (recording loop), 19 (silent CLAP), 25 (auto-arm), 33 (save-mid-gesture) are the only
mutating paths that bypass or corrupt history/guards. Everything else is history-backed and
re-synced on undo.

### Findings

#### P1-1 — Any full project re-sync during a take re-enables the saved loop and ruins the recording

- **Where:** `crates/daw-ui/src/recording.rs:349` (start sends `SetLoopEnabled(false)` to the
  engine only; `project.transport.loop_region.enabled` is left true),
  `crates/daw-ui/src/main.rs:846-852` (`sync_project_to_engine` always re-sends
  `SetLoopEnabled(self.project.transport.loop_region.enabled)` and the range),
  `crates/daw-ui/src/main.rs:881-936` (undo/redo/jump call it),
  `crates/daw-ui/src/main.rs:723-793` (duplicate track / add return call it),
  `crates/daw-ui/src/project_files.rs:757-768` (MIDI import calls it),
  `crates/daw-ui/src/track_render.rs:262` (freeze/bounce poll calls it),
  `crates/daw-ui/src/command_palette.rs:207-210` (palette add track/marker/clip calls it).
  Also reachable directly via `timeline.rs:3167-3181` (Ctrl+L) and `piano_roll.rs:1962-1971`
  (piano ruler), where `out.loop_changed` re-sends the enabled loop while recording
  (`main.rs:2085-2092,2421-2429`).
- **Confidence:** Verified mechanism (command sequence); audible/user impact Likely (needs a
  live take). `start_recording` never mutates the project’s loop flag, and no sync path knows
  about the session.
- **Reachable path:** Project with loop on (the demo default) → Record → press Ctrl+Z (or
  duplicate a track, add a return, palette “Add track”, import MIDI, freeze another track).
  The engine loops; the project still reports loop enabled, so every later full sync repeats
  it.
- **Impact:** `heard_tick` (`recording.rs:922-934`) extrapolates the wrapped telemetry
  playhead with no loop handling. MIDI notes captured after a wrap get
  `rel = now_tick.saturating_sub(start_tick) == 0` (`recording.rs:250-258,273-280`); the
  finish path clamps `end_tick` to `start_tick` (`:424-425`), so post-wrap notes cluster at
  the take start with minimum durations and the committed clip can be shorter than the
  performance. An audio take is recorded continuously against looping playback and is placed
  at the take start with its wall-clock length, so it no longer aligns with the music. The
  take is not written into history as lost, but its timing is destroyed.
- **Fix direction:** Preserve the project’s loop flag but make the session authoritative:
  set `loop_region.enabled=false` in the model at recording start **without** a history step
  (restore at finish), or make `sync_project_to_engine` emit `SetLoopEnabled(false)` whenever
  `recording.session.is_some()` and re-enable only in `finish_recording`. Guard Ctrl+L and
  ruler/shift-drag loop edits while a session is live. Prove with a UI test that starts a
  fake session, calls `sync_project_to_engine`/`perform_undo`, and asserts the queued loop
  command is `false`; plus a headless sequencer/recording test that a wrap does not map notes
  to tick 0.

#### P1-2 — Undo/redo/history-jump during a live recording is unguarded; the take can be silently lost

- **Where:** `crates/daw-ui/src/main.rs:881-936` (`perform_undo`, `perform_redo`,
  `jump_history` have no `recording.session` check; only seek is guarded at
  `main.rs:2167` and `piano_roll.rs:2416`). Loss paths: `recording.rs:392` consumes the
  session with `take()`, `:452-476` returns `false` with no status when
  `add_clip` fails (target deleted/frozen), `:673-698` writes the WAV **before**
  `add_audio_clip` and returns `false` with no status when the target rejects it (orphan
  WAV). `perform_undo` also calls `release_all_live_inputs` (`main.rs:887`), which clears
  `qwerty_held`/`mouse_held_note` without recording the matching `record_note_off`.
- **Confidence:** Verified code path; the final take loss requires the undo target to be
  absent/frozen at Stop (e.g. undo an “add track”, or undo an “unfreeze” to freeze the
  recording track).
- **Reachable path:** Record a MIDI or audio take → Ctrl+Z (or Edit ▸ History → an older
  state) while it is recording → Stop/Space. Undoing an added track removes the target;
  undoing an unfreeze restores `frozen`; both make `add_clip`/`add_audio_clip` return `None`.
- **Impact:** MIDI notes are dropped silently; audio leaves an orphan WAV on disk and no
  clip or message. Undoing an unrelated edit changes the tempo map under the session, so
  later note timestamps are computed against a different map. This is the only silent
  take-loss chain reachable by an ordinary keyboard shortcut.
- **Fix direction:** Refuse `perform_undo/redo/jump_history` while `session.is_some()` with a
  status (mirror the seek/delete guards), or finish the take first through the existing
  `main.rs:1282-1294` wrapper. Always surface `add_clip`/`add_audio_clip` failures in the
  finish paths. Prove with a test: fake session + one history entry + `perform_undo` →
  session and project unchanged, status set; and a finish test with a deleted target
  asserting an error status (and no orphan committed silently).

#### P1-3 — Project guards and window close are blind to a live take; a clean take is discarded without a prompt

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards
  only `is_dirty || gesture_in_progress`), `:325-340` (close poll: same plus export),
  `:253` (`replace_project` sets `recording.session = None`), `:275-323`
  (`finish_save` never finishes the take and sets `gesture_in_progress = false`), and
  `crates/daw-ui/src/main.rs:242-256` (`Drop` clears recovery when clean). Record-start
  auto-arm (`recording.rs:288-329`) does not mark the project dirty.
- **Confidence:** Verified.
- **Reachable path:** Clean saved project → Record (audio/MIDI/count-in) → File ▸ New /
  Open / Demo, palette Open, drop a `.json`, window X, or Ctrl+S then any of those. On a
  dirty project the guard appears, but its **Save** saves the pre-take project and then
  applies the action, discarding the session anyway.
- **Impact:** Unrecoverable loss of a just-performed take via the exact dialogs meant to
  protect unsaved work; no status. The take is RAM-only until Stop
  (`recording.rs:40-48,662-680`), so crash/close loses it too.
- **Fix direction:** Add `recording.session.is_some()` to both guard predicates; guard-Save
  must `finish_recording(true)` first through a history-snapshot wrapper; Discard must
  explicitly `finish_recording(false)`. Prove: clean project + fake session → New/Close
  prompts and Cancel leaves it intact; guard-Save writes a project containing the take.

#### P1-4 — Held keys flood/evict the 100-entry history (sliders, piano nudges, Ctrl+Z, Ctrl+T)

- **Where:** `crates/daw-ui/src/theme.rs:2148-2171` (focused Slider arrows via
  `consume_key`, which egui documents as “Includes key-repeat events”,
  `~/.cargo/registry/.../egui-0.38.0/src/input_state/mod.rs:734-745`); consumers
  `mixer.rs:97-107`, `main.rs:2717-2729`, `clap_ui.rs:653-663,727-732`;
  `piano_roll.rs:891-936` (`consume_key` at `:900`, discrete flag at `:935`);
  `keyboard_input.rs:46-58` (undo/redo/Space use `consume_key`), `:33-39` (Ctrl+T uses
  `consume_key`).
- **Confidence:** Verified mechanism (egui source read); repeat counts are runtime-dependent
  and were not measured.
- **Reachable path:** Click a fader/slider (focus retained) and hold ←/→; select notes and
  hold an arrow; hold Space, Ctrl+Z or Ctrl+T. Contrast the correct pattern
  `key_pressed_once` (`main.rs:2663-2671`, requires `repeat:false`) used by Delete/marker-M/
  quantize, with the regression test `timeline.rs:4550-4604`.
- **Impact:** One hold records dozens of discrete snapshots, evicting real edits from the
  100-entry stack (`history.rs:150-155`); Ctrl+Z held pops an arbitrary number of steps;
  Ctrl+T creates tracks up to `MAX_TRACKS`. The user’s intended “undo the tempo change” can
  become unreachable after a three-second hold.
- **Fix direction:** Gate all stepping/toggle shortcuts on `!repeat` (or consume once per
  press), and treat focused-slider arrow holds as one gesture (begin on first change, end on
  blur/release). Prove with egui frame tests feeding two `repeat:true` ArrowRight events:
  `undo_len` grows by ≤1 for a mixer slider, a piano nudge, a CLAP slider, and held Ctrl+Z
  performs one undo.

#### P1-5 — Stateless CLAP parameter undo is a silent no-op

- **Where:** `crates/daw-engine/src/clap_host.rs:850-863` (`save_state` returns
  `Ok(Vec::new())` when the plug-in has no CLAP `state` extension);
  `crates/daw-ui/src/clap_sync.rs:142-153` (only non-empty/different blobs are recorded),
  `:221-251` (equal/empty blobs short-circuit before `load_state`), `:296-298`
  (`param_cache` invalidated only when state was loaded); `crates/daw-ui/src/clap_ui.rs:727-746`
  records a step and sends `SetParam` regardless.
- **Confidence:** Verified for a plug-in without the state extension; built-ins implement it
  (`daw-plugins/src/framework.rs:375-410`) and are unaffected. Whether a given third-party
  plug-in lacks state is Unknown.
- **Reachable path:** Parameters… for a stateless CLAP → drag any slider (status/undo label
  “Plug-in: …”) → Ctrl+Z.
- **Impact:** Undo and redo are silent no-ops: the engine keeps the dragged value,
  `param_cache` stays stale so the slider also shows the wrong value, and saving loses it.
  The user believes the edit was reverted; it was not.
- **Fix direction:** Track per-instance `supports_state`. When unsupported, snapshot all
  parameter values via `list_params` into the history step’s side-channel and replay them on
  undo/redo (invalidating `param_cache`), or refuse to record and warn that the edit cannot
  be undone/saved. Test with a mock stateless instrument: drag → undo → value reverts (or no
  step and an error).

#### P1-6 — Native plug-in GUI edits bypass history entirely; redo lacks a pre-snapshot

- **Where:** `crates/daw-ui/src/clap_sync.rs:49-57` (`take_state_dirty` from
  `HostState::mark_dirty`/params-applied), `:116-119` (`snapshot_clap_states_into_project()`
  + `update_dirty_state()` with **no** `record_snapshot`, no redo clear); `main.rs:895-905`
  (`perform_redo` does not snapshot live state, unlike undo `:883`).
- **Confidence:** Verified mechanism; how often a given plug-in calls `mark_dirty` while its
  GUI edits parameters is plug-in-dependent (Unknown). Built-ins’ editor path does record
  (`clap_ui.rs`), but their native-window edits use the same host callback.
- **Reachable path:** Open a plug-in’s own editor, turn a knob (plug-in calls
  `mark_dirty`/applies params), then Ctrl+Z / Edit ▸ History; or undo, tweak in the native
  GUI, then Redo.
- **Impact:** The tweak has no step of its own. Ctrl+Z undoes the previous unrelated edit and
  silently absorbs the tweak into that step’s redo entry; History labels misattribute the
  blob diff. Redo after a post-undo tweak loads the redo blob and discards the tweak from the
  project/engine. A plug-in that never marks dirty can also lose GUI edits on close without
  the project becoming dirty.
- **Fix direction:** In `service_clap_instances`, when a pre-existing live state differs from
  the newly snapshotted blob and no param gesture is active, snapshot the pre-change project
  and push a discrete step (clearing redo); mirror the pre-redo snapshot in `perform_redo`
  and positive `jump_history`. Prove with a fake state-changing instance: one changed blob ⇒
  exactly one undo step and redo cleared; undo → GUI write → redo restores the write.

#### P1-7 — Crafted clipboard paste can overflow/panic and corrupt a clip with no undo step

- **Where:** `crates/daw-ui/src/clipboard.rs:52-55` (decode is a header check plus raw
  `serde_json::from_str`, no validation), `:209` (`(top + entry.track_offset).min(last)`,
  unchecked `usize` add), `:218-233` (pastes the copied `Clip`/`AudioClip` directly,
  bypassing `Project::sanitized` limits and gain/fade/length clamps), `:348-360`
  (`tick.saturating_add(note.end_tick())` then `end.div_ceil(bar) * bar` with plain `*`,
  resize **before** placement), `:361-374` (`checked_add` filters placement);
  `crates/daw-ui/src/piano_roll.rs:1440-1443` (empty `ids` ⇒ caller sets no discrete/
  sequence flags). Also `crates/daw-ui/src/clipboard.rs:302` (`(start as i64 + ticks) as
  u64`) and `model.rs:1576-1577` share unchecked tick arithmetic on hand-edited input.
- **Confidence:** Verified arithmetic. The overflow panics in debug builds and wraps in
  release (no `[profile]` override); normal in-app copies are well-formed, so reachability
  requires crafted/foreign clipboard text or a hand-edited project.
- **Reachable path:** Ctrl+V text starting `OverDAW clipboard v2\n` with a huge
  `start_tick`/`duration_ticks`/`track_offset`; or paste an audio clip with non-finite gain/
  fades and zero length.
- **Impact:** Debug: panic on the UI thread. Release: `new_length` wraps (often to 0 → clip
  clamped to 1 tick) before the checked note placement filters every note, so the caller
  records **no undo step and no engine sync** — silent, unrecoverable clip corruption. Raw
  pasted clips bypass every model clamp (length/fades/gain/note pitch/duration). The
  `trim_left` zero-length “underflow” reported by a prior audit is **not** reproducible here:
  `model.rs:315-326` guards `start < offset`; a zero-duration pasted note surfaces as a
  zero-length note, which is still unsanitized but not a panic.
- **Fix direction:** Validate on decode against the same clamps as `Project::sanitized`;
  use `saturating/checked` arithmetic; cap `track_offset`, clip/note counts, string and blob
  sizes; compute the note placement and extension with `checked_add` before resizing and only
  resize when ≥1 note will be placed. Prove with `u64::MAX`/`usize::MAX` fixtures: no panic,
  clip length unchanged, no undo entry; and with a non-finite-gain audio clip: sanitized.

#### P1-8 — Clip processing panics if the track is frozen by Freeze or by undoing an Unfreeze

- **Where:** `crates/daw-ui/src/clip_process.rs:199` (staleness check uses
  `project.audio_clip`, which still finds clips under a frozen track, `model.rs:1658-1663`),
  `:211-214` (`audio_clip_mut(...).expect("checked clip")`, while `audio_clip_mut` filters
  frozen tracks, `model.rs:1666-1672`). Freeze is not blocked while a clip-process job runs
  (`track_render.rs:90-102` only checks `track_render`/same-track recording), and undo of an
  Unfreeze (`track_render.rs:75-85`, history step) restores `frozen`.
- **Confidence:** Verified static trace. Prior audits caught the manual Freeze trigger
  (10x P0-2; synthesis P1-4); the undo-of-Unfreeze path is an additional trigger and was not
  listed.
- **Reachable path:** Start Reverse/Normalize/Pitch on a clip, then either freeze its track
  or unfreeze → Ctrl+Z to the frozen state before the worker finishes.
- **Impact:** UI-thread panic; unsaved edits since the last recovery snapshot are at risk.
- **Fix direction:** Treat a `None` from `audio_clip_mut` as stale (drop the temp, increment
  `stale`) instead of `expect`; additionally block Freeze while `clip_process.is_some()` or
  while a session targets the track. Prove: start a job, freeze the track, deliver its
  result, assert no panic and unchanged project. The same test with an undo-restored frozen
  state.

#### P2-1 — Read→Off is inconsistent for CLAP parameters: no fallback value, so the engine keeps the last automated value

- **Where:** `crates/daw-core/src/model.rs:679-697` (lane active iff `enabled && points`
  non-empty), `:736-770` (`ParamLane` has points/min/max/stepped but **no fallback value**),
  `:2110-2144` (only active lanes compile); `daw-engine/src/graph.rs:384-451`
  (`apply_automation` resets `auto_volume/auto_pan` to `None` each pass, so volume/pan fall
  back to the fader, but parameter lanes have no equivalent reset/fallback);
  `daw-engine/src/clap_host.rs:1278-1282` (`queue_automation_value` deliberately leaves
  `param_pending` false); `daw-ui/src/clap_sync.rs:221-251` (equal state blobs short-circuit
  before `load_state`; lane edits do not change blobs). Toggling clear/Off/removal:
  `timeline.rs:3674-3679,3702-3708,3841-3875,3890-3902`; lane creation:
  `clap_ui.rs:610-623`.
- **Confidence:** Verified code; audible result Likely (needs a play pass).
- **Reachable path:** Automate a CLAP cutoff/mix → play until the value moves → click the
  lane chip to Off (or clear/delete the lane, or Ctrl+Z the lane’s creation). Volume/pan
  lanes audibly return to the fader; the plug-in parameter does not.
- **Impact:** “Off” is not a defined value for plug-in params: the engine keeps the last
  automated value, the project’s saved blob may say something else (or is later baked to the
  transient value by Save/undo snapshots), and undo of lane removal does not restore the
  audible parameter. The CLAP editor shows the stuck value and does not invalidate its
  parameter cache. This breaks the checklist requirement that Read/Off semantics be
  identical across lane types and that undo restore engine-visible state.
- **Fix direction:** Store a fallback `value` with each `ParamLane` (captured when the lane
  is created/enabled and when the user leaves Read), and when a lane becomes inactive send
  `SetParam` with that value (and invalidate `param_cache`); alternatively reload the
  plug-in’s saved state when a sequence swap drops active param lanes. Test: automate a
  built-in param, switch Off/undo lane creation, assert the parameter returns to the stored
  fallback.

#### P2-2 — A Read lane silently overrides manual CLAP parameter edits, with no slider warning

- **Where:** `daw-ui/src/clap_ui.rs:727-746` (manual edit queues `SetParam` but never touches
  the lane); `daw-engine/src/graph.rs:1455-1466` (`SetParam` calls `forget_sent_params`;
  the next automation pass re-queues the lane value — “the lane wins again”);
  `daw-ui/src/clap_ui.rs:543-553,595-609` only badges the automate button, not the slider;
  contrast honest tooltips in `mixer.rs:411-420,551-555` and
  `track_inspector.rs:208-310`.
- **Confidence:** Verified mechanism; audible fight Likely.
- **Reachable path:** Playback with a cutoff lane in Read → drag Cutoff in Parameters… (or a
  native GUI knob). The value snaps back within ~a chunk; while stopped the edit appears to
  stick, then jumps on play.
- **Impact:** Lost/illusory edits and an undo step that appears broken (the lane immediately
  re-applies). No Touch/Write exists, so a performance cannot be captured into a lane.
- **Fix direction:** At minimum disable or badge the slider while its lane is Read-active
  (mirroring the mixer). Proper fix: Touch/Write modes that write points at the playhead
  during playback, thinned, one gesture per take. Test: editor slider is disabled/badged
  when `lane.is_active()`; engine test that a hand `SetParam` is overridden next chunk
  (already implicit at `graph.rs:2214`).

#### P2-3 — History cost: per-frame label diffs and no byte budget; opaque plug-in state blobs amplify both

- **Where:** `daw-ui/src/main.rs:1611-1640` computes `undo_labels` **and** `redo_labels`
  every frame the menu bar draws; `daw-core/src/history.rs:119-148,160-296` walks up to 100
  snapshots and deep-compares tracks/clips/notes (linear per-clip `find`, O(C²) per track);
  `:11,66-73,150-155` cap by entry count only. `daw-core/src/model.rs:452-467` stores
  `state_blob: Arc<[u8]>`; `ClapPluginConfig`/`Track` derive `PartialEq`, and
  `Arc<[u8]>::eq` compares **byte contents** (no pointer shortcut), so changing a late
  `Track` field (automation/color/sends are declared after `clap_*`) makes every snapshot
  comparison read an unchanged 1 MB plug-in blob.
- **Confidence:** Verified code for the comparisons and call frequency; frame-time impact
  Likely/unmeasured. (A prior 10-agent note called history “fine for realistic ≤16-track
  projects”; that is true for MIDI-only projects but misses opaque state blobs and the
  per-frame label diff.)
- **Reachable path:** Any project with a plug-in whose `save_state` is large, while the Edit
  menu bar is visible (always); no interaction required.
- **Impact:** Up to 2 × 100 `describe_change` calls per frame, each scanning the edited
  track’s notes and potentially several MB of plug-in state: a steady UI-thread/battery
  cost that scales with history depth × clips²/blobs. History itself is count-bounded:
  corrected realistic example — 16 tracks × 2,000 notes = 32k notes (~1 MB payload), 100
  steps sharing untouched CoW tracks ≈ tens of MB worst case when one track is edited 100
  times; a 5 MB sampler state per gesture edits adds up to ~500 MB. No byte cap or size-based
  eviction exists.
- **Fix direction:** Cache labels keyed by a history generation (invalidate on
  record/undo/redo/clear); make `ClapPluginConfig` comparison use `Arc::ptr_eq`/a content
  hash for `state_blob` in history comparisons; add a byte budget or per-entry size cap.
  Prove: a frame test/repro with 100 snapshots and a 10 MB blob keeps label rebuild under a
  budget (or a unit test that repeated `undo_labels` does not deep-compare blob contents),
  plus a memory test for 100 large-state steps.

#### P2-4 — Clip-process results only compare the clip, not the project generation or tempo map; undo/redo can change them under the job

- **Where:** `daw-ui/src/clip_process.rs:78-84,119-170` (request captures a source window
  using the current tempo and snapshots the clip), `:173-235` (poll accepts when
  `project.audio_clip(track, id) == Some(&output.clip)`; no project/session generation and no
  tempo comparison; it then records an undo snapshot in the current project).
  `project_files.rs:232-265` resets `media_loader`/`track_render` but not `clip_process`.
- **Confidence:** Verified missing guard. Cross-project application with an identical clip is
  prior 10x P1-5; the tempo/undo variant is new and needs a matching clip whose fields did
  not change (e.g. a tempo point after the clip’s end, or an undo of an unrelated edit).
- **Reachable path:** Start a long Reverse/Pitch render → undo/redo an unrelated edit, open a
  copy of the project, or change tempo outside the clip’s span, then let the job finish.
- **Impact:** The abandoned edit can land on the new/undone project, point the clip at a WAV
  reserved under another project’s recordings folder, reset `offset_secs`/`duration_secs`,
  and mark the new project dirty; new clip edits are blocked until it finishes.
- **Fix direction:** Carry a project-generation token (as `MediaLoader` does) plus the
  tempo map/signature into the job and compare on completion; set `clip_process = None` in
  `replace_project`; treat a changed project as stale. Test: start a job, replace/undo,
  deliver a matching clip, assert the current project is untouched and the status says
  stale.

#### P2-5 — Saving mid-gesture strands the history gesture; the next drag swallows two edits

- **Where:** `daw-ui/src/project_files.rs:275-323` (`finish_save` sets
  `self.gesture_in_progress = false` at `:308` without `history.end_gesture`),
  `daw-ui/src/main.rs:2734-2767` (`commit_frame_undo` derives `ended_gesture` from that flag),
  `history.rs:76-98` (`begin_gesture` ignored while `gesture_start` is `Some`).
- **Confidence:** Likely (requires Ctrl+S processed in the same frame as a drag release;
  `keyboard_input.rs:56-58` runs before editors and saves before the frame’s release handling).
- **Reachable path:** Drag a fader/slider and release on the same egui frame that Ctrl+S is
  processed (press Ctrl+S while finishing a drag).
- **Impact:** `history.gesture_start` stays stale; the next gesture is coalesced with the
  interrupted one, and one undo reverts two gestures under a mislabeled step.
- **Fix direction:** Call `history.end_gesture(&project)` in `finish_save` before clearing
  the app flag (or re-derive the flag from history). Test around `commit_frame_undo` with the
  flag cleared mid-gesture (pattern at `main.rs:2988`).

#### P2-6 — Record-start auto-arm/disarm bypasses history and dirty tracking

- **Where:** `daw-ui/src/recording.rs:288-329` writes `track.armed = true/false` directly at
  `:297,310,325`; callers set no discrete flag: `main.rs:1901`, `command_palette.rs:141`,
  capture `main.rs:445`. (Explicit arm buttons use `set_track_armed` and are undoable.)
- **Confidence:** Verified.
- **Reachable path:** Press Record with nothing armed, then cancel the count-in and close; or
  select a return/frozen track and press Record (silently disarmed).
- **Impact:** No undo step, no redo clear, and `is_dirty` not recomputed, so the close guard
  can miss a genuinely dirty project; the arm change is lost on reopen without a prompt and
  is silently absorbed into the next recorded edit’s snapshot.
- **Fix direction:** Have `start_recording` return whether it changed `armed`; callers set
  `frame_discrete_edited`/record a step (or the function records a manual snapshot when
  called outside a frame) and always `update_dirty_state`. Test: start with no armed track,
  assert one undo step and dirty.

#### P3-1 — Clearing/deleting the last automation point leaves the lane Read-enabled with zero points

- **Where:** `timeline.rs:3702-3708` (double-click delete), `:3841-3844` (menu delete),
  `:3865-3875` (clear) never touch `lane.enabled`; `AutomationLane::is_active`
  (`model.rs:686-697`) hides the empty lane from the engine, but the chip renders
  Read/Off from `enabled` (`timeline.rs:3666-3678,4072`).
- **Confidence:** Verified. **Impact:** The lane shows “Read” while doing nothing; persisted
  and restored by undo. **Fix:** clearing the last point also sets `enabled=false`, or render
  the chip from `is_active()`. Extend the automation-lane UI test (`timeline.rs:5423`) to
  assert Off after clear.

#### P3-2 — Positional automation view can silently retarget after undo/chain edits

- **Where:** `timeline.rs:49-54` (`AutoParam::Plugin(u8)` is an index into
  `param_automation`), `:246,373-375` (retain only checks range), `:3623-3626`;
  `clap_ui.rs:702-705` stores the created index.
- **Confidence:** Verified. **Impact:** An in-range index can point at a different parameter
  after undo/lane insertion/removal; the lane pane silently edits the wrong automation.
  **Fix:** key the view by `(slot, param_id)` and resolve it on draw. Test: undo a lane
  creation/chain change and assert the displayed parameter remains the same
  `(slot,param_id)`.

#### P3-3 — Typed numeric fields create one undo step per keystroke (mixer, transport, note editor)

- **Where:** `mixer.rs:596-628,447-480,943-961` (`track_continuous_undo`,
  `mixer.rs:97-107`, has no text-focus guard); `transport.rs:528-544,614-702,729-743`
  (BPM/loop/master flags from `changed()`); `piano_roll.rs:1049-1181` (note editor
  `DragValue` responses); contrast `main.rs:2717-2729` `track_slider_undo`, which treats
  focused text editing as one gesture (used by the inspector).
- **Confidence:** Verified mechanism (egui `DragValue` `update_while_editing` defaults true
  and marks changed per parseable keystroke; `theme.rs:1946-1951` does not disable it).
  Typing `100` produces up to three changed frames.
- **Reachable path:** Double-click a mixer dB/pan box, the transport BPM/loop fields, or a
  note-editor pitch/length/velocity box and type a multi-digit value.
- **Impact:** One undo step per digit (and BPM retimes audio per digit), polluting/evicting
  the 100-entry stack; undo lands on intermediate values. **Fix:** use the existing
  text-focus-as-gesture helper (or `update_while_editing(false)` where retiming should wait)
  on every `DragValue`; test typing a 3-digit BPM/velocity and assert one step after commit.

#### P3-4 — History labels miss arm/monitor/frozen/kind and project rename

- **Where:** `history.rs:160-204` never checks `Project.name`; `:214-295`
  `describe_track_change` checks name, clips/notes, automation, sends, volume/pan,
  mute/solo, patch, filter, CLAP/blobs and color, but not `armed`, `monitor_input`,
  `frozen`, `kind`, `legacy_clap_effect`, or `next_id`.
- **Confidence:** Verified. **Impact:** Undoing an arm/monitor toggle or freeze shows
  “Edit <track>” (or “Edit Project” for a project rename); compound steps still get a single
  label. **Fix:** add those fields and a project-name case; optionally join the top two
  labels. Extend `history_labels_describe_each_step_in_order`.

#### P3-5 — Undo does not chase sustained notes restored under the playhead

- **Where:** `main.rs:856-858` swaps the compiled sequence during undo via
  `sync_project_to_engine`; `sequencer.rs:279-307` `swap_prepared_sequence` only keeps/removes
  voices that were already sounding and sets `next_event_idx`; it does not set
  `chase_pending`. `restore_track_notes` is only called for CLAP mount changes
  (`graph.rs:1483-1489`).
- **Confidence:** Verified mechanism; audible result Likely.
- **Reachable path:** While playing inside a sustained note, delete its clip/track, then
  Ctrl+Z. The restored note’s NoteOn is behind the playhead, so it stays silent until the
  next event or a seek/loop/start.
- **Impact:** Undo restores the model but not the audible note, until the next transport
  event. **Fix:** chase newly restored spans after an undo/redo sequence swap (targeted
  chase of notes whose span covers the playhead), with a sequencer test asserting a voice
  is started.

#### P3-6 — Clipboard edges: misleading empty-paste status; no track/automation clipboard

- **Where:** `timeline.rs:3150-3165` announces `Pasted 0 clips at …` when every track is
  frozen/return (`clipboard.rs:201-215` returns empty); `ClipboardItem` has only
  `Notes`/`Clips` (`clipboard.rs:33-39`); `delete_clips` (`:271-279`) can partially fail on
  a now-frozen track while the caller clears the whole selection.
- **Confidence:** Verified. **Impact:** Misleading confirmation; no way to copy a track or
  automation between projects/tracks (only in-place `duplicate_track`); partial deletes
  clear selection of surviving clips. **Fix:** error status when nothing was pasted; optionally
  add `ClipboardItem::Track`/automation reusing sanitized clone logic; clear only deleted
  refs. Extend the clipboard tests with an all-frozen paste.

#### P3-7 — Tap tempo records one undo step per tap; status-bar Undo lacks the frame-undo skip

- **Where:** `transport.rs:554-565` sets `discrete_edited` on every effective tap (a 4-tap
  sequence = 3–4 steps); `status_bar.rs:132-137` calls `perform_undo` without setting
  `skip_frame_undo`, unlike the menu/toolbar/keys (`main.rs:1508,1520,1629,1651`), while the
  commit runs later at `main.rs:2481`.
- **Confidence:** Verified (tap); Likely (status-bar frame race). **Impact:** Undoing tempo
  lands on an intermediate tap value and history is cluttered; a discrete edit batched into
  the same frame as the status-bar click can record the pre-undo project and clear the redo
  just created. **Fix:** coalesce taps within ~2 s into one manual step; have
  `draw_status_bar` return/set a skip flag. Add transport/history tests.

#### P3-8 — Palette/mixer shortcut mismatch and duplicate-record redo semantics

- **Where:** `mixer.rs:315-320` advertises Ctrl+Shift+D, but no handler exists outside
  `timeline.rs:2636-2644`/`keyboard_input.rs`; `history.rs:66-73` returns early on a
  duplicate snapshot before `redo_stack.clear()`.
- **Confidence:** Verified (shortcut); Unknown reachability for the duplicate-record path
  (no normal discrete path found that records a `before` equal to the stack top while redo
  is pending; the CLAP press-only path is the closest). **Impact:** Advertised shortcut is
  dead in the Mixer view; duplicate-record semantics are unpinned. **Fix:** add the Mixer
  handler (or drop the label); decide/document duplicate-record semantics and add a history
  unit test for undo → duplicate-record → redo.

### Checked OK (evidence)

- **One drag = one step:** timeline move/trim (preview then apply), fades, piano
  create/move/resize/erase/velocity, automation point drag/bend, tempo lane drag, marker
  drag, loop drags, mixer/inspector/transport pointer drags all set `gesture_active` while
  held and suppress the release-frame discrete fallback (`main.rs:2743-2753`, test
  `main.rs:2988` passes by inspection).
- **Release-frame double-record** is guarded by `ended_gesture` before `discrete_edited`
  (`main.rs:2743-2765`).
- **Key-repeat immunity where implemented:** Delete/Backspace, marker M, quantize Q, marker
  arrows and timeline Alt+arrow nudges use `key_pressed_once`/`repeat:false`
  (`main.rs:2663-2671`; test `timeline.rs:4550-4604`). The negative cases are P1-4.
- **Undo restores engine-visible state:** `perform_undo/redo/jump` → `sync_project_to_engine`
  (`main.rs:795-868`) re-upserts tracks/routing, tempo map, signature, loop enabled/range,
  master volume/delay/reverb, a fresh `PreparedSequence` (which makes the engine forget all
  sent automation values, `graph.rs:1384-1396`), the audio clip schedule, and CLAP mounts;
  `sync_clap_plugins_to_engine` loads changed state and clears `param_cache`
  (`clap_sync.rs:221-298`); `sync_armed_track` restores the engine monitor target. Freeze/
  bounce undo has a passing test (`track_render.rs:292-366`).
- **Redo discipline:** every recorded edit (discrete, gesture-end, manual site) clears redo
  through `record_snapshot`/`end_gesture`; silent CLAP capture is the exception (P1-6).
- **Clipboard hygiene:** paste allocates fresh clip/note IDs (`clipboard.rs:219-233`) and
  keeps trimmed halves linked; return/frozen retargeting is tested (`:470-487`); group shape
  through copy/duplicate/move is tested (`:490-527`); foreign text is rejected and the
  in-app slot forgotten (`:173-181`, test `:405-415`); copy is history-neutral.
- **Automation compile semantics:** only `enabled && !points.is_empty()` lanes compile
  (`model.rs:2110-2144`), values/curves are sanitized (`:721-733`), and a sequence swap
  re-sends every active lane (`graph.rs:1384-1396`). Clearing/last-point behavior is P3-1.
- **Automation follows clips:** there are no per-clip automation lanes; track
  volume/pan/param automation is absolute by design (no code shifts points on clip edits).
  This is a design choice, not a defect; Touch/Latch/Write and thinning do not exist in this
  tree (grep-verified).
- **Async job guards that work:** track render compares the full source `Track`, tempo map
  and signature before applying (`track_render.rs:157-172`); media import re-checks
  `accepts_clips` (`media.rs:220-249`); relink re-checks the old path (`:260-291`); clip
  process drops a job when the clip itself changed (`clip_process.rs:199-201`, except the
  frozen panic P1-8 and the project/tempo gap P2-4).
- **Project replacement:** clears history/gesture/timeline/mixer/caches/media session and
  fully syncs the engine (`project_files.rs:232-265`) — correct when the user actually
  intends to replace the project; the recording-session/live-job cases are P1-3/P2-4.
- **Export/render workers** capture a project clone at launch
  (`project_files.rs:1066-1090`, `track_render.rs:111-133`, `clip_process.rs:129-168`), so
  undo cannot swap state under an export; only the clip-process result application has the
  project/tempo gap.
- **ID/selection integrity:** `Project::allocate_id` is globally monotonic
  (`model.rs:1229-1233`); paste always allocates, so undo/redo of pastes cannot collide in
  the live project; timeline selection is pruned against bounds each frame
  (`timeline.rs:3063-3078`); piano-roll selection is not pruned but stale IDs are inert until
  an ID is reused, and the common creation paths clear/reset it (noted, not raised).
- **History cap:** 100 entries, CoW shares untouched tracks (`shared.rs`, test
  `model.rs:3157`), no-op gestures/dedup are dropped (`history.rs:66-98`).

### Prior-audit re-verification (undo / clipboard / automation)

The required leads (`audit/2026-12-08/08-undo-clipboard-automation.md`, `DEEP_ANALYSIS-2026-12-08*.md`)
audit this same HEAD; two newer untracked reports (`DEEP_ANALYSIS-2026-12-08-10agents.md`,
`-10x.md`) also audit `9dbdb8e`; `DEEP_ANALYSIS-2026-12-08-10-agent.md` references
`device_chain.rs`/Touch/Latch and is therefore **Obsolete at `9dbdb8e`** (features absent).

| Prior item | Verdict at 9dbdb8e | Current evidence |
|---|---|---|
| 08 P1-1 stateless CLAP undo no-op | **Still open** | `clap_host.rs:850-863`; `clap_sync.rs:221-251`; `clap_ui.rs:727-746` |
| 08 P1-2 native GUI edits bypass history | **Still open** | `clap_sync.rs:49-57,116-119`; redo `main.rs:895-905` |
| 08 P1-3 key-repeat history flood | **Still open** | `theme.rs:2148-2171`; `piano_roll.rs:900,935`; `clap_ui.rs:653-663,727-732`; egui source confirms repeats |
| 08 P1-4 crafted clipboard overflow | **Still open** | `clipboard.rs:209,224-233,348-375`; `piano_roll.rs:1440-1443` |
| 08 P2-1 save-mid-gesture | **Still open** | `project_files.rs:308`; `main.rs:2734-2767` |
| 08 P2-2 record-start auto-arm bypass | **Still open** | `recording.rs:294-329` |
| 08 P2-3 no Touch/Write; Read overrides manual edits | **Still open** | `graph.rs:1455-1466`; `clap_ui.rs:727-746`; plus new P2-1 Off fallback |
| 08 P2-4 undo/redo during recording unguarded | **Still open (rated P1-2 here)** | `main.rs:881-936`; `recording.rs:392,452-476,673-698` |
| 08 P3-1 phantom CLAP press step | **Still open** | `clap_ui.rs:727-732` records on `param_held` |
| 08 P3-2 tap tempo 1 step/tap | **Still open** | `transport.rs:554-565` |
| 08 P3-3 stale Read + positional lane view | **Still open** | `timeline.rs:3707,3842,3872`; `timeline.rs:49-54` |
| 08 P3-4 paste status/no track clipboard | **Still open** | `timeline.rs:3150-3165`; `clipboard.rs:33-39` |
| 08 P3-5 labels misattribute compound steps | **Still open; extended** | `history.rs:160-296`; arm/monitor/frozen/project-name gaps P3-4 |
| 08 P3-6 Mixer Ctrl+Shift+D dead | **Still open** | no mixer/keyboard handler; handler only `timeline.rs:2636-2644` |
| 08 P3-7 status-bar Undo no skip | **Still open** | `status_bar.rs:132-137` vs `main.rs:2481` |
| 08 P3-8 duplicate record vs redo | **Still open/Unknown** | `history.rs:66-73`; no normal reachable no-op record found |
| 10agents “loop can re-enable mid-recording via ruler/Ctrl+L” | **Still open; broader** | direct paths `timeline.rs:3167-3181`, `piano_roll.rs:1962-1971`; new full-sync path P1-1 |
| 10agents “history labels rebuilt every frame; O(C²)” | **Still open; extended** | `main.rs:1611-1640`; `history.rs:119-296`; blob content compare P2-3 |
| 10agents “typed value boxes one undo per keystroke” | **Still open** | `mixer.rs:97-107,596-628`; `transport.rs:528-544`; `piano_roll.rs:1149-1156` |
| 10agents “history fine for realistic projects; no byte bound” | **Partly disagree** | count-bounded and tens of MB for MIDI-only; 5 MB plug-in state × 100 steps can approach ~500 MB; labels also read blobs per frame (P2-3) |
| 10agents “10x zero-duration pasted note underflows `trim_left`” | **Not reproduced / Obsolete** | `model.rs:315-326` guards `start < offset`; zero-length notes surface but do not underflow |
| 10x P0-2 clip-process freeze panic | **Still open; extra trigger** | `clip_process.rs:199,211-214`; undo of Unfreeze restores `frozen` (P1-8) |
| 10x P1-5 clip process survives project replacement | **Still open; undo/redo gap** | `clip_process.rs:199-235`; `project_files.rs:232-265` (P2-4) |
| 10agents “non-history mutations leave stale redo” | **Still open for GUI/auto-arm** | `clap_sync.rs:116-119`; `recording.rs:294-329`; the `ensure_valid_next_id` sub-claim was not reproducible (snapshots carry valid `next_id`) |
| f8258ab findings: looped/warped clips, section ops, Note FX, Sampler, Groups, Touch/Latch, stem export | **Obsolete** | features/files absent at this HEAD (grep-verified) |

### Recommended sequence

1. **Recording guards + loop override (P1-1/P1-2/P1-3):** one
   `recording.session.is_some()` predicate family in `request_project_action`, the close
   poll, `perform_undo/perform_redo/jump_history`; make full sync emit
   `SetLoopEnabled(false)` during a session; guard Ctrl+L/ruler loop edits; finish the take
   on guard-Save; always surface finish-insert failures.
2. **Clip-process safety (P1-8/P2-4):** treat missing mutable clip as stale; block Freeze or
   undo-to-frozen while `clip_process` is active; carry project generation + tempo into the
   job and reset it in `replace_project`.
3. **Plug-in state correctness (P1-5/P1-6):** host-side param persistence for stateless
   CLAP, GUI-dirty history steps, pre-redo snapshot, and a fallback value for parameter
   automation Off (P2-1/P2-2).
4. **Input/undo ergonomics (P1-4/P2-5/P3-3):** central repeat-proof shortcut path and
   text-focus-as-gesture for every `DragValue`; end the history gesture on save.
5. **Clipboard validation (P1-7/P3-6):** sanitize on decode, checked arithmetic, only resize
   when notes will be placed, error status for empty paste.
6. **History performance/memory (P2-3):** cache labels, pointer/hash-compare `state_blob`,
   add a byte budget; correct the prior overstated 1 GB estimate but keep the cap.
7. **P3 polish:** clear-points disables Read (P3-1), `(slot,param_id)` automation view
   (P3-2), label fields (P3-4), restore chase (P3-5), tap/status-bar/palette nits
   (P3-7/P3-8).

### Files read

All 60 `.rs` files under `crates/*/src` were inventoried. 55 were read end-to-end
or in full production (for `export.rs` and `piano_roll.rs` only the test tail was skimmed);
five large files were read at lens-relevant sections and are labelled so below (no file was
skipped silently). Manifests (root + 5 crates), `ci.yml`, scripts, and root docs were read.
Line counts are `wc -l`.

**daw-core (10, 6209 lines) — full:** `command.rs` 818, `file_io.rs` 76, `history.rs` 457,
`intervals.rs` 87, `lib.rs` 43, `midi.rs` 407, `model.rs` 3166, `shared.rs` 116,
`tempo.rs` 471, `time.rs` 568.

**daw-engine (14, 13019) — 10 full, 4 targeted:** `audio_edit.rs` 447, `audio_file.rs` 700,
`audio_input.rs` 483, `export.rs` 1094 (all production 1-571; test tail skimmed),
`host.rs` 288, `lib.rs` 45, `metronome.rs` 359, `midi_in.rs` 364, `sequencer.rs` 1278,
`tempo_clip.rs` 184 full.
`clap_host.rs` 3028 (state/param/role/lifecycle/param-cache sections: 450-620, 770-919,
1040-1304, 1370-1510, 1600-1660, 1950-1994; test inventory grepped), `graph.rs` 3287
(engine-command drain 1-180, 820-1509; automation/param-sent 180-480, 1000-1049; tests
1761-2260), `fx.rs` 816 (API/module inventory only — outside this lens), `synth.rs` 646
(API/NoteSource inventory only — outside this lens).

**daw-plugins (9, 2260) — full:** `chorus.rs` 107, `compressor.rs` 112, `delay.rs` 118,
`drums.rs` 357, `dsp.rs` 164, `framework.rs` 600, `keys.rs` 234, `lib.rs` 396,
`reverb.rs` 172.

**daw-ui (26, 25925) — 25 full, `theme.rs` targeted:** `app_settings.rs` 167,
`audio_settings.rs` 254, `capture.rs` 120, `clap_sync.rs` 308, `clap_ui.rs` 813,
`clipboard.rs` 542, `clip_edit.rs` 251, `clip_process.rs` 303, `command_palette.rs` 242,
`engine_commands.rs` 212, `keyboard_input.rs` 339, `main.rs` 3024, `media.rs` 310,
`midi_input.rs` 65, `mixer.rs` 1682, `piano_roll.rs` 3441 (production 1-3000; test tail
skimmed), `plugin_worker.rs` 231, `project_files.rs` 1264, `recording.rs` 986,
`status_bar.rs` 367, `tempo_lane.rs` 265, `timeline.rs` 5650, `track_inspector.rs` 674,
`track_render.rs` 368, `transport.rs` 1212 full; `theme.rs` 2835 (full Slider/ValueBox/
widgets sections 2080-2260, 1770-1960; decorative painters skimmed).

**overdaw-clap (1, 6) — full:** `lib.rs` 6.

**Manifests/docs/CI/scripts:** root `Cargo.toml`; all five crate `Cargo.toml`;
`.github/workflows/ci.yml`; `scripts/{build-overdaw-clap.ps1,build-overdaw-clap.sh,install-free-clap-plugins.ps1}`;
`plugins/README.md`; reference skill files; prior reports listed above.

### Not checked

- No DAW launch, listening pass, device run, or frame-time/profile measurement. Loop-wrap
  recording damage, Read→Off audibility, label/blob frame cost and key-repeat counts are
  code-inferred; magnitudes are `Likely`, not measured.
- No `cargo fmt/clippy/test` run by this agent (parent owns gates/shared target). Inherited
  215-pass result is stated, not re-verified.
- Third-party CLAP behaviour (whether a plug-in implements `state`, calls `mark_dirty`,
  tolerates live save/load, or has large state) is Unknown by definition.
- Feature-gated backends (`asio`, `jack`, `pipewire`, `realtime*`), macOS/Windows builds,
  and the standalone `.clap` bundle were not compiled.
- `theme.rs` decorative painters, `clap_host.rs` deep port/latency/process internals beyond
  the cited state/param/role sections, and `fx.rs`/`synth.rs` DSP internals were not read
  line-by-line; they are outside this lens and were checked only where undo/automation or
  engine-state restore touches them.
- No fuzzing of project JSON/CLIPBOARD/SMF, no disk-full/kill fault injection; clipboard and
  history failures are static traces. `Cargo.lock` and font binaries were not semantically
  audited.

## Agent 09 — Architecture, build/CI/tests, performance

- **Mode / scope:** subagent 09/10; lens = architecture (crate boundaries, dependency direction,
  god-files with proven mechanisms, API surface), build/CI/test health, packaging/scripts, and
  checklist 9 perf/scalability. Read-only; no source/config edits. Working tree also gained
  other agents' reports during the pass; only this file was written by me.
- **Tree:** `9dbdb8e` (`polish/m3-ui-followups`, 38 commits behind `origin/main` `d3d8df1` /
  f8258ab line). `git status --porcelain` before and after: no tracked modifications; only
  untracked `.opencode/`, the four `DEEP_ANALYSIS-2026-12-08*.md` files, and `audit/`.
- **Commands run:** no `cargo` (parent owns the gate/shared target). Parent gate read from
  `/tmp/opencode/gates.log`: `fmt` exit 0, `clippy --workspace --all-targets -D warnings`
  exit 0, `test --workspace` exit 0 — **215 passed, 1 ignored** (daw-core 56, daw-engine
  80 + 1 ignored, daw-plugins 12, daw-ui 67, overdaw-clap 0; 0 doc-tests). All other
  evidence below is source reading + read-only `wc`/`grep`/`git`. Durations/feature builds/
  release profiles were not run (see Not checked).
- **Metrics:** 60 `.rs`, 47,419 lines; 216 `#[test]` attrs; 25 `assert_no_alloc` sites;
  10 `unsafe` lines (2 production); 4 `.lock()` calls; 497 `.unwrap()` / 42 `.expect()` /
  10 `panic!` lines workspace-wide (test-heavy; production sites read in context).

### Executive summary

The workspace direction is clean and the default gate is genuinely green: `daw-core` has no
driver/UI dependency, `daw-engine` has no `daw-ui`/`eframe` dependency, and the graph is
acyclic. The risk is not the DAG but the **cost of the paths that use it**: saving a project
deep-clones every track, the status bar and arrangement previews rescan all notes/selected
notes every frame, and the engine/UI queues can accumulate whole-project payloads with no
byte budget. Builds are green only for the default feature set; CI never compiles the
advertised CPAL backends, macOS, or the shipped `OverDAW.clap`, and the installer can delete
a working plug-in before installing its replacement. **No P0.** Top three: (1) CLAP output
and decoded audio still disagree on `sanitize_sample` (unbounded finite output can reach
float exports and feedback tails), (2) Save's path-rewrite unshares every `Shared<Track>`
(defeating the CoW commit and doubling peak memory), (3) the arrangement paints every note
of every visible clip each frame (unbounded imported MIDI). The single next fix is the shared
sample-sanitize contract; the cheapest large win after that is caching the per-clip note
preview.

### Files read / coverage

All **60** `.rs` files under `crates/` were opened (line counts in the appendix). Production
sections were read end-to-end, in line-ordered chunks for the large files: `timeline.rs`
1–4,423, `piano_roll.rs` 1–2,830, `model.rs` 1–3,166, `graph.rs` 1–1,739,
`clap_host.rs` 1–2,170, `main.rs` 1–3,024, `mixer.rs` 1–1,365, `transport.rs` 1–1,212,
`sequencer.rs` full, `recording.rs`/`project_files.rs`/`clap_ui.rs`/`clap_sync.rs` full;
`theme.rs` was read through the widget kit (1–1,699, with the remaining item definitions
grepped). Test modules were inventoried for `#[test]`/`#[ignore]`
counts and read where a test's coverage claim is cited. Also read: all six `Cargo.toml`
files, `Cargo.lock` structurally (529 packages), `.github/workflows/ci.yml` (32 lines), the
three `scripts/*`, `plugins/README.md` + `free-clap-plugins.json` (17 entries, valid JSON),
the three skill references, and the prior `DEEP_ANALYSIS-2026-12-08*.md` /
`audit/2026-12-08/*` reports used as leads.

### Findings

#### P1 — `sanitize_sample` has two contracts: decode clamps ±16, CLAP output does not

- **Where:** `crates/daw-engine/src/audio_file.rs:226-232` (decoded samples clamp to
  `-16.0..=16.0`, non-finite → 0) vs `crates/daw-engine/src/clap_host.rs:1664-1667`
  (non-finite → 0 only), used for plugin output at `clap_host.rs:1552-1563`; float track
  export deliberately preserves headroom (`crates/daw-engine/src/export.rs:319-321`) and
  skips the final clamp (`export.rs:544-553`).
- **Confidence:** Verified for the divergence and export path (both helpers and both call
  sites read). Audible consequence Likely (needs a misbehaving external plug-in; built-ins
  are bounded).
- **Reachable path:** Mount any external `.clap` effect/instrument whose `process()` emits a
  large finite value (e.g. `1e30`). `ClapAudioNode::process_block` passes it through
  `sanitize_sample`, then the track graph, built-in filter/delay and master reverb
  (`fx.rs:520-541` also only checks non-finite) before the master soft clip. A Float32
  track render/bounce disables that soft clip and writes the raw value to a WAV; repeated
  huge values also overflow a reverb comb sum to `inf`, which is then zeroed at the output
  but remains in the comb store, silencing/corrupting the tail. The decoded-audio path
  (same helper name) would have clamped the same value.
- **Impact:** One buggy/third-party plug-in can put out-of-range samples in a delivered
  float WAV and permanently poison a track's reverb/delay state; the two paths disagree on
  what a sanitized sample is, so a fix applied to one misses the other.
- **Fix direction:** One shared helper with an explicit policy (e.g. non-finite → 0 and
  finite clamp to ±16, or a documented ±4/±8 plugin limit) in `daw-engine`, called at
  decode, every CLAP output, and every built-in effect input. Prove with a test CLAP effect
  emitting `1e30`/`f32::MAX` through `process_block` and a Float32 export; assert finite,
  bounded output and an undamaged reverb tail. (The prior 10-agent synthesis/09 report
  already rated this P1; it is still open at this commit.)

#### P2 — Saving a project deep-clones every track, defeating the copy-on-write design

- **Where:** `crates/daw-ui/src/project_files.rs:277-299`: `let mut saved = self.project.clone();`
  then `for track in &mut saved.tracks { let track = &mut **track; ... }`; the deref goes
  through `Shared<Track>::deref_mut` → `Arc::make_mut` (`crates/daw-core/src/shared.rs:54-57`).
- **Confidence:** Verified (Rust ownership/CoW semantics read; no runtime measurement).
- **Reachable path:** File ▸ Save / Save As on any project whose tracks are still shared
  with `saved_project`, history, or a frame snapshot (the normal state after Open, Save,
  Undo, or any edit frame). `project.clone()` is only Arc bumps, but the very next loop
  dereferences every track mutably, so each `Shared<Track>` is deep-cloned *before* any
  path is actually rewritten. The function then serializes the cloned project to a second
  full JSON string (`model.rs:1215-1219`) while the live project is still alive.
- **Impact:** Peak memory roughly doubles for the duration of Save: 16 tracks × 100k notes
  × 32 B ≈ 51 MB of notes alone (plus clips/strings/state blobs and the JSON string); at
  1M-note tracks it is hundreds of MB. Save runs on the UI thread, so this is a visible
  pause/OOM risk exactly on the large projects the `Shared` commit was meant to protect.
  The rewrite exists only to make media/plugin paths relative; tracks with no path under
  the destination are cloned for nothing.
- **Fix direction:** Do not mutate a full project copy. Either (a) collect path rewrites per
  track and clone only tracks that actually contain a path under `folder` (still
  track-granular, but bounded by referenced-media tracks), or (b) serialize through a
  wrapper that rewrites paths without owning the project. Add a test/benchmark that Saves a
  16×100k-note project and asserts a bounded allocation/peak or that only tracks with media
  are unshared; also assert the on-disk relative paths and a reopen round-trip.

#### P2 — Status-bar selection summary is O(notes × selected notes) every frame

- **Where:** `crates/daw-ui/src/status_bar.rs:220,234-238` calls
  `piano_roll.selection_summary(&project)` on every status-bar frame;
  `crates/daw-ui/src/piano_roll.rs:230-239` scans every note in the open clip and runs
  `self.selected_notes.contains(&n.id)` per note, then allocates a `Vec<u8>` of pitches.
- **Confidence:** Verified code path; frame-time impact Likely (unmeasured).
- **Reachable path:** Open any MIDI clip in the Piano Roll (the status bar is drawn every
  frame regardless of pointer movement). With no notes selected, 100k notes means 100k
  `contains` calls on an empty Vec per frame; select-all on a 100k-note clip means 10^10
  u64 comparisons per frame in this single summary, in addition to the existing paint
  loops. The summary is recomputed even while the user is not changing the selection.
- **Impact:** A dense imported clip makes the always-on status bar a primary UI-thread
  cost; select-all can freeze the app before the next paint. This is a second, independent
  `selected_notes.contains` site beyond the piano-roll paint loops already reported.
- **Fix direction:** Maintain selection membership/count/min/max incrementally when the
  selection changes (a `HashSet<u64>` or sorted `Vec` plus cached summary), or compute the
  summary only on selection change. Add a headless frame test with 100k notes/100k selected
  asserting the summary path visits O(selection) not O(notes×selection).

#### P2 — Arrangement clip previews paint every note of every visible clip each frame

- **Where:** `crates/daw-ui/src/timeline.rs:1655-1688`: for each visible MIDI clip, a full
  fold over `clip.notes` for min/max pitch, then a second full pass drawing one
  `line_segment` per note (`:1665-1688`). Clip registration happens before the visibility
  cull at `:1567-1586`.
- **Confidence:** Verified code; frame-time impact Likely (unmeasured).
- **Reachable path:** Import a dense MIDI file (the importer has no note cap —
  `daw-core/src/midi.rs:80-166`; `daw-core/src/model.rs:1550-1594` adds every parsed note)
  and open Arrangement. Each frame every visible clip does two O(notes) passes; notes are
  mapped into the whole-clip preview rect, not the visible x-range, so off-screen notes in
  a visible clip are still tessellated and discarded by the painter clip rect. A 100k-note
  clip is 100k line segments/frame; 16 such clips are 1.6M/frame before egui tessellation.
- **Impact:** Arrangement playback/edit frame rate collapses on exactly the large projects
  that also stress history/cache; the culling comment applies to clips, not to their
  contents. `register_clip` also creates an accessibility node for every clip before the
  off-screen check.
- **Fix direction:** Precompute per-clip note-preview bins when the clip changes (same idea
  as `DecodedAudio.peaks`), or cull notes by clip-local x range and merge runs; cache
  min/max pitch in the clip edit path. Add a paint-count/frame-time test at 100k notes and
  cull `register_clip` after the visibility test where focus/screen-reader semantics allow.

#### P2 — Compiled-sequence backlog behind a stalled audio callback is unbounded

- **Where:** `crates/daw-ui/src/engine_commands.rs:10,21-42` (`VecDeque<Command>` pending,
  flush only while ring slots exist; coalescing only against `pending.back()`),
  `:100-111` for the CLAP queue; `crates/daw-ui/src/main.rs:717-720` builds a new
  `PreparedSequence` whenever the sequence is dirty; `crates/daw-core/src/model.rs:2058-2146`
  compiles all clips/notes and clones automation; `crates/daw-engine/src/graph.rs:30,1218`
  drains the 512-slot command ring in one callback.
- **Confidence:** Verified mechanisms; Likely stall/memory impact (no callback-stall run).
- **Reachable path:** Drag notes/clips/automation in a large project while the audio
  callback is stalled or slow (device hiccup, 512-slot ring full, CLAP process block).
  Every dirty frame sends a `SwapPreparedSequence`; a `SetTrack*`/`NoteOn`/`NoteOff` between
  frames defeats the back-coalescing, so each pending frame can retain a separate
  whole-project event Vec + HashMap index (a 1M-note project is roughly tens of MB per
  snapshot). The UI backlog has no capacity or byte budget and no back-pressure signal to
  the editors.
- **Impact:** A transient audio stall turns a drag into unbounded UI-thread memory growth and
  then a spike of 512 whole-sequence swaps when the callback recovers; no telemetry counter
  or user-visible indication. On a healthy engine the same per-frame compile is the
  drag-time UI cost reported by the prior perf audit.
- **Fix direction:** Coalesce any queued `SwapPreparedSequence` (scan/replace, not only the
  back), cap the pending queue by count/bytes and surface drops, and sync sequence state at
  a throttled rate during gestures with a final sync on release. Test with a capacity-1 ring
  and interleaved commands: N drag frames ⇒ at most one pending swap; add a memory bound
  check for a synthetic 1M-note sequence.

#### P2 — CI never compiles the declared backends, macOS, or the release CLAP bundle

- **Where:** `.github/workflows/ci.yml:16-17` (Ubuntu/Windows only), `:21` floating
  `dtolnay/rust-toolchain@stable`, `:30-32` (fmt/clippy/test with default features);
  `crates/daw-engine/Cargo.toml:7-13` declares `asio/jack/pipewire/realtime/realtime-dbus`;
  `crates/daw-ui/Cargo.toml:17-22` forwards them. macOS code exists at
  `crates/daw-engine/src/clap_host.rs:177-183`, `crates/daw-ui/src/app_settings.rs:12-14`,
  `crates/daw-ui/src/project_files.rs:1102-1107`.
- **Confidence:** Verified for CI contents; feature/macOS breakage Likely (the parent did not
  run feature builds; prior local checks at this tree passed `--all-features`, but that is
  not CI).
- **Reachable path:** A PR can change `cpal` usage or a `cfg(feature)` path and still pass
  all three default-feature jobs. `cargo build --release -p overdaw-clap` (the shipped
  `OverDAW.clap`) and `scripts/build-overdaw-clap.*` are never exercised; a release-only
  cdylib/link failure or an entry-export regression reaches users under a green gate.
- **Impact:** Advertised audio backends, macOS users, and the standalone product can break
  undetected; the default-feature gate gives false confidence. No toolchain/MSRV pin means
  a floating rustfmt/clippy update can flip an unchanged tree red.
- **Fix direction:** Add a Linux `--all-features` check (install JACK/PipeWire/dbus headers
  as needed), a Windows ASIO job only where the SDK is provisioned (otherwise document the
  blind spot), a macOS `cargo check --workspace`, and a release `-p overdaw-clap` build +
  a load/enumerate smoke test (`clap-validator` if available). Pin `rust-toolchain.toml`
  and declare `rust-version`; run the gate with `--locked` (or state why not).

#### P2 — High-risk lifecycle modules have zero tests; the regressions they would miss are known

- **Where / evidence:** per-file `#[test]` counts (source): `daw-engine/src/host.rs` 0/288
  lines; `daw-ui/src/plugin_worker.rs` 0/231; `clap_sync.rs` 0/308; `media.rs` 0/310;
  `keyboard_input.rs` 0/339; `audio_settings.rs` 0/254; `tempo_lane.rs` 0/265;
  `track_inspector.rs` 0/674; `command_palette.rs` 0/242; `status_bar.rs` 0/367;
  `midi_input.rs` 0/65; `capture.rs` 0/120 (dev-only). `project_files.rs` has 2 tests and
  `recording.rs` 2; `daw-ui` has 67 tests total, so most UI logic is untested.
- **Confidence:** Verified counts; each pair is the concrete failure that would escape.
- **Reachable path / regression pairs:**
  - `host.rs`: sample-format fallback (`:187-211`) — a device whose default format is
    unsupported but which offers I16/I32 makes the app report “audio offline” instead of
    selecting the supported range; no test/device fixture.
  - `plugin_worker.rs`: scan/render watchdog (`:33-79,188-230`) — a child that sleeps past
    the 15 s scan deadline must be killed; `--render-wav` has **no** deadline/cancel
    (`:180`), so freeze/bounce can hang forever. The scan path is correct but untested.
  - `clap_sync.rs`: restart/reactivation ordering (`:45-120,167-307`) — a plug-in that
    requests restart while live can leave a slot with `SetNode`/garbage ordering wrong; no
    test, and a restart returning the wrong instance is only caught at runtime.
  - `media.rs`: session-stale replies (`:169-201`) — after Open/New, an old decode reply must
    not insert a clip into the new project; only the `session` check implements it and no
    test exercises the race.
  - `keyboard_input.rs`: QWERTY on/off pairing and focus loss (`:80-131`) — a missed
    `key_released` produces stuck notes; no synthetic-input test.
  - `tempo_lane.rs`: `apply_edit` insert/delete/normalize (`:220-237`) — duplicate/misplaced
    tempo points or an unretimed audio clip; no test for the point-editing path (only the
    UI-independent `tap_tempo`/transport helpers are tested elsewhere).
  - `track_inspector.rs`: instrument swap/automation-lane retention (`:315-398,664-668`) —
    slot-0 lanes are dropped on a swap (good) but no test pins the policy, and the
    unconditional `active_track_mut` at `:122` adds the CoW cost on every draw.
  - `project_files.rs`: no test for `resolve_project_paths`/`finish_save` relative media
    round-trip (`:275-323,1122-1151`); a move of the project folder can produce wrong/
    missing media with no failing test.
  - `daw-plugins/src/lib.rs:184-206`: the param-table test loops only Drums/FmKeys/Chorus/
    Compressor, omitting `Reverb::INFO` and `Delay::INFO` even though both are in the
    factory (`:90-97`). A duplicate param ID or out-of-range default in either kernel
    would pass, and `overdaw-clap` exposes those IDs to foreign hosts; `fully_wet_state`
    only exercises Reverb.
- **Impact:** `cargo test` stays green while the worker timeout, session race, restart
  ordering, focus/pairing, and path-portability contracts regress.
- **Fix direction:** Extract pure helpers and add the cheapest tests first: fake-child
  timeout test, session-stale media test, keyboard pairing synthetic test, tempo lane
  insert/delete test, path save/reload fixture, and a `clap_sync` restart test using the
  existing fake CLAP entries. Device-only tests stay `#[ignore]` but get one CI-adjacent
  smoke job.

#### P2 — Free-plugin installer can destroy a working install and executes unverified downloads

- **Where:** `scripts/install-free-clap-plugins.ps1:46-47` puts `GITHUB_TOKEN` in the shared
  `$headers`; `:67` and `:90` pass the same headers to asset URLs; `:77-78` deletes the
  destination before copying the replacement; `:88-92` downloads an `.exe` to a predictable
  temp name and runs it without checking exit status. `scripts/build-overdaw-clap.sh:11-14`
  and `.ps1:13` hard-code `target/release` (ignores `CARGO_TARGET_DIR`) and overwrite the
  installed `.clap` in place. No `Get-FileHash`, SHA-256, or Authenticode check exists.
- **Confidence:** Verified by reading all three scripts; token-forwarding across the GitHub
  asset redirect remains Unknown (PowerShell-version dependent), but the destructive copy
  and unchecked installer are unconditional.
- **Reachable path:** Rerun the documented installer when a working plug-in already exists,
  with a transient download/expand/copy failure: the old destination is gone and the new
  one absent. With `-IncludeInstallers`, a failed installer still counts as installed; a
  compromised release matching the asset regex runs with user privileges. If
  `GITHUB_TOKEN` is set for rate limits, it is attached to the asset request as well
  (whether PowerShell forwards it across the release redirect is version-dependent, so the
  credential-leak half is Unknown; the token is definitely sent to github.com for the API
  and asset URLs).
- **Impact:** Loss of a working plug-in installation; supply-chain code execution; a
  successful `cargo build` can still fail at `cp` under a custom target dir; an installed
  bundle can be replaced while a host has it mapped.
- **Fix direction:** Download to a GUID temp file, verify a pinned SHA-256 in the manifest
  (and signature for `.exe`), copy into a staging directory, then atomically replace with a
  backup; check `Start-Process -PassThru ... ExitCode`; send `Authorization` only to
  `api.github.com`; honor `CARGO_TARGET_DIR` or resolve the artifact via `cargo metadata`;
  stage the `.clap` before replacing. Add a tampered-hash fixture and a failing-copy test.

#### P2 — No central focus/consume dispatcher: one arrow press both seeks and navigates

- **Where:** `crates/daw-ui/src/timeline.rs:2236-2244` (ruler-focused ArrowLeft/Right uses
  `key_pressed_once` and only sets `out.seek_tick`) and `:2713-2721` (`navigate_clips` later
  in the same `ui()` call uses the same raw scan); `crates/daw-ui/src/main.rs:2663-2671`
  (`key_pressed_once` scans `input.events`, ignoring egui consumption and widget focus).
- **Confidence:** Verified code path; exact keyboard feel Likely (needs a manual focus run).
- **Reachable path:** Click the arrangement ruler (it takes focus), then press ArrowLeft/
  ArrowRight. The ruler handler schedules a seek; `owns_shortcuts` is true (editor focus
  Timeline), and `navigate_clips` then selects/moves the previous/next clip on the same
  event because neither handler consumes the key. A focused non-editor widget (e.g. a
  slider) is similarly invisible to the raw scan; this is the same class the prior UI lens
  found for the CLAP parameter window.
- **Impact:** A single key press moves the playhead and changes the clip selection (and
  Alt+arrow can move the clip), an easy-to-miss edit while navigating; focus ownership
  remains unenforceable because every pane re-reads raw events.
- **Fix direction:** One consume-based dispatcher per frame (innermost dialog/control →
  focused editor → transport), or gate editor shortcuts on egui's focused widget and
  consume the event. Add tests: ruler focused + ArrowRight ⇒ seek only; slider focused +
  ArrowRight ⇒ value only; CLAP parameter window focused + ArrowRight ⇒ parameter only.

#### P3 — grouped architecture/build hygiene (examined, lower risk)

- **`daw-engine` has no API boundary:** `crates/daw-engine/src/lib.rs:5-16` makes every
  module `pub` (only `tempo_clip` is private) while the root re-exports a curated subset;
  `daw-ui` uses `daw_engine::clap_host::…` at 16 sites (`engine_commands.rs:4,193`,
  `plugin_worker.rs:96,190,202`, `clap_sync.rs:9`, `clap_ui.rs:10,47,219,363`,
  `main.rs:401,772`, `project_files.rs:1126,1170`, `track_inspector.rs:4,355`) for symbols
  never re-exported at the root (`ClapPluginRole`, `ClapTrackCommand`, `LoadedClapPlugin`,
  `builtin_clap_plugins`, `BUILTIN_BUNDLE_PATH`, `is_builtin_bundle`, `scan_clap_plugins_in`,
  `clap_bundle_paths`, `builtin_return_effect`). A rename/split breaks six UI files with no
  compile-time facade; several root re-exports (`Sequencer`, `StereoDelay`, `ClapAudioNode`,
  `scan_clap_plugins`, …) have no in-workspace consumer. Re-export the used surface and make
  unexported modules `pub(crate)`. Proof: `cargo check --workspace` + grep
  `daw_engine::clap_host` in `daw-ui` → 0 after the change.
- **`clack-extensions` is not workspace-pinned:** `crates/daw-plugins/Cargo.toml:10` repeats
  `version = "0.2"` while the root owns the version at `Cargo.toml:29`. A future root bump
  can resolve two 0.2.x/0.3 versions for host vs plug-in sides and split the trait/entry
  types. Use `clack-extensions.workspace = true` with local features.
- **Every engine preallocates ~40–44 MiB of latency delay lines:** `graph.rs:49,106-108`
  gives each of 16 `TrackChannel`s three `CompensationDelay`s (65,536 + 131,072 + 131,072
  frames × 8 B = 2.62 MB/channel); `TrackMixer::new` builds all 16 (`:218-220`), plus the
  metronome's 262,145-frame line (`metronome.rs:69`), master delay/reverb. This is paid even
  for the one-track empty project and again in the export subprocess. Size the delay lines
  lazily from the actual maximum chain latency, or share one allocation per channel family;
  measure RSS on the empty project.
- **`MAX_PARAMS` is not compile-time enforced:** `daw-plugins/src/framework.rs:436-438`
  indexes `self.params[index]` (array length 16) for `0..K::INFO.params.len()`; the only
  guard is a runtime test over four of the six kernels (`lib.rs:184-206`). A new kernel
  with >16 params panics on the audio callback (`index out of bounds`) rather than failing
  the build. Add a `debug_assert`/constructor check in `BuiltinProcessor::activate` (or a
  const assertion on each concrete kernel) and include Reverb/Delay in the test.
- **Theme blanket dead-code suppression:** `crates/daw-ui/src/theme.rs:13`
  `#![allow(dead_code)]` plus per-item allows at `:398,410,413,1447,1458` hides widgets lost
  in the M3 port; 2,835 lines with 9 tests (tokens/contrast only). Drop the module-wide
  allow and keep justified per-item allows.
- **`inputs_listed` is a one-way latch:** set at `crates/daw-ui/src/audio_settings.rs:115`,
  never reset on backend/device change or Refresh (`:86-98`); after a backend switch the
  Input dropdown still lists the old backend's devices and selecting one fails with only a
  transient status. Reset it in `start_audio_device`/Refresh and add a backend-switch test.
- **Docs/metrics drift:** `.opencode/skills/daw-deep-analysis/references/architecture-map.md:3`
  says ~58k LOC (actual 47,419) and `:12` lists non-existent Eq/Limiter/Sampler/presets; the
  in-skill `metrics.ps1` uses Windows-only `-match "\\$crate\\"` and `'\'` paths and fails on
  Linux pwsh. The committed/untracked audit docs also carry stale tree/test counts. Re-run
  the inventory at the commit that includes the report.
- **No integration tests/benches/examples/doc-tests:** `find` has no `tests/`, `benches/`,
  or `examples/` dirs in any crate and zero doc examples. Cross-crate contracts (project →
  export → decode, `overdaw-clap` entry loading) are only covered by inline unit tests; a
  `cargo build -p overdaw-clap` smoke test or a `tests/` round-trip would catch the next
  API/bundle break.

### Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Crate boundaries & dependency direction | Healthy (surface wide) | core→no driver/UI, engine→core+plugins, ui→core+engine, no cycles; every engine module is `pub` and UI reaches internals (P3). |
| God-files | At risk | `timeline.rs` 5,650 / `piano_roll.rs` 3,441 / `main.rs` 3,024 carry the per-frame note scans, focus scatter, and frame-undo protocol; `graph.rs` is test-heavy and RT-safe. |
| Build & CI | At risk | Default-feature gate green (215/1); features, macOS, release cdylib, and scripts are never compiled (P2). |
| Tests | At risk | 216 attrs but 20 zero-test files, including host/worker/sync/media/keyboard/settings (P2). |
| Perf & scalability (UI) | At risk | Save CoW clone (P2), status-summary O(N×S) (P2), arrangement O(all notes)/frame (P2), history labels/undo and TempoMap rebuilds per frame (still open). |
| Perf & scalability (engine) | At risk | Fixed ~40 MiB latency buffers; unbounded command backlog with whole-sequence payloads (P2). |
| Scripts & packaging | At risk | Destructive install, unverified downloads, hard-coded target dir, token forwarding (P2). |
| Public API | At risk | No engine facade; long-path UI imports and unused exports (P3). |

### Prior audit re-verification

Both checked-in `DEEP_ANALYSIS-2026-12-08.md` / `-codex.md` and the `audit/2026-12-08/*`
reports audit **f8258ab**, 36+ commits ahead of this tree. I verified by file/feature presence:
`note_fx.rs`, `loudness.rs`, `sampler.rs`, `presets.rs`, groups, looped/warped clip fields,
stem export, take lanes and Save Take As do **not** exist here. Items below are against
`9dbdb8e`; "Obsolete" is not "Done".

| Prior claim group | Verdict at `9dbdb8e` |
| --- | --- |
| Looped-clip retime/repeats, section ops destroying loops, warp splits, Note FX identity/arp, Sampler slices/limits, Groups/EnvFollower/sidechain, Return stems, Touch/Latch, stem normalization, master-FX removal, Save-Take-As overwrite | **Obsolete** — feature/files absent (grep + file inventory). |
| In-progress take invisible to project guards; guard-Save / undo during recording loses the take | **Still open** — `project_files.rs:197-204,502-543` only checks `is_dirty || gesture_in_progress`; `main.rs:881-936` has no session check; `recording.rs:32-48,391-421`. |
| Take written non-atomically to final path; write failure drops PCM | **Still open** — `audio_input.rs:388-407` `WavWriter::create` on destination; `recording.rs:673-680` drops `samples` on error; no park/retry. |
| In-process live third-party CLAP; no isolation/catch_unwind | **Still open** — `clap_host.rs:752` unsafe load, `:1525-1545` process on callback; no catch_unwind; scan/render are subprocesses. |
| Hardware All-Notes-Off / CC64 never correctly reaches CLAP instruments | **Still open** — `graph.rs:1199-1212` clears synth damper/held notes only; `:1179-1188` CC64-down armed-only; `midi_in.rs:82`. |
| Engine/UI command and render queues drain without budget/backpressure | **Still open** — `graph.rs:1149,1218,1416` while-pop; `engine_commands.rs` unbounded VecDeque; P2 above. |
| CI feature/macOS/release-cdylib blind spots | **Still open** — `.github/workflows/ci.yml:16-17,30-32`. |
| `sanitize_sample` contract divergence | **Still open** — `audio_file.rs:226-232` vs `clap_host.rs:1665-1667` (P1). |
| Unbounded project/MIDI/clipboard ingestion and decoded-cache memory | **Still open** — `model.rs:1223-1226`, `midi.rs:180-182`, `audio_file.rs:150-155,286-395`; no aggregate budget. |
| Zero tests in worker/sync/media/host/keyboard/settings modules | **Still open** — counts above (P2). |
| Installer destructive copy / unverified assets / hard-coded target dir | **Still open** — scripts lines above (P2). |
| `clack-extensions` unpinned; `metrics.ps1` Windows-only; theme dead-code blanket; docs drift | **Still open** — P3 above. |
| Mixer frozen-rack interactivity, slot-0 modulator remap, non-recordable auto-arm, inactive-take relink | **Done (equivalents)** — `track_inspector.rs:67-79` short-circuits frozen; `:389-393` drops slot-0 lanes on swap; `recording.rs:304-328` rejects Return/Frozen; `media.rs:270-287` rewrites every referencing clip. |
| `AUDIT_FINDINGS.md` | **Not present** in this tree; not verified. |

### Recommended sequence

1. **Sample sanitation (P1):** one shared clamp/finite policy at decode, CLAP output, and
   effect inputs; test `1e30`/`f32::MAX` through a test effect and Float32 export.
2. **Cheap UI-thread wins (P2):** cache the per-clip note preview (arrangement), maintain an
   incremental selection summary (status bar), and stop rebuilding `TempoMap`/undo labels
   every frame. These are independent and each has a headless test path.
3. **Save path (P2):** rewrite only tracks that need path changes, or serialize through a
   path-rewriting wrapper; test a 16×100k-note save's peak allocation and a reopened project.
4. **Back-pressure (P2):** coalesce any queued sequence swap, cap the UI backlog by
   count/bytes, and throttle sequence compilation during gestures; test a stalled ring.
5. **Gate (P2):** add feature/macOS/release-cdylib jobs, pin the toolchain, and fill the
   highest-value test gaps (worker timeout, media session race, keyboard pairing, tempo
   lane, save-path round-trip) before the next large refactor.
6. **Packaging (P2):** stage/verify installer assets and honor `CARGO_TARGET_DIR`.
7. **Architecture cleanup (P3):** prune the engine's `pub` surface and add the used root
   re-exports; size latency buffers lazily; drop the theme dead-code blanket. Sequence the
   god-file splits (timeline/piano_roll/main) after the P1/P2 fixes so their tests move with
   the code.

### Not checked

- No `cargo fmt`/`clippy`/`test`/feature/release command was run by me (parent owns the
  shared target); the gate figures are read from `/tmp/opencode/gates.log`. I did not
  independently reproduce the 215/1 count beyond the source `#[test]` inventory (216 attrs).
- No Windows/macOS build, no `--features asio/jack/pipewire/realtime*` compile, no runtime
  device/JACK/PipeWire/ASIO open, no release/LTO/MSRV build. Feature breakage is Likely, not
  proven.
- No manual GUI/listen/DPI/150% pass; no frame-time profiler, allocation profiler, or RSS
  measurement. All per-frame/per-save magnitudes are analytical (`Likely`), not measured.
- No crash/disk-full fault injection, fuzzing (project JSON/SMF/audio), `cargo-udeps`, or
  `cargo audit`; no semantic audit of `Cargo.lock` or plugin binaries. `metrics.ps1` was not
  run (Windows-oriented; Linux equivalents used). `.ttf` glyph contents were not audited.
- The primary checkout's working tree contains other agents' untracked reports; no tracked
  file was modified, and no pre-existing report was treated as a verified result.

### Appendix — inventory and metrics

`wc -l` per source file (all 60 under `crates/`):

```text
daw-core (10 files, 6,209 lines)
  818 command.rs      76 file_io.rs      457 history.rs      87 intervals.rs
   43 lib.rs         407 midi.rs        3166 model.rs       116 shared.rs
  471 tempo.rs       568 time.rs

daw-engine (14 files, 13,019 lines)
  447 audio_edit.rs   700 audio_file.rs   483 audio_input.rs 3028 clap_host.rs
 1094 export.rs       816 fx.rs          3287 graph.rs       288 host.rs
   45 lib.rs         359 metronome.rs     364 midi_in.rs     1278 sequencer.rs
  646 synth.rs        184 tempo_clip.rs

daw-plugins (9 files, 2,260 lines)
  107 chorus.rs      112 compressor.rs    118 delay.rs        357 drums.rs
  164 dsp.rs         600 framework.rs     234 keys.rs         396 lib.rs
  172 reverb.rs

daw-ui (26 files, 25,925 lines)
  167 app_settings.rs 254 audio_settings.rs 120 capture.rs    308 clap_sync.rs
  813 clap_ui.rs     542 clipboard.rs     251 clip_edit.rs    303 clip_process.rs
  242 command_palette.rs 212 engine_commands.rs 339 keyboard_input.rs 3024 main.rs
  310 media.rs        65 midi_input.rs    1682 mixer.rs       3441 piano_roll.rs
  231 plugin_worker.rs 1264 project_files.rs 986 recording.rs 367 status_bar.rs
  265 tempo_lane.rs  2835 theme.rs        5650 timeline.rs    674 track_inspector.rs
  368 track_render.rs 1212 transport.rs

overdaw-clap (1 file, 6 lines)
    6 lib.rs

Total: 60 files, 47,419 lines.
```

Tests per crate (source attrs / run): daw-core 56/56; daw-engine 81 attrs/80 run + 1
ignored (`audio_input.rs:465` device test); daw-plugins 12/12; daw-ui 67/67;
overdaw-clap 0/0. 216 attrs, 215 run, 1 ignored, 0 doc-tests. Zero-test files: 20
(`daw-core/lib.rs`, `daw-engine/lib.rs`, `daw-engine/host.rs`, five plugin kernels,
`daw-ui/{audio_settings,capture,clap_sync,command_palette,keyboard_input,media,midi_input,
plugin_worker,status_bar,tempo_lane,track_inspector}.rs`, `overdaw-clap/lib.rs`).

Pattern counts (whole workspace / production-only spot checks): `unsafe` 10 lines (2
production `PluginEntry::load` sites, `clap_host.rs:317,752`); `.lock()` 4 (MIDI handoff,
`midi_in.rs:126,130,282,283`, all `try_lock`/non-RT); `assert_no_alloc` 25 sites; no
`TODO/FIXME/XXX/HACK`; 497 `unwrap`/42 `expect` mostly tests, with production sites read
in context. Manifest inventory: root `Cargo.toml` 36 lines, five crate manifests, tracked
`Cargo.lock` (529 packages, one `clack-*`/`cpal`/`rtrb` version each, structurally checked).
CI: `.github/workflows/ci.yml` 32 lines. Scripts: 3 files. Plugins: README + valid JSON
manifest (17 entries).

## Agent 10 — Adversarial / fresh eyes

- **Mode / scope:** `full` (checklists 1–9) with an adversarial, cross-cutting lens (lifecycle state machines, concurrency, data safety, untrusted input, numerics) and an independent `verify` of every prior P0/P1. Read-only: no source or config changed.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"), branch `polish/m3-ui-followups`. Working tree dirty only with untracked `.opencode/`, the root `DEEP_ANALYSIS-2026-12-08*.md` files, and `audit/` (pre-existing; other agents' in-progress files in `audit/2026-12-08-10agent/` were not used as evidence).
- **Commands run:** none — the parent owns `cargo` and the shared `target/`. I did not run `fmt`, `clippy`, `test`, or a build. All conclusions are static reads plus the egui/clack-host dependency source where the repo's behaviour depends on their contracts. The prior synthesis' parent-run gate (215 passed, 1 ignored; fmt/clippy clean) is recorded there, not re-run here.
- **Metrics:** `scripts/metrics.ps1` is Windows-only and was not run. A bash inventory is in the appendix; all 60 `.rs` files, six `Cargo.toml`s, CI, scripts, manifests and root docs were read.

### Executive summary

The first-party audio callback and the core timing/PDC arithmetic are still the strongest parts of this branch; the project/export write cores are genuinely staged and atomic. The risks remain in lifecycles the atomic core does not cover: an in-progress take is invisible to every project/undo/save guard and lives RAM-only until Stop (P0-1/P0-2), a freeze can panic a clip-process completion on the UI thread (P1-1), and load still silently truncates then marks the result clean (P1-2). Two prior P1s were omitted from the synthesis and are still open at `9dbdb8e`: CLAP nodes are torn down by dropping the engine on the UI thread during a device switch (P1-5), and held Space/Ctrl+Z repeat because global shortcuts use `consume_key` (P1-6). I also found a real automation timing error under mixed plugin latencies (P1-8) and confirmed the known focus-routing defect (P1-7). **Single most important next fix:** put `recording.session.is_some()` into `request_project_action`, the window-close guard, and `perform_undo`/`perform_redo`/`jump_history`, and make a successful guard-Save finish the take before saving.

### Findings

Ordering: P0 → P3. One block per issue. A prior-reported issue is explicitly marked **still open** rather than presented as new; anything absent from this tree is in the verdict table, not in Findings.

#### P0-1 — Live take is invisible to project/close/save/undo guards; ordinary clicks lose it

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` checks only `is_dirty || gesture_in_progress`), `:325-340` (close poll checks dirty/gesture/export only), `:253` (`replace_project` sets `recording.session = None`), `:275-323` (`finish_save` never finishes a take); `crates/daw-ui/src/main.rs:881-936` (undo/redo/history jump, no session check), `:1282-1294` and `:1895-1912` (record/stop paths); `crates/daw-ui/src/recording.rs:391-477` (`finish_recording` consumes the session), `:617-721`.
- **Confidence:** Verified — static trace of the guard predicates, every project action, and both finish paths. The prior synthesis lists this as P1-1/P1-2; under the template's severity guide (data loss) it is P0.
- **Reachable path:** save a project clean → Record (MIDI or audio; take lives only in `RecordSession`, never marks dirty) → Ctrl+S (`keyboard_input.rs:56`) or File ▸ Save, **or** File ▸ New/Open/Demo, a dropped `.json`, the window X, or Undo/Redo/History. The guard sees a clean project and applies the action immediately. If the project was dirty, the guard's Save writes the pre-take `self.project` clone, sets `saved_project`/`is_dirty=false` (`project_files.rs:303-308`), and then applies the action; every choice except Cancel loses the take.
- **Impact:** unrecoverable loss of a just-performed take through the exact dialogs that exist to protect unsaved work; no status message when the eventual `add_clip`/`add_audio_clip` fails (MIDI `recording.rs:452-476` returns `false`; audio `:690-698` returns `false` after the WAV was written).
- **Fix direction:** include `self.recording.session.is_some()` in `request_project_action` and the close predicate; guard-Save must `finish_recording(true)` through the normal before-snapshot wrapper (`main.rs:1282-1294`); refuse undo/redo/jump-with-session with a status (reuse the track-delete guard at `main.rs:2126-2129`); always set a status when finish-insert fails. Test: clean project + live session → New prompts and leaves the session/take intact; Ctrl+S mid-take is either blocked or commits the take.

#### P0-2 — Takes are RAM-only and written non-atomically; disk-full/kill at Stop loses the performance

- **Where:** `crates/daw-ui/src/recording.rs:40-48` (`AudioTake.samples: Vec<f32>`), `:662-680` (name chosen by `!exists()` scan, then `write_recording_wav` to the final path), `crates/daw-engine/src/audio_input.rs:388-407` (`hound::WavWriter::create(path, spec)` directly on the destination, per-sample writes, no staging), `crates/daw-ui/src/recording.rs:391-394` (`session.take()` before the write).
- **Confidence:** Verified — static read; the existing `file_io` core is staged (`daw-core/src/file_io.rs:29-37`) and is not used on this path.
- **Reachable path:** record a long take → disk full/quota/permission change/process kill during Stop, or crash during the take. `WavWriter::create` truncates the final name; on write error `finish_audio_take` returns `false` and drops `samples` with no retry. A crash during recording loses the entire RAM buffer; recovery snapshots serialize only `Project` and only while dirty (`project_files.rs:379-391`), so they cannot contain a take.
- **Impact:** lost performance and a plausible-looking truncated WAV; long takes also consume RAM unbounded (~1.4 GB/hour at 48 kHz stereo f32).
- **Fix direction:** stage through `AtomicFile` with no-clobber commit and a `BufWriter`; park failed PCM for retry; stream long takes to a staging WAV. Prove with fault injection: destination remains byte-identical after a forced failure, and the parked take can be retried.

#### P1-1 — Clip processing panics if its track is frozen during the render (still open)

- **Where:** `crates/daw-ui/src/clip_process.rs:199-214` — staleness uses `Project::audio_clip` (which does **not** filter frozen tracks, `model.rs:1658-1663`), then `audio_clip_mut(...).expect("checked clip")` (which does filter frozen, `model.rs:1666-1672`); `crates/daw-ui/src/track_render.rs:73-136` starts a freeze without checking `clip_process`.
- **Confidence:** Verified — the two accessors differ by exactly the frozen filter; the freeze path leaves the original `audio_clips` retained under `track.frozen` (`model.rs:514-516`), so the first check succeeds and the second returns `None`.
- **Reachable path:** select an audio clip → Process Audio ▸ Reverse/Normalize/Pitch (worker runs seconds) → freeze that track from the track menu before the worker completes → next `poll_clip_process` panics on the UI thread.
- **Impact:** application crash; unsaved edits since the last save/recovery can be lost, and the processed temp file is orphaned.
- **Fix direction:** treat `None` as stale (drop temp, count it) or block freeze while `clip_process.is_some()`. Test: start a process job, freeze between request and poll, assert no panic and the original clip is unchanged.

#### P1-2 — Opening a project silently truncates it and marks the truncated result clean (still open)

- **Where:** `crates/daw-core/src/model.rs:830-850` (`Project` has no schema `version`); `:970-1196` (`sanitized` truncates tracks at `:971`, effects at `:1115-1119`, param lanes at `:1138`, clears return clips/audio/frozen/instrument/sends at `:1145-1153`, demotes excess returns *after* clearing at `:1155-1164`); `crates/daw-ui/src/project_files.rs:216-224` (load), `:232-265` (`replace_project`), `:249-251` (`saved_project = project.clone()`, `is_dirty=false`).
- **Confidence:** Verified — code path and post-load clean-state assignment.
- **Reachable path:** open a project saved by a build with a higher ceiling (the sibling `f8258ab` line) or hand-edit/import JSON over the limits (17+ tracks, >4 inserts, >4 returns, >8 lanes). `sanitized` drops data with no report; `replace_project` treats the result as the clean saved state, so the next save makes the loss permanent. Unknown enum variants fail the whole load instead; unknown fields are silently dropped by serde.
- **Impact:** silent, permanent arrangement loss on a routine Open.
- **Fix direction:** `sanitized` returns a drop report; surface counts in the Open status and mark a repaired load dirty; add a `version` field (default 1, warn when newer than supported). Test: a 17-track JSON loads with a warning, is dirty, and a second Save preserves the report.

#### P1-3 — Hardware All-Notes-Off/CC123 leaves CLAP sustain latched; built-ins ignore CC64 (still open)

- **Where:** `crates/daw-engine/src/graph.rs:1199-1212` (hardware `LiveMidiEvent::AllNotesOff` clears the built-in damper and sends note-offs only for still-held `midi_held_track` pitches; no CLAP choke/CC64), contrast the UI panic at `:1231-1234` → `clap_host.rs:1398-1418` (choke + CC64-up); hardware CC64-down is sent to the armed track only at `graph.rs:1178-1189`, while note-offs are routed to `midi_held_track` at `:1167-1176`; `daw-plugins/src/framework.rs:528-569` has no CC64 case (only CC120/CC123), so a built-in CLAP instrument ignores pedal even when the host sends it.
- **Confidence:** Verified for the routing and missing CC64 handling; audible outcome Likely.
- **Reachable path:** hold a sustain-pedal note on a CLAP instrument → release the key (the plugin latches it) → hardware CC123/CC120/0xFF. The synth damper clears and live held keys are released, but the plugin has already latched the released note and receives no pedal-up/choke; it rings until the pedal is lifted or the UI panic is used. Arm-switch between note-on and pedal-down misroutes sustain because CC64-down follows `armed_id`.
- **Impact:** the emergency stop fails for precisely the stuck-note case; mounting FM Keys breaks a working sustain workflow.
- **Fix direction:** on hardware All-Notes-Off, send per-instrument latched note-offs + CC64=0 without choke (sequencer notes must survive; cf. `graph.rs:2479-2519`); broadcast CC64-down to tracks owning live pitches; add a damper latch in the framework. Test CC64 + key-up + hardware CC123 → silence, sequenced drone untouched.

#### P1-4 — Live third-party CLAP runs in-process on the audio thread with no panic isolation (still open)

- **Where:** `crates/daw-engine/src/clap_host.rs:752` (`unsafe { PluginEntry::load(&path) }` in the UI process), `:1525-1545` (`ensure_processing_started`/`process` on the callback, reached from `graph.rs:687-705` / `host.rs:279`), `:1529` (`start_failed` latched and never reset), `:493` (`log_issue_count` has no callers); `crates/daw-engine/src/graph.rs:1415-1481` (CLAP command drain); no `catch_unwind` anywhere in the workspace (grep: zero hits). Scan (`plugin_worker.rs:202-219`) and export are subprocess-isolated; live load/process is not.
- **Confidence:** Verified mechanism; crash/hang likelihood depends on the plug-in.
- **Reachable path:** mount any external `.clap` / open a project that references one; native `start_processing`/`process`/`stop_processing`, state load, parameter enumeration and the native GUI all execute in the DAW process. A segfault/hang kills or wedges the app; a panic unwinds through the callback. A returned start error leaves the node silent until remount (`start_failed`), with no UI badge.
- **Impact:** one buggy plug-in can lose unsaved edits (recovery bounds, not prevents) or freeze playback.
- **Fix direction:** interim `catch_unwind` around load/process/start/stop and UI state calls, node silent + rack badge on failure, surface `start_failed`/log counter, retry on reactivation; long-term out-of-process hosting. Test with a test plug-in that panics in `process` and one that returns start failure.

#### P1-5 — Device switch/teardown drops mounted CLAP nodes on the UI thread without an audio-thread stop (prior A1 P1; omitted from synthesis)

- **Where:** `crates/daw-ui/src/main.rs:615-630` — `start_audio_device` sets `self.audio_host = None` (drops the CPAL stream and callback-owned `AudioEngine` with every still-mounted `ClapAudioNode`), then `self.channels = None`, `self.clap.mounted.clear()`, `self.clap.instances.clear()`; contrast the correct retirement path `crates/daw-ui/src/clap_sync.rs:16-43` + `clap_host.rs:1577-1591` (`stop_processing` then `deactivate_node`), which only handles nodes already returned through `clap_garbage_rx`. Same sequence in `Drop for DawApp` (`main.rs:242-255`).
- **Confidence:** Verified for the code sequence and clack-host 0.2.0 contract (read `~/.cargo/registry/.../clack-host-0.2.0/src/plugin/instance.rs:232-249` and `plugin.rs:392-400`): a started processor is dropped without `stop_processing`; `PluginInstanceInner::drop` auto-deactivates only when it is the sole Arc owner, and `deactivate_with` then calls the plug-in's `stop_processing` on the UI thread. If the engine/stream is dropped asynchronously and still holds an Arc, the instance is deliberately leaked instead. Unknown whether a given third-party plug-in crashes on the main-thread call.
- **Reachable path:** Audio & MIDI Settings → change backend/output, or Reconnect (`audio_settings.rs:51-53,81-83,95-98`), or quit, with external CLAP plug-ins mounted. Nodes already in `clap_garbage_rx` are correct; still-mounted nodes are not.
- **Impact:** thread-rule violation, possible crash/undefined native state, or a leaked plug-in instance on device switch/quit.
- **Fix direction:** before `audio_host = None`, enqueue `SetNode{None}` for every mounted slot, pump the engine until each node arrives in `clap_garbage_rx` (where `retire_clap_garbage` calls `stop_processing` on the audio thread), then drop the stream and deactivate the instances. Test with the existing lifecycle test plug-in asserting `start_processing`/`stop_processing`/`deactivate` order and thread, plus a manual device switch with an editor open.

#### P1-6 — Held Space/Ctrl+Z/Ctrl+T repeat: playback flickers and history/tracks flood (prior A6/A7 P1; omitted from synthesis)

- **Where:** `crates/daw-ui/src/keyboard_input.rs:48-65` — global redo/undo/save and Space use `input.consume_key(...)`, which egui 0.38 documents as including key-repeat events (`egui-0.38.0/src/input_state/mod.rs:743-754`); `:36` and `timeline.rs:2637` likewise use `consume_key` for Ctrl+T/Ctrl+Shift+D. The repeat-safe helper `main.rs:2663-2670` (`key_pressed_once`) filters `repeat: false` but is not used for these global shortcuts.
- **Confidence:** Verified — API behaviour read from the exact egui version in `Cargo.lock`; the repo's own helper demonstrates the intended filter.
- **Reachable path:** hold Space → after the OS repeat delay, each repeat toggles play/pause (transport flicker); hold Ctrl+Z → one undo per repeat, flooding the 100-entry history; hold Ctrl+T → adds tracks up to `MAX_TRACKS`. Ctrl+S repeats saves. All occur while the UI is focused and no dialog/text edit is open.
- **Impact:** wrong transport state and lost edit granularity from ordinary key holds; track spam is undoable but surprising.
- **Fix direction:** one `consume_key_once` helper that ignores `repeat` for all global shortcuts (Space, undo/redo, save, track add/duplicate); keep repeat for sliders/arrow nudges where continuous input is intended. Test a frame containing a repeat Space event and assert exactly one toggle.

#### P1-7 — Editor shortcuts ignore a focused non-editor control; timeline raw scans bypass consumption (still open)

- **Where:** `crates/daw-ui/src/timeline.rs:2632-2634` (`owns_shortcuts` is only editor focus + `clip_has_focus || !text_edit_focused()`), `:2869-2886` (`navigate_clips` uses `key_pressed_once`), `:2651-2660` (Delete/Backspace/M/F2 also via the raw helper); `crates/daw-ui/src/main.rs:2663-2671` scans `input.events` and never consults consumed keys; `crates/daw-ui/src/theme.rs:2148-2171` consumes arrows only while a slider `has_focus()`; draw order `main.rs:1921` (inspector) → `:2387-2437` (piano roll) → `:2496` (CLAP editor); `piano_roll.rs:875-900` uses `consume_key` (so it does not double-handle arrows) and `clap_ui.rs:643-658` draws CLAP parameter sliders after the piano roll.
- **Confidence:** Verified for the timeline raw-event bypass; Likely for the CLAP-window ordering consequence (requires a focused CLAP parameter slider and the piano roll block to run first). The prior synthesis' P1-8 covers the slider arrows; this is the current, more precise mechanism.
- **Reachable path:** focus an inspector volume/pan slider → ArrowLeft/Right: the slider consumes the arrow for its own nudge, **and** the timeline's raw scan also moves clip selection (and Alt+arrows move the clip). Focus a CLAP parameter slider in the floating window → ArrowLeft/Right: the piano roll's earlier `consume_key` moves selected notes, so the apparently focused CLAP slider does not move. Press Delete/Backspace while any focused non-text control (slider/button/DragValue) is active and a clip/note is selected → the raw scan deletes the selection.
- **Impact:** accidental clip/note edits while keyboard-adjusting controls; a focused plug-in control that ignores arrows; violates checklist 7 (“shortcuts go to the focused editor/control”).
- **Fix direction:** one consume-based dispatcher; editors require that no non-editor widget owns egui focus (or dispatch to the focused widget first); replace raw scans with consumed-key checks and stop deciding ownership from `text_edit_focused()` alone. Tests per surface: slider focused + ArrowRight ⇒ value changes, selection unchanged; CLAP slider focused + ArrowRight ⇒ slider changes, notes unchanged; button focused + Delete ⇒ nothing deleted.

#### P1-8 — Fader automation is read at the longest chain latency for every track, shifting automation on shorter-latency tracks (new)

- **Where:** `crates/daw-engine/src/graph.rs:390-451` — `latencies()` gives `(track_latency, return_latency)` maxima (`:243-283`), then every instrument track uses `fader_delay = track_latency` (`:405-409`) and every return uses `track_latency + return_latency`, regardless of that track's own chain; the fader is applied after the track chain but before `track_compensation` (`:709-760`), so its input content is at `S - own_chain`. The existing test `automation_is_read_at_the_latency_of_each_stage` (`graph.rs:1761-1836`) uses a single track whose chain **is** the maximum and a return whose chain is the maximum, so it cannot see the discrepancy.
- **Confidence:** Likely — deterministic arithmetic; audibility depends on a latent plug-in and the automation shape. The mechanism is Verified by tracing the render stage order.
- **Reachable path:** mount any external plug-in that reports latency (lookahead limiter, linear-phase EQ, CLAP PDC) on one track; leave another track with no/short inserts. Put a volume or pan fade on the short-latency track. With a 65,536-frame reported latency, the short track's fader reads the lane 65,536 frames (1.37 s at 48 kHz) earlier than its content, so the fade starts/completes 1.37 s late relative to its audio; a return fader is offset by `return_latency - its own effects`. The error also applies to stems/freeze renders and grows with the chain cap (`MAX_CHAIN_LATENCY` 131,072; total track+return up to 262,144).
- **Impact:** volume/pan automation is visibly and audibly out of time with the audio on every track whose chain is shorter than the longest one; the worse the first latent plug-in, the worse every other track's automation.
- **Fix direction:** compute the fader delay from the same track's own `track_latencies` (`instrument + effects` for instrument tracks; `effects` for returns) instead of the global maxima; keep the param-stage delays for inserts as they are. Test with the existing latency test plug-in: two tracks, one with 37-sample latency and one with none, assert the no-chain track's requested delay is 0 (or render a ramp and compare it to a no-plugin project). Add the analogous return case.

### P2 findings

#### P2-1 — Recorded take integrity: input-ring overflow splices silently and input stream death is never surfaced (prior 04 P1-2, re-rated P2)

- **Where:** `crates/daw-engine/src/audio_input.rs:157-185` (`Capture::push`: when the 4-second ring has < 2 slots, the frame is skipped and `dropped` incremented), `:109-117` (`drain_into` just appends), `:136-138` (`error_count` never read by the UI); `crates/daw-ui/src/recording.rs:568-614` (drains into the take), `:630-635` (`finish_audio_take` only reports the total dropped count in a status string; it does not pad/align).
- **Confidence:** Verified for the mechanism; the impact needs a UI stall >4 s or a device error (Likely).
- **Reachable path:** record audio while the UI stalls (large project save/serialization, debugger, system sleep) for >4 s → frames are dropped rather than replaced with silence → the take is shorter and every later sample is early relative to the timeline; the status says frames were lost only at Stop. If the input stream errors/stops, `drain_into` simply returns nothing and recording continues; `error_count` has no caller.
- **Impact:** a splice/desync baked into the clip with no opportunity to correct it; silent input death can produce a mostly silent take that is still accepted.
- **Fix direction:** record sample-frame positions with the ring data and fill gaps with silence (or stop the take on overflow), surface `dropped_frames`/`error_count` live and on the take; add a test that pushes a gap into a mock capture and checks total duration and alignment.

#### P2-2 — Export/bounce/freeze has no deadline; freeze/bounce has no cancel or progress (prior 04 P1-3, synthesis P2-1)

- **Where:** `crates/daw-ui/src/plugin_worker.rs:175-186` (`run_render` launches with `timeout: None`), `:153-172` (`render_track` passes `cancel: None`), `:33,212` (scan alone has a 15 s deadline); `crates/daw-ui/src/track_render.rs:90-93` (job slot held) and `main.rs:1310-1313` (poll only every 100 ms); full-song export has a manual Cancel (`project_files.rs:925-941`) but no deadline/progress.
- **Confidence:** Verified; a hanging plug-in in `process()` wedges the render until app restart.
- **Reachable path:** bounce/freeze or export a project with a plug-in that hangs in `process`/`start_processing` (or a subprocess that never exits); the worker child is only killed on manual Cancel (export) and never for freeze/bounce.
- **Impact:** the UI remains responsive but the job slot and temp file are held forever; export cannot be completed; no progress indication.
- **Fix direction:** pass a launch deadline and idle/no-heartbeat timeout for every render, add Cancel to freeze/bounce, and report frame progress through `result.json`/heartbeats. Test a test plug-in that sleeps past a short deadline.

#### P2-3 — Project-relative media resolution can bind the launch directory; recovery identity is not shown; saved bundles fail the load trust gate (prior 04 P1-4 / synthesis P2-18)

- **Where:** `crates/daw-ui/src/project_files.rs:1122-1151` (`resolve`: if the project-relative path is missing and the same relative path exists under CWD, the CWD file wins and is absolutised into the project); `:148-184` (recovery chooses the newest snapshot across all projects), `:100-104` (snapshot stores only `origin`, no time), `:545-575` (dialog shows neither origin nor snapshot time); `:278-298` (save relativises CLAP bundle paths under the project folder) vs `crates/daw-engine/src/clap_host.rs:742-751` (load only trusts bundles inside CLAP search paths).
- **Confidence:** Verified — lexical/`absolute` logic and the trust-gate comparison.
- **Reachable path:** open a project whose relative sample is missing but the same name exists in the process CWD → the wrong audio is bound and then saved into the project; have two projects with recovery snapshots → the newest snapshot from the other project is offered without identifying it; save a project with an external plug-in next to the project file → reopening silently refuses to mount it (“Install the plugin in a configured CLAP directory…”).
- **Impact:** wrong audio in the project, recovering the wrong project, and apparently missing plug-ins after moving a project.
- **Fix direction:** resolve only against the project folder (missing stays missing and is surfaced); store `origin` + timestamp + project name and show them in the Recovery dialog; store bundle paths unrelativised (or accept a project-local bundle only with an explicit user-approved path). Tests for all three.

#### P2-4 — Async audio import can land on a different track after Undo reuses its ID (new)

- **Where:** `crates/daw-ui/src/media.rs:12-17` (`MediaUse::Import { track_id, tick }`), `:160-162` (request captures only the ID), `:220-258` (reply checks only `track.accepts_clips()`), `:69-74` (`MediaLoader::reset` is called only by project replacement); `crates/daw-ui/src/main.rs:881-936` (undo/redo/jump never reset the loader); `crates/daw-core/src/history.rs:101-114` (undo restores the project's `next_id`).
- **Confidence:** Verified by trace; reachability needs a slow decode plus an ID-reusing Undo/New track.
- **Reachable path:** import a large audio file onto track B (worker decodes it) → Undo the edit that created B (or undo back to before B) → create track C, which reuses B's ID because Undo restored `next_id` → the completed import adds its clip to C. The reply has no project generation or track-identity check.
- **Impact:** audio appears on the wrong track, with the wrong name/color, after an ordinary Undo/create sequence; undoable but confusing.
- **Fix direction:** tag requests with a project revision and the track's creation generation (or cancel imports on any project mutation); validate the target's identity, not only `accepts_clips`. Test with a mock loader that completes after an undo and track recreation.

#### P2-5 — Saving mid-gesture leaves an orphaned history gesture (still open)

- **Where:** `crates/daw-ui/src/project_files.rs:303-308` (`finish_save` sets `gesture_in_progress = false` without `history.end_gesture`); `crates/daw-core/src/history.rs:76-98` (`begin_gesture` ignores a new start while `gesture_start` is `Some`; `end_gesture` is the only consumer); `crates/daw-ui/src/main.rs:2481-2493`/`2734-2766` (frame commit).
- **Confidence:** Verified logic trace.
- **Reachable path:** start dragging a fader/slider → Ctrl+S/ File Save before releasing → `gesture_in_progress` is cleared but `UndoHistory::gesture_start` remains the pre-drag snapshot; the release and the next gesture are then coalesced against the stale start, so the drag is effectively un-undoable and the following edit can be swallowed into one mislabelled step.
- **Impact:** lost undo granularity; a later gesture may undo more than intended.
- **Fix direction:** in `finish_save` (and any path clearing the flag), call `history.end_gesture(&self.project)` before clearing; or make `commit_frame_undo` reconcile an active history gesture whenever the app flag is false. Test save-during-drag then release.

#### P2-6 — Plugin tail is stored but never honoured; freeze length includes the default export tail

- **Where:** `crates/daw-engine/src/clap_host.rs:457,505,635-647` (`PluginTail` obtained; `tail_changed` set and never read); `crates/daw-engine/src/export.rs:286-291` (tail is only the user value, clamped 0–10 s); `crates/daw-ui/src/track_render.rs:115-122` (`ExportConfig::default()` tail 1.5 s for freeze/bounce) and `:193-218` (frozen clip length uses the rendered duration including the tail).
- **Confidence:** Verified absence of any `PluginTail::get` caller; audible consequence Likely.
- **Reachable path:** export a project with a long-tail reverb/delay where the tail exceeds the user tail (or set tail 0): the rendered file cuts the tail; freeze an 8.0 s song at 120 BPM → the frozen clip is 9.5 s (18,240 ticks, +0.75 bar) and every later FullSong export runs 1.5 s past the song.
- **Impact:** truncated reverb/delay tails in deliverables; frozen/padded arrangement length and exports.
- **Fix direction:** query `PluginTail` for every mounted node during export and use max(user tail, reported tail); for freeze/bounce use a tail policy that does not extend the musical clip (or trim to the source end), and report the tail. Test a test plug-in reporting a long tail and a freeze length check.

#### P2-7 — Stateless CLAP state, native-GUI edits and redo bypass history; save errors are swallowed

- **Where:** `crates/daw-engine/src/clap_host.rs:850-863` (no `state` extension → `Ok(Vec::new())`; host-side parameter values are never persisted), `crates/daw-core/src/model.rs:452-467` (config stores only a blob); `crates/daw-ui/src/clap_sync.rs:45-57` (`state_dirty` → snapshot + dirty, no history), `:116-165` (save errors ignored via `let Ok(blob)`), `crates/daw-ui/src/main.rs:895-905` (`perform_redo` does not snapshot live state; `perform_undo` does at `:883`).
- **Confidence:** Verified for the code paths; GUI-edit timing Likely.
- **Reachable path:** mount a plug-in without the CLAP `state` extension, edit a parameter (UI or native GUI), save/reload or Undo/Redo → parameter values return to defaults or the pre-edit blob; Undo → tweak in the native GUI → Redo loses the tweak; Save with a failing `save_state` still reports success.
- **Impact:** lost plug-in edits, silent non-persistence on reload, and a History that lies.
- **Fix direction:** persist host-side parameter values for stateless plug-ins; route native GUI state changes through a history snapshot; surface `save_state` errors and mark the save dirty/blocked; snapshot before redo/jump. Add a stateless test plug-in and a GUI-edit→undo→redo test.

#### P2-8 — Untrusted ingestion is unbounded; truncated audio and SMF content are silently accepted/lost

- **Where:** `crates/daw-core/src/model.rs:1223-1226` (`read_to_string` whole project), `crates/daw-core/src/midi.rs:180-183` (whole SMF), `crates/daw-ui/src/clipboard.rs:52-55` (raw `serde_json::from_str`) and `:338-360` (`end.div_ceil(bar) * bar` can overflow; `resize_clip` happens before the checked note inserts, and `place_notes` returns on empty IDs without marking the resize), `crates/daw-engine/src/audio_file.rs:129-138` (`DecodeError` → `continue`, `IoError` → `break`) and `:212-222` (any nonempty prefix returns `Ok`), `:150-155` (512 MiB per clip), `:286-395` (cache has no aggregate byte budget).
- **Confidence:** Verified static paths; OOM/overflow requires crafted input (P2, not ordinary).
- **Reachable path:** open/drop a huge or crafted project JSON/SMF, paste a crafted clipboard, or import a truncated MP3/FLAC; a crafted note with `start_tick` near `u64::MAX` can resize a clip before failing its checked insert, with no history step (the `place_notes` early return). Decoded media can multiply by clip count; takes and tempo renders add more copies.
- **Impact:** UI freeze/OOM, debug overflow panic, silent shortened audio, or a clip-length edit with no undo step.
- **Fix direction:** size/count caps before parse, `try_reserve`/streamed reads, saturating checked arithmetic in clipboard paste, reject any decode with a truncation flag, aggregate cache byte budget, and a drop-report for sanitized loads. Fuzz project JSON/SMF/clipboard and fault-inject a cut WAV.

#### P2-9 — RT command/MIDI/CLAP drains and per-event sequencer splits are unbounded per callback

- **Where:** `crates/daw-engine/src/graph.rs:1217-1413` (command drain to empty), `:1415-1481` (CLAP drain, each `SetNode` can call `stop_processing`), `:1147-1215` (MIDI drain), `:1504-1517` (`retire_clap_garbage` calls `stop_processing` per node), `crates/daw-engine/src/sequencer.rs:438-491` (render chunk per event), `crates/daw-ui/src/engine_commands.rs:21-41` (unbounded UI backlog, only adjacent coalescing).
- **Confidence:** Verified mechanism; deadline impact unmeasured.
- **Reachable path:** project load/undo/device restart queues up to 16 upserts + routing + tempo/loop/master + sequence/audio swaps + up to ~80 CLAP detach/mount commands; one callback drains all of them. Dense MIDI or a 256-frame automation block splits rendering at every note/automation boundary, re-running the metronome, solo/latency scans, and CLAP calls per tiny chunk. A UI slider flood can keep the ring full.
- **Impact:** callback overruns/dropouts exactly when switching projects/devices or editing under load; tiny-buffer devices are worse.
- **Fix direction:** per-callback budgets for command/MIDI/lifecycle ops with a fixed deferral queue, coalesce non-adjacent commands UI-side, and measure dense-event callbacks with `record_dsp_load`; consider merging sub-N-frame sequencer gaps using CLAP event offsets. Test with a burst queue and a dense MIDI fixture.

#### P2-10 — CI never compiles declared backends, macOS or the standalone bundle

- **Where:** `.github/workflows/ci.yml:17,30-32` (Ubuntu/Windows, default features); `crates/daw-engine/Cargo.toml:7-13` (`asio`, `jack`, `pipewire`, `realtime*`); `crates/daw-ui/Cargo.toml:19-26` (forwarded features); `overdaw-clap` release packaging only in scripts.
- **Confidence:** Verified workflow; feature breakage Likely.
- **Reachable path:** merge a change that only compiles under a feature or on macOS; green CI does not see it.
- **Impact:** advertised configs can break silently; no packaging smoke test for `OverDAW.clap`.
- **Fix direction:** add a Linux feature check (`jack`, `pipewire`, `realtime`, `realtime-dbus` with headers), a macOS check, and a release `overdaw-clap` build/clap-validator smoke job; `--locked` and a pinned toolchain.

### P3 backlog (grouped; verified where noted)

- **Recording peaks survive a take/project switch:** `recording.rs:284-389` (start) and `:568-613` (capture) never clear `timeline.recording_peaks`; `project_files.rs:232-265`/`timeline.rs:332-346` do not reset it, so a new take draws the previous take's waveform prefix. New, Verified.
- **`clip_process` job survives project replacement:** `project_files.rs:232-265` clears `track_render` but not `clip_process`; a stale output applies only if the new project has an exactly equal `(track_id, clip_id, AudioClip)` (`clip_process.rs:199-214`), so this is a low-probability lifecycle gap (new, Unknown reachability).
- **Automation “Clear”/“Remove” leaves Read enabled with zero points:** `timeline.rs:3865-3875` clears points but not `lane.enabled`, so the UI shows Read over a silent/no-op lane (prior P3, still open).
- **Index-keyed automation lanes drift:** `AutoParam::Plugin(u8)` indexes `param_automation` (`timeline.rs:49-120`); removing an earlier plug-in/lane shifts which parameter the open lane edits (prior P3).
- **ID exhaustion/collision on hand-edited JSON:** `Project::allocate_id` saturates (`model.rs:1228-1233`), `sanitized`’s `repair_unique_id` can assign `u64::MAX` to multiple entities when `max_id == u64::MAX` (`:2158-2165`), and an Undo restores `next_id`, so an import request can reuse a deleted track ID (see P2-4). P3.
- **Built-in edge DSP:** Chorus recirculates unclamped input (`chorus.rs:95-99`), Compressor integrates `reduction` from non-finite/huge input (`compressor.rs:83-95`), `Svf::set` panics for a foreign host activating below ~20.4 Hz (`dsp.rs:81-83`; `Delay::new` reaches it at `delay.rs:68-69`), and Drums’ clap `is_multiple_of(burst)` can divide by zero at SR < ~91 (`drums.rs:245-249`). In-app rates are ≥8 kHz; standalone/`.clap` hosts can hit these. Prior P1-1/P3, still open; no in-app ordinary path.
- **FmKeys same-pitch overlap:** `note_off` releases every voice with the key, and `pick_voice` reuses an already-held same-key voice (`keys.rs:84-110,161-169`), so overlapping same-pitch notes cut each other; prior P3.
- **Atomic-file durability:** `AtomicFile::commit` syncs the file but not the parent directory, and staging files keep 0600 permissions (`file_io.rs:29-37`); prior P3.
- **Installer/build scripts:** `install-free-clap-plugins.ps1:77-78` deletes the working bundle before copying and `:92` ignores installer exit codes; `build-overdaw-clap.sh:11-14` / `.ps1:13` hardcode `target/release` and overwrite in place. Prior P2-23, still open.
- **Cancelled export can still leave a complete file while the UI says “nothing is written”:** `project_files.rs:925-941` sets the cancel flag; `plugin_worker.rs:54-61` kills the child, but a child that committed just before the kill leaves the destination (the tooltip is only a label). Low-impact race; P3.
- **`metrics.ps1` is Windows-only** (backslash regexes/paths) and `clack-extensions` is not workspace-pinned in `daw-plugins/Cargo.toml:10`; both prior P3, still open.
- **Frozen track output errors are silent:** `AudioHost::error_count` is shown only under Engine Diagnostics (`audio_settings.rs:242-246`); a dead output stream is not surfaced in normal UI. P3.

### Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | At risk | First-party callback is alloc/lock-free by trace and `assert_no_alloc` tests; unbounded drains (P2-9) and in-process CLAP (P1-4) remain. |
| Timing & tempo | Healthy core, edges | `daw-core` conversions/tempo tests are strong; count-in tempo (prior P2-5), `tick_delayed_by` loop-end (P3), fader automation latency (P1-8). |
| CLAP & built-in plugins / PDC | At risk | PDC math is single-counted and tested; pedal (P1-3), in-process (P1-4), teardown (P1-5), tail (P2-6), stateless/GUI state (P2-7). |
| Recording, export & file safety | At risk | Project/export writes are atomic; take lifecycle (P0-1/P0-2), input integrity (P2-1), and render watchdog (P2-2) are the gaps. |
| Persistence & formats | At risk | Sanitized load and atomic JSON are real; silent truncation (P1-2), SMF/decode fidelity (P2-8), untrusted sizes (P2-8). |
| DSP correctness | Healthy in-app | Finite/clamp discipline on engine paths and plugin tests; standalone/foreign-host edges and non-finite permanence are P3. |
| UI focus, shortcuts & DPI | At risk | Slider/raw-scan focus (P1-7), key repeat (P1-6), stale `EditorFocus::Mixer` after replace (prior P2-17); DPI feel Unknown. |
| Undo / clipboard / automation | At risk | CoW snapshot core is sound; recording guards (P0-1), save-mid-gesture (P2-5), stateless/GUI state (P2-7), automation latency (P1-8). |
| Perf & scalability | At risk | Per-frame whole-project work (prior P2-20), unbounded cache/takes (P2-8), RT drains (P2-9); magnitudes unmeasured. |
| Tests & CI | At risk | Prior parent run: 215 passed + 1 ignored; no fmt/clippy/test re-run here; CI feature/macOS/bundle blind spots (P2-10). |

### Checklist coverage (what was actually examined)

1. **RT thread:** Traced `host.rs:266-288` → `graph.rs:991-1115` → `sequencer.rs` / `synth.rs` / `fx.rs` / `clap_host.rs:1455-1575`; checked allocation/locking/panic paths and existing `assert_no_alloc` tests. No new first-party alloc/lock on the callback; P2-9/P1-4 are the concerns. Checked, OK for the first-party path only.
2. **Timing/tempo:** Read `time.rs`, `tempo.rs`, `intervals.rs`, `sequencer.rs`, `metronome.rs`, `tempo_clip.rs`; round-trip and boundary tests read; count-in/tempo and `tick_delayed_by` edges; automation latency P1-8. Checked.
3. **CLAP:** Read `clap_host.rs`, `clap_sync.rs`, `clap_ui.rs`, `framework.rs`, scan/worker paths. P1-3/4/5, P2-6/7/10. Checked.
4. **Recording/export/file safety:** Read `audio_input.rs`, `recording.rs`, `export.rs`, `audio_edit.rs`, `file_io.rs`, `project_files.rs`, `media.rs`, `clip_process.rs`, `track_render.rs`, `plugin_worker.rs`. P0-1/2, P1-1, P2-1/2/3/4/5. Checked.
5. **Persistence/formats:** Read `model.rs`, `midi.rs`, `audio_file.rs`, `file_io.rs`, `app_settings.rs`, project load/save; P1-2, P2-8. Checked.
6. **DSP:** Read all nine `daw-plugins` files and `fx.rs`/`synth.rs`; kernel bounds/sanitization/denormals/params; no listening pass. Checked statically.
7. **UI:** Read all 26 `daw-ui` files; focus/shortcut routing, Escape, dialogs, hit-testing, undo signals, key repeat; P1-6/P1-7, P2-5, P3. DPI/small-window visual feel not run. Checked statically.
8. **Undo/clipboard/automation:** Read `history.rs`, `clipboard.rs`, `clip_edit.rs`, `command_palette.rs`, `keyboard_input.rs`, `track_inspector.rs`, `timeline.rs`, `piano_roll.rs`; P0-1, P1-8, P2-5/7/8, P3. Checked.
9. **Perf/tests/CI:** Read `.github/workflows/ci.yml`, Cargo feature tables, scripts, test inventory; prior test counts only; P2-9/P2-10; no measurement. Checked statically.

### Prior-audit verdict table (every P0/P1 in the prior artifacts)

`f8258ab` is the snapshot audited by the root DEEP_ANALYSIS files and the external report; this checkout is `9dbdb8e`, 36+ commits behind it. “Obsolete” means the feature/file does not exist here and is not re-reported as new. Grouped rows still name every prior ID.

| Prior item(s) | Verdict at 9dbdb8e | Evidence |
| --- | --- | --- |
| DEEP-A P1-1; P1-2; codex P0-2, P1-1, P1-2, P1-4; external #1, #3, #4 | **Obsolete** (looped/warped clips, section ops, Note FX absent) | `AudioClip` has no `looped`/`loop_length_ticks` (`model.rs:355-378`); no `warp`, `note_fx`, `insert_time`, `delete_time`, `duplicate_time`, `source_secs_between` anywhere (`grep` zero); `split_*` are clip-local only. |
| DEEP-A P1-3; P1-4; codex P1-3; external #5 | **Obsolete** (return stems / group / pre-fader stem export absent) | `export_tracks_to_wav` retains instrument tracks and clears sends (`export.rs:225-257`); no return-stem selection or `ExportRange::Stems`; no groups. |
| DEEP-A P1-5; P1-6; P1-7; codex P1-4; external #6 | **Obsolete** (Note FX/arp/chord) | No `note_fx.rs`, no `NoteFx` type; grep zero. |
| DEEP-A P1-8; external #7 | **Still open — P0-1** (different mechanism: guard Save no longer calls `finish_recording`; it saves then replaces) | `project_files.rs:197-204,253,275-323,325-340`; `main.rs:881-936`. |
| DEEP-A P1-9; codex P1-12; external #9 | **Still open — P1-3** | `graph.rs:1199-1212`; `framework.rs:528-569`; `clap_host.rs:1398-1418`. |
| Codex P0-1; external #2 | **Obsolete** (no parked takes / Save Take As / `commit_unsaved_take_to`) | `grep` zero; recording writes directly (`recording.rs:617-721`). |
| Codex P1-5; P1-6; external #6/#8 | **Obsolete** (sidechain, EnvFollower, Touch/Latch, device chain absent) | `grep -r sidechain|EnvFollower|auto_write|device_chain` zero; no `note_fx`. |
| Codex P1-7 | **Obsolete** (source automation / pre-drag source lane) | No Touch/Latch/auto-write files; clip parameter drag snapshot exists only in `clap_ui.rs:727-732` (different feature). |
| Codex P1-8 | **Done (equivalents)** for rejecting non-recordable targets and relinking all media references | `recording.rs:304-329` rejects return/frozen; `media.rs:260-292` rewrites every clip referencing the old path. Inactive take lanes do not exist. |
| Codex P1-9 | **Obsolete / not applicable** (no inline Mixer CLAP insert rack; no master CLAP effects) | Mixer shows only name slots (`mixer.rs:373-404`); inspector short-circuits frozen (`track_inspector.rs:67-79`); master FX are built-in delay/reverb. |
| Codex P1-10 | **Obsolete** (loop export/time scaling absent) | No loop fields; no `scale_notes_time`. |
| Codex P1-11 | **Obsolete** (Sampler/slice-to-sampler absent) | No `sampler.rs`; `sampler` appears only as a descriptor feature string in `clap_host.rs`. |
| Codex P1-13 | **Still open — P1-4** (in-process native CLAP) | `clap_host.rs:752,1525-1545`; no `catch_unwind`. |
| 01 P1-1 | **Still open — P1-5** (prior mechanism was partly wrong: clack-host auto-deactivates on Drop, but calls `stop_processing` on the UI thread; it can also leak if the Arc is not sole) | `main.rs:623-630`; `clack_host::tests` path not used; clack-host 0.2.0 Drop read. |
| 01 P1-2 | **Still open — P2-9** | `graph.rs:1217-1481`; `engine_commands.rs:21-41`. |
| 01 P1-3 | **Still open mechanism; re-rated P2** (dense-event callback splits; unmeasured) | `sequencer.rs:438-491`; `graph.rs:569-583`. |
| 03 P1-1; P1-2; P1-3; P1-5 | **Still open — P2-6/P2-7** (tail, auxiliary ports, latency restart, stateless state) | `clap_host.rs:457/505/635-647`; `:1608-1663`; `fx.rs:31-48`; `clap_host.rs:850-863`. |
| 03 P1-4 | **Still open — P1-4** | `clap_host.rs:752,1525-1545`. |
| 04 P0-1; P0-2; P1-1 | **Still open — P0-1/P0-2** | `project_files.rs:197-204,253,325-340`; `recording.rs:40-48,391-477,617-721`; `audio_input.rs:388-407`. |
| 04 P1-2 | **Still open — P2-1** (re-rated from P1: 4 s ring; stream death silent) | `audio_input.rs:157-185,136`; `recording.rs:568-614,630-635`. |
| 04 P1-3 | **Still open — P2-2** | `plugin_worker.rs:153-186`; `track_render.rs:90-93`. |
| 04 P1-4 | **Still open — P2-3** | `project_files.rs:1122-1151`. |
| 05 P1-1; P1-2 | **Still open — P1-2** (no version, silent truncation, clean-on-load) | `model.rs:830-850,970-1196`; `project_files.rs:216-251`. |
| 05 P1-3; P1-4; P1-5 | **Still open — P2-8** (truncated decode, SMF CC/meter loss, no caps) | `audio_file.rs:129-138,212-222`; `midi.rs:90-137`; `model.rs:1223-1226`; `clipboard.rs:52-55`. |
| 06 P1-1; P1-2 | **Still open, re-rated P3/P2** (standalone/foreign-host non-finite permanence; resampling has no anti-alias low-pass) | `chorus.rs:95-99`; `compressor.rs:83-95`; `graph.rs:1724-1738`; `audio_input.rs:283-327`. In-app ingress is narrow (decode ±16, capture ±1, CLAP non-finite→0). |
| 07 P1-1 | **Still open — P1-6** | `keyboard_input.rs:48-65`; egui 0.38 `consume_key` includes repeats. |
| 07 P1-2 | **Still open — P0-1** | same guards. |
| 08 P1-1; P1-2 | **Still open — P2-7** (stateless plug-in params; native GUI edits bypass history) | `clap_host.rs:850-863`; `clap_sync.rs:45-57,116-165`. |
| 08 P1-3 | **Still open — P1-6** | `keyboard_input.rs:48-65`. |
| 08 P1-4 | **Still open — P2-8** (crafted paste can resize without undo; overflow arithmetic) | `clipboard.rs:52-55,338-360`; `piano_roll.rs:1440-1459`. |
| 09 P1 | **Still open — P3** (sanitize divergence: decoded ±16 vs CLAP finite-unbounded; master soft clip only) | `audio_file.rs:225-232`; `clap_host.rs:1664-1667`; `graph.rs:1555-1568`. |
| 10 P1-1 | **Still open — P2-8** | same ingestion/cache paths. |
| 10 P1-2 | **Still open — P0-2** | `recording.rs:391-394,662-680`; `audio_input.rs:388-407`. |
| Synthesis P1-1/P1-2 | **Still open — P0-1** | `project_files.rs:197-204,253,325-340`; `main.rs:881-936`. |
| Synthesis P1-3 | **Still open — P0-2** | take RAM/atomic path. |
| Synthesis P1-4 | **Still open — P1-1** | `clip_process.rs:199-214`; `model.rs:1658-1672`. |
| Synthesis P1-5 | **Still open — P1-2** | `model.rs:970-1196`; `project_files.rs:216-251`. |
| Synthesis P1-6 | **Still open — P1-3** | hardware panic/CC64 paths. |
| Synthesis P1-7 | **Still open — P1-4** | in-process CLAP. |
| Synthesis P1-8 | **Still open — P1-7** (refined: timeline raw scan definitely; piano-roll arrows are consumed, so the CLAP-window slider is the dead one, not double-handled) | `timeline.rs:2632-2634,2869-2886`; `theme.rs:2148-2171`; draw order `main.rs:1921/2387/2496`. |
| External High #1–#10 | **Obsolete** for #1–#6, #8; **Still open** for #7 (P0-1), #9 (P1-3), #10 (P1-4) | same evidence as above; medium #12 (`Svf::set` low-rate panic) still present as P3 (`dsp.rs:81-83`). |
| Prior “Done/mitigated” groups (chase indexing, frozen mixer rack, slot-0 modulators, non-recordable arm, inactive-take relink, 379/380 test count) | **Chase indexing Done here**; frozen-rack/slot-0/inactive-take **Obsolete** (features absent); test-count claim **wrong for this tree** (parent-run 215+1 ignored, not re-run here) | `sequencer.rs:570-575` (indexed chase); `track_inspector.rs:67-79`; `recording.rs:304-329`; `media.rs:260-292`. |
| **Regressed items** | **None found** | — |

### Recommended sequence

1. **Take safety first (P0-1/P0-2):** one session predicate in `request_project_action`, the close poll and the three history entry points; guard-Save finishes the take; stage takes through `AtomicFile` and park failures. This is the only ordinary-click path to silent data loss.
2. **Freeze/clip-process and load repair (P1-1/P1-2):** treat a frozen mutation as stale or block freeze while processing; return a drop report from `sanitized` and mark repaired loads dirty. Both are small.
3. **CLAP lifecycle (P1-3/P1-4/P1-5):** stop-and-deactivate mounted nodes on the audio thread before device switch/quit, add `catch_unwind`, and make panic panic-safe (CC64/choke without cutting sequencer notes).
4. **Input dispatch (P1-6/P1-7):** repeat-proof global shortcuts and one consume-based focus dispatcher; then the automation-latency fix (P1-8), which can ship independently.
5. **P2 engineering:** render deadlines, CWD/recovery identity, stale import generation, save-mid-gesture, plugin state persistence/tail, ingestion caps, RT drain budgets, CI feature/macOS jobs. Measure dense-event and drain-burst callback time before/after.

### Not checked

- **No cargo/build/test/fmt/clippy run** (parent owns the shared target); the prior synthesis' parent-run result (215 passed + 1 ignored, fmt/clippy clean) is not independently reproduced here.
- No listening/ear verification of the pedal, automation shift, count-in, zipper/tails, freeze lengths, or plug-in output; no manual device switch, plug-in GUI, 125–150% DPI, or 960×600 window pass. Those are marked Likely/Unknown above.
- Feature-gated builds (`asio`, `jack`, `pipewire`, `realtime*`), macOS/Windows binaries, and the standalone `OverDAW.clap` were read/inventoried, not compiled. `cargo audit`/dependency-vulnerability assessment was not run.
- No fuzzing of project JSON, SMF, clipboard or audio decode; no disk-full/kill fault injection; no third-party `.clap` crash/hang testing; no callback profiling or measured frame-time numbers.
- `Cargo.lock` was inventoried structurally (5567 lines, workspace dependency versions read) but not semantically audited; the four `.ttf` font binaries were not decoded.
- `AUDIT_FINDINGS.md` is absent from this tree, so it could not be verified. The other untracked `DEEP_ANALYSIS-2026-12-08-*` files from parallel agents were not used as evidence.

### Appendix — metrics / inventory

```
HEAD 9dbdb8e59594c3325d314dfade41f69d63285ca0 (polish/m3-ui-followups)
60 .rs files under crates/, 47,419 lines (source + inline tests)

daw-core       files=10  lines=6209   test attrs=56
  command 818, file_io 76, history 457, intervals 87, lib 43, midi 407,
  model 3166, shared 116, tempo 471, time 568
daw-engine     files=14  lines=13019  test attrs=82
  audio_edit 447, audio_file 700, audio_input 483, clap_host 3028,
  export 1094, fx 816, graph 3287, host 288, lib 45, metronome 359,
  midi_in 364, sequencer 1278, synth 646, tempo_clip 184
daw-plugins    files=9   lines=2260   test attrs=12
  chorus 107, compressor 112, delay 118, drums 357, dsp 164,
  framework 600, keys 234, lib 396, reverb 172
daw-ui         files=26  lines=25925  test attrs=67
  app_settings 167, audio_settings 254, capture 120, clap_sync 308,
  clap_ui 813, clip_edit 251, clip_process 303, clipboard 542,
  command_palette 242, engine_commands 212, keyboard_input 339,
  main 3024, media 310, midi_input 65, mixer 1682, piano_roll 3441,
  plugin_worker 231, project_files 1264, recording 986, status_bar 367,
  tempo_lane 265, theme 2835, timeline 5650, track_inspector 674,
  track_render 368, transport 1212
overdaw-clap   files=1   lines=6      test attrs=0

Manifests / support (read):
  Cargo.toml 36, Cargo.lock 5567 (inventory only),
  daw-core/Cargo.toml 12, daw-engine/Cargo.toml 31,
  daw-plugins/Cargo.toml 13, daw-ui/Cargo.toml 25,
  overdaw-clap/Cargo.toml 14,
  .github/workflows/ci.yml 32,
  scripts/build-overdaw-clap.ps1 15, build-overdaw-clap.sh 15,
  install-free-clap-plugins.ps1 141,
  plugins/free-clap-plugins.json 205, plugins/README.md 41,
  .gitignore 4.
```

---
