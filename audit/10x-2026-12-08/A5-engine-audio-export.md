# A5 — Engine DSP / recording / audio files / export — deep audit

**Agent:** A5 (independent)
**Lane:** `crates/daw-engine/src/synth.rs`, `fx.rs`, `audio_input.rs`, `audio_file.rs`, `audio_edit.rs`, `export.rs`, `metronome.rs`, `midi_in.rs`, `crates/daw-engine/Cargo.toml`
**Repository:** `/home/haydend/over_daw`
**HEAD:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (branch `polish/m3-ui-followups`)
**Tree:** `26dce23be41848a5195e1cf464aa091d9c9acbc4`
**Date:** 2026-12-08
**Method:** read every lane file end-to-end (line counts below), then followed every call path that consumes them. Read-only; no cargo/git writes, no builds/tests were run. Prior `DEEP_ANALYSIS-*.md` files were deliberately not opened before forming these findings.

## Files read

Lane files (all read in full):

| File | Lines |
| --- | --- |
| `crates/daw-engine/src/synth.rs` | 646 |
| `crates/daw-engine/src/fx.rs` | 816 |
| `crates/daw-engine/src/audio_input.rs` | 483 |
| `crates/daw-engine/src/audio_file.rs` | 700 |
| `crates/daw-engine/src/audio_edit.rs` | 447 |
| `crates/daw-engine/src/export.rs` | 1094 |
| `crates/daw-engine/src/metronome.rs` | 359 |
| `crates/daw-engine/src/midi_in.rs` | 364 |
| `crates/daw-engine/Cargo.toml` | 31 |

Skill references (read in full): `.opencode/skills/daw-deep-analysis/references/architecture-map.md`, `.../checklists.md`.

Supporting files read because a lane call path required them:

- Full: `crates/daw-core/src/file_io.rs` (76), `crates/daw-core/src/shared.rs` (116), `crates/daw-core/src/time.rs` (568), `crates/daw-core/src/tempo.rs` (471), `crates/daw-core/src/intervals.rs` (87), `crates/daw-engine/src/host.rs` (288), `crates/daw-engine/src/tempo_clip.rs` (184), `crates/daw-engine/src/lib.rs` (45), `crates/daw-ui/src/recording.rs` (986), `crates/daw-ui/src/plugin_worker.rs` (231), `crates/daw-ui/src/track_render.rs` (368), `crates/daw-ui/src/media.rs` (310), `crates/daw-ui/src/midi_input.rs` (65), `crates/daw-ui/src/command_palette.rs` (relevant region 100–240).
- Partial, traced regions: `crates/daw-engine/src/graph.rs` (1–300, 300–779, 778–1257, 1258–1541, 1560–1799, selected tests 1740–2080, 2330–2440, 2940–3287), `crates/daw-engine/src/sequencer.rs` (1–220, 344–545), `crates/daw-core/src/model.rs` (26–450, 540–760, 960–1150, 1330–1350), `crates/daw-core/src/command.rs` (60–340, 695–760), `crates/daw-ui/src/project_files.rs` (60–190, 197–470, 686–760, 783–1012, 1050–1181), `crates/daw-ui/src/main.rs` (235–340, 590–670, 795–905, 1240–1310, 1385–1540, 1840–1920, 2100–2175, 2480–2515), `crates/daw-ui/src/transport.rs` (100–300), `crates/daw-ui/src/audio_settings.rs` (150–179), `crates/daw-ui/src/keyboard_input.rs` (55–220).
- Dependency source consulted only to check panic/alloc behaviour: `symphonia-core-0.5.5/src/audio.rs` (`SampleBuffer`), `symphonia-format-riff-0.5.5/src/wave/*`, `hound` writer notes.

## Coverage — checklist answers

### Checklist 1 — real-time audio thread (my lane surfaces)

- **`Synth` (synth.rs) — clean.** `render_add` (390–514) is allocation-free, lock-free, and uses only fixed-size arrays; note-on/off paths (190–381) are allocation-free (`unwrap_or_else` only). Voice stealing snapshots `active_indices` in a stack array. Panic paths are guarded (`.min(127)`, `.max(1)` sample rate, clamped velocity, `Option` handling). Denormal tails are flushed at 1e-6 for the de-click tail (500–502) and the envelope reaches exact zero (464–468). `assert_no_alloc` is exercised through `graph.rs:2003` and the synth tests at 531–645. **Evidence checked:** the full file plus the graph call site at `graph.rs:663–666`.
- **`fx` (fx.rs) — clean.** `CompensationDelay::process` (31–49), `StereoSvfFilter::process_block` (128–197), `StereoDelay::process_block` (272–348), `StereoReverb::process_block` (494–543) are all allocation-free and lock-free; buffers are pre-allocated in constructors. Reverb has an `assert_no_alloc` test (`fx.rs:601–625`). Non-finite samples are sanitised at every input (`sanitize_f32`, 546–549); the SVF flushes its integrators (200–208); the reverb flushes comb/all-pass state (379–411). The only un-flushed feedback path is `StereoDelay` — it decays through `tanh` and clears on bypass, but there is no explicit denormal flush while enabled; this is a lead, not a proven defect (see Leads).
- **`Metronome` (metronome.rs) — clean.** All buffers allocated in `new` (51–72); `begin_block`/`render`/`mix_into` (124–206) only index pre-allocated buffers with bounds clamped; no allocation/lock/panic. Count-in and song clicks are sample-accurate (`first_beat_at_or_after`, 208–223) and the delay line aligns the click with PDC (192–206). Tests at 272–358.
- **`midi_in` (midi_in.rs) — clean for RT/alloc.** The OS MIDI callback (246–273) uses SPSC `rtrb` pushes and `Mutex::try_lock` only; never blocks and never allocates. `parse_midi_bytes` (50–89) is allocation-free and masks data bytes. `disconnect`/`connect` locks run on the UI thread (116–133, 232–289). Drop counters are surfaced to the status bar (`daw-ui/src/midi_input.rs:49–63`).
- **`audio_input` capture callback (audio_input.rs:155–217) — clean.** No allocation, no locks; samples are sanitised/clamped; peaks are collected in an atomic; monitoring ring drops instead of blocking. `MonitorFeed::add_into` (283–327) is allocation-free.
- **Overall callback path (`graph.rs`) — clean on the parts I traced.** `render_interleaved_with` (991–1116), `render_chunk` (569–774), `apply_automation` (390–451), `drain_commands` (1217–1413), `drain_clap_commands` (1415–1481) use pre-allocated scratch and fixed-capacity rings; the `assert_no_alloc` headless test covers synth/filter/delay/commands (`graph.rs:1968–2080`). I found no mutex, no logging, no file IO, and no per-block unbounded loop on the callback path. Existing test gap: no dedicated `assert_no_alloc` test for `MonitorFeed::add_into` (it is exercised only by `input_monitor_plays_through_the_chosen_track_only`, `graph.rs:2387–2434`).

