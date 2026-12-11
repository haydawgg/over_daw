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
