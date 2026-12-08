# DAW deep-analysis checklists

Work in order. Each item is a question to answer *with evidence*
(`path:line` + reachable path), not a vibe. Skip items outside the requested
scope; in `full` mode cover 1–9. Record "checked, OK" briefly for clean areas
so the report shows they were examined — silence reads as "not checked".

## 1. Real-time audio thread (highest priority)

Trace from the CPAL output callback (`daw-engine/src/host.rs`) through
`graph.rs` (`AudioEngine::process` path), `sequencer.rs`, `synth.rs`,
`fx.rs`, `clap_host.rs` plugin `process()` calls, and every `daw-plugins`
kernel `render`. For each block on that path ask:

- Allocation? `Vec::new`/growth, `Box::new`, `String`/`format!`, `to_string`,
  `.clone()` of owning collections, `serde_json` anything, HashMap inserts,
  channel sends that can allocate. Compare against existing
  `assert_no_alloc` tests — flag RT blocks with no such test as leads.
- Locking/blocking? `Mutex`/`RwLock` `.lock()`, `std::sync` waits, file IO,
  `println!`/logging, syscalls, iterator adapters that lock internally.
  UI↔engine traffic must stay on `rtrb` ring buffers (`daw-core/src/command.rs`,
  `shared.rs`) — any new mutex on the callback path is P0.
- Panic paths? `unwrap`/`expect`/`panic!`/`todo!`, unchecked indexing,
  arithmetic overflow in debug vs wrap in release, `as` casts truncating
  sample counts. A panic in the callback = dropped device / dead engine.
- Unbounded work? Per-block loops whose count depends on project size,
  note count, plugin count, or file size (not block size). Check
  `MAX_BLOCK_FRAMES` handling when a host/device delivers larger blocks.
- Format assumptions? Sample-rate or block-size changes mid-stream
  (device switch, `STANDARD_SAMPLE_RATES`/`clamp_buffer_size`), mono/stereo
  mismatches, channel-count changes propagating to plugins.
- Priority inversion / wakeups? Anything that can stall the callback behind
  UI-thread work, recovery scans, or waveform rendering.

Metrics script counts `unsafe`, `.lock()`, alloc-shaped calls, and `unwrap`
in `daw-engine`+`daw-plugins` — use it to *find* sites, then read each site
in context. Total counts are never findings by themselves.

## 2. Timing & tempo math (`daw-core/src/time.rs`, `tempo.rs`, `intervals.rs`)

- Round-trip: `tick_to_sample` → `sample_to_tick` at several BPMs/sample
  rates/PPQ values; floor vs round variants used consistently (event
  scheduling vs display vs snap). Off-by-one at bar/loop boundaries?
- Tempo map edits: inserting/moving tempo points rescales what it must and
  nothing else; audio clips that already exist keep their sample length on
  MIDI import with a different BPM (see `Project::import_midi` history).
- Loop wrap (`wrap_sample_in_loop`, `wrap_tick_in_loop`, `next_loop_segment`):
  events exactly at loop end fire once; nested/zero-length loops guarded.
- Snap/swing/grid: `snap_tick*`, triplet divisions, swing quantize, Ctrl/Cmd
  snap-bypass reaching minimum-note-length logic in the piano roll.
- Overflow: `div_ceil(...).saturating_mul(...)`-class patterns where ticks/
  samples are `u64`/`usize` derived from untrusted or extreme input
  (clipboard paste, imported MIDI, huge projects). BPM clamped to
  `MIN_BPM..=MAX_BPM` *everywhere* a value enters (UI, import, load).
- Sample-accurate automation/MIDI chasing across loop jumps and tempo
  changes; pitch-bend/CC state at the playhead after a jump.

Any recommended timing fix must include a numeric example (tick → sample,
before vs after).

## 3. CLAP hosting & built-in plugins (`clap_host.rs`, `daw-plugins/*`)

