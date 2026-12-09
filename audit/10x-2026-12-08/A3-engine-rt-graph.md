# OverDAW Deep Analysis — A3: engine RT callback / graph / sequencer

- **Agent:** A3 (independent subagent, read-only)
- **Lane:** `crates/daw-engine/src/host.rs`, `graph.rs`, `sequencer.rs`, `lib.rs`, `Cargo.toml` — checklists 1 (RT callback), 3 (PDC/routing/freeze/sidechain), 9 (per-callback scaling/backpressure)
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` — “Review fixes: contain status pill width, viewport-based dialog scroll heights”, branch `polish/m3-ui-followups`. `git status` shows only untracked audit/skill files; the lane sources were not modified.
- **Date:** 2026-12-09
- **Commands run:** none that write. Read-only `git rev-parse`/`git status`; no cargo/rustc/clippy/fmt/build/test. All claims below are static, source-anchored; any “pass” claim from another agent’s run is not repeated as mine.
- **Method:** read the five lane files end-to-end (4,898 lines), then followed every callback callee and data flow into `fx.rs`, `metronome.rs`, `synth.rs`, `audio_input.rs`, `clap_host.rs`, `export.rs`, `daw-core` (`command.rs`, `tempo.rs`, `time.rs`, `intervals.rs`, `model.rs`), and the UI producers/consumers (`main.rs`, `engine_commands.rs`, `track_render.rs`, `media.rs`, `recording.rs`, `audio_settings.rs`, `transport.rs`). I also read the installed `clack-host 0.2.0` and `cpal 0.18.2` sources where the engine relies on their contracts. I formed my findings before briefly comparing the prior `audit/2026-12-08/01` report; every finding below is re-derived from source and cited independently.

## 1. Files read

Lane files, fully read (including tests):

1. `crates/daw-engine/src/host.rs` (288 lines)
2. `crates/daw-engine/src/graph.rs` (3,287 lines)
3. `crates/daw-engine/src/sequencer.rs` (1,278 lines)
4. `crates/daw-engine/src/lib.rs` (45 lines)
5. `crates/daw-engine/Cargo.toml` (31 lines)

Supporting files read (full or targeted; the exact sections used are cited in the findings):

- `crates/daw-engine/src/fx.rs` (1-130, 230-389, 440-559; remaining sections located via grep), `metronome.rs` (all 359), `audio_input.rs` (30-419), `synth.rs` (150-514), `clap_host.rs` (process/rack/latency/port/teardown sections, ~40-52, 1080-1592, 1594-1661, 1669-1748, 1820-2170; plus existing test scaffolding), `export.rs` (216-570), `midi_in.rs` (100-306)
- `crates/daw-core/src/command.rs` (20–818), `tempo.rs` (1–369), `time.rs` (170–371), `intervals.rs` (all 87), `model.rs` (385–1189, 2058–2147), `shared.rs` (all 116)
- `crates/daw-ui/src/engine_commands.rs` (all 212), `main.rs` (615–874, 1240–1299), `track_render.rs` (120–368), `media.rs` (99–131), `recording.rs` (470–549, 905–934), `audio_settings.rs` (60–254), `transport.rs` (108–215), `mixer.rs` (350–599)
- Root `Cargo.toml`, `crates/daw-ui/Cargo.toml`
- External (contract evidence): `~/.cargo/registry/.../clack-host-0.2.0/src/{plugin.rs,plugin/instance.rs,process.rs}`; `cpal-0.18.2/src/host/{alsa/mod.rs,wasapi/device.rs}`

## 2. Coverage — checklist questions worked

### 2.1 Callback call graph (verified from source)

```
CPAL output callback  host.rs:279-281  (language: engine.render_interleaved_with(data, channels, T::from_sample))
└─ AudioEngine::render_interleaved_with            graph.rs:991-1116
   ├─ monotonic_ns()                               graph.rs:997
   ├─ flush_garbage_overflow                        graph.rs:998 / 1519-1536   (32 slots, break on full)
   ├─ drain_commands                                graph.rs:999 / 1217-1413   (while-pop, ≤512 ring entries)
   │  ├─ mixer upsert/remove/routing, synth/filter/master param setters
   │  ├─ sequencer.swap_sequence / swap_prepared_sequence / swap_tempo_map
   │  └─ retire_garbage / retire_clap_garbage       graph.rs:1491-1517 → node.stop_processing() 1506
   ├─ drain_clap_commands                           graph.rs:1000 / 1415-1481  (while-pop, ≤512)
   │  ├─ swap_node / take_track                     clap_host.rs:1901-1942
   │  ├─ refresh_instrument_notes → chase_at        graph.rs:1483-1489
   │  ├─ SetBypassed → node.reset()                  clap_host.rs:1945-1954
   │  └─ SetMonitor Box swap + monitor garbage ring  graph.rs:1467-1475
   ├─ drain_midi_events                             graph.rs:1001 / 1147-1215  (≤512)
   ├─ mixer.reset_block_peaks                       graph.rs:1002
   └─ while remaining: chunk = min(remaining, 8192 or 256)   graph.rs:1021-1025
      ├─ apply_automation                           graph.rs:1029-1032 / 390-451
      ├─ metronome.begin_block                      graph.rs:1035
      ├─ count-in split loop → sequencer.process_block  graph.rs:1039-1056 / sequencer.rs:375-518
      │  └─ per inter-event gap: TrackMixer::render_chunk  graph.rs:569-774
      │     ├─ metronome.render                     graph.rs:583
      │     ├─ any_solo + latencies                 graph.rs:585-588
      │     ├─ bind/clear return inputs             graph.rs:591-607
      │     ├─ per in-use track (instruments then returns)
      │     │  ├─ synth.render_add + audio clips + monitor  graph.rs:661-680
      │     │  ├─ dry_compensation + CLAP instrument + filter + CLAP effects  graph.rs:682-706
      │     │  ├─ track_compensation                graph.rs:709-718
      │     │  ├─ per-sample fader/pan, send taps, peaks     graph.rs:734-768
      │     │  └─ (instrument tracks) return_alignment      graph.rs:755-760
      │     └─ monitor discard if unheard           graph.rs:771-773
      ├─ master_delay.process_block                 graph.rs:1058-1062
      ├─ master_reverb.process_block                graph.rs:1063-1067
      ├─ metronome.mix_into(total_latency)          graph.rs:1068-1074
      ├─ master gain smoothing + soft clip + interleave     graph.rs:1079-1104
      └─ sample_position / dsp load
   └─ publish_telemetry                             graph.rs:1118-1145
