# OverDAW Deep Analysis 03 — CLAP Hosting, Latency/PDC, Plugin Lifecycle

- **Scope:** Lens 3 (checklist 3): `clap_host.rs` + `host.rs`, `fx.rs` graph routing / `graph.rs` delay compensation; `daw-ui` `clap_ui.rs`, `clap_sync.rs`, `plugin_worker.rs`; `crates/overdaw-clap` shim; `daw-plugins/framework.rs` as reference host behaviour. Read-only audit; this file is the only write.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`9dbdb8e Review fixes: contain status pill width…`), branch `polish/m3-ui-followups`.
- **Git status at start (verbatim summary):** clean tracked tree; untracked only: `.opencode/`, `DEEP_ANALYSIS-2026-12-08.md`, `DEEP_ANALYSIS-2026-12-08-codex.md`, `DEEP_ANALYSIS-2026-12-08-synthesis.md`. Prior analysis files were not read, trusted, or overwritten.
- **Commands run:** `PATH="$HOME/.cargo/bin:$PATH" cargo test -p daw-plugins -p daw-engine --lib` — **pass**: daw-engine 80 passed / 0 failed / 1 ignored; daw-plugins 12 passed / 0 failed. No other test, fmt, clippy, or manual DAW run was performed (see Not checked). `cargo` is not on the default PATH in this environment; resolved via `~/.cargo/bin`.
- **Reference docs read:** `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`.

## Files read (60 `.rs` files; brief said 56, disk has 60)

`wc -l crates/*/src/*.rs` = 60 files / 47,419 lines. All 6 Cargo.tomls read (root + 5 crates).

- **Deep — full read (21):** `daw-core/{lib,shared,file_io,intervals}.rs`; `daw-engine/{lib,clap_host,graph,fx,host}.rs`; `daw-plugins/{lib,framework,dsp,compressor,chorus,delay,reverb}.rs`; `daw-ui/{clap_ui,clap_sync,plugin_worker,engine_commands}.rs`; `overdaw-clap/lib.rs`.
- **Partial-deep — relevant sections read end-to-end (9):** `daw-core/{model (ClapPluginConfig §),command (head+telemetry)}`; `daw-engine/{export (1–500),sequencer (340–500),metronome (1–150)}`; `daw-plugins/{drums (1–120,310–357),keys (1–234 minus mid-voice DSP)}`; `daw-ui/{main (stream-restart §, queue-drain §),recording (offset/heard_tick §)}`.
- **Skim — head (30–40 lines) + targeted grep for `clap|latency|sample_rate|tail` (30):** `daw-core/{time,tempo,midi,history}`; `daw-engine/{audio_edit,audio_file,audio_input,midi_in,synth,tempo_clip}`; `daw-ui/{app_settings,audio_settings,capture,clipboard,clip_edit,clip_process,command_palette,keyboard_input,media,midi_input,mixer,piano_roll,project_files,status_bar,tempo_lane,theme,timeline,track_inspector,track_render,transport}`.

## Executive summary

PDC arithmetic is sound: per-track instrument/insert/return latencies are summed once, compensated with pre-allocated delay lines, and covered by numeric tests (cross-track, return, clamped-chain, automation-stage). Scan failure isolation is genuinely good (per-bundle subprocess + 15 s kill + mtime blacklist). The weak points are everything around the happy path: plugin `tail` is stored but never queried or honoured, sidechain/second ports are silently fed silence, changing effective latency resets every compensation line to silence, and load/process run in-process so one bad plugin crashes or hangs the DAW (scan isolation does not extend to load). No DAW-own-code audio-thread panic on valid plugin shapes was found (P0 = 0); the P1s below are silent-wrong-audio and trusted-plugin crash surfaces. Most important fix: honour `PluginTail` in export (use max plugin tail vs user tail) and feed/null-check auxiliary ports instead of silent zeros.

## Latency / PDC path trace

**Where latency enters.** `ClapAudioNode::activate_from_instance` (`crates/daw-engine/src/clap_host.rs:1177–1184`) reads the CLAP `latency` extension once, immediately after activation, and caches it in `latency_samples` (`clap_host.rs:1215`). `> MAX_PLUGIN_LATENCY (65_536)` rejects the load. `ClapAudioNode::latency()` (`clap_host.rs:1258–1264`) returns `0` when bypassed, else the cached value. It is never re-read except by full deactivate/reactivate (restart path, `clap_host.rs:889–892`, `clap_sync.rs:94`). Built-ins register no `PluginLatency` (`framework.rs:233–241`), so all built-ins report 0 — correct for the compressor (no lookahead) and for chorus/reverb (delay is in the wet/colour path only; dry path is sample-aligned).

