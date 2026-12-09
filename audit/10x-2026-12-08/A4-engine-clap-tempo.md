# A4 — Engine: CLAP host + tempo render

- **Agent:** A4 of 10
- **Lane:** `crates/daw-engine/src/clap_host.rs`, `crates/daw-engine/src/tempo_clip.rs`, `crates/daw-engine/Cargo.toml`
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (branch `polish/m3-ui-followups`, tree `26dce23be41848a5195e1cf464aa091d9c9acbc4`)
- **Date:** 2026-12-08
- **Mode:** read-only; no build/test/cargo/git-write was run. Findings are static unless marked otherwise.

## 1. Files read

Repo files, full or stated range:

| File | Extent |
| --- | --- |
| `.opencode/skills/daw-deep-analysis/references/architecture-map.md` | full |
| `.opencode/skills/daw-deep-analysis/references/checklists.md` | full |
| `crates/daw-engine/Cargo.toml` | full |
| `crates/daw-engine/src/clap_host.rs` | **1–3028 (all)** |
| `crates/daw-engine/src/tempo_clip.rs` | **1–184 (all)** |
| `crates/daw-engine/src/audio_edit.rs` | 1–447 (all) |
| `crates/daw-engine/src/audio_file.rs` | 200–529 (cache / schedule / tempo hook) |
| `crates/daw-engine/src/graph.rs` | 1–2000, 3090–3287 (routing, PDC, automation, clip render, latency tests) |
| `crates/daw-engine/src/fx.rs` | 1–80 (`CompensationDelay`) |
| `crates/daw-engine/src/sequencer.rs` | 1–700 (event chunking, loop, chase, `tick_delayed_by`) |
| `crates/daw-engine/src/metronome.rs` | 1–120 (latency delay line) |
| `crates/daw-engine/src/export.rs` | 340–538 (plugin mount, PDC skip, tail) |
| `crates/daw-engine/src/lib.rs` | full |
| `crates/daw-core/src/tempo.rs` | 1–471 (all) |
| `crates/daw-core/src/time.rs` | 1–240 |
| `crates/daw-core/src/model.rs` | 340–470, 610–800, 1085–1155, 2050–2175 |
| `crates/daw-core/src/command.rs` | 60–235 |
| `crates/daw-core/src/shared.rs` | full |
| `crates/daw-ui/src/clap_sync.rs` | **1–308 (all)** |
| `crates/daw-ui/src/clap_ui.rs` | 420–768 |
| `crates/daw-ui/src/track_inspector.rs` | 635–674 |
| `crates/daw-ui/src/plugin_worker.rs` | **1–231 (all)** |
| `crates/daw-ui/src/media.rs` | **1–310 (all)** |
| `crates/daw-ui/src/engine_commands.rs` | 69–140 |
| `crates/daw-ui/src/main.rs` | 230–300, 610–729, 795–948, 1215–1334, 1870–1900, 2058–2078, 2460–2509, 2735–2800 |
| `crates/daw-ui/src/recording.rs` | 135–214, 230–510, 580–699, 855–984 |
| `crates/daw-ui/src/transport.rs` | 520–580 |

Dependency source read (to verify claims about the host/plugin boundary, not audited as project code):

- `clack-host-0.2.0/src/process.rs` (`AudioPorts::with_*`, `StartedPluginAudioProcessor::process` — direct `clap_plugin::process` FFI, no `catch_unwind`)
- `clack-host-0.2.0/src/plugin/instance.rs` (`start/stop_processing`, `PluginInstanceInner::drop`)
- `clack-host-0.2.0/src/plugin.rs` (`PluginInstance::drop` leak-avoidance)
- `clack-plugin-0.2.0/src/extensions/wrapper.rs`, `plugin/instance.rs` (`PluginWrapper::handle` wraps plugin callbacks in `catch_unwind`, returning `CLAP_PROCESS_ERROR`)
- `audio-stretch-0.1.0/src/stretch.rs` (`exact`/`output_seek` semantics used by `audio_edit.rs`)

## 2. Coverage

### Checklist 3 — CLAP hosting

**Latency/PDC (reported once, compensated once, master rack).**
Checked `activate_from_instance` (clap_host.rs:1156–1231), `ClapAudioNode::latency` (1258–1264), `ClapPluginRack::{effect_input_latency,track_latencies}` (1863–1883), `TrackMixer::{latencies,uncapped_latencies}` (graph.rs:245–283), `render_chunk` (graph.rs:651–761), `apply_automation` (graph.rs:390–451), export (export.rs:377–416), metronome alignment (graph.rs:1068–1074).

Verdict: **clean**. Per-track delay is `instrument + effects + (track_latency − instrument − effects) = track_latency` exactly once; return input is tapped after track compensation and delayed by `return_latency`; dry is aligned by `return_alignment(return_latency)`; automation is read at each stage's true latency (`0`, `effect_input_latency`, `track_latency`, `track_latency+return_latency`) and the test at graph.rs:1833 pins `[74, 0, 37, 111, 74]`. Total = `track+return`. `MAX_CHAIN_LATENCY = 131072` (graph.rs:49) caps each side independently; the clamp is reported via `latency_capped` and surfaced once in the UI (main.rs:1267–1278). Export skips `start_sample + output_latency` and appends `tail+output_latency`, so the written length is exactly `end−start+tail` (export.rs:389–415). There is **no master-bus CLAP rack** (only built-in, latency-free master delay/reverb), so no PDC source is missed there. PDC is not double-counted in recording: MIDI uses `heard_tick` (recording.rs:920–934) and the audio take's first-buffer alignment uses the same PDC-adjusted tick (recording.rs:594–603); `apply_record_offset` is only the interface-latency calibration. No finding.

