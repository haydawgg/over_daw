# OverDAW Deep Analysis 03 — CLAP Hosting, PDC, and Built-in Plugins

- **Mode / scope:** Independent adversarial lens 3 (checklist 3; checklist 6 where it touches kernels): `daw-engine/src/clap_host.rs`, `graph.rs` latency compensation, `fx.rs` `CompensationDelay`, `export.rs`; `daw-ui/src/clap_sync.rs`, `clap_ui.rs`, `plugin_worker.rs`, `track_render.rs`; `daw-plugins/src/{framework,lib,dsp,drums,keys,chorus,compressor,delay,reverb}.rs`; `overdaw-clap`; CLAP build/install scripts and manifests. Read-only: no source/config edit, no cargo, no destructive git.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"), branch `polish/m3-ui-followups`. Tracked tree clean; untracked are `.opencode/`, prior `DEEP_ANALYSIS-*.md`, and `audit/`. This file is the only write.
- **Commands run:** none — the brief forbids cargo and the parent owns gates. All claims are static-read claims; where a listen/device is required the finding says so. A prior/parallel gate of 215 passed + 1 ignored is quoted only as context, not re-verified here.
- **Metrics:** 60 `.rs` files / 47,419 lines: `daw-core` 10/6,209; `daw-engine` 14/13,019; `daw-plugins` 9/2,260; `daw-ui` 26/25,925; `overdaw-clap` 1/6. Six `Cargo.toml`s (root + five crates), root/plugin/CI/script/manifests read.

## Executive summary

The **steady-state PDC arithmetic is correct**: every plug-in latency is read once at activation, summed per chain, delayed once per track/return, and the master bus has no CLAP rack at all — only latency-free built-in delay/reverb. The compensation chain is covered by real numeric tests (37-sample cross-track, latent return, clamped chain, per-stage automation). The failures are all around the steady state: plug-in tails are never read, live third-party CLAP still runs bare on the audio callback, a latency change or seek resets every compensation line to silence, and plug-ins without CLAP state lose all edits without dirtying the project.

Top 3 risks: (1) exported/frozen reverb/delay tails are cut at the fixed user tail (default 1.5 s) while `PluginTail` is registered and ignored; (2) one native `.clap` can crash or freeze the DAW because load/process/GUI all run in-process; (3) mounting/bypassing/removing a latent plug-in or seeking with one blanks the mix for the new delay length — up to 1.365 s for a maximum-latency plug-in, 85 ms for a typical 4096-sample linear-phase EQ. The single most important next fix is the tail contract plus compensation priming, followed by failure isolation.

The built-in kernels are allocation-free and mostly finite/clamped, but the Delay ping-pong arithmetic is subtly wrong, the GM map silently drops 30+ keys, and non-finite/denormal/smoothing gaps remain in Chorus/Compressor/Drums/Reverb.

## Latency / PDC path trace (re-verified line by line)

### Where latency enters

- `ClapAudioNode::activate_from_instance` (`crates/daw-engine/src/clap_host.rs:1156-1231`) activates the instance, reads the CLAP `latency` extension once at `:1177-1184`, caches it in `latency_samples` (`:1215`), and rejects `> MAX_PLUGIN_LATENCY = 65_536` (`:45,1181-1184`). `legacy`/`reactivate` uses the same path (`:904-919`).
- `ClapAudioNode::latency()` (`:1258-1264`) returns `0` while bypassed, else the cached value. It is not re-read until a full `reactivate` (restart path; `clap_sync.rs:82-115`).
- Built-ins register **no** `PluginLatency` (`crates/daw-plugins/src/framework.rs:233-241`): Drums/FmKeys and all effects have no lookahead/oversampling and their dry path is sample-aligned, so 0 is correct. This tree has **no limiter, EQ, or oversampling plug-in**; prior findings about those in `f8258ab` are Obsolete here.
- There is **no master CLAP rack**: `Project` has no `master_effects` (grep of `daw-core`/`daw-ui`/`daw-engine` finds none); `master_delay`/`master_reverb` are built-in mix effects (`graph.rs:781-782,1058-1067`) with dry paths, so they contribute no PDC source.

### Where it is summed

- `ClapTrackSlot::effect_latency` sums all insert nodes (`clap_host.rs:1817-1823`).
- `effect_input_latency(track, n)` = instrument latency + every insert before `n` (`:1863-1874`).
- `track_latencies` returns `(instrument, effects)` (`:1876-1883`).
- `TrackMixer::latencies` takes `max(instrument+effects)` over non-frozen instrument tracks and `max(effects)` over returns, each clamped to `MAX_CHAIN_LATENCY = 2 × 65_536 = 131_072` (`crates/daw-engine/src/graph.rs:49,245-253`); `uncapped_latencies` is `:261-277`; `total_latency() = tracks + returns` (`:280-283`).
- Published via `publish_output_latency` (`:1141-1144`; `crates/daw-core/src/command.rs:604-606`) and consumed by recording `heard_tick` (`crates/daw-ui/src/recording.rs:920-934`, which subtracts `output_latency_frames` and `block_frames`).

### Where it is compensated, once per path

`TrackMixer::render_chunk` (`graph.rs:569-774`):

1. Dry synth/audio/monitor is delayed by `instrument_latency` with `dry_compensation` **before** the CLAP instrument is added (`:681-693`). This aligns the dry path with the instrument's own output delay.
2. Track filter + all CLAP inserts run in place (`:696-706`).
3. `track_compensation` delays by `track_latency − (instrument+effects)` on instrument tracks and `return_latency − effects` on returns (`:709-718`). Total per track = `track_latency`; per return = `track_latency + return_latency`.
4. Post-fader sends are tapped after step 3 (`:720-754`), so returns receive audio already aligned to `track_latency`.
5. Instrument-track dry is then delayed by `return_latency` with `return_alignment` (`:755-760`), so dry and wet coincide at `track_latency + return_latency`.
6. The metronome is delayed by the total (`metronome.mix_into`, `crates/daw-engine/src/metronome.rs:194-205`; call `graph.rs:1068-1074`; delay line `MAX_CHAIN_LATENCY*2+1`).