**Where it is summed.** `ClapTrackSlot::effect_latency` sums inserts (`clap_host.rs:1817–1823`); `track_latencies` returns `(instrument, effects)` (`clap_host.rs:1876–1883`); `effect_input_latency(track, n)` = instrument + inserts before `n` (`clap_host.rs:1863–1874`). `TrackMixer::latencies` (`graph.rs:245–277`) takes the max instrument-chain over non-frozen instrument tracks and the max effect-chain over returns, each clamped to `MAX_CHAIN_LATENCY = 2 × 65_536 = 131_072` (`graph.rs:49`). `total_latency() = tracks + returns` (`graph.rs:280–283`), published via telemetry (`graph.rs:1141–1144`, `command.rs:604–606`) and consumed by recording `heard_tick` (`recording.rs:922–934`, subtracts `output_latency_frames`).

**Where it is compensated** (`TrackMixer::render_chunk`, `graph.rs:569–774`, per channel, per block):

1. Dry path (synth + audio clips + monitor) is delayed by `instrument_latency` via `dry_compensation` **before** the CLAP instrument is added (`graph.rs:681–693`) — aligns dry with the instrument's own output delay.
2. Track filter + CLAP inserts run in place (`graph.rs:696–706`).
3. `track_compensation` delays by `track_latency − (instrument + effects)` for instrument tracks, `return_latency − effects` for returns (`graph.rs:709–718`).
4. Post-fader sends are tapped **after** step 3 (`graph.rs:734–754`); instrument-track dry is then delayed by `return_latency` via `return_alignment` (`graph.rs:755–761`) so dry lines up with wet returns.
5. Metronome click is delayed by `total_latency` (`graph.rs:1068–1074`; delay line sized `MAX_CHAIN_LATENCY × 2`, `graph.rs:236`).

`CompensationDelay` (`fx.rs:9–50`) is a pre-allocated circular delay; on any delay-value change it resets cursor/`primed` and outputs silence until primed (see P1-3). Automation reads each lane at its stage delay (`graph.rs:390–451`; instrument params at 0, insert *n* behind earlier inserts, fader behind its chain, return fader behind `tracks+returns`), via `tick_delayed_by` with loop wrap (`sequencer.rs:344–363`).

**Worked examples (all at 48 kHz, verified by existing tests):**

- *Cross-track:* Track A plain (0), Track B with test effect reporting 37 samples. `track_latency = 37`; B compensates 0, A compensates 37; impulse at frame 256 appears at `256 + 37` on both channels, `output_latency_frames() == 37` (`graph.rs:3202–3286`, test passed).
- *Return:* dry track sends to return with 37-sample effect. `return_latency = 37`; dry `return_alignment = 37`, wet compensation 0; dry+wet coincide at frame 293 (`graph.rs:3076–3156`, test passed).
- *Automation stages:* two 37-sample inserts on a track + return insert: delays `[74, 0, 37, 111, 74]` for [track fader, insert1, insert2, return fader, return insert] (`graph.rs:1831–1833`, test passed).
- *Clamp:* 4 × 60,000 = 240,000 > 131,072 cap → compensated only 131,072; that track plays early by 108,928 samples ≈ 2.27 s at 48 kHz; `latency_capped` telemetry warns in UI (`graph.rs:3158–3200`, `main.rs:1267–1278`, test passed). Per-plugin `>65_536` never reaches the graph (load rejected).

**Export:** latency captured after one silent block + restart poll (`export.rs:381–390`), output skipped by `start + output_latency`, tail rendered for `tail_frames + output_latency` stopped (`export.rs:391`), any mid-render change aborts with `LatencyChanged` (`export.rs:401–404`). Tail length is the user setting only (default 1.5 s, clamp 0–10 s, `export.rs:286–291`) — see P1-1.

## Findings

### P1 — Honour plugin tail; today it is collected, stored, signalled — and never used