### Checklist 4 — recording, export & file safety

- **Atomicity of ordinary writes:** project save (`daw-core/src/model.rs:1219`), recovery (`daw-ui/src/project_files.rs:404`), MIDI export (`project_files.rs:732`), and **WAV export** (`export.rs:377–378`, `423–424`) all stage with `AtomicFile`; `AtomicFile::commit` enforces no-clobber at rename time (`file_io.rs:29–37`), so the `try_exists` check in `export.rs:268–270` is only an early error and the overwrite policy is authoritative at commit. **PASS.**
- **Atomicity of takes:** **FAIL** — `write_recording_wav` writes directly to the final take path (finding A5-2).
- **Count-in / cancel creates no clip and no WAV:** `finish_recording` takes the session, sends `CancelCountIn` for `RecordPhase::CountIn`, and returns before any take write (`recording.rs:391–419`); `capture_audio_input` discards input while in CountIn (`recording.rs:588–593`). **PASS.**
- **Export length and tail:** traced end-to-end and mathematically correct: the playing pass writes `end − (start + PDC)` frames, the stopped tail pass writes `tail + PDC` frames, so total = `(end − start) + tail` with the whole song latency-flushed; plugin/reverb/delay tails continue after `SetPlaying(false)` because the master FX process the compensation-delay flush (`export.rs:389–416`, `graph.rs:1058–1074`). Verified against the length assertions in `export.rs:948–1007` and `1064–1093`. **PASS** (test gap: no export test with a nonzero CLAP latency; the skip path is only exercised with `output_latency == 0`).
- **Export range:** FullSong uses the last clip end (falls back to loop end for an empty song), LoopRegion uses the loop bounds; `end <= start` is `EmptyRange`; the 4 GiB WAV guard covers song+tail (`export.rs:274–306`). **PASS.**
- **Stem export routing/gain/pan:** `export_tracks_to_wav` clones the project, drops return tracks, clears sends/mute/solo, sets master unity and disables master delay/reverb (`export.rs:225–257`). The mixer applies track bidirectional pan law, fader and automation before the stem tap (`graph.rs:734–760`); returns are compensated to the same total latency. Cross-checked by `selected_track_export_across_a_tempo_change_matches_neutral_master_dry_solo` (`export.rs:620–729`) which byte-compares a stem against a neutral master dry solo. **PASS.** Caveat: 16-bit PCM stems keep the master soft-clipper, so only Float32 stems preserve headroom (documented in the function docs; `preserve_headroom` is `config.format == Float32`).
- **Overwrite policy at commit for export:** **PASS** (see above).
- **Watchdog at launch:** **FAIL** — no render watchdog (finding A5-6).
- **Progress truth:** **FAIL (polish)** — export is an indeterminate spinner (finding A5-7).
- **Missing media:** range- and mute/solo-filtered (`audio_file.rs:410–432`), deduplicated by path, cached so builds don't re-stat every frame (`audio_file.rs:406–466`), errors retained as `ExportError::MissingMedia` and relinkable from the dialog (`project_files.rs:952–990`). **PASS.** Minor: a tempo-stretch failure is surfaced through the same “missing media” wording.
- **Recording timing end-to-end:** partially covered — the take head is not auto-aligned and the count-in transition has a variable frame (finding A5-10).
- **Guards around project replacement:** **FAIL** — active recordings are dropped by New/Open/Demo/drag-drop/Close/undo (finding A5-1).

### Checklist 5 — untrusted audio decode

