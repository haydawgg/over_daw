# A6 — Built-in plugins + standalone CLAP

- **Agent:** A6 (independent audit)
- **Lane:** `crates/daw-plugins/*`, `crates/overdaw-clap/*`
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (`polish/m3-ui-followups`), working tree has only untracked audit files
- **Date:** 2026-12-08
- **Mode:** read-only; nothing built or run against the repo. Numeric checks were done with throwaway `python3 -c` arithmetic only.

## Files read (lane, complete read from line 1)

| File | Lines |
| --- | --- |
| `crates/daw-plugins/src/lib.rs` | 396 |
| `crates/daw-plugins/src/framework.rs` | 600 |
| `crates/daw-plugins/src/dsp.rs` | 164 |
| `crates/daw-plugins/src/drums.rs` | 357 |
| `crates/daw-plugins/src/keys.rs` | 234 |
| `crates/daw-plugins/src/chorus.rs` | 107 |
| `crates/daw-plugins/src/compressor.rs` | 112 |
| `crates/daw-plugins/src/delay.rs` | 118 |
| `crates/daw-plugins/src/reverb.rs` | 172 |
| `crates/daw-plugins/Cargo.toml` | 13 |
| `crates/overdaw-clap/src/lib.rs` | 6 |
| `crates/overdaw-clap/Cargo.toml` | 14 |

Cross-lane reads needed for reachability (not primary scope): `crates/daw-engine/src/clap_host.rs` (process/state/param/tail plumbing, lines 240–360, 430–690, 1000–1100, 1260–1310, 1425–1600, 1950–2170, 2960–3028), `crates/daw-engine/src/export.rs` (40–120, 210–440), `crates/daw-engine/src/graph.rs` (1425–1475, 1530–1580), `crates/daw-ui/src/clap_sync.rs` (30–300), plus greps of `audio_file.rs`, `synth.rs`, root `Cargo.toml`, `.github/workflows/ci.yml`, `scripts/build-overdaw-clap.{sh,ps1}`, and the vendored `clack-plugin-0.2.0` entry macro.

---

## 1. Coverage (checklist 3 and 6)

### Param specs: ids unique, defaults in range — **clean by inspection, test is weak**
All six `PluginInfo` tables were checked param by param: ids are contiguous `0..N-1` per plugin (Drums 0–7, FmKeys 0–9, Chorus 0–5, Compressor 0–6, Delay 0–4 with `MIX_ID=4`, Reverb 0–4 with `MIX_ID=4`); every default lies inside `min..=max`; the only stepped param is FmKeys Ratio (1..8, default 1). The unit test (`lib.rs:173-207`) only checks **four of the six** plugins and uses `param_ids.dedup()` **without sorting**, so it cannot detect a non-adjacent duplicate id. No live defect, but see P3-6.

### `render` must not allocate — **clean**
Every kernel allocates only in `Kernel::new` (activation): Chorus/Delay `Box<[f32]>` lines/delay buffers (`chorus.rs:59-71`, `delay.rs:58-72`), Reverb comb/allpass/predelay (`reverb.rs:87-118`), Drums/FmKeys fixed arrays. `render` uses no `Vec`, `format!`, locks or IO. Tests wrap Drums (`lib.rs:220-234`), FmKeys (`lib.rs:262-268`), Chorus wet (`lib.rs:299`), Reverb/Delay (`lib.rs:312-330`) in `assert_no_alloc`; the engine also wraps a Drums→Compressor block (`clap_host.rs:2989-2998`). The shared `BuiltinProcessor::process` path is allocation-free (atomic loads, `port_pair`, slice ops, `Default::default()` for empty slices).

