# OverDAW DSP Correctness Audit — 2026-12-08 (independent 10-agent run, subagent 06/10)

- **Mode / scope:** DSP correctness (checklist 6), plus the DSP-relevant parts of checklist 1 (audio-thread kernels), checklist 3 (built-in CLAP kernels, tails, params), checklist 4 (export/monitor sample-rate paths) and checklist 5 (restored parameter state). All built-in kernels and the engine's own DSP were read end to end.
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"). `git status` is clean except pre-existing untracked `.opencode/`, the audit reports, and `target/`; **no source, config, or script was modified**.
- **Commands run:** none of `cargo test`, `cargo clippy`, `cargo fmt`, or any build was run — this is a read-only audit and the parent owns gates/shared target. All numeric work below was recomputed with throwaway `python3` (no repository writes). No claim of a passing test/build is made.
- **References read:** `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`; `audit/2026-12-08/06-dsp-correctness.md`; `audit/10x-2026-12-08/A6-plugins.md`; the DSP/limiter/tail sections of `audit/2026-12-08/03-clap-hosting-pdc.md`, `05-persistence-formats.md`, `10-perf-scalability-robustness.md`, and the root synthesis/codex reports. Prior findings are re-verified against this tree, not assumed fixed.
- **Stale references:** the architecture map's Eq, Limiter, Sampler and `daw-engine/src/loudness.rs` entries are **Obsolete** in this tree: the factory (`crates/daw-plugins/src/lib.rs:90-97`) exposes exactly Drums, FmKeys, Chorus, Compressor, Reverb and Delay; there is no EQ/limiter/sampler plugin and no `loudness.rs` or LUFS code. `scripts/metrics.ps1` named by the map also does not exist.

## Files read

All **60 `.rs` files** were opened. The DSP set was read line-by-line; the remaining files were read for their DSP-relevant paths and DSP tests (process/param/state/tail/export/clip/meter paths), with the non-DSP sections read where the file was small. `Cargo.toml` (root + five crates), CI, scripts, plugin manifest and README were read in full.

| File | Lines | File | Lines |
| --- | ---: | --- | ---: |
| `daw-core/src/command.rs` | 818 | `daw-core/src/file_io.rs` | 76 |
| `daw-core/src/history.rs` | 457 | `daw-core/src/intervals.rs` | 87 |
| `daw-core/src/lib.rs` | 43 | `daw-core/src/midi.rs` | 407 |
| `daw-core/src/model.rs` | 3166 | `daw-core/src/shared.rs` | 116 |
| `daw-core/src/tempo.rs` | 471 | `daw-core/src/time.rs` | 568 |
| `daw-engine/src/audio_edit.rs` | 447 | `daw-engine/src/audio_file.rs` | 700 |
| `daw-engine/src/audio_input.rs` | 483 | `daw-engine/src/clap_host.rs` | 3028 |
| `daw-engine/src/export.rs` | 1094 | `daw-engine/src/fx.rs` | 816 |
| `daw-engine/src/graph.rs` | 3287 | `daw-engine/src/host.rs` | 288 |
| `daw-engine/src/lib.rs` | 45 | `daw-engine/src/metronome.rs` | 359 |
| `daw-engine/src/midi_in.rs` | 364 | `daw-engine/src/sequencer.rs` | 1278 |
| `daw-engine/src/synth.rs` | 646 | `daw-engine/src/tempo_clip.rs` | 184 |
| `daw-plugins/src/chorus.rs` | 107 | `daw-plugins/src/compressor.rs` | 112 |
| `daw-plugins/src/delay.rs` | 118 | `daw-plugins/src/drums.rs` | 357 |
| `daw-plugins/src/dsp.rs` | 164 | `daw-plugins/src/framework.rs` | 600 |
| `daw-plugins/src/keys.rs` | 234 | `daw-plugins/src/lib.rs` | 396 |
| `daw-plugins/src/reverb.rs` | 172 | `daw-ui/src/app_settings.rs` | 167 |
| `daw-ui/src/audio_settings.rs` | 254 | `daw-ui/src/capture.rs` | 120 |
| `daw-ui/src/clap_sync.rs` | 308 | `daw-ui/src/clap_ui.rs` | 813 |
| `daw-ui/src/clipboard.rs` | 542 | `daw-ui/src/clip_edit.rs` | 251 |
| `daw-ui/src/clip_process.rs` | 303 | `daw-ui/src/command_palette.rs` | 242 |
| `daw-ui/src/engine_commands.rs` | 212 | `daw-ui/src/keyboard_input.rs` | 339 |
| `daw-ui/src/main.rs` | 3024 | `daw-ui/src/media.rs` | 310 |
| `daw-ui/src/midi_input.rs` | 65 | `daw-ui/src/mixer.rs` | 1682 |
| `daw-ui/src/piano_roll.rs` | 3441 | `daw-ui/src/plugin_worker.rs` | 231 |
| `daw-ui/src/project_files.rs` | 1264 | `daw-ui/src/recording.rs` | 986 |
| `daw-ui/src/status_bar.rs` | 367 | `daw-ui/src/tempo_lane.rs` | 265 |
| `daw-ui/src/theme.rs` | 2835 | `daw-ui/src/timeline.rs` | 5650 |
| `daw-ui/src/track_inspector.rs` | 674 | `daw-ui/src/track_render.rs` | 368 |
| `daw-ui/src/transport.rs` | 1212 | `overdaw-clap/src/lib.rs` | 6 |