**Tail.**
`PluginTail` is registered (clap_host.rs:457, 505, 643–647, 678) but `tail.get(...)` is never called anywhere in the workspace (grep: only these sites). `OverDawAudioProcessorHandler::tail_changed` (636–647) is written and never read. Export uses only `ExportConfig::tail_secs` (`Default 1.5`, clamped `0..=10`, export.rs:101, 286–291). → Finding P2-2.

**Param enumeration / clamping.**
`list_params` skips hidden params and reads value/range/text (clap_host.rs:1034–1075); `format_param_value` (1079–1090). The UI slider is constructed with `(min_value..=max_value)` (clap_ui.rs:643–651) and stepped params step by 1. Automation values are stored normalised `0..=1` and `ParamAutomation::value_at` clamps + denormalises to `[min,max]` and rounds stepped values (command.rs:90–98); `ParamLane::denormalize` clamps too (model.rs:752–769). So out-of-range values cannot reach the plugin from either path. The only gap is stale lane id/range after a plugin update (`Params::rescan` only clears the cache; lanes keep old `param_id`/`min`/`max`) → P3-3.

**State save / restore and param-cache invalidation.**
`save_state`/`load_state` (clap_host.rs:850–868, 1099–1112); `sync_clap_plugins_to_engine` reloads state only when blobs differ, falls back to the default state captured at load (`initial_state`), and clears `param_cache` on any successful state load and on `params.rescan` (clap_sync.rs:53–56, 224–241, 296–298). Undo/redo calls `snapshot_clap_states_into_project` before mutating and the resulting state load invalidates the cache; engine automation caches are also reset by `SwapPreparedSequence` (graph.rs:1384–1396). No stale-value bug found. The **cost** of the snapshot path is a finding (P2-3), and `params.clear` being a no-op is P3-3.

**Automation override.**
Param edits go `SetParam` → `queue_param_value` → `param_pending` (clap_host.rs:1271–1276, 1420–1425); every `SetParam` also `forget_sent_params` on the track (graph.rs:1455–1466), and `apply_automation` re-sends the lane value on the next 256-frame chunk. So a knob edit on a Read lane is applied for at most one chunk (~5.3 ms at 48 kHz) and then silently reverted; the lane is never switched to Off. This is a conscious design (comment at graph.rs:1464) but contradicts the checklist's "editing a param switches its lane Off" and makes knob editing of automated params impossible. → P3-4. The refresh-from-engine path does not stomp an in-progress drag (`param_gesture`, clap_ui.rs:506–525).

**Sidechain / multi-port routing.**
Only input/output port **0** is filled/drained: `in_bufs.first_mut()` (clap_host.rs:1489–1495), `out_bufs.first()` (1552–1564). Other input ports stay zeroed forever (audible sidechain is always silence); other output ports are zeroed and discarded; `AudioPortFlags::IS_MAIN` is never consulted (1616–1634), so a plugin whose main port is not index 0 plays silence on the wrong port. Any port with 1..=8 channels is accepted; a port outside that range, or >64 ports, fails the whole load ("Unsupported CLAP channel layout"). → P3-2.

**Scan / load failure isolation.**
Scan is subprocess-isolated per bundle with a 15 s timeout and an mtime-keyed blacklist (plugin_worker.rs:33, 202–219; worker entry at 81–128), so a crashing/hanging scanner only loses that bundle. Load failures are reported (`ClapHostError` + status, clap_sync.rs:282–303) and the project keeps its config so a retry is possible. GUI open failure is reported and leaves `gui_open == false` only on `create` failure (clap_host.rs:950–969), the editor is destroyed on `Drop` (695–700) and on plugin-close notification (990–1017). Gaps: no UI to clear the scan blacklist (a plugin that once timed out is invisible until its mtime changes) → P3-6; in-process load has no timeout → P2-5.

**Plugin panic / crash containment.**
A Rust panic inside a `clack-plugin`-built plugin (including `daw-plugins`, which are also loaded through `builtin:overdaw`) is caught by `clack-plugin`'s `PluginWrapper::handle` and returned to the host as `CLAP_PROCESS_ERROR`; the host then converts it to `Err` and `.ok()`s it away (clap_host.rs:1533–1545). So a panic does **not** abort the DAW, but it is silently degraded into a permanent dry passthrough / silent instrument (P2-1). A native (C/C++) plugin that segfaults still kills the process — unavoidable for in-process hosting; not counted as a defect, listed as an Unknown/limitation.

**GUI open failure.** Clean (see above); one cosmetic note: if `create` succeeds but `show` fails, `gui_open` stays true and the error is shown; the next toggle hides/destroys. Not a finding.