### NaN/Inf in → out — **not clean; inconsistent guards**
Delay and Reverb explicitly map non-finite dry input to 0 (`delay.rs:106-107`, `reverb.rs:141-142`) and clamp their state. Chorus has no guard: a non-finite sample is written into `buffer_l/r` (`chorus.rs:97-98`) and, with Feedback > 0, is read back forever. Compressor passes NaN through to its output (its detector's `max` ignores NaN, but `*l *= wet` does not). In-app reachability is low because the engine sanitizes decoded audio (`audio_file.rs:174-190`) and every plugin output (`clap_host.rs:1552-1564`), and the master `soft_clip` maps NaN to 0 (`graph.rs:1556-1567`); the standalone `.clap` in another host can see arbitrary input. See P3-3. No test feeds a NaN.

### Denormal tails — **reverb clean, others not**
Reverb flushes its comb `store` and allpass `delayed` below `1e-20` (`reverb.rs:41-44,60`), so silent tails reach exact zero. Delay's feedback buffer and its tone SVF, Chorus's feedback line, and FmKeys' `tine` do not flush; the workspace sets no FTZ/DAZ (`grep` for `ftz|setcsr|flush_to_zero` finds only the engine's f64 master-FX helper). See P3-3 for the numeric subnormal windows. `Drums` is safe because voices deactivate once envelopes are below `1e-4` (`drums.rs:301-303`).

### Zipper noise from unsmoothed params — **partly clean, three gaps**
Smoothed: FmKeys bend/level (`keys.rs:79-80,129-130`), Chorus delay/depth/mix (`chorus.rs:67-69`), Compressor makeup/mix (`compressor.rs:68-69`), Delay time/mix (`delay.rs:66-67`), Reverb mix/width (`reverb.rs:115-116`). Not smoothed: **Drums Level and Drive** (`drums.rs:342-343`, applied per sample at 353-354), **Chorus Spread** (phase offset, `chorus.rs:85` — a jump moves the right wet delay by up to 8 ms), **Reverb Pre-delay** (integer read-position jump, `reverb.rs:137,144`), and FmKeys Brightness (timbre step, not a click). The engine queues all UI/automation param events at time 0 of the next block (`clap_host.rs:1288`), so these step at block rate. See P3-2.

### Stereo image — **one definite bug**
Delay ping-pong: see P2-1. Otherwise: Chorus uses an equal-power dry/wet crossfade and opposite LFO phases for width (`chorus.rs:93-104`); Reverb width blends toward mid (`reverb.rs:161-165`); Drums pan is a two-sided constant-gain law (`drums.rs:89-99,350-351`); FmKeys pans by key (`keys.rs:226-228`). All finite and bounded at default params. The only stereo arithmetic error found is the Delay term.

### GM drum map completeness — **incomplete**
`Piece::for_key` (`drums.rs:64-83`) covers 35–53 and 56–59 with a subset of GM pieces; keys 54, 58, 60–81 (bongos, congas, timbales, agogo, woodblocks, cuica, maracas, etc.) and 82–87 (shaker, jingle bell, bell tree, castanets, triangles) return `None`, and `note_on` silently does nothing. The unit test named `every_drum_on_the_gm_map_sounds…` (`lib.rs:210-237`) iterates only 20 keys and even omits the implemented 52 (China), 53 (ride bell) and 55 (splash). See P2-3.

### Latency/tail reporting — **latency correct, tail missing**
None of the kernels has lookahead or oversampling, so zero latency and no `PluginLatency` registration is correct; the host's PDC tests use external latency plugins, not these. **No `PluginTail` is registered** (`framework.rs:233-241`), and the host stores the extension but never reads it (`clap_host.rs:457,505`; `HostTailImpl::changed` sets a field nobody checks, 638–645). Full-song export uses a fixed `tail_secs` (default 1.5 s, clamped 0–10 s) (`export.rs:95-104,286-291,391`). See P2-2.

### State/preset round-trip — **symmetric for valid finite state; loader not atomic**
`save` writes magic + count + `(id, value)` (`framework.rs:376-384`); `load` checks magic, caps count at 1024, skips unknown ids, clamps every value and requests a host param rescan (`framework.rs:386-409`). `preset_state`/`fully_wet_state` write the same layout and clamp overrides (`lib.rs:40-74`), and the engine's `builtin_return_effect` uses it (`clap_host.rs:274-294`). Entry points are all clamped: param events (`framework.rs:94-100,266-284`), state load, preset creation, text parsing. The loader applies each entry as it reads and can fail halfway; a zero-count blob is accepted; no plugin identity is stored. See P3-4. The engine test round-trips a Drums state at defaults only (`clap_host.rs:3004-3014`).