- **Where:** `crates/daw-engine/src/clap_host.rs:457,505` (stored in `OnceLock`), `:635–647` (`HostTail::changed` sets `tail_changed`); no reader exists (grep: `tail_changed` is only written). No `tail.get(...)` call anywhere. Built-ins register no `PluginTail` (`framework.rs:233–241`). Export tail is user-fixed (`export.rs:286–291`).
- **Confidence:** Verified (code read + grep).
- **Reachable path:** Load any reverb/delay with tail > 1.5 s (or 0 s tail with user tail 10 s) → Export WAV. Live playback is unaffected (plugins keep processing while the engine runs, `sequencer.rs:387–395`).
- **Impact:** Exported tails truncated mid-ring (default 1.5 s) or padded with up to 10 s of silence; bounce/freeze (`track_render.rs` → same export path) inherits the error. "Render tail" does not mean the plugin's tail.
- **Fix direction:** Query `PluginTail::get` at activation (like latency, `clap_host.rs:1177–1180`); export tail = `max(user_tail, max plugin tail over mounted plugins)` (cap at the existing 10 s clamp + warn). Prove with the existing 37-sample test plugin extended to report a tail: export impulse, assert ring-out beyond old 1.5 s equivalent at test scale.

### P1 — Auxiliary audio ports are silently fed silence; main-port flags ignored

- **Where:** `inspect_plugin_capabilities` collects only `channel_count` per port, ignoring `IS_MAIN`/`port_type`/`in_place_pair` (`clap_host.rs:1608–1635`). Buffers are allocated for every port (`clap_host.rs:1194–1204`), but `process_block` copies audio only into the **first** input port (`clap_host.rs:1489–1495`) and reads only the first output port's channels 0/1 (`clap_host.rs:1552–1564`); `latency: 0` is hard-coded for all ports (`clap_host.rs:1510,1520`).
- **Confidence:** Verified (zero-fill is by construction: non-first input buffers are allocated zeroed and never written).
- **Reachable path:** Mount a sidechain compressor/gate (2 input ports: main + sidechain), a >2-channel effect, or a plugin whose main output is not port 0.
- **Impact:** Sidechain hears permanent silence (compressor never ducks from the sidechain; no error, no warning). Channels ≥2 discarded; mono duplicated. Wrong audio with no diagnostic — the worst failure mode for a host.
- **Fix direction:** Either route track audio (or the previous insert) into sidechain-flagged input ports, or explicitly reject/warn at load for plugins with >1 input port, >2 output channels, or main port ≠ 0 (`ClapHostError::InvalidInput` + UI message, mirroring the existing channel-layout rejection at `clap_host.rs:1629–1632`). Prove with a two-input-port test plugin asserting non-zero sidechain buffer or load rejection.

### P1 — Any effective-latency change silences the whole mix for up to the delay length

- **Where:** `CompensationDelay::process` resets on delay change and emits silence until primed (`fx.rs:31–49`, esp. `:42`). Mount/bypass/restart change latencies with no priming strategy (`graph.rs:1418–1454`); only seek/stop call `reset_compensation` (`graph.rs:1265–1273`).
- **Confidence:** Verified mechanism; audible duration Likely (needs a listen/measure pass — see Not checked).
- **Reachable path:** While playing, mount/unmount/bypass-toggle (or restart) any latent plugin. Every track whose compensation value changes (in the worst case all tracks, when the max chain changes) outputs zeros for `new_delay` frames — 37 samples ≈ 0.8 ms for the test plugin, but 65,536 samples ≈ 1.37 s for a max-reporting plugin.
- **Impact:** Audible hole/glitch on a routine edit (bypass a lookahead limiter mid-playback); the longer the plugin latency, the longer the silence. No crossfade exists.
- **Fix direction:** Prime changed delay lines from the audio already in flight (copy the tail of the old line / pre-roll), or ramp the switch over one block. Prove with the 37-sample test plugin: mount mid-stream, assert no zero-run longer than the block in rendered output (extend `graph.rs:3202` test with a mid-render mount).

### P1 — Load and process run in-process: one crashing/hanging plugin kills or wedges the DAW (scan is isolated, load is not)

- **Where:** Scan: per-bundle subprocess, 15 s `SCAN_TIMEOUT` kill, mtime blacklist (`plugin_worker.rs:32–33,188–231`). Load: `LoadedClapPlugin::load_from_path` → `PluginEntry::load` + instantiate + activate on the **UI thread** (`clap_sync.rs:254–262`, `clap_host.rs:752–753,807–829`). Process: direct call on the audio thread (`clap_host.rs:1533–1544`); a hang misses every CPAL deadline, a segfault kills the process.
- **Confidence:** Verified (architecture read end-to-end).
- **Reachable path:** User installs a buggy/malicious `.clap` (passes scan — scan only calls descriptor enumeration in the worker, `clap_host.rs:343`) and mounts it; or any third-party plugin that faults in `activate`/`process`.
- **Impact:** DAW crash (possible loss of unsaved edits) or frozen UI/audio. The good scan isolation gives a false sense of coverage: discovery faults are contained, use faults are not.
- **Fix direction:** Short term: document the trust boundary in UI copy near Scan/Load; do not claim crash isolation. Medium term: load validation in the scan worker (instantiate+activate+process one silent block per bundle before listing as usable). Full out-of-process hosting is a large refactor — sequence after P1-1/P1-2. Prove: fixture `.clap` that aborts in `activate` stays loadable-listed only as "failed validation", DAW survives.