- **Huge headers / gigantic frame counts:** bounded. The decoder stops at 64 Mi frames (512 MiB stereo) per file before reserving (`audio_file.rs:150–155`); packet frames come from the decoder, not the header chunk size; the interleaved `SampleBuffer` is sized from the packet capacity and assert-checked by symphonia. **PASS.**
- **Zero channels / zero frames:** explicitly skipped (`audio_file.rs:144–148`); zero sample rate and empty output are rejected (`209–214`). **PASS.**
- **None-finite / hot samples:** `sanitize_sample` clamps to ±16 and maps NaN/Inf to 0 (`225–232`). **PASS.**
- **Decode cache bounds:** **FAIL (polish)** — no global cap/eviction (finding A5-8).
- **Missing-media bookkeeping:** `MissingMedia { path, reason }` retained, relink via `retry_path`, failures cleared on retry/open (`audio_file.rs:268–400`; `daw-ui/src/media.rs:164–293`). **PASS.**
- **Path handling:** the UI resolves relative project paths against the project folder and the engine stores absolute paths (`project_files.rs:1122–1151`); the engine API assumes resolved paths (the `project_path` option only protects the export destination). Acceptable for the app; a lead for direct engine consumers.

### Checklist 6 — DSP correctness

- **Non-finite propagation — clean.** Every fx input is sanitised (`fx.rs:173–174, 312–313, 520–521`); SVF state is flushed (200–208); synth accepts only sanitised ADSR/patch/gain (`model.rs:65–145, 1023–1071`); decode and capture sanitise. A NaN from a third-party CLAP plugin is killed at the master soft clip (`graph.rs:1089–1093, 1556–1568`) or by the export guard (`export.rs:545–553`). **PASS.**
- **Denormals — mostly clean.** SVF, reverb and synth tails flush; master delay decays through `tanh` but has no explicit flush while enabled (lead). **PASS with a lead.**
- **Clipping — clean.** Master `soft_clip` bounds to ≤1.0 with a NaN guard; PCM16 conversion rounds within [-32767, 32767]; Float32 stems skip the clipper. Metronome click peak = `ACCENT_LEVEL * gain` ≤ 1.0, then soft-clipped.
- **Param clamping/smoothing — clean on the built-in path.** Every synth/filter/delay/reverb setter calls `sanitized` (`model.rs:65–239`); volume/pan clamps at every engine entry (`graph.rs:1539–1553`); automation values go through `sanitize_volume/pan` (`graph.rs:414–415`) and CLAP parameter lanes are normalised 0..1 and denormalised against the lane range (`command.rs:90–97`). A hand-edited project can still supply an unbounded (but finite) lane min/max — lead, not a proven in-app defect.
- **Sample-rate independence — partial.** All built-ins use the engine sample rate and the engine is rebuilt on device change (`host.rs:217`); the gap is band-limited resampling of audio clips and monitoring (finding A5-5).
- **Metering placement — clean enough.** Track peaks are post-fader pre-send-alignment (`graph.rs:762–768`); master peaks are post-master-gain and pre-soft-clip (`1080–1087`). The clip LED therefore reports a pre-limiter over (tooltip says “Master output clipped”); defensible as a limiter-active indicator, but the wording is slightly loose.
- **Tail handling — clean** (see checklist 4 export length).
- **Loudness metering:** there is no `loudness.rs` in the current tree (the architecture map is stale); out of this lane.

### Checklist 2/3/7/8/9 — outside-lane touchpoints

I did not audit tempo-map edit correctness, CLAP PDC itself, UI focus/DPI, or undo coverage as primary scope. I did verify the pieces they depend on here: `TempoMap::tick_to_sample` is monotone/rounding-stable (`tempo.rs:174–208`, tests 427–457), the export uses it consistently, and `AtomicFile`/`paths_refer_to_same_file` behave as the export code assumes.

## Findings

No P0 was found in this lane: I found no reachable audio-callback panic/UB, no lock or allocation on the output callback path, and no data corruption in the export file itself.

---

### A5-1 — P1 — Active recording is silently discarded by project open/new/demo/close/drag-drop and by undo/redo

**Where**
- `crates/daw-ui/src/project_files.rs:197–204` (`request_project_action`: guards only `is_dirty`/gesture)
- `crates/daw-ui/src/project_files.rs:232–253` (`replace_project`; `self.recording.session = None;` at 253)
- `crates/daw-ui/src/project_files.rs:225–228` (`ProjectAction::Close` sets `closing` only)
- `crates/daw-ui/src/project_files.rs:325–339` (window-close guard checks dirty/gesture/export, not recording)
- `crates/daw-ui/src/project_files.rs:458–462` (dropped `.json` → `request_project_action(Open)`)
- `crates/daw-ui/src/main.rs:1422–1453` (File → New/Open Recent/Demo while recording)
- `crates/daw-ui/src/command_palette.rs:228` (“Open demo”)
- `crates/daw-ui/src/main.rs:881–905` (`perform_undo`/`perform_redo`; no recording guard) and `main.rs:1522–1530` (History jump)
- `crates/daw-ui/src/main.rs:2126–2132` (track delete *is* guarded; recording-track freeze is guarded at `track_render.rs:94–102`) — showing the intended pattern
- `crates/daw-ui/src/recording.rs:202–227` (`end_recording_for_engine_restart` exists but is called only from the audio-device restart at `main.rs:615–616`)

**Confidence:** Verified (full UI → model → engine path read).

