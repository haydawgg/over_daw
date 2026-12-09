# OverDAW Deep Analysis — 2026-12-08 — 02 Timing & Tempo Math

- **Mode / scope:** `subsystem:timing-tempo` (checklist 2). Deep: `daw-core/time.rs`, `tempo.rs`,
  `intervals.rs`, model tempo/loop/clip math; `daw-engine/sequencer.rs`, `tempo_clip.rs`,
  `metronome.rs`, `graph.rs` sample positioning, `audio_input.rs` drift; `daw-ui`
  timeline/piano_roll/tempo_lane/transport snap/swing/loop/nudge, `recording.rs` punch-in.
- **Tree:** HEAD `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog scroll heights".
- **git status --short (recorded first, before any reads):**
  ```
  ?? .opencode/
  ?? DEEP_ANALYSIS-2026-12-08-codex.md
  ?? DEEP_ANALYSIS-2026-12-08-synthesis.md
  ?? DEEP_ANALYSIS-2026-12-08.md
  ```
  Untracked prior analyses were **not** trusted or overwritten; every claim below was re-derived
  from current source. Recent relevant commit: `679f8e2` "Monitor input at any sample rate and
  follow clock drift" (touches `audio_input.rs`, `recording.rs`).
- **Commands run:** `cargo test -p daw-core` → 56 passed, 0 failed. `cargo test -p daw-engine -- sequencer:: metronome:: tempo_clip::` → 14 passed, 0 failed (67 filtered). `cargo test -p daw-ui -- transport:: recording::` → 6 passed, 0 failed (61 filtered). Numeric examples cross-checked with independent Python arithmetic replicating the exact formulas. Nothing else was run (see Not checked).
- **File count discrepancy:** brief says 56 `.rs` files; `find crates -name '*.rs' | wc -l` = **60**. All 60 were opened. Root `Cargo.toml` and all 5 crate `Cargo.toml`s were read.

## Files read (60)

Deep = read in full, or every timing-relevant section read plus targeted greps. Skim = opened
(head 250–440 lines) and covered by repo-wide timing greps; not every line read — claimed as skim only.

- **daw-core (10):** `time.rs` Deep, `tempo.rs` Deep, `intervals.rs` Deep, `midi.rs` Deep,
  `model.rs` Deep (timing/retime/sanitize/import/compile sections), `command.rs` Deep (timing/telemetry),
  `lib.rs` Full, `file_io.rs` Full, `history.rs` Full, `shared.rs` Full.
- **daw-engine (14):** `sequencer.rs` Full, `tempo_clip.rs` Full, `metronome.rs` Full,
  `audio_input.rs` Full, `audio_edit.rs` Full, `host.rs` Full, `lib.rs` Full, `midi_in.rs` Full,
  `graph.rs` Deep (sample positioning, automation-delay, audio-clip render, commands),
  `export.rs` Deep (bounds/tail/render loop), `audio_file.rs` Skim+schedule sections,
  `clap_host.rs` Deep (`transport_event` + skim rest), `fx.rs` Skim (1–300), `synth.rs` Skim (1–300).
- **daw-plugins (9):** `chorus.rs`, `compressor.rs`, `delay.rs`, `drums.rs`, `dsp.rs`,
  `framework.rs`, `keys.rs`, `lib.rs`, `reverb.rs` — all Full.
- **daw-ui (26):** `transport.rs` Full, `tempo_lane.rs` Full, `recording.rs` Full, `media.rs` Full,
  `clip_edit.rs` Full, `clipboard.rs` Deep (paste/move sections), `track_render.rs` Full,
  `app_settings.rs` Full, `audio_settings.rs` Full, `capture.rs` Full, `clap_sync.rs` Full,
  `clip_process.rs` Full, `command_palette.rs` Full, `engine_commands.rs` Full, `keyboard_input.rs` Full,
  `midi_input.rs` Full, `plugin_worker.rs` Full, `main.rs` Deep (tempo/transport sync sections),
  `timeline.rs` Deep (snap/drag/ruler/loop sections), `piano_roll.rs` Deep (snap/move/quantize sections),
  `status_bar.rs` Skim (1–300), `track_inspector.rs` Skim (1–300), `mixer.rs` Skim (1–250),
  `theme.rs` Skim (1–250), `clap_ui.rs` Skim (1–250), `project_files.rs` Skim (1–250).
- **overdaw-clap (1):** `lib.rs` Full.
- **Refs:** `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`, root + 5 crate `Cargo.toml`s.

## Executive summary

The core conversion layer (`time.rs`, `tempo.rs`) is unusually careful: nearest-sample rounding,
rounded tempo-boundary anchoring, monotone round-trips, and zero-drift loop tests all pass.
Risks are at the seams: a modulo-zero loop-wrap error in delayed-automation reads (verified),
count-in clicks frozen at a scalar BPM while the UI flash/tempo can move underneath them (likely),
and recorded-MIDI timestamps that never wrap if a loop is re-enabled mid-take (likely).
Snap conventions differ by gesture (floor vs nearest), there is no triplet grid or swing anywhere,
and several fixed-tick constants (60-tick minimums) are not tempo-scaled. No P0/P1 found.
Most important next fix: `tick_delayed_by` modulo-zero (P2-1) — two lines, one test.

## Conversion map

PPQ = 960 (`time.rs:7`). "Round" = `f64::round` (half away from zero) then `as u64` (Rust saturating cast). `clamp_bpm` = non-finite→120, else clamp 20..=300 (`time.rs:176-181`).

| Site | Formula | Rounding / guards |
|---|---|---|
| `daw-core/time.rs:201 tick_to_sample` | `tick*sr*60/(bpm*960)` | Round; sr0→0; bpm clamped |
| `daw-core/time.rs:216 sample_to_tick` | `sample*bpm*960/(sr*60)` | Round; sr0→0 |
| `daw-core/time.rs:231 sample_to_tick_floor` | same | Floor; sr0→0 |
| `daw-core/time.rs:185 samples_per_beat/_tick` | `sr*60/bpm`, `/960` | Exact f64; sr0→0 |
| `daw-core/time.rs:246 sample_to_beat_f64` | `sample/samples_per_beat` | Single BPM only, **ignores tempo map**; no prod callers found |
| `daw-core/time.rs:257 tick_to_musical_position` | div/mod by sig ticks | Integer; bar/beat `as u32` then saturating_add(1) |
| `daw-core/time.rs:43 ticks_per_beat` | `(960*4)/denominator` | **Integer truncating division** |
| `daw-core/time.rs:287/297 wrap_tick/sample_in_loop` | `start+((x-start)%len)` | Degenerate/pre-loop → identity |
| `daw-core/time.rs:324 next_loop_segment` | split at loop end | Exact-end → `hit_loop_end=true`, cursor=start |
| `daw-core/time.rs:153 snap_tick` | `(tick+step/2)/step*step` | Nearest, ties up; u128 intermediate, saturates `u64::MAX`; step≤1 identity |
| `daw-core/time.rs:167 snap_tick_floor` | `(tick/step)*step` | Floor |
| `daw-core/time.rs:125 GridDivision::ticks` | Bar/Beat sig-relative; 480/240/120 fixed | No triplet divisions exist |
| `daw-core/tempo.rs:174 TempoMap::tick_to_sample` | legacy round ≤first change; else `round(first+(elapsed)*sr)` | Unrounded cumulative elapsed, rounded once |
| `daw-core/tempo.rs:185 sample_to_tick` | anchor at rounded boundary + `round(offset)` | Clamped ≤ next change tick; last change wins shared sample |
| `daw-core/tempo.rs:199 sample_to_tick_floor` | anchored + `floor(offset)` | Clamped ≤ next−1 |
| `daw-core/tempo.rs:212 sample_to_tick_f64` | anchored + fractional offset | Clamped ≤ next tick |
| `daw-core/tempo.rs:115/124 bpm_at_tick/sample` | partition_point | Sample version uses rounded boundaries, sr0→base |
| `daw-core/tempo.rs:138 tick_to_seconds` | `first_change_time + segment.elapsed_at(tick)` | Unrounded f64 seconds |
| `daw-core/tempo.rs:146 tick_to_seconds_f64` | whole + `frac*60/(bpm_at_tick(whole)*960)` | Clamp `[0,2^64]`; non-finite→0 |
| `daw-core/tempo.rs:157 seconds_to_tick` | segment by elapsed ≤ s, `round(offset_ticks)` | Saturating add |
| `daw-core/tempo.rs:223 next_change_sample` | `round(unrounded_start_sample)` | Strictly after arg; sr0→None |
| `daw-core/midi.rs:311 rescale_tick` | `src*960/src_ppq` | Round per absolute tick (f64) |
| `daw-core/midi.rs:192/216 export us/beat` | `round(60e6/bpm)` | First clamped to u24; points normalised first |
| `daw-engine/sequencer.rs:109 set_sample_rate` | `playhead*new_sr/old_sr` | Round; `max(1)` rate |
| `daw-engine/sequencer.rs:126 set_bpm` | `playhead*(old/new)` | Round; **constant maps only** |
| `daw-engine/sequencer.rs:140 swap_tempo_map` | nearest-tick anchor ± `round(offset*old_bpm/new_bpm)` | Ratio at `tempo_tick` (anchored tick or tick−1 if before anchor) |
| `daw-engine/sequencer.rs:344 tick_delayed_by` | `end − ((delay−pos) % len)` in loop | **modulo-zero → loop end (P2-1)** |
| `daw-engine/metronome.rs:83 start_count_in` | `tick_to_sample(ticks_per_beat,bpm,sr) * beats` | Round per beat; saturating_mul; scalar BPM only |
| `daw-engine/metronome.rs:176 playback clicks` | `ctx.tick_to_sample(beat*ticks_per_beat)` per beat | No cumulative error |
| `daw-ui/recording.rs:922 heard_tick` | `playhead + elapsed*sr − block − latency`, trunc, `sample_to_tick` (round) | **No loop wrap (P2-3)** |
| `daw-ui/recording.rs:158/182 count-in flash/left` | `beat_secs` from `bpm_at_tick(start_tick)` | Live-recomputed; floor elapsed beats |
| `daw-ui/recording.rs:683 finish_audio_take` | `sample_to_tick(tick_to_sample(start)+frames) − start` at input sr | Round both ways |
| `daw-ui/media.rs:234 import audio length` | `seconds_to_tick(tick_to_seconds(tick)+duration)` | Round |
| `daw-ui/track_render.rs:194 freeze length` | `seconds_to_tick(duration)`, +1 if `tick_to_seconds(len)<duration` | Round then ceil-fix |
| `daw-ui/transport.rs:102 tap_tempo` | `60/avg(last ≤4 intervals)` | Clamp 20..=300 |
| `daw-ui/transport.rs:1022 format_clock` | `round(tick_to_seconds*1000) as u64` | Saturating cast |
| `daw-ui/transport.rs:413 loop fields` | start `tick/tpb`, end `div_ceil(tick/tpb)` | End sub-beat positions round up |
| `daw-ui/transport.rs:797 overview seek` | `round(frac*total_ticks)` | frac clamped 1.0 → can seek to `total_ticks` |
| `daw-ui/tempo_lane.rs:48 tick_at` | trunc px→tick, `snap_tick` nearest, clamp | — |
| `daw-ui/piano_roll.rs:2787 x_to_tick`, `timeline.rs:4196 pointer_tick` | px/`px_per_tick` | Round to nearest tick |
| `daw-engine/export.rs:279/291` | `tick_to_sample` bounds; `round(tail_secs*sr)` | sr clamp 8000..192000; tail clamp 0..10 s |
| `daw-engine/tempo_clip.rs:29 spans` | `tick_to_sample` start/end; `round(src_frames*frac)` | Per tempo segment |
| `daw-engine/graph.rs:1603 audio clips` | `tick_to_sample` start/end/fades per chunk | src_pos float ratio, Hermite interp |
| `daw-engine/clap_host.rs:1678 transport_event` | `sample_to_tick_f64/960`; secs=`sample/sr` | Bar = `floor(beats/beats_per_bar)` |
| `daw-engine/audio_input.rs:262 MonitorFeed` | step=`in_sr/out_sr`, drift ±0.1% prop. to backlog error | Resample+drift **monitor only** |
| `daw-plugins/delay.rs:93`, `reverb.rs:88/137`, `chorus.rs:83` | ms×sr (float) | No tempo sync; reverb comb scale rounds |

## Findings

### P2 — `tick_delayed_by` returns the loop-end tick when the delay is a whole number of loops behind

- **Where:** `crates/daw-engine/src/sequencer.rs:359-362` (consumers `graph.rs:411,434`)
- **Confidence:** Verified — read the code path; existing test at `sequencer.rs:716-733` covers delay 300 and 50 but not delay ≥ loop length with zero remainder.
- **Reachable path:** Playing with loop on → any track/stage automation read behind plugin latency (`apply_automation`, `graph.rs:410-434`) calls `tick_delayed_by(delay)` each 256-frame chunk. Needs `delay > playhead−loop_start` and `(delay − (playhead−start)) % loop_len == 0` at a chunk start.
- **Impact:** That chunk reads automation at the loop-end tick instead of loop-start — e.g. a volume ramp over the loop jumps from its start value to its end value for 256 frames (5.3 ms @48 kHz), once per loop at the congruence sample.
- **Numeric example:** Existing test params: sr 9600, 120 BPM (5 samples/tick), loop ticks 480..1440 (samples 2400..7200), playhead tick 490 (sample 2450, pos-in-loop 50). Delay 4850 (=50+4800, exactly one loop + pos): code `behind=(4850−50)%4800=0`, `sample=end−0=7200` → tick **1440**. Expected wrapped sample 2400 → tick **480**. Delay 300 correctly gives 1390 both ways. Before fix: 1440. After fix (`behind==0 → start`): 480.
- **Fix direction:** In the wrap branch, `sample = if behind == 0 { start } else { end - behind }`. Add test extending `delayed_ticks_wrap_to_the_loop_end_just_after_the_loop_restarts` with delays 4850 and 9650 at playhead 490 expecting 480.

### P2 — Count-in is frozen at one scalar BPM while tempo edits and the UI flash move on underneath it

- **Where:** `crates/daw-engine/metronome.rs:83-92`, caller `graph.rs:1255-1259`; flash/leftover recompute `daw-ui/recording.rs:158-166,182-188`; tempo field ungated `daw-ui/transport.rs:528-544`, applied live at `main.rs:1879-1883`.
- **Confidence:** Likely — frozen `beat_samples`, scalar `sequencer.bpm()` (=`bpm_at_sample(playhead)`, `sequencer.rs:184-187`), live-recomputed flash, and ungated BPM drag during count-in are all read directly. Whether musical pre-roll *should* follow the tempo map segment before the playhead is a design judgement (see example).
- **Reachable path:** Stop/record with count-in → during the 2–8 s count-in, drag the transport BPM (Play/Loop are disabled while counting, `transport.rs:258-259,433-434`; the BPM DragValue is not) or drag a tempo-lane point (`timeline.rs` tempo_changed → `main.rs:2065-2067`). Engine clicks keep the frozen beat; UI flash uses the new `bpm_at_tick(start_tick)`; playback then starts at the new tempo.
- **Impact:** Click train, flashing record button, and the music disagree; the performer is launched at the wrong pulse.
- **Numeric example:** Count-in 1 bar 4/4 at 120 BPM, 48 kHz: beat=24,000 samples (0.5 s). User drags BPM to 60 after 2 clicks (1.0 s): remaining 2 clicks still land 0.5 s apart, flash now periods at 1.0 s, first musical beat is 1.0 s — last count-in interval is half the musical beat (500 ms error). Related pre-roll case: playhead tick 3840 with map 120→60 at tick 2880 — the 4 preceding beats truly span 24,000+24,000+48,000+48,000 = 144,000 samples (3 s), but clicks use `bpm_at_sample(3840)=60` for all four (192,000 samples, 4 s).
- **Fix direction:** Either disable tempo edits (transport + tempo lane) while a count-in is pending, or restart the count-in at the new tempo; and drive `count_in_beats_left`/`count_in_flash` from engine state (`telemetry.count_in_beats_left`) rather than a recomputed wall-clock guess. Decide and document whether pre-roll clicks should integrate the tempo map backwards from `start_tick` (then `start_count_in` needs the `TempoMap`, not a scalar BPM).

### P2 — Recorded MIDI timestamps never wrap in the loop; re-enabling the loop mid-take misplaces notes by one loop

- **Where:** `crates/daw-ui/recording.rs:922-934` (`heard_tick`); loop is disabled at record start (`recording.rs:349`) and restored on stop (`recording.rs:398-400`), but can be re-enabled mid-take via timeline/piano-roll ruler (`timeline.rs:2403-2411` LoopNew sets `enabled=true`; LoopEdge `timeline.rs:2375-2385`) → engine command `main.rs:2085-2089`. The transport loop toggle *is* gated (`transport.rs:433-434`), the rulers are not.
- **Confidence:** Likely — missing wrap in `heard_tick` is verified code; reachability needs a loop change during the take plus an event whose extrapolation window crosses the boundary.
- **Reachable path:** Record (loop auto-disabled) → Shift+drag a new loop on the timeline ruler → engine loops during the take → hardware/QWERTY note timestamps near each wrap are mapped by linear extrapolation from the last telemetry, crossing the loop end instead of wrapping.
- **Impact:** Notes played just after the wrap are stamped one loop-length late (placed after the loop end in the recorded clip); the audio-take first-drain trim (`recording.rs:594-603`) shares the same function.
- **Numeric example:** Loop ticks 0..15360 @120 BPM/48 kHz = samples 0..384,000. Telemetry playhead 383,900 published 200 frames ago, block 0 for clarity: `heard = 383,900+200 = 384,100` → linear `sample_to_tick` = tick **15364**. Wrapped sample is 100 → tick **4**. Error = 15,360 ticks = 2.0 s of song position. Before fix: 15364. After fix (wrap heard sample into `[loop_start,loop_end)` first): 4.
- **Fix direction:** In `heard_tick`, wrap the extrapolated sample with the project's loop region (tempo-map loop samples) when `t.loop_enabled`, mirroring `wrap_sample_in_loop`; also gate ruler loop edits while recording, matching the transport toggle.

### P3 — A NoteOn exactly at the loop-end tick never fires while looping (semantics unverified)

- **Where:** `crates/daw-engine/src/sequencer.rs:442-445` (inner loop breaks at `ev_sample >= seg_end`), `:493-512` (loop-end drain fires NoteOffs, silently consumes NoteOns).
- **Confidence:** Unknown — the behaviour is verified code; whether tick==loop_end should be identified with loop_start (cyclic) or treated as outside `[start,end)` is a design decision the checklist only hints at ("events exactly at loop end fire once"). NoteOff at loop end fires once (existing test `sequencer.rs:736-779`, offset 5000).
- **Reachable path:** Loop 480..1320 ticks @8000 Hz, map 120→60 at 960 (existing test setup): loop samples 2000..7000. A note starting at tick 1320.
- **Impact:** If cyclic identification is intended, that note is silent on every loop pass (consumed by the drain each pass, reset by resync).
- **Numeric example:** NoteOn tick 1320 → sample 7000 = loop end. Expected (cyclic): fires at wrap, offset 5000 in the 9001-frame test buffer. Actual: 0 firings per pass. NoteOff at the same tick fires at offset 5000 today.
- **Fix direction:** Decide semantics; if cyclic, fire NoteOns with `ev_sample == loop_end_sample` in the drain (they start exactly at the wrap) and add a test next to `loop_crossing_a_tempo_change_splits_chunks_and_repeats_midi_on_exact_samples`. If exclusion is intended, document it at `sequencer.rs:493`.

### P3 — Snap convention depends on gesture: creation floors, move/quantize/ruler round to nearest

- **Where:** Floor: `piano_roll.rs:1713,1771`, `timeline.rs:1370,1922,4329`, `media.rs:138`, `main.rs:2354`. Nearest: `piano_roll.rs:1331` (quantize), `:1856-1859` (move), `:1951,1955` (ruler loop), `timeline.rs:1976` (move), `:2074` (trim), `:2363` (loop edge, after truncating px→tick at `:2364`), `tempo_lane.rs:49-52`.
- **Confidence:** Verified — all sites read.
- **Impact:** The same pointer position produces different ticks depending on the gesture; quantize can move a just-drawn note one grid step.
- **Numeric example:** Grid 240 (1/16). Raw tick 400: create → `snap_tick_floor` = **240**; move/quantize → `snap_tick` = **480**. Tie raw 360: create 240, quantize 480. Difference 240 ticks = 125 ms @120 BPM, 250 ms @60 BPM.
- **Fix direction:** Pick and document one convention per gesture class (cell-floor for creation is defensible; then quantize/move of a created note should be stable under Q). Add a unit test pinning create-then-quantize idempotence at raw 360/400.

### P3 — No triplet grid and no swing anywhere

- **Where:** `daw-core/time.rs:112-149` (`GridDivision` = Bar/Beat/1/8/1/16/1/32/Off only); repo-wide grep for `swing|triplet|shuffle` in `crates/` returns zero matches. No Ctrl/Cmd snap-bypass either (snap-off is only the `Off` division; piano-roll minimums still apply, see next finding).
- **Confidence:** Verified absence.
- **Impact:** Triplet parts cannot be snapped or quantized on-grid; swing must be hand-placed tick by tick.
- **Numeric example:** Eighth-triplet = 320 ticks. Nearest available grids: 240 (error 80 ticks = 41.7 ms @120 BPM, 83.3 ms @60) or 480 (error 160 ticks).
- **Fix direction:** Add `EighthTriplet`/`SixteenthTriplet` (320/160 ticks) to `GridDivision::ticks` and, if swing is wanted, a swing offset applied at quantize time only (not at scheduling, so playback ticks stay canonical).

### P3 — Fixed 60-tick minimum note/clip durations are not tempo- or snap-scaled

- **Where:** `recording.rs:257,279,432,797` (`max(60)`), `piano_roll.rs:1496` (`snap_step.max(60)`), `timeline.rs:2079` (`snap_step.max(60)`).
- **Confidence:** Verified.
- **Impact:** At low BPM the floor stretches short notes several-fold; with snap Off (step=1) the piano roll still cannot create a note under 60 ticks.
- **Numeric example:** A 40 ms note @20 BPM is 12.8 ticks → recorded as 60 ticks = 187.5 ms (4.7×). The same floor is 31.25 ms @120 BPM and 12.5 ms @300 BPM.
- **Fix direction:** Express the minimum in seconds (e.g. 15 ms → ticks via current BPM) or drop it to 1 tick when snap is Off; keep a small absolute floor to avoid zero-length notes.

### P3 — `Sequencer::set_bpm` silently no-ops on non-constant tempo maps

- **Where:** `crates/daw-engine/src/sequencer.rs:126-136` (doc says "constant project's tempo"; returns without change otherwise). Production UI never sends `Command::SetBpm` — it sends `SwapTempoMap` (`main.rs:713-715`) — so this is unreachable from the UI today; only engine tests/API callers hit it.
- **Confidence:** Verified (code + caller grep: `SetBpm` senders are tests only).
- **Impact:** Silent failure for any future/API caller: tempo and playhead unchanged, no signal.
- **Numeric example:** Map 120@0, 60@960; playhead tick 1920 @48 kHz = sample 72,000 (24,000 + 48,000). `set_bpm(120)`: actual playhead stays 72,000 and BPM at playhead stays 60. A caller expecting a base-tempo change gets neither.
- **Fix direction:** Either remove `Command::SetBpm`/`set_bpm` or make the non-constant case rescale via the same anchor logic as `swap_tempo_map`. At minimum return/log.

### P3 — Drift-following exists only on the monitor path and only to ±0.1 %; recorded takes have no drift compensation

- **Where:** `crates/daw-engine/src/audio_input.rs:227-310` (`MONITOR_DRIFT_CORRECTION=0.001`, proportional-to-backlog correction, skip-to-prime past max backlog); take path is raw: `recording.rs:568-614` drain + `:683-689` placement at nominal input rate.
- **Confidence:** Unknown — caps and formulas are verified code; actual drift rates of user devices were not measured (no device in this audit). Labelled hypothesis for real-world magnitude.
- **Impact:** (a) Monitor: input clock faster than +0.1 % → periodic drops. (b) Takes: input/output clock mismatch stretches the take against the song grid increasingly over long recordings.
- **Numeric examples:** (a) +0.2 % drift @48 kHz = 96 excess frames/s; backlog 256→1024 fills in 8 s, then ~768 frames (16 ms) are skipped, repeating. (b) +100 ppm over a 60 s take = 288 samples (6 ms) end misalignment; +500 ppm = 1,440 samples (30 ms).
- **Fix direction:** Measure the realised in/out ratio during recording (e.g. from monitor backlog trend or input timestamps) and resample/compansate the take, or surface dropped/drifted frames in the take status the way dropped frames already are (`recording.rs:707-712`).

### P3 — `Project::sanitized()` does not clamp tick fields; plain multiplication/addition sites can overflow on extreme values

- **Where:** `crates/daw-core/src/model.rs:970-1196` (BPM clamped `:1010`, signature max(1) `:1013-1015`, loop-end repaired `:1016-1022`, lengths `max(1)` — but clip/note/audio `start_tick`, note `duration_ticks` beyond `max(1)`, marker ticks, tempo-point ticks and loop start are unbounded). Plain arithmetic reachable from such values: `model.rs:1577` (`bars * bar_ticks` in `import_midi`), `model.rs:1941` (`note.start_tick + shift` in `join_clips`), `daw-ui/clipboard.rs:356` (`end.div_ceil(bar) * bar` in `paste_notes`), `recording.rs:449-450` (`bars * bar_ticks`).
- **Confidence:** Likely — sanitizer gaps verified by reading; overflow consequences are arithmetic facts, reachable only via hand-edited/corrupt project JSON (or a crafted import), i.e. the file `sanitized()` exists to defend against.
- **Impact:** Mostly absurd display positions (f32 px math, `as u32` bar counts truncate — `main.rs:2832`); in debug builds the plain `*`/`+` sites panic, in release they wrap to small ticks and misplace clips.
- **Numeric example:** `paste_notes` with `end = u64::MAX` (via saturating add): `new_length = (MAX.div_ceil(3840)) * 3840` overflows u64 (wraps in release, panics in debug) instead of saturating. Similarly `import_midi` with `length_ticks = u64::MAX`: `bars = MAX.div_ceil(3840)`, `bars*3840` overflows.
- **Fix direction:** Clamp tick fields in `sanitized()` to a sane song bound (e.g. ≤ 2^31 ticks) and convert the plain sites to `saturating_mul`/`checked_add` with rejection.

### P3 — MIDI export silently clamps VLQ deltas and mis-encodes non-power-of-two denominators

- **Where:** `crates/daw-core/src/midi.rs:218` (conductor delta `.min(0x0fff_ffff)`), `:267-270` (note delta clamped, `prev_tick` still set to the true tick so all following events shift); `:194` (`denom_pow = trailing_zeros(denominator)`).
- **Confidence:** Verified code; realistic reachability is low (needs >38 h gaps or hand-edited signatures — UI signatures are 4/8 denominators only, `transport.rs:89-98`; import ignores time-signature meta entirely, `midi.rs:90-137`).
- **Impact:** Exported file's absolute timing is permanently shifted after a clamped gap; exported meter is wrong for odd denominators, and a round-trip loses the signature regardless.
- **Numeric example:** Tempo point at tick 300,000,000: delta written 268,435,455, error 31,564,545 ticks = 32,880 beats = **4.57 h @120 BPM** — every later event in that track plays that much earlier than the project. Denominator 6 → `trailing_zeros=1` → exported as `/2`; denominator 3 → `/1`.
- **Fix direction:** Split long deltas into multiple events (padding with no-ops/meta) or error; encode denominator only when it is a power of two, else omit/error. Note import should at least warn that time signature is dropped.

### P3 — `ticks_per_beat` truncates for denominators that do not divide 3840

- **Where:** `crates/daw-core/time.rs:43-46`.
- **Confidence:** Verified math; unreachable via the UI signature menu (denominators 4 and 8 only), reachable via hand-edited JSON (sanitizer only applies `max(1)`).
- **Impact:** Bar lines, metronome accents and loop-by-bar edits drift from the quarter-note tempo grid cumulatively.
- **Numeric example:** Denominator 7: `3840/7 = 548` (true 548.57). A 4-beat bar is 2192 ticks instead of 2194.3 — off by −2.3 ticks/bar, −230 ticks after 100 bars (12 ms @120 BPM... in ticks: 230 ticks ≈ 0.12 s @120).
- **Fix direction:** Restrict sanitized signatures to the supported set (denominators 4/8, or powers of two), or compute bar positions from fractional beats (`tick * denom / (3840*num)` style) instead of a truncated ticks-per-beat.

## Checked OK

- **Core conversions:** `tick_to_sample`/`sample_to_tick[_floor]` round-trip monotonically at all tested BPMs/rates including 20/300 BPM extremes and `u64::MAX` anchors (`tempo.rs:402-470` tests pass). Rounded-boundary anchoring in `TempoMap` is consistent between `bpm_at_sample`, `sample_to_tick*` and `next_change_sample`, including shared-sample last-change-wins (`tempo.rs:375-388`).
- **Loop segmentation:** `next_loop_segment` exact-end, multi-wrap and past-end cases tested (`time.rs:466-541`); sequencer zero-drift over 10 loops with prime block size 317 tested (`sequencer.rs:871-914`, passes).
- **Tempo edits mid-playback:** `swap_tempo_map` anchor logic and dispatched-note retention tested (`sequencer.rs:781-815`); BPM drag sweep never double/dupe-triggers (`sequencer.rs:916-989`). Audio clips keep exact `duration_secs` across tempo edits and moves (`model.rs:2171-2201`), including across a tempo point inside the clip.
- **Metronome playback clicks** (not count-in) follow tempo changes per-beat via `tick_to_sample` with no cumulative drift (`metronome.rs:295-336`, passes).
- **Follow-tempo clip rendering** splits spans at tempo boundaries with exact frame totals (`tempo_clip.rs:164-183`, passes); non-follow clips keep source speed in `graph.rs:1647` regardless of tick length.
- **BPM clamping at every entry found:** transport DragValue range (`transport.rs:532`), tempo lane editor/drag (`tempo_lane.rs:106-107,200-201`), tap tempo (`transport.rs:109`), sanitizer (`model.rs:1010`), MIDI import (`midi.rs:94`), `import_midi` adoption (`model.rs:1561`), `TempoMap::new/constant`, `Sequencer::set_bpm`. Negative BPM clamps to 20 (non-finite → 120) via `clamp_bpm`.
- **Zero sample rate:** every conversion returns 0/None/base-BPM (`time.rs:186-242`, `tempo.rs:390-399` test passes); sample-rate changes rescale the playhead proportionately (`sequencer.rs:109-123`).
- **Sample-accurate scheduling:** sequencer splits chunks at event samples, tempo boundaries and loop ends (`sequencer.rs:402-517`); CLAP transport info uses fractional tick position and per-sample BPM (`clap_host.rs:1669-1711`). No swing exists to apply at the wrong point (see P3 absence).
- **Recording placement (non-loop case):** MIDI timestamps map through `heard_tick` with block+latency correction (tested `recording.rs:960-985`); audio takes trim to the start tick on first drain and derive clip length via the tempo map at the *input* rate (`recording.rs:594-603,683-689`); record offset converts ms→frames with round (`recording.rs:864`, tested).
- **Export lengths:** bounds from tick ranges, frames from `tick_to_sample` (rounded once per bound), tail rounded (`export.rs:272-291`); loop-region export pre-rolls from song start and discards `start+latency` (`export.rs:390-391`); full-song end is the max clip end (`export.rs:61-81`).
- **Overflow hygiene (main paths):** `snap_tick` uses u128 and saturates; clip/note end math in `compile_sequence` is saturating (`model.rs:2066-2073`); `next_loop_segment`, wrap helpers and event scheduling use saturating adds. Exceptions are the P3 extreme-value sites above.
- **Tests run:** daw-core 56/56, daw-engine timing subset 14/14, daw-ui transport+recording 6/6 (exact commands in header).

## Not checked

- No listening/device verification: count-in feel, monitor drift behaviour on real clocks, recorded-take alignment by ear, and CLAP plugin transport perception were not exercised.
- No GUI interaction was driven; drag/snap/count-in findings are code-path-proven, not mouse-proven.
- `cargo fmt --check`, `cargo clippy`, and the full workspace test suite were **not** run; only the three targeted test commands above. Feature-gated backends (`asio`, `jack`, `pipewire`, `realtime*`) were not compiled.
- Skim-read files (listed in Files read) were not line-by-line audited for timing; timing-relevant content there was covered by repo-wide greps for conversion/snap/loop/BPM symbols.
- Prior untracked `DEEP_ANALYSIS-2026-12-08*.md` files were not read for claims (only `git status` recorded); nothing in this report depends on them.

## Tests to add

1. `tick_delayed_by` with delay = pos + k·loop_len for k=1,2 (expect loop-start tick) — regression for P2-1.
2. Count-in with a tempo edit mid-count-in and with a tempo point inside the pre-roll span; pin whichever semantics is chosen (P2-2) — clicks should match the documented rule sample-exactly.
3. `heard_tick` across a loop wrap with `loop_enabled=true` telemetry (expect wrapped tick) — P2-3; a recording-session test that loop edits during recording are either gated or wrap-correct.
4. Loop-end NoteOn semantics: note at exactly loop-end tick under looping playback (pin fire-once-at-wrap or never, per decision) — P3 loop-end.
5. Snap idempotence: create at raw 360/400 on a 240 grid, then quantize — assert no move (or document the move) — P3 snap.
6. 60-tick floor at 20 BPM for recorded/piano-drawn notes (assert duration in ms, not ticks) — P3 minimums.
7. `set_bpm` on a non-constant map: assert the chosen behaviour (rescale or error) instead of silence — P3 set_bpm.
8. Sanitizer extremes: clip at `u64::MAX-10`, `paste_notes`/`import_midi`/`join_clips` at extreme ticks — assert saturating/clamped results, no panic in debug — P3 extremes.
9. MIDI export with a >2^28-tick gap and a 6/8→3/8 signature change — assert delta splitting and meter encoding — P3 MIDI export.
10. MonitorFeed with synthetic +0.2 % drift input — assert bounded backlog behaviour is documented/tested (drop count), and a take-drift simulation at +200 ppm over 60 s — P3 drift.