### Sample-rate change — **clean by construction**
Every time constant is in seconds/ms and converted with the activation `sample_rate` (Chorus/Delay ms→samples, Reverb comb/allpass lengths scaled by `sr/44100`, predelay sized from 0.1 s, envelopes/decays in seconds, SVF cutoffs in Hz clamped to `0.49*sr`). `BuiltinProcessor::activate` builds a fresh kernel for each activation (`framework.rs:415-428`), so a device/rate change resets buffers at the new rate. No kernel assumes 48 kHz internally. Tests only instantiate at 48 kHz (test gap, P3-6).

### DSP correctness beyond the checklists
- Reverb is a faithful Freeverb: tunings 1116/1188/…/1617 and 556/441/341/225, stereo spread 23, input gain 0.015, wet scale 3.0, `feedback = size*0.28+0.7`, `damp = damping*0.4` (`reverb.rs:24-29,134-135`). Stable for size ≤ 1.
- Compressor knee is continuous at `±knee/2`, ratio clamped ≥ 1, attack/release one-pole, stereo-linked max detector (`compressor.rs:35-45,79-97`). The `wet = 1-mix+mix*gain` blend is a gain blend rather than a true parallel dry+wet sum — a design choice, not a bug.
- SVF is a stable TPT topology; Drums/FmKeys envelopes and voice logic are finite and bounded (`tanh` output). No reachable panic (all indexing is modulo buffer length; parameter slices are framework-controlled).
- The drum map uses one voice per piece (`drums.rs:223`), so two simultaneous hits of the same GM key cut each other — normal drum-machine behaviour.
- `overdaw-clap` correctly re-exports the in-process entry through `clack_export_entry!` (`overdaw-clap/src/lib.rs:6`); the macro exists in `clack-plugin 0.2` and the crate is compiled by clippy/tests in CI.

---

## 2. Findings

No **P0** or **P1** findings: every kernel allocates only in `new`, the audio path has no locks, no reachable panics (all indexing is modulo buffer length; parameter slices are framework-sized), and the plugins never touch project files. The highest-severity issues are three P2 defects below.

### P2-1 — Delay ping-pong omits the left channel from the right delay line
**Where:** `crates/daw-plugins/src/delay.rs:108-111`
**Confidence:** Verified (arithmetic read end to end; numeric example below)
**Reachable path:** Any track using the built-in `org.overdaw.delay` as an insert or return → `BuiltinProcessor::process` → `Delay::render` (`delay.rs:83-117`). The Ping-pong parameter is exposed, defaults to 0.5 and goes to 1.0 (`delay.rs:19`). A centered mono source or any left-panned material is the common case.
**Behaviour:** the stereo feed is
```rust
let input_l = dry_l * (1.0 - cross * 0.5) + dry_r * cross * 0.5;
let input_r = dry_r * (1.0 - cross * 0.5);              // missing + dry_l * cross * 0.5
```
The left line receives the crossfed mono sum; the right line only its own channel. For a centered mono impulse (L=R=1):
| Ping-pong | left line write | right line write | right vs left |
| --- | --- | --- | --- |
| 0.0 | 1.000 | 1.000 | 0.0 dB |
| 0.5 (default) | 1.000 | 0.750 | −2.5 dB |
| 1.0 | 1.000 | 0.500 | −6.0 dB |