**Reachable path**
1. Arm an empty/armed track, press Record (count-in 0 or >0). `recording.session` holds the take; the project is *not* marked dirty by recording (`recording.rs:284–389`; dirty tracks project mutations only, `main.rs:870–878`).
2. While recording, choose File → New Project, Open Project…, a recent project, the demo, drop a `.overdaw.json` on the window, or press Ctrl+Z after having added the armed track.
3. `request_project_action` sees `is_dirty == false` (fresh session) and applies immediately; `replace_project` sets `recording.session = None` and rebuilds the engine. The in-memory take (audio `Vec` or MIDI note map) is dropped with no prompt and no “recording cancelled” status.
4. Closing the window follows the same path: the close is blocked only for dirty/gesture/export, so `Close` sets `closing` and `Drop for DawApp` (`main.rs:242–255`) drops the session without writing the take.
5. Undo/redo during a take replaces `self.project` with a snapshot. If that snapshot does not contain the recording track (very common: undo the “add track” step), `finish_audio_take` writes the WAV first and then `project.add_audio_clip(...)` returns `None` (`recording.rs:690–698`), or `add_clip` returns `None` for MIDI (`452–476`) — both return `false` with **no status message**; the audio file is orphaned.

**Impact:** An entire take (performance) is lost with no warning; the “Save” path before closing is worse — the project saves without the take, then exits. Undo leaves an unreferenced WAV in the recordings folder. This directly violates checklist 4's “every path that replaces/closes a project routes through the same recording/save guard”.

**Fix direction:** Add a single `recording.session.is_some()` guard in `request_project_action` and the window-close path (offer Finish / Discard / Cancel, reusing `finish_recording(ui_time, true)` before replacing); disable undo/redo/history-jump (or commit the take first) while a session is live; make `finish_audio_take` return a status for a missing track and delete the just-written file if the clip cannot be added; add regression tests for New/Open/Close/undo during a simulated session.

---

### A5-2 — P2 — Recorded takes are written directly to the final path, not staged/committed

**Where**
- `crates/daw-engine/src/audio_input.rs:366–407` (`write_recording_wav` → `write_stereo_wav` → `hound::WavWriter::create(path, spec)` at 402)
- `crates/daw-ui/src/recording.rs:660–680` (path chosen with `!path.exists()`, then `write_recording_wav(&path, ...)` at 673)
- Contrast: `crates/daw-engine/src/export.rs:377–378, 423–424` and `crates/daw-core/src/file_io.rs:29–37`
- Other generated audio uses a `TempPath` (`recording.rs:895–918`, `track_render.rs:279–283`, `clip_process.rs:99`); takes do not.

**Confidence:** Verified.

**Reachable path:** Finish any audio take → `finish_audio_take` → `write_recording_wav`. `hound::WavWriter::create` truncates/creates the destination immediately and patches the RIFF/data lengths only in `finalize()`. If `write_sample`/`finalize` fails (disk full, quota, I/O error) or the process is killed mid-write, a partial `<Track> <stamp>.wav` remains in `recordings_dir` with a zero/incorrect data length. No clip is added because the function returns before `add_audio_clip`; the take's samples are dropped (the session was already taken at `recording.rs:392`). The next take picks the next suffix because `path.exists()` is true, so the orphan is never cleaned or referenced.

Also note the path is chosen by a seconds-resolution timestamp + track name, so two app instances can resolve the same path; the second `create` truncates the first take.

**Impact:** Violates the “recorded takes are written atomically; a failed write leaves destination intact and the take retryable” invariant. On disk-full a completed performance is permanently lost, leaving an unplayable file; on a kill, a corrupt WAV looks like a take in Finder/Explorer; orphans accumulate.

**Fix direction:** Write to `AtomicFile`/`tempfile::NamedTempFile` inside `recordings_dir`, finalize + `sync_all`, then `persist_noclobber` to the chosen name; on any error delete the staging file and offer “Save take to…” (the samples are still in memory); reserve the name with `tempfile::Builder`/`O_EXCL` instead of `exists()`.

---

### A5-3 — P2 — Input-stream errors are counted but never surfaced or acted on

**Where**
- `crates/daw-engine/src/audio_input.rs:29, 64–66, 134–138, 207–216` (error callback increments `AtomicU64 errors`; `error_count()` is public)
- `crates/daw-ui/src/recording.rs:568–614` (`capture_audio_input`: reads peak and dropped frames, never `error_count()`)
- `crates/daw-ui/src/recording.rs:630–636` (only `dropped_frames()` is reported at finish)
- No consumer of `AudioInput::error_count()` anywhere in the tree (grep)

**Confidence:** Verified (accessor has no call site).

**Reachable path:** Record audio. The input stream calls its error callback (`build` at `audio_input.rs:207–216`) on a device error (unplug, xrun, backend failure). The counter increments; the UI never reads it. The take continues with whatever the API delivered, or stops receiving frames. At finish the clip is shorter/silent, and the status is “Recorded N s” (or “no audio captured” if < 50 ms) with no mention of a device error. `dropped_frames` does not increase for device errors, so the existing warning at `recording.rs:707–712` does not fire.

**Impact:** Silent truncated takes and confusing “no audio captured” reports after an interface failure; the user blames latency/settings. The MIDI side already demonstrates the intended pattern (`midi_input.rs:49–63` surfaces dropped events).

**Fix direction:** Poll `error_count()` during a take (and while testing/monitoring); on increase, set a persistent error status, route it to Audio & MIDI Settings, and either abort the take with a clear message or mark the take as “device error” in the clip name/status. Add a test with a mocked counter.

---

### A5-4 — P2 — Long takes are buffered entirely in RAM and duplicated at finish on the UI thread

**Where**
- `crates/daw-ui/src/recording.rs:40–48` (`AudioTake.samples: Vec<f32>`)
- `crates/daw-ui/src/recording.rs:590, 601, 633` (append every drained frame; no cap)
- `crates/daw-ui/src/recording.rs:637–721` (offset drain/splice, WAV write, `recording_to_decoded`)
- `crates/daw-engine/src/audio_input.rs:350–364` (`recording_to_decoded` unzips the interleaved take into two new `Vec`s and computes 1024 peaks)
- Transport never stops at the song end (loop disabled at record start, `recording.rs:349`), so a forgotten recording grows without bound.