**RT-safety of host callbacks and plugin process.**
`HostLogImpl::log` only bumps an atomic (clap_host.rs:522–530); `request_flush`/`request_restart`/`request_callback`/`request_process` are atomic stores (509–519, 555–559); `HostTailImpl::changed` is a bool (643–647); no mutex, no allocation, no logging on the callback path. `process_block` only uses pre-allocated `in_bufs`/`out_bufs`/`EventBuffer`, and `AudioPorts::with_input_buffers` only grows to a capacity reserved at activation (verified in clack-host source, `resize_buffer_configs` grows only, `buffer_lists` capacity is `Σchannels + 1`). The `assert_no_alloc` test at clap_host.rs:2829–2850 runs under the crate-wide `#[global_allocator]` declared at graph.rs:1756–1758, so it is a real check in debug builds. One untested RT path: `flush_bypassed` → `params.flush_active` (1427–1442) is exercised only by a plugin with a params extension, and the test plugins have none. No allocation found in that path in clack-host. Clean.

**Held-note / event caps.**
`held_seq_notes: [Option<(u64,u8)>; 64]` (1139) with an early `return` when full (1304–1306) and a 256-event cap per node per block (42, 1301–1303, 1340–1352). Notes beyond 64 simultaneously held on one track are silently never sent; when the event buffer is full a note-off escalates to a full choke (1339–1342, 1398–1418) so no stuck notes. Param events share the 256 cap and are silently dropped when full (`push` result ignored, 1285–1290). → P3-1.

**Sample-accurate event offsets.**
`NoteSink::note_on/off` carry no offset; the sequencer splits the render at every event tick and renders the pre-event span before dispatching, so the event is consumed at offset 0 of a chunk that begins exactly at the event's sample (sequencer.rs:438–491). `queue_note_on/off` are only ever called with `sample_offset = 0` from `TrackMixer` (graph.rs:533–545). Verified with the tempo-change splitting in `Sequencer::process_block` (410–419). Clean.

**Plugin lifecycle threading.** Engine teardown drops `ClapAudioNode`s without `stop_processing`; the plugin is later deactivated from `PluginInstanceInner::drop` (clack-host), which calls `stop_processing` on whichever thread drops the instance (UI thread on device change/quit — main.rs:623–630). `LoadedClapPlugin::deactivate_node`'s documented UI-thread fallback (clap_host.rs:1582–1596) has the same effect. CLAP requires `stop_processing` on the audio thread. → P3-5.

### Tempo clip / loop render path

**Source-window vs arranged-duration semantics.** `TempoClipRender::new` (tempo_clip.rs:20–70) computes everything at the **source** sample rate (`rate = source.sample_rate`, 28): `start/end = tempo.tick_to_sample(tick, source_rate)`, `source_start = offset_secs*rate`, `source_frames = duration_secs*rate`. That makes the "no stretch needed" test (`input == output`, 61–63) unit-consistent across mismatched file/engine rates — I initially suspected a source-rate/engine-rate mix-up here and it is **not** a bug. `duration_secs` is the fixed source window (model.rs:385–389), independent of the arranged beat length, so a tempo edit changes only the target frame counts, not the source window. Trimming a follow clip rescales `duration_secs` proportionally (model.rs:403–412), which preserves the speed and crops the window (verified by the ratio algebra), so trim = crop.

**Loop-cycle phase.** Tempo render is position-independent (`matches` at 72–77 compares only clip id, source Arc, `source_start`, `spans`), so a clip moved in the timeline reuses its render; the engine maps the clip's ticks through the current map and loops by `next_loop_segment`. No phase bug in this file. The graph's 2 ms loop-edge de-click dip is `graph.rs`'s lane and is not counted here.

**Split offsets / numeric check.** For 4 beats at 120 BPM → 2 s (96 000 frames @48k) with a tempo point at tick 1920 → 60 BPM: `start=0`, `end=3 s=144 000`, source 96 000; the change at 48 000 gives `fraction = 1920/3840 = 0.5`, `source_boundary = 48 000`, spans `[(48 000, 48 000), (48 000, 96 000)]`, total output 144 000. Correct; the in-repo 1 kHz test pins `[(1_000, 1_000), (1_000, 2_000)]` (tempo_clip.rs:176). The split loop cannot spin at a change exactly on `start` because `next_change_sample` is strictly after the sample (`boundary.round() <= sample` in `change_index_at_sample`, tempo.rs:220–252), and `sample_to_tick` returns the change tick at a rounded boundary (tempo.rs:182–194). Skips of `source_boundary == 0` or `>= source_frames` fall through to a single remaining span, still summing to `end−start`. No off-by-one found.

**Tempo-change cache correctness.** `matches` includes source identity, offset and all frame counts; two different tempo maps that produce the same span pairs produce identical audio (the render only depends on those fields), so cache reuse is sound. Stale buffers are used only in the `decode == false` (UI) path while a re-render is in flight and are replaced as soon as the reply lands (audio_file.rs:476–485). Failed renders are cached as `Err` and never retried (P3-7). One real gap: each tempo segment is stretched by an independent `AudioStretch` instance with no crossfade at the seam (P3-8, ear-verify).