A hard-left source at cross=1.0 writes 0.5 into the left line and **0** into the right line, so the first repeat is entirely left; the ping-pong then alternates with that offset instead of starting balanced.
**Impact:** A stock stereo effect is audibly lopsided on the first echo (up to 6 dB) and shifts the stereo image left for centered/left-panned material. No crash or state corruption, but it is a wrong stereo render of a normal control setting.
**Fix direction:** `let input_r = dry_r * (1.0 - cross * 0.5) + dry_l * cross * 0.5;`. Add a regression test that feeds a centered impulse, renders past one delay time, and asserts the L/R echo peaks match within 0.1 dB at cross = 0, 0.5 and 1.0; add a hard-left case.

### P2-2 — Built-in Reverb/Delay report no CLAP tail; export truncates the tail
**Where:** `crates/daw-plugins/src/framework.rs:233-241` (only audio ports, params, state and, for instruments, note ports are registered — no `PluginTail`); `crates/daw-engine/src/clap_host.rs:457,505` (extension stored, never used), `638-645` (`HostTailImpl::changed` writes a dead flag); `crates/daw-engine/src/export.rs:95-104` (default `tail_secs: 1.5`), `286-291` (clamped 0–10 s), `391` (tail section).
**Confidence:** Verified for the missing extension, the dead host plumbing and the length arithmetic; **Likely** for the audible cut (needs one listen/export to confirm loudness).
**Reachable path:** New project → add a return track (it gets the built-in Reverb or Delay at 100 % wet via `builtin_return_effect`/`fully_wet_state`, `main.rs:755-773`, `clap_host.rs:274-294`) or insert the built-in Delay → File → Export → full-song WAV with the default config. `render_to_wav` renders `end_sample` frames then exactly `tail_frames + output_latency` more with transport stopped (`export.rs:389-416`); the graph keeps processing the return/reverb during that section. The plugin has no way to contribute a tail length, and the host ignores the extension if a third-party plugin does report one.
**Numeric:** Reverb feedback is `size*0.28+0.7`; the longest comb is 1617 samples at 44.1 kHz (36.7 ms). RT60 = `ln(0.001)/ln(fb) * comb_seconds`:
- Size 0.7 (default): fb 0.896, RT60 **2.31 s**; at the 1.5 s default cut the tail is ≈ **−39 dB**.
- Size 0.9: fb 0.952, RT60 **5.15 s**; cut at ≈ **−17.5 dB**.
- Size 1.0: fb 0.980, RT60 **12.54 s**; cut at ≈ **−7.2 dB** — an audible chop. Even the maximum 10 s export tail cuts this at ≈ −48 dB.

Delay: at Time 375 ms / Feedback 0.35 echoes continue past 1.5 s; at Time 2 s, a note ending at the song end has its first echo at +2 s, entirely outside the default 1.5 s tail. At Feedback 0.95 the tail needs ~50 s to reach −60 dB.
**Impact:** Exported WAVs end with a hard cut of the reverb/delay tail, worst on long reverbs — the default return-track use case. In the standalone `.clap`, hosts that use the CLAP tail extension to size offline renders get 0 and may cut even earlier. The dead `HostTail` plumbing means this cannot be fixed only in the plugins.
**Fix direction:** Implement `PluginTail` for `Reverb` and `Delay` (reverb: `ceil(ln(0.001)/ln(fb) * comb_len/sr)` seconds, capped and converted to samples; delay: `time * ln(0.001)/ln(feedback)` for feedback > 0, plus one delay time; both with a sane cap). Consume it in `render_to_wav` as `max(config.tail_secs, max reported tail)` and wire the existing `HostTail` handler. Add an export test: a 100 % wet reverb at Size 0.9, one note, assert non-zero output ~2.5 s after the note and a decay to silence before the file ends.