**Confidence:** Verified mechanism; magnitude is arithmetic (long-take manual run in Unknowns).

**Reachable path:** Record audio for a long rehearsal/session → press Stop. All samples live in `AudioTake.samples`; `finish_audio_take` then writes the WAV, builds a second copy (`left`/`right` from `as_chunks::<2>()`), computes peaks, and inserts the decoded buffer — all synchronously on the egui UI thread. `apply_record_offset` also drains/splices that Vec up front.

**Numeric example:** 48 kHz × 2 ch × 4 B = 384 kB/s. 10 min = 230 MB; 1 h = 1.38 GB; at finish the take + decoded copy peak at ≈ 2.76 GB; 2 h ≈ 5.5 GB. On a 8 GB laptop with the project/caches loaded this can abort the process (losing the take). Even a 10-min take means a multi-hundred-MB copy plus disk write on the UI thread (visible freeze at Stop).

**Fix direction:** Stream captured frames to a staging WAV from the drain path (the UI already drains every ~16 ms), or add a bounded take buffer with a clear “max take length reached” stop; at minimum avoid the second full copy (`recording_to_decoded` could consume/reuse the interleaved buffer or decode lazily) and move write/peak generation to the media worker. Add a long-take memory/freeze test.

---

### A5-5 — P2 — Audio clip playback and input monitoring decimate without an anti-alias filter

**Where**
- `crates/daw-engine/src/graph.rs:1624–1626` (`ratio = buffer.sample_rate / eng_sr`)
- `crates/daw-engine/src/graph.rs:1644–1657` (`src_pos` advances by `ratio` per output frame; `hermite_at` at 1725–1738)
- `crates/daw-engine/src/audio_input.rs:305–326` (`MonitorFeed::add_into`: `step = input_rate/output_rate`, linear interpolation, no low-pass)
- `crates/daw-engine/src/audio_edit.rs`/`tempo_clip.rs` return audio at the source rate, so the same path applies to stretched clips.

**Confidence:** Verified mechanism (code is unambiguous); audibility is certain from sampling theory (ear check listed in Unknowns).

**Reachable path:** Import/record a 96 kHz file while the engine runs at 48 kHz (common: a 96 kHz interface recording, or 96 kHz media in a 48 kHz project), or export a 48 kHz media project at 44.1 kHz. The clip renderer reads source sample `2k` for output frame `k` (or advances by 1.088) with cubic interpolation and no prefilter.

**Numeric example:** source 96 kHz containing a 30 kHz component, engine 48 kHz, ratio = 2.0. Output frame `k` reads source sample `2k`, so the component appears at |30 kHz − 48 kHz| = **18 kHz** at full level. A 48 kHz clip in a 44.1 kHz export (ratio 1.088) folds 23 kHz to ~21.1 kHz. A 30 kHz test tone is trivial to hear as an 18 kHz whistle; cymbal/air content turns into grit.

**Impact:** Audible aliasing/distortion whenever media rate ≠ engine rate, which is exactly the case for 96 kHz recordings played in a 48 kHz session (and for monitoring a 96 kHz input at 48 kHz — the monitor path has the same defect). Tempo-stretched clips inherit it.

**Fix direction:** When `ratio > 1`, low-pass before decimation (a polyphase/half-band SRC, or at least a 2-pole Butterworth at 0.45 × output Nyquist applied in the read path; the clip cache could store a rate-converted copy at the engine rate on import/load). Add a test that a 30 kHz tone in a 96 kHz buffer does not fold to 18 kHz.

---

### A5-6 — P2 — Export has no watchdog and its close guard can trap the app when a plugin hangs

**Where**
- `crates/daw-ui/src/plugin_worker.rs:175–181` (`run_render` calls `child(..., None, cancel)`; no timeout)
- `crates/daw-ui/src/plugin_worker.rs:49–70` (the loop only has a deadline when `timeout` is `Some`; only `SCAN_TIMEOUT = 15 s` is used, line 33/212)
- `crates/daw-ui/src/project_files.rs:325–339` (window close is cancelled while `export.is_running()`)
- `crates/daw-ui/src/project_files.rs:788, 997` (the export window can be closed via X while rendering) and `923–941` (the only Cancel button lives inside that window)

**Confidence:** Verified.

**Reachable path:** Export a project containing a third-party CLAP plugin that hangs in `process()`/load/state restore. The child runs `export_project_to_wav` forever; the parent’s `child` loop polls only the cancel flag. If the user closes the export dialog (allowed), the only Cancel control disappears; clicking the window X is refused with “Wait for the WAV export to finish before closing”. The user must know to reopen File → Export WAV and press Cancel (or force-kill).

**Impact:** A hung plugin can make export appear stuck indefinitely and prevent a normal app close; the architecture-map invariant “export cannot hang forever” is only satisfied by a manual, easily hidden control.

**Fix direction:** Add an idle/overall watchdog with progress heartbeats from the renderer (e.g., the child appends `{frames_written,total}` to a sidecar file every N chunks; parent kills after e.g. 30 s of no progress), and keep a Cancel action reachable from the status bar / window-close prompt. At minimum, make the close guard offer “Cancel export and quit”.

---

### A5-7 — P3 — Export progress is an indeterminate spinner and failures are silent once the dialog is closed