- Latency/PDC: every latency source (lookahead limiter, oversampling,
  linear-phase EQ, third-party CLAP `latency` extension) reported once,
  summed once, compensated in `graph.rs`; master-bus rack included.
  Double- or zero-compensation shifts audio audibly — check the math, then
  mark ear-verification items `Unknown` if unlistened.
- Tail: plugins report tail so reverb/delay rings past clip end and export
  renders the tail; export length vs tail interplay.
- Params/state: param enumeration, value clamping to spec min/max,
  automation override (editing a param switches its lane Off; refresh from
  engine must not stomp the edit; undo restores Read and invalidates caches
  like `clap_param_cache` after state restore).
- Sidechain & routing: pre/post-fader sends, group buses, return tracks,
  `MAX_TRACKS`/`MAX_RETURNS`/`MAX_GROUPS`/`MAX_TRACK_EFFECTS` guards at
  every construction site (UI, import, load, undo).
- Failure isolation: malformed `.clap` bundle, crashing `process()`, GUI
  open failure (`clap_ui.rs`/`clap_sync.rs`) — can one plugin take down the
  DAW or wedge the engine thread? Scan paths (`default_clap_search_paths`)
  and the free-plugin installer scripts' error handling.
- Built-in kernels: NaN/Inf in → out, denormals on silent tails (CPU creep),
  zipper noise from unsmoothed params, stereo image bugs, GM drum map
  completeness — most already have `assert_no_alloc` + level tests in
  `daw-plugins/src/lib.rs`; flag kernels *missing* such tests.

## 4. Recording, export & file safety

Files: `daw-engine/src/audio_input.rs`, `export.rs`;
`daw-ui/src/recording.rs`, `project_files.rs`, `plugin_worker.rs`, `main.rs`;
`daw-core/src/file_io.rs` (`AtomicFile`).

- Atomicity: every user-data write (takes, project save, recovery snapshot,
  export) stages-then-commits; overwrite policy enforced *at commit*, not by
  a racy existence check before writing. Disk-full / kill-mid-write leaves
  the previous file intact.
- Take lifecycle: count-in and Escape cancellation create no clip and write
  no WAV; failed-take discard clears only the take, never unsaved edits;
  recovery dialog identifies project + snapshot time before Recover/Discard.
- Guards: every path that replaces/closes a project (New/Open/Demo/Close,
  Command Palette Play/Pause during recording) routes through the same
  recording/save guard as the transport.
- Export: watchdog timeout starts at subprocess launch; progress heartbeat
  carries real frame counts; missing-media errors stay actionable after the
  dialog closes; export stays bound to its originating project across
  project switches; stem export progress is cumulative and truthful.
- Backend honesty: settings UI reports the backend/device that *actually*
  opened (incl. fallback), invalidates device lists on backend change, and
  input errors route back to Audio & MIDI Settings; stream cleanup on every
  settings-close path (window X, Escape, toggles) without killing live
  monitoring/recording streams still in use.

## 5. Persistence & file formats

- Project serde: schema evolution — old projects load, unknown fields don't
  crash, limits (`MAX_*`) enforced on load as well as on creation; torn or
  hand-edited JSON fails with an actionable error, not a panic or a
  half-loaded project replacing the current one.
- MIDI SMF (`daw-core/src/midi.rs`): round-trip import→export stability;
  CC/pitch-bend persistence and chasing; tempo adoption rules on import
  (musical content = notes *or* audio); malformed SMF (truncated, absurd
  delta-times/counts) rejected without panic/OOM.
- Audio decode (`audio_file.rs`, symphonia): untrusted files — huge headers,
  zero channels, gigantic frame counts; missing-media bookkeeping
  (`MissingMedia`, relink/`Locate…`); decode cache memory bounds.
- Paths: relative-vs-absolute media paths surviving project moves
  (Collect All & Save), temp-file cleanup in `finally`-equivalent paths,
  GUI-named staging in install scripts, no credentials forwarded to
  redirect targets (see installer token handling in prior audit).

