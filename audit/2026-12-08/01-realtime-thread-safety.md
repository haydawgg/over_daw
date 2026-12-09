# OverDAW Deep Analysis — 2026-12-08 — 01: Real-time audio thread safety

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

## Files read (60 `.rs` + 6 `Cargo.toml`)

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

## Executive summary

1. The core render path is genuinely well-built: preallocated scratch (8192 frames), fixed voice/track/effect caps (16 tracks, 4 returns, 4 effects, 16 synth voices/track), `rtrb` queues everywhere, zero alloc/lock/log hits in pre-test code of the callback path, and `assert_no_alloc` coverage on the main graph/CLAP paths (tests pass).
2. Top risk 1: device switch / engine teardown drops still-mounted CLAP nodes without `stop_processing`/`deactivate` — a CLAP contract violation that can crash or leak with strict third-party plugins (P1).
3. Top risk 2: one callback can drain a whole sync burst (~130 commands incl. up to ~80 CLAP detachments, each calling third-party `stop_processing` on the RT thread) — unbounded work per block (P1).
4. Top risk 3: the sequencer splits rendering at every note-event boundary, multiplying fixed per-chunk costs and CLAP `process()`/`flush()` calls; dense MIDI is unbenchmarked (P1, Likely).
5. Secondary: quadratic legacy sequence-swap/chase paths (library-only today), multi-hundred-KB buffer fills triggered mid-block (seek/stop, FX bypass), no RT thread priority in the default build, and several callback blocks with no `assert_no_alloc` test.
6. No P0 found. Most important next fix: make CLAP detach/teardown bounded per block and stop-first on device switch.

## Callback call graph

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

## Findings

### P1 — Device switch drops mounted CLAP plugins without stop/deactivate

- **Where:** `crates/daw-ui/src/main.rs:615-631` (`audio_host = None` at 623, then `clap.mounted.clear(); clap.instances.clear()` at 629-631); contrast the correct path `crates/daw-ui/src/clap_sync.rs:16-43` + `crates/daw-engine/src/clap_host.rs:1092-1096` (`deactivate_node`), and the fallback comment at `clap_host.rs:1582-1591`.
- **Confidence:** Verified (code sequence + clack-host contract) for "stop/deactivate is skipped"; **Unknown** whether a given third-party plugin crashes on it (needs a device + a strict plugin).
- **Reachable path:** Audio & MIDI Settings → pick another backend/output, or Reconnect (`audio_settings.rs:51-53,81-83,95-98`) → `start_audio_device` → dropping `AudioHost` drops the CPAL stream and, with it, the callback-owned `AudioEngine` and every still-mounted `ClapAudioNode` **on the UI thread**. `PluginAudioProcessor::Started` is dropped without `stop_processing()`; then `LoadedClapPlugin`/`PluginInstance` are dropped. clack-host documents that a started processor must be stopped and handed to `deactivate` before the instance is dropped, otherwise the instance is never deactivated/destroyed cleanly (its `Drop for PluginInstance` leaks when the Arc is not sole-owned, and destroys raw otherwise). Nodes already retired into `clap_garbage_rx` *are* drained correctly at `main.rs:624` — only still-mounted nodes are lost. The same drop order applies on app exit (field order in `DawApp`).
- **Impact:** switching output device (or quitting) with third-party CLAP plugins mounted can crash the app, wedge the plugin's editor/audio state, or leak plugin resources/file handles; built-ins likely survive (their `destroy` is trivial), which is why this can pass manual testing.
- **Fix direction:** before `audio_host = None`, push `SetNode{None}` for every mounted slot, flush, wait for the callback to drain them into `clap_garbage_rx` (bounded poll using telemetry/garbage counts), during which `retire_clap_garbage` already calls `stop_processing` on the audio thread; only then drop the stream and deactivate instances. Prove with a test-plugin that records `stop_processing`/`deactivate` call order (the test harness in `clap_host.rs:2184+` can assert this), plus a manual device-switch run with a third-party plugin that has an editor open.

### P1 — One callback drains an unbounded command burst, including many third-party `stop_processing` calls

