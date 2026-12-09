# OverDAW Deep Analysis — 2026-12-08 — 02 Timing & Tempo Math

- **Mode / scope:** `subsystem:timing-tempo` (checklist 2), independent adversarial re-audit of HEAD `9dbdb8e`. Deep: `daw-core/{time,tempo,intervals,model}` timing/retime/loop fields; `daw-engine/{sequencer,tempo_clip,metronome,graph,export,audio_file,audio_input}` scheduling; `daw-ui/{transport,tempo_lane,recording,media,timeline,piano_roll,track_render,clip_edit,clipboard}` snap/tempo/loop/record math.
- **Tree:** `9dbdb8e` "Review fixes: contain status pill width, viewport-based dialog scroll heights", branch `polish/m3-ui-followups`. `git status --short` at intake and at write time: untracked `.opencode/`, prior `DEEP_ANALYSIS-2026-12-08*.md` analyses, and `audit/`. No tracked file changed by this audit.
- **Commands run:** **none — parent owns build gates and the shared `target/`**. This audit used read-only `git`/`rg`/`find`/`wc` and an independent Python replica of the exact `time.rs`/`tempo.rs`/sequencer formulas for numeric probing (400,000 random tick↔sample conversions across 8–192 kHz and 20–300 BPM: 0 mismatches at realistic rates; a second probe found ±1 tick only above tick 9×10¹⁵, discussed in P3). No `cargo` command, no test execution.
- **Metrics:** not run (`scripts/metrics.ps1` is Windows-oriented and was outside this agent's read-only remit). Inventory: 60 `.rs` files, 47,419 lines; all are listed with depth in “Files read”.

## Executive summary

The core conversion layer is genuinely strong: nearest-sample tick↔sample conversion, rounded tempo-boundary anchoring, monotone round-trips at every realistic rate, and zero-drift loop segmentation all held up under independent probing. No P0 and no new P1 was found. The real risks are at feature seams where tempo and rendered audio meet: **freeze/bounce audio is retimed as fixed-speed audio after a tempo edit, so a frozen track plays at the old tempo against the new grid (new P2)**; the known `tick_delayed_by` modulo-zero automation spike, count-in BPM freezing, and loop re-enable during a take remain unfixed; and **WAV export never checks `latency_capped`, so an over-long plugin chain exports misaligned without a warning (new P2)**. Snap/triplet gaps and fixed 60-tick minimums remain polish-level. Most important next fix: make frozen/bounced audio follow tempo (or invalidate it on tempo edits), then the two-line `tick_delayed_by` guard.

## Conversion map (re-derived, not trusted)

PPQ = 960 (`time.rs:7`); `clamp_bpm` = non-finite→120, else 20..=300 (`time.rs:176-181`). “Round” is `f64::round` (half away from zero) then `as u64` (saturating).

| Site | Formula | Rounding / guards |
|---|---|---|
| `time.rs:201 tick_to_sample` | `tick*sr*60/(bpm*960)` | Round; sr 0→0; BPM clamped |
| `time.rs:216 sample_to_tick` | `sample*bpm*960/(sr*60)` | Round; sr 0→0 |
| `time.rs:231 sample_to_tick_floor` | same | Floor |
| `time.rs:185 samples_per_beat/_tick` | `sr*60/bpm`, `/960` | f64; sr 0→0 |
| `time.rs:246 sample_to_beat_f64` | `sample/samples_per_beat` | **ignores tempo map**; no production callers found |
| `time.rs:257 tick_to_musical_position` | div/mod by signature ticks | bar/beat `as u32` then saturating_add |
| `time.rs:43 ticks_per_beat` | `(960*4)/denominator` | **integer truncation** for non-divisors |
| `time.rs:287/297 wrap_tick/sample_in_loop` | `start+((x-start)%len)` | invalid/pre-loop → identity |
| `time.rs:324 next_loop_segment` | split at loop end | exact-end → `hit_loop_end=true`, cursor=start |
| `time.rs:153 snap_tick` | `(tick+step/2)/step*step` | u128, saturates u64::MAX; step≤1 identity |
| `time.rs:167 snap_tick_floor` | `(tick/step)*step` | Floor |
| `time.rs:125 GridDivision::ticks` | Bar/Beat sig-relative; 480/240/120 fixed | no triplet divisions |
| `tempo.rs:174 TempoMap::tick_to_sample` | legacy round ≤ first change; else `round(first+elapsed*sr)` | unrounded elapsed, rounded once |
| `tempo.rs:185 sample_to_tick` | rounded boundary anchor + `round(offset)` | clamped ≤ next change tick |
| `tempo.rs:199 sample_to_tick_floor` | anchor + `floor(offset)` | clamped ≤ next−1 |
| `tempo.rs:212 sample_to_tick_f64` | anchor + fractional offset | clamped ≤ next tick |
| `tempo.rs:115/124 bpm_at_tick/sample` | partition_point | sample version uses rounded boundaries |
| `tempo.rs:138/146 tick_to_seconds(_f64)` | first-change time + segment elapsed | f64; `_f64` clamps/non-finite |
| `tempo.rs:157 seconds_to_tick` | segment by elapsed ≤ s, `round(offset)` | saturating add |
| `tempo.rs:223 next_change_sample` | `round(unrounded start)` | strictly after argument |
| `midi.rs:311 rescale_tick` | `src*960/src_ppq` | round per absolute tick |
| `midi.rs:192/216 export us/beat` | `round(60e6/bpm)` | base to u24; points normalized |
| `sequencer.rs:109 set_sample_rate` | `playhead*new/old` | round; max(1) rate |
| `sequencer.rs:126 set_bpm` | `playhead*old/new` | round; constant maps only |
| `sequencer.rs:140 swap_tempo_map` | nearest tick ± `round(offset*old/new)` | ratio at tempo_tick |
| `sequencer.rs:344 tick_delayed_by` | wrap at loop end; `end−((delay−pos)%len)` | **modulo zero → loop end (P2-2)** |
| `sequencer.rs:442/493` event dispatch | split at event sample; loop-end drain | NoteOffs only drained |
| `metronome.rs:83 start_count_in` | `tick_to_sample(tpb,bpm,sr)*beats` | scalar BPM, saturating |
| `metronome.rs:176 playback clicks` | `tick_to_sample(beat*tpb)` per beat | no cumulative error |
| `graph.rs:1603 audio clips` | tick start/end/fades per chunk; source ratio | per-chunk rounding |
| `graph.rs:1710 schedule query` | `sample_to_tick_floor(sub_start)−1 .. +2` | rounding pad |
| `recording.rs:922 heard_tick` | `playhead + elapsed*sr − block − latency` | **no loop wrap (P2-4)** |
| `recording.rs:683 finish_audio_take` | `sample_to_tick(tick_to_sample(start,@input sr)+frames)−start` | round both ways |
| `media.rs:234 audio import length` | `seconds_to_tick(tick_to_seconds(tick)+duration)` | round |
| `track_render.rs:194 freeze length` | `seconds_to_tick(duration)`, +1 if short | round then ceil-fix |
| `transport.rs:102 tap_tempo` | `60/avg(last ≤5 intervals)` | clamp 20..300 |
| `transport.rs:1022 format_clock` | `round(tick_to_seconds*1000)` | saturating |
| `transport.rs:413 loop fields` | start floor, end div_ceil | sub-beat end rounds up |
| `transport.rs:797 overview seek` | `round(frac*total_ticks)` | frac 1.0 reaches total_ticks |
| `tempo_lane.rs:48 tick_at` | trunc px→tick, `snap_tick`, clamp to [step, canvas] | — |
| `piano_roll.rs:2787 x_to_tick` | px / px_per_tick | round |
| `timeline.rs:4196 pointer_tick` | px / px_per_tick | round |
| `export.rs:279/291` | `tick_to_sample` bounds; `round(tail*sr)` | sr 8k..192k; tail 0..10 s |
| `export.rs:383-391` | skip `start+output_latency`; stopped tail `tail+latency` | no `latency_capped` check (P2-5) |
| `clap_host.rs:1678 transport_event` | `sample_to_tick_f64/960`; secs=`sample/sr` | bar = floor(beats/beats_per_bar) |

## Findings

### P2-1 — Freeze/bounce audio is retimed as fixed-speed audio, so tempo edits make it drift

- **Where:** `crates/daw-ui/src/track_render.rs:206-218` (freeze creates an `AudioClip` with `follow_tempo: false`, line 213), `:243-249` (bounce uses `add_audio_clip`, whose default is also `follow_tempo:false`), `crates/daw-core/src/model.rs:415-440` (`AudioClip::retime` keeps `duration_secs`, recomputes tick length from the **new** tempo), `:880-894` (`retime_audio_for_tempo` includes `track.frozen` in the retime chain).
- **Confidence:** Verified — every step read; audible outcome Likely (needs a listen, but the arithmetic is exact).
- **Reachable path:** Right-click a track → Freeze/Bounce (or Track Inspector → Freeze) → drag the transport BPM or add/move a tempo point (`main.rs:1879-1883`, `timeline.rs:2064-2067`). `swap_tempo_map` moves the playhead but the frozen/bounced clip is treated as imported audio and only its tick length is rescaled to keep its wall-clock seconds.
- **Impact:** The frozen/bounced track no longer matches the project. At 120→60 BPM it plays the old 120-BPM performance at 1× while the rest of the project runs at 60, i.e. twice as fast musically; it also ends early. Any export made after the tempo edit bakes the misaligned mix. The same track unfreezes correctly, so the error is silent while frozen.
- **Numeric example:** 4-bar 4/4 song at 120 BPM = 8.0 s / 15,360 ticks. Freeze with the default 1.5 s export tail renders 9.5 s; frozen clip length = `seconds_to_tick(9.5)@120` = **18,240 ticks** (4.75 bars). Change BPM to 60: `retime` keeps 9.5 s and sets length = `seconds_to_tick(9.5)@60` = **9,120 ticks** (2.375 bars), while the project’s 4 bars now take 16 s. The frozen audio’s 4 bars of material play in 9.5 s = **2× the project tempo**, then stop 6.5 s before the MIDI tracks. A bounce of the same track behaves identically.
- **Fix direction:** Mark frozen/bounced clips `follow_tempo: true` when committing the render (the render already reflects the tempo map, and stretching preserves the musical span), or block/invalidate freeze while a tempo edit is possible and prompt “Unfreeze to change tempo”; at minimum show a stale badge and warn on export. Test: freeze 4 bars @120, change to 60, assert the frozen clip’s `tick_to_seconds(length)` equals the rendered musical span (16 s, 15,360 ticks) rather than 9.5 s/9,120 ticks, and compare a live render against a fresh engine.

### P2-2 — `tick_delayed_by` returns the loop-end tick when the delay is a whole number of loops behind

- **Where:** `crates/daw-engine/src/sequencer.rs:344-363`; the modulo branch is line 359, `let behind = (delay - (self.playhead_sample - start)) % (end - start);` and line 360 uses `sample = end - behind`. Consumers: `graph.rs:411` (fader/pan) and `graph.rs:434` (plugin parameter lanes), called per 256-frame automation chunk (`graph.rs:390-451`, `1021-1035`).
- **Confidence:** Verified — code path read; the existing test (`sequencer.rs:716-733`) covers delays 300 and 50 but not a delay that lands exactly on a loop multiple.
- **Reachable path:** Play with a loop; any track/return with automation and a plugin latency (or chain) whose reported delay satisfies `delay = pos_in_loop + k·loop_len` at a 256-frame chunk boundary. Fader delay is `max track latency (+ max return latency for returns)` (`graph.rs:399-409`); stage delay for insert `n` is upstream chain latency (`graph.rs:423-434`).
- **Impact:** For that chunk, the automation lane is read at the loop-end value instead of the loop-start value. A ramp/curve jumps to its end value for 256 frames (5.33 ms at 48 kHz), once per loop at the congruence sample; with a short loop and large latency this can recur every pass.
- **Numeric example:** At 9,600 Hz / 120 BPM / 960 PPQ one tick = 5 samples; loop ticks 480..1,440 = samples 2,400..7,200; playhead tick 490 = sample 2,450 (pos 50). Delay 4,850 = 50 + 4,800 (exactly one loop + pos): `behind = (4,850−50) % 4,800 = 0`, so code returns `sample = 7,200` → tick **1,440** (loop end). The audio at that stage is from the loop start, so expected is sample 2,400 → tick **480**. Delay 300 correctly returns tick 1,390.
- **Fix direction:** `let sample = if behind == 0 { start } else { end - behind };` and add test delays `pos + k·loop_len` (4,850 and 9,650 at playhead 490) expecting 480. This is the prior A2 P2-1, still open.

### P2-3 — Count-in is frozen at one scalar BPM while tempo edits and the UI flash move underneath it

- **Where:** `crates/daw-engine/src/metronome.rs:83-92` (`start_count_in` stores `beat_samples` from a scalar `bpm`), `:145-166` (clicks at fixed `elapsed % beat_samples`), caller `graph.rs:1255-1259` passes `sequencer.bpm()` (BPM at the playhead only); UI flash/leftover recompute uses the live project map (`daw-ui/src/recording.rs:155-165,182-187`), and the BPM DragValue (`transport.rs:528-544`) plus tempo-lane point drags (`timeline.rs:2064-2067`, `tempo_lane.rs:220-236`) are not gated during count-in.
- **Confidence:** Likely — all read; the musical judgement (should pre-roll follow the map segment before the playhead?) is explicit in the prior audit and still applies.
- **Reachable path:** Stop/Record with count-in → during the 2–8 s count-in drag the transport BPM or a tempo-lane point. The engine keeps the original `beat_samples`; the UI flash uses `bpm_at_tick(start_tick)` from the new map; playback then starts at the new tempo.
- **Impact:** Click train, flashing record button, and the music disagree; the performer is launched at the wrong pulse.
- **Numeric example:** One bar 4/4 at 120 BPM, 48 kHz: beat = 24,000 samples. Drag to 60 BPM one second in: the remaining two clicks still land 0.5 s apart (playback starts at 2.0 s), while the UI flash immediately switches to 1.0 s periods — the last count-in interval is half the musical beat (500 ms error). Pre-roll with a 120→60 tempo point at tick 1,920 and playhead 3,840: the four real preceding beats span 24,000+24,000+48,000+48,000 = 144,000 samples (3 s), but `start_count_in` uses `bpm_at_sample(3,840)=60` for all four and schedules 192,000 samples (4 s instead of 3 s).
- **Fix direction:** Either disable tempo edits (transport + tempo lane) during a pending count-in, or restart the count-in at the new tempo and drive `count_in_beats_left`/flash from engine state. If pre-roll should integrate the map backwards from `start_tick`, pass the `TempoMap` into `start_count_in` instead of one BPM. This is prior A2 P2-2.

### P2-4 — MIDI/audio takes are misplaced when a loop is re-enabled mid-take (rulers and Ctrl+L are not gated)

- **Where:** `crates/daw-ui/src/recording.rs:922-934` (`heard_tick` extrapolates a linear sample position and never wraps it into the loop), `:349` (record start disables the engine loop) and `:398-400` (restores it on stop). Re-enable paths that are **not** blocked while `recording.session.is_some()`: timeline ruler Shift+drag `timeline.rs:2403-2411`, piano-roll ruler Shift+drag `piano_roll.rs:1958-1971`, and the “Loop selection” clip action (Ctrl+L / menu) `timeline.rs:3167-3173`; main forwards all of them as `SetLoopEnabled(true)`/`SetLoopRange` (`main.rs:2085-2092`, `2421-2428`). Only the transport loop toggle is disabled while recording (`transport.rs:433-434`). Audio takes are affected too: `capture_audio_input` appends wall-clock frames (`recording.rs:568-614`) and `finish_audio_take` places them contiguously from `start_tick` (`:683-701`), so a wrap splices unrelated song positions into one clip.
- **Confidence:** Likely — missing wrap is verified; reachability requires a loop edit during a take plus an event near the wrap.
- **Reachable path:** Record (loop auto-disabled) → Shift+drag a new loop on either ruler or press Ctrl+L on a selected clip → engine loops during the take → hardware/QWERTY note timestamps near the wrap are mapped by linear extrapolation past the loop end; audio after the wrap is time-shifted in the take.
- **Impact:** Notes played just after the wrap are stamped one loop-length late and land after the loop end; an audio take after the wrap is offset against the song by the loop jump. The audio/WAV is not lost, but the edit is wrong and undo does not fix the timeline placement.
- **Numeric example:** Loop ticks 0..15,360 at 120 BPM/48 kHz = samples 0..384,000. Telemetry playhead 383,900, published 200 frames ago, block 0 for clarity: `heard = 383,900+200 = 384,100` → linear `sample_to_tick` = tick **15,364**; the wrapped sample is 100 → tick **4**. Error = 15,360 ticks = 8.0 s of song position (16 beats at 120 BPM). Audio: if the take began 1.0 s before the wrap, the next 1.0 s of captured audio is appended after it while the song jumped back to the loop start, so post-wrap audio is misplaced by loop length − 1.0 s = 7.0 s in song time.
- **Fix direction:** In `heard_tick`, wrap the extrapolated sample into `[loop_start,loop_end)` using the tempo map when `t.loop_enabled`; for audio, either stop the take at the wrap or record the loop splice and split the clip. Gate ruler loop edits and `LoopSelection` while recording exactly as the transport toggle is gated. Test: recording-session loop edit + telemetry across a wrap; audio take across a wrap should either be gated or split. This is prior A2 P2-3, with the additional Ctrl+L path found here.

### P2-5 — WAV export ignores `latency_capped`, so an over-long plugin chain exports misaligned without warning

- **Where:** `crates/daw-engine/src/export.rs:383` (`output_latency = engine.output_latency_frames()`), `:390-404` (skip and `LatencyChanged` check), `crates/daw-engine/src/graph.rs:245-259` (`latencies()` clamps each side to `MAX_CHAIN_LATENCY = 2×65,536 = 131,072`; `latency_capped()` knows the true chain is longer), `crates/daw-engine/src/clap_host.rs:45,1181` (per-plugin latency ≤65,536 accepted), `graph.rs:1141-1143` publishes the cap flag, `main.rs:1267-1277` warns only in the live UI. Export never reads `latency_capped` (grep: no reference in `export.rs`).
- **Confidence:** Verified code (arithmetic and missing check); reachability Likely — requires a chain whose per-side latency exceeds 131,072 samples.
- **Reachable path:** Mount three insert effects each reporting 65,536 samples of latency (the accepted maximum), or an instrument + two such effects, then Export WAV any range. The live mixer warns “plays early”; export does not.
- **Impact:** Exported audio is not sample-aligned between tracks: the over-long track starts 65,536 samples (1.365 s at 48 kHz) after the compensated tracks, and any range/tail math uses the capped value. The file looks successful and the summary reports the normal duration.
- **Numeric example:** At 48 kHz, 3 × 65,536 = 196,608 samples (4.096 s) of actual insert latency; `MAX_CHAIN_LATENCY` = 131,072 (2.731 s). `latencies()` reports 131,072, other tracks are delayed 131,072, so the long track is 65,536 samples late; `export.rs` skips `start+131,072` and writes the track 1.365 s into the file relative to the others. Tail pass also assumes the capped latency.
- **Fix direction:** Make `render_to_wav` fail with a clear `ExportError` (or extend `ExportError::LatencyChanged`/add `LatencyCapped`) when `engine` reports `latency_capped`, or export with the uncapped sum after pre-allocating sufficient compensation; never silently use the capped number. Test with a mock chain of three 65,536-latency nodes: export must either reject with an actionable message or align sample-exactly.

### P3-1 — A NoteOn exactly at the loop-end tick never fires; semantics still undecided

- **Where:** `crates/daw-engine/src/sequencer.rs:442-445` (inner loop breaks when `ev_sample >= seg_end_sample`), `:493-512` (loop-end drain fires only NoteOffs, then resyncs to loop start). A NoteOn whose tick equals the loop-end tick maps to the same sample and is consumed without dispatch on every pass.
- **Confidence:** Unknown — code is verified; whether a loop-end tick should be identified with the loop start (cyclic) or treated as outside `[start,end)` is a design decision the checklist hints at (“events exactly at loop end fire once”). NoteOffs at that tick do fire once (test `sequencer.rs:736-779`).
- **Reachable path:** Loop ticks 480..1,320 at 8,000 Hz with a 120→60 tempo map (the existing test setup); a note starting at tick 1,320 (sample 7,000).
- **Impact:** If cyclic identification is intended, that note is silent on every pass; a note ending exactly at the loop end is not.
- **Numeric example:** NoteOn tick 1,320 → sample 7,000 = loop end. Expected (cyclic) at wrap, offset 5,000 in the 9,001-frame test buffer; actual 0 firings per pass.
- **Fix direction:** Decide semantics; if cyclic, dispatch NoteOns with `ev_sample == loop_end_sample` in the drain (they start at the wrap) and add a test beside `loop_crossing_a_tempo_change...`. If exclusion is intended, document it at `sequencer.rs:493`.

### P3-2 — Snap convention still depends on gesture; timeline grid is only Bar/Beat/Off; no triplet or swing anywhere

- **Where:** Floor: `piano_roll.rs:1713,1771` (create), `:1496` min length; `timeline.rs:1370` (double-click clip), `:1922` (file drop), `:4329` (paste at playhead), `main.rs:2354` (create MIDI clip), `media.rs:138` (audio import). Nearest: `piano_roll.rs:1331` (quantize), `:1856-1859` (note move), `:1951,1955` (ruler loop); `timeline.rs:1976` (clip move), `:2074` (trim), `:2363-2367` (loop edge), `tempo_lane.rs:49-52`. `GridDivision` has only Bar/Beat/Eighth/Sixteenth/ThirtySecond/Off (`time.rs:112-149`), the timeline menu exposes only Bar/Beat/Off (`timeline.rs:469-490`), the piano roll exposes Beat..1/32/Off (`piano_roll.rs:404-424`), and repo-wide `rg -i 'swing|triplet|shuffle' crates` returns zero matches.
- **Confidence:** Verified — all sites read; absence greps clean.
- **Reachable path:** Draw a note at raw tick 400 on a 240 (1/16) grid, then press Q; clip creation floors to 240 while quantize rounds to 480. The timeline cannot snap to 1/8 or 1/16 at all, only to a beat/bar or `Off`.
- **Impact:** The same pointer position produces different ticks depending on gesture; a just-drawn note can jump one grid step on quantize; arrangement clip edits cannot be snapped to sub-beat musical positions; triplet/shuffle parts must be hand-placed at single ticks.
- **Numeric example:** Grid 240: raw 400 create → `snap_tick_floor` = **240**; move/quantize → `snap_tick` = **480** (difference 240 ticks = 125 ms @120 BPM, 250 ms @60). Eighth-triplet = 320 ticks; nearest available grids 240/480, errors 80/160 ticks = 41.7/83.3 ms @120 BPM.
- **Fix direction:** Pick and document one convention per gesture class (cell-floor creation is defensible), make quantize/move of a created note stable, and add `EighthTriplet`/`SixteenthTriplet` (320/160 ticks) plus a swing offset applied only at quantize time (not at scheduling). Add a timeline grid menu with the same divisions as the piano roll. Prior A2 P3-4/P3-5, still open; the timeline menu restriction is an additional finding.

### P3-3 — Fixed 60-tick minimum note/clip durations are not tempo- or snap-scaled

- **Where:** `recording.rs:257,279,432,797` (`duration_ticks.max(60)`), `piano_roll.rs:1496` (`snap_step.max(60)`), `timeline.rs:2079` (`snap_step.max(60)`).
- **Confidence:** Verified.
- **Reachable path:** Record a short MIDI note, draw a short note with snap Off, or trim a clip at low BPM.
- **Impact:** At low BPM the floor stretches short notes several-fold; with snap Off the piano roll still cannot create a note under 60 ticks.
- **Numeric example:** A 40 ms note @20 BPM = 12.8 ticks → recorded as 60 ticks = 187.5 ms (4.7×); the same floor is 31.25 ms @120 BPM and 12.5 ms @300 BPM.
- **Fix direction:** Express the minimum in seconds (e.g. 15 ms converted via the current BPM) or use 1 tick when snap is Off, keeping a small absolute floor to avoid zero-length notes. Prior A2 P3-6.

### P3-4 — Engine tempo/sample-rate setters are silent or index-unsafe; no production UI caller

- **Where:** `crates/daw-engine/src/sequencer.rs:126-136` (`set_bpm` returns without change on any non-constant map), `:109-123` (`set_sample_rate` rescales the playhead but does not resync `next_event_idx`), `graph.rs:1274-1276` is the only production `SetBpm` consumer (UI never sends it; `main.rs:714` sends `SwapTempoMap`). `SetBpm` senders are tests only (`rg`).
- **Confidence:** Verified code + caller grep.
- **Reachable path:** API/test callers only today. A future caller changing base BPM on a tempo-mapped project gets neither a tempo change nor a signal; a future device-rate change (or `AudioEngine` reused at a new rate) can place an already-fired event at the new playhead after double rounding, firing it again one sample late/early.
- **Impact:** Silent failure for any future/API caller; rare duplicate/late event on a rate change.
- **Numeric example:** Map 120@0, 60@960; playhead tick 1,920 @48 kHz = sample 72,000. `set_bpm(120)` leaves playhead 72,000 and BPM-at-playhead 60. For rate 48,000→24,000, event tick 1 sits at old sample 25; if the playhead has just passed it at old sample 26, the new playhead is `round(26×0.5)=13` and the new event sample is `round(25×0.5)=13`, so the already-fired event is at the playhead and will be dispatched again.
- **Fix direction:** Remove `Command::SetBpm`/`set_bpm` or make the non-constant case rescale through `swap_tempo_map`; in `set_sample_rate` resync `next_event_idx` (and chase if needed) or document that it may only be called while stopped with a fresh sequence. Add tests for both. Prior A2 P3-7; expanded with the `set_sample_rate` index invariant.

### P3-5 — Extreme tick values are still not clamped by `sanitized()`; new untrusted loop-field parser overflows in debug builds

- **Where:** `crates/daw-core/src/model.rs:970-1196` clamps BPM, signature, lengths, gains and IDs but not clip/note/audio `start_tick`, note `duration_ticks`, marker ticks, tempo-point ticks or loop start. Plain arithmetic reachable from such values: `model.rs:1576-1577` (`bars*bar_ticks` in `import_midi`), `:1941` (`note.start_tick + shift` in `join_clips`, caller `join_clips`); `daw-ui/clipboard.rs:356` (`end.div_ceil(bar)*bar`), `piano_roll.rs:1403-1414` (`start + offset` in Duplicate), `timeline.rs:3801` (`previous.tick + 1` in automation drag), `main.rs:2832` (`div_ceil(... ) as u32` truncation). **New:** `transport.rs:1053-1073` `parse_loop_start`/`parse_loop_end` do `(bar−1)*beats_per_bar` / `bar*beats_per_bar` on an unbounded parsed `u64`; these run inside the loop `DragValue` custom parsers at `:623-625,642-644`.
- **Confidence:** Verified static arithmetic; reachability needs hand-edited/crafted JSON or typing a huge number into a loop field.
- **Reachable path:** Type `18446744073709551615` into the transport “From” loop field (debug/dev build) → `(u64::MAX−1)*4` overflows and panics at `transport.rs:1065`; release wraps. Or load a JSON project with `clip.start_tick` near `u64::MAX`, then Join clips / Duplicate notes / drag an automation point at that tick.
- **Impact:** Debug-build UI crash from an ordinary text field; release-build silently wrong positions/loop; absurd display values from hand-edited files (f32 px math, `as u32` bars truncate). No memory unsafety.
- **Numeric example:** `parse_loop_start("18446744073709551615", 4)` computes `(18,446,744,073,709,551,614 × 4)` = 73,786,976,294,838,206,456 > u64::MAX; debug panic at the `*`. `paste_notes` with `end = u64::MAX`: `u64::MAX.div_ceil(3840)*3840` overflows instead of saturating. A tick above 2⁵³ also loses exact round-trip: my probe found ±1 tick at tick ≈9.0×10¹⁵ (≈1.5×10⁵ years at 120 BPM / 960 PPQ), so normal sessions are unaffected.
- **Fix direction:** Clamp tick fields in `sanitized()` to a sane bound (e.g. ≤2³¹ ticks) and convert the plain sites to `saturating_mul`/`checked_add`; use `checked_mul`/`saturating_mul` and clamp bar input in `parse_loop_start/end` before converting to f64. Test: u64::MAX tick in each site; typed max bar in both loop fields (debug and release). Prior A2 P3-8, extended with the loop-field parser.

### P3-6 — SMF export still clamps VLQ deltas and mis-encodes non-power-of-two meters

- **Where:** `crates/daw-core/src/midi.rs:218` (conductor delta `.min(0x0fff_ffff)`), `:267-270` (note delta clamped while `prev_tick` advances to the true tick), `:194` (`denom_pow = trailing_zeros(denominator)`); import ignores TimeSignature and CC/pitch-bend (`:90-137`), adoption only for note-less projects (`model.rs:1556-1564`) and clip length rounds against the **existing** meter (`:1566-1578`).
- **Confidence:** Verified code; realistic reachability low (needs >38 h gaps or hand-edited signatures; UI signatures are 4/8 denominators only, `transport.rs:89-98`; import drops the meter).
- **Impact:** After a clamped gap every later event in that track plays earlier than the project; odd meters export as /1 or /2; MIDI import silently loses meter, controllers and channel identity and can make a 3/4 file a 4/4-length clip.
- **Numeric example:** Tempo point at tick 300,000,000: delta written 268,435,455, error 31,564,545 ticks = 32,880 beats = 4.57 h @120 BPM. Denominator 6 → trailing_zeros 1 → exported `/2`; denominator 3 → `/1`. A 3/4 file of 2,880 ticks imported into 4/4 becomes a 3,840-tick clip.
- **Fix direction:** Split long deltas across no-op/meta events or error; encode a denominator only when it is a power of two, else omit/error; on import, preserve meter and warn that CC/bend are dropped. Test with >2²⁸-tick gaps and 6/8→3/8. Prior A2 P3-9 and synthesis P2-6; still open.

### P3-7 — `ticks_per_beat` truncates for denominators that do not divide 3,840

- **Where:** `crates/daw-core/src/time.rs:43-46`; `TimeSignature` numerator/denominator are only `max(1)` in `model.rs:1013-1015` and the sanitizer does not restrict to the UI set (4/8).
- **Confidence:** Verified math; unreachable via the UI signature menu, reachable via hand-edited JSON.
- **Impact:** Bar lines, metronome accents and loop-by-bar edits drift from the quarter-note tempo grid cumulatively.
- **Numeric example:** Denominator 7: `3,840/7 = 548` (true 548.57). A 4-beat bar is 2,192 ticks instead of 2,194.3 — −2.3 ticks/bar, −230 ticks after 100 bars (≈0.12 s @120 BPM).
- **Fix direction:** Restrict sanitized signatures to the supported set (or powers of two), or compute bar positions from fractional beats without a truncated tick unit. Prior A2 P3-10.

### P3-8 — Follow-tempo clips play the previous stretch at the wrong length while a new tempo render is pending

- **Where:** `crates/daw-engine/src/audio_file.rs:469-489`: when `TempoClipRender::new` differs but `pending_tempo` blocks a new request, `build_schedule_for` falls back to `self.tempo_audio.get(&clip.id)` and uses the **stale** buffer regardless of whether its `matches(request)` (line 476-482); the graph then places that fixed-length buffer over the new `start_tick..end_tick` span (`graph.rs:1603-1647`). The test at `audio_file.rs:552-578` asserts only “not silenced”, not correct length.
- **Confidence:** Verified code; audibility Likely during a BPM drag; transient (one worker render).
- **Reachable path:** Follow-tempo audio clip → drag the BPM (each frame requests a new `TempoClipRender`; the worker is single-threaded). While the new stretch renders, the previous buffer is played over the new tick span.
- **Impact:** The clip’s audio runs at the old stretch ratio for the duration of the render; if the new span is longer than the stale buffer (tempo slower), the tail is silent; if shorter, it is cut. After the first change a stale buffer exists, so this is not only a first-load gap.
- **Numeric example:** 4-beat 2.0 s source at 48 kHz = 96,000 frames. At 120 BPM the tick span is 96,000 frames (no render). Change to 60 BPM: required render = 192,000 frames; while pending, a stale 120-BPM 96,000-frame buffer is played over 192,000 frames, so the second half (48,000 frames = 1.0 s) is silent. If the previous render was at 90 BPM (128,000 frames), the last 64,000 frames (1.33 s) are silent.
- **Fix direction:** When a cached render does not `matches(request)`, either stretch the stale buffer to the new target length with a cheap resampler or drop the clip (silence is at least predictable) and surface “stretching…” in the status; alternatively cancel/supersede the in-flight render in the worker so the newest tempo wins. Test: build a 120-render, change to 60 with the worker blocked, assert the schedule either omits the clip or has the new target length.

### P3-9 — Recorded MIDI timestamps use software callback arrival, not the hardware/driver timestamp

- **Where:** `crates/daw-engine/src/midi_in.rs:246-272`: the `midir` callback ignores its `_timestamp_us` and stamps every event with `monotonic_ns()` at callback entry; `daw-ui/recording.rs:922-934` then extrapolates from the last telemetry. There is no input-latency compensation analogous to `output_latency_frames` (only the audio take has `offset_ms`, `recording.rs:863-873`).
- **Confidence:** Unknown — code is verified; actual USB/driver buffering delay was not measured without hardware.
- **Reachable path:** Record MIDI from a USB keyboard/driver that batches or timestamps events (common on Windows/WASAPI or class-compliant USB). Events may be delivered several milliseconds after the physical key press and are stamped at delivery.
- **Impact:** Recorded notes can be consistently late by the driver/callback delay (and keyboard scan), independent of the PDC compensation; quantize can hide it, but unquantized takes are shifted relative to audio.
- **Numeric example:** A 5 ms callback/driver delay at 120 BPM = 4.8 ticks (10 ms = 9.6 ticks); a 10 ms delay is 9.6 ticks, enough to move a 1/32-grid note (120 ticks) by 8% and a flam by a full 10 ms.
- **Fix direction:** Use the `midir` `timestamp_us` where the backend supplies it (translate to `monotonic_ns` origin if possible), or expose a MIDI input offset in Audio & MIDI Settings and subtract it in `heard_tick`/`record_note_*`; at minimum measure and document the software-arrival assumption. This is a new lead, not a prior-audit item.

## Checked OK (evidence)

- **Core conversions:** `tick_to_sample` → `sample_to_tick` round-trips monotonically for every realistic rate/BPM/tempo map tested by the existing tests (`tempo.rs:402-470`, `time.rs:378-567`) and by my independent 400,000-case probe (8/11.025/16/22.05/32/44.1/48/88.2/96/192 kHz, 20–300 BPM, 0–8 tempo points, ticks 0–300,000): 0 mismatches. Floor/nearest variants are monotone and floor ≤ nearest. Shared rounded tempo boundaries resolve to the last change consistently (`tempo.rs:375-388`).
- **Zero sample rate / extreme BPM:** every conversion returns 0/None/base BPM (`time.rs:186-242`, `tempo.rs:390-399`); `clamp_bpm` handles NaN/±Inf/negative (`time.rs:176-181`).
- **Loop segmentation:** `next_loop_segment` exact-end, multi-wrap, past-end and disabled-loop cases are tested (`time.rs:466-541`); the sequencer has a 10-loop, prime block-size zero-drift test (`sequencer.rs:871-914`). `wrap_sample_in_loop` invalid/pre-loop guards are correct.
- **Tempo edits mid-playback:** `swap_tempo_map` preserves the sub-tick anchor and clamps the playhead below a looping end; dispatched-note retention and BPM-drag no-duplicate tests pass by inspection (`sequencer.rs:140-180,781-815,916-989`). Audio clips keep exact `duration_secs` across tempo edits and moves (`model.rs:2171-2201`), including when a tempo point sits inside the clip.
- **BPM clamping at every entry found:** transport DragValue (`transport.rs:532`), tempo-lane editor/drag (`tempo_lane.rs:106-107,200-201`), tap (`transport.rs:109`), sanitizer (`model.rs:1010`), MIDI import (`midi.rs:94`), MIDI adoption (`model.rs:1561`), `TempoMap::new/constant`, `Sequencer::set_bpm`, clip render (`tempo_clip.rs`).
- **Sample-accurate sequencing:** event chunks split at each event sample, tempo change and loop end (`sequencer.rs:402-517`); CLAP receives notes/automation at chunk boundaries (`graph.rs:589`, `clap_host.rs:1669-1711`); no swing exists to apply at the wrong point.
- **Metronome playback clicks (not count-in):** per-beat `tick_to_sample` has no cumulative drift (`metronome.rs:295-336`); loop wraps re-anchor at the wrapped song sample.
- **Follow-tempo rendering when no drag is in flight:** `TempoClipRender` splits each tempo segment at rounded change samples and telescopes frame counts exactly to the clip’s tick span (`tempo_clip.rs:20-70,164-183`; test 165-183).
- **Export lengths/atomicity:** bounds from tick ranges, frames from `tick_to_sample` once per bound, tail rounded and clamped (`export.rs:272-291`); loop-region pre-roll and latency skip are internally consistent, including when `start+latency > end` (the stopped pass drains the compensation lines and supplies the range); export writes through `AtomicFile` (`export.rs:377-424`, `file_io.rs:29-37`).
- **Automation latency stages:** fader and per-insert delays are derived from the same latency numbers the mixer compensates (`graph.rs:390-451`); the only arithmetic defect is the modulo-zero (P2-2). Automation is evaluated per 256-frame chunk by design (`graph.rs:28,1021-1035`), i.e. ~5.3 ms at 48 kHz, not sample-by-sample; that resolution is below the audible step threshold for typical parameter smoothing, so I did not report it as a bug.
- **Recorded placement, non-loop case:** MIDI timestamps map through `heard_tick` with block + PDC correction (`recording.rs:960-985`); audio takes trim the first drain to the start tick and size the clip through the tempo map at the input rate (`recording.rs:594-603,683-689`); `apply_record_offset` rounds ms→frames once (`:863-873`).
- **MIDI export order/duration when no clamp occurs:** `(tick, order, pitch)` sorting emits NoteOff before NoteOn at equal ticks and clamps note ends to clip ends (`midi.rs:232-288`).
- **Tests:** The source contains boundary tests for loop wrap, tempo boundaries, quantization, retime, count-in, export lengths and recording timestamps. They were **read, not run** (parent owns `cargo`).

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Not checked (A1 lens) | Only the sequencer/mixer timing path was read here. |
| Timing & tempo | **At risk** | Core conversions Healthy; freeze/bounce drift, count-in, loop-mid-take, `tick_delayed_by`. |
| CLAP & built-in plugins / PDC | Not checked except export cap | `latency_capped` not consulted by export (P2-5). |
| Recording, export & file safety | **At risk** | Loop re-enable during takes; export cap; freeze tail (prior). |
| Persistence & formats | Not checked (A5 lens) | SMF timing/meter observations only. |
| DSP correctness | Not checked (A1/A3 lens) | Not this lens. |
| UI focus, shortcuts & DPI | Not checked (A6 lens) | Only grid/snap UI math examined. |
| Undo / clipboard / automation | Not checked (A7 lens) | Automation point tick collision arithmetic noted only. |
| Perf & scalability | Not checked (A8/A10 lens) | Extreme tick/parser arithmetic only. |
| Tests & CI | Parent gates | Timing tests exist but were not executed here. |

## Prior audit re-verification (timing items)

The prior `audit/2026-12-08/02-timing-tempo-math.md` describes this exact HEAD, so its timing findings are directly re-checkable. Verdicts are against current source.

| Prior item | Verdict | Current evidence |
|---|---|---|
| Core conversions / boundary anchoring / round-trip | **Done (still true)** | `time.rs:201-242`; `tempo.rs:174-233,402-470`; independent 400k-case probe 0 mismatches at realistic rates. |
| `next_loop_segment` / sequencer zero drift | **Done** | `time.rs:324-371,466-541`; `sequencer.rs:871-914`. |
| Tempo edits mid-playback / audio duration preserved | **Done, except freeze** | `sequencer.rs:140-180,781-815`; `model.rs:2171-2201`; frozen clips are retimed as fixed-speed audio (new P2-1). |
| Metronome playback clicks follow tempo | **Done** | `metronome.rs:295-336`. |
| Follow-tempo clip rendering spans | **Done when no render is pending**; stale path P3-8 | `tempo_clip.rs:165-183`; stale fallback `audio_file.rs:476-485`. |
| BPM clamps at entry | **Done** | Sites listed in Checked OK. |
| Zero sample rate | **Done** | `time.rs:186-242`; `tempo.rs:390-399`. |
| Sample-accurate event scheduling | **Done** | `sequencer.rs:402-517`; `graph.rs:589`. |
| Export lengths / loop pre-roll | **Done**; cap not checked (new P2-5) | `export.rs:272-291,383-404`; `graph.rs:256-259`. |
| `tick_delayed_by` modulo-zero (prior P2-1) | **Still open** | `sequencer.rs:359-360`; unchanged (P2-2). |
| Count-in frozen BPM (prior P2-2) | **Still open** | `metronome.rs:83-92`; `graph.rs:1255-1259`; `recording.rs:155-165,182-187` (P2-3). |
| Loop re-enable during recorded MIDI (prior P2-3) | **Still open; more paths** | `recording.rs:922-934`; rulers `timeline.rs:2403-2411`/`piano_roll.rs:1958-1971`; **Ctrl+L `timeline.rs:3167-3173`** (P2-4). |
| NoteOn exactly at loop end (prior P3) | **Still open (semantics)** | `sequencer.rs:442-445,493-512` (P3-1). |
| Snap convention differs by gesture (prior P3) | **Still open** | Create floors vs quantize/move nearest; P3-2. |
| No triplet grid / swing (prior P3) | **Still open** | `time.rs:112-149`; `rg swing|triplet|shuffle` = 0; timeline menu also only Bar/Beat/Off (P3-2). |
| 60-tick minimums (prior P3) | **Still open** | `recording.rs:257,279,432,797`; `piano_roll.rs:1496`; `timeline.rs:2079` (P3-3). |
| `set_bpm` no-op on non-constant maps (prior P3) | **Still open**; `set_sample_rate` risk added | `sequencer.rs:109-136`; no UI callers (P3-4). |
| Monitor-only drift compensation (prior P3) | **Still open; not re-measured** | `audio_input.rs:227-310`; take path raw `recording.rs:568-614`; no device in this audit. |
| Sanitizer does not clamp extreme ticks (prior P3) | **Still open; new parser overflow** | `model.rs:970-1196`; `transport.rs:1053-1073` (P3-5). |
| MIDI export delta clamp / non-power-of-two meter (prior P3) | **Still open** | `midi.rs:194,218,267-270` (P3-6). |
| `ticks_per_beat` truncation (prior P3) | **Still open** | `time.rs:43-46` (P3-7). |
| Freeze length includes export tail (synthesis P2-2, not in 02 findings) | **Still open** | `track_render.rs:115-122,193-218`; 8.0 s song → 9.5 s/18,240 ticks (+0.75 bar) at 120 BPM. |
| SMF meter/CC/channel loss (synthesis P2-6) | **Still open** | `midi.rs:90-137`; P3-6. |

No prior timing item was found **Regressed**. Items whose features are absent on this branch (looped/warped clips, Note FX, section ops, etc.) are **Obsolete** here and were not evaluated.

## Recommended sequence

1. **Freeze/bounce tempo semantics (P2-1) and export cap (P2-5):** both are small, high-signal fixes at the render/export boundary. Freeze should either set `follow_tempo:true`, invalidate on tempo edit with a prompt, or refuse tempo edits while frozen; export should reject/warn on `latency_capped` instead of silently skipping the capped latency.
2. **Automation modulo-zero (P2-2):** two lines plus two test delays; cheap and removes a recurring 5 ms automation spike for latency-compensated tracks.
3. **Count-in (P2-3) and recording-loop gate (P2-4):** disable tempo/loop edits while a count-in/take is live (or make them take effect correctly), and wrap `heard_tick`/audio at loop boundaries; one predicate family covers the transport toggle, both rulers, Ctrl+L, and the BPM/tempo lane.
4. **Grid polish (P3-2/P3-3):** unify snap conventions, add triplet divisions and the missing timeline divisions, and express minimum note lengths in seconds.
5. **Overflow hardening (P3-5):** clamp tick fields in `sanitized()`, use checked arithmetic in paste/import/duplicate/join, and guard the loop-field parsers; this also protects the UI from crafted project/clipboard input.
6. **Transient stretch and input timestamp (P3-8/P3-9):** make the stale follow-tempo path length-correct or visibly pending, and use/offset hardware MIDI timestamps; both need a listening/hardware pass before changing behaviour.

## Not checked

- **No listening/device/manual pass:** count-in feel, freeze/bounce drift by ear, loop-mid-take audio, export cap audibility, monitor drift on real clocks, MIDI input latency, plugin transport during PDC, and all ear-verification items remain **Unknown** until played. No audio device was opened.
- **No GUI interaction was driven.** Drag/snap/loop/count-in findings are code-path-proven, not mouse-proven; the `parse_loop_start` panic was reasoned from Rust debug-overflow semantics, not reproduced in a running app.
- **No build/test commands run.** `cargo fmt --check`, `cargo clippy`, and `cargo test --workspace` were deliberately left to the parent because this agent must not touch the shared `target/`; the parent’s green gate is not re-claimed here. Feature-gated backends (`asio`, `jack`, `pipewire`, `realtime*`) were not compiled.
- **Coverage depth:** all 60 `.rs` files are listed; every file was inventoried and its timing-relevant content read or grepped, but the timing-irrelevant paint/menu/test scaffolding in `timeline.rs` (5,650 lines), `piano_roll.rs` (3,441), `main.rs` (3,024), `clap_host.rs` (3,028), `graph.rs` (3,287), `theme.rs` (2,835), `mixer.rs` (1,682), `project_files.rs` (1,264), `clap_ui.rs` (813), `track_inspector.rs` (674) was not read line-by-line; `clip_process.rs` was covered only through its call sites/grep. The exact per-file depth is in “Files read”.
- **No fuzzing** of project JSON, SMF, clipboard, or extreme tick fields; the overflow findings are static arithmetic. No profiling/frame-time measurement; no third-party plugin behaviour testing; `Cargo.lock` was inspected structurally only, and `.ttf` assets were not decoded.
- **Prior files:** I read `DEEP_ANALYSIS-2026-12-08.md`, `-codex.md`, `-synthesis.md`, and the old `audit/2026-12-08/02-timing-tempo-math.md` as leads only. I did **not** read the sibling files created during this run (`audit/2026-12-08-10agent/01,03,04,07,08,09` or the `DEEP_ANALYSIS-2026-12-08-10*`/`-2026-12-09-opencode` files) to keep this audit independent.

## Files read

Depth key: **Full** = every line read in this audit; **Deep** = all timing/scheduling/retime/render sections plus nearby tests read, other regions sampled; **Partial** = opened (head and/or named sections) and covered by repo-wide timing greps, not line-by-line. Line counts from `wc -l`.

**daw-core (10 files, 6,209 lines):** `time.rs` 568 Full; `tempo.rs` 471 Full; `intervals.rs` 87 Full; `model.rs` 3,166 Full (four chunks through tests); `midi.rs` 407 Full; `command.rs` 818 Full; `shared.rs` 116 Full; `history.rs` 457 Full; `file_io.rs` 76 Full; `lib.rs` 43 Full.

**daw-engine (14 files, 13,019 lines):** `sequencer.rs` 1,278 Full; `tempo_clip.rs` 184 Full; `metronome.rs` 359 Full; `audio_input.rs` 483 Full; `audio_edit.rs` 447 Full; `host.rs` 288 Full; `lib.rs` 45 Full; `midi_in.rs` 364 Full; `graph.rs` 3,287 Deep (process/automation/audio-clip/transport/count-in tests); `export.rs` 1,094 Deep (bounds/render/atomicity/tests); `audio_file.rs` 700 Deep (decode/schedule/cache/tempo tests); `clap_host.rs` 3,028 Partial (transport_event, latency, note/param queues, process, scan; not all mock scaffolding); `fx.rs` 816 Partial (compensation/SVF/master delay; reverb/tests sampled); `synth.rs` 646 Partial (note on/off/release/bend/render; envelope inner loop/tests sampled).

**daw-plugins (9 files, 2,260 lines):** `lib.rs` 396 Full; `framework.rs` 600 Full; `dsp.rs` 164 Full; `drums.rs` 357 Full; `keys.rs` 234 Full; `delay.rs` 118 Full; `reverb.rs` 172 Full; `chorus.rs` 107 Full; `compressor.rs` 112 Full.

**daw-ui (26 files, 25,925 lines):** `transport.rs` 1,212 Deep (all UI/field/parse sections read; last three test lines sampled); `tempo_lane.rs` 265 Full; `recording.rs` 986 Full; `clip_edit.rs` 251 Deep (split/trim/source-seconds sections and tests; head sampled); `clipboard.rs` 542 Deep (paste/notes/clip flows; tail tests sampled); `track_render.rs` 368 Deep (freeze/bounce commit and tests; head sampled); `app_settings.rs` 167 Full; `audio_settings.rs` 254 Full; `capture.rs` 120 Full; `engine_commands.rs` 212 Full; `midi_input.rs` 65 Full; `media.rs` 310 Deep (loader/import/schedule/waveform; head 1–79 scanned); `clip_process.rs` 303 Partial (clip processing entry points and pickup/trim interactions via grep); `main.rs` 3,024 Deep (transport/tempo sync, timeline/piano-roll dispatch, undo/redo, recording, device restart, tests; menu/dialog paint sampled); `timeline.rs` 5,650 Deep (toolbar/snap, ruler/loop, move/trim/fade, tempo lane, automation, overview, tests; remaining paint/test scaffolding sampled); `piano_roll.rs` 3,441 Deep (toolbar/snap/tools, grid edit/move/resize/quantize, ruler loop, note editor, grid/painting, tests; remaining helpers sampled); `project_files.rs` 1,264 Partial (guard/save/export/import/recovery paths); `mixer.rs` 1,682 Partial (head, meter/fader machinery, timing-relevant grep); `theme.rs` 2,835 Partial (head, slider/focus machinery, timing-relevant grep); `clap_ui.rs` 813 Partial (rack header, param/automation interactions); `clap_sync.rs` 308 Partial (lifecycle/restart); `track_inspector.rs` 674 Partial (head/frozen short-circuit; automation UI sampled); `status_bar.rs` 367 Partial (load/selection plumbing); `command_palette.rs` 242 Partial (command list/flows); `plugin_worker.rs` 231 Partial (worker/timeout/cancel); `keyboard_input.rs` 339 Partial (shortcuts/note input; on-screen keyboard sampled).

**overdaw-clap (1 file, 6 lines):** `lib.rs` 6 Full.

**Manifests / CI / scripts / docs:** root `Cargo.toml` Full; `crates/{daw-core,daw-engine,daw-plugins,daw-ui,overdaw-clap}/Cargo.toml` Full; `.github/workflows/ci.yml` Full; `scripts/build-overdaw-clap.sh` Full; `scripts/build-overdaw-clap.ps1` and `scripts/install-free-clap-plugins.ps1` heads/flows; `plugins/free-clap-plugins.json` 205 lines (head/manifest structure) and `plugins/README.md` 41 lines; `Cargo.lock` structural only; root Markdown (`DEEP_ANALYSIS-2026-12-08.md`, `-codex.md`, `-synthesis.md`) and `audit/2026-12-08/02-timing-tempo-math.md` read as leads. `AUDIT_FINDINGS.md` is absent from this tree.

## Checklist 2 coverage

- **Round-trip / floor-vs-round / PPQ / extremes / bar-loop off-by-one:** checked; core clean; one P3 extreme-tick precision note.
- **Tempo map edits: what rescales / audio lengths / fades / adoption:** checked; MIDI clip ticks and automation ticks correctly stay musical; audio seconds preserved; **freeze/bounce exception P2-1**; import adoption/meter still P2-6 prior.
- **Loop wrap (tick/sample/next segment): events at loop end, zero-length/nested loops, jumps + chasing/CC/bend:** wrap/segment arithmetic clean; NoteOn-at-end P3-1; MIDI note chasing implemented via `chase_at`/`SequenceNoteIndex`; CC/pitch-bend are not part of the sequence model (live bend only), so CC/bend chasing after a jump is **not implemented** (feature absence, noted under SMF/P3-6 rather than re-reported as a new bug).
- **Snap/grid/swing: triplet divisions, bypass, minimum length, quantize:** P3-2/P3-3; no triplet/swing/bypass exists.
- **Overflow in u64/usize from paste/import/huge projects; BPM clamps at every entry:** BPM clamps verified at all entries; overflow P3-5 (new loop parser); paste/duplicate/join still unsafe.
- **Sample-accurate automation/MIDI across loop jumps and tempo changes:** event scheduling is sample-accurate; automation is intentionally 256-frame-chunked and PDC-delayed (P2-2 arithmetic bug); MIDI loop chasing is implemented and tested; CC/bend absent.