```

Adjacent threads: MIDI input (`midi_in.rs:246-273`, `try_lock` handoff only), input capture (`audio_input.rs:157-185`, rtrb producers), UI command producers (`engine_commands.rs`), UI telemetry/garbage consumers. None touch engine state except through `rtrb`/atomics.

### 2.2 Checklist 1 — allocation, locks, panics, unbounded work, formats, inversion

- **Allocations on the render path: clean.** The pre-test render code uses only slices, preallocated scratch (8192 f32 pairs: `graph.rs:232-233`, CLAP scratch `clap_host.rs:1842-1843`), fixed arrays, and moves. `vec!`/`Box::new` in the lane are construction-only (`TrackMixer::new` 216-241, `TrackChannel::new` 100-124, `create_empty` 891-949, `from_project_with_audio` 861-862); the only heap traffic during render is moving `Box`es/`Vec`s into the garbage ring (no allocation), and `std::mem::forget` on overflow (deliberate leak, 1499-1500/1514-1515). No `format!`/`to_string`/`println!` under the callback. `monotonic_ns` is a `OnceLock<Instant>` initialized by the app at `main.rs:147`, then a vDSO read.
- **Locks/blocking: clean in my lane.** No `Mutex`/`RwLock`/channel waits/file IO in `graph.rs`, `sequencer.rs`, `host.rs`; UI↔engine uses `rtrb` (512-entry rings, `graph.rs:897-902`). Telemetry is atomics (`daw-core/src/command.rs:474-680`). MIDI handoff uses `try_lock` only on the MIDI thread. The remaining blocking risk is third-party CLAP `process()`/`stop_processing()` inside the callback — plugin-controlled, inherent (leads).
- **Panics: no reachable panic found in the lane.** No `unwrap`/`expect` in production code in `host.rs`, `graph.rs`, `sequencer.rs` (grep hits are tests; the only `expect` near the path is `clap_host.rs:1919,1922`, provably `Some`). I traced every index/arithmetic site: `output[frame_offset*channels..]` is bounded by `total_frames = len/channels` (1009,1076-1077); `scratch[..chunk]` ≤8192 (1027,1033); `CompensationDelay` cursor ∈[0,delay) (fx.rs:31-49); `hermite_at` uses `get()` (graph.rs:1725-1737); clip env subtraction is guarded by `s < clip_end` (1644-1695); sequencer slices are bounded by `remaining`/`seg_frames` (sequencer.rs:402-517); `next_change_sample` returns a boundary *strictly after* the sample (daw-core/tempo.rs:223-233), so `boundary - seg_start` is ≥1 (sequencer.rs:410-419); `next_loop_segment` never returns 0 frames while remaining>0 (daw-core/time.rs:324-371); `clamp_playhead_below_loop_end` subtracts 1 only from a validated `end>start` (sequencer.rs:534-538); MIDI pitch is clamped before the 128-entry table (graph.rs:1151-1175). Float→int casts saturate.
- **Unbounded work:** the render itself is bounded by fixed caps (16 tracks, 4 returns, 4 effects/track, 16 voices/track, 8 param lanes, 256 CLAP events/node, 64 held notes/node, 16+16 garbage overflow slots). The real scaling costs found are the event-split multiplier (P2-6), the sync burst (P2-7), the library-only legacy paths (P3-3), and per-track overlapping clips (lead). `drain_commands`/`drain_clap_commands` are capped by the 512-entry ring but drain the whole ring in one callback.
- **Format assumptions:** any callback size is chunked at `MAX_BLOCK_FRAMES=8192` (`graph.rs:26,1025-1027`) and CLAP nodes clamp to their activation `max_frames` (8192; `clap_host.rs:1464-1467`). Mono is down-mixed at the output (`graph.rs:1095-1096`); >2 channels are zero-filled (1100-1102). Every handled sample format is mapped (`host.rs:187-246`). There is no mid-stream rate change: the engine is constructed at the device rate and a device switch recreates it (`host.rs:217`, `main.rs:615-689`); `Sequencer/Synth/Filter::set_sample_rate` exist but have no callers.
- **Panic/format gaps:** the device default config is used as-is, so a mono default config stays mono even if stereo is supported (P3-6); a hardware callback length not divisible by `channels` drops the remainder (cosmetic; CPAL always delivers whole frames).
- **Priority inversion:** no in-tree RT priority request in the default build (P2-4); UI workers (decode/render/scan) are normal priority; the CPAL stream drop is a UI-thread join (safe for the callback, relevant to P1-1); telemetry seqlock reading spins on the UI thread (P3, not RT).

### 2.3 Checklist 3 — PDC, routing, freeze, sidechain

- **PDC math within the cap is correct and tested.** Chain latencies: `uncapped_latencies` takes the max instrument+effect chain over non-return tracks and the max effect chain over returns (`graph.rs:261-277`). Per track: dry is delayed by instrument latency (`graph.rs:682-686`), effects run, then `track_compensation = track_latency - (instrument+effects)` (709-718); sends are tapped after that, and the dry path is delayed by `return_latency` (`return_alignment`, 755-760). Returns apply `return_compensation = return_latency - effect_latency` (709-713). Total output latency = track+return (280-283), and the metronome is delayed by exactly that (1068-1074). The tests assert dry+wet land on the same frame (`graph.rs:3077-3156`), cross-track alignment (`3202-3286`), and per-stage automation delays (1761-1836). Master rack has no CLAP nodes (only zero-latency built-in delay/reverb), so no additional PDC term.
- **Routing gains/pans verified:** equal-power pan (`graph.rs:168-179`), clamped volume/pan (1539-1553), 10 ms gain/send smoothing (`compute_gain_smooth_coeff` 1570-1573, per-sample 734-754), mute/solo gate (`target_gains` 158-180), returns solo-safe (`any_solo` excludes returns 301-305), sends are post-fader and post-mute (734-754), and muted return = silent. Tests assert post-fader sends/solo-safe returns (`2437-2476`) and mute/solo isolation (`1897-1965`).
- **Freeze is consistent:** the freeze render is produced by `export_tracks_to_wav`, which explicitly includes the track's inserts, faders, pan, automation (`export.rs:216-221,233-247`); frozen playback bypasses synth/filter/CLAP and uses `(gate,gate)` unity gain (`graph.rs:165-167,663-706`), so fader/pan are not applied twice. Bounce sets the new track volume to `sqrt(2)` to cancel the equal-power center law (`track_render.rs:238-240`). PDC treats frozen tracks as zero-latency sources, and the frozen file is a song-start-aligned render, so alignment is right.
- **Sidechain / groups:** not implemented anywhere (`grep` over `crates/` finds no sidechain; `TrackKind` is Instrument/Return only, no group type). No claim to verify; aux input ports are nonetheless silently zero-filled (P1-2).
- **Interesting gap:** a seek/stop resets the engine’s compensation delays but not plugin-internal latency state, and an effective-latency change re-primes the engine’s delays under the mix (P2-2/P2-3). Capped chains are not compensated and the warning direction is wrong (P2-1).

### 2.4 Checklist 9 — per-callback cost and back-pressure

- **Fixed cost:** ~16 “empty” tracks still run per-sample gain/peak loops and per-track filter calls; automation forces 256-frame chunks (5.33 ms at 48 kHz) so master FX and all plugins are called 32× per 8192-frame block; with automation, metronome/master FX per-chunk setup repeats. This is bounded and small (verified by inspection; no benchmark).
- **Event-density cost:** the sequencer emits one `render_chunk` per inter-event gap; each pass re-runs the whole mixer and all CLAP nodes (P2-6). Numeric example in the finding.
- **Command queue:** rings are 512 (`graph.rs:30`); `EngineCommands`/`ClapCommands` keep a UI-side `VecDeque` and coalesce only the back entry (engine_commands.rs:21-41,100-120); one callback drains the entire ring. A project-sync burst can enqueue ~120 commands, up to ~80 third-party `stop_processing` calls (P2-7). If the engine stops entirely, the UI-side `pending` queues grow without bound (P3-5).
- **Tests/CI map:** `host.rs` has no tests at all; `graph.rs` has strong PDC/graph tests; `assert_no_alloc` exists at graph.rs:1879,2003,2375,2451,2505,2532,2551,2833,2995,3056,3135,3267 and clap_host.rs:2829,2844,2908,2989, fx.rs:611, but the production “prepared” swap paths and the oversized-callback/count-in/monitor/metronome paths are not covered (P3-4). CI runs default features only (repo `.github`), so `realtime`/`jack`/`asio`/`pipewire` are never compiled (P2-4 related). No dense-MIDI benchmark exists.

### 2.5 Explicitly clean areas

- The main callback path is allocation-free, lock-free and log-free by inspection; scratch/state is preallocated at construction. (The covered `assert_no_alloc` paths pass in the repo’s tests per the test code; I did not run them.)
- No reachable panic/index overflow in `host.rs`/`graph.rs`/`sequencer.rs` render code that I could construct from valid or sanitized project state.
- Block-size chunking, sample-format dispatch, mono downmix, and fixed-cap enforcement are correct.
- Routing gain/pan/mute/solo/send/return math and PDC alignment (within the cap) are correct and covered by graph tests.
- Count-in splicing (exact frame where playback starts), loop-wrap release/chase, tempo-boundary splitting, and seek resync are correct (sequencer tests 715-1277).
- Metronome/freeze/bounce PDC alignment is correct; freeze playback does not double-apply fader/pan.
- Tempo lookups are binary searches; prepared sequence/audio snapshots use immutable interval/HashMap indexes with no per-block allocation.

## 3. Findings (P0 → P3)

**No P0 was found in this lane.** Severity guide used: P0 = data loss/crash/RT violation; P1 = wrong audio/timing or lost edits; P2 = perf cliff/confusing UX/untested risky area; P3 = polish/tech debt. All “Where” line numbers refer to tree `9dbdb8e`.

### P1-1 — Engine teardown / device switch destroys started CLAP nodes without stopping processing on the audio thread

- **Where:** `crates/daw-engine/src/host.rs:138-145` (`AudioHost` owns the `cpal::Stream`, whose callback closure owns the `AudioEngine`); `crates/daw-ui/src/main.rs:615-631` (`audio_host = None`, then `clap.mounted.clear()/instances.clear()`); `crates/daw-engine/src/graph.rs:184-200` (`ClapPluginRack` is a mixer field, no `Drop`); `crates/daw-engine/src/clap_host.rs:1116-1130` (`ClapAudioNode` owns a `PluginAudioProcessor`, no `Drop`); contrast the correct stop path `clap_host.rs:1577-1591` (`into_stopped`) and `clap_sync.rs:16-43`/`clap_host.rs:1092-1096` (`deactivate_node`). Contract evidence: installed `clack-host-0.2.0` `plugin/instance.rs:159-183` calls `stop_processing` if `is_started`, and `plugin/instance.rs:232-254` invokes `deactivate_with` from `PluginInstanceInner::drop`; `plugin.rs:392-403` deliberately leaks the inner instance when the Arc is not sole-owned.
- **Confidence:** **Verified** for the missing stop/deactivate sequence and for clack’s main-thread `stop_processing` fallback; **Unknown** whether a specific third-party plugin crashes/asserts (needs a strict plugin + a device-switch run).
- **Reachable path:** Audio & MIDI Settings → change Input/Output device, Reconnect, or quit the app with any CLAP plugin mounted (`audio_settings.rs:81-98`, `main.rs:615-631`). `AudioHost` drop joins/stops the CPAL worker and then drops the `AudioEngine` **on the UI thread**; the rack’s `StartedPluginAudioProcessor` is dropped without `stop_processing`. Later, `LoadedClapPlugin`/`PluginInstance` are dropped on the UI thread; clack sees `is_started == true` and calls the plugin’s `stop_processing` from the main thread (CLAP’s audio-thread callback), then deactivates. Nodes that were explicitly detached earlier are retired correctly through the garbage ring (`graph.rs:1491-1517`); only still-mounted nodes are affected.
- **Impact:** plugin-dependent crash/hang, a plugin state/GUI left wedged, or leaked plugin instances/file handles on every device switch or exit; built-ins likely tolerate it, so manual testing with built-ins can look clean. A crash here loses unsaved edits.
- **Fix direction:** before `audio_host = None`, enqueue `ClapTrackCommand::SetNode{role, node: None}` for every mounted `(track, role)`, pump empty `render_interleaved_f32(&mut [], 2)` calls until `clap_garbage_rx` has returned them, and `deactivate_node` each on the UI thread; only then drop the stream/instances. Add a test plugin that records `(thread, call)` for `stop_processing`/`deactivate` and assert all stops happen on the audio callback and deactivates on UI; add a device-switch manual run with a third-party editor open. (Cross-lane: `clap_host.rs` is another agent’s primary file, but the drop path is owned by `host.rs`.)

### P1-2 — CLAP channel layout mishandled: only the first input port and first output port are used; mono collapses stereo

- **Where:** `crates/daw-engine/src/clap_host.rs:1489-1498` (fills only `self.in_bufs.first_mut()`, zipping `[in_l, in_r]` into that one port’s channels); `1552-1564` (reads only `self.out_bufs.first()`; if it has one channel, duplicates it to both outputs); `1594-1661`/`1608-1637` (`inspect_plugin_capabilities` accepts any 1–8-channel port layout, collects per-port counts, never validates “one stereo port” or maps channels across ports).
- **Confidence:** **Verified** by construction (code + clack `AudioPorts::with_*_buffers` semantics); **Unknown** how many installed third-party plugins use mono or multi-mono-port layouts. Built-in plugins use a stereo port, so the default app is unaffected.
- **Reachable path:** mount a third-party CLAP effect/instrument whose main audio is a mono port, or stereo exposed as two 1-channel ports (a valid CLAP audio-ports layout; the host accepts it). `TrackMixer` always processes stereo (`graph.rs:687-705`). For a mono effect: the plugin gets L on its only input channel, and its single output is copied to both L and R (`clap_host.rs:1553-1558`) — the right input is lost and the right output becomes L’. For two mono ports: port 0 gets L, port 1 is never written (stays zero); the output of port 0 is duplicated to L/R. For a compressor with a sidechain input port, the second port is permanently silence (same root cause).
- **Impact:** wrong audio with no warning: stereo material becomes mono/left-only, mono effects collapse the image, sidechain processing never ducks. This is the worst failure mode for a host and is invisible in meters (the output is finite and plausible).
- **Fix direction:** build an explicit channel map at activation: flatten main input ports to L/R (accept one 2-channel port, or two 1-channel ports), flatten main output ports to L/R, and fill/read all channels of the mapped ports; treat auxiliary/sidechain ports explicitly (route silence or a configured source). Alternatively, reject layouts that are not exactly “one main input port with 2 channels + one main output port with 2 channels” with a clear mount-time error. Add test plugins with 1ch, 2×1ch, 1×2ch, and 4ch main ports and assert L/R content. (Cross-lane: `clap_host.rs` primary owner is another agent; this is on my callback path.)

### P2-1 — PDC cap (>131,072 samples) silently makes the long chain play *late*, and the user warning says the opposite

- **Where:** `crates/daw-engine/src/graph.rs:49` (`MAX_CHAIN_LATENCY = MAX_PLUGIN_LATENCY * 2`), `:245-259` (`latencies()` clamps; `uncapped_latencies` detects), `:709-718` (compensation is `saturating_sub`, so an over-long chain gets 0 compensation), `:1139-1144` (telemetry reports the clamped value and a `capped` flag); `main.rs:1267-1278` warns “that track plays early”. `MAX_PLUGIN_LATENCY = 65_536` (`clap_host.rs:45`), so a legal chain of instrument + 4 effects can be up to 327,680 samples.
- **Confidence:** **Verified** math/code; impact is **Likely** audible, occurrence **Unknown** (needs a project with >131,072 samples of total latency on one track; e.g., several linear-phase/lookahead plugins).
- **Reachable path:** mount plugins whose summed latency exceeds 131,072 on one track (or return). Example: three plugins at 60,000 samples = 180,000; the chain is clamped to 131,072. That track’s output arrives 180,000 samples after its input, while every other track is padded to 131,072 and the metronome to 131,072+return. The over-long track is therefore **48,928 samples late** (1.019 s at 48 kHz), not early; telemetry/`output_latency_frames` and export use 131,072 only (`export.rs:383-404`), so an export silently misaligns that track by 48,928 samples. The warning direction is exactly backwards.
- **Impact:** audible multi-second/phase-wrong timing for latency-heavy chains; a wrong single-shot warning; export/bounce/freeze of such a project is misaligned and cannot be detected by the existing `LatencyChanged` check.
- **Fix direction:** either make the cap cover the worst legal chain (`MAX_PLUGIN_LATENCY * (1 + MAX_TRACK_EFFECTS)`), or refuse the mount/bus routing that would exceed the cap with a clear error, or report the track as “cannot compensate — will play late by N ms” and refuse export while capped. Fix the message (“late”, not “early”). Add a test with the existing long-latency test plugin (graph.rs:3159-3200) that asserts per-track lateness and export behavior, and correct the comment at graph.rs:247-248.

### P2-2 — Seek/stop resets engine compensation but not plug-in internal latency, producing a pre-seek ghost and staggered silence

- **Where:** `crates/daw-engine/src/graph.rs:1265-1273` (`Command::StopAndRewind`/`SeekTick` call `mixer.reset_compensation()`), `:328-335` (`reset_compensation` resets the three `CompensationDelay`s and the metronome delay), `fx.rs:26-49` (reset = cursor/primed, outputs zeros until primed); no `ClapPluginRack` reset/reset command exists (`clap_host.rs:1826-2170`; `ClapTrackCommand` 1714-1742 has no Reset). `sequencer.rs:219-225` only releases sequencer voices.
- **Confidence:** **Verified** mechanism; **Likely** audible for tracks with non-trivial latency (needs a listen; exact ghost duration equals the plugin latency).
- **Reachable path:** while playing with a latency plugin mounted (e.g., 2,048 samples = 42.7 ms at 48 kHz), click the ruler/seek or hit Stop then Play. On `SeekTick`, the plugin’s internal delay line still holds the last 2,048 samples of the **old** playhead position; the engine resets `track_compensation` for other tracks (they output zeros until primed) and clears the metronome delay. The first ~42.7 ms after the seek is therefore the old location’s audio from the latency track (a ghost), with the compensated tracks silent/staggered; then the new location arrives. With a 65,536-sample plugin the ghost is 1.365 s.
- **Impact:** wrong audio after every seek/undo-with-seek when latency plugins are mounted: a burst of the old position followed by a partial dropout; loop wraps are unaffected (continuous material), so this is specific to discontinuous jumps.
- **Fix direction:** on seek (not necessarily stop, where tails are wanted), send a new `ClapTrackCommand::ResetAll`/per-node reset that calls `ClapAudioNode::reset()` on the audio thread before the first post-seek block, in the same drain as `reset_compensation`; or pre-roll the engine by `total_latency` at the target and discard the pre-roll (preserves tails and avoids the ghost). Add a latency test plugin that emits an impulse; seek across it and assert no sample from before the seek appears after `output_latency`.

### P2-3 — Mounting a latency plugin (or increasing latency) re-primes compensation to a nonzero delay, dropping the rest of the mix for the new latency length

- **Where:** `crates/daw-engine/src/graph.rs:328-335`/`1418-1454` (mount/replace/restart change the rack latencies; nothing primes the new lengths), `fx.rs:31-49` (`delay != frames` → `reset()` → for a nonzero delay, zeros until `primed`; a change to 0 returns immediately), `graph.rs:245-283` recomputes the max on the next block.
- **Confidence:** **Verified** mechanism; **Likely** audible; duration is exactly the new max latency (needs a listen/measure).
- **Reachable path:** while playing, mount a latency plugin, un-bypass one, or let a plugin restart after its latency increases (`clap_host.rs:885-893`). Example: with track A’s plugin increasing the global `track_latency` from 0 to 2,048, every other track’s `track_compensation` changes to 2,048 and its delay line resets, emitting zeros for 2,048 samples (42.7 ms) while track A’s own plugin output is also still in its internal latency, so the mix is effectively silent for ~42.7 ms. Mounting a 65,536-sample linear-phase EQ yields ~1.365 s of silence. **Bypassing** a latency plugin is the opposite case: the others’ compensation changes to 0 (no silence), but the formerly delayed tracks jump forward by the old latency and the bypassed plugin’s internal delay still emits a ghost (P2-2), so it is a discontinuity rather than a dropout. There is no crossfade in either direction.
- **Impact:** audible hole on a routine add/un-bypass while playing; a jump/ghost on bypass; longer chains make both worse. Combined with P2-2 it makes latency-heavy sessions feel broken around edits.
- **Fix direction:** ramp the compensation length instead of resetting (keep old and new delay taps and crossfade over a few ms), or keep a fixed worst-case delay line and move only the read pointer with a short ramp; at minimum add a short dry crossfade around the re-prime. Prove with a test that renders across a mount/un-bypass and asserts the output never has more than a bounded (e.g., 2 ms) discontinuity, plus a manual add/bypass-while-playing listen.

### P2-4 — Default build never asks for real-time thread priority

- **Where:** `crates/daw-engine/Cargo.toml:7-13` (`realtime`, `realtime-dbus` forward to cpal but are not default), `crates/daw-ui/Cargo.toml:19-25` (`default = []`), `crates/daw-engine/src/host.rs:266-288` (stream built with no priority/thread configuration of its own). Contract evidence: `cpal-0.18.2/src/host/alsa/mod.rs:973-981` promotes the worker only under `#[cfg(feature = "realtime")]`; without it the ALSA callback thread runs at normal priority.
- **Confidence:** **Verified** that nothing in-tree requests priority unless built with the features; **Unknown** the actual dropout rate (platform/backend/load dependent; needs a loaded-machine run).
- **Reachable path:** `cargo run -p daw-ui` (default features) on Linux/ALSA (the CI/default configuration), then trigger UI-thread workers (clip render/bounce `track_render.rs:131`, media decode `media.rs:45`, recovery serialize, CLAP scan) or run a dense project. The CPAL callback competes at normal priority; cpal’s xrun recovery (`alsa/mod.rs:948-954`) only reports the xrun to `error_count`.
- **Impact:** dropouts/clicks under load that are invisible to the allocation/lock audit and easy to misattribute to the engine; the Engine Diagnostics `overruns` counter will rise.
- **Fix direction:** enable cpal `realtime` (and `realtime-dbus` for RTKit) by default on Linux, or call `audio_thread_priority`/platform equivalent explicitly for the stream thread; document the choice per platform. Prove with a loaded-machine run (export/scan while playing dense MIDI) watching `dsp_load`/`overruns` (`audio_settings.rs:242-246`), and a CI build that compiles the feature set (`cargo check -p daw-engine --features realtime,realtime-dbus`).