### P1 — Plugins without the `state` extension lose every parameter edit on reload/restart

- **Where:** `save_state` returns empty `Vec` when no state extension (`clap_host.rs:850–856`); snapshot writes blobs only on change (`clap_sync.rs:142–152`), so empty==empty never records anything; `try_load_instance_state` silently succeeds with no extension (`clap_host.rs:1103–1106`). The host never persists parameter values itself.
- **Confidence:** Verified.
- **Reachable path:** Mount a third-party plugin lacking `state` → move a knob → restart plugin (latency/ports rescan, `clap_sync.rs:94`) or restart audio device (`main.rs:615–689`, reloads from `state_blob`) or reopen project.
- **Impact:** All edits revert to plugin defaults, silently. Built-ins unaffected (they implement state, `framework.rs:375–410`).
- **Fix direction:** When state is unavailable, persist `list_params()` values into the project config (new optional field) and replay via `queue_param_value` after activation; or warn "this plug-in does not save its settings" at mount. Prove with a stateless test plugin: edit → reactivate → value retained (or warning asserted).

### P2 — Start/process failure is latched and silent

- **Where:** `start_failed` set once, never retried, never surfaced (`clap_host.rs:1131–1132,1525–1532`); `process()` error collapses to passthrough/silence (`clap_host.rs:1543–1546,1565–1574`). No path sets `clap.error` from the audio thread.
- **Confidence:** Verified.
- **Reachable path:** Plugin whose `start_processing`/`process` returns `Err` (e.g. wrong channel layout at runtime).
- **Impact:** Track silently dry/silent forever until remount; `ProcessStatus::Sleep` also ignored (plugin called every block — wasteful but safe, `clap_host.rs:1533–1545`).
- **Fix direction:** Publish a per-instance failure flag in telemetry (atomic, like `log_issue_count`, `clap_host.rs:493–495`); UI shows "plug-in failed — remount" and offers one retry via reactivate. Prove with test plugin failing `start_processing`: UI-visible error within one service tick.

### P2 — State save/load and param listing run on the UI thread concurrently with `process()` on the audio thread

- **Where:** `snapshot_clap_states_into_project` calls `save_state()` (`clap_sync.rs:147`) from the per-frame service loop, bypass toggles, quit, and device restart; in-place `load_state` on blob change/undo (`clap_sync.rs:230–235`); `list_params()` refresh every 250 ms while the editor is open (`clap_ui.rs:506–525`). No quiesce/deactivate around any of them; the node keeps processing throughout.
- **Confidence:** Likely (host provides no synchronisation; whether a given plugin tolerates concurrent main-thread state access vs its audio processor is plugin-dependent — CLAP leaves this to plugin thread-safety).
- **Reachable path:** Playback running → open Parameters editor, undo across a plugin-state change, or any state-dirty tick.
- **Impact:** Plugin-dependent: torn reads, garbage blobs persisted to the project, or crashes inside the plugin. Built-ins are safe by construction (atomics, `framework.rs:188–207`).
- **Fix direction:** For `load_state`, deactivate → load → reactivate (the restart machinery already exists). For `save_state`, accept-if-plugin-declares-thread-safety or snapshot during a one-block mute; at minimum document. Prove with a test plugin asserting no concurrent save/process overlap (atomic in-process flag).

### P2 — Unbounded `Vec::with_capacity(count)` from plugin-reported parameter count (UI-thread abort surface)

- **Where:** `list_params` trusts `params_ext.count()` (`clap_host.rs:1042–1043`); contrast audio ports capped at 64 (`clap_host.rs:1617–1621`).
- **Confidence:** Verified code; reachability needs a buggy plugin returning a huge count while already loaded (Likely).
- **Reachable path:** Open Parameters… for a plugin whose `params.count()` returns e.g. `u32::MAX`.
- **Impact:** Allocation abort on the UI thread (crash). Inconsistent with the port-count guard.
- **Fix direction:** Cap (e.g. 1024) with error → treat as 0 params + status message. Prove with test plugin returning `u32::MAX`: editor opens with capped/empty list, no abort.

### P2 — Corrupt or version-skewed state blob fails the whole mount