Supporting files: root `Cargo.toml` 36; `daw-core/Cargo.toml` 12; `daw-engine/Cargo.toml` 31; `daw-plugins/Cargo.toml` 13; `daw-ui/Cargo.toml` 25; `overdaw-clap/Cargo.toml` 14; `.github/workflows/ci.yml` 32; `scripts/build-overdaw-clap.sh` 15; `scripts/build-overdaw-clap.ps1` 15; `scripts/install-free-clap-plugins.ps1` 141; `plugins/README.md` 41; `plugins/free-clap-plugins.json` 205.

## Executive summary

The DSP kernels remain small, allocation-free in `render`, numerically stable at legal parameter ranges, and consistently sample-rate-scaled; the engine's own filter, master delay, master reverb and synth are more defensive than the CLAP kernels. The serious issues are unchanged: **one non-finite sample still permanently poisons Chorus and Compressor and can kill the plugin/master Reverb** (standalone `.clap` is unmitigated; in-app only third-party output non-finite values are sanitised). Two new correctness issues stand out: **the reverbs have no DC/low-frequency blocker and their comb loop amplifies DC to ~2.8–36×**, and **replacing a project does not reset any engine DSP state**, so the old project's synth releases, return reverb/delay and master FX tails ring into the new project. Export tails remain user-fixed and are cut mid-ring for the built-in delay/reverb. Around these sit the previously reported aliasing resampler, incomplete GM drum map, denormal tails and narrower UI ranges that silently rewrite restored synth/filter values. No P0 (crash/data-loss/RT-violation) was found in this lens.

## Checklist coverage

| Item | Result |
| --- | --- |
| Non-finite → out | **Fail**: P1-1. NaN/Inf poisons Chorus/Compressor; huge finite poisons both reverbs. |
| Outputs bounded / limiter ceiling | Partial: master `soft_clip` is finite and ≤1; plugin Reverb/Delay/Chorus have no output clamp; no limiter plugin exists. |
| Denormals / CPU tails | Partial: reverbs and engine SVF flush; master/plugin delay, chorus, compressor-reduction, `Smoothed` and FmKeys tine do not. P3-1. |
| Parameter clamp at every entry | Pass for model/framework/graph/audio decode/input; **partial fail at UI draw** (P3-2). |
| Sample-rate independence | Pass for all kernel coefficients (recomputed 8k–192k); rate changes rely on engine/kernel recreation. `set_sample_rate` methods are dead (P3-3). |
| Block-size independence | Pass for graph chunking/MAX_BLOCK_FRAMES; automation chunk is 256 frames (rate-dependent, not a coefficient bug). |
| Aliasing / oversampling | Engine synth PolyBLEP; no oversampling anywhere. Clip/monitor downsampling has no anti-alias filter (P2-4). |
| Filter/delay/reverb stability | Loop gains <1 at legal params; TPT SVF stable; delay read indices bounded. Reverb DC gain is excessive (P2-1). |
| Compressor attack/release / knee | Pass: one-pole dB ballistics; continuous C¹ knee. |
| Synth voice steal/glide | Engine synth declicks; FmKeys does not (prior P3). |
| Metering/loudness | Peak-only; master peak is pre-soft-clip; no LUFS implementation. |
| Test gaps | Many: no NaN/Inf, DC/step, project-switch, SR-invariance, denormal-exact, GM 35–87 or max-level bound tests. |

## Findings

### P1-1 — A non-finite sample still permanently poisons Chorus and Compressor; huge finite input kills both reverbs

- **Where:** `crates/daw-plugins/src/chorus.rs:97-98,103-104` (buffer write/read, no finite guard); `crates/daw-plugins/src/compressor.rs:83-95` (`reduction` update, no finite recovery); `crates/daw-plugins/src/reverb.rs:143-169` (predelay/comb/allpass, no finite clamp on state); `crates/daw-engine/src/fx.rs:522-541` (master reverb input/comb state). Host sanitiser: `crates/daw-engine/src/clap_host.rs:1552-1566` (only non-finite → 0, finite magnitudes pass through).
- **Confidence:** Verified (code + IEEE-754 transition trace). In-app reachability is *mitigated* for NaN from CLAP nodes; standalone `.clap` is unmitigated, and huge finite output from any CLAP node is preserved in-app.
- **Reachable path:** (a) Standalone `OverDAW.clap` (`crates/overdaw-clap/src/lib.rs:6`) in another host: an upstream plugin or host buffer emits one NaN/Inf → Chorus/Compressor receive it. (b) In-app: a third-party CLAP effect can output a finite value of e.g. `1e38`; the node sanitiser (`clap_host.rs:1552-1566`) only replaces non-finite, so the built-in Reverb's `(dry_l + dry_r) * 0.015` overflows to Inf in its predelay/comb loop. (c) Any path that stops sanitising (future graph change) re-exposes the kernels.
- **Impact (worked):**
  - **Chorus:** `buffer_l[write] = *l + wet_l * feedback` at `chorus.rs:97`; one NaN slot stays NaN (`NaN*0 = NaN` even at Feedback=0 because `wet_l * 0.0` is NaN), is read every buffer pass, and the output `*l = *l * dry + wet_l * wet` at `:103` is NaN even at Mix=0 (`NaN*0`). The track is silent/NaN for the life of the instance until reset/removal; the master soft clip hides it as digital silence rather than an error.
  - **Compressor:** an Inf input makes `gain_to_db(Inf)=+Inf`, target GR `= +Inf`, and `reduction = Inf` (`compressor.rs:83-90`). The next finite sample computes `Inf + (finite − Inf) * release = Inf + (−Inf) = NaN`; `reduction` is NaN forever (no `is_nan` branch, unlike `Smoothed::next`, `dsp.rs:126-132`). `gain = db_to_gain(makeup − NaN) = NaN`; `wet = 1−mix + mix*NaN` is NaN even at Mix=0, so every subsequent output is NaN.
  - **Reverbs (huge-finite variant):** eight combs with feedback `size*0.28+0.7` (up to 0.98) hold an input of `(1e38+1e38)*0.015 = 3e36`; each comb's steady state is `input/(1−fb) = 1.5e38`, and summing eight combs overflows `f32` to `Inf`. The plugin then outputs `Inf` (`reverb.rs:168-169`, no clamp); the master reverb sanitises the *wet output* (`fx.rs:540-541`) so it becomes a **silently dead reverb while dry passes**, until disabled/immediate-cleared.