### P2-5 — A lost/erroring output stream is not detected; transport and telemetry go stale and the DAW looks “playing” but silent

- **Where:** `crates/daw-engine/src/host.rs:282-284` (error callback only increments `error_count`), `crates/daw-ui/src/audio_settings.rs:242-246` (count shown only inside the collapsed “Engine Diagnostics”), `crates/daw-ui/src/transport.rs:116-129` (`transport.playing` is overwritten from the last telemetry snapshot every frame), `main.rs:1252-1271` (UI reads telemetry unconditionally). Contract evidence: cpal ALSA returns from the output worker on `ErrorKind::DeviceNotAvailable` (`alsa/mod.rs:956-959`), so callbacks stop permanently.
- **Confidence:** **Likely** (code path verified; backend behavior from cpal source; needs an unplug/reconnect manual run on ALSA/WASAPI).
- **Reachable path:** play, then unplug the USB interface (or let the backend report device-not-available). Callbacks stop; `error_count` rises; the last published snapshot (playing=true) keeps being read by the UI, so the transport/meters freeze in the playing state. Pressing Space sends `SetPlayingAcknowledged` into a ring nobody drains; `requested_playing` never gets acknowledged, so the UI can appear stopped/playing inconsistently and no sound returns until the user finds Reconnect in settings.
- **Impact:** silent DAW with a frozen/stuck transport, no actionable message; a user may keep editing and wondering why there is no sound. Recording (input) may be unrelated but the monitoring feed is dead.
- **Fix direction:** in the UI frame service, track `latest_telemetry.published_at_ns`/`sample_position`; if they do not advance for >N× the buffer duration while `audio_host` is present, or `error_count` increases past a threshold, stop the transport locally, show a persistent “Audio device lost” banner with a Reconnect button, and log the backend error string (extend the callback to store the last `cpal::StreamError` in a shared slot rather than only a count). Add a host-level test with a fake stream/error sink if possible, plus a manual unplug/replug run.