### P2-3 — GM drum map silently drops keys 54, 58, 60–87
**Where:** `crates/daw-plugins/src/drums.rs:64-83` (`_ => return None`), `333-337` (`note_on` ignores unmapped keys); test coverage `crates/daw-plugins/src/lib.rs:210-237`.
**Confidence:** Verified.
**Reachable path:** Assign `OverDAW Drums` to a track; import/create notes at GM percussion keys. `handle_event` passes any key 0–127 (`framework.rs:536-547`); `Drums::note_on` calls `Piece::for_key`, gets `None`, and returns. Keys 54 (tambourine), 58 (vibraslap), 60/61 (bongos), 62–65 (congas/timbales), 66–69 (agogo/cabasa), 70–81 (woodblocks/cuica/maracas) and 82–87 (shaker/jingle bell/bell tree/castanets/triangles) produce silence with no log or UI indication. `PIECES` has only 12 entries (`drums.rs:47-60`).
**Impact:** A GM MIDI drum part loses those percussion lines; the piano roll shows notes that never sound, which reads as a broken plugin. The test named "every drum on the GM map sounds and decays" actually iterates 20 keys, so CI certifies a map it does not cover; the implemented keys 52, 53 and 55 are not tested at all.
**Fix direction:** Map the missing GM keys (adding pieces or reusing toms/rim/hats is fine), or explicitly document and expose a supported-key list and make the test iterate `35..=87`, asserting each key either sounds or is on the documented unsupported list. Add 52/53/55 to the existing level/decay loop.

### P3-1 — FmKeys voice stealing hard-cuts the oldest held voice
**Where:** `crates/daw-plugins/src/keys.rs:95-109` (steal oldest held), `141-158` (`env: if retrigger { previous.env } else { 0.0 }`, phases reset), `192-231`.
**Confidence:** Verified static (click audibility is the usual synth-steal result).
**Reachable path:** Play nine simultaneous notes (the synth has 8 voices, `keys.rs:34`). The ninth `note_on` finds no idle voice and no released voice, takes `min_by_key(age)`, and resets that voice's envelope to 0 and its phases to 0/0.25. The stolen note's current sample (up to ~0.19 at the default Level) is followed by silence/the new note's phase, i.e. a step. The test at `lib.rs:262-268` plays 9 notes but only checks the peak.
**Impact:** Audible click/pop when the 9th note steals a held chord tone; because the oldest note is stolen, a sustained bass note can vanish mid-phrase.
**Fix direction:** Add a short `Steal`/fade stage (2–5 ms gain ramp to 0) before reusing a held voice, or steal a released voice with a fade; add a test measuring the maximum sample-to-sample delta around a 9th note and asserting it stays below a click threshold.

### P3-2 — Parameter smoothing gaps (zipper/click on Level, Width, Pre-delay)
**Where:** `crates/daw-plugins/src/drums.rs:342-343,353-354` (Level/Drive), `crates/daw-plugins/src/chorus.rs:84-96` (Spread → right delay jump up to Depth = 8 ms), `crates/daw-plugins/src/reverb.rs:137,144` (Pre-delay read index jump up to 100 ms).
**Confidence:** Verified mechanism; **Likely** audible (needs a listen).
**Reachable path:** Drag the Level knob on Drums during a crash/open-hat tail, the Width knob on Chorus, or the Pre-delay knob on Reverb; or automate them. The engine queues UI/automation parameter events at time 0 of the next block (`clap_host.rs:1271-1290`), so values step at block boundaries (≈93 Hz at 512 frames/48 kHz). `Drums::render` recomputes `drive`/`level` per render call and applies them per sample with no `Smoothed`; the Chorus Spread term is recomputed per sample and instantly changes `delay_r`; Reverb's pre-delay changes the integer read index instantly. Compare the smoothed Mix/Width/Time/Delay/Depth/Makeup params above.
**Impact:** Drums Level/Drive produce a stepped gain (audible zipper on sustained cymbals, a click on a double-click reset from −24 to 0 dB); Chorus Width clicks on the right channel (up to 8 ms delay jump); Reverb Pre-delay clicks when moved over a sustained source. This is exactly the checklist's zipper case and the three controls are normal UI knobs.
**Fix direction:** Wrap Drums Level (and the Drive-derived gain) in `Smoothed` (≈20 ms); smooth the Chorus LFO phase offset and Reverb pre-delay in samples (and interpolate the pre-delay read, or crossfade two taps while ramping); add an automation-ramp test on a sustained tone asserting no sample-to-sample step above a threshold.