- **Where:** `crates/daw-engine/src/graph.rs:1218` (`while let Ok(cmd) = self.cmd_rx.pop()`), `:1416` (CLAP queue), `:1504-1517` (`retire_clap_garbage` → `node.stop_processing()` per node); burst producer `crates/daw-ui/src/main.rs:795-858` (`sync_project_to_engine`).
- **Confidence:** Verified (code); Likely impact (dropout depends on plugin `stop_processing` cost — unmeasured).
- **Reachable path:** any project sync (load/new/undo/device restart) queues removals + ≤16 upserts + ≤16 routings + tempo/time-sig/loop/master commands + prepared sequence/audio swaps + CLAP detach/mount commands (`main.rs:799-858`, `engine_commands.rs:21-41` coalescing only collapses back-adjacent duplicates). At 16 tracks × (1 instrument + 4 FX) that is up to ~80 CLAP detachments. Commands flushed into the 512-slot ring between callbacks are all popped in the **first** command drain of the next callback, each detach running `refresh_instrument_notes` (`graph.rs:1431-1441`) and each retire calling the plugin's `stop_processing` synchronously (`clap_host.rs:1578-1580`). The same applies to `drain_midi_events` (`graph.rs:1149`, ≤512 events) and to mounts, whose cost is deferred to lazy `ensure_processing_started()` inside the first `process_block` (`clap_host.rs:1525-1532`).
- **Impact:** a single callback (10 ms at 512/48 kHz, 1.3 ms at 64 frames) absorbs dozens of third-party lifecycle calls plus swaps; user hears a click/gap/dropout exactly when switching projects/devices or undoing while playing. `stop_processing` is a CLAP audio-thread call, so it cannot simply move to the UI thread — but it must be budgeted.
- **Fix direction:** budget command draining per block (e.g. max N CLAP lifecycle ops and/or max total commands per callback, deferring the rest to a small fixed-size deferral queue in the engine, still drained in order); or spread sync bursts UI-side at a few commands per frame. Prove with a test plugin whose `stop_processing` counts calls per rendered block, asserting ≤ budget when a full 80-slot detach is queued, plus `assert_no_alloc` around the burst.

### P1 — Sequencer splits rendering at every note event; fixed costs and CLAP calls multiply per tiny chunk

- **Where:** `crates/daw-engine/src/sequencer.rs:438-491` (render until next event, fire event, repeat); costs land in `crates/daw-engine/src/graph.rs:569-583` (metronome render, `any_solo`, `latencies()` per chunk), per-track work `graph.rs:611-769`, CLAP `process_instrument_add`/`process_effect_in_place` `clap_host.rs:2087-2169`, and bypassed-plugin `flush_bypassed` → `params.flush_active` `clap_host.rs:1427-1442` (called once per chunk per bypassed node).
- **Confidence:** Likely — the mechanism is Verified by reading; severity at real event densities is Unmeasured (no benchmark/test with dense events exists).
- **Reachable path:** playback of dense MIDI (fast arpeggios, dense imported MIDI, glissandi, many simultaneous tracks): `process_block` emits a `render_chunk` for every inter-event gap, including 1-frame gaps. Each chunk re-runs metronome rendering, solo scan (16 slots), latency computation (16 slots × linear rack scans), return binding/fills, per-track synth/filter/CLAP calls with 1-frame slices, and — for bypassed plugins with a params extension — a full `flush_active` plugin call. Automation does not help: the 256-frame automation chunk cap (`graph.rs:1021-1025`) only *adds* splits.
- **Impact:** callback CPU grows with event density, not frame count; small device buffers (64–128 frames) with dense notes can overrun even though average load looks fine. Third-party plugins also commonly perform poorly on 1–16-frame calls.
- **Fix direction:** measure first (add a benchmark/test rendering a callback with an event every 1–8 frames across 16 tracks, with and without a test CLAP plugin, asserting wall-time budget via the existing `record_dsp_load` telemetry); then coalesce: only split chunks at event boundaries for tracks that have events, render other tracks in full-chunk spans, and/or cap splits by merging sub-`N`-frame gaps while keeping events sample-accurate via the CLAP event `time` field (already plumbed: `queue_note_on(sample_offset…)` is always called with offset 0 today).