### P2-6 — Sequencer splits at every event; each split re-runs the whole mixer and every CLAP `process()` for tiny frames

- **Where:** `crates/daw-engine/src/sequencer.rs:438-491` (render up to the next event sample, dispatch, repeat), landing in `graph.rs:569-583` (metronome render, `any_solo`, `latencies`, return binding per chunk) and `611-769` (per track synth/clips/filter/CLAP), `clap_host.rs:2087-2169` (one process call per node per chunk); `graph.rs:1021-1025` adds 256-frame splits when automation exists.
- **Confidence:** **Verified** mechanism; severity at real event densities is **Unmeasured** (no dense-MIDI benchmark/test exists).
- **Reachable path:** playback of dense/staggered MIDI (16 tracks with note onsets at different offsets in the same callback, fast arpeggios, imported MIDI). Numeric example: a 512-frame callback at 48 kHz (10.67 ms), 16 tracks each having one onset at a distinct sample → up to 17 `render_chunk` passes. Each pass scans 16 tracks and, with a CLAP instrument + 4 effects on each (80 nodes), makes up to 80 plugin `process()` calls: 1,360 calls per callback instead of 80. With 64-frame device buffers the same fixed per-chunk setup (metronome, solo/latency scans, return binding, per-track loops) is paid 8× more often per second, and plugins see 1–16-frame blocks, which many handle poorly.
- **Impact:** callback CPU grows with event density rather than frames; small buffers + dense MIDI can overrun while average-load telemetry looks moderate. This is a perf cliff, not a correctness bug.
- **Fix direction:** measure first with a test/benchmark that renders a 16-track chord/arpeggio and asserts `record_dsp_load` stays below budget with a test CLAP plugin. Then avoid full-mixer splits: batch note events with CLAP sample offsets (the `sample_offset` parameter already exists but is always 0, `clap_host.rs:1294-1332`), render instrument/effect tracks that have no event in the gap across the full chunk, and cache `any_solo`/latency/return binding once per callback rather than per sub-chunk.