**Where**
- `crates/daw-ui/src/project_files.rs:923–941` (only `Spinner` + “Rendering audio…”)
- `crates/daw-ui/src/project_files.rs:341–362` (`Finished(Ok)` sets a status; `Finished(Err(..))` does not)
- `crates/daw-engine/src/export.rs:426–430` (`ExportSummary.frames_written` exists but is only shown as total duration after completion)
- `crates/daw-ui/src/project_files.rs:788, 997` (dialog can be closed during render)

**Confidence:** Verified.

**Reachable path:** Start a long export, close the dialog. On a missing-media/disk-full/plugin failure the state becomes `Finished(Err)` with no status-bar message; the user sees nothing unless they reopen File → Export WAV. While rendering there is no frame progress, so a legitimate multi-minute export is indistinguishable from a hang (see A5-6).

**Impact:** Checklist 4 “progress heartbeat carries real frame counts / progress is truthful” is not met; failures are easy to miss, which matters more because the export can outlive the dialog.

**Fix direction:** Report progress from the render loop (the child already knows `frames_written`; expose a `progress` sidecar/IPC or a coarse percentage) and always `set_status` on `Finished(Err)` (with the first line of the error), plus a persistent “export failed” badge.

---

### A5-8 — P3 — The decode cache has no global memory bound

**Where**
- `crates/daw-engine/src/audio_file.rs:285–290` (`entries`, `failed`, `tempo_audio` HashMaps)
- `crates/daw-engine/src/audio_file.rs:150–155` (per-clip 64 Mi-frame / 512 MiB cap only)
- `crates/daw-engine/src/audio_file.rs:377–395` (`retain_project_media` prunes only paths absent from the current project)
- `crates/daw-engine/src/tempo_clip.rs:90–113` (each follow-tempo render can allocate up to another 64 Mi frames)

**Confidence:** Verified (no cap/eviction code).

**Reachable path:** Import/open a project with many long audio clips. Every unique path is decoded and kept as `Arc<DecodedAudio>` (stereo f32) until it disappears from the project; follow-tempo clips also keep a stretched buffer per clip; the export cache does the same in the worker.

**Numeric example:** a 25-minute 44.1 kHz stereo clip is ≈ 66 M frames × 2 × 4 B = **512 MiB** (the cap). Ten such clips = **5 GiB** resident; ten 5-minute clips = 1.15 GiB. A follow-tempo clip adds up to another 512 MiB. There is no “evict least-recently-used” path, so deleting a clip is the only way to release it.

**Impact:** Large projects can exhaust RAM with no warning; memory is retained even while a clip is not audible. Tech debt/polish rather than a correctness bug.

**Fix direction:** Introduce a budgeted cache (LRU by bytes, e.g. 1–2 GiB) with re-decode on miss, or a streaming clip reader; for export, bound tempo-render memory (render spans on demand rather than concatenating whole clips).

---

### A5-9 — P3 — Untrusted sample-rate headers are only checked for zero; absurd rates import as silent/tiny clips

**Where**
- `crates/daw-engine/src/audio_file.rs:99` (`sample_rate` from codec params, defaults 0)
- `crates/daw-engine/src/audio_file.rs:140–143` (adopted from the spec without validation)
- `crates/daw-engine/src/audio_file.rs:209–211` (only `sample_rate == 0` is an error)
- `crates/daw-engine/src/graph.rs:1624–1625` (`ratio = buffer.sample_rate / engine rate`)

**Confidence:** Verified (no upper/lower bound).

**Reachable path:** Import a WAV/FLAC whose header declares e.g. 4,000,000,000 Hz (or 1 Hz). `decode_audio_file` returns `Ok` with that rate. Import computes `duration_secs = frames/rate`, so a corrupt high rate yields a 1-tick clip; playback uses `ratio ≈ 83,333`, so after the first source sample `idx0 >= buf_frames` and every output sample is skipped → silence (the first sample may click). At rate 1, each source sample is stretched over a second. No error, no warning.

**Impact:** A corrupt/hostile header produces a silent, nearly zero-length clip that looks like a media bug; not a crash or OOM (the existing frame cap still holds), so it is polish/robustness.

**Fix direction:** Reject rates outside a sane range (e.g. 1 kHz..768 kHz) with `UnsupportedSampleRate`, and validate the decoded spec rate against the codec-params rate; show the decode error in the import status.

---

### A5-10 — P3 — Recording alignment is anchored to a wall-clock heuristic; the default take sits late by the engine’s block + PDC

**Where**
- `crates/daw-ui/src/recording.rs:190–198` (`tick_at_ns` → `heard_tick`)
- `crates/daw-ui/src/recording.rs:920–934` (`heard_tick` subtracts `block_frames` and `output_latency_frames`)
- `crates/daw-ui/src/recording.rs:364/374` (`start_tick = transport.playhead_tick`, the *rendered* playhead)
- `crates/daw-ui/src/recording.rs:588–604` (`capture_audio_input`: input is discarded through the count-in; the first recording drain uses `elapsed = heard_now − start_tick` and keeps the last `elapsed` samples)
- `crates/daw-ui/src/recording.rs:861–873` (`apply_record_offset`, manual)

**Confidence:** Likely (static derivation; needs a loopback measurement — Unknown).