### P2 — Legacy sequence swap and chase are quadratic on the audio thread

- **Where:** `crates/daw-engine/src/sequencer.rs:261-270` (`swap_sequence`: per active voice, linear scan of `new_sequence.events[next_idx..]`), `:576-591` (`chase_at` non-indexed branch: for each future NoteOff, reverse linear scan of all prior events).
- **Confidence:** Verified (code complexity); **app-unreachable today** — `grep` shows no UI sender of `Command::SwapSequence`/`SwapAudioClips` (UI uses `SwapPreparedSequence`/`SwapPreparedAudioClips`, `main.rs:719`, `media.rs:128`); reachable via the public `daw-engine` API and existing tests.
- **Reachable path:** library caller (or a future UI change) sends `Command::SwapSequence` → drained on RT thread → with V active voices (≤256) and E remaining events, O(V×E) comparisons in one callback; the resulting `notes_indexed=false` makes the next play/seek/loop-wrap `chase_at` O(E²/4) worst-case.
- **Impact:** multi-millisecond to tens-of-millisecond stall in a single callback on large projects — audible dropout for any embedder using the legacy command; also a trap for future maintainers.
- **Fix direction:** delete the legacy commands/paths, or make `swap_sequence` build/use `SequenceNoteIndex` like `swap_prepared_sequence` (`sequencer.rs:279-307`) and route legacy swaps through it. Prove with a test: 100k-event sequence swap completes within a small operation count (or simply assert the legacy variants are gone).

### P2 — Large fixed-size buffer fills execute inside single callbacks (seek/stop, FX bypass)

- **Where:** `crates/daw-engine/src/fx.rs:298-303` and `:319-325` (master `StereoDelay` fills both 2-second delay lines — up to ~192k+ samples/channel at 48 kHz, more at 192 kHz — on the block where the smoothed mix first decays below threshold after bypass); `crates/daw-engine/src/fx.rs:504-510` + `480-491` (master `StereoReverb::clear`, smaller); `crates/daw-engine/src/metronome.rs:95-97` (`clear_delay` fills `MAX_CHAIN_LATENCY*2+1` = 262,145 samples, `graph.rs:49,236`) called from RT command drains on every stop/seek (`graph.rs:1265-1273`).
- **Confidence:** Verified (code + sizes).
- **Reachable path:** disable master delay while playing → the fill lands in whichever block crosses the threshold; press Stop or seek → `reset_compensation` fills ~1 MiB of metronome delay line in the drain phase of that callback.
- **Impact:** one-off CPU/cache spikes of roughly 0.4–1 MiB of memset inside a deadline-driven callback; at 64-frame buffers (1.3 ms) this is a measurable fraction of budget and evicts hot delay-line cache lines. Not a correctness bug.
- **Fix direction:** spread clears over blocks (clear a bounded slice per block), or clear lazily by generation counter (treat contents as stale until rewritten — `CompensationDelay::reset` at `fx.rs:26-29` already does cursor-only reset; apply the same trick to the metronome line, which already has a primed/cursor discipline via `mix_into`). Prove with `assert_no_alloc` + a time-instrumented test is hard in unit tests; at minimum assert the clear no longer touches the whole buffer in one call.

### P2 — No real-time thread priority in the default build; heavy non-RT workers compete for cores

- **Where:** `crates/daw-ui/Cargo.toml:23-25` (`default = []`; `realtime`/`realtime-dbus` opt-in), `crates/daw-engine/Cargo.toml:11-13` (forwards to cpal features), `crates/daw-engine/src/host.rs:266-288` (stream built with no priority/thread configuration of its own).
- **Confidence:** Unknown (platform/backend dependent; needs a loaded-system listening test). Verified that nothing in-tree requests priority unless built with the features.
- **Reachable path:** default `cargo run -p daw-ui` on a busy machine while UI-triggered workers run: media decode thread (`media.rs:45`), track-render/clip-process threads (`track_render.rs:131`, `clip_process.rs:161`), recovery serialization thread (`project_files.rs:398`), CLAP scan threads + subprocesses (`plugin_worker.rs:35-79`, 20 ms poll loop), export subprocess (`plugin_worker.rs:130-186`). All are normal-priority and can saturate cores; the CPAL callback thread is only as prioritised as the backend default.
- **Impact:** dropouts under load (whole-project clones on undo still happen on the UI thread, decode/render/scan threads burn cores) despite the callback itself being allocation-free.
- **Fix direction:** decide per-platform policy (document/recommend `--features realtime` on Linux; check what cpal does by default on ALSA/PipeWire/WASAPI), and consider lowering worker thread priority or capping concurrency (single media loader thread already serialises decodes). Prove with a manual loaded-machine run (export + scan while playing back a dense project, watch `dsp_load`/overruns in Engine Diagnostics, `audio_settings.rs:242-246`).