### P2-7 — Project-sync bursts are drained in one callback, including up to ~80 third-party `stop_processing` calls

- **Where:** `crates/daw-engine/src/graph.rs:1217-1218` and `1415-1416` (drain the entire ring), `1491-1517` (retire → `stop_processing` per node), `1431-1441` (`refresh_instrument_notes` per instrument set); producer `crates/daw-ui/src/main.rs:795-858` (16 upserts + 16 routings + ~9 globals + sequence/audio swaps + CLAP detach/mount), whose CLAP part is rate-limited only by free ring slots (`crates/daw-ui/src/clap_sync.rs:194-199`). Ring sizes 512 (`graph.rs:30`).
- **Confidence:** **Verified** counts/sequence; impact **Likely** (plugin-dependent cost of `stop_processing`; needs a benchmark with a slow/real plugin).
- **Reachable path:** load a project, undo/redo, or switch devices while playing with many CLAP plugins. `sync_project_to_engine` enqueues up to ~120 non-CLAP commands; `sync_clap_plugins_to_engine` adds one command per mounted and desired slot (up to 160 at 16 tracks × 5 slots), and only defers if the 512-slot ring cannot fit `mounted.len()+desired.len()` — otherwise all of them fit and are drained in the first drain of one callback. Removals call `retire_clap_garbage` → the plugin’s `stop_processing` synchronously on the audio thread; instrument detaches also chase notes. All are popped in that one callback (10.7 ms at 512 frames, 1.33 ms at 64 frames).
- **Impact:** a click/gap/dropout exactly when loading/undoing/switching while playing, proportional to mounted plugin count and plugin lifecycle cost; on small buffers it can miss the deadline outright.
- **Fix direction:** budget the drains (e.g., max N commands and max K CLAP lifecycle ops per callback, leaving the rest in the ring), and prioritize transport/seek commands over bulk project sync; or spread the UI sync over several frames. Add a test plugin whose `stop_processing` counts per block and assert a full 80-slot sync never exceeds the budget, plus an `assert_no_alloc` around the burst.