**Reachable path:** Start a take with the count-in and play on the beat. During CountIn every frame calls `input.discard()`; the phase flips to Recording only when telemetry reports `playing`, one or more UI frames after the engine boundary. The first recording drain then compares `now_tick` (heard = playhead − block − PDC) with `start_tick` (playhead). Because `now_tick < start_tick`, `elapsed = 0` and `keep = 0`: the pre-start tail of the captured buffer is kept as take sample 0 and anchored at `start_tick`, and the take head is late by roughly the output block + PDC; the transition adds a variable one-UI-frame component (up to ~16.7 ms at 60 fps) that the constant `offset_ms` cannot remove.

**Numeric example:** 48 kHz engine, 512-frame block (10.7 ms) and a 1,024-frame PDC plug-in (21.3 ms): L ≈ 32 ms; a 60 fps transition adds 0–16.7 ms. The UI offset defaults to 0 ms and is described as interface round-trip calibration, so an uncalibrated user’s recordings are ~30–50 ms late by default. (If the input device also has ADC latency, the manual value must cover it too.)

**Impact:** Takes sound late against the grid/click until the user discovers and calibrates the offset; the count-in transition adds jitter that no constant can null. Not a data-loss bug; a recording-quality/polish issue worth a loopback test.

**Fix direction:** Anchor input frames with an absolute captured-frame counter (`AtomicU64` incremented in `AudioCapture::push`) and the telemetry’s playback-start sample/time, rather than the UI frame and the *heard* tick; subtract the engine’s known `output_latency_frames` automatically and leave `offset_ms` only for ADC/DAC round-trip. Add an automated loopback test (metronome through a cable) or a synthetic timestamp test.

---

### A5-11 — P3 — Waveform peaks cancel anti-phase stereo and cannot represent two channels

**Where**
- `crates/daw-engine/src/audio_file.rs:250–257` (`mono = 0.5 * (left[i] + right[i])`)
- Used for every decoded clip (`audio_file.rs:216`) and for takes (`audio_input.rs:357`)

**Confidence:** Verified.

**Reachable path:** Import/record a stereo file with L = −R (out-of-phase guitar/synth, some stereo wideners, or a mis-wired cable). The mono sum is zero, so every peak bin is `(0,0)`; the timeline draws a flat line although the clip is loud. Import/normalization/playback are unaffected; only the drawing (and any peak-based hit detection) is wrong.

**Impact:** A loud clip looks empty; users may delete or re-import it. Cosmetic but on a very visible surface.

**Fix direction:** Store per-channel peaks (`Vec<[(f32,f32);2]>`) or at least use `max(|L|,|R|)` with the dominant sign for the mono view; add a test with L=-R.

---

### A5-12 — P3 — Export validates/loads CLAP plugins on tracks outside the rendered range

**Where**
- `crates/daw-engine/src/export.rs:310–318` (audio schedule is range-filtered to `end_tick`)
- `crates/daw-engine/src/export.rs:328–375` (plugin loop over every non-muted, non-frozen, solo-audible track; no clip/range test; `load_from_path` error → `ExportError::Clap` at 355–364)

**Confidence:** Verified.

**Reachable path:** A project has an uninstalled/malformed CLAP insert on a track whose only clips are at bar 40. Export a 1-bar loop at bar 1. `build_export_schedule` correctly omits the out-of-range audio, but the plugin loop still tries to load the track’s plugins and aborts the export with a CLAP error, even though that track contributes nothing to the selected range. (Muted tracks are skipped; the range is not considered.)

**Impact:** An unrelated plugin can block a short range export with a confusing error; the user must bypass/mute/remove the track or change the range. Low severity but a real UX/logic mismatch with the range-filtered media policy.

**Fix direction:** Compute the range’s active track set from clips/notes (or at least skip tracks with no clip overlapping `[start_tick,end_tick)`), and defer/handle plugin errors for tracks that would be silent; alternatively make the error explicitly name that the plugin is outside the range.

---

### A5-13 — P3 — MIDI pitch bend survives All Notes Off; recorded MIDI drops CC and pitch bend

**Where**
- `crates/daw-engine/src/synth.rs:347–355` (`set_live_bend`)
- `crates/daw-engine/src/synth.rs:358–368` (`all_notes_off` clears damper/sustain but not `bend_ratio`)
- `crates/daw-engine/src/graph.rs:1190–1198` (pitch bend is applied to the synth and forwarded to CLAP; `AllNotesOff` at 1199–1212 does not reset it)
- `crates/daw-ui/src/recording.rs:774–801` (recorder handles NoteOn/NoteOff/AllNotesOff; `ControlChange`/`PitchBend` are explicitly ignored)

**Confidence:** Verified (code paths); impact is MIDI polish.

**Reachable path:** Hold a pitch-bend wheel off-centre and press Escape (“Release All Notes”), or unplug the controller while bent. `all_notes_off` releases voices but leaves `bend_ratio` where it was, so every subsequent live note on that track is detuned until another bend message arrives (the CLAP instrument is likewise left at the last bend). Separately, recording a performance with the mod wheel/pitch bend captures only the notes (`recording.rs:780`), so playback of the take is static.

**Impact:** Stuck bend after panic/unplug; recorded MIDI does not reproduce expression. The project model has no CC/pitch-bend lane, so the second half is a feature gap rather than a regression; the stuck bend is a real bug.

**Fix direction:** Set `bend_ratio = 1.0` in `all_notes_off` and queue a centre pitch-bend event to active CLAP instruments; for recording, at least capture bend/CC into a per-clip lane (model change) or document that only notes are recorded.

---

## Leads not yet traced (hypotheses, not findings)