Automation reads each lane at its stage delay (`graph.rs:390-451`): instrument at 0; insert *n* behind earlier inserts (`:423-433`); return inserts behind `track_latency` (`:426-432`); track fader behind `track_latency` (`:405-409`); return fader behind `track_latency+return_latency`. `tick_delayed_by` wraps across the loop (`sequencer.rs:340-363`).

### Worked examples (48 kHz; existing tests pass)

- **Cross-track:** effect reports 37 samples on B; `track_latency=37`; B compensates 37; A compensates 0; impulse at frame 256 appears at 293 on both; `output_latency_frames()==37` (`graph.rs:3203-3286`).
- **Return:** effect 37 on the return; dry `return_alignment=37`, wet return compensation 0; dry+wet coincide at 293 (`graph.rs:3077-3156`).
- **Automation stages:** two 37-sample inserts + return insert give `[74,0,37,111,74]` for [track fader, insert1, insert2, return fader, return insert] (`graph.rs:1761-1836`).
- **Instrument + inserts + return:** instrument 37 + insert 37 + return 37: `track_latency=74`, `return_latency=37`, total 111; a track with no plug-ins is delayed 74+37=111; the instrument track is 37 (dry comp) + 37 (instrument) + 37 (insert) + 0 (track comp) + 37 (return align) = 111; the return is 74 (send) + 37 (effect) + 0 = 111. Export skips 111 and appends `tail+111`; written length is exactly `end-start+tail` (`export.rs:383-416,525-570`; verified arithmetically).
- **Clamp:** 4 × 60,000 = 240,000 > 131,072; that side is compensated only 131,072, plays early by 108,928 samples ≈ 2.27 s; telemetry warns once (`graph.rs:3159-3200`; `main.rs:1267-1278`).

### Verdict on "reported once, summed once, compensated once"

- **No double or zero compensation found in the steady state.** Instrument latency is included in both dry alignment and `track_latency`, but `track_compensation` subtracts the same `instrument+effects`, so each path ends at `track_latency` exactly once. Bypassed nodes report 0 and pass audio directly. Frozen tracks contribute 0 and carry no nodes. Returns are fed after track compensation and aligned to `return_latency` exactly once; dry tracks get `return_alignment` exactly once.
- **No master-bus CLAP PDC is missing** because no master CLAP rack exists in this tree. Built-in master delay/reverb are parallel wet adds with a dry path; they are not latency-compensated and do not need to be.
- **The defect is transition state, not arithmetic** — see P1-3.

## Tail / export-length trace

- `PluginTail` is queried and stored in `OverDawSharedHandler.tail` (`clap_host.rs:457,505`) and the host registers `HostTail` (`:678`). The audio-thread `HostTailImpl::changed` only sets a bool on `OverDawAudioProcessorHandler` (`:636-647`); **grep across the workspace finds no `tail.get(...)` and no reader of `tail_changed`**. This is dead plumbing.
- Built-ins register only audio ports, params, state, and (instruments) note ports — no `PluginTail` (`framework.rs:233-241`).
- Export length is **user `tail_secs` only**: default 1.5 s (`export.rs:95-104`), clamped 0–10 s (`:286-291`), rendered as `tail_frames + output_latency` after stop (`:391`). Live playback rings correctly because processing continues (`sequencer.rs:387-395`); export/freeze is where it is cut.
- Freeze/bounce inherits the 1.5 s default because `TrackRenderJob` uses `ExportConfig::default()` (`crates/daw-ui/src/track_render.rs:115-122`) and then derives the clip length from the rendered duration (`:193-218`). A 4-bar 120 BPM (8 s, 15,360 tick) track freezes to 9.5 s / 18,240 ticks (+0.75 bar); a later FullSong export includes that extra tail and then appends its own 1.5 s.
- Numeric tail loss for the stock reverb (`reverb.rs:16-29,134-135`): `feedback = size*0.28+0.7`; at default size 0.7, fb=0.896, longest comb 1617 samples @44.1k (36.7 ms), RT60 ≈ 2.31 s; a 1.5 s cut is ≈ −39 dB. At size 1.0, fb=0.980, RT60 ≈ 12.5 s; a 1.5 s cut is ≈ −7.2 dB (audible chop), and even the 10 s maximum cuts at ≈ −48 dB. Stock Delay at Time 375 ms / Feedback 0.35 has echoes past 1.5 s; at Time 2 s a note at the song end has its first echo entirely outside the default tail (`delay.rs:16-21,89-104`).
- `ExportRange::FullSong` bounds are musical content only (`export.rs:54-83`); the tail is added after. The written length is exact; the problem is what is omitted, not extra/missing frames.
- Master built-in reverb/delay are also cut by the same user tail; they have no `PluginTail` either. A 100 %-wet built-in return is the default "add return" workflow (`main.rs:755-773`; `clap_host.rs:274-294`), so this is the common case.

## Findings

### P1-1 — Plugin tail is collected, signalled, and never honoured; exports and freezes cut reverb/delay tails

- **Where:** `crates/daw-engine/src/clap_host.rs:457` (`tail: OnceLock<Option<PluginTail>>`), `:505` (queried), `:643-647` (`HostTailImpl::changed` writes an unread bool), `:678` (registered); no `PluginTail::get` anywhere (grep). `crates/daw-plugins/src/framework.rs:233-241` registers no `PluginTail`; `crates/daw-engine/src/export.rs:95-104` default 1.5 s, `:286-291` clamp 0–10 s, `:391` tail phase; `crates/daw-ui/src/track_render.rs:115-122,193-218` freeze/bounce length.
- **Confidence:** Verified for the missing read/registration and length arithmetic; **Likely** for the audible cut (needs a render/listen).
- **Reachable path:** New project → add return track (built-in Reverb/Delay at 100 % wet) or insert built-in Delay → File ▸ Export full song with defaults, or Freeze/Bounce a track with reverb. `render_to_wav` renders the song and then exactly `tail_secs + output_latency` (`export.rs:389-416`), so the decay past 1.5 s is not written.
- **Impact:** Exported WAVs and frozen renders end mid-decay; a 0 s tail with a 5 s reverb loses almost everything, and the UI gives no hint that a plug-in reported a longer tail. Bounce adds a 1.5 s silent tail into the arrangement; freeze redefines the song length by +0.75 bar at 120 BPM.
- **Fix direction:** Implement `PluginTail` for Reverb and Delay (reverb: `ceil(ln(0.001)/ln(fb) * comb_seconds)`; delay: `time * ln(0.001)/ln(feedback)` for feedback > 0, plus one delay time; cap at e.g. 30 s). Read it at activation/restart, keep per-project `max(plugin_tail)`, export `max(user_tail, plugin_tail)` with a UI note when the plugin wins, and use the same authority for freeze/bounce. For bounce, default to 0 tail or trim to source content; for freeze, do not let the tail extend `ExportRange::FullSong` bounds. Prove with a mock `PluginTail` returning 50,000 samples: export a click and assert non-zero output after the old 1.5 s point and exact final length; add a 100 %-wet stock reverb at Size 0.9/1.0 and assert the file end is below −60 dB, not −7 dB.