### P2 — Several callback blocks have no `assert_no_alloc` coverage (test-gap lead)

- **Where:** coverage exists at `graph.rs:1879,2003,2375,2451,2505,2532,2551,2833,2995,3056,3135,3267`, `clap_host.rs:2829,2844,2908,2989`, `fx.rs:611`, `daw-plugins/lib.rs:220,262,299,312`. **Missing** for: `Metronome::render/mix_into` + count-in path (`metronome.rs:125-206`, `graph.rs:2159` test is not wrapped); `MonitorFeed::add_into` (`audio_input.rs:283-327`, test `graph.rs:2387` not wrapped); input `Capture::push` (`audio_input.rs:157-185`, only an ignored live-device test); `Compressor` kernel render (`daw-plugins/src/compressor.rs:79-97`, test at `lib.rs:373-395` not wrapped); built-in framework param-event/mono/`flush` paths (`framework.rs:430-497,572-576` — stereo instrument+effect through the host *is* covered at `clap_host.rs:2989`, param events are not); bypassed-plugin `flush_active` with a real params extension (test plugins in `clap_host.rs:2226-2230` register no `PluginParams`, so `clap_host.rs:1431-1438` is unexercised); volume/pan/param automation render (`graph.rs:2214,1761` tests not wrapped); a single callback larger than `MAX_BLOCK_FRAMES` through `AudioEngine` (all graph tests use ≤512–2048-frame buffers per call).
- **Confidence:** Verified (grep + reading the tests); the underlying blocks look allocation-free on inspection, so this is a regression-coverage gap, not a known allocation — hence P2 as a lead, per skill rules.
- **Reachable path:** any future edit to those blocks (e.g. someone "simplifying" `MonitorFeed` or the metronome) can reintroduce allocation on the callback with no test failure.
- **Impact:** silent RT regressions; the first symptom would be user-reported crackle.
- **Fix direction:** add the missing `assert_no_alloc` wrappers listed above (they mostly need the existing test scaffolding) and one oversize-block test (e.g. 20,000-frame single callback, stereo and mono, asserting chunking + finite output + no alloc). Prove by running the new tests (they pass today, by inspection) so regressions trip them.

### P2 — Overlapping audio clips per track have unbounded render cost, re-incurred per sub-chunk

- **Where:** `crates/daw-engine/src/graph.rs:1580-1718` (`render_track_audio_clips`: every overlapping clip is mixed per frame with Hermite interpolation, plus per-clip `tick_to_sample` conversions at `:1603-1639` on every visit); per-track clip counts are not capped at load (`crates/daw-core/src/model.rs:971,1119,1138` truncate tracks/effects/param-lanes only).
- **Confidence:** Unknown (cost is real but requires a pathological project: many clips stacked on the same track/ticks, e.g. from a hand-edited project file, clipboard paste, or import).
- **Reachable path:** project with N overlapping audio clips on one track → every render sub-chunk (see P1-3: sequencer splits multiply this) visits all N clips whose tick spans overlap the window and interpolates each per frame.
- **Impact:** linear-in-N CPU per frame on top of normal mixing; extreme stacks can overrun small buffers. Normal projects are unaffected.
- **Fix direction:** benchmark with N=100 stacked clips; if confirmed, cap or warn at load/paste, and hoist per-clip tick conversions out of the per-sub-chunk visit (cache clip sample spans in the prepared schedule the way `SequenceNoteIndex` caches note spans).

