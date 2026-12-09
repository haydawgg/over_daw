# A2 — Core timing / tempo / SMF / commands — deep audit

- **Agent:** A2
- **Lane:** `daw-core` timing, tempo, intervals, SMF codec, lock-free command/telemetry types
- **Tree:** `9dbdb8e59594c3325d314dfade41f69d63285ca0` (branch `polish/m3-ui-followups`)
- **Date:** 2026-12-08
- **Method:** read-only static audit; no cargo/rustc/rustfmt/clippy/git-write commands run. Findings labelled **Verified** are full read-throughs of the reachable path; **Likely** means strong static evidence not executed. The working tree also contains untracked audit documents (`.opencode/`, `audit/`, `DEEP_ANALYSIS-*.md`); nothing in them was read until after my own findings were formed (see §7).

## 1. Files read (lane, end-to-end)

| File | Lines |
| --- | --- |
| `crates/daw-core/src/time.rs` | 568 |
| `crates/daw-core/src/tempo.rs` | 471 |
| `crates/daw-core/src/intervals.rs` | 87 |
| `crates/daw-core/src/midi.rs` | 407 |
| `crates/daw-core/src/command.rs` | 818 |
| `crates/daw-core/src/shared.rs` | 116 |
| `crates/daw-core/Cargo.toml` | 12 |

## 2. Supporting reads (outside lane; used only to trace call paths / data flow)

- `crates/daw-core/src/lib.rs` (full), `crates/daw-core/src/file_io.rs` (full)
- `crates/daw-core/src/model.rs` — `AudioClip`/`Clip` 260–454, `TransportState`/`Project`/`sanitized` 780–1119, `track`/`track_mut`/`add_clip` 1360–1419, 1540–1834, `compile_sequence` 2040–2168, trim tests 2160–2450, `add_audio_clip` 1660–1744
- `crates/daw-engine/src/sequencer.rs` (full, 1278), `graph.rs` (1–120, 280–513, 840–1519), `metronome.rs` (60–249), `tempo_clip.rs` (full), `clap_host.rs` (1660–1709)
- `crates/daw-ui/src/main.rs` (transport/engine-sync/tempo paths ~500–560, 640–720, 815–865, 1235–1264, 1840–1930, 2020–2170), `engine_commands.rs` (full), `tempo_lane.rs` (full), `project_files.rs` (715–781), `timeline.rs` (330–380, 2195–2224, 2330–2410), `recording.rs` (190–269, 905–935), `transport.rs` (500–589), `track_render.rs` (180–219)
- Root `Cargo.toml` (full), midly 0.5.3 dependency source (`~/.cargo/registry/.../midly-0.5.3/src/smf.rs`, relevant parse/collect sections) to verify malformed-file behaviour
- Tests in lane files and `sequencer.rs` were read to establish documented behaviour; **no test was executed**.

## 3. Coverage — checklist 2 (timing & tempo)

### 2.1 Tick↔sample round-trip at multiple BPM/rates/PPQ
**Clean.** `time.rs:201-227` uses nearest rounding in both directions; `TempoMap` does the same with per-segment anchors (`tempo.rs:174-208`, `254-290`). The truncation/rounding guards are correct (`samples <= 0.0 || !finite → 0`).

Analytic check of worst realistic case: PPQ is fixed at 960 (`time.rs:7`); at the slowest supported rate (8 kHz) and `MAX_BPM=300` the step is `8000·60/(300·960) = 1.6667 samples/tick`. A tick→sample→tick round trip can then err by at most `0.5/1.6667 ≈ 0.30 tick`, so nearest rounding always recovers the same tick. At 44.1 kHz/123 BPM the step is `44_100·60/(123·960) = 22.4076 samples/tick`; max round-trip error `0.022 tick`. Exactness would only fail below ~4.8 kHz at 300 BPM, below every real device rate. Tests assert round trips at 44.1/48 kHz and 8/44.1/48/192 kHz maps (`time.rs:377-395`, `tempo.rs:428-457`), including a `tick > 2^53` anchor (`tempo.rs:459-470`). No mismatch found by inspection.