- **Where:** `load_from_entry` propagates state errors with `?` (`clap_host.rs:816–820`); sync surfaces one error and mounts nothing for that slot (`clap_sync.rs:282–292`).
- **Confidence:** Verified.
- **Reachable path:** Project saved with plugin v2 state, opened with v1 (or hand-edited/truncated blob) → plugin slot empty until fixed.
- **Impact:** Total loss of the plugin (and its latency compensation) for what may be a recoverable preset mismatch. Built-in blobs are forward-tolerant (`framework.rs:394–403` skips unknown ids) but only for built-ins.
- **Fix direction:** On state-load failure, retry mount with no state, keep the plugin, warn "saved settings could not be restored". Prove: synth test fixture with `[0]` blob mounts with defaults + warning (the failing case already exists at `clap_host.rs:2775–2785` — flip its expectation).

### P2 — Export child has no watchdog timeout; successful restart mid-render still aborts export

- **Where:** Render child spawned with `timeout: None` (`plugin_worker.rs:180`) vs scan's 15 s (`plugin_worker.rs:33,212`); only user cancel kills it (`plugin_worker.rs:54–60`). Mid-render restart succeeds (`export.rs:471–490`) but latency comparison then fails the export (`export.rs:401–404`).
- **Confidence:** Verified. (Note: architecture-map invariant claims a launch-time watchdog for export; the code has none — only cancel.)
- **Reachable path:** Export full song with a latent plugin that requests restart mid-render, or a plugin that hangs in `process`.
- **Impact:** Export aborts with `LatencyChanged` despite successful recovery; hung plugin wedges export until manual cancel (progress dialog is the only escape).
- **Fix direction:** Add idle/overall deadline to render child (with heartbeat extension, as the map intends); on restart-with-new-latency, adjust skip accounting instead of aborting (or restart the render from sample 0 automatically once). Prove with latency-changing test plugin: export completes, output aligned.

### P2 — Shared 256-event buffer and 64-note tracking silently drop events

- **Where:** `CLAP_EVENT_CAPACITY = 256` (`clap_host.rs:42`) shared by params+notes+automation per block; drops at `:1285–1287,1301–1306`; overflow choke clears the whole buffer including pending params (`:1403–1404`); held sequencer notes capped at 64 (`:1139,1304–1306`) — the 65th simultaneous note is dropped with no synth fallback (`graph.rs:532–537` routes exclusively to CLAP when active).
- **Confidence:** Verified.
- **Reachable path:** Dense automation (8 lanes × tracks per 256-frame chunk, `graph.rs:1020–1032`) coinciding with a chord burst; or >64 overlapping sequencer notes on one CLAP instrument.
- **Impact:** Lost param moves / lost notes, no diagnostic. Stuck-note avoidance (choke-clears-all) is correct-by-design but collateral param loss is silent.
- **Fix direction:** Separate param and note queues (or reserve note slots, drop params first); count drops in telemetry (pattern exists: `log_issue_count`). Prove with 65-note chord test: either all notes sound or a drop counter increments visibly.

### P2 — Garbage-overflow leaks retired plugin nodes forever (never deactivated)

- **Where:** `retire_clap_garbage`: ring full → 16 overflow slots → `std::mem::forget` + leaked-garbage counter (`graph.rs:1504–1517`); same for monitor feeds (`graph.rs:1467–1474`).
- **Confidence:** Verified.
- **Reachable path:** UI stops draining `clap_garbage_rx` (device stopped, app closing, UI wedged) while the engine keeps retiring nodes (>16 backlogged).
- **Impact:** Leaked `Box<ClapAudioNode>`s whose processors were stopped on the RT thread but whose plugin instances are never deactivated; repeated leaks accumulate instances/GUI state. Bounded and counter-visible, hence P2 not P1.
- **Fix direction:** Drain-or-teardown handshake: engine teardown path (device stop) must flush garbage before dropping channels (`main.rs:623–628` already drains once — extend to error paths). Prove: stop device with backlogged garbage, assert `leaked_garbage_count == 0`.

### P2 — GUI: `set_scale` never called; editor polling stalls when audio is stopped