### P1-2 — Live third-party CLAP is loaded and processed in-process; one bad plug-in crashes or freezes the DAW

- **Where:** load: `crates/daw-ui/src/clap_sync.rs:254-262` (UI thread) → `crates/daw-engine/src/clap_host.rs:752` (`unsafe PluginEntry::load`), `:807-829` (`PluginInstance::new` + `activate` + latency read). Process: `crates/daw-engine/src/graph.rs:991-1001` (CPAL callback) → `graph.rs:2116-2123`/`:2158-2165` → `clap_host.rs:1525-1545` (`ensure_processing_started`/`processor.process` bare; only `Err` is `.ok()`-discarded). No `catch_unwind` in the workspace (grep). GUI open also runs on the UI thread (`clap_host.rs:950-969`).
- **Confidence:** Verified mechanism (code read and grep); occurrence is plugin-dependent (**Likely** for any buggy native .clap). A native segfault has P0 consequence but is a known in-process hosting limitation, so rated P1 as prior audit A3/P1-7.
- **Reachable path:** Install any `.clap` under `~/.clap` (scan only calls descriptor enumeration in a subprocess, `plugin_worker.rs:188-231`), mount it, play. A hang in `process()` blocks the CPAL callback forever; a segfault kills the process. A returned `start_processing`/`process` error sets `start_failed` (never reset) or falls through to dry passthrough / silent instrument (`clap_host.rs:1528-1531,1565-1574`), with no telemetry and no retry. `log_issue_count` (`:493-495`) has no caller.
- **Impact:** Loss of unsaved edits / frozen UI / dead audio from one plug-in. The good scan isolation (per-bundle subprocess + 15 s kill + mtime blacklist) creates false confidence: discovery faults are contained, use faults are not.
- **Fix direction:** Short term: wrap the Rust-visible calls in `catch_unwind(AssertUnwindSafe(..))` (or rely on clack-plugin's wrapper for built-ins), latch a per-node failure flag, surface it in the track/insert UI, and make export fail instead of silently rendering dry. Medium term: load-validation in the scan worker (instantiate + activate + one silent block), and out-of-process hosting for third-party plug-ins. Native segfaults cannot be made safe in-process; document that. Prove with a fixture that panics in `process`: DAW survives, node reports failure, export refuses; a fixture that hangs: scan/load path reports timeout rather than freezing the app.

### P1-3 — Any latency change or seek resets every compensation line to silence (no pre-roll)

- **Where:** `CompensationDelay::process` resets cursor/`primed` whenever `delay != frames` and emits zeros until primed (`crates/daw-engine/src/fx.rs:31-49`, esp. `:33-35,42`); `TrackMixer::reset_compensation` (`graph.rs:328-335`) is called on `StopAndRewind`/`SeekTick` (`:1265-1273`); mounting/removing/bypassing a node changes `latencies()` (`graph.rs:245-283`) with no priming/Crossfade (`drain_clap_commands` `:1415-1455`; `SetBypassed` `:1443-1453`; `clap_host.rs:1258-1264`). The `dry_compensation` (`:681-686`), `track_compensation` (`:709-718`) and `return_alignment` (`:755-760`) all share this class.
- **Confidence:** Verified code; audible duration **Likely** (needs a listen). With 37 samples it is 0.8 ms; with 4096 samples 85 ms; with 65,536 samples 1.365 s; with the 131,072 cap 2.73 s.
- **Reachable path:** While playing, add/bypass/remove a latent insert or instrument, or seek/stop then play with one mounted. `SetNode` is drained on the next callback; `latencies()` rises from 0 to L; every other track's `track_compensation` changes 0→L and resets; the new plugin's own output is also silent for its internal L. The whole mix loses L samples (not merely delayed): the first L samples of every track are discarded.
- **Impact:** An audible hole on a routine edit, and up to seconds of silence on play-after-seek with a high-latency plug-in. A bypass toggle can also make the mix jump forward/back by L. The UI only warns once if the chain *exceeds* the cap, not for this.
- **Fix direction:** On any latency change, pre-roll the new delay from audio already in flight (copy the tail of the old line / render L frames and discard before output), or crossfade old/new alignment over one block. On seek/play, render `total_latency` frames of pre-roll before exposing output (or prime from the audio before the seek point). Alternatively, keep a bypassed plug-in's latency in the PDC total to avoid the change on bypass. Prove with the 37-sample fixture: mount mid-render and assert no zero-run longer than one block on a non-plugin track; seek with 4096 and assert the first block matches the dry reference; add a bypass on/off case.

### P1-4 — Plug-ins without CLAP `state` lose every parameter edit and may not even dirty the project

- **Where:** `crates/daw-engine/src/clap_host.rs:850-856` returns `Ok(Vec::new())` when no `state` extension; `try_load_instance_state` silently returns `Ok(())` with no extension (`:1103-1106`). `ClapPluginConfig` stores only `state_blob` (`crates/daw-core/src/model.rs:453-467`). `snapshot_clap_states_into_project` writes a blob only when it differs (`crates/daw-ui/src/clap_sync.rs:122-165`, condition `:142-152`), so empty==empty never records anything. The editor sets `is_dirty = true` (`clap_ui.rs:733-745`), but the next service tick recomputes dirty from project bytes (`main.rs:870-878`) and flips it back because the project did not change.
- **Confidence:** Verified code; reachability **Likely** for any third-party plug-in that omits the optional CLAP `state` extension.
- **Reachable path:** Mount a stateless plug-in → move a parameter → close/reopen the project, restart the audio device, or restart the app. `sync_clap_plugins_to_engine` sees both blobs empty and skips (`clap_sync.rs:224-241`); the new instance starts at defaults. A close/New may not prompt because `is_dirty` is false.
- **Impact:** All knob/preset edits revert silently, and the normal "unsaved changes" guard does not protect them. Built-ins are unaffected (they implement state); this is a third-party compatibility hole.
- **Fix direction:** When `state` is unavailable, persist the enumerated `list_params()` values in `ClapPluginConfig` (new optional field), replay them after activation, and mark the project dirty when they change. Warn once at mount. Prove with a stateless mock: edit → reactivate → value retained (or warning asserted); clean project + edit → File ▸ New prompts.

### P2-1 — Auxiliary audio ports are silently fed silence and `IS_MAIN` is ignored

- **Where:** `inspect_plugin_capabilities` collects only channel counts per port and ignores `AudioPortFlags::IS_MAIN`, `port_type`, and `in_place_pair` (`crates/daw-engine/src/clap_host.rs:1608-1635`). Buffers are allocated for every port (`:1194-1204`), but `process_block` copies audio only into the first input port (`:1489-1495`) and reads only the first output port's channels 0/1 (`:1552-1564`); all other ports stay zeroed for the node's lifetime. No sidechain feature exists in the DAW (grep `sidechain` = 0 hits), but a third-party sidechain compressor/gate is accepted as a normal effect.
- **Confidence:** Verified by construction (zero-fill) and code read.
- **Reachable path:** Mount a sidechain compressor/gate with 2 input ports, a multi-out drum sampler, or a plug-in whose main output is not port 0. The loader accepts it; no warning.
- **Impact:** The sidechain hears permanent silence (never ducks), extra outputs vanish, and a non-port-0 main output can make the track silent/misrouted. This is silent wrong audio, the worst host failure mode. Rated P2 here because the DAW has no sidechain routing feature to satisfy; prior A3 rated the same code P1. At minimum it must warn/reject rather than misroute.
- **Fix direction:** Select the port flagged `IS_MAIN` for the track feed/output; route sidechain ports explicitly or reject/warn at load for >1 input port, >2 output channels, or main port != 0. Add a two-input-port test asserting the sidechain buffer receives audio or the load is rejected with a visible error.

### P2-2 — Editing a Read-automated parameter is reverted within one chunk; `params.clear`/`request_flush` are ignored

- **Where:** Manual edit path: `clap_ui.rs:727-746` sends `ClapTrackCommand::SetParam` and never touches the lane's `enabled`; engine `SetParam` calls `forget_sent_params` (`graph.rs:1455-1466`, comment "the lane wins again"), and the next automation pass re-sends the lane value (`:390-451`). No UI code sets `ParamLane.lane.enabled = false`. `HostParamsImplMainThread::clear` is a no-op (`clap_host.rs:632`); `request_flush` only sets an atomic (`:555-559`) and is consumed only in `flush_bypassed` (`:1427-1442`), so an active plug-in's flush request is never honoured.
- **Confidence:** Verified code; audible fight **Likely** when the lane has points.
- **Reachable path:** Add an automation lane for a CLAP parameter, play, drag the same parameter in Parameters…; the audio follows the lane within ≤256 frames (~5.3 ms at 48 kHz), the slider snaps back on the next 250 ms refresh, and nothing explains why. A plug-in that loads a preset and calls `params->clear()` keeps being re-sent the old lane.
- **Impact:** User edits of automated parameters are impossible without first finding and disabling the lane; preset/clear semantics are defeated. This is exactly the checklist's "editing a param switches its lane Off" failure.
- **Fix direction:** On a manual param edit, switch that lane Off (and optionally arm Write) or show a "Read is controlling this" badge with an explicit override. Implement `params.clear` by dropping the cached lane/value; call `params.flush` at the next block whenever requested, active or bypassed. Prove: lane with a point + drag → value stays at the edit and lane is Off; a clear/flush mock asserts one flush after request.

### P2-3 — Parameter rescan clears the editor cache but not automation lanes; stale IDs/ranges reach plug-ins

- **Where:** `service_clap_instances` only clears `param_cache` on rescan (`crates/daw-ui/src/clap_sync.rs:53-55`); `take_params_rescan` collapses all flags (`clap_host.rs:880-883`). Existing `ParamLane`s keep old `param_id`/`min`/`max`/`stepped` (`crates/daw-core/src/model.rs:739-760`); `apply_automation`/`ParamAutomation::value_at` use those stored ranges (`graph.rs:418-449`; `command.rs:90-98`). The host does not clamp queued `SetParam` values to a cached spec (`clap_host.rs:1270-1291`).
- **Confidence:** Verified code.
- **Reachable path:** Update/replace a plug-in whose parameter layout changes while a project with lanes is open; the `params.rescan` flags fire, the editor refreshes, but lanes continue to automate the old ID and map through the old range.
- **Impact:** Dead lanes (silent automation), out-of-spec values sent to third-party plug-ins, or wrong values after a range change. No UI signal.
- **Fix direction:** On rescan, re-enumerate and drop/remap lanes whose ID vanished or spec changed (mirror the chain-edit remap in `clap_ui.rs:404-447`), and clamp/host-validate queued values against the current spec (NaN → default). Prove with a mock plugin changing a param range across restart: lane either remaps or is removed, and no out-of-range value is received.

### P2-4 — Freeze/bounce extends the clip by a fixed 1.5 s tail; FullSong export then inherits it

- **Where:** `TrackRenderJob` builds `ExportConfig::default()` with `tail_secs: 1.5` (`crates/daw-ui/src/track_render.rs:115-122`); `render_track` calls `export_tracks_to_wav` with that config; the result length becomes the clip length (`:193-218`). `ExportRange::FullSong` bounds use clip lengths (`export.rs:54-83`), so the frozen/bounced tail is now musical content.
- **Confidence:** Verified mechanism/arithmetic; audible silence **Likely**.
- **Reachable path:** Freeze or bounce a 4-bar 120 BPM (8 s) track with any reverb/delay or with no tail at all. Frozen clip length becomes 9.5 s = 18,240 ticks instead of 15,360 (+0.75 bar); a later FullSong export is 1.5 s longer and then appends the user tail again. Bounce creates a new track with a 1.5 s audio tail.
- **Impact:** The song's end moves after a freeze/bounce; silence is baked into the arrangement; subsequent exports carry the error forward. It also silently truncates any real tail longer than 1.5 s (see P1-1).
- **Fix direction:** Pass an explicit tail policy: bounce = 0 unless the user asks; freeze = `max(plugin_tail, 0)` but do not let it extend `FullSong` bounds (trim the musical clip or exclude the frozen tail from the project end). Add a test: freeze an 8 s 4-bar track with no reverb → clip length exactly 15,360 ticks; with a 3 s reverb → rendered audio rings but project end remains 4 bars (or the user explicitly opts in).

### P2-5 — Render children have no deadline; bounce/freeze cannot be cancelled; a latency-changing plug-in aborts export after a successful restart

- **Where:** `plugin_worker::child` is spawned with `timeout: None` for renders (`crates/daw-ui/src/plugin_worker.rs:175-180`); `render_track` passes `cancel: None` (`:153-173`); only full export passes a cancel flag (`project_files.rs:929-940`). `export.rs:401-404` returns `LatencyChanged` if `output_latency` changes, even though `poll_offline_plugins` succeeded in restarting the node (`:433-493`).
- **Confidence:** Verified code.
- **Reachable path:** A plug-in hangs in `process()` during bounce/freeze → the worker thread blocks forever, `poll_track_render` never completes, and the job slot stays occupied (`track_render.rs:90-93`). Full export can be cancelled manually but has no automatic idle/overall deadline. A plug-in that requests restart mid-export is successfully reactivated, then the next latency comparison aborts the render.
- **Impact:** Bounce/freeze wedges the app until restart; full export can hang until the user notices; a legitimate restart aborts an otherwise successful export with a generic error.
- **Fix direction:** Give render children a launch/idle deadline with heartbeat extension (mirror scan's 15 s), and a cancel flag for bounce/freeze. On restart-with-new-latency, adjust skip accounting/restart the render from sample 0 once instead of aborting. Prove with a hanging mock: bounce returns an error/cancel within the deadline; a latency-changing mock export completes aligned.

### P2-6 — Shared 256-event buffer and 64 held-note table silently drop notes and automation

- **Where:** `CLAP_EVENT_CAPACITY = 256` (`clap_host.rs:42`) shared by params, notes, and automation per node; drops at `:1284-1291` (params), `:1301-1306` (note-on when held table full), `:1339-1342` (note-off overflow escalates to all-notes-off); `queue_all_notes_off` clears the whole buffer including pending params when saturated (`:1403-1405`); `held_seq_notes: [..; 64]` (`:1139`).
- **Confidence:** Verified.
- **Reachable path:** Dense parameter automation (up to 8 lanes per track) plus a chord burst in one 256-frame chunk, or >64 overlapping sequencer notes on one CLAP instrument. The 65th note is dropped with no synth fallback (`graph.rs:532-537` routes exclusively to CLAP when an instrument is active); a dropped param event is marked "sent" before queueing (`graph.rs:438-448`) so it sticks until the value changes.
- **Impact:** Missing notes/automation with no diagnostic. The choke-clears-all path is correct for stuck-note avoidance but collateral param loss is silent.
- **Fix direction:** Separate param and note queues or reserve note slots; return a bool from `queue_note_on` and surface a drop counter in telemetry; make `apply_automation` only mark sent after a successful push. Prove with a 65-note chord and an 8-lane automation flood: either everything sounds or a visible drop counter increments.

### P2-7 — Built-in Delay ping-pong omits the left channel from the right delay line

- **Where:** `crates/daw-plugins/src/delay.rs:108-111`:
  ```rust
  let input_l = dry_l * (1.0 - cross * 0.5) + dry_r * cross * 0.5;
  let input_r = dry_r * (1.0 - cross * 0.5); // missing + dry_l * cross * 0.5
  ```
- **Confidence:** Verified arithmetic.
- **Reachable path:** Any track using `org.overdaw.delay` as an insert/return; Ping-pong defaults to 0.5. A centered mono impulse writes L=1.0, R=0.75 at cross=0.5 (right first echo −2.5 dB); at cross=1.0 L=1.0, R=0.5 (−6 dB); a hard-left source writes 0 into the right line at cross=1.
- **Impact:** A stock stereo effect is audibly lopsided on the first echo and shifts the image left for centered/left-panned material. No crash.
- **Fix direction:** `let input_r = dry_r * (1.0 - cross * 0.5) + dry_l * cross * 0.5;`. Add a centered-impulse test rendering past one delay time and asserting L/R echo peaks within 0.1 dB at cross 0/0.5/1, plus a hard-left case.

### P2-8 — GM drum map is incomplete; keys 54, 58, 60–87 silently do nothing while the test claims full coverage

- **Where:** `crates/daw-plugins/src/drums.rs:64-83` maps 35–53 and 56–59 to 12 pieces, with `_ => return None`; `note_on` ignores unmapped keys (`:333-337`). The test `every_drum_on_the_gm_map_sounds…` (`crates/daw-plugins/src/lib.rs:210-237`) iterates only 20 keys and omits implemented 52/53/55.
- **Confidence:** Verified.
- **Reachable path:** Assign OverDAW Drums, import/create GM percussion notes at 54 (tambourine), 58 (vibraslap), 60–87 (bongos/congas/timbales/agogo/woodblocks/cuica/maracas/shaker/jingle bell/bell tree/castanets/triangles). Notes are visible in the piano roll but produce no audio.
- **Impact:** A GM MIDI drum part loses whole percussion lines; the unit test certifies a map it does not cover.
- **Fix direction:** Map the missing GM keys (or explicitly document a supported-key list), and make the test iterate 35..=87 asserting each key either sounds and decays or is on the documented unsupported list; add 52/53/55 to the level/decay loop.

### P2-9 — Scan duplicates built-ins and strands failed bundles; there is no clear-blacklist or plug-in relink flow

- **Where:** `plugin_worker::scan` seeds `builtin_clap_plugins()` and appends every scanned entry with no ID dedup (`crates/daw-ui/src/plugin_worker.rs:188-222`); the host dedups only per `(bundle_path, id)` (`clap_host.rs:332-401`). The mtime blacklist is read/written at `plugin_worker.rs:196-213` with no UI to clear it (`clap-scan-failures.json` appears only there). `load_from_path` requires `.clap` inside `default_clap_search_paths()` (`clap_host.rs:739-751`); save relativizes bundle paths under the project folder (`project_files.rs:275-299`), making a portable project fail the trust gate on reopen; no relink flow exists.
- **Confidence:** Verified.
- **Reachable path:** Install the repo's own `OverDAW.clap` (scripts do this) → Scan → two entries per `org.overdaw.*`; choosing the disk copy bakes an absolute path into the project. A plug-in that timed out once (slow disk/AV) stays hidden until its mtime changes, with no message. A project whose `.clap` was saved relative to the project folder silently fails to mount on reopen.
- **Impact:** Duplicate/ambiguous plug-ins, a project that depends on a non-portable path, and an invisible forever-blacklist. Not audio corruption, but repeatable "my plug-in disappeared".
- **Fix direction:** Filter scanned IDs already provided by built-ins (or skip the packaged bundle); add "Rescan all / clear failures" and show blacklisted bundles; either allow project-contained bundles with a warning or add a guided relink/install that copies/registers the bundle in a search path with consent. Add tests: one entry per built-in ID; a cleared blacklist rescans; a project-relative bundle mounts after relink.

### P2-10 — Hardware All-Notes-Off and sustain do not correctly reach CLAP instruments

- **Where:** `graph.rs:1199-1212` (`LiveMidiEvent::AllNotesOff` clears only the built-in synth damper and sends live note-offs for still-held pitches; no CLAP `CC64=0`/choke). Contrast UI panic `Command::AllNotesOff` → `TrackMixer::all_notes_off` → `clap_rack.queue_all_notes_off` (`graph.rs:475-482,1231-1234`; `clap_host.rs:1398-1418`). `CC64-down` is forwarded to the **armed** track only (`graph.rs:1178-1188`), while note-offs route to the originating track (`:1167-1176`). Built-in instruments have no CC64 case (`framework.rs:553-566`).
- **Confidence:** Verified code; audible outcome **Likely**.
- **Reachable path:** Pedal down on a CLAP instrument → key up (latched) → hardware CC120/CC123/System Reset (`midi_in.rs:56-83`). The synth damper clears and live note-offs send, but the CLAP instrument never sees CC64-up or a choke; latched voices ring. Arm-switch between note-on and pedal-down misroutes sustain.
- **Impact:** The emergency stop fails for exactly the stuck-note cases users panic about; a mounted CLAP instrument changes a working sustain workflow. Prior audits P1-6 still open.
- **Fix direction:** On hardware `AllNotesOff`, send per-instrument live note-offs plus `CC64=0` (and optionally a key-scoped choke) without killing sequencer notes; broadcast CC64-down to every track holding a live note; add a framework damper latch. Test with a mounted FmKeys: CC64=127 + key-up + hardware CC123 → silence, while a sequenced drone survives.

## P3 — polish / tech-debt (grouped)

### P3-1 — GUI scale, editor polling, and per-frame editor probing

- **Where:** No host call to `Gui::set_scale` exists (grep: only the test mock, `clap_host.rs:2311`); `request_resize` is an acknowledged no-op (`:533-538`); `service_clap_instances` returns early without `audio_host`, so `poll_editor`/`poll_main_thread` stop when audio is stopped (`clap_sync.rs:45-57`); the rack calls `has_editor()` every frame per slot (`clap_ui.rs:149-157`), which calls into the plug-in.
- **Confidence:** Verified absence; visual/focus impact **Unknown** (needs a scaled display / device stop).
- **Fix:** Call `set_scale` with egui pixels-per-point after editor create/show; poll editors from a path not gated on `audio_host`; cache `has_editor` per instance. Prove with the mock GUI log and a 150 % display pass.

### P3-2 — Latency cap leaves one side playing early by up to seconds; only a one-time status message

- **Where:** `MAX_CHAIN_LATENCY = 2 × 65_536 = 131_072` (`graph.rs:49`); `latencies()` clamps each side (`:245-253`); a chain of 3 × 60,000 = 180,000 is compensated only 131,072 and plays early by 48,928 samples (≈1.02 s at 48 kHz); the test uses 4 × 60,000 and 108,928 samples (`graph.rs:3159-3200`). `main.rs:1267-1278` shows one status when the flag rises; no per-track badge.
- **Confidence:** Verified.
- **Fix:** Show a persistent per-track warning and disable/refuse the over-limit mount, or raise the buffer cap (memory cost) and document it. Test the UI flag per track, not just the engine boolean.

### P3-3 — Built-in DSP non-finite, denormal, and smoothing gaps

- **Non-finite:** Chorus has no `is_finite` guard and writes input into its feedback lines (`chorus.rs:88-104`, writes `:97-98`); with Feedback > 0 one non-finite sample recirculates forever. Delay/Reverb sanitize input (`delay.rs:106-107`; `reverb.rs:141-142`). Compressor passes NaN for the current sample; a **+Inf** sample is worse: `gain_to_db(Inf)=Inf` (`dsp.rs:11-13`), `target=Inf`, `reduction` becomes Inf (`compressor.rs:82-92`); the next finite sample computes `Inf - Inf = NaN`, so `reduction` and `wet` stay NaN and the track is silent forever (in-app ingress is narrow; standalone hosts can feed it). No test feeds NaN/Inf.
- **Denormals:** Reverb flushes comb/allpass state below `1e-20` (`reverb.rs:39-44,60`); Delay feedback/delay SVF, Chorus feedback, and FmKeys `tine` do not (`delay.rs:95-111`; `chorus.rs:95-99`; `keys.rs:217`); no FTZ/DAZ anywhere (grep). Long feedback tails can spend seconds in subnormals.
- **Zipper:** Drums Level/Drive (`drums.rs:342-343,353-354`), Chorus Spread (phase jump, `chorus.rs:85,93-94`), Reverb Pre-delay (integer read jump, `reverb.rs:137,144`), Delay Feedback (`delay.rs:89,110`) step at block rate; the smoothed counterparts are the done-right pattern.
- **Confidence:** Verified code; audible/CPU impact **Likely/Unknown**.
- **Fix:** Mirror Delay/Reverb's finite guards in Chorus and Compressor output; flush feedback/tine state below 1e-20 or enable FTZ centrally; wrap the four unsmoothed controls in `Smoothed` (and interpolate pre-delay). Add NaN/Inf-in/silence-out and parameter-ramp tests; add 44.1/96 kHz construction tests (today only 48 kHz, `lib.rs:157`).

### P3-4 — Built-in note/state edge cases: stale Drums params, same-key release, keyless choke, non-atomic state load

- **Where:** Drums `trigger` reads its cached `self.params` (`drums.rs:149-151`) refreshed only at `render` start (`:339-343`), while `framework::process` dispatches events before rendering the next span (`framework.rs:436-481`); the first note after load/preset at t=0 uses defaults/previous values. `FmKeys::note_off` releases every voice with the same key (`keys.rs:161-169`). `NoteChoke(_) => kernel.choke()` silences all voices regardless of key (`framework.rs:549`); OverDAW's own host sends `match_all`, so this affects other hosts. State load applies entries incrementally and accepts empty/foreign blobs (`framework.rs:386-409`).
- **Confidence:** Verified code; audible effects small/plugin-host-dependent.
- **Fix:** Add a `Kernel::set_params` hook after param events and before note dispatch; match note-off by `(key, id)` or voice; implement key-scoped choke; parse state into a fixed array and validate magic/count/identity before applying. Add tests: first-hit-after-load uses loaded params; two same-key overlapping notes release correctly; a one-key choke leaves other drums; truncated/zero-count/foreign blobs are rejected without partial application.

### P3-5 — Installer/build scripts can destroy a working install; no integrity/exit checks

- **Where:** `scripts/install-free-clap-plugins.ps1:77-78` deletes the destination bundle *before* copying the replacement; `:90-92` downloads installer `.exe` to a predictable `%TEMP%\<asset>.exe` and runs it with no hash/signature check and no exit-code check; `:47,67,90` passes `Authorization: Bearer $env:GITHUB_TOKEN` to asset URLs that redirect off `api.github.com` (whether PowerShell forwards it is **Unknown**); `scripts/build-overdaw-clap.sh:11-14` and `.ps1:13` hardcode `target/release` (breaks under `CARGO_TARGET_DIR`) and overwrite the installed `.clap` in place; macOS is a hard error (`build-overdaw-clap.sh:10`).
- **Confidence:** Verified by reading; token/redirect behaviour **Unknown**.
- **Fix:** Stage into a GUID temp dir and atomically replace only after a successful copy; pass `-NoNewWindow -PassThru` and check `ExitCode`; add SHA-256 pins to `plugins/free-clap-plugins.json`; use separate headers for API vs asset downloads; resolve `CARGO_TARGET_DIR`/query cargo metadata; add a macOS `.clap` bundle layout. Prove with a failing copy and a nonzero installer exit.

### P3-6 — Test and CI gaps in this lens

- **Where:** `daw-plugins/src/lib.rs:184-207` checks param IDs/defaults for only four of six plug-ins and uses `dedup()` without sorting (a non-adjacent duplicate survives); the GM test covers 20 keys (`:210-237`) and omits implemented 52/53/55; no tail, mid-stream latency mount, seek pre-roll, sidechain/multi-port, stateless state, rescan-lane, export-PDC, NaN/Inf, or 44.1/96 kHz test. CI is default-features Ubuntu+Windows only (`/.github/workflows/ci.yml:17,30-32`), so `asio/jack/pipewire/realtime` and macOS are never built and no CI job packages or dlopen-smoke-tests the `overdaw-clap` bundle; `plugins/README.md:17` claims clap-validator coverage with no CI evidence.
- **Confidence:** Verified.
- **Fix:** Add the tests named in each finding (max 3–4 high-value fixtures: a tail-reporting plug-in, a latency-changing plug-in, a stateless plug-in, a two-input-port plug-in); sort+dedup param IDs and include all six INFO tables; run a feature/macOS CI job and a `dlopen`/`nm -D` smoke test for the built `.so`. Pair each test with the regression it prevents.

### P3-7 — Residual CLAP hosting polish (grouped; all still open)

- **State/param thread safety:** `snapshot_clap_states_into_project` calls `save_state` on the UI thread while `process()` runs (`clap_sync.rs:122-165,230-235`); `load_state` is in-place without deactivate (`:230-235`). This is plugin-dependent (**Likely**) and is also a per-frame whole-state serialization cost on every param edit (`:116-119`; `clap_host.rs:1271-1276,1420-1425`). Fix: throttle snapshots (250 ms / drag-end) and deactivate-load-reactivate for state restore; accept-if-thread-safe otherwise.
- **Unbounded plugin-reported counts:** `list_params` allocates `Vec::with_capacity(count)` from `params_ext.count()` (`clap_host.rs:1042-1043`); a buggy plugin returning `u32::MAX` aborts the UI. Cap at 1024 with an error; prove with a mock.
- **Corrupt state fails the whole mount:** `load_from_entry` propagates state errors (`clap_host.rs:816-820`), `sync` removes the slot (`clap_sync.rs:282-292`); retry with defaults + warning instead.
- **`expect` panics:** `clap_sync.rs:75,104,202` panic if the reservation arithmetic breaks; replace with graceful defer (`sync_pending` exists).
- **Garbage overflow leak:** `retire_clap_garbage` / monitor feed `mem::forget` on a full 16-slot overflow (`graph.rs:1467-1474,1504-1517`); a stopped UI leaks retired processors. Make engine teardown flush garbage; prove `leaked_garbage_count == 0` after stop with a backlog.
- **Teardown stop thread:** `into_stopped` stops a started processor on the UI thread when the engine was torn down first (`clap_host.rs:1582-1591`); keep the fallback only as debug-assert and add an engine shutdown handshake.
- **Mount rejection silent:** engine returns the node if the track slot vanished (`graph.rs:1426-1439`) and `clap_sync` removes the record without setting `clap.error`; surface it.
- **Transport constants:** `tempo_inc: 0.0`, header time 0, no last-block indication (`clap_host.rs:1693-1707`); document or fill from adjacent tempo-map deltas if clack exposes it.
- **Unclamped queued values / duplicate IDs / path trust:** `queue_param_value`/`queue_automation_value` pass f64 through (`clap_host.rs:1270-1291`); external duplicate param IDs are not rejected; `load_from_path` requires a search-path bundle with no relink (`:739-751`). Clamp/validate and add a guided relink.

## Subsystem health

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

## Prior-audit re-verification (CLAP/PDC only)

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

## Checked OK (evidence-backed, not silence)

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

## Recommended sequence

1. **Tail contract (P1-1):** implement `PluginTail` in Reverb/Delay, read it at activation/restart, export `max(user_tail, plugin_tail)`, and apply the same policy to freeze/bounce. This is the highest audible correctness win and removes the freeze-length side effect.
2. **Compensation priming (P1-3):** pre-roll/crossfade on latency change, mount/unmount/bypass, and seek. Use the existing 37-sample fixture plus a 4096-sample fixture; assert no zero-run longer than one block and no missing samples after seek.
3. **Failure isolation (P1-2):** add `catch_unwind` around the Rust-visible process/start/stop calls, latch and surface `start_failed`/process errors, make export fail rather than render dry, and validate load in the scan worker. Document that native segfaults require out-of-process hosting.
4. **State/data loss (P1-4, P2-3):** persist param values for stateless plug-ins, stop ignoring `save_state` errors, remap/drop lanes on rescan, and switch the edited lane Off on manual edit.
5. **Aux ports (P2-1):** select `IS_MAIN` and either route or explicitly reject/warn on sidechain/extra outputs before accepting a mount.
6. **Length/watchdog (P2-4, P2-5):** zero/plugin-tail policy for bounce, keep FullSong bounds musical, add render deadlines and bounce/freeze cancel, and handle latency-changing restarts instead of aborting.
7. **Event caps / Delay ping-pong / GM map (P2-6…P2-8):** separate queues or telemetry, fix the missing crossfeed, complete or document the GM map, extend the tests.
8. **P3 hygiene:** GUI scale/poll, latency-cap badge, DSP finite/denormal/smoothing, installer staging/integrity, and the feature/macOS/bundle CI jobs. Sequence these after the P1/P2 fixes so the tests land with the behavior.

## Not checked

- **No cargo/build/test run:** the brief forbids cargo and the parent owns the shared target. No fmt/clippy/test/feature build was performed here; the 215-pass gate is quoted from the parent, not independently verified.
- **No listening/ear/device pass:** tail audibility (P1-1), latency-reset duration (P1-3), ping-pong stereo (P2-7), zipper/denormal CPU (P3), GUI scale/DPI, and CLAP editor focus are **Unknown** until played on hardware.
- **No real third-party `.clap` fixture:** all plug-in behaviour is from in-tree test fixtures (37/60,000-sample latency, synth/gain) and code; sidechain, >2-channel, stateless, tail-reporting, malformed, crashing, and hanging external plug-ins were not exercised. Crash/hang impact is mechanism-Verified, occurrence-Likely/Unknown.
- **No Windows/macOS or feature-gated build:** `asio`, `jack`, `pipewire`, `realtime`, Windows/macOS GUI branches, and a loaded `overdaw-clap` bundle were read at call sites only; CI never compiles them (P3-6). No PowerShell run, so installer token/redirect behaviour is **Unknown**.
- **No fuzzing:** project JSON, SMF, clipboard, `.clap` metadata/state, and audio decode were not fuzzed. No malformed `.clap` or fault-injection run.
- **Coverage depth:** all 60 `.rs` files were opened; the large UI files (`timeline.rs` 5,650, `piano_roll.rs` 3,441, `theme.rs` 2,835, `main.rs` 3,024, `mixer.rs` 1,682) were read at their head plus CLAP/PDC/editor-relevant regions and greps, not every line; `graph.rs`/`export.rs`/`model.rs`/`project_files.rs`/`recording.rs` were read deep but not line-1-to-end. `Cargo.lock` and the four `.ttf` binaries were not semantically audited (names/sizes only). No claim is made that every line of every large file was read.
- **Out-of-lens correctness:** timing/tempo math, recording take lifecycle, persistence schema, UI focus/Escape, and clipboard limits were only cross-checked where they touch PDC/CLAP; they are not adjudicated here.

## Files read (all 60 `.rs`, with `wc -l`)

Depth key: **Full** = every line read; **Deep-partial** = head + all CLAP/PDC-relevant regions + test inventory; **Partial** = head + targeted regions/greps. Counts are from `find crates -name '*.rs' | xargs wc -l`.

### daw-core (10 files, 6,209 lines)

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

### daw-engine (14 files, 13,019 lines)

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

### daw-plugins (9 files, 2,260 lines)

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

### daw-ui (26 files, 25,925 lines)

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

### overdaw-clap (1 file, 6 lines)

| File | Lines | Depth |
| --- | ---: | --- |
| `crates/overdaw-clap/src/lib.rs` | 6 | Full |

### Manifests / CI / scripts / docs read (line counts from disk)

`Cargo.toml` (root, 32), `crates/daw-core/Cargo.toml` (13), `crates/daw-engine/Cargo.toml` (28), `crates/daw-plugins/Cargo.toml` (13), `crates/daw-ui/Cargo.toml` (26), `crates/overdaw-clap/Cargo.toml` (14), `.github/workflows/ci.yml` (32), `scripts/build-overdaw-clap.sh` (15), `scripts/build-overdaw-clap.ps1` (14), `scripts/install-free-clap-plugins.ps1` (150), `plugins/free-clap-plugins.json` (read head + structure), `plugins/README.md` (41), plus the skill reference docs and prior audit reports named in the brief.

## Appendix — inventory

```
daw-core        files=10  lines=6209
daw-engine      files=14  lines=13019
daw-plugins     files=9   lines=2260
daw-ui          files=26  lines=25925
overdaw-clap    files=1   lines=6
Total           files=60  lines=47419
```

Largest: `timeline.rs` 5650, `piano_roll.rs` 3441, `graph.rs` 3287, `model.rs` 3166, `main.rs` 3024, `clap_host.rs` 3028, `theme.rs` 2835, `mixer.rs` 1682, `transport.rs` 1212, `project_files.rs` 1264.