**Resampling endpoints.** `process_audio_window` clamps source ranges to the buffer, treats out-of-range as silence, sanitises non-finite samples, and applies `MAX_CLIP_FRAMES`/`MAX_WAVEFORM_FRAMES` checks before allocation (audio_edit.rs:64–133); the padded short-window path scales both lengths by `padding_factor` so `exact` never fails for lack of pre-roll (135–171, verified against `audio-stretch`'s `output_seek_length = analysis_latency + playback_rate*synthesis_latency` and `input_frames ≥ 2*block` algebra). No OOB/panic path found.

**Tempo render scheduling.** UI never renders synchronously: `sync_audio_clips_to_engine` enqueues a `MediaUse::Tempo` job and uses the cached/stale buffer in the meantime (media.rs:111–131). Good. But a BPM drag calls `sync_audio_clips_to_engine` every frame AND keeps issuing a new full-clip render after every reply → P2-4.

## 3. Findings

### P2-1 — Plugin `start_processing`/`process` failure is silently converted into a permanent dry passthrough or silent instrument; never reported, including in exports

- **Where:** `crates/daw-engine/src/clap_host.rs:1525–1545` (`ensure_processing_started` failure sets `start_failed`; `processor.process(...).ok()` discards the error), `:1565–1574` (effect fallback copies input to output, instrument outputs silence), `:1132` (`start_failed`), `:77`/`:97–99` (`ClapHostError::StartProcessingFailed` is never constructed anywhere), `:491–495`/`:522–530` (`log_issue_count` counts plugin warnings/errors and is never read by any caller — verified by workspace-wide grep).
- **Confidence:** Verified for the code path; Likely for how often plugins hit it (any plugin returning `CLAP_PROCESS_ERROR`/failing `start_processing`).
- **Reachable path:** load any `.clap` → `sync_clap_plugins_to_engine` → `SetNode` → first audio callback → `ClapPluginRack::process_instrument_add`/`process_effect_in_place` → `ClapAudioNode::process_block`. `ensure_processing_started()` returns `Err` or `process()` returns `Err`, `status_ok = false`. A Rust panic in a `clack-plugin`-built plugin (including every built-in `daw-plugins` kernel, loaded via `builtin:overdaw`) is converted by `clack-plugin`'s `catch_unwind` into `CLAP_PROCESS_ERROR` and lands in exactly this branch.
- **Impact:** from that block on, an insert effect passes the unprocessed input through at unity; an instrument outputs silence. `latency()` still reports the plugin's latency so PDC stays aligned — the track simply sounds wrong. There is no status line, no error badge, no telemetry field, no retry, and no way for the user to know. Export takes the same node path (`poll_offline_plugins` only services restarts, export.rs:433–493) and produces a WAV with the track silently unprocessed/silent.
- **Numeric:** a plugin reporting 37 samples of latency that errors on its first block: the output remains time-aligned at +37 (compensation unchanged) but contains `out = in` for an effect, i.e. 0 % processing; a 4-bar render is 8 s of dry audio with no marker.
- **Fix direction:** surface a per-node failure flag (atomic in `ClapAudioNode` → `SharedTelemetry`/a UI event) and show it on the track/insert; on `start_failed` report `ClapHostError::StartProcessingFailed` and offer retry/restart; at minimum make `export` fail with `ExportError::Clap` when a mounted node's `status_ok` has been false (add a `failed_blocks` counter), so an export is never silently wrong. Also read `log_issue_count` in the inspector.

### P2-2 — CLAP `tail` is never read; export truncates plugin reverb/delay tails at the fixed `tail_secs` setting

- **Where:** `crates/daw-engine/src/clap_host.rs:457` (`tail: OnceLock<Option<PluginTail>>`), `:505` (queried), `:643–647` (`HostTailImpl::changed` sets an unread bool), `:678` (registered); no `PluginTail::get` call exists in the workspace. `crates/daw-engine/src/export.rs:101` (`tail_secs: 1.5`), `:286–291` (clamp 0..10), `:391` (`tail_frames + output_latency`).
- **Confidence:** Verified (grep across `crates/` finds no consumer of `PluginTail`).
- **Reachable path:** project with a reverb/delay CLAP insert → File > Export → `render_project_to_wav` → tail phase renders exactly `tail_secs`.
- **Impact:** exported audio is cut mid-decay. Default 1.5 s truncates anything longer; even the maximum 10 s truncates long ambient tails, and the UI gives no indication that a plugin's reported tail is ignored. Playback is unaffected (the stream keeps running after stop), so the defect is export-only — which is where it is least noticed and most damaging.
- **Numeric:** 4 bars at 120 BPM = 8 s; a reverb with a 4 s decay + default 1.5 s tail → the last 2.5 s of tail are dropped from the WAV.
- **Fix direction:** read `tail.get()` at mount/state change (and on `tail_changed`, which requires plumbing the flag out of the audio handler), keep `max(plugin_tail)` per project, and export `max(config.tail_secs, plugin_tail)` (plus a UI hint when the plugin tail is longer than the setting). Add an export test with a fake plugin exposing `PluginTail`.

### P2-3 — Every CLAP parameter move serialises the entire plugin state on the next UI frame, and a knob drag does it once per frame

- **Where:** `crates/daw-engine/src/clap_host.rs:1271–1276` (`queue_param_value` sets `param_pending`), `:1420–1425` (`acknowledge_params` sets `params_applied`), `:895–901` (`take_state_dirty` ORs it); `crates/daw-ui/src/clap_sync.rs:50–56` (per-frame `service_clap_instances`), `:116–119` (`state_dirty` → snapshot), `:122–152` (`snapshot_clap_states_into_project` → `LoadedClapPlugin::save_state`), `:146–152` (compare + `Arc` replace).
- **Confidence:** Verified code path; impact Likely (scales with plugin state size).
- **Reachable path:** open the CLAP editor window (clap_ui.rs:733–745 sends `SetParam` on every slider change) → audio thread applies the event and sets `params_applied` → next frame `drain_engine_queues` → `service_clap_instances` → `save_state()`.
- **Impact:** while dragging any CLAP knob, each UI frame performs a full plugin state serialisation into a fresh `Vec<u8>`, then a memcmp against the project blob. For a sampler/organ with a multi-megabyte state this is a multi-MB alloc + serialise per 16.7 ms frame, i.e. UI stalls and allocator churn on a path the user triggers constantly. The state blob also replaces the project blob each frame, so undo snapshots taken during the drag are larger than necessary.
- **Numeric:** a 2 MB plugin state at 60 fps = 120 MB/s serialised and ~60 × 2 MB allocations/s; a 16.7 ms frame budget is consumed by `save_state` alone.
- **Fix direction:** throttle the state snapshot (e.g. at most every 250 ms and once on drag end / editor close / save / undo), or have `acknowledge_params` expose a generation counter the UI debounces. The param value is already delivered as an event, so per-frame state saves are redundant for correctness. Add a test that a burst of `SetParam` results in at most one snapshot per throttle window.

### P2-4 — Dragging the project BPM with follow-tempo clips loops full-clip spectral stretches and swaps the whole audio schedule every frame

- **Where:** `crates/daw-ui/src/main.rs:1879–1883` (`previous_tempo.base_bpm() != project.transport.bpm` → `retime_audio_for_tempo` + `sync_tempo_to_engine` + `sync_audio_clips_to_engine` **per frame** while the BPM `DragValue` is dragged, transport.rs:528–544); `crates/daw-ui/src/media.rs:111–131` (per-clip `pending_tempo_render` + `SwapPreparedAudioClips` every call); `crates/daw-engine/src/audio_file.rs:294–304, 469–489` (`TempoClipRender::new` + request + stale-buffer fallback); `crates/daw-engine/src/tempo_clip.rs:20–70, 80–121` (per-segment `AudioStretch` over the whole window).
- **Confidence:** Verified call chain; impact Likely (depends on clip length / count).
- **Reachable path:** import a 1–5 minute audio file, enable Follow Tempo on the clip, then drag the transport BPM value.
- **Impact:** each frame re-requests a render for every follow-tempo clip; when a reply arrives, `pending_tempo` is cleared and the next frame requests again with the newer tempo, so the single `MediaLoader` thread renders the entire clip back-to-back for the duration of the drag. Meanwhile the engine plays the previous stretch against the new tempo map (`render_track_audio_clips` maps ticks with the new map while the buffer is the old stretch), so the material is mistimed/silent until the final render lands. The schedule is also rebuilt (`PreparedAudioClips::new`, HashMap + interval index) and swapped through the ring every frame.
- **Numeric:** 4-minute stereo 48 kHz clip = 11.52 M frames; a phase-vocoder stretch at ~20× real time is ~14 s of CPU per render. A 2 s BPM drag queues 2–4 such renders; the correct render can land 15–60 s after the drag ends, during which the clip plays the old stretch (wrong length) or silence.
- **Fix direction:** debounce tempo-driven re-renders (only request on drag end, or after 150–250 ms of no tempo change); keep the stale buffer but do not re-request per reply while a drag is active; and avoid `SwapPreparedAudioClips` when the schedule content is unchanged. Time-box the render (render in bounded chunks with cancellation) so a superseded request can abort.

### P2-5 — Plugin instantiation and state restore run synchronously on the UI thread with no timeout

- **Where:** `crates/daw-ui/src/clap_sync.rs:254–262` (`load_from_path` on the UI thread from `sync_clap_plugins_to_engine`), `:230–235` (`instance.load_state` on the UI thread), `:167–172` (called from project open / every model change); `crates/daw-engine/src/clap_host.rs:717–841` (`PluginEntry::load`, `PluginInstance::new`, `state.load`). Contrast `crates/daw-ui/src/plugin_worker.rs:33, 202–219` where scanning *does* have a 15 s subprocess timeout.
- **Confidence:** Verified (no timeout/cancellation anywhere in the load path); Likely that some real plugins hang (licence dialogs, slow sample mounts).
- **Reachable path:** File > Open a project that references an installed plugin whose `instantiate`/`state.load` blocks (or that shows a modal). The whole `logic` frame and thus the UI stop; the audio thread keeps playing the old project until the app is killed.
- **Impact:** the application appears frozen; there is no "loading plugin…" progress or cancel; force-quit loses unsaved changes (recovery snapshot is only written at UI cadence). Because the scan blacklist only covers the scan subprocess, an already-installed plugin that hangs on load is never blacklisted.
- **Fix direction:** instantiate plugins on a dedicated CLAP main thread with a watchdog + cancel (CLAP requires one consistent main thread, not necessarily the UI thread), or fall back to a modal dialog with a timeout and a "disable this plugin and continue" path that removes the slot from the in-memory project. At minimum, load plugins after the first frame with a visible spinner so the window does not look dead.

### P3-1 — Held-note (64) and event (256) caps silently drop notes/param events

- **Where:** `clap_host.rs:1139` (`held_seq_notes: [..; 64]`), `:1304–1306` (drop a note-on when all slots are held), `:42`, `:1301–1303`, `:1340–1352`, `:1285–1290` (`ParamValueEvent` push result ignored).
- **Confidence:** Verified.
- **Reachable path:** MIDI import/paste of a dense cluster (>64 notes overlapping at the playhead on one track) or a drum patch with long open mics; or automation on 8 lanes plus a chord in the same 256-frame chunk (unlikely because lanes are ≤8, so the cap is really only the 64 held notes).
- **Impact:** the 65th+ simultaneously held note on a track never reaches the plugin (its note-off is still sent, which plugins ignore for unknown ids). No status, no count. More than 256 events in one chunk silently drop the overflow (param edits or notes).
- **Fix direction:** size the held array from the project's actual concurrent-note maximum or report overflow via telemetry/status; return a bool from `queue_note_on` so `TrackMixer` can fall back or warn. Add a test with 65 overlapping notes.

### P3-2 — Multi-port plugins: only port 0 in/out, `IS_MAIN` ignored, sidechain always silent, extra outputs discarded

- **Where:** `clap_host.rs:1489–1495` (only `in_bufs[0]` filled; other ports remain zeroed for the lifetime of the node), `:1552–1564` (only `out_bufs[0]` channels 0/1 read), `:1608–1635` (`IS_MAIN` never inspected; >8 channels or >64 ports rejects the whole load with "Unsupported CLAP channel layout").
- **Confidence:** Verified.
- **Reachable path:** load a multi-out drum sampler (8 stereo outs), a vocoder with a sidechain input, or a plugin whose main port is not index 0.
- **Impact:** sidechain inputs are permanently silent; secondary outputs vanish; a surround/multi-channel plugin cannot be loaded at all even though its main stereo pair is usable; a plugin with `IS_MAIN` on a non-zero port plays the wrong pair (likely silence).
- **Fix direction:** select the `IS_MAIN` port for the track feed and the main output for the return; allow loading when the main port is 1–2 channels and ignore/zero the rest; document sidechain as unsupported (or route the previous track's output into port 1).

### P3-3 — `params.clear` is a no-op and `request_flush` is only honoured for bypassed nodes

- **Where:** `clap_host.rs:632` (`clear` empty), `:556–559` (`request_flush` sets a flag), `:1427–1442` (`take_flush_requested` only called from `flush_bypassed`).
- **Confidence:** Verified.
- **Reachable path:** a plugin calls `params->clear()` (common after a preset load) or `params->request_flush()` while active and not bypassed.
- **Impact:** the host keeps its cached value/lane and re-sends it, so the plugin's request to forget a value is defeated; the flush is deferred until the plugin is bypassed (possibly never). With the "lane wins" behaviour this can make a preset load appear not to apply to automated params.
- **Fix direction:** implement `clear` (drop the lane/cached value or switch the lane Off), and call `params.flush` at the next block whenever `flush_requested` is set, regardless of bypass.

### P3-4 — Editing a knob on a Read-automated CLAP parameter is reverted within one chunk with no "Off/Write" transition

- **Where:** `graph.rs:1455–1466` (every `SetParam` calls `forget_sent_params`), `:390–451` (the lane re-sends), `daw-core/src/model.rs:2109–2136` (only active lanes are compiled).
- **Confidence:** Verified.
- **Impact:** a user drags a parameter that has a Read lane; the audio follows the lane within ≤256 frames (~5.3 ms @48 kHz), the slider snaps back on the next 250 ms refresh, and nothing indicates why. The only workaround is to disable the lane, which the UI does not offer from the knob.
- **Fix direction:** on a manual param edit, switch that lane to Off (and optionally arm Write) instead of re-asserting it; or show a "lane is reading" badge and require an explicit override.

### P3-5 — Plugins are stopped/deactivated on the UI thread during engine teardown

- **Where:** `clap_host.rs:1582–1596` (`into_stopped` fallback), `:1092–1096` (`deactivate_node`), `daw-ui/src/main.rs:623–630` (`audio_host = None; channels = None; instances.clear()`), clack-host `PluginInstanceInner::drop` calling `deactivate_with` → `stop_processing`.
- **Confidence:** Verified (code + clack-host source).
- **Reachable path:** switch output device / sample rate / backend, or quit while a CLAP plugin is playing.
- **Impact:** CLAP specifies `stop_processing` as audio-thread-only; plugins that assert thread identity or touch thread-local audio state may misbehave or crash on device switch. Nodes retired through the normal garbage ring are stopped correctly on the audio thread, so this only affects the engine-drop path.
- **Fix direction:** on engine teardown, hand every mounted node back through the engine (drain `clap_garbage`) and call `stop_processing` before the engine is dropped, e.g. a final `AudioEngine::shutdown()` that stops the stream, stops nodes on the (now quiescent) audio thread, then hands them to the UI.

### P3-6 — Scan blacklist has no clear/rescan-all action; one timeout hides a plugin until its file mtime changes

- **Where:** `crates/daw-ui/src/plugin_worker.rs:196–213` (blacklist read, skip on mtime match, write back), no UI caller to delete it (grep: only this file mentions `clap-scan-failures`).
- **Confidence:** Verified.
- **Impact:** a plugin that legitimately took >15 s once (cold cache, slow network home, antivirus) never appears in the plugin list again, with no message explaining why; the only fix is to find and delete `data_dir/clap-scan-failures.json`.
- **Fix direction:** add "Rescan all / clear failures" to the plugin browser and show blacklisted bundles greyed with the failure time.

### P3-7 — A failed tempo render is cached forever; the clip silently disappears from playback

- **Where:** `crates/daw-engine/src/audio_file.rs:294–304` (`cached_tempo_audio` match gates a new request), `:316–323` (caches `Err`), `:469–489` (uses `Err` as a missing-media warning); `crates/daw-ui/src/media.rs:127` (`build_cached_schedule` warnings discarded).
- **Confidence:** Verified.
- **Reachable path:** a follow-tempo clip whose window exceeds `MAX_CLIP_FRAMES` (64 M frames ≈ 22 min @ 48 kHz; `TooManyFrames`), or a transient `AllocationFailed`/`StretchFailed`.
- **Impact:** the one-time status message (media.rs:184–190) is the only signal; afterwards the clip is absent from every schedule (silent) and `pending_tempo_render` never retries because the cached request "matches". Export reports it as missing media only if the user exports.
- **Fix direction:** do not cache terminal failures against the same request (or mark them retryable), retry on the next schedule build, and surface a per-clip missing-media badge.

### P3-8 — Follow-tempo clips are stretched per tempo segment by independent stretchers with no crossfade at the seam

- **Where:** `tempo_clip.rs:104–113` (one `process_audio_window` per span), `audio_edit.rs:135–170` (a fresh `AudioStretch::with_seed(1)` per call); a 1:1 segment is a plain copy (`audio_edit.rs:95–105`) while its neighbour is phase-vocoded.
- **Confidence:** Unknown/Likely — needs an ear check on a sustained tone across a tempo change.
- **Reachable path:** a follow-tempo clip that spans a tempo point where the tempo actually changes (the only case that produces >1 span).
- **Impact:** the two sides are independently analysed/flushed; the output may exhibit a phase/level discontinuity at the seam, and the seam is not sample-aligned to the tempo change in the *stretched* domain. Worst case is a click on a pad across a tempo change.
- **Fix direction:** render each clip with one stretcher and time-varying rate (or crossfade a few ms around each `output_offset` seam). Verification: render a 220 Hz sine across a 120→60 BPM change and inspect the seam for a discontinuity.

### P3-9 — Tempo render bookkeeping allocates per frame and the render cache is unbounded

- **Where:** `tempo_clip.rs:34–56` (`spans: Vec` per `new()`), `audio_file.rs:294–304` (`new()` called from `pending_tempo_render`, then again in `build_schedule_for`), `:289` (`tempo_audio: HashMap<u64, CachedTempoAudio>` retains a full stretched copy per follow-tempo clip, evicted only when the clip id leaves the project), `:377–395`.
- **Confidence:** Verified.
- **Impact:** 60 fps × N follow clips ⇒ 120 small Vec allocs/s and 2× tempo math per clip per frame while a clip is being dragged/edited; for long follow-tempo clips the cache holds both the decoded source and a full stretched copy (a 5-min stereo 48 kHz pair ≈ 115 MB each).
- **Fix direction:** cache the computed `spans`/request on the clip (or compare cheap fields first), and bound the render cache by total frames (e.g. LRU) rather than by clip lifetime.

### P3-10 — Bypassing a latency plugin changes total PDC instantly; seeks/stop reset all delay lines

- **Where:** `clap_host.rs:1258–1264` (`latency()` returns 0 when bypassed), `graph.rs:651–718` (compensation recomputed per block), `fx.rs:31–38` (`CompensationDelay` resets whenever the delay changes), `graph.rs:1265–1273` (`StopAndRewind`/`SeekTick` → `reset_compensation`).
- **Confidence:** Verified.
- **Impact:** toggling bypass on a plugin with meaningful latency makes the whole mix jump forward/back by that latency and blanks the delay lines; after every seek the output is silent for up to `track_latency+return_latency` while the lines prime (no pre-roll is rendered). With 37 samples (0.8 ms) this is inaudible; with a 4096-sample linear-phase EQ (85 ms) it is an audible gap/jump on every seek and bypass.
- **Fix direction:** keep a bypassed plugin's latency in the PDC total (the common DAW choice) or crossfade/short-prime the delay lines on change; render `total_latency` frames of pre-roll on seek and discard them so playback starts immediately.

### P3-11 — Test coverage gaps in this lane

- **Where:** `tempo_clip.rs:124–184` has 2 tests (constant tempo, one mid-clip change); `clap_host.rs:2608–3027` has scan, transport, GUI, rack render/allocation, effect order, builtins.
- **Missing (each with the regression it would catch):** multi-change spans + clip starting mid-segment (proportional split); `offset_secs` + `duration_secs` + source shorter than the window (silence padding); a sub-100 ms segment (`StretchFailed`); a source rate ≠ engine rate (unit consistency); `process()`/`start_processing()` failure (P2-1); a latency-change restart actually updating compensation (only static latency is tested); >2-channel/multi-port (P3-2); 65 held notes (P3-1); tail (P2-2); a `SetParam` burst → one snapshot (P2-3).
- **Fix direction:** add the above to the existing modules; reuse `clap_host::tests`' fake entry pattern for a latency-changing and a tail-reporting plugin.

## 4. Leads not yet traced (hypotheses — not findings)

- `clack-host`'s `PluginInstance::activate` is called with `min_frames_count: 1`; a plugin that requires a minimum block >1 would be activated with an impossible contract. No evidence any real plugin does this; no test.
- `HostParamsImplMainThread::rescan` flags are collapsed to one bool per instance (`take_params_rescan`, clap_host.rs:880–883), so the UI cannot distinguish "values changed" from "info changed" and always drops the whole cache. Correctness is fine; a per-flag rescan would avoid refetching ranges.
- `default_clap_search_paths()` is computed twice in `load_from_path` (739–751) and once per `pending_tempo_render` caller — cheap, but 2 file-system-independent Vec allocs per load. Not worth a finding.
- `ClapPluginRack::ensure_slot_mut` rejects a mount when all 16 slot ids are live (e.g. a mount racing a `Command::RemoveTrack` on the other ring). The UI removes its `mounted` record on failure but does not re-sync until the next model change, so the plugin could stay unmounted until an unrelated edit. Low probability; not traced to a concrete user repro.
- Export and live mount bypassed plugins differently (export skips them entirely, live mounts them bypassed). Latency is 0 in both, and output should match; the only divergence is a bypassed *instrument*, which falls back to the internal synth in both paths. Not traced further.
- `ClapAudioNode::process_block` clears `input_events` even when `status_ok == false`; a plugin that recovers after an error could miss a note-off and leave a voice ringing. Depends on the plugin recovering; not traced.

## 5. Unknowns needing a device, ear, or manual DAW run

- **P3-8 seam quality** at a tempo change inside a sustained follow-tempo clip (need to listen; the analysis above says `audio-stretch::exact` pre-rolls correctly, so it may be clean).
- **P2-5 hang likelihood**: which installed plugins block in `instantiate`/`state.load`. Needs a manual project-open test with a known slow/licence-dialog plugin.
- **P2-2 audible truncation**: verify with a long-tail reverb that the exported WAV ends before the decay (objective, but needs a render).
- **P2-1 frequency**: which plugins return `CLAP_PROCESS_ERROR` in normal use; the consequence is clear, the trigger rate is not.
- **P3-5 thread compliance**: whether any installed plugin actually asserts on the thread of `stop_processing` during device switch/quit.
- **Native plugin crash containment**: a segfaulting C/C++ `.clap` will kill the process; untestable in this lane.
- **P3-10 seek gap**: whether a 4096-sample lookahead plugin produces an audible gap on play-from-seek in practice (needs a plugin + ears).
- **PDC + recording**: I traced audio-take alignment as PDC-correct (recording.rs:594–603 + 920–934). Confirm with a loopback test that a click recorded on a track with a 100 ms-latency plugin lands on the grid. (If it does not, P2-1-class finding in recording.rs.)

## 6. Top 3 risks in this lane

1. **Silent plugin failure** (P2-1): a plugin that fails `start_processing`/`process` — including any panic in OverDAW's own built-in plugins — turns into a permanent unprocessed/silent track with no error, and exports the wrong audio. This is the highest-impact correctness hole because the user cannot see it.
2. **Per-frame whole-state snapshots on param edits** (P2-3): every CLAP knob drag serialises the plugin state each frame; with a large-state plugin this stalls the UI, and it is on a very common path.
3. **BPM drag × follow-tempo clips** (P2-4): the drag loops full-clip spectral stretches in a single background thread and swaps the whole schedule every frame, so tempo editing with long audio clips becomes CPU-bound and plays mistimed audio for seconds after the drag.

**Subsystem verdict:** the CLAP **realtime path and PDC math are sound** — pre-allocated buffers, atomics-only host callbacks, a genuine `assert_no_alloc` test, and a latencies-reported-once/compensated-once chain that is pinned by tests (37 samples, dry and wet on the same frame). The **tempo render math is correct** (units, splits, cache identity, resampling endpoints all verified), and the weak points are not in the DSP: they are in **failure visibility** (silent plugin errors, ignored plugin tail, unretried render failures), **main-thread work** (unbounded `save_state` per frame, untimed plugin load), and **tempo-drag scheduling**. No P0/P1 found; five P2s, all fixable without architectural change except the plugin-load timeout (needs a dedicated CLAP main thread).