- **Where:** No host call to `Gui::set_scale` exists (grep: only the test plugin implements it, `clap_host.rs:2311`). `service_clap_instances` returns early without `audio_host`, skipping `poll_editor`/`poll_main_thread` (`clap_sync.rs:45–57`). `resize_hints_changed` is a no-op and `request_resize` returns `Ok` discarding the size (`clap_host.rs:533–538`) — fine for floating editors, noted for completeness.
- **Confidence:** Verified (absence by grep + read).
- **Reachable path:** HiDPI (125–150%) display → open native Wayland/X11 editor; or stop audio device with editor open, then plugin hides/closes its window.
- **Impact:** Editors may render at wrong scale (tiny/blurry) or ignore host scale; close requests unprocessed while audio stopped (zombie window state until restart). Focus itself is OS-owned (native windows, `clap_host.rs:2172–2182`) — egui key handling while a plugin window is focused is OS-dependent and was not exercised (Unknown).
- **Fix direction:** Call `set_scale` with the egui pixels-per-point after `create`/`show` (`clap_host.rs:950–969`); poll editors from a path not gated on `audio_host` (instances exist independently). Prove on a scaled display manually (device check) + unit test on the mock GUI log (`clap_host.rs:2705–2766` pattern).

### P2 — `expect()` panics guarding CLAP command-ring reservations in sync/service

- **Where:** `clap_sync.rs:75,104,202` (`expect("reserved…")`); reservation relies on `slots()` pre-flush arithmetic (`engine_commands.rs:82–96`) staying in sync with subsequent `push` flushes.
- **Confidence:** Verified sites; Likely reachable only if backlog/pending interplay breaks the arithmetic (single UI thread today — fragile invariant, not yet a proven panic).
- **Reachable path:** Saturated CLAP ring (512, `graph.rs:898–901`) with pending `SetParam` backlog coinciding with a sync/restart burst.
- **Impact:** UI-thread panic = app crash (egui does not catch logic panics into recovery).
- **Fix direction:** Replace `expect` with graceful defer (`sync_pending = true`, already the mechanism at `clap_sync.rs:195–198`) and assert in debug. Prove with saturated-ring unit test in `engine_commands.rs` style forcing the Full path.

### P2 — Parameter rescan invalidates the editor cache but not automation lanes

- **Where:** `take_params_rescan` only clears `param_cache` (`clap_sync.rs:53–55`); lanes keep stale `min/max/stepped/param_id` (`model.rs` `ParamLane`, `command.rs:80–98` maps via stored min/max). Removed params keep automating a dead id; changed ranges send out-of-spec values.
- **Confidence:** Verified.
- **Reachable path:** Plugin update mid-session changes param layout → rescan fires → existing lanes play back with old spec.
- **Impact:** Wrong automation values or dead lanes, silently. (Host does not clamp queued values — see P3.)
- **Fix direction:** On rescan, re-enumerate and drop/remap lanes whose id vanished or spec changed (mirror chain-edit lane handling in `clap_ui.rs:398–402`). Prove with mock plugin changing spec across restart.

### P3 — Teardown fallback stops processing off the audio thread

- **Where:** `into_stopped` stops a started processor on the calling thread when the engine was torn down first (`clap_host.rs:1582–1591`, comment acknowledges). Normal path stops on RT (`graph.rs:1506`).
- **Confidence:** Verified. **Reachable:** quit/device-stop racing a mounted plugin that never reached the RT stop. **Impact:** CLAP thread-model violation on an error path; plugin-dependent crash risk. **Fix:** ensure engine-owned stop before channel teardown; keep fallback only as debug-assert. **Proof:** teardown-order test with started mock plugin.

### P3 — Transport event carries constant fields; `is_last_block` is never signalled

- **Where:** `tempo_inc: 0.0`, header time `0` always (`clap_host.rs:1693–1701`); `process()` invoked via clack with no last-block indication (`clap_host.rs:1533–1542`). Built-ins ignore `_process` (`framework.rs:430–435`).
- **Confidence:** Verified for constants; Unknown for clack's internal `is_last_block` default (clack source not read).
- **Reachable path:** Third-party plugin using tempo-ramp or last-block flush. **Impact:** tempo-smoothing/last-block features inert. **Fix:** fill `tempo_inc` from adjacent tempo-map deltas if clack exposes it; document last-block limitation. **Proof:** mock plugin recording `Process` fields per block.

### P3 — Host does not clamp queued parameter values to spec

- **Where:** `queue_param_value`/`push_param_event` pass `f64` through (`clap_host.rs:1270–1291`); clamping exists only inside built-ins (`framework.rs:94–100,277`) and implicitly via UI slider ranges (`clap_ui.rs:643–646`) / automation normalisation (`command.rs:93–97`).
- **Confidence:** Verified. **Reachable:** stale lane min/max (P2 above) or future callers. **Impact:** out-of-range values reach third-party plugins. **Fix:** clamp in `ClapAudioNode` against a cached spec range at activation; NaN → default. **Proof:** queue NaN/1e30, assert plugin receives clamped value.

### P3 — Engine-side silent rejection of mounts (missing track slot / rack full)