### 2.2 Floor vs round used consistently
**Clean.**
- Scheduling uses round: `tick_to_sample` (`time.rs:201-212`, `tempo.rs:174-180`); `Sequencer::resync_event_idx` deliberately treats `sample == playhead` as pending via `partition_point(< playhead)` (`sequencer.rs:540-545`).
- Display uses floor: `playhead_tick_display` (`sequencer.rs:327-332`), `sample_to_musical_position` (`time.rs:275-283`), metronome beat lookup (`metronome.rs:213-221`).
- Chase compensates rounding by scanning `[tick-1, tick+2)` from `sample_to_tick_floor` (`sequencer.rs:570-575`), then filters precisely with `position(start) < target && position(end) > target` (`553-568`).
- `snap_tick` is nearest, `snap_tick_floor` is floor (`time.rs:151-172`); UI drags use floor and quantize uses nearest, which matches their semantics.
No place was found where a floor conversion is used for event scheduling without the ±1 window (or vice versa).

### 2.3 Tempo-map insert/move rescaling
**Clean as arithmetic; adoption policy has a P2 (see P2-3).**
- `normalize_tempo_points` drops tick 0, sorts, last-duplicate-wins, then clamps (`tempo.rs:15-30`). Order of clamp-after-dedup matches the test (`tempo.rs:310-348`).
- `TempoMap::new` computes each segment's elapsed time from the previous stored change (`tempo.rs:68-90`) and `tick_to_seconds`/`tick_to_sample` add the pre-first-change time at the base tempo (`tempo.rs:136-143`, `174-180`). I checked continuity at the first change: at `tick = changes[0].tick` the map path `first_change_time(rate) + 0` uses the same arithmetic as `time::tick_to_sample` (`tempo.rs:240-244`, `293-295`), so there is no half-sample jump.
- UI edits remove the old point, push the new one, re-normalize, and call `Project::retime_audio_for_tempo` (`tempo_lane.rs:220-237`); audio seconds are preserved by `AudioClip::retime` (`model.rs:415-440`, test 2172–2200). MIDI is tick-based so no rescale is needed.
- Numeric example of the retime path: audio clip at tick 480, length 1920 at 120 BPM, `duration_secs = None`. Insert 60 BPM at tick 960. Old duration = 1.0 s; new end = 960 + 0.75 s at 60 BPM = 1680 ticks; `duration_secs = Some(1.0)` (`model.rs:2172-2185`). Correct.

### 2.4 Loop wrap at exact end, zero-length, cursor past end
**Clean.** `next_loop_segment` (`time.rs:324-371`):
- `remaining_frames == 0` returns a zero step (guarded).
- `!loop_enabled || end <= start` renders linearly (zero-length/nested-invalid loop guard).
- cursor `>= end` wraps via `wrap_sample_in_loop` before computing the span.
- a buffer ending exactly on `loop_end` reports `hit_loop_end = true` and `next_cursor = loop_start` (test `time.rs:498-526`); multiple wraps in one buffer converge (`time.rs:506-525`).
- `Sequencer::process_block` splits at `next_change_sample` inside the span (`sequencer.rs:410-419`), so a tempo change inside a loop iteration is sample-split without a spurious wrap.
- the loop-end drain only forwards NoteOffs at `ev_sample <= loop_end_sample` and then releases/revives spanning notes via `release_source` + chase (`sequencer.rs:493-512`, `553-591`). Since `compile_sequence` guarantees start < end for every note (`model.rs:2066-2095`) and clips are clamped to `clip_end`, no stuck-note path was found.

One latent caveat (not a finding): `wrap_tick_in_loop`/`wrap_sample_in_loop` return the input unchanged for positions **before** the loop start (`time.rs:287-303`); they are not used by the engine (engine uses `next_loop_segment`), so this is only an API footgun.

### 2.5 Snap / swing / grid / triplets
**Clean for what exists; no swing or triplet feature exists in the tree.** `GridDivision` has Bar/Beat/Eighth/Sixteenth/ThirtySecond/Off only (`time.rs:110-149`); grep across `crates/` for `swing`/`triplet` returns nothing. Snap arithmetic itself is overflow-safe: `snap_tick` computes in `u128` and clamps (`time.rs:153-163`); `snap_tick_floor` cannot overflow (`167-172`). The piano roll's "snap off + quantize" fallback to 1/16 exists at `piano_roll.rs:1311-1315`. Not a defect unless triplets/swing are advertised; I found no advertisement.