### P3-3 — Non-finite and denormal hygiene is inconsistent
**Where:** guards: `delay.rs:106-107`, `reverb.rs:141-142`; missing guards: `chorus.rs:88-104` (buffer write at 97-98), `compressor.rs:82-96`. Denormals: `reverb.rs:39-44,60` flush; `delay.rs:95-105`, `chorus.rs:95-99`, `keys.rs:217` do not.
**Confidence:** Verified static; in-app reachability low (engine sanitizes decoded audio `audio_file.rs:174-190` and all plugin outputs `clap_host.rs:1552-1564`; master `soft_clip` maps NaN to 0 `graph.rs:1556-1567`). Reachable in another host via the standalone bundle, or after any future engine path that stops sanitizing.
**Impact:** One non-finite sample into Chorus with Feedback > 0 is stored in the delay line and read back permanently; the track then renders NaN/silence until the plugin is reset/removed (the master soft clip hides the NaN as 0, so the user hears the track disappear while other tracks continue). Compressor only passes NaN while its input is NaN (no state poison). Denormals: at Feedback 0.95 / Time 375 ms, after the −60 dB point the delay buffer spends ≈118 s decaying through 1e-38…1e-45 (`ln(1e-7)/ln(0.95)` echoes ≈ 314 × 0.375 s); FmKeys' `tine` is subnormal for ≈1.6 s per held voice after ~8.9 s (`ln(1e-7)/ln(0.9997944)` ≈ 78k samples); Chorus's line for ≈0.5 s. Reverb is the only kernel that flushes, and the workspace does not enable FTZ/DAZ.
**Fix direction:** Mirror Delay/Reverb's `is_finite` handling in Chorus (input and buffer write) and Compressor's output; add `if value.abs() < 1e-20 { 0.0 }` to the Chorus/Delay feedback stores and the FmKeys tine (or enable FTZ on the audio thread once, centrally). Add a test that feeds one NaN/Inf sample then silence and asserts finite output and a decay to exact zero.

### P3-4 — State loader applies entries incrementally and accepts empty states
**Where:** `crates/daw-plugins/src/framework.rs:386-409` (read and apply in the same loop; `count.min(1024)` at 394; apply at 400-403).
**Confidence:** Verified.
**Reachable path:** Load a project whose built-in plugin state blob is truncated/corrupt (or a preset via the host). `PluginState::load` reads the magic, then each `(id, value)`; if `read_exact` fails on entry *k*, entries 0..k−1 have already been written into `SharedParams`, so the host reports "Could not load …" while the plugin is left partly changed. A blob with valid magic and count 0 returns `Ok` and does nothing. The format has no plugin id/version, so all built-ins with ids 0..N can accept each other's blobs (values clamped, semantics wrong).
**Impact:** After a failed preset/project state load the instrument/effect can sound wrong until the project is reopened or the plugin recreated; the error dialog says the load failed, so this is surprising. No project-file corruption (the loader never writes the project).
**Fix direction:** Parse all entries into a fixed `[(u32, f64); MAX]` first, validate magic/count/plugin identity, then apply in a second pass; reject `count == 0` and `count > params.len()` for this plugin; add tests for truncated, wrong-magic, zero-count, duplicate-id and out-of-range blobs.