### P3-1 — ~42 MB preallocated per engine instance (even for a 1-track project)

- **Where:** `graph.rs:106-108` (per channel: `dry_compensation` 65,536 frames + `track_compensation`/`return_alignment` 131,072 frames, each `[f32;2]`) × 16 channels (`graph.rs:218-220`), plus `metronome` delay 262,145 f32 (`graph.rs:236`, 1.0 MiB), returns 4×2×8192 f32, scratch. Numeric: 16 × (65,536+131,072+131,072) × 8 B = 41,943,040 B ≈ 40 MiB; total ≈ 42 MiB at 48 kHz (master delay adds ~0.77 MiB; at 192 kHz ~3.1 MiB).
- **Confidence:** **Verified** sizes/code; impact is memory footprint/startup/teardown cost, not RT safety.
- **Reachable path:** every `AudioHost::start` (device switch, Reconnect, export in-process) allocates this on the UI thread and drops it on the next switch; peak transiently doubles during a device change because the new engine is built while the old stream may still be alive until `audio_host = None` (the UI drops old first, so no double in practice, but export constructs a second engine).
- **Impact:** ~42 MB baseline + ~42 MB per export engine; not a correctness issue, but a large fixed cost for small projects and a noticeable UI-thread deallocation on device switch.
- **Fix direction:** size compensation buffers from the actual mounted chain at engine creation/mount (still preallocated, but the UI can pass `max_chain` from the project’s plugin configs), or allocate lazily per track on the UI thread when a plugin with latency is mounted (audio-thread swap of a prebuilt buffer). Prove with a memory metric/test that a 2-track project with no plugins stays under a few MB.

### P3-2 — Stop/seek performs a 1 MiB metronome delay-line fill inside the callback; scrubbing repeats it

- **Where:** `crates/daw-engine/src/graph.rs:328-335` (`reset_compensation` → `metronome.clear_delay()`), `metronome.rs:95-97` (`delay_line.fill(0.0)`), buffer length `MAX_CHAIN_LATENCY*2+1 = 262,145` f32 (`graph.rs:236`) ≈ 1.0 MiB; `graph.rs:1265-1273` calls it on every Stop and Seek.
- **Confidence:** **Verified** size/sequence; impact is a one-off cache/memset spike (~20–50 µs on typical memory bandwidth) per seek/stop, larger relative to a 64–128-frame callback budget.
- **Reachable path:** click/drag the ruler (each drag step sends `SeekTick`, `transport.rs:142-157`), press Stop, or stop-and-rewind during undo. Each event clears 1 MiB inside the drain phase.
- **Impact:** scrub/seek latency and possible xruns on small buffers; not a correctness bug.
- **Fix direction:** generation-counter the metronome delay (treat contents as stale until overwritten, like `CompensationDelay::reset`) or clear a bounded slice per block; add a test that reset no longer touches the whole buffer in one call.

### P3-3 — Legacy sequence/clip swap paths are quadratic on the audio thread (public API only today)

