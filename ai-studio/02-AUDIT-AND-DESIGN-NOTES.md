# OverDAW AI Studio context - Audit, roadmap and design notes

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (15 files):
- `audit/AUDIT_FINDINGS.md` (55 lines, 4.1 KB)
- `audit/IMPLEMENTATION_STATUS.md` (87 lines, 9.1 KB)
- `audit/ROADMAP-2026-12-11.md` (121 lines, 6.8 KB)
- `audit/REVIEW_BRIEF.md` (65 lines, 3.1 KB)
- `audit/ARCHITECTURE_IMPLEMENTATION_PLAN.md` (282 lines, 26.8 KB)
- `audit/DEEP_ANALYSIS-2026-12-11.md` (235 lines, 24.3 KB)
- `audit/DEEP_ANALYSIS-2026-12-09-verify.md` (267 lines, 21.6 KB)
- `audit/REMEDIATION-2026-12-11.md` (96 lines, 12.5 KB)
- `audit/REMEDIATION-2026-12-11-pass2.md` (70 lines, 9.1 KB)
- `audit/REMEDIATION-2026-12-11-pass3.md` (93 lines, 7.3 KB)
- `audit/REMEDIATION-2026-12-11-pass4.md` (72 lines, 10.0 KB)
- `audit/REMEDIATION-2026-12-12-pass5.md` (46 lines, 3.6 KB)
- `audit/DESIGN-routing-plan.md` (94 lines, 4.6 KB)
- `audit/DESIGN-plugin-isolation.md` (199 lines, 11.0 KB)
- `audit/DESIGN-streaming-io.md` (137 lines, 8.2 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `audit/AUDIT_FINDINGS.md` (55 lines, 4.1 KB)

````markdown
# OverDAW Audit Findings — Open Items

- **Status as of:** 2026-12-09, branch `feat/tier2-plugin-tail-cache-budget` (based on `main` `b35db17`).
- **Sources:** every audit report written on 2026-12-08/09 (`f8258ab` consolidated findings, the
  external `f8258ab` audit, the Codex pass, and the three ten-agent passes on `9dbdb8e`). Each
  P0/P1 was re-checked against current source. Fixed or obsolete findings were removed. The
  full reports remain in git history: `git show f8e7423:audit/<file>` (for example
  `audit/DEEP_ANALYSIS-2026-12-09-10agent-independent.md`) and `b35db17:audit/AUDIT_FINDINGS.md`.
- **Gate at this status:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace` and `cargo check -p overdaw-clap` all exit 0.

## Resolved since the reports (verified in source)

- Live/parked takes block New/Open/Close/Demo/undo/redo/history; guard-Save commits the take first;
  takes are written through `AtomicFile`; Save Take As refuses project media (`check_destination`).
- Clip-process and track-render jobs are dropped on project replacement; frozen-track clip-process no longer panics.
- Load repairs are reported and leave the project dirty; non-finite floats are sanitized before save.
- Loop/tile budgets on open; looped/warped split/trim/move semantics; looped MIDI export tiles cycles.
- Note-FX voice identity, arp catch-up note-offs, hardware All-Notes-Off/CC64 to CLAP instruments.
- Compensation-delay changes crossfade instead of resetting; fader automation is read after compensation.
- Return stems, sidechain taps before compensation, CLAP state sync and stable lane keys.
- At least one instrument track is guaranteed on load and on delete.
- MIDI import keeps CC, pitch-bend, meter and channel identity.
- Installer never forwards `GITHUB_TOKEN` to download hosts.
- **Tier 2 (2026-12-09):** CLAP `tail` support plus export auto-tail; LRU byte budget for `AudioBufferCache`.
- **This pass (2026-12-09):**
  - Input-ring overflow is padded with silence (keeps the take aligned) and input stream errors are reported.
  - Loop and tempo are locked while a take records (model + engine).
  - Frozen renders follow tempo; near-1:1 spans are not needlessly stretched.
  - Built-in effects clamp and sanitize input centrally; CLAP output is clamped to ±16.
  - Mono CLAP main inputs receive an L+R downmix.
  - The plug-in installer verifies GitHub's published SHA-256 asset digests.
  - CLAP node swaps are budgeted to 4 per audio callback, in order (export renders unbudgeted).
    Closing or restarting the audio device first hands every mounted node back for a main-thread
    stop/deactivate (1 s bound).
  - Plug-ins without the CLAP `state` extension save a parameter-value snapshot (`ODPV` blob) that
    is replayed on load; undo of such a plug-in reloads it with the snapshot.
  - Audio ports are mapped once at activation: the `IS_MAIN` port is main wherever it sits, two
    unflagged leading mono ports are read as split stereo, and the sidechain is the first other input.
  - The export dialog exposes the opt-in plug-in auto-tail toggle (off by default).
- **2026-12-10:** Release assets GitHub publishes no digest for (Surge XT, Odin 2, ChowKick,
  clap-info) have SHA-256 pins in `plugins/free-clap-plugins.json`; the installer verifies against
  every available checksum (GitHub and pinned) and only warns for assets with neither.

## Still open

### P1 — Third-party CLAP plug-ins run in-process (known, deferred)
Load, activate, `process()`, GUI and teardown of third-party plug-ins run inside the DAW process
and on its audio callback. A crashing or hanging plug-in takes down or wedges the app.
Fix: out-of-process hosting. Deferred by decision; built-ins are unaffected.
**Mitigated (2026-12-10, Plan 7.4 phase A):** before a plug-in version's first live mount
it is loaded, activated, run and state-round-tripped in a worker process; crashed, hung
or failed plug-ins are not mounted unless the user chooses "Mount anyway". This catches
load/activate/first-process failures, not crashes that depend on later state or the GUI.
See `DESIGN-plugin-isolation.md`.

````

### FILE `audit/IMPLEMENTATION_STATUS.md` (87 lines, 9.1 KB)

````markdown
# Architecture Remediation — Implementation Status

Branch: `arch-remediation`. Baseline: `main` @ `e1d3a36`.
Full gate after every batch: `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings`,
`cargo test --workspace` (586 passed + 2 ignored: 146 core,
213 engine + 2 golden, 41 plugins, 184 UI). Goldens are unchanged except
where a commit says otherwise; the Batch 0–4 series below changed no
golden file and needed no re-bless
(`git diff 949a5f0..HEAD -- crates/daw-engine/tests/golden/` is empty).
Review diff for the whole series:
`git diff -U5 949a5f0..HEAD -- ':!audit/*'`.

## Landed

| Plan item | Commit | Notes |
|---|---|---|
| Phase 0 | `9d4b43e`-era batches | Golden corpus (9 fixtures), counters/benchmarks, test plug-in. |
| 1.1 Dirty-gated CLAP snapshots | `…` | Save only dirty instances; snapshot-all on save/export/freeze. |
| 1.2 Drum pad meta without restart | `…` | Live pad atomics + PCM-only restart. |
| 1.3 Note-instance identity | `6178e79` | Splitmix-based ids + CLAP voice map. |
| 1.4 CLAP event buffer/param_sent | `8b42886` | Reserved note-off headroom, keyed sent values. |
| 1.5 Fixed control block | `9f2040e` | 128-frame control grid; goldens re-blessed for the intentional timing fix. |
| 1.6 Polyphase resampler | `a87d7d7` | 6× measured, SNR ≥ 100 dB. |
| 1.7 Chase checkpoints | `314b18c` | No `RefCell`; checkpointed controller chase. |
| 1.8 Small RT/thread fixes | `9d4b43e` | Telemetry seqlock, boxed commands, MIDI-out blocking, idle repaint, recovery skip. |
| Phase 2 | `e2581b8` | Central edit funnel, shared gesture/undo, MIDI split + fade math in `daw-core`. |
| 3.1 Stable plug-in ids | `642d373` | `uid` in config, `PluginRef` in lanes; slot remaps deleted. |
| 3.2 Cross-machine relink | `420e8d5` | Resolve by plug-in id against local scan. |
| 3.3 Clip-relative warp markers | `854e339` | Format 2 + migration. |
| 3.4 Clip source window | `6778fda` | `source_window_secs` + cycle-aware edits. |
| 3.5 One active take | `d688d8c` | Accessors + invariant; `trim_left` slices takes. |
| 3.7 Multi-channel CLAP MIDI | `4ac546c` | Per-track channel through note/CC/bend. |
| Phase 4 | `a716d87` | Sample refs instead of PCM; background decode; Collect All includes samples. 4.5 skipped (project media retention already bounds the cache). |
| 5.1 Routing plan | **not done** | Per-block routing order is in place, but it is not compiled off-RT and latency compensation is still per-stage, not per-node. |
| 5.2 Allocate on need | `ecb1eb1` | Live engines start with empty compensation lines; UI grows them. Offline stays preallocated. |
| 5.3 Same-block sidechain / one pass | `7365709`, `3a4807c`, `fd56617` | Sources ordered before consumers; utility/fader run once and the post-fader tap is captured before stage compensation. |
| 5.4 Nested routing | `30722f4`, `532f00c` | Group/return → group/return in model, engine and mixer/inspector pickers, including return-source output. |
| 5.5 Stem export via taps | `6b96a78`, `fd56617` | Engine taps replace the clone-and-rewrite stem path; audible closure covers nested returns/groups, muted feeders stay muted, and bus-bound taps are master-aligned. |
| 6.1 Curated host API | `0f6948a` | `daw_plugins::host_api`: named ids, EQ response, sampler peaks, drum codec. |
| Review pass 1 fixes | `31f5bdb` | Loop-copy window, pad frame bounds, control-grid reset, MIDI-channel release, same-frame undo, take-switch hidden head, insert-ref resync, stale MIDI-out drain, marker bounds, dirty-on-error. |
| Review pass 2 fixes | `fd56617`, `0550a62` | Pre-compensation sidechain taps, diamond-safe cycle checks, send-cycle rejection, nested stem audible closure and bus-tap alignment, muted feeders (nested returns and automated sends), master-mono stem snap, relative `SampleRef` save/load/relink/export with a CLAP resync on relink, safe `ODPR` parsing, lenient pad expansion, stale-decode guards, take offset reset. |
| Review pass 3 fixes | `c32fad6` | Multi-frame automation undo sessions, master-insert sidechain taps and routing, muted-stem dependency/mount pruning, capped per-frame delay-line growth, 128-note CLAP held table, GUI-close dirty snapshot, Drum Rack relink frame refresh, `Sync::PLUGINS` on both chain-edit surfaces, Device Chain frame rebase, send-automation cycle filtering, bounded stem tap dedupe, clone-safe chase scratch, shared export decode cache, release-room for sustain/all-notes-off, stereo sampler peaks, incremental sanitize edges. |
| Batch 0 (pass-3 audit fixes) | `6303a22` | Master sidechain taps accumulate per channel across chunk sub-slices (`master_sc_*`, guarded offset, `is_master_sidechain_source`); drum relink caches before CLAP resync and clamps pads to `MAX_PAD_FRAMES`; refused (>128) notes emit no MIDI-dialect note-off; lone Return strip draws no orphan separator; Note FX chips wrap; Shortcuts window fixed-width with capped/wrapping grid columns and split zoom rows. |
| Batch 1 (visual telemetry) | `c4beec9` | `SharedTelemetry`: `selected_track_id`, triggered-pitch bitmask (read-and-clear in snapshots), 128-sample seqlock scope. Engine records pitches (sequenced/live/FX) and publishes the selected track's post-fader mono scope; UI syncs selection and decays `pitch_flash` (0.14 s). |
| Batch 2 (tactile polish) | `135756a` | Transport beat-pulse dot (first 22% of a beat, green/red/gray), decaying master + per-track peak-hold ticks, actionable Undo toast in the transport status well (delete track/clip, clear clip; new project is wired but its pill stays gated off because `replace_project` clears history), bipolar center-out Trim (pans were already bipolar), live-value highlight on mixer 2-row controls, full-height loop wash with dashed boundaries, odd-lane zebra, drag/resize badge pill with bar/beat length. Header level bars already existed and were kept. |
| Batch 3 (live feedback + synth card) | `b236e1d` | `pitch_flash` lights the piano-roll keys, bottom keyboard, and drum pads; auto-center on mean pitch; glissando already existed in the gutter and was kept; scale dots on the existing scale bars; flat spellings for minor scales in the note editor; DrumKit Draw horizontal paint/erase as one gesture plus Shift+click velocity cycle 61→104→125 with preview; `host_api::filter::response_db` / `envelope::adsr_curve_points`; Built-in Synth device card (waveform/ADSR, live ADSR + filter graphs, telemetry scope, 6 preset pills = 1 undo step) and a scope on the Sampler card. |
| Batch 4 (CLAP presets + choke) | `b1b7a8d` | `host_api::BuiltinPreset` + `builtin_presets_for` over the factory presets (new "Studio Kit" drums preset; existing 808/Crisp/Lo-Fi and compressor/EQ presets reused, no duplicated data); device-card preset pills apply via `preset_state` + `commit_edit(Sync::CLAP)` = 1 undo step and refresh the param cache. Closed hat now chokes a ringing open hat with an ~8 ms exponential fade instead of a hard cut (allocation-free); golden corpus stayed green with no re-bless and no golden file changed. |

- **6.3 One DSP implementation (2026-12-10):** the master Delay/Reverb switches
  are gone. Format 3 migrates enabled switches onto the front of the master rack
  as OverDAW Delay/Reverb plug-ins (Mix chosen to keep the old wet:dry ratio;
  the kernels differ, so migrated projects sound slightly different, and loading
  says so). `fx.rs` keeps only `CompensationDelay` and the track filter. No
  golden used the switches, so none needed a re-bless.

## Remaining

- **5.1 RoutingPlan (XL):** compile node/edge order and per-node PDC off-RT,
  swap atomically, then delete the per-block topo sort. This is also the
  prerequisite for fully correct latency through nested buses.
- **6.2 Metering extension:** replace `METER_PARAM_ID` with
  `com.overdaw.meter/1`; keep reading the old parameter for one version.
- **6.4 `DawApp` decomposition:** `ModalStack`/`FocusManager`, split
  `timeline.rs` and `piano_roll.rs`.
- **6.5 Plug-in loading off the frame (partly done 2026-12-10):** mounts are
  spread across frames under a 12 ms budget with a "Loading…" placeholder
  (CLAP needs instantiate/activate on the main thread, so they stay there).
  Still open: Drum Rack pad-mix edits rebuild inline PCM on the UI thread for
  the state compare; a direct live-meta command belongs here.
- **7.1–7.4:** streaming recording/export, JSON-lines worker IPC and
  staged stem-directory swap, and plug-in crash probing/isolation. Design
  notes: `DESIGN-streaming-io.md` (7.1–7.3) and `DESIGN-plugin-isolation.md`
  (7.4); 5.1 has `DESIGN-routing-plan.md`.

## Deviations / decisions

- 3.6 (track enum split) stays deferred, as planned.
- 4.5 was skipped: `retain_project_media` already keeps the decode cache
  to the project, which is the budget that matters for the stated symptom.
- Nested bus latency is currently stage-based; equal-depth paths align and
  all zero-latency built-ins (goldens included) are unchanged. Deeper
  latent nesting needs the 5.1 plan. In particular, because 5.4 allows
  `Return -> Group`, a depth-1 `Track -> send -> Return -> Group(latent)`
  path pays `group_latency` on both the send and the group and is
  double-delayed while `output_latency_frames()` reports one stage; 5.1's
  per-node/edge PDC is required to fix it.
````

### FILE `audit/ROADMAP-2026-12-11.md` (121 lines, 6.8 KB)

````markdown
# Product roadmap — feature specs (2026-12-11)

Scoped after the reliability pass (`REMEDIATION-2026-12-11.md`). Order is by
user value per engineering cost, with dependencies called out. Nothing here
is implemented yet. "Exists" notes were checked in source today.

Already present (preserve, do not rebuild): retrospective MIDI capture,
piano-roll ghost notes, tap tempo, general overlap crossfades, Slice to
Sampler (audio clip editor), track-level Freeze / Bounce to Audio.
Missing today: clip-level consolidate, Slice to Drum Rack, a meter map, a
reference bus, a step sequencer, per-note expression (`MidiControlKind`
only has CC and channel pitch bend).

## 1. Audio clip context actions — S/M, do first

One right-click menu on timeline audio clips that reuses existing engines:

| Action | Reuses | New work |
|---|---|---|
| Split into Stems | audio-to-MIDI worker separation + staged media adoption (`adopt_import_media`) | run separation on a clip window (source + offset + window secs) instead of a file; land one audio track per chosen stem, time-aligned to the clip |
| Transcribe to MIDI | same worker, `AudioSource::File` + clip window | land MIDI on a new track under the clip; tempo from project (no BPM adoption) |
| Slice to Sampler | existing audio clip editor action | menu entry only |
| Slice to Drum Rack | transient markers (clip editor), `set_pad_sample_ref` | up to 16 slices → pads (reference form, no PCM in project), MIDI clip triggering pads at slice times |
| Consolidate / Bounce in Place | see §4 | — |

Acceptance: actions are one undo step; media lands as project media; the
budget guard (A3) applies; clip windows on looped/warped clips use
`audio_unlooped_slice` semantics so what you hear is what is processed.

## 2. Time-signature map — M/L

- Model: `meter_points: Vec<MeterPoint { bar: u32, numerator, denominator }>`
  keyed by **bar index** (not tick) so tempo edits never split a bar;
  `SignatureMap` beside `TempoMap` with `bar_to_tick`, `tick_to_bar_beat`,
  `ticks_per_bar_at(tick)`. Format bump with migration (single point at bar 0
  from `transport.time_signature`).
- Consumers: ruler/grid/snap, bar numbering, metronome accent, loop "bars"
  helpers (`LoopRegion::bars`), MIDI import (all `TimeSignature` metas, today
  only the first is kept — `midi.rs`), MIDI export (one meta per point), CLAP
  transport (`time_signature_*` per block from the map), insert/delete/
  duplicate time (shift points by whole bars).
- UI: meter lane under the tempo lane; double-click to add, drag by bars.
- Risk: many call sites use `transport.time_signature.ticks_per_bar()`;
  migrate behind `Project::signature_map()` first, then flip.

## 3. Reference / listen bus — M

- A project-level list of reference files (not tracks), played on a
  dedicated **monitor-only** path summed *after* the master chain and
  limiter, never into export, freeze, bounce or stems (enforced in
  `export.rs` by construction: the render graph does not instantiate it).
- A/B switch (mix ↔ reference) with optional loudness match using the
  existing `LoudnessMeter` integrated value of the reference vs the running
  mix short-term value; gain applied on the monitor path only.
- Monitor-only effects: a small post-master monitor insert slot (e.g.
  mono/sides check) shared by both A and B.
- Engine: one extra stereo source in `AudioEngine` fed from a decoded buffer,
  transport-synced or free-running with its own loop region.

## 4. Consolidate and bounce in place (clips) — M

- Select clips on one track → render that time range of the track
  (pre-fader, optional "include inserts") with `export_tracks_to_wav`
  restricted to the range and `track_render_config` (auto tails).
- Replace selected clips with one clip in one undo step; keep sources (the
  old clips go to a hidden "Consolidated sources" take on the new clip so
  undo-free recovery is possible).
- Comp seams: automatic micro-crossfades (2–5 ms equal-power) where two
  consolidated clips abut with no user fade — implement as a fade policy in
  `audio_slice_pieces` consumers (comp/split) first, then reuse here.
- Warp: render bakes warp; the result is a plain clip at project tempo with
  `follow_tempo` matching the majority of the sources.

## 5. Step sequencer — L

- Pattern model in `daw-core`: lanes (pad/pitch), steps (16/32/64), per-step
  velocity, probability, ratchet (1–4), accent; per-lane swing; variations A–D;
  chain list. Stored on a MIDI clip as a `pattern` field; the clip's notes are
  **derived** (compiled) so playback/export/undo reuse the MIDI path.
- Probability/ratchet: deterministic per bar seed so playback is repeatable
  and offline renders match live.
- Drum Rack integration: lanes default to the rack's 16 pads.
- "Convert to clip" freezes the derived notes into a plain MIDI clip.

## 6. Audio-to-MIDI correction workspace — L

- Review step becomes a workspace: source waveform (staged stem) above the
  generated notes, per-note confidence (needs the transcribers to emit it —
  Basic Pitch frame posteriors / onset strength), solo/audition per stem,
  pitch/timing/velocity edit with the piano roll widgets, "regenerate this
  region" re-running one stem on a window.
- Depends on 1 (clip-window transcription) and the staging lifecycle from A2
  (stems must outlive the review until commit — already true).
- Accuracy work: ground-truth harness (MIDI + rendered audio) reporting note
  precision/recall, onset/offset error, pitch accuracy, velocity correlation,
  instrument classification and tempo error — none of this was measured in
  the reliability pass.

## 7. Audio performance diagnostics — M

- Per-track and per-plug-in DSP time: measure with the monotonic clock around
  each node in the mixer walk (two `Instant::now()` per node per block is
  RT-safe), accumulate into fixed atomics in `SharedTelemetry`, decay in the
  UI. Underrun counter from the CPAL callback's late-callback detection.
- "Who is crackling": rank by max-per-block time over the last N seconds,
  highlight the device card, link from the DSP popover.
- Total latency: `output_latency_frames()` + device latency (already in the
  DSP/latency popover) — correct only after the routing plan (B1).

## Later (larger architectural projects)

- CLAP polyphonic modulation & note expression (new `MidiControlKind`
  variants keyed by note id, piano-roll expression lanes, per-track bend
  range) — XL, needs note-id plumbing end to end (exists: note-instance ids
  1.3) and MIDI 2/MPE export decisions.
- Arranger/section track (sections as marker ranges driving
  insert/delete/duplicate time) — M, after the meter map.
- Session view / clip launcher, notation, VST3 — XL each.
- Smaller: device-card A/B, fit loop to N bars, piano-roll quantize strength
  %, templates, batch export queue, project dependency manager (builds on
  `project_sample_paths` + missing-media dialog, which now include SoundFonts).
````

### FILE `audit/REVIEW_BRIEF.md` (65 lines, 3.1 KB)

````markdown
# OverDAW architecture remediation — review brief

Reviewing: branch `arch-remediation` against `main` (base `e1d3a36`).
Scope: 27 commits, 61 files, +7,420/−2,037 lines. Attached separately:
the compact diff (docs and golden fingerprints excluded) and, optionally,
`audit/ARCHITECTURE_IMPLEMENTATION_PLAN.md` / `IMPLEMENTATION_STATUS.md`.

## What this work does

Phase 0–6.1 of `audit/ARCHITECTURE_IMPLEMENTATION_PLAN.md`:

- Dirty-gated CLAP state snapshots; pad edits without plug-in restart.
- Splitmix note-instance ids and an allocation-free CLAP voice map.
- Bounded/high-priority CLAP event buffer and keyed `param_sent`.
- Fixed 128-frame control grid; table-driven resampler; checkpointed MIDI
  chase; telemetry/seqlock, command-size and threading fixes.
- One edit funnel for undo/dirty/engine sync; MIDI split and fade math moved
  to `daw-core`.
- Stable plug-in uids, cross-machine relink, clip-relative warp markers,
  unambiguous source windows, one active take, per-track CLAP MIDI channel.
- Sample references (`SampleRef`) instead of embedded PCM, background decode.
- Live delay-line growth, one-pass sidechain taps, nested bus routing, stem
  export through engine taps.
- Curated `daw_plugins::host_api` (named ids, EQ response, sampler peaks,
  drum codec).

## Review focus

1. **Audio-thread safety**: no allocation/lock/panic added to `graph.rs`,
   `clap_host.rs`, `note_fx.rs`, `sequencer.rs`; new FIFO/garbage paths.
2. **Latency/PDC**: nested bus ordering, compensation line growth, stem tap
   alignment; 5.1 is intentionally incomplete (see gaps).
3. **Persistence**: format bumps/migrations for warp markers, source windows,
   plugin uids, sample refs; old projects must still open.
4. **Undo/edit funnel**: no direct `record_snapshot`/engine sync escapes;
   gesture and auto-write semantics.
5. **Stem parity**: tap output must equal the old clone/rewrite path; only
   audible closure mounts media/plug-ins.
6. **Model integrity**: routing cycle rejection, take invariants, sanitization.

## Verification already run

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`: 549 tests pass (142 core, 199 engine + 2 golden,
  37 plugins, 169 UI). Goldens unchanged; intentional audio changes are
  called out in their commits.
- `overdaw-review-patch.txt` reverse-applies against the branch.

## Known gaps / non-goals

- **5.1 compiled routing plan** is not implemented; the engine still computes
  its topological order per block and uses stage-based latency. Design note:
  `audit/DESIGN-routing-plan.md`.
- 6.2 metering extension, 6.3 master DSP migration, 6.4 UI decomposition,
  6.5 off-frame plug-in loading, and all Phase 7 I/O epics remain.
- 3.6 track enum split remains deferred; 4.5 cache budget was skipped because
  project-media retention already bounds the cache.

## Output wanted

Concrete findings with file:line, severity, reachable path and user impact.
Do not restate the plan. Flag intentional behaviour changes separately from
regressions. Ask for a specific file's full contents if the diff context is
insufficient.
````

### FILE `audit/ARCHITECTURE_IMPLEMENTATION_PLAN.md` (282 lines, 26.8 KB)

````markdown
# OverDAW Architecture Remediation — Implementation Plan

- **Source:** the architectural audit from 2026-12-10, covering 9 root causes in all five crates.
- **Baseline:** `main` @ `e1d3a36` ("Review fixes Batch 3").
- **Relationship to `AUDIT_FINDINGS.md`:** that file tracks individual bugs. This plan removes the *structural causes* behind many of them. When a batch here closes an audit finding, cite the finding ID in the commit message.

## 0. Verification of the source analysis

I checked the analysis's key claims against the current tree before planning:

| Claim | Status | Evidence |
|---|---|---|
| `save_state()` runs for every mounted plugin on every input frame | **Confirmed** | `daw-ui/src/main.rs:1667-1672` calls `snapshot_clap_states_into_project()` whenever `may_edit`. `clap_sync.rs:273-330` calls `loaded.save_state()` unconditionally, then byte-compares. |
| A changed `extra` section forces a plugin restart | **Confirmed** | `daw-plugins/src/framework.rs:566-572` → `host.request_restart()`. A drum pad meta edit goes through `device_chain.rs:1645-1661` → `update_pad_in_state` → full blob reload. |
| 3-layer `note_id` packing collides | **Confirmed, and worse** | `model.rs:6603` (bits 44–63), `note_fx.rs:86-88` (XOR into bits 60–62, which **overlaps** the loop-iteration field, so u64 IDs can collide before truncation), `clap_host.rs:1530,1573` (mask to 30 bits). |
| Overflow wipes the CLAP event buffer | **Confirmed (when saturated)** | `clap_host.rs:1555-1557` → `queue_all_notes_off` → `input_events.clear()` at `:1651-1653`. `param_sent` is a positional `Vec` (`graph.rs:383`). |
| Chunk size depends on whether any automation exists | **Confirmed** | `graph.rs:2471-2476`. |
| Hardcoded 3-pass mixer and eager delay lines | **Confirmed** | `graph.rs:1566` (`for pass in 0..3`), `graph.rs:226-232` (5 `CompensationDelay`s per slot, `MAX_CHAIN_LATENCY = 32_768`). |
| `RefCell` chase scratch with O(N) scan | **Confirmed** | `sequencer.rs:84,651-743`. |
| Telemetry published outside the seqlock window | **Confirmed** | `graph.rs:2605-2630`: `publish()` runs, then `publish_output_latency()` separately. |
| MIDI-out busy-sleeps at 2 kHz | **Confirmed** | `midi_out.rs:154-156`. |
| `midi_tx` is discarded | **Confirmed** | `daw-ui/src/main.rs:825`. |
| Sync decode on the UI thread | **Confirmed** | `project_files.rs:1198`, `device_chain.rs:1688`, `main.rs:581`. |
| The UI hand-parses plugin state | **Confirmed** | `device_chain.rs:2012` (`eq_response_db`), `:2077` (`decode_sampler_peaks`). The engine also does this: `clap_host::update_pad_in_state`. |
| Promoting DrumRack pad meta to CLAP params | **Needs redesign** | `MAX_PARAMS = 24` (`framework.rs:34`). 16 pads × 6 fields doesn't fit. See 1.2 for the alternative. |

## 1. Ground rules (every batch)

1. **Gate:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must all pass. This is the same gate as `AUDIT_FINDINGS.md`.
2. **RT invariants are non-negotiable.** No allocation, lock, log, or panic on the audio callback. New heap payloads reach the RT thread only through `rtrb` plus the existing garbage-retirement path.
3. **Persistence:** any model/schema change bumps `CURRENT_FORMAT_VERSION` (`model.rs:2032`) and ships a migration in `sanitized_with_report`. Old files must load. Newer-version files keep being rejected as they are today.
4. **One concern per commit**, titled `Arch Phase N batch M: <summary>`. Batches inside a phase are ordered. Phases list their dependencies.
5. **Behaviour changes are explicit.** If a batch intentionally changes rendered audio (1.5, 1.6, Phase 5), update the golden renders in the same commit and record the tolerance in the commit body.
6. **Manual UI check:** test with OverDAW maximized/fullscreen and use in-app screenshots, not computer-use (see memory notes).

Sizes: **S** ≈ under 300 changed lines, **M** ≈ 300–1,500, **L** ≈ 1,500–4,000, **XL** = an epic that needs its own design note before starting.

---

## Phase 0 — Safety net and baselines (S–M, no dependencies)

Do this first. Phases 1, 2 and 5 are refactors whose correctness depends on being able to prove "no unintended change".

- **0.1 Golden render corpus** (`daw-engine/tests/golden/`). Add 8–10 fixture projects: instrument + FX chain; group bus with a return; sidechain from a group; looped/warped audio; hi-res (96 kHz) clip with repitch; arp + chord Note FX into a CLAP-ID-aware test plugin; automation on one track and LFO on another; Sampler/DrumRack. Render offline and store per-fixture peak/RMS plus a downsampled fingerprint, not raw WAVs. Add a `null_diff(a, b) -> dBFS` helper for bit-exact or tolerance comparisons.
- **0.2 Instrumentation counters** (debug/test builds only): `save_state` calls per frame, `request_restart` count, `AudioEngine::new` allocation bytes (a counting `GlobalAlloc` in tests), recovery-write duration, and project JSON size.
- **0.3 Benchmarks** (`#[ignore]` timing tests, matching the existing test style): `sinc_at` throughput, `chase_at` with 250k control events, render callback time for 8 hi-res stems, and `snapshot_clap_states_into_project` with a 20 MB sampler.
- **0.4 Test plugin:** a minimal built-in test CLAP that logs received note IDs, channels and event counts, used by 1.3, 1.4 and 3.7.

**Exit criteria:** baseline numbers are recorded in this file under a "Baselines" heading, and the golden corpus is green.

---

## Phase 1 — Silent bugs and perf bombs (small blast radius, high value)

No dependencies beyond Phase 0. Batches are independent and can land in any order. The suggested order is below.

### 1.1 Dirty-gated CLAP state snapshots (S) — *root cause #2a*
- Add `state_dirty: AtomicBool` (or a generation counter) per loaded instance in `daw-engine/src/clap_host.rs`. Set it from `HostStateImpl::mark_dirty` (`clap_host.rs:664`), from plugin→host param output events, from GUI param edits, and after `load_state`.
- For built-ins, make `framework.rs` bump a shared generation whenever `SharedParams` or `extra` changes, so `mark_dirty` is reliable.
- `snapshot_clap_states_into_project()` should only call `save_state()` on instances where the flag is set (swap it to false). Keep a `snapshot_all_clap_states()` variant for save, export, freeze and bounce, as a guard against third-party plugins that never call `mark_dirty`.
- **Acceptance:** a click with no plugin edit causes 0 `save_state` calls (counter from 0.2). Existing P1-9 "unrelated undo doesn't revert param edit" tests still pass.

### 1.2 DrumRack pad meta without restart (M) — *root cause #2c*
- Split `extra` into two sections: **PCM** (restart-requiring) and **live meta** (gain/pan/pitch/mute/solo/trim per pad). Store live meta in a fixed `[PadMeta; 16]` of atomics inside `SharedParams`, read by the kernel each block.
- In `framework.rs::load`, decide whether to restart by comparing only the PCM section. A meta-only change updates the atomics and calls `mark_dirty`.
- Move the blob layout (`update_pad_in_state`, `clear_pad_in_state`) out of `daw-engine` and into a public `daw_plugins::drum_rack::state` API, the first step of 6.1.
- **Acceptance:** muting a pad while notes sound causes no `request_restart` and no voice cut (a test asserts the voice count stays the same). Old blobs load, with the migration reading the old combined layout.

### 1.3 Single note-instance identity (M) — *root cause #3*
- Add `daw_core::voice::NoteInstanceId` with `fn derive(base: u64, salt: NoteSalt) -> u64`, using a splitmix64-style mix instead of bit-OR/XOR. `NoteSalt` covers `LoopIter(u32)`, `ChordInterval(u8)` and `ArpStep(u32)`. Replace `model.rs:6603` and `note_fx.rs:86` with it.
- In `ClapAudioNode`, replace `id & 0x3FFF_FFFF` with a fixed-size allocation-free **voice map**: a ring of `(u64 note_instance, u8 pitch) → u32 clap_note_id` from a per-node monotonically increasing 30-bit counter. Note-on allocates an entry; note-off looks it up and frees it; a miss falls back to the pitch-match path. Reconcile `held_seq_notes` with the map so it isn't a second copy.
- **Acceptance:** the 0.4 test plugin receives distinct note IDs for every chord voice and every loop repetition, and each note-off matches its note-on. Add a property test that `derive` causes no collisions across 10⁶ realistic `(id, iter, interval)` tuples.

### 1.4 CLAP event buffer overflow and keyed `param_sent` (M) — *root cause #5.4*
- Raise `CLAP_EVENT_CAPACITY` (it's preallocated, so 2,048 costs nothing on the RT path) and **reserve headroom**: note-offs and chokes may use the last 64 slots; note-ons, params and mods may not.
- On saturation, drop the lowest-priority events (param mods, then param values) and **never `clear()`** queued note-ons. Remove the `queue_note_off` → `queue_all_notes_off` escalation (`clap_host.rs:1555-1557`).
- Make `apply_automation` mark `param_sent` only when the push succeeded. Key `param_sent` by `(track_id, plugin_ref, param_id)` through an index map built off-RT with the prepared sequence, instead of by position.
- **Acceptance:** a stress test with 300 automation events plus a chord in one block keeps every note-on/off pair and resends any dropped params in the next block.

### 1.5 Fixed control-rate block (S–M) — *root cause #5.2*
- Replace the automation-dependent `chunk_limit` (`graph.rs:2471-2476`) with a constant `CONTROL_BLOCK_FRAMES` used by both live and offline rendering. Recommendation: **128**, since 64 roughly doubles per-plugin `process()` call overhead. Decide using the 0.3 render benchmark.
- The arp and Note FX should emit events with in-block sample offsets instead of snapping to offset 0.
- **Acceptance:** a golden test shows the LFO/arp render is identical whether or not another track has automation, and identical between live-sized buffers (128/512/2048) and offline export. This changes audio intentionally, so update the goldens.

### 1.6 Polyphase sinc resampler (S) — *root cause #5.1*
- Replace the per-tap `sin`/`cos` in `sinc_at` (`graph.rs:3537`) with a precomputed windowed-sinc table (32 taps × 256 phases with linear phase interpolation; keep the current 32-tap quality). Build it once off-RT (a `OnceLock` populated in `AudioEngine::new`). For downsampling ratios, scale the cutoff by choosing from 2–3 precomputed tables rather than recomputing.
- **Acceptance:** SNR against the old implementation ≥ 100 dB on sweep/noise fixtures, and the benchmark is ≥ 10× faster.

### 1.7 Chase index and `RefCell` removal (M) — *root cause #5.3*
- When building `PreparedSequence` (off-RT), add control-event **checkpoints** every K = 4,096 events. Each checkpoint holds a sparse `(track, controller) → event_index` list containing only keys that appear in the project. `chase_at` should binary-search the checkpoint and then scan forward at most K events.
- Make `restore_track_notes` take `&mut self` (or pass scratch explicitly) and delete `chase_scratch: RefCell` (`sequencer.rs:84`).
- **Acceptance:** chase at 250k events is under 50 µs in the benchmark, and the existing `chase_at_scale_is_linear_and_fires_only_the_latest` test still passes.

### 1.8 Small RT and threading fixes (S, one batch)
- **Telemetry seqlock:** fold output latency and loudness into the single `publish()` generation window (`graph.rs:2605-2630`).
- **`Command` size:** box `SetTrackModulators` and `SetConsumedMidiCcs` payloads, retire them through the garbage path on the RT side, remove `#[allow(clippy::large_enum_variant)]` (`command.rs:304`), and add a `const_assert!(size_of::<Command>() <= 64)`.
- **`EngineCommands`:** coalesce by key across the whole pending queue (not only `back()`), bound it, and surface "engine not consuming" in the status bar when the bound is hit.
- **MIDI out:** while no connections are open, block on `cmd_rx.recv()`. Keep polling only while ports are open (`midi_out.rs:154`).
- **Idle repaint:** don't run `logic` at 10 Hz when stopped with no meters moving. `sample_browser.rs` should use `request_repaint_after(100ms)` while scanning.
- **Dead API:** remove `EngineChannels::midi_tx` and the legacy `MidiInputHost` once `MultiMidiInputHost` covers every caller.
- **Recovery:** skip `write_recovery` when the project generation hasn't changed since the last write.

**Phase 1 exit:** every 0.2/0.3 metric has improved against baseline, the goldens are updated with documented intentional diffs, and `AUDIT_FINDINGS.md` is annotated with what closed.

---

## Phase 2 — Central edit funnel (L) — *root cause #1*

**Depends on:** Phase 1.1 (cheap snapshots make "snapshot before every edit" affordable).

### 2.1 `EditCoordinator` and `DirtyFlags` (M)
- Add a new `daw-ui/src/edit.rs` with these types:
  ```rust
  bitflags! { pub struct Dirty: u16 { SEQUENCE; AUDIO; TEMPO; CLAP; ROUTING; MIXER; MODULATION; NAME } }
  impl DawApp {
      pub(crate) fn edit<R>(&mut self, label: &'static str, dirty: Dirty,
                            f: impl FnOnce(&mut EditCtx) -> R) -> R;
      pub(crate) fn begin_gesture(&mut self, key: GestureKey, label: &'static str);
      pub(crate) fn gesture_edit(&mut self, key: GestureKey, dirty: Dirty, f: impl FnOnce(&mut EditCtx));
      pub(crate) fn end_gesture(&mut self, key: GestureKey);
  }
  ```
- `edit()` owns the invariant order: (1) dirty-gated CLAP snapshot → (2) cheap pre-edit clone (`Shared<Track>`) → (3) mutation → (4) dependent remaps (until Phase 3 makes them unnecessary) → (5) one undo entry → (6) `update_dirty_state` → (7) **targeted** engine sync derived from `Dirty`. Steps 4–7 run once per frame in a `flush_edits()` called at a fixed point in `DawApp::ui`, so several edits in one frame are each recorded and synced once.
- `EditCtx` exposes `&mut Project`, `mark(Dirty)` and `touched_plugin(track, plugin)`. It doesn't expose the engine.

### 2.2 One gesture system (M)
- Replace `gesture_in_progress`/`frame_before`, `clap.param_gesture` (`clap_ui.rs:31`), `device_chain.chain_param_gesture` (`device_chain.rs:41`), and `auto_session`/`auto_write_request` with one `GestureState { key, before: Project, label, auto_write: Option<AutoWriteSession> }`.
- Touch/Latch automation capture becomes a gesture-scoped hook that reads the **pre-mutation** value from `before`. That fixes the post-mutation capture bug by construction.
- Drain auto-write in one place, inside `flush_edits()`. Route `mixer.rs` through it.

### 2.3 Migrate call sites (L, split across 3–4 batches by file group)
1. `device_chain.rs`, `clap_ui.rs`, `clap_sync.rs`
2. `mixer.rs`, `track_inspector.rs`, `auto_write.rs`
3. `timeline.rs`, `piano_roll.rs`, `clip_edit.rs`, `tempo_lane.rs`, `audio_clip_editor.rs`
4. `project_files.rs`, `recording.rs`, `track_render.rs`, `clip_process.rs`, `main.rs`

- Once batch 4 lands, delete `commit_frame_undo`, `skip_frame_undo` and `frame_may_edit`.
- **Lint-like guard test:** a unit test that greps `src/` and fails if `history.record_snapshot`, `sync_*_to_engine`, or `snapshot_clap_states_into_project` appear outside `edit.rs` and the sync module.

### 2.4 Move domain logic down into `daw-core` (S–M)
- Expose `Project::split_midi_clip` from the private `split_midi_at` (`model.rs:5611`) and make `clip_edit.rs::SelectedClip::split` (`:66`) delegate to it. Keep the existing looped-split tests in `clip_edit.rs` and port them to `daw-core`.
- Move `eval_fade_curve` (`graph.rs:3359`) to `daw_core::FadeCurve::eval`. Use it in `timeline.rs::paint_fades`, `audio_clip_editor.rs` and the engine.

**Tests for Phase 2:** a property test that random sequences of N edits followed by N undos return the original project, including CLAP state blobs. Plus a test that two discrete edits in one frame make two undo steps, a test that Touch writes record the pre-gesture value, and a test that an edit changing only `MIXER` sends no `SetSequence`.

---

## Phase 3 — Stable identifiers and model cleanup (L) — *root cause #6*

**Depends on:** Phase 2, because the remaps then live in one place and can be deleted in one place.

### 3.1 Stable plugin IDs (L)
- Add `ClapPluginConfig.id: u64`, assigned in migration and by `Project::allocate_id`. Add `PluginRef { track_id, plugin_id }`.
- Replace `slot: u8` in `ParamLane`, `ModTarget`, `MidiLearnTarget::ClapParam`, `AutoParam::Plugin` and `ClapHosting.editor_slot` with `PluginRef`. The engine compiler (UI→engine sync) translates `PluginRef` to the current slot index, so RT code keeps fast indices.
- Delete `remap_param_slots`/`remap_modulator_slots` and the remap step in `EditCtx`.
- **Migration:** convert slot to ID using the plugin order at load time. Bump the format version.

### 3.2 Cross-machine plugin resolution (S–M)
- On load, if `bundle_path` doesn't exist or fails `is_inside_search_paths` (`clap_host.rs:257`), resolve `plugin_id` against the local scan registry and update the path in memory. Report the substitution in the load report.
- If unresolved, mount a **missing-plugin placeholder** that preserves `state_blob` and params so saving doesn't destroy them.

### 3.3 Clip-relative warp markers (M)
- Change the meaning of `WarpMarker.clip_tick` to clip-relative, and migrate by subtracting `clip.start_tick`. Delete marker shifting in move, paste, insert/delete/duplicate time, retime and split (only split needs to partition and rebase).
- **Tests:** the P1-3 warped split/copy fixtures from `AUDIT_FINDINGS.md`.

### 3.4 Unambiguous audio clip duration (M)
- Replace overloaded `duration_secs` with `source_window_secs` (one cycle of source) plus the existing `length_ticks` as the arrangement length. Migrate using the same heuristic now in `sanitized_with_report`, run once, then delete that repair code.
- Make `retime`, `move_audio_clip` and tempo edits cycle-aware, which closes P1-1.

### 3.5 Single source of truth for takes (M)
- The parent clip stores `active_take: usize`. Notes, path and offset become accessors over `takes[active_take]` (with an implicit single take when `takes` is empty).
- `trim_left` and slip/relink/comp operate on the take. Remove `self.takes.clear()` from `trim_left`.

### 3.6 Track kind typing (L, **optional and deferrable**)
- Introduce typed views first (`track.instrument() -> Option<&InstrumentData>` and similar) and route new code through them. Do the full `TrackContent` enum split only if guard-related bugs keep showing up after Phase 2/3. It touches nearly every file and has the worst churn-to-benefit ratio in this plan.

### 3.7 Multi-channel CLAP MIDI (S–M)
- Carry the MIDI channel through `NoteSink` into `ClapAudioNode` (notes, CC and pitch bend) instead of hardcoding 0 (`0x90`, `0xB0`, `Pckn::new(0, 0, …)`). The source is the SMF channel split and per-track input channel.

---

## Phase 4 — Project asset table; PCM out of `state_blob` (L) — *root cause #2b/#2d, #6.4, #8.2–8.3*

**Depends on:** 1.1 and 1.2, which remove the urgent perf bombs, and Phase 2, so asset edits go through the funnel.

### 4.1 Asset table (M)
- Add `Project.assets: BTreeMap<AssetId, AssetEntry { path, content_hash, frames, sample_rate, channels }>`. Clips and takes store an `AssetId` instead of `file_path: String`. The migration builds the table from existing paths.
- Relink, Collect All & Save, orphan cleanup (freeze/bounce/reverse leftovers) and `check_destination` all operate on the table. Every one of these is currently a deep tree walk.

### 4.2 Sampler/DrumRack reference samples (L)
- Add a public, versioned `daw_plugins::state::SampleRef { path, content_hash, frames }` encode/decode API. Plugin and host share it, so there's no hand-parsing.
- Sampler/DrumRack state stores `SampleRef`s. The plugin decodes on its **own loader thread** and swaps PCM into the kernel through a lock-free handoff, so changing samples needs no restart.
- The host resolves `SampleRef.path` through the asset table before `load_state`, which handles relink and Collect All.
- An **embed mode** keeps today's ODX1 PCM embedding for standalone `overdaw-clap` use in other hosts. It's also the fallback when a referenced file is missing but embedded PCM exists.

### 4.3 Migration of embedded PCM (M)
- On open, extract embedded PCM into `<project>/Media/Samples/<hash>.wav`. For an unsaved project, use the recovery cache directory and move the files on first save. Then rewrite blobs to `SampleRef`. Never delete the source until the save is atomic (`AtomicFile`).

### 4.4 Off-UI-thread I/O (M)
- Route `LoadSampleAudio` (`project_files.rs:1198`), `load_drum_pad_sample` (`device_chain.rs:1688`) and `main.rs:581` through `MediaLoader`, with pending/loaded states in the UI.
- Run Collect All on a background job with progress and cancellation.

### 4.5 `AudioBufferCache` budget (S–M)
- Add a byte budget (default: 25% of RAM, capped at 4 GiB) with LRU eviction of entries whose `Arc` strong count is 1, meaning the engine schedule doesn't hold them. Tempo renders count toward the budget.

**Acceptance:** a project with a 20 MB-sample Sampler serializes to under 100 KB of JSON. Recovery-write time stays flat in sample size. Ten slider tweaks add about 0 MB to undo memory. A project using old ODX1 PCM opens, saves, and reopens without losing audio.

---

## Phase 5 — Compiled routing graph (XL) — *root cause #4*

**Depends on:** Phase 0 goldens (mandatory) and 3.1 (stable IDs simplify node keys). Start with a one-page design note (`audit/DESIGN-routing-plan.md`).

### 5.1 `RoutingPlan` compiled off-RT (L)
- Nodes are tracks, groups, returns and master. Edges are outputs, pre/post sends and sidechain taps.
- Topologically sort with cycle detection. The UI rejects cycle-creating routing with a message. Compute per-node latency and the compensation delays needed. Swap the plan in atomically (the `PreparedSequence` pattern plus retirement).

### 5.2 Allocate on need (M)
- Delay lines live in the plan and are sized to the actual required delay; zero-latency paths get none. `TrackChannel` keeps only the per-block scratch.
- **Target:** `AudioEngine::new` under 2 MiB (0.2 counter), down from about 110 MiB.

### 5.3 Same-block sidechain and a single DSP pass (M)
- Sidechain sources are ordered before consumers in the topo order, so detection reads same-block audio (no 1-chunk lag). Taps are explicit plan nodes.
- Remove the saved/restored smoother double pass (`saved_util_trim` etc., `graph.rs:1845,2028`).

### 5.4 Nested routing (S–M)
- Allow group→group, return→group and return→return in the model and UI. The plan handles them, and validation runs at the model level.

### 5.5 Stem export via taps (M)
- `export_tracks_to_wav` renders the live plan with a tap on the requested node instead of cloning and mutating `muted`/`solo`/`sends`/`output_bus`/`dry_muted_ids`.

**Migration strategy:** run the old and new mixers side by side behind a test-only switch until every golden null-diffs at or below −120 dBFS, except the intentional sidechain-alignment fix (documented). Then delete the 3-pass path in its own commit.

---

## Phase 6 — Crate boundaries and UI structure (L, can run alongside Phase 5)

**Depends on:** Phase 2 for the UI work, and 1.2/4.2 for the plugin state APIs.

- **6.1 Curated `daw_plugins::host_api`:** named param ID constants, `eq::response_db`, `sampler::peaks(state)`, `dynamics::gain_reduction`, and the drum rack and sampler state codecs. Make everything else `pub(crate)`. Delete `device_chain.rs:2012,2077` and `by_id(4, …)`-style literals.
- **6.2 Metering extension:** replace `METER_PARAM_ID` (`framework.rs:38`) with a private CLAP extension (`"com.overdaw.meter/1"`) that exposes a typed meter snapshot (GR dB, a voice mask as `u16`). External hosts using `overdaw-clap` no longer see a fake parameter. Keep reading the old parameter for one version if older saved states depend on it (they shouldn't, since it's read-only).
- **6.3 One DSP implementation:** move the master built-in Delay/Reverb switches onto the CLAP master rack using the `daw-plugins` kernels. The migration converts the flags into `master_effects` entries. Delete `fx.rs`'s duplicate `StereoDelay`/`StereoReverb`/`StereoSvfFilter` once nothing uses them. Review `synth.rs` separately; keep it if it's the fallback instrument.
- **6.4 `DawApp` decomposition** (incremental, no behaviour change):
  - Extract `ModalStack`/`FocusManager`, which owns `popup_open_last_frame`, `dialog_keyboard_id` and escape routing.
  - Split `timeline.rs` into `timeline/{layout, hit_test, drag, paint, commands}.rs`, and `piano_roll.rs` the same way. Drag state machines emit edits through the Phase 2 funnel and never mutate directly.
- **6.5 Plugin loading off the frame:** preload bundles and do discovery off the UI thread where CLAP threading rules allow, and spread instantiate/activate across frames with a "loading" placeholder so inserting a heavy plugin doesn't freeze the window. Verify each step against the CLAP threading spec before moving it.

---

## Phase 7 — Streaming I/O and subprocess isolation (XL epics, long-term)

Each item needs a short design note before starting.

- **7.1 Streaming recording:** RT → `rtrb` → writer thread → WAV on disk, patching the header every N seconds so a crash leaves a recoverable file. Restructure `RecordSession` as `Vec<TrackRecorder>` (which removes the `extra_audio` special-casing and the final-drain bug) and make `unsaved_take` a `Vec`.
- **7.2 Streaming export:** two-pass normalization through a temp f32 WAV, and streaming FLAC encoding with no full-file `Vec<i32>` or in-memory sink.
- **7.3 Worker IPC:**
  - Add a lightweight `overdaw-worker` binary target with no eframe.
  - Replace the `progress.txt`/`cancel.flag` polling with JSON-lines over stdin/stdout. A closed pipe means the parent died, so the worker exits.
  - Stage stem export into a sibling directory and swap it in with a single rename, keeping the old directory until the swap succeeds.
- **7.4 Live plugin crash isolation:** as an interim step, add a pre-mount probe (instantiate, activate and process one block in the worker before the first live mount of an unknown plugin; remember the result per plugin version). The end state is out-of-process hosting with shared-memory audio, which is a separate project.

---

## Dependency summary

```
Phase 0 ──► Phase 1 (1.1…1.8, independent)
              │
              ├─1.1──► Phase 2 (edit funnel) ──► Phase 3 (stable IDs, model) ──► Phase 5 (routing DAG)
              │                     │                                   ▲
              └─1.2──► Phase 4 (assets) ◄──────┘                         Phase 0 goldens
                                    Phase 6 (boundaries/UI) ◄── Phase 2, 1.2/4.2
                                    Phase 7 (I/O epics) — independent, after Phase 2
```

## Open decisions (defaults if nobody objects)

1. **Control block size:** 128 frames, confirmed with benchmark 0.3 (1.5).
2. **Track enum split (3.6):** deferred; typed views only.
3. **Master built-in Delay/Reverb (6.3):** migrate to the CLAP master rack and remove the switches.
4. **Sample storage default (4.2):** reference files in `Media/`, with embed as an opt-in export option for standalone `overdaw-clap` presets.
5. **Phase 5 parity bar:** −120 dBFS null on all goldens except documented intentional fixes.
````

### FILE `audit/DEEP_ANALYSIS-2026-12-11.md` (235 lines, 24.3 KB)

````markdown
# OverDAW Deep Analysis — 2026-12-11

- **Mode / scope:** `full` — what to improve next, across `daw-core`, `daw-engine`, `daw-plugins`, `daw-ui`, `overdaw-clap`, plus the open plan items in `audit/IMPLEMENTATION_STATUS.md`. Checklists 1–9 were walked; the deep pass concentrated on recording crash-safety (just landed), nested-bus latency, freeze/bounce tails, and the still-open audit item. UI polish and a line-by-line DSP kernel listen were not repeated.
- **Tree:** `1147fcb` “feat(recording): crash-safe take journal (Plan 7.1, step 1)”. `git status` clean.
- **Commands run:** `.opencode/skills/daw-deep-analysis/scripts/metrics.ps1` (exit 0). `cargo fmt`, `cargo clippy`, and `cargo test` were **not** re-run this session. A prior session on this same commit reported those three at exit 0; that result is not claimed here.
- **Metrics:** script output is appended.

## Executive summary

The tree is in good shape for a DAW that just landed plug-in probing, spread mounts, and a recording journal: no new audio-callback lock or panic turned up in the real-time lead list, and the previous open P0s stay fixed. The next work is not a new feature.

1. **The crash-safe journal does not survive the crash it was written for.** A take that dies before the first 2 s header patch is deleted on recovery, and a relaunch inside 30 s never mentions the file.
2. **Nested buses with plug-in latency are aligned to one stage, not to the path.** `Track → send → Return → Group(latent)` is delayed twice; nested latent groups are delayed once and arrive late. `output_latency_frames()` reports one stage either way.
3. **Freeze and bounce still cut plug-in tails at 1.5 s.** Export can extend for tails; track render cannot.

Do the journal recovery holes first. They are small, they are on the commit that just landed, and a short punch-in is a normal take. Streaming the take to disk (7.1 step 2) comes right after, so an hour-long record stops living entirely in RAM. Plan 5.1 is the next structural batch, because the latency bug is real and a local special-case in `align_sends` will miss the nested-group case. Leave out-of-process plug-in hosting and the `DawApp` split until those two are in.

## Findings

### P1 — Crash recovery drops an unpatched journal and hides a fresh one

- **Where:** `crates/daw-ui/src/recording_journal.rs:18` (`HEADER_INTERVAL` = 2 s), `:107-110` (header rewrite only after that interval), `:186-200` (files younger than 30 s are skipped; a WAV whose header duration is 0 is deleted). Startup calls this once from `crates/daw-ui/src/main.rs:173` via `recover_journaled_takes` (`recording.rs:1446-1468`).
- **Confidence:** Verified (source). The unit test `header_is_valid_mid_recording_so_a_crash_keeps_audio` sleeps past the 2 s interval and then `mem::forget`s the journal, so the writer thread is still alive and the header has already been patched. It does not simulate process death inside the first interval, and it never calls `recover_orphans` on a 0-frame file.
- **Reachable path:** Record, and kill the process (or lose power) before the writer has flushed a header that includes samples. hound 3.5.1 `WavWriter::create` writes through a `BufWriter` and only `flush()` rewrites the data-chunk size (`hound` `write.rs` `flush`, used at `recording_journal.rs:88` and `:108`). Until that flush, `WavReader::duration()` is 0 even after the buffer has spilled sample bytes to disk. Reopen immediately: `ACTIVE_GRACE` (30 s) treats the file as another live OverDAW and skips it, so the status line never appears. Reopen after 30 s: duration is 0, and `recover_orphans` deletes the file.
- **Impact:** A punch-in shorter than 2 s, or a crash in the first 2 s of any take, is removed on the recovery pass that was supposed to keep it. A longer take that already patched once is kept on disk, but the relaunch right after the crash — the one the user actually does — stays silent. The samples also still live in `AudioTake.samples` (`recording.rs:136`); the journal is a mirror, and a killed process does not run `Drop` to finalize it.
- **Fix direction:** Patch the header on every append (the UI drain is already the cadence; one seek per drain). In `recover_orphans`, if the file is longer than a 0-frame header, set the data-chunk size from the byte length (stereo f32, 8 bytes/frame) and keep the file. Decide “another instance is recording” from the pid in the filename (`recording_journal.rs:76-80`) being alive, and recover a dead pid immediately. Add a test that writes samples, drops the writer without `finalize`, reopens, and asserts `recover_orphans` returns a readable WAV with those frames. A second test passes `now` equal to the file mtime and asserts the dead-pid file is still moved.

### P1 — Stage latency double-delays a return into a latent group, and under-delays nested groups

- **Where:** `crates/daw-engine/src/graph.rs:636-654` (`uncapped_latencies` is the max chain per stage, not the sum along a path), `:2112-2117` and `:2212-2218` (every instrument send is delayed by the whole `group_latency` whenever any group is latent), `:2249-2255` and `:2289-2303` (a bus-bound node is summed into its target with no path delay; master alignment is `group_latency + return_latency` for a top-level track and `return_latency` for a group). `output_latency_frames` adds the three stage maxima (`:2702-2704`, `total_latency` at `:657-660`).
- **Confidence:** Likely — traced, not rendered. `nested_returns_and_return_into_group_render` (`:7628-7658`) asserts the nested path is audible. It uses the demo project, whose plug-ins report 0 latency, so it cannot see this.
- **Reachable path:** Put a latent plug-in on a group (lookahead limiter, linear-phase EQ) and route a return into that group: track send → return → group. Or nest two groups that each report latency and route a track through both.
- **Impact:** Sample numbers at 48 kHz, instrument latency 0, return latency 0, one group plug-in at 1000 samples (20.83 ms):
  - Dry track to master is delayed by `align_delay = 1000` and arrives at sample 1000. Reported latency is 1000.
  - Send → return → that group: `align_sends` delays the send by 1000 before the return, then the group plug-in adds another 1000. The wet path arrives at sample 2000. The return is a 21 ms slap behind the dry track, and PDC tells the rest of the session the mix is aligned to 1000.
  - Two nested groups of 1000 each: `group_latency` is `max = 1000`, not 2000. The inner plug-in adds 1000 and the outer plug-in adds another 1000, so the path arrives at 2000 while a sibling track was delayed only to 1000. The nested bus is late by 21 ms, and the reported latency is still 1000.
  - Flat projects and zero-latency buses stay where the existing tests put them. Goldens skip `output_latency_frames`.
- **Fix direction:** This is Plan 5.1 (`audit/DESIGN-routing-plan.md`), not a tweak to `align_sends`. A special case for “return whose output is a group” leaves the nested-group case late. Phase 1 only: compile the plan off the audio thread and null-diff it against the current walk on the golden corpus before any live switch. Prove the two examples above with a latent test plug-in: the return→group path and the dry path peak on the same sample, and two nested 1000-sample groups report `output_latency_frames() == 2000` with the nested path and a parallel track peaking together.

### P2 — Freeze and bounce still cut tails at 1.5 s

- **Where:** `crates/daw-ui/src/track_render.rs:119-125` builds `ExportConfig` with `..ExportConfig::default()`. The default is `tail_secs: 1.5` and `auto_plugin_tail: false` (`crates/daw-engine/src/export.rs:252-264`). The clip length is that render’s duration (`track_render.rs:203-207`).
- **Confidence:** Verified (source). The 2026-12-09 probe already showed an 8 s song with a 100 %-wet delay writing 9.5 s on this config and 10.625 s with `auto_plugin_tail: true`. The call site has not changed.
- **Reachable path:** Freeze or Bounce a track whose insert is a delay, reverb, or any CLAP with a tail longer than 1.5 s. The export dialog’s tail option does not apply to this path.
- **Impact:** The frozen clip ends while the live track would still be ringing. The missing tail is what gets committed.
- **Fix direction:** Set `auto_plugin_tail: true` on the track-render config (the 30 s cap in `MAX_AUTO_TAIL_SECS` already bounds it). Add a freeze test whose delay tail is past 1.5 s and assert the frozen clip’s duration covers a sample that is still above the noise floor.

### P2 — A long take is still one `Vec` in RAM, and a journal failure is silent

- **Where:** `crates/daw-ui/src/recording.rs:136` (`AudioTake.samples`), `:169-174` (the journal copies newly appended samples), `:178-185` (`start_journal` returns `None` with no status when the data dir or the file cannot be created). Disk-full stops the writer and keeps going (`recording_journal.rs:101-106`). Parked takes still hold the buffer (`recording.rs:218-231`).
- **Confidence:** Verified (source).
- **Reachable path:** Record one stereo track at 48 kHz for an hour, or fill the disk during a take, or run with `LOCALAPPDATA` unset so `data_dir()` is `None` (`app_settings.rs:9-19`).
- **Impact:** One hour, stereo, f32 is about 1.4 GB resident per recorded track, plus a second copy queued to the journal thread (`recording_journal.rs:140` allocates the unsent slice). A crash after the journal has stopped still loses everything since the last successful patch, and the UI never said the journal stopped. This is the remainder of Plan 7.1; step 1 did not change the commit path.
- **Fix direction:** After the P1 recovery holes, make the writer thread the take (Plan 7.1 step 2 in `audit/DESIGN-streaming-io.md`): temp WAV next to the destination, peaks only in the UI, parked takes are paths. Surface a status when `start_journal` fails or the writer drops on I/O error. Prove it with the design’s kill test (drop the writer, reopen, read every patched frame) and a disk-full injection that ends the take and tells the user.

### P1 — Third-party CLAP plug-ins still process in-process (mitigated, deferred)

- **Where:** Live `process()` is still in `crates/daw-engine/src/clap_host.rs` on the audio callback. First mount of a third-party bundle is now gated in `crates/daw-ui/src/clap_sync.rs:551-574` through `plugin_probe` / `plugin_worker::probe`.
- **Confidence:** Verified (source). Same deferral as `audit/AUDIT_FINDINGS.md`, with Plan 7.4 phase A now landed (`cf6cf96`).
- **Reachable path:** A bundle that passes the probe (load, activate, one silent block, one note, state round-trip) and then crashes on later state, automation, or GUI. “Mount anyway” skips the block.
- **Impact:** That crash still takes down the process. Built-ins are not probed and are not the risk. Phase A covers the common first-load failure; it is not isolation.
- **Fix direction:** Leave Plan 7.4 phase B (`audit/DESIGN-plugin-isolation.md`) until the journal and the routing plan have landed. The probe cache and the “Mount anyway” path are the right interim.

### P3 — Smaller residuals (still true)

- **Failed `start_processing` keeps its latency.** `clap_host.rs:1766-1771` `latency()` ignores `start_failed`; `:2252-2256` latches the failure and the effect then passes dry audio. Other tracks stay delayed by a plug-in that is no longer processing. Clear latency to 0 when `start_failed` is set, and surface it on the device card.
- **`AtomicFile::commit` does not sync the parent directory** (`crates/daw-core/src/file_io.rs:70-77`). The staged file is `sync_all`’d, then renamed. A power loss in the gap after “Saved” can still lose the directory entry on some filesystems.
- **Installer replaces a plug-in by deleting it first** (`scripts/install-free-clap-plugins.ps1:115-116`). A failed copy leaves no working install. Stage to a sibling, then swap.
- **Shift on a stepped slider still moves a full step** (`crates/daw-ui/src/theme.rs:2167-2185`). `unit` becomes 0.2, then `steps.signum() * step` throws the magnitude away.
- **Meter parameter id is still `METER_PARAM_ID` (`0xFFFF_0001`)** in `crates/daw-plugins/src/framework.rs:39`. Plan 6.2 (`com.overdaw.meter/1`, read the old id for one version) is unfinished and is not user-visible until another host consumes the bundle.

Stem-set commit is no longer the partial-replace bug from 2026-12-09. `commit_staged_stems` (`crates/daw-ui/src/plugin_worker.rs:555-619`) moves destinations to `.bak`, then restores them on failure.

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Healthy | CPAL callback still renders through `AudioEngine`; metrics’ `.lock()` / `panic!` hits are MIDI connect, audio-to-MIDI workers, plugin state, and tests. Analyzer publish is atomics (`command.rs:975-991`). |
| Timing & tempo | At risk | Tick/sample math was not re-audited. Nested-bus PDC (above) shifts audio by whole plug-in latencies on paths 5.4 allows. |
| CLAP & built-in plugins / PDC | At risk | Flat PDC and phase-A probing are in place. Stage-max compensation is wrong once a latent plug-in sits on a nested bus. In-process `process()` remains. |
| Recording, export & file safety | At risk | Journal exists and a patched header is a real WAV. Recovery deletes the unpatched case and ignores a file younger than 30 s. Takes are still RAM-resident. Export streaming for normalize/FLAC is still the full-buffer path (`export.rs` `collected: Vec<f32>`). |
| Persistence & formats | Healthy | No new format bug in this pass. Format 3 master Delay/Reverb migration is already documented as a sound change. Parent-directory fsync remains P3. |
| DSP correctness | Healthy | Not re-listened. Recent spectrum/tuner read the existing telemetry ring; the FFT butterfly fix is already on `main`. |
| UI focus, shortcuts & DPI | Healthy | Not re-walked end to end. Shift+stepped-slider is the only shortcut miss reconfirmed. |
| Undo / clipboard / automation | Healthy | No new mutation path outside the edit funnel showed up in the recording and render paths that were read. |
| Perf & scalability | At risk | Hour-long takes are O(duration) RAM. Drum-rack state compare still expands inline PCM on the UI thread (`clap_sync.rs:503-511`), which is the leftover of plan 6.5. `model.rs` / `timeline.rs` / `graph.rs` are 11k / 8.4k / 8.3k lines; size alone is not a defect. |
| Tests & CI | Healthy | 730 `#[test]` across the workspace. CI `cargo check`s `jack,pipewire` and `asio`; it does not run those backends. The new journal tests miss the crash window they name. |

Checked and left alone: real-time lead sites are off the CPAL callback (MIDI `try_lock` is on the midir callback; `framework` `extra.lock` is state save/load). Loop/tempo lock during record and the audible-closure freeze discard are already tested. Worker IPC is still polled files (`plugin_worker.rs`), as Plan 7.3 describes; that is a design item, not a new defect.

## Prior audit re-verification

`audit/AUDIT_FINDINGS.md` has one open item.

- **P1 in-process third-party CLAP — Still open, mitigated.** Phase A probe is in `clap_sync.rs:551` and `plugin_probe.rs`. `process()` is still in-process. See the finding above.
- **P2 freeze/bounce tail (2026-12-09 verify, not in `AUDIT_FINDINGS.md`) — Still open.** `track_render.rs:119-125`.
- **P2 installer digest — Done.** `AUDIT_FINDINGS.md` “Resolved” 2026-12-10; pins live in `plugins/free-clap-plugins.json`. Not re-hashed this pass.
- **P3 stem-set partial commit — Done.** `plugin_worker.rs:555-619` rolls back `.bak` files.
- **P3 `start_processing` latency — Still open.** `clap_host.rs:1766`.
- **P3 `AtomicFile` parent sync — Still open.** `file_io.rs:70-77`.
- **P3 installer delete-before-copy — Still open.** `install-free-clap-plugins.ps1:115-116`.
- **P3 Shift on stepped sliders — Still open.** `theme.rs:2185`.

## Recommended sequence

1. **Journal recovery (small, do this next).** Patch the WAV header every drain, recover from file length, replace the 30 s mtime grace with a dead-pid check, and add the two tests in the P1 finding. This finishes what `1147fcb` claims.
2. **7.1 step 2, streaming take.** Writer thread owns the WAV; the UI keeps peaks; parked takes are paths. Do it immediately after step 1 so the recovery rules are not rewritten twice.
3. **Freeze/bounce auto-tail.** One config flag and one test. Independent of recording; fine in the same week.
4. **Plan 5.1 phase 1.** Compile `RoutingPlan` off the audio thread and null-diff goldens before switching the live walk. The return→group and nested-group numeric cases above are the acceptance tests. Splitting `graph.rs` in the same change would mix a refactor with the latency fix; split only after the plan is the live path.
5. **Then, not before:** 7.2 streaming normalize/FLAC, 7.3 JSON-lines worker, 6.2 meter id, 6.5 drum-rack live meta (only if pad edits hitch), 7.4 phase B out-of-process hosting, 6.4 `DawApp` / `timeline.rs` / `piano_roll.rs` decomposition.

Anything that needs ears: the 21 ms return→group flam once a latent plug-in is on the group, and a frozen reverb tail past 1.5 s. The journal bug does not need a listen; a killed process and a reopen are enough.

## Not checked

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo check -p overdaw-clap` — not run this session.
- No listening pass, no audio device, no ASIO/JACK/PipeWire session. CI only `cargo check`s those features.
- Timing round-trips, SMF malformed-file cases, shortcut/Escape/DPI, and per-kernel NaN/denormal tests were not re-executed. Prior coverage is assumed only where a current `path:line` is cited above.
- Plan 7.4 phase B and Plan 5.1 are designs, not code; they were not implemented and not benchmarked.
- `assert_no_alloc` tests were not re-run. The callback sites read for this pass (mixer render, `push_analyzer`) do not allocate; that is not a proof of every block the callback can reach.

## Appendix — metrics

```
=== OverDAW metrics ===
Root: C:\Users\jhdga\OneDrive\Documents\ChatGPT\over_daw
Date: 2026-12-11 00:48

--- Git ---
1147fcb feat(recording): crash-safe take journal (Plan 7.1, step 1)
cf6cf96 feat(clap): safety-check third-party plug-ins before their first mount (plan 7.4 phase A)
f99cbe3 refactor: move master Delay/Reverb onto the CLAP master rack (plan 6.3)
fd2ed49 docs: 6.5 status
4672dd2 feat(clap): spread plug-in mounts across frames (plan 6.5)
d4f1a9b docs: design notes for streaming I/O (7.1-7.3) and plug-in isolation (7.4)
67e1794 feat: track templates
5bf3dab fix(ui): stack card contents vertically inside horizontal rows
072d123 feat: chromatic tuner in the track inspector
6d2c03e feat(eq): live spectrum analyzer behind the EQ curve
eaf04cd fix(audio-to-midi): correct the FFT butterfly in the spectral transcriber
7990ce4 fix(installer): pin SHA-256 for release assets without GitHub digests
e6be370 ci: fix bindgen args for the ASIO check
9fa6070 ci: add the ASIO SDK root to the include paths
fb68e72 ci: fetch the ASIO SDK ourselves on Windows
Status:
(clean)

--- Size & tests per crate ---
daw-core       files=16   LOC=16328   #[test]=164
daw-engine     files=26   LOC=31260   #[test]=275
daw-plugins    files=16   LOC=6768    #[test]=51
daw-ui         files=38   LOC=49802   #[test]=240
overdaw-clap   files=1    LOC=5       #[test]=0

--- Largest files (top 15) ---
 11038  crates\daw-core\src\model.rs
  8441  crates\daw-ui\src\timeline.rs
  8262  crates\daw-engine\src\graph.rs
  5693  crates\daw-ui\src\piano_roll.rs
  4759  crates\daw-engine\src\clap_host.rs
  3739  crates\daw-ui\src\recording.rs
  3727  crates\daw-ui\src\main.rs
  3505  crates\daw-engine\src\export.rs
  2776  crates\daw-ui\src\project_files.rs
  2740  crates\daw-ui\src\theme.rs
  2689  crates\daw-ui\src\device_chain.rs
  2401  crates\daw-ui\src\mixer.rs
  1565  crates\daw-engine\src\sequencer.rs
  1548  crates\daw-ui\src\clap_ui.rs
  1503  crates\daw-engine\src\audio_file.rs

--- Pattern counts: ALL crates ---
unsafe blocks                14
lock() calls                 14
Mutex/RwLock mentions        12
alloc-shaped calls           1881
unwrap()                     1934
expect()                     116
panic/todo/unimplemented     34
TODO/FIXME/XXX/HACK          0

--- Pattern counts: RT crates (daw-engine + daw-plugins) ---
unsafe blocks                14
lock() calls                 14
Mutex/RwLock mentions        12
alloc-shaped calls           449
unwrap()                     844
expect()                     42
panic/todo/unimplemented     10
TODO/FIXME/XXX/HACK          0

--- Lead sites in RT crates (unsafe / lock / panic-todo) ---
crates\daw-engine\src\audio_to_midi\stems.rs:119: .lock()
crates\daw-engine\src\audio_to_midi\stems.rs:142: .lock()
crates\daw-engine\src\audio_to_midi\stems.rs:152: .lock()
crates\daw-engine\src\audio_to_midi\stems.rs:163: .lock()
crates\daw-engine\src\audio_to_midi\transcribe.rs:829: .lock()
crates\daw-engine\src\audio_to_midi\transcribe.rs:850: .lock()
crates\daw-engine\src\audio_to_midi\transcribe.rs:860: .lock()
crates\daw-engine\src\audio_to_midi\transcribe.rs:1143: .unwrap_or_else(|| panic!("expected A4 (69) from the model, got {notes:?}"));
crates\daw-engine\src\audio_to_midi\worker.rs:509: PipelineProgress::Error(message) => panic!("worker error: {message}"),
crates\daw-engine\src\audio_to_midi\worker.rs:540: panic!("cancellation reported as an error: {message}");
crates\daw-engine\src\clap_host.rs:465: let Ok(entry) = (unsafe { PluginEntry::load(&bundle_path) }) else {
crates\daw-engine\src\clap_host.rs:937: let entry = unsafe { PluginEntry::load(&path) }
crates\daw-engine\src\clap_host.rs:3704: unsafe { PluginEntry::load_from_raw(&INFINITE_TAIL_ENTRY, c"/virtual/infinite-tail.clap") }
crates\daw-engine\src\clap_host.rs:3711: unsafe { PluginEntry::load_from_raw(&MONO_ENTRY, c"/virtual/mono.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:3832: unsafe { PluginEntry::load_from_raw(&SPLIT_STEREO_ENTRY, c"/virtual/split.clap") }
crates\daw-engine\src\clap_host.rs:4027: unsafe { PluginEntry::load_from_raw(&STATELESS_ENTRY, c"/virtual/stateless.clap") }
crates\daw-engine\src\clap_host.rs:4191: unsafe { PluginEntry::load_from_raw(&LONG_LATENCY_ENTRY, c"/virtual/long-latency.clap") }
crates\daw-engine\src\clap_host.rs:4196: unsafe { PluginEntry::load_from_raw(&LATENCY_ENTRY, c"/virtual/latency.clap") }.unwrap()
crates\daw-engine\src\clap_host.rs:4201: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4203: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4394: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4396: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4488: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4490: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4562: .unwrap_or_else(|| panic!("{id} missing"))
crates\daw-engine\src\graph.rs:4333: panic!("expected retired tempo map");
crates\daw-engine\src\midi_in.rs:320: self.producers[slot] = handoff.lock().ok().and_then(|mut guard| guard.take());
crates\daw-engine\src\midi_in.rs:322: .lock()
crates\daw-engine\src\midi_in.rs:357: .or_else(|| state.handoff.lock().ok().and_then(|mut guard| guard.take()));
crates\daw-engine\src\midi_in.rs:361: .lock()
crates\daw-engine\tests\golden.rs:196: other => panic!("unknown fixture {other}"),
crates\daw-engine\tests\golden.rs:227: .unwrap_or_else(|e| panic!("render {}: {e}", out.display()));
crates\daw-plugins\src\framework.rs:350: if let Ok(mut slot) = self.extra.lock() {
crates\daw-plugins\src\framework.rs:356: self.extra.lock().is_ok_and(|slot| slot.as_slice() == bytes)
crates\daw-plugins\src\framework.rs:361: .lock()
crates\daw-plugins\src\host_api.rs:289: .unwrap_or_else(|| panic!("{}: param {id} missing", preset.name));
crates\daw-plugins\src\presets.rs:284: panic!(
crates\daw-plugins\src\presets.rs:295: .unwrap_or_else(|| panic!("{}: no param {id} on {}", preset.name, info.name));

--- TODO/FIXME sites (all crates, case-sensitive) ---
```

Pattern counts are leads. The locks and panics above were traced: MIDI connect/disconnect and `try_lock` on the MIDI callback, audio-to-MIDI workers and their tests, CLAP `unsafe` loads (tests plus bundle open), plugin state blobs, and test assertions. None of those `.lock()` or `panic!` sites sit on the CPAL output callback.
````

### FILE `audit/DEEP_ANALYSIS-2026-12-09-verify.md` (267 lines, 21.6 KB)

````markdown
# OverDAW Deep Analysis — 2026-12-09 (verification pass)

- **Mode / scope:** `verify` — every open item in `audit/AUDIT_FINDINGS.md`, plus a diff audit of
  the fixes in `b35db17` and `9f4632e` and a re-check of the consolidated P0–P3 list in
  `git show b35db17:audit/AUDIT_FINDINGS.md`.
- **Tree:** `9f4632e` “Tier 2: CLAP plug-in tails, export auto-tail, decoded-cache LRU budget”.
  No source changes are uncommitted; only the untracked `diffs/` snapshot artifacts.
- **Commands run:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D
  warnings`, `cargo test --workspace` and `cargo check -p overdaw-clap` all exit 0.
  Test counts: daw-core 112, daw-engine 176 (1 ignored), daw-plugins 35, daw-ui 155 — **478
  passed, 1 ignored**.
- **Metrics:** `scripts/metrics.ps1` was attempted, but it is Windows-path-specific and fails on
  Linux (`Cannot bind argument to parameter 'Path' because it is null`). Test counts below are
  from Cargo.

## Executive summary

The current `AUDIT_FINDINGS.md` is substantially accurate. Every prior P0/P1/P2 except the two
listed “Still open” items has a current code fix and, for almost all of them, a regression test;
the build gate is green. The genuinely remaining user-facing risks are:

1. **P1 — third-party CLAP plug-ins still run in-process.** A crashing or hanging plug-in takes
   down or wedges the app. This is a real user-facing crash/data-loss risk, deliberately deferred.
2. **P2 — freeze/bounce truncates plug-in tails.** `track_render.rs` uses the default 1.5 s export
   tail and does not enable the new plug-in-tail option, so a long delay/reverb tail is cut off
   when a track is frozen or bounced. This is not in `AUDIT_FINDINGS.md`; verified with a probe.
3. **P2 — the installer still installs older release assets without a digest.** Genuine
   supply-chain risk, not an in-app functional bug; it cannot be fixed without the release files.

The audit’s other “Still open” caveat (in-process CLAP) is the only P1. I found no regressions in
the fixes that the report marks resolved. A few P3 residuals remain below; they are real but
low-frequency or polish-level.

## Findings

### P1 — Third-party CLAP plug-ins run in-process

- **Where:** `crates/daw-engine/src/clap_host.rs:794` (`load_from_path`), `:1450` (`activate`),
  `:1990` (`process_block` calls the plug-in’s `process`); `crates/daw-ui/src/clap_sync.rs:487`
  mounts/loads on the UI path; `crates/daw-ui/src/clap_ui.rs` owns the plug-in window.
- **Confidence:** Verified (source read). Unchanged from the prior report.
- **Reachable path:** Insert or open any third-party CLAP plug-in. Load/activate/state/GUI run on
  the main thread; `process()` runs on the audio callback. A bundle that passes scanning but
  crashes or hangs in any of those calls kills or freezes the DAW and can lose unsaved work.
- **Impact:** One bad plug-in can take down the whole application. Scanning and export already
  run in a worker subprocess; live hosting does not.
- **Fix direction:** Out-of-process live hosting is the durable fix. Interim: probe/blacklist a
  bundle in a subprocess before the first in-process mount; wrap GUI/state calls with a timeout and
  make the audio thread fail the node closed rather than unwinding through it. Verify with a
  deliberately crashing and a deliberately hanging test bundle.

### P2 — Freeze and bounce truncate plug-in tails

- **Where:** `crates/daw-ui/src/track_render.rs:115-122` builds the render `ExportConfig` with
  `..ExportConfig::default()`. `crates/daw-engine/src/export.rs:187` sets the default
  `tail_secs: 1.5`, and `:191` sets `auto_plugin_tail: false`. The auto-tail branch is only in
  `export.rs:691-695`; `render_track` never enables it. The frozen clip’s length is the render
  duration (`track_render.rs:193-197`), so the missing tail is permanent.
- **Confidence:** Verified by probe. With an 8 s song and a 100 %-wet built-in delay on the
  rendered track, the freeze/bounce configuration wrote 9.5 s and cut the remaining decay; the
  same render with `auto_plugin_tail: true` wrote 10.625 s and retained audible tail beyond 9.5 s.
- **Reachable path:** Freeze or Bounce a track whose insert chain contains a delay, reverb, or
  another long-tailed plug-in. Play the frozen/bounced track past the old song end: the tail is
  gone. The export dialog’s “Extend for CLAP tails” option does not affect freeze/bounce, so there
  is no workaround in the track-render path.
- **Impact:** Freeze/bounce is not sonically identical to the live track; long reverb/delay tails
  end abruptly. A 1.5 s default is enough for short ambience but not for a long tail.
- **Fix direction:** Set `auto_plugin_tail: true` for track renders, or derive `tail_secs` from the
  longest active plug-in tail (capped at 30 s) in `track_render.rs`; then add a freeze/bounce test
  with a long-tail delay that asserts the frozen clip includes audible tail. Confirm whether a
  30 s maximum is acceptable for freeze file size; otherwise expose the value.

### P2 — Installer still installs older release assets without a digest

- **Where:** `scripts/install-free-clap-plugins.ps1:67-70` — when `$asset.Digest` is absent,
  `Assert-Digest` writes a warning and returns; the archive or EXE is then executed
  (`:91`, `:118`).
- **Confidence:** Verified (source read). The current report lists this as open.
- **Reachable path:** Run the installer for a plug-in whose GitHub release predates asset digests.
  The user sees a warning, and an unverified binary is installed/run.
- **Impact:** Supply-chain compromise of the installer’s download path. This is real but is a
  security/trust issue, not an in-app DAW behaviour; if the goal is strictly “user-facing DAW
  bugs”, it belongs in the install/security bucket, not the audio-bug list.
- **Fix direction:** Pin per-release SHA-256 values in `plugins/free-clap-plugins.json` for the
  assets that lack GitHub digests; refuse to install when a pinned hash is absent or mismatched.
  This requires the actual release files, so it is a network-access task.

### P3 — Stem-set commit can leave a partial or missing set

- **Where:** `crates/daw-ui/src/plugin_worker.rs:394-413`. Each destination is removed before its
  staged file is renamed. A failure after the remove (rename, permissions, AV lock) loses the old
  destination; earlier stems in the same set are already replaced, and `cleanup_staged` only
  deletes the remaining temp files. The preflight at `:271-293` prevents the common failures but
  not a mid-commit failure.
- **Confidence:** Verified (source read). Not reproduced by fault injection.
- **Reachable path:** Export a stem set with overwrite consent; make one destination unremovable
  or one rename fail after at least one earlier stem has committed.
- **Impact:** A failed export can leave a mixed old/new stem set or a missing stem, while the
  dialog reports an error. The project itself is unaffected.
- **Fix direction:** Rename destinations to backups first, rename all staged files, then delete
  backups; on any failure restore the backups and keep all staged files. Add a test that injects a
  rename failure after the first commit and asserts the previous set is intact.

### P3 — A failed CLAP `start_processing` keeps its latency while passing dry audio

- **Where:** `crates/daw-engine/src/clap_host.rs:1579-1585` (`latency()` ignores `start_failed`);
  `:1978-1984` latches `start_failed`; `:2025-2030` passes the dry input through for effects.
- **Confidence:** Verified (source read). No test covers a plug-in whose `start_processing` fails.
- **Reachable path:** A plug-in activates and reports latency but its `start_processing` returns an
  error on the first audio block. The node keeps `latency_samples`, so the graph’s PDC delays the
  other tracks; this track is dry and early by that latency. The node remains silent/dry until
  remounted; no status is shown.
- **Impact:** Audible timing/phase error and a silently failed plug-in for the rest of the session.
- **Fix direction:** Set `latency()` to 0 once `start_failed`, report a device/plugin status, and
  retry or replace the node on the next mount instead of latching forever. Add a test plug-in whose
  `start_processing` fails and assert the track remains aligned (dry at latency 0) and the graph
  can recover.

### P3 — `AtomicFile::commit` does not fsync the parent directory

- **Where:** `crates/daw-core/src/file_io.rs:29-37` — the staged file is `sync_all`ed, then
  persisted; the directory entry is not synced.
- **Confidence:** Verified (source read).
- **Reachable path:** Save a project, then lose power/crash immediately after the rename. On some
  filesystems the rename may not be durable even though the app reported “Saved”.
- **Impact:** Rare but real project-file loss/revert after a crash. This is data safety, not a
  normal-operation bug.
- **Fix direction:** On Unix, open the parent directory and `sync_all` it after `persist`; on
  Windows use the equivalent directory flush where supported. Test the helper with an injectable
  sync hook, or document the platform guarantee.

### P3 — Installer deletes the working plug-in before copying the new one

- **Where:** `scripts/install-free-clap-plugins.ps1:101-102` — `Remove-Item` the existing
  destination, then `Copy-Item`. A failed copy leaves no working install.
- **Confidence:** Verified (source read).
- **Reachable path:** Install into a target where the existing file can be removed but the new copy
  fails (permissions change, disk full, AV lock). The old plug-in is already gone.
- **Impact:** A failed update destroys a previously working plug-in installation.
- **Fix direction:** Copy to a sibling staging path, then swap/rename; keep the old path as a
  backup until the copy succeeds.

### P3 — Stepped sliders ignore Shift fine-step

- **Where:** `crates/daw-ui/src/theme.rs:2164-2184` — `unit` is 0.2 with Shift, but for a stepped
  slider the applied movement is `steps.signum() * step`, discarding the 0.2 magnitude.
- **Confidence:** Verified (source read).
- **Reachable path:** Focus a stepped slider and press Shift+Arrow. It moves one full step, the
  same as an unmodified arrow.
- **Impact:** A UI shortcut does not do what it advertises; minor polish.
- **Fix direction:** Either apply the fractional unit to the step for stepped sliders or make
  Shift a documented no-op on stepped values.

### P3 — Auto-tail ignores built-in instrument tails

- **Where:** `crates/daw-plugins/src/framework.rs:221-223` gives `Kernel::tail_frames` a default of
  0; the Sampler/FmKeys/Drums kernels do not override it. `export.rs:688-695` therefore adds no
  tail for a long one-shot sample or a long instrument release.
- **Confidence:** Verified (source read); the effect is obvious from the default, but not probed.
- **Reachable path:** Enable “Extend for CLAP tails” and export a project whose last event is a
  long one-shot sampler note or a long instrument release. The sample is cut at the song end plus
  the configured/auto-tail from effect plug-ins.
- **Impact:** The opt-in auto-tail feature does not cover the built-in instruments, which can be
  the very source of a long tail.
- **Fix direction:** Implement `tail_frames` for Sampler (remaining sample frames for one-shots /
  loop release) and the instrument kernels (ADSR release and any effect tail), or label the option
  “effect plug-in tails” and document the limitation.

## Prior audit re-verification

Statuses are for the consolidated `b35db17:audit/AUDIT_FINDINGS.md` list, re-checked against
`9f4632e`. A “Done” line names the witness; the full test list is in the appendix.

| Prior item | Status | Current evidence |
| --- | --- | --- |
| P0-1 Save Take As overwrites project media | **Done** | `recording.rs:1457-1470` calls `check_destination`; `save_take_as_refuses_project_media_and_keeps_take_parked`. |
| P0-2 Unbounded loop preparation on open | **Done** | `model.rs:2777-2880`; `extreme_loop_project_is_rejected_and_valid_loop_compiles`. |
| P1-1 looped audio move/tempo truncation | **Done** | `looped_audio_move_preserves_length_and_repetitions`, `audio_duration_stays_fixed_across_tempo_edits_and_moves`. |
| P1-2 split/section/comp/trim/join loop semantics | **Done** | `section_insert_preserves_looped_midi_repetitions`, `split_looped_audio_offsets_by_cycle_modulo_and_unloops`, `split_looped_midi_materializes_repeats_in_both_halves`, `trim_looped_audio_start_slices_partial_then_loop`. |
| P1-3 warp endpoints / take markers | **Done** | `warped_split_offset_follows_the_warp_curve`, `audio_take_switch_clears_or_shifts_warp_markers`, `warp_markers_rebase_on_move_split_and_delete`. |
| P1-4 return-track stems | **Done** | `return_stem_covers_zero_fader_pre_fader_and_group_feeders`, `return_stem_export_is_wet_only_and_audible`, `return_stem_does_not_leak_group_dry_mix`. |
| P1-5 Note-FX voice identity | **Done** | `chord_tones_get_distinct_ids_and_sound_as_separate_voices`, `identical_note_fx_config_does_not_release_held_arp`; `note_fx.rs:559-572` releases each step. |
| P1-6 Arpeggiator catch-up offs | **Done** | `arp_catchup_releases_every_step`; `note_fx.rs:563-572` unconditionally releases the previous step. |
| P1-7 Guard Save dirty/history | **Done** | `guard_save_commits_the_active_take_before_replacing_the_project`, `guard_save_without_path_keeps_take_dirty_and_undoable`. |
| P1-8 Recording to Group/Return | **Done** | `recording_target_refuses_frozen_return_and_group_arming`, `recording_target_rejects_group_and_return_tracks`. |
| P1-9 CLAP parameter edits vs unrelated Undo | **Done** | `snapshot_clap_states_into_project` (`clap_sync.rs:309`) writes post-gesture state; `device_param_edit_keeps_lane_read_while_touch_writing`. |
| P1-10 Section edits leave tempo/frozen stale | **Done** | `frozen_clip_shifts_with_section_ops_and_unfreezes_on_straddle`; section ops now re-sync (`main.rs` sync paths). |
| P1-11 MIDI loop export/time transforms | **Done** | `midi_export_tiles_looped_clips`, `half_speed_looped_note_compiles_at_scaled_length`. |
| P1-12 Sidechain/EnvFollower timing | **Done** | `sidechain_trigger_ignores_unrelated_latent_track`, `latent_return_effects_stay_in_time_with_the_dry_tracks`, `group_sidechaining_from_later_group_ducks`. |
| P1-13 Hardware panic leaves sustain latched | **Done** | `arp_voices_release_cleanly_on_all_notes_off`; graph now broadcasts CC64-up and clears instrument/live damper. |
| P1-14 In-process third-party CLAP | **Still open** | `clap_host.rs:794/1450/1990`; see P1 above. |
| P2-1 Master Mono/soft clip in stems | **Done** | `master_mono_does_not_fold_track_stems`, `master_limiter_bounds_full_mix_peak_and_stems_bypass_it`. |
| P2-2 Per-stem normalization | **Done** | `plugin_worker.rs:318-324` clears normalization for stem configs. |
| P2-3 CLAP structural undo/master removal | **Done** | `main.rs:2809-2869` snapshots before deferred remove/bypass/add; `apply_fx_remove`/`apply_fx_drop` capture before mutation. |
| P2-4 Touch/Latch bookkeeping | **Done** | `touch_uses_pre_widget_snapshot_for_return_ramp`, `touch_finish_does_not_double_record_with_slider_gesture`, `latch_keeps_writing_after_release_until_stop`. |
| P2-5 Batch automation drain | **Done** | `automation_batch_to_incompatible_plugin_keeps_source_param_points`, `automation_batch_at_lane_capacity_keeps_source_param_points`. |
| P2-6 Loop recording wraps/offsets | **Done** | `loop_stop_after_wrap_selects_last_nonempty_pass`, `sparse_loop_recording_keeps_pass_indices_across_silent_wrap`, `audio_loop_take_offsets_follow_record_latency`. |
| P2-7 Comp/take data | **Done** | `audio_comp_preserves_slipped_active_take_on_untouched_half`, `comp_midi_active_take_is_noop_and_pieces_have_unique_ids`, `split_copies_takes_to_both_halves_for_comping`. |
| P2-8 Param-lane indices | **Done** | `AutoParam::Plugin { slot, param_id }` stable key (`timeline.rs:65`); `plugin_lane_key_stays_stable_after_earlier_lane_removal`. |
| P2-9 Mixer frozen rack | **Done** | `mixer.rs:484-547` disables/hides bypass/remove/drag when frozen; `frozen_track_insert_bypass_clicks_do_nothing`. |
| P2-10 Escape with context menu open | **Done** | `keyboard_input.rs:72-112` uses `ctx.any_popup_open()` / `popup_open_last_frame`; recording test. |
| P2-11 Sampler caps/one-shot/slices | **Done** | `load_extra_clamps_slice_ends_to_loaded_frames`, `one_shot_released_during_attack_still_reaches_full_peak`, `toggling_one_shot_mid_note_does_not_block_release_and_choke_stops_one_shot`; `audio_clip_editor` truncates to 92 triggers. |
| P2-12 CC64-down only armed | **Done** | `graph.rs:2506-2530` broadcasts pedal-down to armed + held-live tracks; `hardware_midi_note_tracks_originating_armed_track_on_note_off`. |
| P2-13 Load Sample undo | **Done** | Empty `ODX1` is always emitted (`framework.rs:530-545`); `sampler_preset_carries_empty_sample_payload`. |
| P2-14 Instrument replacement modulator slots | **Done** | `track_inspector.rs:489-490` / `command_palette.rs:341-342` remap slot 0. |
| P2-15 Frozen take-lane swipe | **Done** | `timeline.rs:2652` wraps take lanes in `if !frozen`; mixer frozen test. |
| P2-16 Stem cancellation/preflight | **Done with residual** | `plugin_worker.rs:271-413` stages all stems and preflights all destinations; the commit is not fully atomic — see P3 above. |
| P2-17 Preview decode race | **Done** | `media.rs:236-250` matches completion by pending path; `sample_browser` clears only the matching request. |
| P2-18 SMF meter/channel identity | **Done** | `format0_two_channels_split_and_time_signature_parsed`, `midi_import_keeps_tempo_when_project_has_audio_but_no_notes`, `midi_round_trip_preserves_sustain_mod_and_pitch_bend`. |
| P2-19 Devices tab re-hashes sampler blob | **Done** | `device_chain.rs:23-37` caches by `Weak<[u8]>` identity; no per-frame byte hash. |
| P2-20 CI missing backends/macOS | **Done** | `.github/workflows/ci.yml` now runs macOS, JACK/PipeWire, ASIO and CLAP-symbol checks. |
| Current report “This pass” input/loop/tempo/freeze/clamp/mono/ports/tail items | **Done except freeze tail** | `input_overflow_is_padded_with_silence_to_keep_the_take_aligned`, `loop_and_tempo_stay_locked_while_a_take_records`, `frozen` tempo test, `huge_or_non_finite_input_cannot_poison_builtin_effects`, `mono_main_input_hears_both_channels`, `port_map_honours_the_main_flag`, `auto_plugin_tail_extends_export_with_delay_echoes`; freeze/bounce does not use auto-tail (P2 above). |

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | **At risk** | Callback paths look allocation-free and tested, but third-party CLAP `process` is in-process (P1). |
| Timing & tempo | **Healthy** | Loop/warp/tempo tests cover move, split, trim, section ops and frozen tempo. |
| CLAP & built-in plugins / PDC | **At risk** | Tail support works on export, but live hosting is in-process and `start_failed` keeps latency. |
| Recording, export & file safety | **Mostly healthy** | Takes/guards/atomic writes tested; freeze tail, stem commit and parent fsync remain. |
| Persistence & formats | **Healthy** | JSON/round-trip/SMF/recovery tests; state blobs and legacy fallbacks present. |
| DSP correctness | **Healthy** | Input/output clamps, reverb/delay DC/feedback tests, sampler edge tests. |
| UI focus, shortcuts & DPI | **Healthy** | Escape/menu ownership, frozen rack and take-lane guards; stepped-slider Shift is P3. |
| Undo / clipboard / automation | **Healthy** | Touch/Latch, batch moves, CLAP state and stable lane keys covered. |
| Perf & scalability | **Improved** | LRU byte budget and no per-frame blob hash; project media remains pinned by design. |
| Tests & CI | **Healthy** | 478 passed / 1 ignored; macOS and optional backends now in CI. |

## Recommended sequence

1. **Freeze/bounce tail (P2):** small, user-facing, and directly enabled by the new auto-tail
   plumbing. Use `auto_plugin_tail` or a computed `tail_secs` in `track_render.rs`, then add the
   long-delay freeze/bounce test.
2. **Installer checksum pin (P2):** needs network; generate/record the missing per-release hashes
   in `plugins/free-clap-plugins.json`, then make a missing digest a hard failure.
3. **Data-safety P3s:** stem-set rollback, parent-directory fsync, installer stage/swap. These are
   low-frequency but cheap to harden.
4. **CLAP failure handling (P3):** `start_failed` latency/status/recovery; then the built-in
   instrument tail reporting for auto-tail.
5. **Out-of-process CLAP (P1):** the largest change; sequence it as a separate epic. Do not let it
   block the small fixes above.
6. **UI polish:** stepped-slider Shift semantics.

## Not checked

- Manual DAW/listening pass (tails, freeze, PDC, CLAP GUI, recording).
- Audio-device hot-plug/fallback, 125–150 % DPI and native CLAP window focus.
- Feature builds (`asio`, `jack`, `pipewire`, `realtime*`) and Windows/macOS; only
  `cargo check -p overdaw-clap` was run.
- Fuzzing of project JSON/SMF/audio decode.
- Fault injection for the stem commit, parent fsync, installer copy and `start_processing` failure;
  those P3s are source-verified, not reproduced.
- `scripts/metrics.ps1` (Linux path failure noted above).

## Appendix — evidence

- `cargo test --workspace`: daw-core 112, daw-engine 176 (1 ignored), daw-plugins 35, daw-ui 155;
  all pass. `cargo fmt`, `cargo clippy -D warnings`, `cargo check -p overdaw-clap` exit 0.
- Freeze-tail probe (external `/tmp` crate, no repo changes):
  - 8 s song, 100 %-wet built-in delay, `ExportConfig::default()` freeze/bounce settings:
    `frames=76000` (9.5 s), peak after 9.5 s = 0.
  - Same render with `auto_plugin_tail: true`: `frames=85000` (10.625 s), audible tail after 9.5 s
    (peak 0.0041).
  - A 0-s tail configuration showed the same cut at 8.0 s.
- Current `AUDIT_FINDINGS.md` “Still open” P1/P2 are the only items in its open section that
  survive re-checking; the remaining P3s above are additions, not contradictions of its
  “Resolved” section.
````

### FILE `audit/REMEDIATION-2026-12-11.md` (96 lines, 12.5 KB)

````markdown
# Remediation pass — 2026-12-11

> Pass 2 (`REMEDIATION-2026-12-11-pass2.md`) fixed B1 (PDC), A6's queue bounds, the
> MIDI-Learn Touch gap and the budget-rejection engine sync; read it for current status.

- **Base:** `main` @ `49ff410` (fast-forwarded from `7746d1c`; the review
  brief was written against `e584c53`). Working tree was clean.
- **Gate after the pass:** `cargo fmt --all -- --check` ✔,
  `cargo clippy --workspace --all-targets -- -D warnings` ✔,
  `cargo test --workspace` ✔ (808 passed, 4 ignored; baseline was 761
  passed, 2 ignored), `cargo clippy -p daw-engine --features onnx
  --all-targets -- -D warnings` ✔, `cargo check -p daw-ui --features onnx` ✔,
  `cargo check -p overdaw-clap` ✔. JACK/PipeWire/ASIO backends not built
  locally (Windows host; CI covers them).
- Nothing was listened to, run on audio hardware, or exercised in the GUI.

Status key: **Fixed** (code + regression test), **Already fixed** (landed
before this pass, verified in source), **Confirmed/open** (verified, not
fixed here), **Not a defect** (claim did not hold).

## Phase A — data integrity

| # | Finding | Where | Status | Sev | Fix | Tests |
|---|---|---|---|---|---|---|
| A1 | Active MIDI take went through duplicate-ID repair → every take clip reported corrupt / dirty on open | `model.rs::sanitized_with_report` | Fixed | P1 | Clamp `active_take` first; skip the active take in repair (it is overwritten from the clip) | `takes.rs`: `valid_midi_takes_load_without_repair_notes`, `json_round_trip_of_take_clip_reports_nothing`, `out_of_range_active_take_is_clamped_before_repair`, `genuinely_duplicated_inactive_take_ids_are_still_repaired` |
| A2 | Audio-to-MIDI stems / sampled kits written to the OS model cache and referenced by projects; stems written even for MIDI-only imports | `worker.rs`, `drum_kit.rs`, UI `audio_to_midi.rs` | Fixed | P1 | Per-job `TempDir` staging (`PipelineConfig::audio_staging_dir`, `None` = no WAVs); `adopt_import_media` copies only selected stems/kit pads via `file_io::copy_file_unique` (staged, synced, no-clobber) into `<recordings dir>/Audio to MIDI`, remaps sample refs, rolls back copies on failure; staging deleted on commit/cancel/error; new "Offer stem audio & sampled drum kit" option | engine `import_media_is_adopted_into_the_project_and_survives_cache_loss`, `midi_only_import_needs_no_media_and_failed_adoption_leaves_nothing`; UI `panel_import_lands_tracks_and_one_undo_step` (extended), `cancelled_or_failed_jobs_delete_their_staged_stems`; core `copy_file_unique_numbers_collisions_and_never_overwrites` |
| A3 | Edits could push a project past the save/load budgets → unsaveable | `model.rs::validate_loop_budgets` vs all mutations | Fixed | P1 | Enforced once in the edit funnel (`DawApp::commit_edit` + frame widget commit): an edit that turns a saveable project unsaveable is rolled back whole with an explanation; recorded takes are kept with a warning (never discarded); edits on an already-over-budget project are allowed so material can be removed. Core helper `Project::edit_budget_error` | `edit.rs`: `edit_that_would_make_the_project_unsaveable_is_rolled_back_whole`, `recorded_takes_are_kept_even_past_the_budget_with_a_warning` |
| A4 | Looped warp markers only projected from cycle 0 → lost when slicing later cycles | `model.rs::rebase_warp_markers` | Fixed | P2 | Project every intersecting cycle; keep markers strictly increasing across cycle boundaries; respect partial last cycle | `splitting_a_looped_warped_clip_keeps_pins_in_every_cycle`, `looped_rebase_handles_boundaries_and_partial_last_cycle`, `comping_a_later_cycle_of_a_looped_warped_clip_keeps_its_pin` |
| A5a | WAV header patched periodically; 30 s grace; 0-frame header deleted | `recording_journal.rs` | Already fixed in `49ff410` (per-append patch, OS-lock liveness, header repair) | — | — | existing |
| A5b | Repair read the whole file, assumed 8-byte frames, did not trim torn frames or sync, and deleted files it could not read | `recording_journal.rs` | Fixed | P1 | `repair_wav_header_from_file_len`: RIFF chunk walk reading headers only, `fmt ` `block_align`, skips `fact`/others, trims partial frame, rewrites sizes, `sync_all`; I/O/format errors leave the file alone | `crash_right_after_recording_starts_is_recovered_not_deleted`, `repair_handles_extra_chunks_and_partial_frames`, `unreadable_journals_are_left_alone_and_empty_ones_removed` |
| A5c | Recovered takes renamed over existing files (POSIX rename overwrites) | `recover_orphans` | Fixed | P2 | `file_io::unique_destination` + parent-dir sync | `recovered_takes_never_overwrite_each_other` |
| A5d | WAV created before the liveness lock → another instance could treat it as debris | `TakeJournal::start` | Fixed | P2 | Lock first, then create; clean up both on failure | covered by recovery tests |
| A6 | Unbounded writer queue; `sent` advanced on failed sends; writer death silent; only the first take's error surfaced | `TakeJournal::sync`, `recording.rs` | Fixed | P2 | `sync_channel(32)` + `try_send`; full queue defers (never drops); disconnect reported once; every take's error surfaced as "no longer crash-protected" | `full_writer_queue_defers_audio_instead_of_dropping_it`, `writer_failure_is_reported_through_the_take` |
| A7 | Recording data resident in RAM | `AudioTake.samples` | Confirmed/open | P2 | Plan 7.1 step 2 (writer owns the take, UI keeps peaks, parked takes as paths) — see `DESIGN-streaming-io.md` | — |

## Phase B — engine reliability

| # | Finding | Status | Notes / tests |
|---|---|---|---|
| B1 | Stage-based PDC wrong for return→latent group and nested latent groups | **Confirmed by rendered audio**, open | Impulse lands at frames 293 and 330 (37-frame flam); nested groups report 37 instead of 74. Root cause: sends tap after the stage-wide compensation, so no stage retune can fix it; needs per-edge send delays tapped before output compensation (Plan 5.1 phases 2–3, `routing_plan.rs` compiler already exists, keyed by track id). Acceptance tests checked in as `#[ignore]`: `pdc_return_into_latent_group_aligns_with_the_dry_track`, `pdc_nested_latent_groups_align_with_a_parallel_track`; harness control `pdc_flat_latent_group_aligns_with_a_dry_track` runs. |
| B2 | Freeze/bounce cut tails at 1.5 s | Already fixed in `49ff410`; regression test added | `track_render_config` extracted; rendered test `freeze_render_keeps_plugin_tails_past_the_fixed_tail` (delay echoes past the old cut-off) |
| B3 | Failed `start_processing` kept its latency | Fixed | `latency()` returns 0 when start failed; `processing_failed()` accessor. `failed_start_processing_drops_the_nodes_latency`. Device-card surfacing still open (needs telemetry plumbing). |
| B4 | `trim_audio_clip_start`: seam fade-out on prepended piece; end drifted when loop budget clamped | Fixed | `partial_left_extension_of_a_looped_clip_has_no_seam_fade_out`, `whole_cycle_left_extension_clamped_by_loop_budget_keeps_the_end` |
| B5 | `duplicate_time` copy inherited the section's *end* tempo → fixed-tempo audio/MIDI copies drift | Fixed | Tempo point at copy start; `duplicating_a_tempo_changing_section_keeps_fixed_tempo_audio_timing` |
| B6 | `join_clips` ignored frozen tracks | Fixed | `join_clips_refuses_frozen_tracks` |
| B7 | `AtomicFile::commit` did not sync the parent directory | Fixed | `file_io::sync_parent_dir` (POSIX; no-op on Windows) |
| B8 | Recovery snapshot thread-spawn failure never retried | Fixed | `last_written` reset on spawn error (not unit-testable without fault injection) |

## Phase C — feature correctness

| # | Finding | Status | Notes / tests |
|---|---|---|---|
| C1 | Touch on a static plug-in param behaved like Latch | Fixed | Pre-gesture origin captured at the drag sites; anchor before the gesture for previously empty lanes; configurable Touch return (`touch_return_ms`, default 0 = previous behavior); last held point no longer thinned into an early ramp. `touch_on_a_static_plugin_parameter_returns_to_its_original_value`, `touch_return_time_glides_back_over_the_configured_span`, `stale_origin_is_not_applied_to_a_different_write`. MIDI-Learn-driven Touch still falls back to the last value (origin unknown there). |
| C2 | CLAP auto-match assigned any lone instrument (baseline score 1, substring "ep"/"fm") | Fixed | `MIN_MATCH_SCORE`, whole-word short tokens, explicit GM/built-in fallback. `an_unrelated_lone_instrument_is_not_auto_assigned` |
| C3 | GM SoundFonts as project dependencies | Collect/relink/relativize already handled (`sample_refs` GM support, `7535ca2`); missing `.sf2` was never reported → Fixed | Reported like a missing sample: export refuses without "allow missing media", live mount warns. `missing_gm_soundfont_is_reported_not_silently_rendered` |
| C4 | MuScriptor token budget exhaustion indistinguishable from EOS | Fixed | `generate_until_eos` returns EOS flag; truncated chunks surface a timestamped warning in progress + review. `generation_reports_whether_eos_was_reached`, `budget_warning_names_the_affected_span`. Dense-arrangement accuracy not measured (no models/ground truth run). |
| C5 | Audio-to-MIDI partial import at `MAX_TRACKS` | Fixed | `import_track_count` checked before applying; refused whole with an explanation, review kept. `import_larger_than_the_free_track_slots_is_refused_whole` |
| C6 | MuScriptor-only / ONNX-only settings | Already handled (engine-conditional sliders; ONNX-less builds label the engine as unavailable) | — |
| C7 | Separator/transcriber labels | Already shown in the completion status; MuScriptor warnings now added | — |
| C8 | YouTube duration probe not cancellable / unbounded | Fixed | `run_probe`: polled, killed on cancel, 30 s wall-clock cap, stdout via temp file. Three process-level tests |
| C9 | Quantize "Gentle" was a hidden per-instrument sentinel at 0.5 | Fixed | `ImportOptions::quantize_per_instrument`; 0.5 is now a real uniform 50 %; explicit menu entry. `per_instrument_quantize_is_an_explicit_option_not_a_magic_strength` |

## Phase D — smaller correctness

| # | Finding | Status | Tests |
|---|---|---|---|
| D1 | `ensure_valid_next_id` ignored plug-in uids | Fixed | `next_id_never_reuses_an_existing_plugin_uid` |
| D2 | Group-only project accepted; minimum instrument track; `MAX_TRACKS` on insert | Fixed | `group_only_project_gains_an_instrument_track`, `excess_buses_are_demoted_without_adding_a_track` |
| D3 | `MAX_RETURNS` / `MAX_GROUPS` | Already enforced | — |
| D4 | Discarded lanes poisoned `seen` | Fixed (track + master param lanes; sends/mappings had no other discard criterion) | `invalid_duplicate_param_lane_does_not_shadow_a_valid_one` |
| D5 | Non power-of-two meter denominators | Fixed (fallback 4 + repair note) | `unsupported_time_signature_denominator_falls_back_to_quarters` |
| D6 | Analyzer track-switch ordering / torn reads | Fixed | Seqlock-published switch, monotonic cursor, claim cursor for lap detection; `analyzer_reader_rejects_a_window_the_writer_is_lapping`, `analyzer_concurrent_reads_never_mix_tracks` |
| D7 | Loudness biquad denormals | Fixed | `biquad_state_never_goes_subnormal_after_silence` |
| D8 | `canonical_tempo_iters` quadratic for tempo-changing loops | Fixed (not profiled: the O(N²) scan over up to 4,096 cycles is algorithmic) | `canonical_iterations_map_each_repeat_to_its_first_occurrence` |
| D9 | Shift on stepped sliders moved a whole step regardless | Fixed | `stepped_slider_nudges_respect_shift_and_press_count` |
| D10 | Installer deleted the working plug-in before copying | Fixed (stage → swap → restore on failure) | PowerShell parse-checked only; not executed |
| D11 | ONNX build never compiled in CI (and had an `unused_mut` that `-D warnings` would reject) | Fixed | CI step: `clippy -p daw-engine --features onnx -D warnings` + `check -p daw-ui --features onnx`; no models downloaded |

## Phase E — architecture (not implemented here)

- **Routing plan (5.1):** see B1. Next step is phases 2–3 of
  `DESIGN-routing-plan.md` with the two ignored tests as acceptance.
- **Streaming recording (7.1 step 2):** see A7 and `DESIGN-streaming-io.md`.
- **Out-of-process plug-ins (7.4 phase B):** design extended in
  `DESIGN-plugin-isolation.md` ("Addendum 2026-12-11").

## Needs manual / hardware validation

- Touch return glide on real plug-in parameters while playing.
- Audio-to-MIDI import end to end with the ONNX build (stem staging, kit
  adoption next to a saved project, cleanup of the temp folder).
- Crash-kill during a real recording and relaunch (process death was
  simulated by writing a torn journal, not by killing the app).
- Installer stage/swap with a plug-in held open by a running host.
- Listening: no change to the stage PDC was made, so the 37-frame flam on
  return→latent-group paths is still audible.
````

### FILE `audit/REMEDIATION-2026-12-11-pass2.md` (70 lines, 9.1 KB)

````markdown
# Remediation pass 2 — 2026-12-11

> **Pass 3 (same day)** continues this work: recording commits adopt the
> finished journal by moving it, parked takes are disk-backed, the first
> two plug-in isolation milestones landed, and live GUI checks were run.
> See `REMEDIATION-2026-12-11-pass3.md`.

- **Base:** `main` @ `5e41ac6` (CI green on Linux/Windows/macOS). Working
  tree was clean; nothing committed by this pass.
- **Supersedes** the "open" rows of `REMEDIATION-2026-12-11.md` listed
  below; that file is otherwise still accurate.
- Nothing here was listened to, run on audio hardware, or exercised in the
  GUI. All results are from `cargo test` / `cargo clippy`.

## Implementation checklist

| # | Item | Status | Where / tests |
|---|---|---|---|
| A1 | Budget rejection left the engine holding rejected tracks; selection could point at rejected entities; generated renders orphaned | **Fixed** | `edit.rs`: rejection restores the project, does a full engine resync (`Sync::TRACKS`: removes tracks, unmounts plug-ins, rebuilds routing/sequence/audio), refreshes dirty state; `edit()` restores the pre-edit selection; frame guard extracted (`main.rs::guard_frame_edits`). `media.rs` no longer sends commands for a rejected edit; freeze/bounce and clip-process renders delete their files on rejection. Engine-backed tests (real headless `AudioEngine`, `mixer_track_ids()`): `rejected_track_duplication_…`, `rejected_note_insertion_and_clip_duplication_roll_back`, `rejected_widget_frame_edit_resyncs_the_engine`, `rejected_dense_midi_import_adds_nothing`, `rejected_audio_to_midi_import_keeps_project_engine_and_review` |
| A2 | Growth ops allocated before the budget check (`chop_notes` could ask for ~9e18 slices) | **Fixed** | `Project::compiled_note_events` / `note_events_fit`; overflow-safe preflight in `chop_notes`, `duplicate_track`, `import_midi` (project untouched when refused). Clip/time duplication and loop materialization are bounded by existing content and stay guarded by the funnel. `oversized_chop_is_refused_before_allocating`, `duplicate_track_and_midi_import_preflight_the_note_budget` |
| A2b | Lossless "recovery save" for already-over-budget projects | **Open (investigated)** | The loader rejects over-budget files; recorded takes can still exceed (kept with a warning). Allowing such saves needs a loader change (accept + warn, compile already bounded). Not changed here. |
| A3 | Recovery publication TOCTOU (`unique_destination` + `rename`) | **Fixed** | `file_io::move_file_unique` publishes with `hard_link` (atomic no-clobber), removes the source only after, syncs directories, falls back to `copy_file_unique` without hard links. Recovery always takes (creates) the journal lock, so two instances never publish the same take. `move_file_unique_never_overwrites_and_removes_the_source_last` (16-thread race), `concurrent_recovery_publishes_every_take_exactly_once` (4 recoverers) |
| A3b | WAV > 4 GiB | Documented | Repair caps the header at `u32::MAX` and never truncates audio past it; plain WAV stops at ~6.2 h stereo f32 @ 48 kHz. RF64 not added. |
| A4 | `abandon()` deleted staging under a running worker | **Fixed** | `retire_job`: detaches the folder, a reaper thread waits for the worker's channel to close, then deletes (late writes included). `abandoning_a_running_job_keeps_staging_until_the_worker_exits` |
| A4b | Partial imports via the engine entry point | **Fixed** | `apply_import_result_with_options` is all-or-nothing at `MAX_TRACKS`. `engine_import_entry_point_is_all_or_nothing_at_the_track_limit` |
| A5 | MIDI-Learn Touch behaved like Latch | **Fixed** | Origin read once per gesture from the mounted plug-in (track and master); controller sweeps count as "held" until the 300 ms MIDI-Learn gesture window lapses (`auto_write_control_held`). Writing into a *disabled* lane starts fresh and Touch returns to the static value. `controller_touch_returns_to_the_static_value_when_the_sweep_ends`, `controller_touch_over_an_existing_lane_returns_to_the_lane`, `touch_into_a_disabled_lane_returns_to_the_static_value` |
| B1 | Stage-based PDC (return→latent group flam; nested groups under-compensated) | **Fixed** | Live path model in `graph.rs` (`PathLatencies`, `path_latencies()`): per-node arrival/out time by topological walk over output buses and sends (track ids, engine-side slot resolution); one output-edge delay per node and one delay line per send edge, sends tapped before output compensation; stage maxima, `align_sends`, and return alignment removed. Automation timing (fader/sends at `out_time`, inserts at `arrival` + chain) and reported latency (`master`) derive from the same table. Offline engines size send lines on first use (`grow_inline`); live engines use the existing growth protocol. |
| B1 tests | | | Previously ignored `pdc_return_into_latent_group_aligns_with_the_dry_track` and `pdc_nested_latent_groups_align_with_a_parallel_track` now run and pass unchanged; new: `pdc_multiple_returns_on_different_paths_align` (pre+post sends, return→group, latent return), `pdc_is_independent_of_slot_order`, `pdc_live_engine_matches_offline_rendering` (growable engine + host growth = offline), `live_path_latencies_match_the_routing_plan_compiler` (independent implementations agree), `path_latency_computation_is_cheap_at_the_track_limit`. Golden fixtures: unchanged, **no re-bless**. `automation_is_read_at_the_latency_of_each_stage` gained the send its expectations assumed (values unchanged). |
| B1 open | Master-insert sidechain taps are still pre-compensation (trigger ahead of the compensated master sum by the source's alignment). Muted/soloed nodes still count toward latency (unchanged policy). **Pass 4 fixed the master tap alignment** (source output time → master arrival → each insert input); see `REMEDIATION-2026-12-11-pass4.md`. |
| C1 | Journal queue not byte-bounded; full queue re-copied the whole backlog; `Drop` did a blocking send + join | **Fixed** | Fixed 32 Ki-sample chunks × 32 in flight (≤ 4 MiB per take); only what can be queued is copied; written vs. durable (header-patched) counters; `Drop` never blocks — the writer owns the lock, finalizes and deletes itself. `slow_disk_backpressure_is_byte_bounded_and_loses_nothing`, `written_and_durable_counters_track_the_writer`, `dropping_a_journal_never_waits_for_a_stalled_writer` |
| C2 | Take audio resident in RAM (`AudioTake.samples`) | **Open** | Playback decodes whole clips into `AudioBufferCache`, so a disk-only take only moves the 1.38 GB/h cost to commit. Next steps (in order): parked `UnsavedTake`s become journal paths (re-read + `apply_record_offset` on retry); commit by moving the journal instead of rewriting; then disk-streamed playback. |
| D1 | Out-of-process CLAP hosting | **Not started** | Design + milestones in `DESIGN-plugin-isolation.md` (addendum). Deliberately not rushed. |
| D2 | Failed `start_processing` not visible | **Fixed** | Per-slot failed-start bitmask in `SharedTelemetry` (track + master racks), red notice on the device card. `plugin_failure_flags_are_per_track_and_role`, `failed_start_processing_drops_the_nodes_latency` (extended) |
| E1 | Transcription accuracy never measured | **Harness added** | `crates/daw-engine/tests/transcription_accuracy.rs`: synthetic ground truth, mir_eval-style matching (pitch + 50 ms onset). See measurements below. |
| E2 | DSP bass transcription fragmented notes, ~0.1–0.37 s early onsets, wrong semitones | **Fixed** | `transcribe.rs`: rise-derived onsets only re-articulate after a real decay (`onsets_from_rise`); low-register onsets refined from a 46 ms energy envelope (`refine_low_onsets`); low-band neighbour-peak suppression. Basic Pitch (ONNX) decoding path unchanged. |

## Measurements (debug build unless noted)

Transcription harness, default (non-ONNX) build, synthetic material only:

| Case | P | R | F1 | Onset err | Note |
|---|---|---|---|---|---|
| Bass line (before E2) | 0.16 | 1.00 | 0.28 | 16.6 ms | ~6 notes per real note |
| Bass line (after) | 1.00 | 1.00 | 1.00 | 5.4 ms | |
| Lead line | 1.00 | 1.00 | 1.00 | 9.6 ms | velocity r = 0.91 |
| Piano triads | 0.69 | 1.00 | 0.82 | 8.2 ms | |
| Drums (kick/snare/hat) | 0.73 | 0.96 | 0.83 | 3.5 ms | snare recall 0.75; tempo 119.8 BPM (truth 120) |

Synthetic tones are far easier than recordings. Guitar, vocals, rock,
electronic, orchestral and live-drum accuracy, MuScriptor vs 6-stem, peak
memory and ONNX model timing were **not** measured (no licensed material or
model downloads in this pass).

Path-latency computation at 64 tracks / 8 returns / 8 nested groups:
55 µs per call in a debug build, **4.8 µs** optimized (`--config
profile.dev.opt-level=3`); a 128-frame block at 48 kHz is 2,670 µs.

## Remaining ignored tests

The two ONNX model smoke tests in `daw-engine` (they download models).

## Needs manual / hardware validation

- PDC by ear and on a real device: return→latent group, nested latent
  groups, sends while changing plug-in latency during playback.
- Device-card failed-start warning with a plug-in that actually refuses
  `start_processing`.
- Hardware-controller Touch with a real MIDI controller.
- Audio-to-MIDI panel close/project switch during a real ONNX run.
- Recording a long take on a slow/full disk.
````

### FILE `audit/REMEDIATION-2026-12-11-pass3.md` (93 lines, 7.3 KB)

````markdown
# Remediation pass 3 — 2026-12-11 (recommended next batch)

- **Base:** `main` @ `5e41ac6` plus the uncommitted pass-2 work; this pass
  builds on those files. Nothing is committed or pushed.
- Scope: the "recommended next batch" from pass 2 — finish the recording
  storage step, land the first isolation milestones, run live checks, and
  re-measure.
- Nothing here was listened to or validated on audio hardware. The live
  checks below are GUI/runtime observations on this machine only.

## Implementation checklist

| # | Item | Status | Where / tests |
|---|---|---|---|
| R1 | Finished takes re-encode the whole journal on commit | **Fixed** | `TakeJournal::finish_keep` flushes the unsent tail (blocking only on the stop path), waits for the final header patch, releases the liveness lock and returns the WAV. `commit_audio_take` adopts it with `file_io::move_file_unique` (hard link + no-clobber, copy fallback across volumes) when no record offset needs applying. Tests: `finish_keep_flushes_the_unsent_tail_and_releases_the_lock`, `finish_keep_keeps_a_partial_journal_when_the_writer_died`, `commit_adopts_the_finished_journal_by_moving_it`. |
| R2 | Failed takes stay resident in RAM | **Fixed** | `UnsavedTake` now holds `ParkedSamples::{Memory, File}`; a take with a complete journal is parked as its file (0 resident bytes), Retry reads it back (`read_parked_take`) and applies the record offset. Explicit Discard deletes the file; normal drop leaves it for manual recovery. Tests: `parked_take_on_disk_pins_no_ram_and_lands_on_retry`, `failed_commit_parks_the_journal_file_not_the_take_buffer`; existing `failed_take_is_parked_and_retry_commits_it` and multi-track test still pass. |
| R3 | A failed header patch would be moved as if valid | **Fixed** | A journal with `error`/`complete == false` is never adopted; the complete in-memory copy is used (and becomes a `Memory` park), the partial file removed. `move_journal` is only set when `journal_warning.is_none()`. |
| R4 | Orphaned take WAV when clip placement fails after writing | **Fixed** | `commit_audio_take` returns `TakeCommitError::Orphan(path)`; the caller parks that file (offset already applied) instead of leaking it. |
| R5 | Streaming playback from disk; asynchronous finalization | **Open** | Take audio is still decoded into `AudioBufferCache` at commit, and `finish_keep` waits for the writer at stop (bounded by the ≤ 4 MiB queued window in normal operation). Next steps in order: asynchronous finalization handle, then disk-streamed playback with peaks/metadata in RAM. WAV still caps at 4 GiB. |
| I1 | Crashing / hanging / slow test plug-ins | **Landed (feature-gated)** | `daw-plugins/src/test_plugins.rs`: `org.overdaw.test.crash` (aborts after 2 blocks), `.hang` (sleeps forever in `render`), `.slow` (20 ms/block). `test-plugins` feature forwarded by `overdaw-clap`; factory test `isolation_test_plugins_are_exported`. Not enabled in the DAW build and not yet exercised through a real probe/child. |
| I2 | Two-slot pipelined isolation transport + fake host thread | **Landed (transport level)** | `daw-engine/src/plugin_isolation.rs`: fixed input/output planes and fixed event area per slot, state/sequence atomics, host wake via `Condvar` (audio side only calls `notify_one`), one-block reported latency, overrun/dropped-event/host-block counters, `stalled` after 3 misses, host-dead detection. Tests: bit-identical Chorus render with one-block shift, exact pass-through delay, event order and overflow, slow host never blocks the caller, panicking host yields silence and does not take the caller down. |
| I3 | Wire isolation into `graph.rs` / child process | **Not started** | The ring is not yet used by the live graph; milestone 3 (real shared memory + `overdaw-plugin-host` + control plane) is documented in `DESIGN-plugin-isolation.md`. |

## Live checks performed (Windows, 2026-12-11)

Launched `target/debug/daw-ui.exe` from the workspace:

- App opened, created a MIDI clip on Track 1, switched the piano roll to
  Draw, drew a C4 note, and played it back: transport advanced and the
  master meter showed signal. Stop returned to 01:1:000.
- Mixer view showed the track strip and master loudness (-29.9 LUFS during
  playback); Devices view showed the built-in synth/modulators; Ghosts and
  Insert Chord controls were present.
- Audio & MIDI settings reported the real device: Speakers (Realtek(R)
  Audio), 48 000 Hz, 2 channels, WASAPI; input "System default", stereo,
  record latency 0 ms.
- Export dialog opened and showed master/stems, WAV/FLAC/MP3/OGG, 16/24/32
  bit, dither, loudness and tail options. No file was written.
- Closed with "Don't Save"; the process exited cleanly.

Not validated live: recording with a real input device (the record button
was pressed with "Audio In" selected while the export dialog was open; the
take was stopped and the project discarded, so this is **not** a recording
pass), plug-in hosting with a third-party or test plug-in, audio-device
hotplug, and the Arrange/Devices tab switch (one click while dialogs were
closing did not change the view; not reproduced or diagnosed).

## Tests executed

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy -p daw-ui -p daw-engine -p daw-plugins --all-targets -- -D warnings` | clean |
| `cargo clippy -p daw-engine --features onnx --all-targets -- -D warnings` | clean |
| `cargo check -p daw-ui --features onnx` | clean |
| `cargo check -p overdaw-clap` | clean |
| `cargo check -p overdaw-clap --features test-plugins` | clean |
| `cargo check -p daw-plugins --features test-plugins` | clean |
| `cargo test --workspace` | **850 passed, 0 failed, 2 ignored** (was 837/2) |
| `cargo test -p daw-engine plugin_isolation::` | 6 passed |
| `cargo test -p daw-ui recording_journal::` | 15 passed |
| `cargo test -p daw-ui recording::tests::` | 37 passed |
| `cargo test -p daw-plugins --features test-plugins isolation_test_plugins_are_exported` | 1 passed |

The two ignored tests are still the ONNX model smoke tests that download
models.

## New / changed files in this pass

- `crates/daw-engine/src/plugin_isolation.rs` (new)
- `crates/daw-plugins/src/test_plugins.rs` (new)
- `crates/daw-engine/src/lib.rs` (module export)
- `crates/daw-plugins/{Cargo.toml,src/lib.rs}` (`test-plugins` feature)
- `crates/overdaw-clap/Cargo.toml` (feature forward)
- `crates/daw-ui/src/recording.rs` (journal finish, adopt by move, parked
  files, orphan parking, discard cleanup)
- `crates/daw-ui/src/recording_journal.rs` (`finish_keep`, completion flag,
  finalize error reporting, tests)
- `crates/daw-ui/src/project_files.rs` (discard uses the new cleanup)
- `audit/DESIGN-streaming-io.md`, `audit/DESIGN-plugin-isolation.md`

## Recommended next batch

1. Milestone 3 of isolation: a real `overdaw-plugin-host` child over named
   shared memory, JSON-lines control plane, used by one opt-in plug-in slot;
   then run the feature-gated crash/hang plug-ins through it.
2. Streaming recording, second half: asynchronous finalization (UI polls a
   finished-journal channel) and playback directly from disk for long takes.
3. Lossless recovery-save for projects already over budget.
4. Real-material transcription benchmarks (licensed audio + downloaded
   models), then the first user-facing feature on the roadmap
   (audio-clip right-click actions), now that the media/adoption path is
   file-backed.
````

### FILE `audit/REMEDIATION-2026-12-11-pass4.md` (72 lines, 10.0 KB)

````markdown
# Reliability remediation pass 4 — 2026-12-11

Base: `9a5254a7cf5086e1902fb8b8aa53c6310f6f29d2` on `main`.
Previous baseline: `5e41ac65ddda0f29d2acd2ec3ce79fc3bbbe6d9e`.
Nothing in this pass is committed or pushed. The worktree contains the pass-4
changes plus the user's pre-existing edits.

Status key: **Fixed** (code + regression test), **Open** (verified, not
implemented), **Verified** (claim checked, no code change needed).

## Implementation checklist

| Phase | Finding or gate | State and evidence |
|---|---|---|
| A | Windows crash-test failure | **Fixed.** The old test allowed four 5 ms sleeps and the condition-variable protocol could miss a wake for 50 ms. The transport now publishes host exit through the existing completion channel; the test waits for that bounded disconnect (10 s deadline), then checks liveness, silence, zero completed blocks, exact overruns and the stalled flag. No sleeps remain in the isolation tests. |
| A | `UnsafeCell<[Slot; 2]>` aliasing / undefined behaviour | **Fixed.** The in-process prototype no longer shares payloads through `UnsafeCell` or exposes `&mut Slot`. Captured blocks are moved through two bounded `rtrb` SPSC rings: client capture → request ring → host → result ring → client. Only the current owner can borrow a block's audio/event payload; Rust's ownership rules enforce exclusivity. No `unsafe` remains in `plugin_isolation.rs`. |
| A | Variable block sizes, stale output, elapsed-time latency | **Fixed.** The client always processes fixed `quantum` blocks internally, buffers callback fragments and reports `2 * quantum` frames of latency. A result is played only for its own sequence; late results are recycled, missing results are zero-filled, and every missed deadline is counted once. The engine already handles irregular callback sizes, so a callback can span any number of quanta. |
| A | Missed wake, blocking waits, event overload | **Fixed for the in-process transport.** Submission uses `Thread::unpark` (sticky wake token, no mutex and no audio-thread wait). The host drains every queued block before parking again. Releases (`NOTE_OFF`, `CHOKE`, `RESET`) reserve 16 of the 64 event slots; ordinary events are evicted before releases, and an unrepresentable release burst becomes one global `RESET`. Rejected input also schedules a reset so overload cannot leave stuck notes. |
| A | Initial priming / stall accounting | **Fixed.** The first two quanta are priming, not misses. `overruns()` counts only completed playback deadlines without a host result; `rejected_inputs()` counts input quanta that could not be submitted. The crash test observes exactly `STALL_AFTER_MISSES` overruns and then a stalled node. |
| B | Journal lock released before adoption | **Fixed.** `FinishedJournal` owns the `JournalLease`; the writer, finalization worker and parked `UnsavedTake` share the same OS file lock. Adoption/re-encoding/parking keeps it until the permanent file is published or the user explicitly discards the take. `recover_orphans` cannot claim a locked journal. |
| B | Premature partial-journal deletion | **Fixed.** `finalize_take` retains an incomplete journal as the parked recovery source and never deletes it before a complete replacement is published. A failed replacement leaves the in-memory take and its journal lease intact. Offset re-encoding only cleans up the superseded journal after publication succeeds. |
| B | Flush is not durable persistence | **Fixed.** The writer tracks `captured`, `queued`, `written`, `header-patched` and `file-synced` samples. Header patching happens on every append; `sync_all` runs at most one second behind and at finalization. `finish_keep` returns a complete journal only when every captured sample is both header-covered and file-synced. The real-time callback never syncs; the writer does. Expected recovery window: a process crash should retain the header-patched file; a sudden power loss can lose up to about one second of the newest samples, bounded by the sync interval. |
| B | File publication edge cases | **Fixed.** `move_file_unique` returns a `PublishedMove` carrying the destination even when source removal fails. Hard-link publication is atomic/no-clobber; cross-volume/no-hard-link paths fall back to a staged copy; source removal happens only after publication. Fault-injection and concurrent-publication tests cover the source-cleanup-failure and multi-recoverer cases. |
| C | Asynchronous recording finalization | **Fixed.** Stop starts a named background worker, returns immediately, and the UI polls a completion channel with a “Finalizing recording…” state. Finalization includes draining the residual input exactly once, journal finish, offset application, loop-pass offsets, WAV publication and decoded-buffer creation. Completion lands one undoable edit. Project replacement during finalization parks every take instead of dropping it. Start/record/save/close guards wait for finalization. |
| C | Finalization and timing lock | **Fixed.** Tempo and loop stay pinned from record start until finalization completes, so a user edit cannot retime the file while it is being placed. The lock is released on completion, cancellation, or a worker-start failure that parks the take. |
| C | Disk-backed take ownership / streamed playback | **Open.** `AudioTake.samples` still holds the full take in RAM, and committed clips are fully decoded into `AudioBufferCache`. Finalization no longer blocks the UI, and parked takes are file-backed, but long-recording memory and streaming playback remain separate gates. |
| C | Master-insert sidechain PDC | **Fixed.** Master sidechain taps accumulate per sub-slice, then one re-timing line per master insert delays the tap from the source's output time to that insert's input: `master_arrival - source_out_time + earlier_master_insert_latency`. The source is reset when routing changes. Regression: `master_sidechain_tap_is_retimed_to_the_master_arrival` (74-frame master path + 37-frame first master insert = 111-frame tap). Existing ducking and sub-slice tests still pass. |
| C | Lossless over-budget recovery saves | **Open.** Normal save/load still reject a project that exceeds the compiled event/schedule budgets. The edit guard prevents ordinary edits from crossing the budget, but recording can still do so. The audio schedule now caps per-clip requests by the remaining global schedule budget, which is a prerequisite for a future recovery-mode loader; the loader/save policy itself is unchanged. |
| D | Real out-of-process CLAP hosting | **Open.** The corrected transport is still an in-process prototype with a Rust host thread. There is no `overdaw-plugin-host` child, named shared memory, control plane, real crash/hang/slow test through a child, or production graph slot yet. It is not claimed as user-facing isolation. |
| E | Prior editing/persistence fixes | **Verified by the existing regression suite.** No new defect was found in the checked areas during this pass: rejected-edit engine sync, undo/redo, selection restoration, media cleanup, note/control budgets, duplication, MIDI import, loop materialization, time duplication, warp markers, retiming, CLAP UID migration, recovery retry, save durability, SoundFont reporting, track capacity, MIDI-Learn Touch and failed plug-in startup. |
| E | Real-world transcription validation | **Open.** The synthetic harness remains. No licensed real recordings, six-stem/MuScriptor model run, GPU/CPU benchmark, or model smoke test was executed here. Do not treat the synthetic F1 figures as real-world accuracy. |
| E | Runtime / hardware / cross-platform CI | **Partially verified.** Local Windows debug tests, clippy, ONNX checks and feature-gated test-plugin builds are recorded below. No hosted CI run was made for this uncommitted patch, and no audio hardware, microphone, real CLAP child, native editor or GPU inference was exercised. |
| F | User-facing feature batches | **Open.** Kept gated on the reliability work; no roadmap feature was started. |

## Validation executed

| Command / scenario | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test --workspace` | 855 passed, 2 ignored (the opt-in live input-device test and a model-download smoke test) |
| `cargo test -p daw-engine plugin_isolation::` | 7 passed |
| Same command repeated 12× with 12 test threads and four CPU-load jobs | passed every run |
| `cargo check -p overdaw-clap` | clean |
| `cargo check -p overdaw-clap --features test-plugins` | clean |
| `cargo test -p daw-plugins --features test-plugins isolation_test_plugins_are_exported` | 1 passed |
| `cargo check -p daw-ui --features onnx` | clean |
| `cargo clippy -p daw-engine --features onnx --all-targets -- -D warnings` | clean |
| Miri | not available on the installed stable Windows toolchain (`cargo-miri` component absent) |

The two ONNX model smoke tests remain ignored because they download models.
No long-duration recording/playback memory benchmark was run; the full-take
buffer and decoded-playback paths are still present.

## Remaining risks

1. **Out-of-process hosting is not implemented.** A native plug-in crash can
   still take down the process, and a hung plug-in can still block the audio
   callback. Do not integrate the prototype into the production graph until a
   real child process and shared-memory protocol exist.
2. **Recording still holds the full take in RAM** and playback still decodes
   whole clips. The finalization worker removes the UI stall, but not the
   memory growth.
3. **Over-budget recovery saving** still needs a loader/save policy that
   distinguishes serialization safety from playback limits.
4. **Master sidechain alignment is implemented; track/group/return sidechain
   alignment is not audited to the same sample level.** The live path table and
   the independent `RoutingPlan` compiler still duplicate the latency maths
   (cross-checked by `live_path_latencies_match_the_routing_plan_compiler`).
5. **No real-world transcription, real audio hardware, or hosted CI evidence**
   exists for this pass. The local tests are not a substitute for listening,
   recording, or testing a real crashing plug-in child.
````

### FILE `audit/REMEDIATION-2026-12-12-pass5.md` (46 lines, 3.6 KB)

````markdown
# Reliability remediation pass 5 — recording/streaming durability, safe-mode projects, sidechain PDC, plug-in child process

Date: 2026-12-12. Base: `587a62c` (pass 4). Branch: `fix/reliability-pass5`.
Implements the 12-item list from the pass-4 review (4 blockers + 8 P1s), in
five independently-green commits:

| Commit | Contents |
| --- | --- |
| Phase 0 | #12 `commit_external` parent-dir sync; #11 corrupt-packet silence substitution (timeline preserved); #2 safe-mode save/load (playback budgets are no longer a serialization gate — over-budget projects save/load losslessly, engine preparation is refused in the UI with editing-only mode); #9 finalization timeout (detaches a stalled journal writer, parks the take) |
| Phase 1 | #3 recording transaction manifest (`RecordingManifest` beside each journal, written at publish, deleted only after a forced recovery snapshot persists the referencing project); landed takes keep journal+manifest until then; startup `recover_orphans` reconciles manifests into Recovered Takes with placement sidecars |
| Phase 2 | #5 streaming recorder: `AudioTake.samples` is now only the not-yet-journaled tail (bounded by the writer queue); journal writer owns takes, rolls RIFF parts at 500M frames (#10 groundwork), publication splices parts from disk with bounded memory |
| Phase 3 | #1/#6 disk-streamed playback: clips over 8M frames decode to temp files memory-mapped (`DecodedAudio::from_mapped`, no 512 MiB heap cap); cache budgets count mapped PCM logically and mapped entries stay evictable even when project-pinned |
| Phase 4 | #7/#8 sidechain PDC: per-insert tap re-timing (`sc_delay`/`sc_main_delay` in `PathLatencies`, fixed-point with main-path extras charged to node latency) and stale cross-pass tap accounting via `last_render_frames`. Re-blessed exactly one golden (`sidechain_from_group`) |
| Phase 5 | #4 out-of-process CLAP hosting (opt-in): `overdaw-plugin-host` binary + pipe bridge over the landed ring transport (+ sidechain carriage), per-plug-in "Isolated" toggle for third-party plug-ins, child crash/hang → silence + crashed state, reload by remount |

## Verification

- `cargo test --workspace`: 862 passed, 2 ignored (baseline 855 + 7 new:
  safe-mode round-trip, journal timeout detach, manifest reconciliation,
  splice publish, mapped decode, per-insert sidechain retiming (3 numeric
  scenarios), isolated-vs-direct Chorus render + child-kill survival).
- `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- `cargo fmt --all -- --check`: clean.

## Known v1 limits (Phase 5)

- Isolated audio does not forward transport/tempo position (child
  processes with `transport: None`); tempo-synced plug-ins will not sync.
- Plug-in GUIs and project state snapshots still read the shadow
  in-process instance; audio-internal child state can diverge from what
  a save captures. The shadow instance never processes audio.
- INIT handshake is blocking (load+activate only, probe-gated); a child
  hanging during INIT hangs the mounting thread, matching the probe's
  risk profile. Hangs during audio degrade to silence (missed quanta)
  and the child can be killed via remount/teardown.
- Default remains in-process; flip to default-on for third-party
  plug-ins only after measuring per-instance CPU overhead (design gate
  in `DESIGN-plugin-isolation.md`).

## Still open

- Streaming export (DESIGN-streaming-io §7.2) and worker IPC (§7.3).
- `RoutingPlan` flat walk adoption (Phase 4 here keeps the two-pass walk
  with explicit stale-tap accounting instead of replacing it).
- Plug-in-generated MIDI routing between slots; real-world transcription
  validation; hardware RT measurements.
````

### FILE `audit/DESIGN-routing-plan.md` (94 lines, 4.6 KB)

````markdown
# Design — Compiled Routing Plan (Plan 5.1)

Status: **latency model live; master sidechain aligned (pass 4).** The mixer
computes the path model below every block (`graph.rs::path_latencies`) and
applies per-node output-edge and per-send-edge compensation; the stage maxima
are gone. `routing_plan.rs` remains the off-thread compiler and is
cross-checked against the live table in tests. Master-insert sidechain taps
are now re-timed from the source's output to each insert's input, including
earlier master insert latency. Still open from this design: walking a
precompiled flat plan instead of the per-block bitmask sort, and a sample-level
audit of every track/group/return sidechain tap (the master path is covered by
`master_sidechain_tap_is_retimed_to_the_master_arrival`).

## Goal

Replace the mixer's per-block routing walk and fixed latency stages with a
plan compiled off the audio thread:

- Nodes: instruments, groups, returns, master.
- Edges: output bus, sends, sidechain taps.
- Off-RT work: cycle check, topological order, per-node latency, per-edge
  compensation delays, buffer binding.
- RT work: walk a flat `[PlanStep; 64]` array, process each node, add its
  output into a pre-bound target buffer, apply the step's delay, and hit the
  master tap at the end.

## Latency model

For each node `n`:

- `own(n)` = instrument + insert latency for instruments, insert latency for
  buses (already available from `ClapPluginRack::track_latencies`).
- `children(n)` = nodes whose output bus or send targets `n`.
- `out(n) = own(n) + max(out(child) for child in children(n))`, with no
  children meaning 0.
- `master_max = max(out(n) for n with no output bus)`.
- An edge `n -> target` is delayed by
  `max_child_latency(target) - out(n)`, where `master` is a virtual target.

This makes every path arrive at the master at `master_max`, supports nesting,
and is a superset of the current stage-based maths. Existing flat projects
keep the same relative alignment; absolute reported latency may drop because
the old scheme added group+return stages to paths that used only one of them.
Goldens skip `output_latency_frames`, so they should stay bit-identical;
verify with the corpus before deleting the old path.

## Buffers and delays

- A node's output is written into its target's input buffer (group, return,
  or master scratch) at the end of its step.
- Node output compensation uses one `CompensationDelay` per node whose
  capacity is the largest edge delay it needs. Live engines grow these on
  demand through the existing `DelayGrowRequest` path.
- Sends need one delay per `(node, return)` edge. Rather than 8 lines per
  channel, compile a send-edge table `(source_node, return_node, frames)` and
  size a small pool of delay lines for the project's actual send edges
  (bounded by 64 × 8, but normally a handful). Offline renders preallocate;
  live engines grow.
- Zero-delay edges get no line and copy straight through.

## Plan swap and lifetime

- `RoutingPlan` is `Box<[PlanStep]>` plus bound buffer ids; compiled by the
  UI/engine host whenever routing, sends or plug-in latency changes.
- Deliver through a new `Command::SwapRoutingPlan(Box<RoutingPlan>)`.
- The audio thread swaps the pointer, keeps the old plan alive until the
  next block boundary, and retires it through `Garbage::RoutingPlan`.
- Track ids stay the plan keys; slot indices are resolved at compile time.
- Cycle rejection stays in `Project::set_output_bus` / `set_send_level`; the
  plan compiler asserts and falls back to the previous plan if validation
  fails (defensive, never panics on RT).

## Phases

1. Build the plan compiler and a test-only renderer that runs it beside the
   current walk; null-diff all goldens at −120 dBFS.
2. Add per-edge compensation for output buses; verify nested and flat tests,
   then flip the default and keep the old path behind a test switch.
3. Add per-send delays; verify send-heavy and sidechain fixtures.
4. Delete the per-block topo sort and the fixed `instr/group/return` stage
   sums; keep the single `master_max` compensation.
5. Re-bless only fixtures whose absolute latency changed; update the status
   document and `AUDIT_FINDINGS.md`.

## Open questions

- Whether `master_max` should include the master insert latency; today the
  master insert is outside PDC and shared by every path, so it can stay
  excluded.
- Whether frozen tracks should expose their baked latency in the plan or
  report zero (today frozen chains are skipped).
- Whether to keep 64-slot fixed arrays or move to a 128-node plan for future
  sub-bus support; 64 matches `MAX_TRACKS` and is enough for the current
  model.
````

### FILE `audit/DESIGN-plugin-isolation.md` (199 lines, 11.0 KB)

````markdown
# Design — Plug-in crash isolation (Plan 7.4, audit P1)

Status: proposed (2026-12-10). Interim probe first; out-of-process hosting
is the end state and a separate project.

**Update 2026-12-11 (pass 4):** the in-process transport was corrected
before it is considered for integration. It now moves preallocated blocks
through two bounded SPSC rings (capture → host request → host result →
client), so no `UnsafeCell` or `&mut Slot` aliasing remains. The client uses
a fixed processing quantum and reports two quanta of latency; variable
callback slices are buffered across quanta, late results are recycled,
missed deadlines are zero-filled and counted, and the host wake is a sticky
`Thread::unpark` token rather than a condition variable. Releases reserve
16 of the 64 event slots and an unrepresentable release burst becomes one
global reset. The crash test waits on the host-exit channel with a bounded
deadline, not sleeps. This is still a **test transport with a Rust host
thread**, not crash protection: the child process and shared-memory
milestones below remain open.

## Problem

Third-party CLAP plug-ins load, activate, process and draw inside the DAW
process (`daw-engine/src/clap_host.rs`); `process()` runs on the audio
callback. A crash takes the whole app down (the crash-recovery snapshot
limits data loss to the last autosave), and a hang wedges the audio thread.
Built-in OverDAW plug-ins are trusted and unaffected.

Useful facts for the design:
- The app already runs plug-in work in a subprocess for **scanning**
  (`--scan-clap`) and **offline renders** (`--render-wav`,
  `daw-ui/src/plugin_worker.rs`), with timeouts and an idle watchdog.
- Plug-in GUIs are **floating** windows (`floating_gui`), never embedded in
  the egui window, so a GUI can live in another process without reparenting.
- Node swaps are already budgeted and handed back to the main thread for
  stop/deactivate (`AUDIT_FINDINGS.md`), so the audio thread already treats
  a plug-in as something that can appear and disappear between blocks.

## Phase A — pre-mount probe (interim, S–M)

Before the **first live mount** of a plug-in version that has never been
probed, run it in the worker: load the bundle, instantiate, activate at the
session's sample rate and max block size, process one silent block and one
noise block with a note-on/off pair, save and reload state, deactivate,
destroy. The parent waits with a timeout (10 s) and records the result.

- **Cache:** `plugin-probes.json` in the data dir, keyed by
  `(plugin_id, plugin_version, bundle path, bundle mtime+size)`. Outcomes:
  `ok`, `crashed` (worker exit with a signal/exception code), `hung`
  (timeout), `failed` (error message).
- **Policy:** `ok` mounts normally. `crashed`/`hung` do not mount; the device
  card shows "This plug-in crashed during a safety check" with **Mount
  anyway** (per project, remembered) and **Retry check**. `failed` shows the
  message. Built-ins skip the probe.
- **Costs:** one worker launch per new plug-in version (~0.3–2 s), off the UI
  thread, overlapping with Plan 6.5's off-frame loading placeholder.
- **Limits:** catches load/activate/first-process crashes and hangs, which
  are the common cases (missing dependencies, bad SSE paths, license
  dialogs). It cannot catch crashes that depend on later state, automation
  or GUI interaction.

## Phase B — out-of-process hosting (end state, XL)

One **host process per plug-in instance** (option: per vendor, to share
memory) running the existing `clap_host` code without eframe.

- **Audio:** a shared-memory region per instance holding three preallocated
  block slots plus a pointer-free header (frames, steady time, transport,
  event count, event payload area). The audio thread writes input block *N*
  and reads output block *N−2*; it posts a wake token and never waits. The
  host processes queued blocks and returns them. Missing deadlines output
  silence for that node, count an overrun, and keep going: a slow plug-in
  degrades only itself. This adds two processing quanta of latency per
  out-of-process node, reported to PDC (and the RoutingPlan, 5.1).
- **Control:** parameters, state save/load, latency/tail changes and GUI
  open/close travel over the 7.3 JSON-lines channel. Parameter changes from
  automation use the shared-memory event area so they stay sample-accurate.
- **Crash handling:** the parent watches the child process. On exit it
  marks the node **crashed** (silence + red card + "Reload plug-in"), keeps
  the last saved state blob, and the session continues. Reload spawns a
  new host and restores that state.
- **GUI:** the child creates the floating window itself (no reparenting).
- **Opt-in first:** per-plug-in "Run in separate process" toggle, defaulting
  to on for anything that failed the Phase A probe, then default on for all
  third-party plug-ins once overhead is measured (target: < 3 % CPU per
  instance at 128-frame blocks, the plan's control block size).

## Testing

- A deliberately crashing and hanging test plug-in built in the workspace
  (feature-gated CLAP bundle): probe classifies each correctly; Phase B keeps
  the session running and renders silence for the dead node.
- Shared-memory round trip is bit-identical to in-process processing on the
  golden corpus with every built-in forced out of process (test switch).

## Open questions

- Per-instance vs per-vendor processes (memory vs blast radius).
- macOS: GUI windows from a child process need the app to stay frontmost
  correctly; verify activation-policy handling early.
- Whether offline renders (`--render-wav`) should also isolate per plug-in or
  keep one worker per render (today's model is probably enough).

## Addendum 2026-12-11 — RT contract, overhead, compatibility, migration

Phase A (probe) is landed (`cf6cf96`). This addendum tightens Phase B so it
can be built in independently testable milestones.

### Real-time contract (no waiting on the audio thread)

The "signal and wait with a deadline" sketch above still blocks the audio
callback for up to the deadline. Prefer a **pipelined** exchange instead:

- The corrected in-process prototype uses a **fixed processing quantum**
  and three owned blocks: one capture block, one in the request ring, one
  in the result/playback path. Variable host callback slices are buffered
  into and out of quanta. The host gets a full quantum of scheduling time
  after capture; the client reads block *N* two quanta after it was
  captured. A shared-memory child should keep this same protocol.
- Cost: two quanta of extra latency per isolated node, reported to PDC as
  plug-in latency (so it composes with the routing plan, 5.1). Use a
  128–512-frame quantum; the client never changes allocation size on the
  audio thread.
- Wake-up: the audio thread only posts a sticky wake token (`Thread::unpark`
  in the prototype; Windows `SetEvent` / Linux futex wake / macOS
  `semaphore_signal` for the child) — non-blocking, no mutex.
- If the result for a playback quantum is missing (host late or dead):
  output silence (or dry pass-through for effects), bump an overrun counter
  in telemetry, never block. Three consecutive misses mark the node
  *stalled*; priming is not a miss.
- Events: fixed-capacity event area per slot (same reserve rule as
  `RELEASE_RESERVE`); overflow drops non-release events and counts them.
- No allocation, lock or syscall other than the post on the audio path;
  `assert_no_alloc` tests cover the client side with a fake host thread.

### Control plane

JSON-lines (7.3) over the child's stdin/stdout for: load/activate, state
save/load (blob bytes base64 or via a temp file above a size threshold),
param info and value queries, latency/tail/param-rescan notifications from
the plug-in, GUI open/close, deactivate. All of it runs on the UI/main
thread with timeouts, exactly where the in-process equivalents run today.

### Crash and hang handling

- Child exit (any status) → node marked **crashed**, outputs silence, card
  shows "Plug-in crashed — Reload". Last good state = the blob captured by
  the existing dirty-gated snapshot (1.1), so reload restores it.
- Hang: a process heartbeat (control channel ping) plus the stalled flag;
  the parent kills a child that misses both for 2 s.
- State safety: never trust a state blob produced by a crashing session for
  auto-reload more than once; a second crash on reload leaves the node
  bypassed with the saved blob untouched in the project.

### Measured-overhead targets (to verify, not yet measured)

| Cost | Expectation | Gate |
|---|---|---|
| Extra latency | 2 quanta (e.g. 256–1024 frames) per isolated node | reported via PDC |
| CPU per node | context switch + 2 copies of the block | < 3 % of one core at 128 frames, 48 kHz |
| Memory per node | process (~10–40 MB) + 3 slots | per-vendor process option if needed |
| Glitch on crash | ≤ 2 blocks of silence on that node only | test plug-in |

### Compatibility risks

- Plug-ins that assume host-thread identity (`thread-check`), the `timer`
  and `posix-fd` extensions: the child must implement them on its own
  main loop (the current `OverDawClapHost` does — reuse it unchanged).
- Sidechain / multi-port plug-ins: slot layout must carry every port; reuse
  `PortMap` so mapping is identical in and out of process.
- Sample-accurate automation: events carry block-relative times; identical.
- Transport / steady time: copied into the slot header per block.
- `latency.changed` / `tail.changed` / `params.rescan` must round-trip to
  the UI exactly as today (mount restart path).
- GUIs: floating windows from the child; macOS activation policy must be
  verified first (open question above).
- Offline render (`--render-wav`) keeps in-process loading inside the
  render worker (already isolated from the UI).

### Migration milestones

1. **Test plug-ins** — **landed (2026-12-11, pass 3)**: `daw-plugins/src/
   test_plugins.rs` exports `org.overdaw.test.crash`, `.hang` and `.slow`
   behind the `test-plugins` feature; `overdaw-clap` forwards the feature
   (`cargo build -p overdaw-clap --features test-plugins`). Never enabled by
   the DAW build. A factory test checks the ids.
2. **Client ring + fake host thread** — **landed and corrected (pass 4)**:
   `daw-engine/src/plugin_isolation.rs` implements three owned blocks moving
   through two bounded SPSC rings, a fixed processing quantum, an in-process
   host thread, two-quantum latency reporting, overrun/stall counters, and
   release-reserved event overflow accounting. There is no `UnsafeCell` and
   no custom `unsafe`. Tests cover a bit-identical Chorus render through the
   ring across irregular callback sizes, exact latency, event order/overflow,
   a slow host (client never waits), a panicking host (silence + stalled,
   caller survives), repeated start/stop, and a host-exit wait with no sleeps.
   Not yet wired into `graph.rs`; the child process remains milestone 3.
3. **`overdaw-plugin-host` child** using the same ring over real shared
   memory; JSON-lines control plane; opt-in per plug-in toggle.
4. Crash/hang handling + Reload UI; probe failures default to isolated.
5. Default-on for third-party plug-ins once the overhead gate passes.
````

### FILE `audit/DESIGN-streaming-io.md` (137 lines, 8.2 KB)

````markdown
# Design — Streaming recording, streaming export, worker IPC (Plan 7.1–7.3)

Status: proposed (2026-12-10). Each part ships on its own; 7.1 has the most
user impact (a crash mid-take currently loses the whole take).

**Update 2026-12-11 (pass 4):** stop is now asynchronous for audio. A named
`recording-finalization` worker finishes the journal, applies the record
offset, publishes the WAV and builds the decoded buffer; the UI polls a
completion channel and shows “Finalizing recording…”. Project switching,
save/close guards and tempo/loop locking cover the in-flight take. Published
takes are parked rather than dropped if the project changed, and the worker
never touches the live input ring. The full `AudioTake.samples` buffer still
exists while recording, and committed clips are still decoded whole into
`AudioBufferCache`; ownership by the disk writer and streamed playback remain
open. See `REMEDIATION-2026-12-11-pass4.md`.

**Update 2026-12-11 (pass 3):** a finished take's journal is now adopted
into project media by moving the WAV instead of re-encoding it
(`TakeJournal::finish_keep` flushes the unsent tail, finalizes the header,
releases the liveness lock and returns the path; `commit_audio_take` moves
it with `file_io::move_file_unique`). Takes that fail to land are parked as
that file — `UnsavedTake` holds a path, not `Vec<f32>` — and Retry reads the
file back and applies the record offset. The take buffer still exists in
RAM while recording, and playback still decodes whole clips, so step 2 is
only half done: next is asynchronous finalization, then streaming playback
(see `REMEDIATION-2026-12-11-pass3.md`).

**Update 2026-12-11 (pass 2):** the journal queue is byte-bounded (32 Ki-sample chunks × 32 in flight ≤ 4 MiB per take), copies only what it can queue, tracks written vs. header-durable samples, and its `Drop` never blocks (the writer finalizes/deletes and releases the lock itself). The take buffer itself is still in RAM; see `REMEDIATION-2026-12-11-pass2.md` C2 for the remaining order of work.

**Update 2026-12-11:** 7.1 step 1 (the take journal) is hardened: header
patched on every append, OS-lock liveness (lock taken before the file
exists), header repair by RIFF chunk walk that trims torn frames and never
deletes unreadable files, collision-safe recovered names, a bounded writer
queue that defers rather than drops, and per-take failure reporting (see
`REMEDIATION-2026-12-11.md`). The "every 2 s" header interval below is
superseded by per-append patching. Step 2 (the writer owns the take; the UI
keeps peaks; parked takes become paths) is still open: the journal writer
is the natural seed for `TrackRecorder`'s writer thread, so step 2 should
promote it rather than add a second writer.

## Where memory and risk are today

- **Recording** (`daw-ui/src/recording.rs`): the input ring
  (`audio_input.rs`, `rtrb`, `BUFFER_SECONDS` deep) is drained on the UI
  thread into `AudioTake.samples: Vec<f32>` (interleaved stereo) for the
  primary track and each `extra_audio` take. Nothing reaches disk until
  `finish_recording` → `commit_audio_take` writes the whole WAV through
  `AtomicFile`. A 1-hour stereo take at 48 kHz is ~1.4 GB of RAM per track,
  and a crash or power loss before stop loses all of it. Failed commits are
  parked in `unsaved_takes` (in memory) for Retry / Save As.
- **Export** (`daw-engine/src/export.rs`): plain WAV already streams through
  `hound::WavWriter`. Normalization (`normalize_target_lufs` /
  `normalize_peak_ceiling_db`) instead collects the entire render in
  `collected: Vec<f32>` and measures it (`normalization_gain`). FLAC renders a
  temp WAV, then `encode_flac_file` reads it **fully** into `Vec<i32>` and uses
  `flacenc::source::MemSource`.
- **Worker IPC** (`daw-ui/src/plugin_worker.rs`): the app re-executes itself
  (`--scan-clap`, `--render-wav`) and talks through files (`progress.txt`,
  `cancel.flag`) polled by both sides, with an idle watchdog.

## 7.1 Streaming recording

**Data path.** Audio thread → existing input ring (unchanged, still RT-safe)
→ UI thread drain (unchanged cadence) → per-track `TrackRecorder` that
demuxes by its own channel map (today's `apply_drained_raw`) and pushes
blocks into an `rtrb` ring owned by a **writer thread** → on-disk WAV.

- The writer thread owns a `hound::WavWriter<BufWriter<File>>` per take on a
  temp file next to the final take path (same directory, so the commit is a
  rename). Every 2 s it flushes and **patches the RIFF/data sizes** (seek to 4
  and 40, write, seek back), so a crash leaves a valid WAV up to the last
  patch. Write errors (disk full) are reported back on a small result
  channel; the take is ended and kept up to the failure, never silently
  truncated.
- **Recovery:** the temp file name encodes the project id and track
  (`.overdaw-rec-<project>-<track>-<n>.wav`); `Recovery::discover` lists
  orphaned ones next to crash snapshots and offers Import as clips / Delete.
- **Session shape:** `RecordSession { recorders: Vec<TrackRecorder> }`
  replaces `audio: Option<AudioTake>` + `extra_audio`; the primary track is
  just `recorders[0]`. Final drain, drop-padding (`pad_dropped`) and loop
  pass stamping (`pass_frames`) move into `TrackRecorder`, removing the
  per-take special cases fixed in H-05 / C-06.
- **Commit:** stop → drain once into every recorder → writer finalizes
  (final header patch, fsync) → rename temp → final name → land clips in one
  undoable edit (as today). Takes that fail to land stay as files on disk;
  `unsaved_takes` becomes a list of **paths** instead of sample buffers, so a
  parked take no longer pins RAM.
- **Waveform during recording:** the UI keeps a decimated peak buffer per
  recorder (as `peaks` does for decoded files) instead of the full samples.

**Tests.** Writer survives a kill: write N blocks, drop the thread without
finalize, reopen the temp WAV and read every patched frame. Multi-track take
demux equals today's in-memory result. Disk-full injection ends the take
cleanly. Recovery lists and imports an orphan.

## 7.2 Streaming export

- **Normalization:** render pass 1 to a temp **f32 WAV** while measuring
  (peak + the existing loudness meter in streaming mode), compute the gain,
  then pass 2 streams the temp file through gain + dither into the target
  writer. Memory stays O(block). The render stays deterministic because the
  plug-in graph runs once; pass 2 is pure arithmetic.
- **FLAC:** replace `MemSource` with a streaming source over the temp WAV
  (`flacenc` accepts any `Source`; implement one that reads blocks from a
  `hound::WavReader`). Encode per block, write through the `AtomicFile`.
- **Acceptance:** a 60-minute normalized FLAC export peaks under 200 MB RSS
  (today it holds the full float render plus the full `Vec<i32>`), and the
  output is bit-identical to the current path on the existing export tests.

## 7.3 Worker IPC

- Add an `overdaw-worker` binary target (no eframe/winit) built from the same
  workspace; the app spawns it instead of re-executing itself. Fallback to
  the current self-exec mode for one release if the binary is missing.
- Replace the polled files with **JSON lines over stdin/stdout**:
  parent → `{"cmd":"cancel"}`; worker → `{"progress":{"done":…,"total":…}}`,
  `{"done":{…summary…}}`, `{"error":"…"}`. A closed stdin means the parent
  died, so the worker stops and cleans up. The idle watchdog keys off message
  arrival instead of file mtimes.
- **Stem export staging:** render all stems into a sibling directory
  (`<dest>.overdaw-staging`) and swap it in with one rename, keeping the old
  directory until the rename succeeds. This replaces the per-file `.bak`
  two-phase commit from C-03/H-04 for directory exports.

## Order and risk

1. 7.3 IPC first (small, removes file polling that 7.1's progress reuses).
2. 7.1 writer thread + `TrackRecorder`, behind the current in-memory path
   for one release (setting), then remove the old path.
3. 7.2 last; it only affects normalized and FLAC exports.

## Open questions

- Header patch interval: 2 s trades at most 2 s of loss for one extra seek
  per interval; make it a constant, not a setting.
- Whether to write W64/RF64 for takes over 4 GB. Plain WAV caps at ~6.2 h of
  48 kHz stereo f32; refuse to arm beyond that rather than add a format now.
````