### P3-5 — Framework note handling: NoteChoke ignores the key; Drums params lag one event span
**Where:** `crates/daw-plugins/src/framework.rs:549` (`NoteChoke(_) => kernel.choke()`); `framework.rs:470-489` + `drums.rs:149-224,339-343`.
**Confidence:** Verified static.
**Reachable path:** (a) In any CLAP host using the standalone bundle, a `NoteChoke` for one key (e.g., hi-hat choke) calls `kernel.choke()` and silences **every** voice, including kick/bass. The OverDAW host happens to send `Pckn::match_all()` (`clap_host.rs:1397-1408`), so it is correct there. (b) In OverDAW, a note at the same sample as a parameter event (both at time 0, including the first note after loading a project with a non-default state) reaches `Drums::trigger` before any `render` copies the framework `params` into `self.params`; the trigger uses the kernel's stale copy (defaults on the first block). `Drums` is the only kernel that caches params (`drums.rs:340`).
**Impact:** (a) Over-choking only in other hosts. (b) The first kick of a loaded project can use default Kick Tune/Decay instead of the saved values, and drum notes exactly on an automation step use the previous step's values (one event span late, inaudible otherwise). Small, real, hard to notice.
**Fix direction:** (a) Match the choke key and add `Kernel::choke_key(u8)` (fall back to `choke()` for `Match::All`). (b) Add a `Kernel::set_params(&[f32])` hook called after applying param events and before `handle_event`; have Drums copy there (or pass the param slice into `note_on`).

### P3-6 — Test gaps and preset/factory drift
**Where:** `crates/daw-plugins/src/lib.rs:184-207` (only Drums/FmKeys/Chorus/Compressor checked; `param_ids.dedup()` without `sort()` at 195-197), `210-237` (GM key list of 20, missing implemented 52/53/55), `334-348` (impulse test only at 48 kHz), `281-305` (Chorus no-alloc only wraps the wet path), `351-371` (state test decodes bytes but never exercises `load`), `40-48` vs `88-99` (plugin list duplicated between `preset_state` and the factory), `294-304` (shared state layout duplicated in `preset_state` and `save`).
**Confidence:** Verified.
**Impact:** Regressions CI would miss: non-adjacent duplicate param ids; a 17th parameter (would panic on the audio thread — `SharedParams` is `[AtomicU64; 16]`, `BuiltinProcessor::params` is `[f32; 16]`); state clamp/truncation; kernel construction at 44.1/96 kHz; the mono `process` branch (`framework.rs:451-495`); NaN input; and three implemented drum keys. Adding a seventh plugin to one list but not the other silently changes `fully_wet_state`/factory behaviour. Today all six plugins fit (max 10 params), so this is latent, not live.
**Fix direction:** `param_ids.sort_unstable(); param_ids.dedup();` and iterate all six `INFO` tables; generate the `preset_state` list from `OverDawFactory` (or assert equality); add a direct `PluginInstance` test that renders stereo, mono (1-channel buffers) and NaN input; add state round-trips with non-default, out-of-range, truncated and zero-count blobs; add 44.1/96 kHz construction + impulse tests; extend the GM test to 35..=87.

### P3-7 — Standalone bundle: macOS helper is a hard error; no load smoke test
**Where:** `scripts/build-overdaw-clap.sh:9-11` (`Darwin) echo "macOS needs a .clap bundle directory; this helper only handles Linux" >&2; exit 1`), `crates/overdaw-clap/src/lib.rs:6`, `crates/overdaw-clap/Cargo.toml:9-10`.
**Confidence:** Verified.
**Impact:** Mac users cannot produce a `.clap` bundle with the shipped helper (a raw `.dylib` renamed `.clap` is not the standard macOS bundle layout). CI compiles `overdaw-clap` (clippy `--workspace --all-targets` and `cargo test --workspace`), so the macro/symbol is compile-checked, but no test ever loads the built bundle in a host, so a missing `clap_entry` export or a bad bundle name would first show at runtime.
**Fix direction:** Add a macOS `OverDAW.clap/Contents/MacOS/OverDAW` layout to the script (and maybe `Info.plist`), or document the manual copy; add a CI smoke test that `dlopen`s the built `.so` and checks the `clap_entry` symbol (or at least `nm -D`), or a tiny `clack-host` load test against the built bundle.

---

## 3. Leads not yet traced (hypotheses, not findings)