- **Fix direction:** Sanitize once centrally in `BuiltinProcessor::process` (`framework.rs:441-467`) before the kernel: map non-finite to 0 and clamp effect input to a sane finite ceiling (e.g. ±4, matching the Delay's existing ±4 store clamp). Independently add state recovery: `if !self.reduction.is_finite() { self.reduction = 0.0 }` before the compressor update; finite-clamp Chorus buffer writes; finite-clamp/zero reverb predelay and comb writes. Prove with kernel tests feeding `[0.9, NaN, Inf, 1e38, 0.9, …]` then 1 s of finite audio and asserting every output sample finite and identical to a no-event reference render within 20 ms.
- **Regression test that currently fails:** `Chorus::render` after a single NaN with Feedback=0 still emits NaN; `Compressor::render` after one Inf emits NaN for all later samples; `Reverb` after 100 ms of `1e38` outputs Inf/dead.

### P2-1 — Reverbs have no DC/low-frequency blocker and the comb loop amplifies DC/sub-bass by up to ~36×

- **Where:** `crates/daw-plugins/src/reverb.rs:37-47` (comb state), `:133-169` (feedback and output); `crates/daw-engine/src/fx.rs:377-391`, `:513-541` (master reverb). No high-pass/DC blocker exists in either path.
- **Confidence:** Verified algebra and a direct f64 replica of the exact recurrences; audibility **Likely** (needs the listen/measure test below). This is distinct from the huge-finite overflow in P1-1: the input here is ordinary finite DC or sub-bass.
- **Reachable path:** Any built-in Reverb on an insert/return, or master Reverb enabled, fed by material with DC offset (a hot recording, a synth with DC, a clip whose decode retains offset), a sustained very-low-frequency tone, or a step/fade ending at a non-zero value. The built-in return effect is 100 % wet (`clap_host.rs:274-294`), so there is no dry path to mask it.
- **Impact (worked):** With `input = (dry_l + dry_r) * 0.015`, each comb's DC gain is exactly `1/(1−fb)`; with `fb = size*0.28+0.7` and eight combs summed before `WET_SCALE=3`:
  | Setting | DC gain (output/input per channel) |
  | --- | ---: |
  | Plugin, default size 0.7 / mix 0.3 | **2.78×** |
  | Plugin, size 1.0 / mix 1.0 | **35.75×** |
  | Master, default size 0.6 / damping 0.45 / mix 0.2 | **2.09×** (dry + wet) |
  | Master, size 1.0 / mix 1.0 | **36.75×** |
  A DC of 0.5 both channels at plugin max settings produces ~17.9 in the return; the master soft clip then hard-limits it. At default plugin mix a 1 kHz 0.9 sine peaks at **1.209** (before any fader) in the same replica, and at size 1/mix 1 at **2.96**; the path has no wet output clamp. Result: DC thump/rumble, loss of headroom, soft-clip distortion on hot sends, and an apparently broken/loud reverb when Size is raised.
- **Fix direction:** Put a one-pole DC blocker (cutoff ~5–20 Hz) before the reverb input and preferably inside the feedback path (state `y = x − x_prev + 0.995 y_prev`), and give the wet output an explicit headroom policy (wet normalisation or a soft limiter) so a 0.9 sine cannot exceed 1.0 at default settings. Add a regression test: constant 0.5 (and 1 kHz 0.9 sine) for 5 s at size=1/mix=1; assert output stays within a chosen bound (e.g. |out| ≤ 1.5) and decays to the dry path when the input stops.
- **Note:** The DC gain is also why a single step into the reverb can leave a long DC-charged comb tail; this is not a loop-stability failure (loop gain <1) but a wrong low-frequency response.

### P2-2 — Replacing a project does not reset engine DSP: old project audio tails bleed into the new project

- **Where:** `crates/daw-ui/src/project_files.rs:232-265` (`replace_project` rebuilds the project model, history, media cache and UI mixer, but not the audio engine); `crates/daw-ui/src/main.rs:795-868` (`sync_project_to_engine` sends `UpsertTrack`, `SetMasterDelay`, `SetMasterReverb` but never a reset); `crates/daw-engine/src/graph.rs:351-375` (`upsert_track_with_mode` updates an existing slot in place; `hard_reset` only runs on a frozen-state change or a fresh slot); `crates/daw-engine/src/fx.rs:247-249,465-467` (`set_params` only updates targets; buffers are not cleared); `crates/daw-ui/src/clap_sync.rs:221-250` (a mounted CLAP node with matching bundle/id/state is reused as-is).
- **Confidence:** Verified code path; audibility **Likely** depending on the old tail's level at switch time (needs one project-switch listen).
- **Reachable path:** Play a project with an enabled master Delay/Reverb or a reverb/delay return (or a long synth release), then File ▸ Open / New / Demo / Open Recent. `replace_project` stops/rewinds but the engine object survives. Old master-delay/reverb buffers and old track synth/filter state remain; if the new project has the same return plugin config (a new project's default Reverb return has the same `ODP1` fully-wet state), `clap_sync` reuses the same instance. The new project then plays its first bars over the old tail.
- **Impact (worked):** Master delay at Time 1500 ms / Feedback 0.9 has RT60 ≈ **98 s**; at 1.5 s it is still only −0.9 dB (numbers below). Master reverb at Size 1.0 has RT60 ≈ **12.5 s**; a track synth release can be 5 s (`model.rs:68-87` release max 5 s). Even when the new project disables master FX, the wet mix glides out over ~20 ms but the old comb/delay buffers take ~230 ms to clear; with the new project's FX enabled, the tail rings for seconds. This is audible bleed, not just a cosmetic meter issue; it can be a loud burst if the old delay was driven hard.
- **Fix direction:** Treat a project replacement as a DSP reset: stop and recreate the engine (safe here because the host is already restarted on device changes), or add `Command::ResetDsp` that calls `Synth::hard_reset`, `StereoSvfFilter::reset`, clears every compensation line, clears `StereoDelay`/`StereoReverb` buffers, and resets/retires all CLAP nodes. On `replace_project`, send it before the first new-project block. Prove with an engine test: render an impulse through a long master delay/reverb, replace the project with a silent one, render 2 s, and assert the output is exact zero (currently non-zero).
- **Related prior issue (not duplicated):** `replace_project` also does not cancel `clip_process`; that is a file/edit bug previously reported in `audit/10x-2026-12-08/A7-ui-arrangement.md`, not this DSP-state finding.

### P2-3 — Export tail is a user-fixed 0–10 s and ignores the built-in master delay/reverb decay

- **Where:** `crates/daw-engine/src/export.rs:95-104` (default tail 1.5 s), `:286-291` (clamp 0–10 s), `:391` (render `tail_frames + output_latency` after song end); built-in plugins register no `PluginTail` (`crates/daw-plugins/src/framework.rs:233-241`); the host stores `PluginTail` but never reads it (`crates/daw-engine/src/clap_host.rs:457,505,635-647`).
- **Confidence:** Verified for the missing tail contract and length arithmetic; audible cut **Likely** (needs one export listen).
- **Reachable path:** File ▸ Export WAV with the default config while master Reverb/Delay is enabled, or while a return track is a 100 % wet built-in Reverb/Delay. Export renders exactly `tail_frames + latency` extra frames and stops; the plugin has no way to contribute a length and the host ignores a third-party one.
- **Impact (worked):**
  - Master delay at max UI/model settings (1500 ms, feedback 0.9) has RT60 ≈ **98.3 s**; after the maximum 10 s tail the remaining echo is still **−6.1 dB** — the exported file ends with a loud, truncated echo (a click at the end). At the default 1.5 s it is only 0.9 dB down.
  - Master reverb Size 1.0: RT60 ≈ **12.5 s**; at the default 1.5 s cut the tail is **−7.2 dB**; at the 10 s maximum it is still **−47.9 dB**.
  - Plugin Reverb Size 0.9: RT60 ≈ **5.15 s**; at 1.5 s cut **−17.5 dB**.
  - This is a live/export mismatch: live playback keeps ringing, the export does not. (Default master reverb size 0.6 / mix 0.2 has RT60 1.79 s and is mostly done at 1.5 s, but a user who turns Size up is affected; built-in returns default to Size 0.7, RT60 2.31 s, cut at −39 dB, audible on quiet material.)
- **Fix direction:** Compute a tail from the active effect settings (reverb: `ln(0.001)/ln(fb) * longest_comb_seconds`; delay: `time_secs * ln(0.001)/ln(feedback)` plus one delay time; cap with a safety limit and warn above it), and take `max(user_tail, built-in_decay, reported PluginTail)`. Implement `PluginTail` for the built-in Reverb/Delay and wire the existing dead `HostTail` field. Add an export test with a 0.9/1.0 wet reverb: one note, assert non-zero output beyond 2.5 s and a smooth decay to silence before EOF.
- **Prior status:** This exact contract was previously reported as P1 in `audit/2026-12-08/03-clap-hosting-pdc.md` and P2 in `audit/10x-2026-12-08/A6-plugins.md`; it is **still open** at this HEAD. The master-delay numeric example above is added here because the previous reports focused on the plugin reverb.

### P2-4 — Clip and monitor resampling still decimates with no anti-alias filter

- **Where:** `crates/daw-engine/src/graph.rs:1624-1657` (`ratio = buf_sr/eng_sr` playback position) and `:1725-1738` (`hermite_at`); `crates/daw-engine/src/audio_input.rs:283-327` (linear monitor resampler).
- **Confidence:** Verified math; audible impact **Likely** (depends on source content; needs the 96 kHz listen test).
- **Reachable path:** Any audio clip whose file rate is above the engine rate (96/192 kHz files on a 48 kHz device; the normal case), or a 96 kHz input device monitored through a 48 kHz output.
- **Impact (worked):** At 96k→48k, `ratio=2.0`; with a sample-aligned offset (the normal offset 0 case) every output sample has `frac=0` and `hermite_at` returns `y1` verbatim (`graph.rs:1728-1730`), i.e. pure decimation with **zero** anti-alias filtering. A 30 kHz component in a 96 kHz file (below the source Nyquist, above the engine's 24 kHz) folds to **48−30 = 18 kHz** at essentially full level; 192k→48k maps 40 kHz to 8 kHz. `MonitorFeed` repeats this with linear interpolation (`step=2`, phase alternates 0/1 → decimation, `audio_input.rs:311-325`). Existing tests only cover upsampling (44.1→48).
- **Fix direction:** Low-pass before decimation (polyphase/windowed-sinc in the offline schedule-preparation path is cleanest; a one/two-pole prefilter in the block renderer is the minimal fix). Prove with a golden test: 96 kHz file containing a 30 kHz sine at −6 dBFS rendered at 48k; Goertzel at 18 kHz must be <−60 dBFS (currently ≈−6 dBFS). Repeat 192k→48k and the monitor path.
- **Prior status:** **Still open**; previously P1-2 in `audit/2026-12-08/06-dsp-correctness.md`.

### P2-5 — General MIDI drum map still silently drops 30 keys

- **Where:** `crates/daw-plugins/src/drums.rs:64-83` (`_ => return None`), `:333-337` (`note_on` ignores unmapped keys); test `crates/daw-plugins/src/lib.rs:210-237` (20 keys).
- **Confidence:** Verified.
- **Reachable path:** Assign OverDAW Drums to a track and import/create GM percussion notes. Keys 54 (tambourine), 58 (vibraslap), 60/61 (bongos), 62–65 (congas/timbales), 66–69 (agogo/cabasa), 70–81 (woodblocks/cuica/maracas) and 82–87 (shaker/jingle bell/bell tree/castanets/triangles) return `None` and produce silence with no log/UI indication. The test exercises only 20 keys and misses implemented 52/53/55.
- **Impact:** A GM drum part loses those percussion lines; the piano roll shows notes that never sound. CI's "every drum on the GM map" test certifies a map it does not cover.
- **Fix direction:** Map the missing keys (reusing toms/rim/hats is fine) or expose a documented supported-key list; make the test iterate `35..=87` and assert each key either sounds or is explicitly unsupported; add 52/53/55.
- **Prior status:** **Still open**; previously P2-3 in `audit/10x-2026-12-08/A6-plugins.md`.

### P3-1 — Denormal tails remain in the master delay, plugin delay/chorus, compressor reduction and `Smoothed`/FmKeys tine

- **Where:** Master delay `crates/daw-engine/src/fx.rs:336-341` (tanh writes, no flush; read at `:352-361`); plugin delay buffer `crates/daw-plugins/src/delay.rs:110-111` and tone SVF; chorus line `chorus.rs:97-98`; compressor reduction `compressor.rs:90`; `dsp.rs:126-132` (`Smoothed`); `keys.rs:217` (`tine`).
- **Confidence:** Verified absence of any flush at these sites; CPU impact **Unknown** (no device/benchmark run). The reverbs already flush stores (`reverb.rs:42,60`, `fx.rs:382,404`) and the engine SVF flushes its f64 state (`fx.rs:552-558`), so the prior "no flush anywhere" wording in 06 P3-2 is too broad.
- **Impact (worked):** Master delay at the default 375 ms / feedback 0.35 enters the f32 subnormal range after about `ln(1e35)/ln(1/0.35) ≈ 77` echo trips ≈ **29 s** of silence; at Time 1500 ms / Feedback 0.9 it is ~**19 min** (RT60 98 s, then 35 more decades). Plugin Delay at 375 ms / 0.95 is ~**118 s** (prior report); Chorus at 0.7 / 15 ms ~0.5–3.7 s; FmKeys `tine` per voice ~1.6 s. Audible tails end long before this, so this is CPU/denormal risk, not a sound bug.
- **Fix direction:** Flush feedback stores and SVF state at <1e-20 (matching the reverbs), or enable FTZ/DAZ once around the audio callback. Add a test that a silent 1 s tail after an impulse leaves exact 0.0 in the delay/chorus buffers (via a test accessor) or output.
- **Prior status:** **Still open**; 06 P3-2 and A6 P3-3, refined here.

### P3-2 — UI slider ranges are narrower than the model sanitiser and silently rewrite restored synth/filter values

- **Where:** `crates/daw-ui/src/theme.rs:2172-2179` (`Slider::ui` clamps `*value` on every enabled draw and calls `response.mark_changed()` when that changed it); call sites `track_inspector.rs:519-530` (Attack/Decay/Sustain/Release ranges 1 s/2 s/1/2.5 s) and `:574-579` (Cutoff 40–18 000 Hz, Resonance 0–0.9), `mixer.rs:656-685` (same filter ranges). Model accepts wider ranges: `model.rs:68-87` times up to 5 s and `:129-145` cutoff 20–20 000 Hz / resonance up to 0.95.
- **Confidence:** Verified code; reachability needs a hand-edited/older/forward project with values in the model-only band.
- **Reachable path:** Open a project/JSON containing `attack_secs: 3.0`, `decay_secs: 3.0`, `release_secs: 3.0`, `resonance: 0.95`, or `cutoff_hz: 19_000`. `Project::sanitized` retains them. The first time the inspector/mixer filter card draws, the themed slider clamps the live project value to its narrower UI range and marks a change; the inspector then sends `SetTrackAdsr`/`SetTrackFilter`, records an undo snapshot, and marks the project dirty even though the user never touched a control. The engine previously used the wider value, so the same project sounds different after merely opening the inspector. (If this clamp happens on an input-free frame, `commit_frame_undo` hits its `debug_assert!("an edit happened in a frame with no input")` at `main.rs:2753-2763` in debug builds; typical project-open frames contain input, so release builds just mutate.)
- **Fix direction:** Align the UI ranges with `AdsrParams::sanitized`/`FilterParams::sanitized`, or clamp once during project load to the documented UI range. More generally, do not write through a slider's `&mut f32` merely to display it; draw the clamped position and only assign on interaction. Add a test that loading a project with model-only values and drawing the inspector leaves the project byte-identical until edited.
- **Prior status:** New (not in 06 or 10x A6; 05-persistence only verified load-time clamping).

### P3-3 — `set_sample_rate` is dead code and the delay/reverb/metronome have no setter; current paths only work because the engine is recreated

- **Where:** `crates/daw-engine/src/synth.rs:127-138`, `crates/daw-engine/src/fx.rs:111-117`, `crates/daw-engine/src/sequencer.rs:109-123` define setters with **no callers** (grep across `crates/`); `StereoDelay`, `StereoReverb` and `Metronome` have no sample-rate setter at all. `AudioHost::start` builds a new engine at `config.sample_rate` (`host.rs:217`), device changes call `start_audio_device` which drops/recreates the engine (`main.rs:615-689`), and export creates a new engine at the export rate.
- **Confidence:** Verified.
- **Impact:** No live defect on current paths. If a future device-switch path reuses `AudioEngine` instead of recreating it, every delay/reverb length, metronome envelope/phase, synth oscillator and filter coefficient stays at the old rate (wrong pitch/timing; e.g. 48k→96k would halve all effect times); the existing synth setter also drops live pitch bend when rescaling (`synth.rs:132-137`). The dead setters invite exactly that mistake.
- **Fix direction:** Either remove the dead setters and document "recreate the engine", or implement full `set_sample_rate` for every kernel/stateful node and call it from one place. Add a test that constructs an engine at 44.1k, changes to 96k in place, and asserts a 100 ms master delay and a 1 kHz click keep their real-time durations and pitch.
- **Prior status:** 06 noted the dead definitions; re-verified.

### P3-4 — Low-sample-rate engine synth saw wrap and PolyBLEP assumption (still open)

- **Where:** `crates/daw-engine/src/synth.rs:490-493` (`if phase >= 1.0 { phase -= 1.0 }`), `poly_blep` `:73-86`.
- **Confidence:** Verified arithmetic; reachable only at engine rates ≲12.5 kHz (export clamps to ≥8 kHz; host devices can be 8 kHz).
- **Impact:** At 8 kHz, note 120 gives `phase_inc=1.047`, note 127 =1.568; the single subtraction leaves phase growing by `inc−1` each sample, so saw output `2*phase−1` grows without bound (after 10 s ≈45,440 at note 127) and `poly_blep` returns 0 for `t>1`. Sine/square voices alias; an 8 kHz export of top-octave saw tones can bake this in.
- **Fix direction:** `phase = phase.fract()` (or a `while` loop), clamp/skip PolyBLEP when `dt ≥ 0.5`, and add the prior low-SR bound test (`sr=8000`, note 127, 1 s, assert |out| ≤ env·vel·gain).
- **Prior status:** **Still open**; 06 P2-3.

### P3-5 — Grouped prior DSP polish (still open, not re-litigated here)

These were already reported at this HEAD and are unchanged; they are listed so the parent can merge them without treating them as new:

- Delay ping-pong asymmetry (`delay.rs:108-109`) — up to 6 dB lopsided first echo; prior 06 P2-1 / A6 P2-1.
- Master/track meter vs soft-clip mismatch (`graph.rs:1083-1093,1555-1568`, `export.rs:544-554`) — peak taken pre-clip for live/UI, post-clamp for export; prior 06 P2-2.
- Unsmoothed Drums Level/Drive, Chorus Spread, Reverb Pre-delay, FmKeys Brightness, synth waveform; prior 06 P2-4 / A6 P3-2.
- FmKeys voice-steal and Drums retrigger clicks; prior 06 P2-5 / A6 P3-1.
- FmKeys Detune applied at half its labelled cents (`keys.rs:185`, param `:30`); prior 06 P3-1.
- Mono-device downmix `0.5*(l+r)` loses 3.01 dB at centre and 6 dB hard-panned; prior 06 P3-3.
- Chorus LFO f32 rate quantisation, and four different wet/dry mix laws across Chorus/Delay/Reverb; prior 06 P3-4/P3-5.
- Built-in state loader is incremental/accepts zero-count/wrong-plugin blobs (`framework.rs:386-409`); prior A6 P3-4.
- Framework `NoteChoke` ignores the key and Drums params lag one event span; prior A6 P3-5.
- `Svf::set` panics if a host supplies a sample rate < ~20.4 Hz (`dsp.rs:82` `clamp(10, sr*0.49)` with min>max); previously noted as latent, no real device path.
- Missing/weak tests listed below.

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | At risk | Kernels allocate only in `new` and graph is no-alloc tested; but P1-1 means a single bad sample can silence a track/return permanently, and P2-2 lets old DSP state cross projects. |
| Timing & tempo | Not checked (other lens) | Only sequencer/chunk boundaries were read as DSP context. |
| CLAP & built-in plugins / PDC | At risk | Built-in kernels are stable at legal params; no `PluginTail` (P2-3), P1-1 poison, GM map gap. |
| Recording, export & file safety | At risk | Export tail cut (P2-3); monitor resampler aliases (P2-4); atomic file behaviour not this lens. |
| Persistence & formats | At risk | Model/framework clamps are good; UI ranges silently mutate restored values (P3-2); project load does not reset DSP (P2-2). |
| DSP correctness | At risk | P1-1 non-finite poison, P2-1 reverb DC gain, P3-1 denormals. |
| UI focus, shortcuts & DPI | Not checked | Other lens. |
| Undo / clipboard / automation | Not checked | Parameter automation values are clamped/denormalised on the engine path (checked only for DSP reachability). |
| Perf & scalability | Not checked | Denormal CPU impact unmeasured; no benchmarks. |
| Tests & CI | Weak | No NaN/Inf, DC/step, project-switch, SR-invariance, exact-denormal, GM 35–87 or max-level-bound tests; CI runs default features only. |

## Prior audit re-verification (DSP)

| Prior item | Status at 9dbdb8e | Current evidence |
| --- | --- | --- |
| 06 P1-1 — non-finite poisons Chorus/Compressor/Reverb | **Still open** | `chorus.rs:97-98`, `compressor.rs:83-95`, `reverb.rs:143-169`, `fx.rs:522-541`; no finite guard added in `framework.rs:441-467`. |
| 06 P1-2 — clip/monitor decimation without anti-alias | **Still open** | `graph.rs:1624-1657,1725-1738`, `audio_input.rs:283-327`. |
| 06 P2-1 — Delay ping-pong missing right cross-feed | **Still open** | `delay.rs:108-111`. |
| 06 P2-2 — meter/clip indication vs soft-clip | **Still open** | `graph.rs:1083-1093,1555-1568`, `export.rs:544-554`. |
| 06 P2-3 — synth phase wrap at `inc≥1` | **Still open** (re-assessed P3 here: needs an 8–12.5 kHz engine rate) | `synth.rs:490-493`; P3-4 here. |
| 06 P2-4 — unsmoothed params | **Still open** | `drums.rs:342-354`, `chorus.rs:85,94`, `reverb.rs:137,144`, `keys.rs:213-216`, `synth.rs:141-143`. |
| 06 P2-5 — FmKeys/Drums steal/retrigger clicks | **Still open** | `keys.rs:95-109,141-158`, `drums.rs:152-153,223-224`. |
| 06 P3-1 — FmKeys Detune half cents | **Still open** | `keys.rs:185` (`/2400`) vs spec `:30`. |
| 06 P3-2 — no FTZ / denormal tails | **Still open, refined** | `fx.rs:336-341` master delay has no flush; reverbs/SVF do (`reverb.rs:42,60`, `fx.rs:382,404,552-558`). |
| 06 P3-3 — mono downmix −3 dB | **Still open** | `graph.rs:1095-1096`; `framework.rs:490-494`. |
| 06 P3-4 — Chorus LFO f32 | **Still open** | `chorus.rs:92`. |
| 06 P3-5 — inconsistent mix laws | **Still open** | `chorus.rs:101-104`, `delay.rs:114-115`, `reverb.rs:168-169`, `fx.rs:345-346,540-541`. |
| 06 "Checked OK" sample-rate math / compressor knee / feedback stability / parameter clamps / metering topology | **Done / still clean** | Re-derived: `dsp.rs:22-30` gives 2.303τ and −60 dB at all tested rates; compressor curve continuous at both knee edges (`compressor.rs:35-45`); loop gains <1; framework/model/graph/decode clamps unchanged. |
| A6 P2-2 — no built-in CLAP tail; export truncates | **Still open** | `framework.rs:233-241`; `clap_host.rs:457,505,635-647`; `export.rs:95-104,286-291,391`; P2-3 here adds master-delay numbers. |
| A6 P2-3 — GM drum map incomplete | **Still open** | `drums.rs:64-83`; P2-5 here. |
| A6 P3-1..P3-7 (steal, smoothing, NaN/denormal, state loader, framework note handling, tests, standalone helper) | **Still open** | Same line anchors; none of the kernels/framework were changed at this HEAD. |
| Architecture map `loudness.rs`, Eq, Limiter, Sampler | **Obsolete** | No such files/plugins in this tree (`daw-plugins/src/lib.rs:90-97`). |
| Newer-branch items in `DEEP_ANALYSIS-2026-12-08.md` (limiter derivative, LUFS export, master mono, note_fx, sampler one-shot) | **Obsolete / not in this tree** | Those features are absent at HEAD 9dbdb8e; do not re-report them against this branch. |
| `scripts/metrics.ps1` claims | **Obsolete** | Script is absent; `scripts/` contains only build/install helpers. |

## Tests to add (each paired with the regression it catches)

1. **Non-finite kernel regression (P1-1):** Chorus/Compressor/Reverb: feed `[0.9, NaN, Inf, 1e38, …]`, assert every output finite and that the final 1000 samples match a no-event reference exactly; assert `reduction_db()` finite after Inf. Fails today at the first NaN/Inf.
2. **Reverb DC/step and headroom (P2-1):** constant 0.5 step for 5 s at size=1/mix=1, then silence; assert max |out| below the chosen ceiling and the tail decays; repeat a 1 kHz 0.9 sine at default settings.
3. **Project-replacement DSP reset (P2-2):** render a long master delay/reverb tail, call `replace_project` with a silent project, render 2 s, assert exact zero; currently non-zero.
4. **Export tail authority (P2-3):** a 100 % wet Reverb Size 0.9 + one note; assert non-zero output ~2.5 s after the note and a smooth decay before EOF; repeat master Delay 1500 ms/0.9.
5. **Decimation alias golden (P2-4):** 96k 30 kHz sine @−6 dBFS → 48k render; Goertzel at 18 kHz <−60 dBFS; repeat 192k→48k and MonitorFeed.
6. **GM drum map completeness (P2-5):** iterate 35..=87; each key either produces a decaying finite signal or is on an explicit documented unsupported list; include 52/53/55.
7. **SR-invariance golden renders:** Delay/Reverb/Chorus impulse tails at 44.1k vs 96k, time-aligned within tolerance; catches any hardcoded-rate coefficient.
8. **Denormal exactness (P3-1):** after 1 s of silence, Delay/Chorus buffers (test accessor) and output must be exact 0.0.
9. **Restored UI-range state (P3-2):** load a project with attack 3 s / resonance 0.95 / cutoff 19 kHz; draw inspector; assert the project is unchanged until an edit.
10. **Max-level output bounds:** Drums Level +6 dB (max ≈1.596 before downstream fader) and Compressor Makeup +24 dB; pin the intended bound or add a limiter/normalisation policy.

## Recommended sequence

1. **Stop the poison (P1-1).** Add central finite input sanitisation for effects in `BuiltinProcessor::process`, plus per-kernel state recovery (compressor reduction, chorus buffer writes, reverb stores). This is the only P1 and the cheapest high-value fix; it also protects the standalone `.clap` users.
2. **Make the reverbs low-frequency-safe (P2-1)** and choose an explicit wet-headroom policy; then **reset DSP on project replacement (P2-2)** and **derive export tails from the active effects (P2-3)**. These three are independent of the effect kernels but share the same master-bus state.
3. **Fix the aliasing resampler (P2-4)** and **complete or explicitly document the GM map (P2-5)**; both are bounded changes with clear golden tests.
4. **Then the P3s:** denormal flushes/FTZ, UI range alignment, dead sample-rate setters, and the grouped prior polish (ping-pong, meter, smoothing, steal, detune, mono/mix laws, state loader, framework note handling).
5. **Human ear/device pass:** reverb DC thump and headroom, export tail cut, project-switch bleed, hi-res clip fold-down, denormal CPU. Schedule after the code fixes; none of these were listened to here.

## Not checked

- No `cargo test`, `cargo clippy`, `cargo fmt`, build, benchmark, or `scripts/metrics.ps1` run (read-only audit; parent owns gates/shared target; metrics script absent).
- No listening/ear tests: reverb DC/headroom, export tail cut, project-switch bleed, hi-res aliasing, zipper/steal clicks, denormal CPU are `Unknown` audibly/device-wise even where the mechanism is Verified.
- Third-party CLAP internal DSP, real-world `.clap` fixtures, and host-specific tail semantics; only the in-tree test plugins and the built-in kernels were read.
- Feature-gated backends `asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus` (CI compiles default features only); macOS/Windows-specific paths; device rates >192 kHz; live stream-rate changes without engine recreation.
- Loudness/LUFS: no implementation exists in this tree, so LUFS calibration, -inf/silence handling and true-peak metering cannot be checked; only peak metering was verified. The architecture-map references are stale.
- Audio-stretch and symphonia internals; only OverDAW's guards around them were read.
- Non-DSP UI/undo/recording/export behaviour (other agents' lenses) beyond the DSP state and parameter paths cited here.

## Appendix — inventory and numeric method

- 60 Rust source files, 47,419 lines total (`find … -name '*.rs' | xargs wc -l`); the table above lists every file and count.
- The numeric tables were produced with a scratch `python3` replica of the exact Rust recurrences (comb `store = out*(1−damp) + store*damp`, `buf = input + store*feedback`, allpass `delayed−input`, `WET_SCALE=3`, `INPUT_GAIN=0.015`) plus closed-form one-pole/RT60 arithmetic. They are arithmetic proofs, not listening measurements. The code remains the source of truth at the cited lines.