### P3 — `monotonic_ns()` is called 3× per callback and its one-time init contract is app-only

- **Where:** `crates/daw-engine/src/graph.rs:997,1113,1121`; init contract `crates/daw-core/src/command.rs:19-27` (`OnceLock<Instant>`), satisfied by the app at `crates/daw-ui/src/main.rs:146-147` before audio/MIDI threads start.
- **Confidence:** Verified. The app path is safe (UI thread initialises first); a library embedder whose first call is the callback (or export's first `render_interleaved_f32`) pays one-time `Instant::now()` + `OnceLock` synchronisation on that thread.
- **Impact:** negligible in the app (three vDSO clock reads per block); a footgun for embedders/tests. Not a dropout risk in practice.
- **Fix direction:** compute `started_ns` once and reuse for the telemetry timestamp (or drop the per-block load measurement to once per N blocks). Prove with the existing dsp-load test (`command.rs:722-735`) still passing.

### P3 — Telemetry seqlock reader spins without backoff; latency fields sit outside the seqlock

- **Where:** `crates/daw-core/src/command.rs:647-679` (UI reader `spin_loop` while writer generation is odd, no yield/backoff); peaks are swap-consumed *before* the seqlock read (`:626-646`, so a peak can be attributed to the adjacent snapshot — cosmetic); `publish_output_latency` stores are plain `Relaxed` outside the seqlock (`:604-607`) while readers pair them with seqlock-consistent playhead fields.
- **Confidence:** Verified (code). Writer is the RT thread; if it is preempted mid-publish, the UI thread burns a core spinning for that interval. On single-core systems this can delay the writer's rescheduling.
- **Impact:** wasted UI-thread CPU during contention; at most one-block-stale PDC value in recording-tick compensation (`recording.rs:922-934`). No torn reads/UB found — the seqlock pattern itself (Release fence + Release final increment, Acquire load + Acquire fence) is sound.
- **Fix direction:** bounded retry then yield (`std::thread::yield_now` is UI-side only, safe here), or return the previous snapshot on contention. Prove with a concurrent publish/read stress test asserting snapshot monotonicity.

### P3 — Built-in framework panics if a kernel ever declares >16 params; the guard test omits two plugins

- **Where:** `crates/daw-plugins/src/framework.rs:200-206` (unchecked `self.values[index]`), `:436-438` (`self.params[index]` per declared param), `:84` in `drums.rs:340` (`params[..PARAMS.len()]` copy); guard test `crates/daw-plugins/src/lib.rs:184-206` checks only Drums/FmKeys/Chorus/Compressor.
- **Confidence:** Verified latent. Current counts are safe (Drums 8, FmKeys 10, Chorus 6, Compressor 7, Reverb 5, Delay 5 — read directly), so unreachable today; a future kernel with 17+ params would panic inside the host's `process()` on the audio thread.
- **Impact:** future regression becomes a callback panic (dropped device) instead of a load-time error.
- **Fix direction:** extend the test loop to all six plugins (or iterate the factory) and add a `debug_assert`/const check that `INFO.params.len() <= MAX_PARAMS` at activation. Prove by the extended test passing now and failing if a param is added beyond the cap.

### P3 — Input-callback peak meter races UI reset (meter only)

- **Where:** `crates/daw-engine/src/audio_input.rs:181-184` (load-compare-store on `Relaxed`) vs `take_peak` swap at `:141-143`.
- **Confidence:** Verified. Single producer thread, so no lost-peak UB; worst case a taken peak is re-reported once or a new peak is masked for one read.
- **Impact:** input meter cosmetics only; recording path uses the ring buffer, not this atomic.
- **Fix direction:** use the same CAS-max loop as telemetry (`command.rs:684-706`) if it ever matters; otherwise leave.

## Checked and OK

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

## Leads / Unknowns (not findings without a device, a benchmark, or a hostile plugin)

- Real third-party plugins may allocate/lock inside `process()`/`flush_active`/`start_processing`/`stop_processing` — inherent to hosting, unmeasurable here; P1-1/P1-2 quantify where OverDAW concentrates those calls.
- A plugin panic inside CLAP `process()` crosses the C ABI (abort) — no in-tree guard; standard host limitation.
- `EventBuffer` growth: clack-common warns capacity is best-effort; a plugin-side flood of output events is discarded via `OutputEvents::void()` (`clap_host.rs:1504`), input events are host-generated and capped, but a param-event size ≈ `TransportEvent` worst case should be verified by counting allocations in a soak test (never observed).
- Plugin capability inspection allocates up to 64 ports × 8 channels × 8192-frame buffers per node at activation (`clap_host.rs:1616-1634,1194-1201`) — a hostile/buggy plugin could force ~16 MiB per node on the UI thread. Activation-time only.
- `Smoothed::next` (`daw-plugins/src/dsp.rs:126-132`) latches NaN forever if a foreign host sends a NaN param (OverDAW's own host clamps via `ParamSpec::clamp`, `framework.rs:94-100`); affects chorus/delay/reverb/keys in other DAWs.
- `midi_in.rs:164-168` UI drain of the 1024-slot record ring into a `Vec` is theoretically unbounded under a sustained MIDI flood (producer refills during drain); UI thread only.
- `EngineCommands`/`ClapCommands` UI-side pending queues (`engine_commands.rs:10,71`) are unbounded `VecDeque`s if the callback wedges; coalescing covers continuous controllers but not note/clap-node floods. UI thread only.
- Metronome `first_beat_at_or_after` loop (`metronome.rs:218-221`) termination relies on `tick_to_sample` advancing per beat — true at clamped BPMs/rates; not proven for absurd inputs.
- Single-core systems: seqlock spin (P3) + normal-priority callback (P2) interact worst; untested here.

## Not checked

- `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, full-workspace `cargo test` (only `-p daw-engine -p daw-plugins --lib` ran), `daw-ui`/`daw-core` test suites, `scripts/metrics.ps1`.
- Feature builds `jack`, `asio`, `pipewire`, `realtime`, `realtime-dbus` (none compiled; CI parity is subagent 09's lens).
- Any live audio device, listening test, device-switch test with a third-party CLAP plugin, dense-MIDI benchmark, or loaded-machine run (all findings needing those are labelled Likely/Unknown above).
- Checklists 2–9 beyond RT adjacency (timing math correctness, PDC amounts, recording file safety, persistence, UI focus/DPI, undo coverage) — skimmed only for RT-touching code paths.
- The three untracked root `DEEP_ANALYSIS-2026-12-08*.md` reports (different tree; deliberately not used as evidence).

## Test recommendations (per finding)

- **P1-1 (teardown):** test-plugin lifecycle-order test — mount, start processing, drop engine via the device-switch sequence, assert `stop_processing`→`deactivate`→`destroy` order and thread; manual device-switch with a strict third-party plugin + open editor.
- **P1-2 (drain budget):** `assert_no_alloc` + call-count test queuing 80 detachments; assert per-block lifecycle-call budget once implemented; soak project-switch while playing (Engine Diagnostics overruns counter stays 0).
- **P1-3 (sub-chunking):** dense-event render benchmark (event every 1/4/16 frames × 16 tracks, small buffers) recording `dsp_load`; add as a regression test with a generous time budget or operation counter.
- **P2 (legacy quadratic):** delete legacy paths or add a 100k-event swap operation-count test.
- **P2 (big fills):** unit-test that seek/stop/bypass no longer memsets whole delay lines in one call (spy on touched range or timing-free structural assert).
- **P2 (priority):** manual loaded-machine protocol (export+scan+decode while playing dense project; watch overruns) per platform; record results in this file's successor.
- **P2 (coverage gaps):** add the listed `assert_no_alloc` wrappers + >8192-frame callback test + bypassed-with-params flush test (test plugin needs a `PluginParams` impl) + input-callback simulation test feeding `Capture::push` synthetic buffers.
- **P2 (clip stacking):** renderer benchmark with 100 stacked clips; cap/warn only if it overruns.
- **P3 items:** telemetry concurrent stress test; framework param-count test extended to all six built-ins; oversize/edge sample-rate (8 kHz/192 kHz) kernel smoke tests through the host rack.