- **Where:** `sequencer.rs:255-276` (`swap_sequence`: per active voice, linear scan of `new_sequence.events[next_idx..]`), `:576-591` (`chase_at` non-indexed: for each future NoteOff, reverse scan of all prior events), `graph.rs:1699-1705` (Legacy clip schedule: every track filters all clips per chunk).
- **Confidence:** **Verified** complexity; **app-unreachable today** — grep shows the UI sends only `SwapPreparedSequence` (`main.rs:719`) and `SwapPreparedAudioClips` (`media.rs:128`); the legacy commands are used only by graph tests (1984, 2084, 2839) and library callers.
- **Reachable path:** an embedder (or a future UI change) sends `Command::SwapSequence`/`SwapAudioClips`; with V active voices and E remaining events the swap is O(V×E), and the following seek/play with `notes_indexed=false` is O(E²/4). 256 voices × 100k events is ~25.6M comparisons in one callback.
- **Impact:** multi-tens-of-ms audio-thread stall for library users; a trap for maintainers; not user-visible in the app today.
- **Fix direction:** delete the legacy commands/paths or route them through `PreparedSequence`/`PreparedAudioClips` (the prepared chase uses the interval/HashMap index and is O(log n + k)); add a test that a 100k-event swap completes in bounded operations or assert the legacy variants are gone.

### P3-4 — Test coverage misses the production “prepared” swap paths and several callback blocks

- **Where:** `assert_no_alloc` coverage exists at `graph.rs:1879,2003,2375,2451,2505,2532,2551,2833,2995,3056,3135,3267`, `clap_host.rs:2829,2844,2908,2989`, `fx.rs:611`, but the only swap tests under `assert_no_alloc` use `SwapSequence`/`SwapAudioClips` (graph.rs:1984,2084,2839) while production uses `SwapPreparedSequence`/`SwapPreparedAudioClips`; count-in (`graph.rs:2158-2211`), monitor (`2387-2434`), metronome enabled, and any single callback >8192 frames are not wrapped. `host.rs` has no tests at all.
- **Confidence:** **Verified** (grep/read); no allocation was found by inspection in the uncovered blocks, so this is a regression-coverage gap, not a known allocation.
- **Reachable path:** any future edit to `swap_prepared_sequence` (HashMap/Interval index), the prepared clip visitor, the count-in splice, or `MonitorFeed` can reintroduce an allocation/lock/panic on the callback with no test failure; a device delivering >8192 frames is untested in the engine.
- **Impact:** silent RT regressions; first symptom is user-reported crackle, and CI stays green.
- **Fix direction:** add `assert_no_alloc` tests for prepared sequence/clip swaps, count-in, monitor and an oversize (e.g. 20,000-frame) stereo+mono callback; add a host smoke test for format/config selection; add a dense-MIDI benchmark (P2-6). This is the cheapest way to keep the otherwise strong RT guarantees.

### P3-5 — UI-side command backlogs are unbounded when the engine stops draining

- **Where:** `crates/daw-ui/src/engine_commands.rs:21-41` (`VecDeque pending`, flush until full, no cap/backpressure signal) and `:100-120` (`ClapCommands` same, `rposition` scan per send). Rings are 512 (`graph.rs:30`); `send_command` (`main.rs:698-711`) never reports failure.
- **Confidence:** **Verified** code; reachability requires a stalled/absent engine (device loss P2-5, a hung plugin, or a long UI stall) while the user keeps editing.
- **Reachable path:** unplug the interface, then edit notes/automation; `SwapPreparedSequence`/`SwapPreparedAudioClips`/`SetParam` commands accumulate in `pending` (a prepared sequence can be many MB), with no limit and no user feedback.
- **Impact:** UI memory growth/OOM during an audio outage; coalescing only the back entry does not bound distinct command types.
- **Fix direction:** cap the backlog (e.g., 256 entries / a byte budget) and surface “engine not responding”; keep only the newest value per coalescible key (a small map) and drop stale bulk snapshots when the engine is known dead; never queue a full `PreparedSequence` behind an already-queued one.

### P3-6 — Host device selection edge cases: synthetic “Default Output” name, mono default config, no buffer-size choice

- **Where:** `host.rs:178-181` (`resolved_name` falls back to `"Default Output"` if `description()` fails), `main.rs:657` (UI stores that name and uses it on the next `start_audio_device`), `host.rs:157-176` (restart resolves strictly by that name); `host.rs:183-215` (the default config is accepted as-is; the format fallback only runs for unsupported sample formats, not for a mono default), `host.rs:266-288` (no `BufferSize` request).
- **Confidence:** **Verified** code; reachability of the name fallback is backend-specific (ALSA’s `description()` always returns `Ok` — `cpal/alsa/mod.rs:440-455`; WASAPI can fail — `cpal/wasapi/device.rs:412-415`), mono defaults are uncommon.
- **Reachable path:** on a backend/device where `description()` fails, start once (`start(None)`, resolves to a default device) → UI stores `"Default Output"` → next Reconnect/device change calls `start(Some("Default Output"))` → `DeviceNotFound` until the user manually selects “System default” again. On a device whose default config is mono, the app plays mono even if stereo is supported; users cannot choose a buffer size, so device latency is whatever CPAL/ALSA picks.
- **Impact:** confusing reconnect failure (recoverable but not obvious); silent mono playback; no control over monitoring/recording latency.
- **Fix direction:** store the selection as `(host, None)` for the default device or store the CPAL `DeviceId` rather than a display name; on restart, fall back to the default device if the named one is missing; prefer a stereo config when the default is mono; expose a buffer-size preference (validate against `SupportedBufferSize`) or document the fixed policy.

### P3-7 — Latent invariant guards: silent truncation/early-return if an unsanitized project or automation table reaches the engine

- **Where:** `graph.rs:864` (`tracks.iter().take(MAX_TRACKS)`), `:601-607`/`:624` (only the first `MAX_RETURNS` returns get input buffers; later returns are skipped), `:419-421` (`apply_automation` returns when the flattened param count exceeds 128), `:343-382` (`upsert_track` silently does nothing when all 16 slots are full).
- **Confidence:** **Verified** code; **unreachable today** because `Project::sanitized()` truncates tracks/returns/param lanes on load (`daw-core/model.rs:970-971,1138,1155-1184`) and the UI enforces the caps.
- **Reachable path:** a library caller constructs `Project` directly without `sanitized()`, or a future load path skips sanitize; a 17th track/5th return silently plays nothing, and a 129th param lane silently disables fader automation for later tracks (the `return` exits the whole function after clearing auto values).
- **Impact:** silent missing tracks/returns/automation with no diagnostic; a future regression would be hard to spot.
- **Fix direction:** enforce the caps in `from_project`/`upsert` with a telemetry/status error (or debug-assert), and make `apply_automation` `continue` past excess params instead of returning; add tests for an unsanitized project.