### 2.6 Overflow in tick/sample arithmetic
**Core conversions safe; one cross-lane import path is not (P3-2).** All core conversions cast through `f64` and then `as u64`, which saturates in Rust; `tick as f64` loses precision only beyond ~10,000 years of musical time. `time.rs` guards zero sample rate. `snap_tick` uses `u128`. The only checked overflow is `model.rs:1576-1577` (`bars * bar_ticks`) fed by the SMF importer; see P3-2.

### 2.7 BPM clamped at every entry
**Clean.**
- UI BPM drag: `DragValue::range(MIN_BPM..=MAX_BPM)` (`transport.rs:531-536`); tap tempo clamps (`transport.rs:109`, `562-564`).
- Tempo-lane editor: range + `normalize_tempo_points` (`tempo_lane.rs:198-205`, `231-234`).
- Load/import: `Project::sanitized` clamps `transport.bpm` (`model.rs:1009-1011`); tempo points are normalized/clamped (1011); MIDI import clamps both `bpm` from µs/beat and each point (`midi.rs:91-99`).
- Conversion entry points: `clamp_bpm` in `samples_per_beat`, `tick_to_sample`, `sample_to_tick`, `sample_to_tick_floor` (`time.rs:176-242`), and `TempoMap::constant`/`new` (`tempo.rs:68-99`). Non-finite falls back to 120.
No unclamped production path found. (Clamping *changes* extreme imported tempos; see P3-7 note.)

### 2.8 Sample-accurate automation / MIDI chasing across loop and tempo changes
**Clean in the core/sequencer data structures.** `SequenceNoteIndex` precomputes spans and indexes NoteOns by `(track_id, note_id)` (`command.rs:116-156`); `swap_prepared_sequence` keeps only voices whose span actually contains the new playhead (`sequencer.rs:278-307`); loop wrap and seek both release, resync and chase (`sequencer.rs:425-432`, `493-512`). Automation is evaluated per 256-frame chunk when any lane is active (`graph.rs:1020-1025`), i.e. ~5.3 ms at 48 kHz, not sample-accurate — a deliberate cost/accuracy trade; no defect found in the interpolation or loop remapping (`automation_value` clamps and flat-holds, `model.rs:772-788`). Pitch-bend/CC state is not sequence data at all (see P2-1), so "chase bend after a jump" is currently not applicable.

## 4. Coverage — checklist 5 (persistence & SMF)

- **Round-trip of notes/tempo/name:** verified by read-through of `midi.rs:68-177` and `186-302` and the round-trip test (`midi.rs:322-359`). Notes are re-created at absolute ticks, velocity/pitch preserved, track names preserved. Tempo points that are exactly representable in MIDI µs/beat (e.g. 125, 150) round-trip exactly; arbitrary BPM is quantised to µs by the format (`midi.rs:192`, `216`) — inherent, P3 note.
- **Bend/CC/program/channel:** **not persisted** (P2-1).
- **Meter:** written on export, **ignored on import** (P2-2).
- **Malformed/truncated:** no panic path in `midi.rs` (no production `unwrap`/`expect`/`panic!`; `Smf::parse` returns `Result`), but malformed data is silently *accepted partially* because midly is compiled without `strict` (P3-1), and a crafted large file can OOM/overflow (P3-2).
- **Tempo adoption:** inconsistent guard (P2-3).
- **SMPTE timing:** correctly rejected with an actionable error (`midi.rs:70-73`, `43-48`). **Clean.**
- **PPQ rescale:** absolute ticks are rescaled, not deltas, so no accumulated drift (`midi.rs:86-88`, `311-316`); test 480→960 PPQ (`midi.rs:361-406`). **Clean.**
- **Atomic write:** MIDI export goes through `write_atomically` (`midi.rs:304-309` → `file_io.rs:40-44`). **Clean.**

## 5. Coverage — checklist 1 for `command.rs` / `shared.rs`

