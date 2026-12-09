# OverDAW Deep Analysis — 2026-12-08 — 01: Real-time audio-thread safety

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

## Executive summary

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

## Callback call graph (verified at this commit)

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

## Findings

### P1 — One callback drains an unbounded command burst, including up to ~80 third-party `stop_processing()` calls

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

### P1 — Device switch / app exit deactivates CLAP instances from the UI thread; asynchronous teardown can leak one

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

### P2 — Sequencer renders one chunk per note-event gap; every mounted CLAP `process()` is called once per gap with offset 0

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

### P2 — CLAP event/held-note caps silently drop notes and automation; the automation “sent” cache then suppresses resend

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

### P2 — Legacy `SwapSequence`/`SwapAudioClips` paths are quadratic on the audio thread (latent; UI never sends them today)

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

### P2 — Whole-buffer memsets run inside one callback (stop/seek, delay/reverb bypass)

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

### P2 — Overlapping audio clips per track have unbounded render cost, re-incurred per sub-chunk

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

### P2 — No real-time thread priority in the default build; UI/worker threads compete for cores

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

### P2 — Several callback blocks have no `assert_no_alloc` coverage (test-gap lead)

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

### P3 — `monotonic_ns()` is called three times per callback and its one-time init contract is app-only

- **Where:** `graph.rs:997,1113,1121`; `crates/daw-core/src/command.rs:19-27` (`OnceLock<Instant>`),
  satisfied by the app at `main.rs:147` before audio starts. A library embedder whose first call is
  the callback pays one-time `Instant::now()`/`OnceLock` synchronization on that thread.
- **Confidence:** Verified. Negligible in the app (three vDSO clock reads per block); a footgun for
  embedders/tests.
- **Fix direction:** compute `started_ns` once and reuse it for the telemetry timestamp, or measure
  DSP load once per N blocks. Prove with the existing `record_dsp_load` test.

### P3 — Telemetry seqlock reader spins without backoff; latency fields sit outside the seqlock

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

### P3 — Built-in framework panics if a kernel ever declares >16 params; the guard test omits two plugins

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

### P3 — Input-callback peak meter races the UI reset (meter only)

- **Where:** `crates/daw-engine/src/audio_input.rs:181-184` (load-compare-store on `Relaxed`) vs
  `take_peak` swap at `:141-143`. Single producer thread, so no lost-peak UB; worst case a taken
  peak is re-reported once or a new peak is masked for one read.
- **Confidence:** Verified. Input meter cosmetics only; the recording path uses the ring buffer,
  not this atomic.
- **Fix direction:** use the same CAS-max loop as telemetry (`command.rs:684-706`) if it ever
  matters; otherwise leave.

### P3 — Latent callback edge cases (not reachable on a normal device/project)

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

## Checklist coverage (checklist 1, each sub-question)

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

## Subsystem health (this lens)

| Area | Verdict | Basis |
| --- | --- | --- |
| Real-time thread & engine | **At risk** | First-party callback alloc/lock/log-free and bounded; P1 drain burst + teardown thread/leak; P2 per-event plugin calls, event-cap drops, big memsets, overlapping clips. |
| Host/device lifecycle | **At risk** | P1: engine dropped before CLAP instances, so clack deactivates on the UI thread; async teardown can leak. |
| UI↔engine channels | **Healthy with a UI-side caveat** | `rtrb`/atomics everywhere; pending backlogs unbounded only if the callback wedges. |
| Built-in DSP RT safety | **Healthy** | Kernels preallocate; per-frame work bounded by fixed voice/effect counts; no alloc/lock in `daw-plugins` render; P3 param-cap and latent short-slice issues. |
| Timing & tempo, persistence, recording file safety, UI focus/DPI, undo | **Not checked here** — other lenses; only callback-adjacent interactions were traced. |

## Prior audit re-verification (realtime items)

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

## Recommended sequence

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

## Not checked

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

## Files read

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

## Appendix — measurement notes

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