## 4. Leads not yet traced (hypotheses, not findings)

- **Third-party CLAP `process()`/`stop_processing()` may allocate, lock or block.** The host calls them directly on the audio thread (`clap_host.rs:1533-1544`, `1578-1580`); no in-tree guard exists. A hostile/buggy plugin can miss every deadline; this is inherent to hosting and needs a soak test with real plugins.
- **CLAP event buffer growth.** `EventBuffer` capacity 256 (`clap_host.rs:42,1227`) is documented by clack as best-effort; the host’s input events are capped, but a plugin-side flood/large event could cause an internal reallocation. Not observed.
- **Bypassed CLAP instruments leak held-note slots.** `queue_note_off` returns before clearing `held_seq_notes` when `bypassed` (`clap_host.rs:1335-1343`), and `set_bypassed` resets the node but not the host’s held-note table; after repeated bypass while notes are held, the 64-slot table can fill and `queue_note_on` refuses new notes (`1304-1306`). `release_source` on stop/seek clears it. Cross-lane (clap_host) but reachable from `TrackMixer::note_on/off` (`graph.rs:516-567`). Needs a test.
- **`start_failed` is latched silently.** If a plugin’s `start_processing` fails once, `process_instrument_add` returns false forever and the track can be silent (notes are routed exclusively to the CLAP node when `has_active_instrument`, `graph.rs:532-537`; `clap_host.rs:1525-1532`). Cross-lane.
- **Overlapping audio clips on one track are uncapped.** `render_track_audio_clips` mixes every overlapping clip per sample (`graph.rs:1580-1718`); a hand-edited project/paste with 100 stacked clips on one track multiplies cost. No load-time cap (`daw-core/model.rs` truncates tracks/effects/param lanes but not `audio_clips`/`clips`). Needs a pathological-project benchmark.
- **`CompensationDelay` re-priming on `drop_compensation`/latency changes** and the exact audible result of P2-2/P2-3 need an ear; the mechanism is certain.
- **`AudioHost`/backend hotplug beyond ALSA**: WASAPI/CoreAudio error semantics and device-name enumeration may differ from the ALSA source I read; the P2-5 behavior is verified for ALSA only.
- **UI sync load**: whether a whole-project `sync_project_to_engine` can be triggered per frame during a drag (and thus multiply P2-7) needs tracing in the UI lanes; I only verified the single-sync burst.

## 5. Unknowns needing a device, an ear, or a manual DAW run

- Audibility/duration of the seek ghost and latency-change dropouts (P2-2/P2-3), with a real lookahead/linear-phase plugin at 44.1/48/96 kHz.
- Whether any installed third-party CLAP plugin uses mono or multiple mono audio ports (P1-2); the built-ins do not.
- Whether a specific third-party plugin crashes/asserts when `stop_processing` is called from the UI thread (P1-1); built-ins likely pass.
- Actual thread priority and dropout rate on Linux/ALSA, Windows/WASAPI, macOS/CoreAudio, including xrun recovery (P2-4) and device unplug (P2-5).
- CPU headroom for dense MIDI and the 256-frame automation chunk (P2-6); no benchmark exists.
- Export/bounce/freeze alignment with capped latency (P2-1) and with plugin latency changes mid-render; needs a project with >131,072 samples of latency.
- Buffer-size defaults/round-trip latency per backend and the effect of the missing buffer-size preference (P3-6).
- `error_count` semantics on each backend (does an xrun count, does the stream recover?) and whether the UI’s Reconnect always succeeds after a name-based failure.

## 6. Top 3 risks and subsystem verdict

1. **P1-1 — CLAP lifecycle on teardown/device switch.** The only finding with crash/data-loss potential; every device switch or quit with a third-party plugin mounted violates the CLAP stop/deactivate thread contract (and can leak the instance). Fix before shipping multi-plugin sessions; it needs a test plugin and a manual device-switch run.
2. **P1-2 — wrong audio for valid mono/multi-port CLAP layouts.** Silent channel loss/sidechain silence is the worst failure mode for a host; the fix is a channel map at activation, or a clear rejection. Built-ins hide it, so a user with third-party plugins discovers it late.
3. **P2-6 + P2-7 — the callback’s per-event and per-sync cost multipliers.** The engine is allocation/lock clean, but the sequencer’s per-event full-mixer passes and the one-callback sync burst are the two places where a normal project can miss a deadline; both are measurable and fixable with batching/budgeting.

**Subsystem verdict:** the graph/sequencer/host render core is **healthy at the sample level** — allocation-free, lock-free, panic-free by inspection, with correct equal-power pan, post-fader sends, solo-safe returns, freeze unity, and PDC alignment within the cap, and good targeted tests. It is **at risk at the boundaries**: CLAP lifecycle/channel layouts (cross-lane), latency changes/seeks, lost streams, default thread priority, and the event-density/sync-burst cost multipliers. No P0 found in this lane.

---

### Appendix A — numeric reference used above

- 48 kHz: 256 frames = 5.33 ms; 512 = 10.67 ms; 8,192 = 170.7 ms; 1,024 = 21.3 ms.
- 65,536 samples = 1.365 s at 48 kHz; 131,072 = 2.731 s; 2,048 = 42.7 ms; 60,000 = 1.25 s; 48,928 = 1.019 s.
- Compensation memory: 16 × (65,536 + 131,072 + 131,072) × 8 B = 41,943,040 B ≈ 40 MiB; + metronome 262,145 × 4 = 1,048,580 B; + returns 4 × 2 × 8,192 × 4 = 262,144 B.
- Sequencer split example: 16 tracks × (1 instrument + 4 effects) = 80 nodes; 17 mixer passes → 1,360 `process()` calls per 512-frame callback vs 80.
- Sync burst: 16 upserts + 16 routings + ~9 globals + 1 sequence + 1 clip schedule + up to 160 CLAP slot commands (≤80 detaches, ≤80 mounts), all fitting in the 512-slot ring and drained in one `drain_commands`/`drain_clap_commands` pass; each detach calls third-party `stop_processing`.

### Appendix B — severity rationale

- P1: verified wrong-audio/crash-risk on a normal user action or a valid plugin layout (P1-1, P1-2).
- P2: verified mechanism with a perf/transient-audio/UX cliff, or a plugin-dependent wrong-audio case that needs a device/ear/plugin to confirm (P2-1…P2-7).
- P3: verified tech debt/polish, invariant-only guards, and coverage gaps (P3-1…P3-7); grouped because the mechanism is clear but the user impact is small or needs a pathological project.