## 6. DSP correctness (`daw-plugins/src/dsp.rs`, `fx.rs`, kernels)

- Non-finite propagation: a single NaN sample must not permanently poison
  delay/reverb lines; inputs clamped where specs demand; outputs bounded
  (limiter ceiling + tolerance, tested).
- Denormals: silent-input tails decay to true zero (or flush) instead of
  burning CPU; check feedback paths.
- Param smoothing/clamping at every entry point (UI, automation, state
  restore, presets): out-of-range restored state clamped, not trusted.
- Sample-rate independence: kernels constructed/reset correctly on rate
  change; no hardcoded 48 kHz assumptions sneaking in.
- Metering/loudness (`loudness.rs`): LUFS/master metering fed post-everything,
  not fooled by -inf/silence; metering cost off the RT path or bounded.

## 7. UI behaviour (`daw-ui/*`, egui immediate mode)

- Focus ownership: shortcuts dispatch to the focused editor (Arrangement /
  Piano Roll / Mixer) or focused control (slider, text field) *first*;
  opening a clip focuses the Piano Roll; New/Open/Demo reset stale Mixer
  focus. Arrow keys on a focused slider must not also move clip selection.
- Escape order: innermost dialog/menu/popover consumes Escape before
  transport/recording handlers (`route_escape`); search filters clear on
  Escape exactly as on close.
- Hover/layout stability: no hover-only controls shifting neighbours
  (track headers reserving space for hidden Record/Input/Automation);
  stable track-header controls across pointer sweeps.
- Small windows & DPI: all floating dialogs (Export, Audio & MIDI Settings,
  Shortcuts) scroll and stay reachable at ~960×600 and 125–150% scaling;
  Material 3 theme applied through the shared `theme.rs`, not per-widget
  one-offs; double-click param reset works for built-ins and CLAP params.
- Every advertised shortcut/command actually wired (palette ↔ keybind ↔
  button): e.g. Mixer `Ctrl+Shift+D` duplicate, `Toggle volume automation`
  revealing its lane. Unwired advertised actions are findings.
- Modal correctness: unsaved-changes, recovery, and overwrite prompts
  cannot be bypassed by keyboard, palette, or window-close paths.

## 8. Undo, clipboard, automation

- Every mutation path (timeline drags, piano-roll edits, mixer, inspector,
  automation, clip gain, track ops, import) goes through the history stack
  with an accurate description; undo/redo restore engine-visible state
  (param caches invalidated, lanes re-enabled/disabled correctly) — not
  just the model.
- Clipboard: paste clamping/saturating arithmetic, pasted content clamped
  to project/track limits, cross-track paste to return/deleted targets.
- Automation: Read/Off semantics identical across timeline lanes, piano
  roll, inspector, touch/latch write modes; clearing points also clears
  lane-enable; automation follows clips on move/trim/delete; thinning
  (`thin_automation_points`) doesn't audibly step curves.
- History memory bounds on very long sessions / huge edits (deep-clone per
  entry cost) — perf finding only with a realistic project size attached.

## 9. Perf & scalability, tests & CI

- Whole-project clones, per-frame waveform generation, sample-browser scans
  on the UI thread, lock-free telemetry polling cost; engine command queue
  back-pressure when the UI floods it.
- Large-project behaviour: thousands of clips/notes, long audio files —
  where does frame time go? Prefer measured reasoning (complexity counts)
  over guesses; mark unmeasured claims `Likely`.
- Test map per crate (metrics output): which risky areas have *no* tests
  (RT no-alloc coverage, timing boundaries, persistence round-trips,
  import edge cases, undo-after-every-mutation)? Pair each gap with the
  concrete regression it would have caught.
- CI parity: local fmt/clippy/test vs `.github/workflows/ci.yml` (both OSes);
  feature-gated code (`jack`, `asio`, `realtime`) that CI never compiles is
  a stated blind spot, not a silent pass.