- **Where:** `drain_clap_commands` returns the node as garbage when the track channel is absent (`graph.rs:1423–1439`); UI had already recorded it as mounted (`clap_sync.rs:267–280`), then removes it without setting `clap.error` (`clap_sync.rs:24–42`).
- **Confidence:** Verified. **Reachable:** mount racing track removal, or >`MAX_TRACKS` slots. **Impact:** plugin silently never sounds; user sees a configured plugin. **Fix:** surface rejection via telemetry/status. **Proof:** mount on removed track, assert status error.

### P3 — Plugin path trust policy blocks projects referencing plugins outside CLAP folders (no relink flow)

- **Where:** load requires `.clap` extension + inside `default_clap_search_paths()` (`clap_host.rs:739–751`); scan likewise (`clap_host.rs:224`). Audio clips have relink (`media.rs`); plugins have no equivalent.
- **Confidence:** Verified (by-design security tradeoff). **Reachable:** open a project on a machine where the plugin lives elsewhere / portable project folder. **Impact:** "Install the plugin in a configured CLAP directory" — correct refusal, poor recoverability. **Fix:** guided relink that copies/registers the bundle into a search path with user consent. **Proof:** project fixture referencing /tmp bundle → relink → mounts.

### P3 — Remaining polish: note-dialect fallback, channel truncation notes, builtin internal delays, compensation memory

- **Where:** dialect fallback assumes CLAP when preferred is absent (`clap_host.rs:1649–1653`); only note port 0 inspected (`clap_host.rs:1643–1654`); >2 output channels truncated, mono duplicated (`clap_host.rs:1552–1564`); built-in chorus wet delay ~11–19 ms and reverb predelay ≤100 ms unreported (`chorus.rs:20,82–105`, `reverb.rs:19,137–144` — dry-aligned by design, correct for PDC); per-track compensation preallocates 65,536 + 131,072 + 131,072 frames ≈ 2.5 MB × 16 tracks ≈ 40 MB (`graph.rs:106–108`).
- **Confidence:** Verified. **Impact:** edge-case silence for dialect-mismatched plugins; memory cost is fixed and bounded. **Fix:** log dialect choice at load; document builtin delays in plugin descriptions. **Proof:** dialect-mock load test.

## Lifecycle state diagram (as-is)

```
Discovered ──scan subprocess (15s kill, blacklist)──▶ Listed (builtins in-process always)
Listed ──Add Insert / Instrument (UI)──▶ Configured (Project: ClapPluginConfig{path,id,bypassed,state_blob})
Configured ──sync_clap_plugins_to_engine (UI thread)──▶ Loading
Loading ──dlopen+instantiate+state?+activate+latency.read (clap_host.rs:807–829)──▶ NodeReady(Stopped)
Loading ──any Err──▶ Error shown, slot unmounted (clap_sync.rs:282–292) [state Err: whole mount lost, P2]
NodeReady ──SetNode ring──▶ MountedOnRT (swap_node; lazily Started on first process_block, clap_host.rs:1526)
MountedOnRT ──SetParam/automation──▶ events queued (256-cap) ──▶ process() ──▶ params_applied ──▶ state snapshot (UI)
MountedOnRT ──request_restart | latency_changed | ports_rescan (take_restart_requested)──▶ Restarting:
    SetNode{None} ──▶ RT stop_processing ──▶ garbage ──▶ UI deactivate_node ──▶ Inactive ──▶ reactivate() ──▶ MountedOnRT (new latency read)
MountedOnRT ──SetBypassed──▶ Bypassed (latency→0, reset() on entry, flush_bypassed per block; instrument silent / effect passthrough)
MountedOnRT ──remove/replace/track-delete──▶ SetNode{None} ──▶ RT stop ──▶ garbage ──▶ UI deactivate ──▶ Dropped (Drop: close_editor hide+destroy)
Any ──audio device/sample-rate change──▶ snapshot states ──▶ drop host+instances+mounted ──▶ new engine ──▶ reload all from state_blob (main.rs:615–689)
Editor (orthogonal): has_editor ──open_editor(create+suggest_title+show)──▶ Open ──poll_editor: closed→destroy / hide / show──▶ Closed; Drop closes.
```

Removal-while-playing and bypass-while-playing are handled (RT stop before UI deactivate, `graph.rs:1504–1506` → `clap_sync.rs:29`); the hazards are the compensation reset (P1-3) and GUI destroy ordering on the replace path (old instance dropped at `clap_sync.rs:272` while its node may still be queued — CLAP permits main-thread GUI calls during processing, so Likely benign; marked Unknown, not a finding).