1. **`StereoDelay` denormals while enabled.** The delay line has no explicit flush; with feedback 0.35 and silent input, buffer values can remain subnormal for tens of seconds before underflow, costing CPU on x86 without FTZ/DAZ. Worth a `perf` measurement with a silent delayed tail. (`fx.rs:272–348`.)
2. **Unbounded CLAP parameter lane ranges from a hand-edited project.** `Project::sanitized` enforces only finite/ordered `min`/`max` (`model.rs:1123–1141`); `ParamAutomation::value_at` denormalises against them (`command.rs:90–97`), so a JSON `max: 1e308` sends huge values to a plugin. Plugins should clamp, but the host could bound lane ranges to the introspected spec.
3. **Nested return sends are silently ignored.** `send_targets` are built only for `!returns_pass` (`graph.rs:720–732`); if the model permits `set_send_level(return, return, x)`, the send has no effect. Check the model guard; if it permits it, this is a P3.
4. **Freeze/bounce tail extends the arrangement.** `render_track` uses `ExportConfig::default()` (tail 1.5 s) and derives the new clip length from the rendered duration (`track_render.rs:115–122, 193–197, 279–283`), so freezing a track adds ~1.5 s to the song end and the next FullSong export. Outside my lane but fed by export defaults.
5. **`MediaLoader` worker panic leaves `jobs` stuck.** If `decode_audio_file` or `AudioStretch::exact` panicked on a pathological file, the reply is never sent, `jobs > 0` forever, and `is_loading()` stays true (`media.rs:45–57, 76–95`). I found no reachable panic in `audio_file`/`audio_edit` under the caps, but a panic guard/`catch_unwind` would make this robust.
6. **Truncated/corrupt files decode partially instead of failing.** `Err(SymphoniaError::IoError(_)) => break` and `DecodeError => continue` (`audio_file.rs:110–138`) return the frames decoded so far; a truncated recording is accepted as a shorter clip with no warning. Consider surfacing “decoded N of M frames”.
7. **32-bit `usize` casts in `TempoClipRender`.** `end.saturating_sub(output_offset) as usize` (`tempo_clip.rs:59`) truncates on 32-bit targets; the overflow guard later catches the total, but the span vector could be wrong before that. Not a target platform.
8. **Two app instances recording the same track/second share a take filename.** Same root as A5-2; `O_EXCL`/tempfile naming fixes it.
9. **Blocking file dialogs during a take.** The input ring holds 4 s (`audio_input.rs:16`); a native picker or a long UI stall > 4 s drops frames (counted and reported at finish). A lead for a guard “stop/finish the take before opening a modal picker”.
10. **`RangeTooLarge` excludes PDC.** The 4 GiB guard covers song+tail but not the extra `output_latency` frames written by the tail pass (`export.rs:303–306, 391`); at the limit the final data length could overflow by up to 131,072 frames. Purely theoretical (6+ hour exports).

## Unknowns needing a device, ear, or manual DAW run

- Loopback measurement of take head alignment (A5-10): record the metronome through a cable at 48 kHz/96 kHz, with and without a latency-reporting plugin, and measure the offset with `offset_ms = 0`; quantify the count-in transition jitter at 60 fps and under a UI hitch.
- Audibility of 96k→48k aliasing (A5-5): import a 30 kHz/20 kHz test tone at 96 kHz into a 48 kHz project; confirm the 18 kHz fold; check monitoring as well as playback.
- Device-error behaviour (A5-3): unplug the interface mid-take on ALSA/WASAPI; confirm whether CPAL keeps the callback alive and what the take length/status becomes.
- Long-take memory/time (A5-4): 30–60 min take at 48 kHz, measure RSS before/after Stop and the UI freeze duration.
- Hung-plugin trap (A5-6): simulate a CLAP plugin that sleeps in `process`; confirm the close guard/export dialog behavior and the manual cancel path.
- Master reverb level at high `size`/`mix` with sustained low-frequency input (fx.rs:513–541): check whether the soft clip is driven hard enough to be audible as distortion; no blow-up is possible, but the gain could be excessive.
- Denormal CPU creep on the master delay (lead 1): measure DSP load on a silent tail with a debug build/FTZ off.
- Whether a frozen track's reverb send still sounds correct after `export_tracks_to_wav` excludes sends (design expectation; listen to a freeze vs the live track).

## Top 3 risks in this lane

1. **Take loss around project lifecycle/undo (A5-1).** A recording is not part of the dirty check or the save/close guard; New/Open/Demo/drag-drop/close and Ctrl+Z can drop an entire performance with no prompt.
2. **Take durability and long-take memory (A5-2, A5-4).** Takes are written straight to the final WAV and the whole performance lives in RAM (1.38 GB/h) and is copied again on Stop; disk-full or a long take can lose the recording or freeze/crash the UI.
3. **Non-band-limited sample-rate conversion (A5-5).** 96 kHz media/monitoring in a 48 kHz engine folds high frequencies into the audible band (30 kHz → 18 kHz), an audible quality defect in a common configuration.

Runner-up: the missing export watchdog/close trap (A5-6), which can make a hung third-party plugin wedge the app.

## Subsystem verdict

**DSP kernels (synth/filter/delay/reverb/metronome) are RT-safe and well-defended against NaN/denormals; export length, tail, stem gain/pan and atomic destination handling are correct and in places rigorously tested. The weak area is the recording take lifecycle (project guards, atomic write, RAM growth) plus a real sample-rate-conversion quality gap; export robustness lacks a watchdog and progress truth.**