1. **Aliasing in naive oscillators.** Drums hats/crash/cowbell use hard square partials (`drums.rs:262-275,282-293`) and FmKeys allows Ratio 8 × key 127 with 2-semitone bend (`keys.rs:177-185,219-223`), well past Nyquist with no band-limiting/oversampling. Likely audible as harshness on cymbals/extreme keys; sound-design, not a correctness failure. Would need a spectral measurement.
2. **Delay internal hard clamp ±4.0** (`delay.rs:110-111`) is a hard clip, not a soft one; only reachable with very loud feedback tails and then the master soft clip also acts. Could distort rather than gracefully limit.
3. **`Compressor::reduction_db`** (`compressor.rs:47-52`) is used only by the unit test; the UI has no gain-reduction meter for the built-in compressor (grep of `daw-ui`/`daw-engine` finds no caller). If a GR meter was intended, this is dead API; if not, it is test-only surface.
4. **Host tail plumbing is entirely dead** (`clap_host.rs:457,505,638-645`): `take_tail_changed`-like consumers do not exist. If the export/host lane implements tail consumption, built-ins still need P2-2's extension.
5. **Mono `process` path** (`framework.rs:451-495`) is unreachable in OverDAW (both ports are stereo) and untested; if a host gives a 1-channel port, the code copies the input into `scratch` and averages at the end. I traced the arithmetic and found no bug, but it has no test.
6. **`preset_state`/`STATE_MAGIC` duplication** (P3-6) is a drift hazard rather than a current defect.
7. **No FTZ/DAZ** anywhere in the workspace; the reverb's explicit flush suggests the project knows about denormals, but the cost of the Delay/FmKeys subnormal windows (P3-3) is unmeasured on the target CPU.

---

## 4. Unknowns needing a device, ear, or manual DAW run

- **Zipper/click severity** for Drums Level/Drive, Chorus Width and Reverb Pre-delay (P3-2) — requires dragging/automating each while a sustained crash/hat/tone plays and listening.
- **Audible tail truncation** (P2-2) — export a 100 % wet reverb at Size 0.9 and 1.0 with the default 1.5 s tail and inspect the waveform/file end; also try the maximum 10 s tail at Size 1.0.
- **GM MIDI import behaviour** — whether the DAW auto-assigns Drums to a channel-10 part; if it does, P2-3 is immediately user-visible. I found no GM/channel-10 remapping in `daw-core`/`daw-engine`, but did not run an import.
- **Other-host tail semantics** — whether Bitwig/Reaper/Bitwig-style offline renders cut the built-in reverb when `PluginTail` is absent (likely host-dependent).
- **FmKeys steal click** (P3-1) — needs a 9-note chord and a listen/scope; the test only checks peak.
- **CPU cost of the subnormal tails** (P3-3) — measure on the target machine with a long feedback delay; modern x86 may make this negligible.
- **True peak at maximum params** — Drums Level +6 dB yields up to ≈1.2 linear after `tanh`, Keys saturates at 1.0; check whether the intended headroom is acceptable when the user maxes Level.

---

## 5. Top 3 risks in this lane

1. **Delay ping-pong stereo arithmetic bug** — `crates/daw-plugins/src/delay.rs:108-109`: up to 6 dB lopsided first echo; trivially reachable with the default Ping-pong knob.
2. **No tail authority for the built-in reverb/delay** — `crates/daw-plugins/src/framework.rs:233-241` + `crates/daw-engine/src/export.rs:95-104`: exported files cut a 2.3–12.5 s reverb tail at 1.5 s (down to only −7 dB at max Size); the host's `PluginTail` plumbing is dead.
3. **Incomplete GM drum map with silent notes** — `crates/daw-plugins/src/drums.rs:64-83`: keys 54, 58, 60–87 silently do nothing while the unit test claims full GM coverage.

**Subsystem verdict:** The kernel set is small, allocation-free, numerically stable and well-structured; clamping and sample-rate handling are consistently correct. The defects that matter are one arithmetic stereo bug in Delay, the missing tail contract for the two time-based effects, and an incomplete GM map; the rest is genuine but lower-severity polish (voice stealing, three unsmoothed controls, state-loader atomicity, NaN/denormal parity, and test gaps).
