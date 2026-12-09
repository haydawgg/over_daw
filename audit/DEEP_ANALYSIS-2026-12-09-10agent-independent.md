# OverDAW Deep Analysis — 2026-12-09 — independent 10-agent pass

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
- **Prior audits:** `AUDIT_FINDINGS.md` is absent. The root `DEEP_ANALYSIS-2026-12-08*.md`
  files audit `f8258ab`, a newer line; their looped-clip/Sampler/EQ/Limiter/Note-FX/stem
  findings are **Obsolete (feature absent)** here, not "Done". The prior
  `audit/2026-12-08/*` reports are at this HEAD and are re-verified below.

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

`AUDIT_FINDINGS.md` is absent. The root `DEEP_ANALYSIS-2026-12-08*.md` files audit `f8258ab`
(36+ commits ahead); their looped-clip/Save-Take-As/Sampler/EQ/Limiter/Note-FX/stem/group/
sidechain/Touch-Latch items are **Obsolete at 9dbdb8e (feature absent)**, not "Done". The
prior `audit/2026-12-08/*` reports are at this HEAD.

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
- Sub-reports: `audit/2026-12-08-10agent/01-realtime-thread.md` …
  `10-adversarial-fresh-eyes.md`.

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
| A1 realtime | `audit/2026-12-08-10agent/01-realtime-thread.md` | 47 KB |
| A2 timing | `audit/2026-12-08-10agent/02-timing-tempo.md` | 51 KB |
| A3 CLAP/PDC | `audit/2026-12-08-10agent/03-clap-pdc.md` | 60 KB |
| A4 recording/export | `audit/2026-12-08-10agent/04-recording-export-file-safety.md` | 74 KB |
| A5 persistence | `audit/2026-12-08-10agent/05-persistence-formats.md` | 54 KB |
| A6 DSP | `audit/2026-12-08-10agent/06-dsp-correctness.md` | 39 KB |
| A7 UI | `audit/2026-12-08-10agent/07-ui-focus-shortcuts-dpi.md` | 45 KB |
| A8 undo/clipboard | `audit/2026-12-08-10agent/08-undo-clipboard-automation.md` | 53 KB |
| A9 architecture/perf | `audit/2026-12-08-10agent/09-architecture-build-ci-tests-perf.md` | 36 KB |
| A10 adversarial | `audit/2026-12-08-10agent/10-adversarial-fresh-eyes.md` | 52 KB |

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