- **No locks on the RT path:** `command.rs` and `shared.rs` contain no `Mutex`/`RwLock`/`Condvar`/channel. All shared state is atomics (`command.rs:451-706`) or `rtrb` queues owned by `graph.rs` (`graph.rs:30-31`, `897-902`).
- **Bounded queues:** command/midi/garbage/CLAP rings are 512 slots; garbage has a further 16 fixed overflow slots (`graph.rs:30-31`). `Garbage` is moved by value, no allocation in `retire_garbage` (`graph.rs:1491-1516`).
- **Allocation-free construction/publish:** `SharedTelemetry::publish` takes slices and does atomic stores/CAS only (`command.rs:544-600`); `PreparedSequence`/`PreparedAudioClips` are built UI-side (`command.rs:106-113`, `209-224`); the audio side only swaps/replaces them (`sequencer.rs:255-307`, `graph.rs:1384-1410`). `atomic_max_f32` is a CAS loop over `AtomicU32` (`command.rs:683-706`), no allocation.
- **Telemetry consistency:** writer seqlock pattern `odd → fence(Release) → payload Relaxed → sample_position Release → even Release` (`command.rs:562-599`); reader uses `Acquire` generation, Relaxed payload, `Acquire` fence, re-check (`647-679`). This is the standard reader-side fence pattern; no torn-snapshot or wrap concern in practice. Peak reset (`swap(0)`) is racy with publish by design (meter maximum, not exact accounting) and re-checks the slot's `track_id` to discard a reassigned slot (`625-644`).
- **Overflow/backpressure semantics:** `record_dsp_load` max-merges and counts `>1.0` overruns (`command.rs:533-542`); leaked garbage is counted, not freed on the audio thread (`graph.rs:1491-1516`). UI-side `EngineCommands` retries pushes each frame (`engine_commands.rs:21-41`); `drain_engine_queues` calls `flush()` every frame (`main.rs:1235-1244`).
- **Checklist 1 print-level cleanliness:** production code in `command.rs`/`shared.rs`/`intervals.rs` has no `unwrap`/`expect`/`panic!`/`unsafe` (only tests and `unwrap_or*` methods). **Clean.**

**Verdict for checklist 1:** the types and their RT contract are sound. Adjacent back-pressure policy (unbounded UI pending deque; per-block drain bounded only by ring capacity) is listed as a lead, not a core-type defect.

## 6. Findings

### P2-1 — SMF import/export drops every channel-voice datum except notes (CC, pitch bend, program, aftertouch, channel identity)

- **Where:** `crates/daw-core/src/midi.rs:108-136` — only `NoteOn`/`NoteOff` are matched; `MidiMessage::ControlChange`, `PitchBend`, `ProgramChange`, `ChannelAftertouch`, `PolyAftertouch` fall into `_ => {}` (`:133`), and all non-Midi/known meta events fall into `_ => {}` (`:136`). `ImportedMidiTrack` has only `name/notes/length_ticks` (`:15-20`). Export emits only `TrackName`, `NoteOn`, `NoteOff`, `EndOfTrack` (`:230-296`), one channel per project-track index (`:231`).
- **Confidence:** Verified (full read of importer/exporter; `model.rs` has no CC/bend lane for MIDI clips, so there is no downstream sink either).
- **Reachable path:** `File → Import MIDI` → `project_files.rs:757-780` → `import_midi_file` (`midi.rs:180-183`) → `import_midi_bytes`; `Export MIDI` → `project_files.rs:725-743` → `export_project_to_midi_bytes`.
- **Impact:** a performance that uses sustain (CC64), modulation (CC1), volume (CC7) or pitch bend imports as bare note on/offs. Re-exporting the project permanently destroys the controller data. Program changes are dropped, so every imported instrument track plays the project's default synth patch; channel identity is dropped on import and reassigned as `track_index % 16` on export, so a GM file's channel-10 drums become a melodic track (and move channel) on re-export. This is silent: the status bar only reports "Imported N of M MIDI tracks".
- **Fix direction:** add per-track MIDI controller data to `ImportedMidiTrack` (at minimum `(tick, channel, kind, value)` plus program/channel), define a clip-level CC/pitch-bend representation (or a project-level "MIDI passthrough" lane), and emit those events in `export_project_to_midi_bytes`. If preserving CC is out of scope, emit a prominent import warning listing the dropped event classes and document the loss. Test: import a file containing CC64-down/CC64-up, a pitch bend and a program change, then re-export; compare the event set (or at least assert warning text).

### P2-2 — SMF time signature is written on export but ignored on import; non-4/4 content lands on the wrong bar grid