## Checked OK

- Latency summed once across instrument/inserts/returns/master-total; bypass zeroes that node's contribution; frozen tracks contribute 0 and carry no nodes (`graph.rs:261–277,651–655`; `clap_sync.rs:175–192`). Numeric tests pass (see trace).
- Automation stage delays incl. loop-wrap (`graph.rs:1761–1836` test passed); metronome aligned by total latency (`metronome.rs` test passed); recording timestamp mapping subtracts block + PDC (`recording.rs:922–934`, test passed).
- Scan isolation: per-bundle subprocess, timeout kill, output-file removal between bundles, mtime blacklist persisted atomically (`plugin_worker.rs:188–231`). Symlink-aware bundle collection, depth cap 8, search-path containment (`clap_host.rs:213–263,412–441`). Audio-port count capped at 64; channel counts validated 1..=8 (`clap_host.rs:1617–1634`).
- Load trust gate: only `.clap` inside configured search paths (or builtin pseudo-path) loads (`clap_host.rs:739–751`); sample-rate/block-size: activation always at engine rate with `MAX_BLOCK_FRAMES=8192`, graph chunks larger device blocks (`graph.rs:1026–1056`), plugin `max_frames` clamped per call (`clap_host.rs:1464–1467,2157`).
- Restart path re-reads latency (reactivate) and resends automation (`graph.rs:1440–1441`); note chase on instrument mount/bypass avoids stuck/double notes (`graph.rs:1483–1489`); sequencer splits chunks at note boundaries so offset-0 queueing is sample-accurate (`sequencer.rs:438–491`).
- RT hygiene of host wrappers: atomic-only log handler (`clap_host.rs:522–530`), pre-allocated ports/events (`:1194–1227`), non-finite sanitisation (`:1664–1667`), no drop of nodes on RT in the normal path (garbage ring + overflow). Built-in kernels: spec clamping on every entry (events, flush, state load), unknown state ids skipped, `assert_no_alloc` tests pass (12/12 daw-plugins).
- GUI lifecycle: floating-only with Wayland-first candidates (`clap_host.rs:2172–2182`), create/show/hide/destroy + close polling tested (`clap_host.rs:2705–2766` passed as part of daw-engine suite); editor param edits snapshot-then-record undo correctly (`clap_ui.rs:727–732`).
- Export: pre-roll from song start, latency skip, stopped tail render, atomic commit (`export.rs:377–424`); test suite passes including CLAP export tests.

## Not checked

- **Listening verification:** PDC numbers are test-verified; no human ear/device pass was done (latency-reset glitch duration, editor focus behaviour under Wayland/X11, HiDPI scale effect are Unknown until exercised).
- **Third-party plugins:** only in-repo test plugins (synth/half-gain/latency fixtures in `clap_host.rs:2184+`) exercised. No real-world `.clap` fixture (notably sidechain, >2ch, stateless, tail-reporting) was available in-tree to confirm P1-1/P1-2/P1-5 impact empirically.
- **Commands not run:** `cargo fmt --check`, `cargo clippy -D warnings`, full workspace tests, `daw-ui` tests, `--features jack/asio/pipewire/realtime`. Passed scope is exactly: `cargo test -p daw-plugins -p daw-engine --lib` (80 + 12 passed, 1 ignored in daw-engine).
- **Platform/feature code:** Windows/macOS GUI branches, `scripts/` packaging for `overdaw-clap`, CPAL device-rate-change-while-streaming behaviour, and clack internals (`is_last_block` default, `EventBuffer::sort` allocation-freedom) were read at call sites only, not verified in library source or on device.

## Tests needed

1. Tail: test plugin reporting tail=50,000; export asserts ring-out ≥ tail (today fails by P1-1 construction).
2. Sidechain/multiport: two-input-port plugin — assert sidechain buffer receives audio or load is rejected with error (P1-2).
3. Mid-playback mount of 37-sample plugin: assert no zero-run > 1 block (P1-3); companion bypass-toggle case.
4. Stateless mock plugin: edit param → reactivate → assert retention or warning (P1-5).
5. `params.count() = u32::MAX` mock: editor opens capped, no abort (P2).
6. Corrupt state `[0]`: mounts with defaults + warning (flip `clap_host.rs:2775` expectation) (P2).
7. Latency-changing mock in export: completes aligned or auto-restarts render (P2).
8. 65-note chord + automation flood: drop counter surfaced (P2).
9. Saturated CLAP ring + sync burst: no panic, deferred sync (P2).
10. Concurrency guard mock: atomic "in process" flag asserted clear during save/load (P2, Likely).