- **Where:** import has no `MetaMessage::TimeSignature` arm (`midi.rs:90-137`, fallthrough at `:136`); export writes the project meter (`midi.rs:193-209`). Import then rounds clip length with the **project's** bar, not the file's (`model.rs:1566-1577`).
- **Confidence:** Verified.
- **Reachable path:** import a 3/4 or 6/8 `.mid` into a fresh 4/4 project (or re-import OverDAW's own 3/4 export into a 4/4 project) via `project_files.rs:757-780`.
- **Impact (numeric):** a 3/4 bar is `3 × 960 = 2,880` ticks; a 4/4 project bar is `4 × 960 = 3,840`. `import_midi` computes `bars = ceil(2880/3840) = 1`, `clip_len = 3840`. The imported 3/4 bar therefore occupies ticks 0–2,880 of a 3,840-tick clip: a 960-tick silent tail, bar lines 960 ticks late relative to the music, and every subsequent 3/4 bar accumulates the same 960-tick offset (two 3/4 bars = 5,760 ticks, i.e. 1.5 project bars; four = 11,520 = 3 project bars). Looping the clip inserts 960 ticks of silence per loop. For 6/8 the same arithmetic applies (`ticks_per_bar = 2,880`).
- **Fix direction:** parse the first `TimeSignature` meta (conductor track preferred, else first track) into `ImportedMidi { time_signature: Option<TimeSignature> }`; adopt it under the same empty-project guard as tempo, and round clip length with the imported signature when adopted. Test 3/4 and 6/8 export→import→export.

### P2-3 — MIDI tempo adoption is asymmetric: MIDI notes block it, audio clips do not

- **Where:** `crates/daw-core/src/model.rs:1550-1563`. `has_existing_notes` only scans `track.clips[..].notes` (`:1551-1555`); the guard is `!has_existing_notes && self.tempo_points.is_empty() && let Some(bpm) = imported.bpm`, then `transport.bpm` is overwritten and `retime_audio_for_tempo` runs (`:1558-1563`). Audio clips live in `track.audio_clips`/`track.frozen` and are never consulted.
- **Confidence:** Verified (call path read; `retime_audio_for_tempo` at `model.rs:880-894`).
- **Reachable path:** an audio-only project (recorded WAV, no MIDI notes, no tempo points) → `File → Import MIDI` at a different BPM (`project_files.rs:757-780` → `import_midi`).
- **Impact (numeric):** a 4-bar 4/4 drum loop at 90 BPM is `16 beats × 60/90 = 10.6667 s = 15,360` ticks. Import a MIDI file at 140 BPM: the project tempo jumps to 140 and `retime` preserves the clip's 10.6667 s, so its tick length becomes `10.6667 × 140 × 960/60 = 23,893` ticks ≈ **6.22 bars** at 3,840 ticks/bar. The loop no longer ends on a bar line, and the grid/metronome jump from 90 to 140 without a prompt. Conversely, adding a single MIDI note to the project blocks adoption, so the same file then plays at the project's 90 BPM. Behaviour depends on which kind of content the project happens to contain.
- **Fix direction:** define one adoption rule and apply it to both content kinds (count non-empty `audio_clips`/`frozen` as musical content, or always ask: "Use file tempo (140) / Keep project tempo (90)"). Test both audio-only and note-containing projects.
- **Note:** this is the only finding in my report whose anchor is outside the lane list (`model.rs`); it is nonetheless the tempo-adoption rule my checklist explicitly asks to verify. Cross-check with the model/persistence lane.

### P3-1 — Malformed/truncated SMF is silently partially imported (midly built without `strict`)

- **Where:** `crates/daw-core/src/midi.rs:68-73` (`Smf::parse(bytes)?`); `crates/daw-core/Cargo.toml:10` and root `Cargo.toml:25` (`midly = "0.5"`) leave midly's default features on. `strict` is **not** enabled.
- **Confidence:** Verified against midly 0.5.3 source: in non-strict mode `EventIter::into_vec` stops reading a track at the first malformed event (`smf.rs:757-776`), `Chunk::read` substitutes the remainder of the file when a declared chunk length runs past EOF (`smf.rs:450-466`), invalid chunks/duplicate headers are ignored, and `validate_smf` only rejects wrong track counts under `strict` (`smf.rs:242-254`). Therefore a truncated file returns `Ok` with a shortened last track.
- **Reachable path:** `File → Import MIDI` on a truncated/corrupt `.mid` → `import_midi_bytes` returns `Ok` → status reports "Imported N of M MIDI tracks" with no error.
- **Impact:** silent note loss and silent tempo-point loss; the user believes the import is complete, then saves over the only copy.
- **Fix direction:** enable `midly`'s `strict` feature (`midly = { workspace = true, features = ["strict"] }` in `daw-core`, or add `features = ["strict"]` to the workspace entry) so parse errors surface; alternatively pre-validate chunk lengths against EOF and treat any short read as an error. Add tests with a truncated header, a truncated track chunk, and an invalid running-status byte.

### P3-2 — Crafted SMF can exhaust memory and overflow the imported clip-length multiplication

- **Where:** whole-file read `midi.rs:180-183`; `Smf::parse` `midi.rs:69`; `rescale_tick` `midi.rs:311-316`; `bars * bar_ticks` `model.rs:1576-1577`.
- **Confidence:** Likely (arithmetic verified; needs a crafted file and enough RAM for midly's event Vec to be reached before the overflow).
- **Mechanism / numbers:** with source `PPQ = 1` (`Timing::Metrical(1)`, legal in the header) `rescale_tick` multiplies source ticks by 960. `abs_src_tick` accumulates `u28` deltas (max 268,435,455). About **71.6M maximum deltas** reach `u64::MAX/960 ≈ 1.92e16` source ticks; at a minimum of 4 bytes/event (4-byte delta + running status + 2 data bytes is actually 6–7) that is still ≥ ~290 MB of file, ~430–500 MB realistically. `rescale_tick` then saturates/approaches `u64::MAX`, `bars = length_ticks.div_ceil(3840)` ≈ 4.8e15 and `bars * 3840` overflows `u64` — debug panic at `model.rs:1577`, release wrap to a tiny clip. Independently, midly reserves `raw.len()/3` `TrackEvent`s (dependency `smf.rs:753-760`) with ~24–32 bytes each, so the same file drives a ~2 GB parse allocation on the UI thread.
- **Impact:** debug builds panic on import; release builds silently create a wrong-length clip and then allocate several times the file size (UI freeze/OOM) before any validation.
- **Fix direction:** cap SMF file size, event count and maximum track length on import (a project already has `MAX_TRACKS`); use `checked_mul` and reject `length_ticks` above a sane limit (e.g. 24 h of ticks) with an actionable error; parse with a bounded reader or `SmfBytemap` if possible. Test `rescale_tick`/`bars` boundary directly and a fuzz corpus of truncated/huge-delta headers.

### P3-3 — u28 delta truncation shifts every later exported event earlier

- **Where:** tempo deltas `midi.rs:211-222`; note deltas `midi.rs:265-283`.
- **Confidence:** Verified static.
- **Mechanism:** `delta = delta.min(0x0FFF_FFFF)` but `last_tick = point.tick` / `prev_tick = tick` stores the **unclamped** tick. Every subsequent delta is therefore relative to a tick that was never emitted.
- **Impact (numeric):** `0x0FFF_FFFF × 1/960 beat / (120/60) = 139,810 s ≈ 38.8 h` at 120 BPM. A project with a gap larger than that exports later events `(gap − 268,435,455)` ticks early. Pathological but a real correctness bug in the codec.
- **Fix direction:** split long gaps with harmless meta events, or return a typed `MidiFileError` when a delta exceeds u28; add a test with a gap just above the limit.

### P3-4 — Tempo-map-only MIDI files cannot be imported, with a misleading error

- **Where:** `midi.rs:156-165` only pushes tracks with notes (`if !notes.is_empty()`); `project_files.rs:757-780` restores the pre-import project when `imported.tracks` is empty and reports "No MIDI tracks imported. The file is empty or the track limit was reached."
- **Confidence:** Verified.
- **Reachable path:** import a `.mid` containing only `Tempo`/`TimeSignature` meta (a common way to share a tempo map) into an empty project.
- **Impact:** the tempo adoption is applied inside `Project::import_midi` and then thrown away by the rollback; the user gets a false "file is empty" message even though the file parsed and had tempo events.
- **Fix direction:** allow a tempo-only result to apply `bpm`/`tempo_points` under the adoption rule and report "Imported tempo map (N changes)"; distinguish "no notes" from "track limit reached" in the status. Test a tempo-only SMF.

### P3-5 — `TempoMap` is cloned, normalized and re-sorted on every call; `Project::tempo_map()` runs per UI frame

- **Where:** `tempo.rs:68-90` (`points.to_vec()`, `normalize_tempo_points`, push per change), exposed by `Project::tempo_map` (`model.rs:875-877`). Per-frame call sites: `main.rs:1853` (transport row) and `timeline.rs:367` (timeline draw), plus recording/tempo paths.
- **Confidence:** Likely (mechanism verified; frame-time impact unmeasured).
- **Impact (numeric):** 5,000 imported tempo events = 80 KB copy + ~5,000·log₂(5,000) ≈ 61k comparisons per call; ≥2 calls/frame at 60 fps ≈ 7.3M comparisons/s and ~9.6 MB/s of allocation churn. Default projects (0–5 points) are negligible; rubato-heavy MIDI imports would add avoidable frame time and allocator pressure on the UI thread.
- **Fix direction:** cache the `TempoMap` on `Project` with a tempo revision bump on `tempo_points`/`transport.bpm` edits, or accept a pre-sorted `&[TempoPoint]` fast path that skips `to_vec`+sort when the points are already normalized. Pair with a profile on a 5k-point project before changing the architecture.

### P3-6 — `Command::SetBpm` silently does nothing for any project with tempo points

- **Where:** `command.rs:292-293` documents "Update tempo in BPM"; `graph.rs:1274-1276` forwards to `Sequencer::set_bpm`; `sequencer.rs:126-136` returns early when `!self.tempo_map.is_constant()`.
- **Confidence:** Verified. UI currently uses `SwapTempoMap` (`main.rs:713-715`, `1879-1883`), and `Command::SetBpm` is only sent by `engine_commands.rs` tests, so this is not user-reachable today.
- **Impact:** the lock-free API has a public command with surprising semantics; a future UI path or external embedder that sets only BPM will keep playing at the old tempo while the caller believes it changed it. The test at `sequencer.rs:917-989` only covers the constant-map path.
- **Fix direction:** either remove `SetBpm` (and its coalescing arm) in favour of `SwapTempoMap`, or implement it as "rebuild a map with the new base BPM at the same playhead" and document the tempo-point behaviour; add a non-constant-map test.

### P3-7 — Non-power-of-two time signatures are accepted but truncated/misrepresented

- **Where:** `time.rs:43-52` uses integer division `(PPQ*4)/denominator`; `time.rs:50-52` then multiplies by the numerator. `midi.rs:194` writes `denominator.trailing_zeros().min(7)` as the SMF denom power. `Project::sanitized` only enforces `denominator >= 1` (`model.rs:1013-1015`).
- **Confidence:** Verified (arithmetic); reachable only via hand-edited/corrupt project JSON (the UI meter dropdown offers standard power-of-two values, and SMF import ignores meter entirely — P2-2).
- **Impact:** denominator 7 → `3840/7 = 548` ticks/beat instead of 548.57, so a 7-beat bar is 3,836 ticks rather than 3,840 (−4 ticks/bar, 0.10%); denominator 3/6/12 exports as 1/4/8. Denominator 0 is silently treated as 1 (a 3,840-tick "beat"). Any of these makes bar lines drift for a malformed project.
- **Fix direction:** validate `TimeSignature` against a supported set in `Project::sanitized` and on import (reject with an actionable error or snap to the nearest supported meter); use a rational/f64 tick calculation if arbitrary denominators are intended. Test denominator 3, 7, 0.

## 7. Leads not yet traced (hypotheses, not findings)

1. **`tick_delayed_by` exact-multiple-of-loop-length edge** (`sequencer.rs:344-362`): when `(delay − (playhead − loop_start)) % loop_len == 0`, `sample = end − 0 = end`, and `sample_to_tick(end)` returns the loop-end tick rather than the loop-start tick. Automation/fader values for the frame heard at the wrap could then use the end-of-loop automation value for one chunk. Requires a PDC latency that is an exact multiple of the loop length. Cross-lane (sequencer), impact Unknown.
2. **Per-block command drain budget** (`graph.rs:1217-1218`, ring capacity 512 at `graph.rs:30`; UI backlog `engine_commands.rs:8-41` is an uncapped `VecDeque`): if the audio callback stalls, the UI backlog can grow without bound, and when the callback recovers up to 512 commands (some expensive, e.g. sequence/CLAP node swaps) are applied in one block, risking a deadline overrun. I did not measure a realistic flood; the UI does coalesce common commands and flushes every frame. Cross-lane.
3. **`Shared<Track>` copy-on-write deep clone** (`shared.rs:54-58`): any `track_mut()`/`&mut **track` forces `Arc::make_mut`, cloning the whole `Track` (clips, notes, audio-clip Vecs) whenever a history/saved snapshot still shares it. Not a core-lane defect and the COW design is sound, but it is a footgun for per-frame mutable access; the prior synthesis records such a path in `clap_ui.rs` (other lane). Worth a profile on a 100k-note track before relying on COW for undo memory.
4. **Nondeterministic note IDs for notes left open at EOF**: `midi.rs:142-154` iterates a `HashMap` when closing open notes, so IDs/order for those notes vary between runs (events are later sorted by start/pitch, so playback is unaffected). Cosmetic reproducibility issue; not worth a finding.
5. **`TempoMap` tick-0 points are silently dropped** (`tempo.rs:18`), including a point whose BPM differs from `transport.bpm`. Documented ("base tempo at tick zero"), but a programmatic caller that passes a tick-0 change gets no warning. Consider a debug assert or an `Option<f64>` base parameter.
6. **SMF Format 2 (Sequential) is not rejected:** `import_midi_bytes` never inspects `smf.header.format` (`midi.rs:68-73`); each pattern is merged as a parallel track at tick 0. Format-2 files are rare; unverified whether any user-facing tooling produces them. If confirmed, reject with the existing `UnsupportedTimecodeTiming`-style error or import each sequence separately.

## 8. Unknowns needing a device, ear or manual DAW run

- **Audible loop-seam click:** `process_block` calls `release_source(Sequencer)` on every loop wrap (`sequencer.rs:509`); the synth's release envelope should hide it, but I could not listen. Manual: loop a sustained/legato note across the boundary at high BPM and listen for a click.
- **Truncated-file UX:** exact behaviour of midly on the user's real corrupt files (my P3-1 is from dependency source, not an executed import).
- **Rubato MIDI import:** whether a 5k-tempo-point file actually causes UI frame drops (P3-5 is unmeasured).
- **PDC/loop exact-multiple case:** needs a host with a known plugin latency and a loop whose sample length equals that latency (lead 1).
- **Third-party SMF quirks:** files with duplicate headers, unexpected chunk IDs or running-status resets; non-strict midly silently ignores these (P3-1).
- **GM playback expectations:** whether users expect channel-10 drums/GM programs; that determines whether P2-1 is a data-loss bug or a documented scope limit.

## 9. Top 3 risks in this lane

1. **SMF fidelity is note-only (P2-1 + P2-2):** controller/pitch-bend/program/channel data and the time signature are silently lost on import, and the meter loss shifts every non-4/4 bar. This is the largest user-visible correctness gap in the subsystem.
2. **Tempo adoption is state-dependent (P2-3):** importing MIDI into an audio-only project silently replaces the project tempo and re-bars the audio; importing into a project with one note does not. Users cannot predict the result and are not warned.
3. **Malformed/oversized SMF handling (P3-1/P3-2):** corrupt files are partially imported with a success message, and a crafted file can OOM the UI or overflow the clip-length multiplication. A trust boundary with no size/event cap.

**Subsystem verdict:** the core timing/tempo math in this lane is **healthy** — round-trip, loop-boundary, tempo-boundary and BPM-clamping evidence is strong, and the lock-free command/telemetry types are sound. The weaknesses are at the **SMF trust boundary and in tempo-adoption policy**, not in the tick/sample arithmetic.

## 10. Brief comparison with prior audit (formed after the findings above)

The untracked `DEEP_ANALYSIS-2026-12-08-synthesis.md` independently lists a P2-6 "SMF import/export drops meter, controllers, pitch-bend and channel identity… tempo adopted only into a note-less, tempo-point-less project" — same mechanisms I found, with the same `midi.rs:90-137`/`engine_commands` anchors, so that item is corroborated. Its timing verdict ("Core conversions/boundaries tested; 0 round-trip mismatches") matches my independent clean result. My additional items beyond that summary are the strict-mode truncation mechanism (P3-1), the crafted-file clip-length multiplication (P3-2), the `SetBpm` no-op (P3-6), the per-frame `TempoMap` rebuild (P3-5), and the tempo-only import rollback (P3-4). I did not read the other two audit files in detail.
