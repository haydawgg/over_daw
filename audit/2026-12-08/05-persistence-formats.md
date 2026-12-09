# OverDAW Deep Analysis — Persistence & File Formats (05/10)

- **Mode / scope:** `subsystem:persistence` — checklist 5. Project JSON serde,
  recovery snapshots, app settings, MIDI SMF, audio decode (untrusted files),
  WAV/MIDI export writing, CLAP state blobs, clipboard JSON, internal
  worker JSON. Out of scope: RT thread, DSP, UI focus (other subagents).
- **Tree:** branch `polish/m3-ui-followups`,
  HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0`
  ("Review fixes: contain status pill width, viewport-based dialog scroll heights").
  `git status` at start and finish: clean except pre-existing untracked
  `.opencode/skills/daw-deep-analysis/*` and root `DEEP_ANALYSIS-2026-12-08*.md`
  (not read for findings, not overwritten). `target/` is gitignored.
  No repo files were modified except this report.
- **Prompt count discrepancy:** the task says 56 `.rs` files under
  `crates/*/src`; the tree actually contains **60**. All 60 were read.
- **Files read — deep (40):**
  `daw-core`: `model.rs` (all 3166 lines), `command.rs`, `file_io.rs`,
  `midi.rs`, `shared.rs`, `time.rs`, `tempo.rs`, `history.rs`, `intervals.rs`,
  `lib.rs` (10/10).
  `daw-engine`: `audio_file.rs`, `export.rs`, `audio_edit.rs`,
  `audio_input.rs`, `midi_in.rs`, `tempo_clip.rs`, `host.rs`, `lib.rs` (8).
  `daw-plugins`: `framework.rs`, `lib.rs`, `chorus.rs`, `compressor.rs`,
  `delay.rs`, `drums.rs`, `dsp.rs`, `keys.rs`, `reverb.rs` (9/9).
  `daw-ui`: `project_files.rs`, `media.rs`, `app_settings.rs`,
  `audio_settings.rs`, `plugin_worker.rs`, `clipboard.rs`, `clip_process.rs`,
  `clip_edit.rs`, `track_render.rs`, `capture.rs`, `midi_input.rs`,
  `tempo_lane.rs` (12).
  `overdaw-clap/src/lib.rs` (1).
- **Files read — skim/partial (20):** `daw-engine`: `clap_host.rs`
  (persistence-relevant sections 120–339, 700–949 deep; rest skim + grep),
  `fx.rs`, `graph.rs`, `sequencer.rs`, `synth.rs`, `metronome.rs`
  (headers + persistence greps; no serde/file IO exists in them outside
  the sections noted). `daw-ui`: `clap_sync.rs` (90–308 plus head),
  `recording.rs` (finish/recording-path sections deep, rest skim),
  `main.rs` (settings/recovery/decode sections + greps),
  `clap_ui.rs`, `command_palette.rs`, `engine_commands.rs`,
  `keyboard_input.rs`, `mixer.rs`, `piano_roll.rs`, `status_bar.rs`,
  `theme.rs`, `timeline.rs`, `track_inspector.rs`, `transport.rs`
  (heads + persistence greps).
- **Manifests read in full (6):** root `Cargo.toml` + all five crate
  `Cargo.toml`. Serde-relevant facts: workspace pins
  `serde = { version = "1.0", features = ["derive", "rc"] }`,
  `serde_json = "1.0"`, `midly = "0.5"`, `hound = "3.5"`,
  `symphonia = 0.5, default-features = false, features = [wav, flac, mp3, ogg, vorbis, pcm]`;
  `daw-core` depends only on serde/serde_json/midly/tempfile/same-file;
  `daw-engine` adds the CPAL backend features (asio/jack/pipewire/realtime*
  forward to cpal; not compiled here). No `deny_unknown_fields` anywhere.
- **References read:** `.opencode/skills/daw-deep-analysis/references/
  {architecture-map,checklists,report-template}.md` (all).
- **Commands run (exact):**
  - `cargo test -p daw-core --lib` → **56 passed**.
  - `cargo test -p daw-engine --lib -- audio_file:: export::` → **14 passed**.
  - `cargo test -p daw-ui --bin daw-ui -- app_settings project_files` → **3 passed**.
  - Scratch repro crate at `/tmp/opencode/repro05` (path deps on
    `daw-core`/`daw-engine`, outside the repo) run twice with
    `cargo run` — results cited per finding as "repro05".
  - Not run: full workspace tests, `cargo fmt --check`, clippy, GUI/ear checks.
    See *Not checked*.

## Executive summary

Project files are written atomically, refuse to overwrite their own media,
and fail safe (current project preserved) on torn JSON — the plumbing is good.
What is missing is a *format*: there is no version field, `#[serde(default)]`
coverage is patchy, and `sanitized()` silently truncates/repairs on load, so
older/newer/hand-edited files either fail wholesale or lose data silently.
MIDI import silently discards CC/pitch-bend/programme/channel/time-signature
and mangles overlapping same-pitch notes; truncated audio files decode as
"OK" shortened clips. Settings never crash-loop (corrupt → defaults), but the
reset is silent and then persisted. No size caps exist on any untrusted
project/MIDI/audio read path or on the decoded-audio cache.

## Format inventory

| Format | Where | Versioning | Defaults / missing-field behaviour | Error handling |
|---|---|---|---|---|
| Project `.json` (`Project`) | `daw-core/src/model.rs:831-850,1198-1226`; save `daw-ui/src/project_files.rs:275-323` | **None.** No version/magic field anywhere (grep-verified); unknown fields ignored (no `deny_unknown_fields`) | Patchy: `Project.tempo_points/next_id/master_volume/master_delay/master_reverb/markers` defaulted, but `name/transport/tracks` required; `Track.patch/clips/volume/…` required; see P1-01 repro table | Torn/wrong-type JSON → `Err`, current project preserved (`project_files.rs:216-224`). Parseable-but-wrong values → silently sanitized/clamped/truncated (P1-02) |
| Recovery snapshot `session-<pid>-<nanos>.json` | `daw-ui/src/project_files.rs:100-184,379-437,545-614` | None | `RecoverySnapshot{origin, project}`: **no** field defaults — a snapshot missing `origin` fails entirely | Atomic write on worker thread; parse failure on Recover → status error only, file left on disk (P3-04) |
| App settings `settings.json` | `daw-ui/src/app_settings.rs:25-125` | None | Container `#[serde(default)]` (line 26): any missing field OK; any wrong-*typed* field fails the whole file → defaults | Corrupt/missing → `unwrap_or_default()` (line 79), no crash loop; numeric fields clamped on load (85-108); atomic save (123) |
| CLAP scan blacklist `clap-scan-failures.json` | `daw-ui/src/plugin_worker.rs:196-229` | None | `BTreeMap<PathBuf, SystemTime>`; corrupt → `unwrap_or_default()` | Atomic write; failures are best-effort (`let _ =`) |
| Plugin-worker job/result JSON (tempdir) | `daw-ui/src/plugin_worker.rs:13-30,81-186` | None (same binary both ends) | `Render.track_id` only default; `ExportConfig` all-required | Worker parse error → generic worker-exit error; result `Failed(String)` flattens error kind; **project is deserialized without `sanitized()`** (trusted self-generated input) |
| Discovered-plugin JSON (scan worker) | `daw-engine/src/clap_host.rs:129-140`, `plugin_worker.rs:95-96,214-219` | None; all fields required (internal) | — | Bad worker output → plugin silently skipped |
| System clipboard text | `daw-ui/src/clipboard.rs:14,44-55` | Text header `"OverDAW clipboard v2\n"` (string version only; inner JSON unversioned) | Inner `Clip/AudioClip/MidiNote` defaults as Project; `decode` → `None` on any mismatch | Foreign text ignored; pasted clips are **not** sanitized (P3-05) |
| MIDI SMF `.mid/.midi` | `daw-core/src/midi.rs` (whole file) | SMF header itself (format/PPQ); importer checks timing is metrical, otherwise ignores header format | n/a (binary) | Garbage/SMPTE → `Err`; truncated file can return `Ok` with fewer/zero tracks (P1-04) |
| Audio decode WAV/FLAC/MP3/OGG/Vorbis/PCM | `daw-engine/src/audio_file.rs:54-223` (symphonia features, root `Cargo.toml:27`) | Per-format headers via symphonia probe | n/a | Probe/garbage/empty → `Err`. **Truncated → `Ok` partial buffer** (P1-03) |
| WAV write (recordings) | `daw-engine/src/audio_input.rs:388-407` (hound Float32) via `daw-ui/src/recording.rs:617-721` | RIFF header | n/a | Direct `WavWriter::create` on final path — **not atomic** (P2-03) |
| WAV export | `daw-engine/src/export.rs:259-431` (hound PCM16/Float32) | RIFF header | `ExportConfig` has `Default` but serde requires all fields (internal job only) | Staged via `AtomicFile`, committed `overwrite`-aware; destination re-validated pre-commit (423) |
| CLAP plugin state blob in project | `daw-core/src/model.rs:451-467` (`Arc<[u8]>`, JSON number array); restore `daw-engine/src/clap_host.rs:816-820,1099-` | Opaque to host; built-ins use own `ODP1` magic (`daw-plugins/src/framework.rs:37,386-410`) | `state_blob` defaults to empty | Built-in loader: magic check, count capped 1024, values clamped, unknown param ids skipped. Third-party blobs fed to native code in-process (P2-05) |
| TOML | — | — | **No TOML data files in the app.** Only Cargo manifests. Settings/recovery/projects are all JSON | — |

## Round-trip fidelity matrices

### Project JSON (save → load)

| Data | Verdict | Evidence |
|---|---|---|
| Name, transport, tempo points, tracks/clips/notes (within limits) | ✅ preserved | `model.rs:2607-2635` test; repro05 basic round-trips |
| `transport.playing` | 🔄 reset to `false` (by design) | `model.rs:1009`; test 2824-2841 |
| Tracks >16, effects >4/track, param lanes >8/track | ❌ **silently truncated** | `model.rs:971,1119,1138`; repro05: 20 tracks → loads as 16 |
| >4 return tracks | ❌ excess demoted to Instrument; their clips/sends already cleared | `model.rs:1145-1164` |
| Clips on return tracks, sends to non-returns, duplicate sends | ❌ silently dropped | `model.rs:1145-1153,1171-1185` |
| Invalid CLAP configs (blank path/id) | ❌ silently dropped | `model.rs:1108-1118` |
| Duplicate/zero IDs | 🔄 repaired (trimmed-note linkage preserved) | `model.rs:1031-1093,2158-2165`; tests 2862-2907, 2453-2469 |
| Out-of-range numbers (BPM 20–300, volumes, pan, pitch, velocity, gains, fades, offsets) | 🔄 clamped; non-finite → defaults | `model.rs:970-1196` |
| Unknown fields from a newer build | ❌ load OK, **dropped on next save** | repro05 F: `version`/`future_feature`/`new_field` absent after resave |
| New enum variants from a newer build (e.g. `Waveform::Triangle`) | ❌ whole file fails to load | repro05 G |
| Missing required fields (`patch`, `transport`, `clips`, …) | ❌ whole file fails to load | repro05 A,B,N,O,Q,R,S,T,U (next section) |
| Audio `file_path`, CLAP `bundle_path` | ⚠ relativized only on exact prefix match at save; else absolute paths baked in; missing files → MissingMedia flow | `project_files.rs:278-299,1122-1151` (P3-01) |
| Non-finite float field in memory at save time | ❌ serialized as `null`, file then **unloadable** | repro05 L (P2-02) |
| `state_blob` bytes | ✅ opaque round-trip | test `model.rs:2978-3008`; save-side errors swallowed (P2-05) |

### MIDI SMF (import → export → re-import)

| Data | Verdict | Evidence |
|---|---|---|
| Note pitch/velocity/start/duration (non-overlapping) | ✅ | `midi.rs:322-359` test; repro05 basic case |
| Overlapping same-pitch notes | ❌ durations swapped: (vel100 dur1920 @0, vel80 dur480 @480) → (100 @0 dur960, 80 @480 dur1440) | repro05 overlap case; export sorts off-before-on (`midi.rs:257`), import pairs FIFO (`midi.rs:117-131`) |
| Base tempo + tempo points | ✅, clamped to 20–300 BPM | `midi.rs:91-101,168-171,190-222`; test 344-346 |
| Time signature | ❌ import **ignores it entirely** (`ImportedMidi` has no field, `midi.rs:22-28`); export quantizes denominator to a power of two (12→4, 3→1) | repro05 EXPORT denom12/denom3; Project::import_midi rounds clips using the *project's* sig (`model.rs:1566-1577`) |
| Track names | ✅ (invalid UTF-8 lossy-coerced, trimmed); empty → synthesized `"MIDI Track N"` | `midi.rs:102-107,161` |
| Channel | ❌ discarded on import; export assigns `track_idx % 16` | `midi.rs:109,231` |
| CC, pitch-bend, programme change, aftertouch | ❌ silently dropped (`_ => {}`) | `midi.rs:108-136`; repro05 MIDI1 (CC 1/99, bend, prog 42 all gone) |
| SysEx, other meta (key sig, markers, lyrics…) | ❌ dropped | same |
| Empty tracks / CC-only tracks | ❌ dropped on import | `midi.rs:156` (`if !notes.is_empty()`); repro05: `OnlyCC` track vanished; empty project track vanishes on re-import |
| Unclosed NoteOn at track end | ⚠ fabricated 1-tick note (`duration…max(1)`) even when start == track end | `midi.rs:140-154`; repro05: note 72 dur 1 at EOF |
| PPQ rescale (e.g. 480→960) | ✅ exact for 480; rounding via f64 `.round()` for odd PPQs | `midi.rs:311-316`; test 362-406 |
| SMPTE timing | ✅ rejected with typed error | `midi.rs:70-73`; repro05 SMPTE → `Err` |
| Format 2 (Sequential) | ⚠ **accepted** as parallel tracks (comment claims Format 0/1; format never checked) | `midi.rs:67` comment vs no check; repro05 Format2 → `Ok` |
| Audio clips, automation, synth/CLAP patch, markers, loop, playhead | ❌ not exported (MIDI file carries notes+tempo only), no UI caveat beyond track counts | `midi.rs:186-302` |
| Delta gaps > 0x0FFFFFFF ticks | ⚠ delta capped per event; later events shift earlier on re-import | `midi.rs:215-221,267-270` |
| Pitch >127 / velocity out of range (unsanitized Project) | 🔄 clamped silently on export | `midi.rs:250-251` |

### Settings / recovery / clipboard / worker JSON

| Data | Verdict | Evidence |
|---|---|---|
| AppSettings field round-trip | ✅ | `app_settings.rs:131-166` test (passes) |
| AppSettings missing fields | ✅ defaults (container `#[serde(default)]`) | test line 163-164 |
| AppSettings one wrong-typed field | ❌ whole file → defaults, silently, then overwritten by autosave | `app_settings.rs:82-84,76-80`; `main.rs:1322-1326` (P2-04) |
| AppSettings out-of-range numbers | 🔄 clamped (zoom 0.5–2.5 prevents invisible-UI loop) | `app_settings.rs:85-108` |
| Recovery snapshot round-trip | ✅ within same build (currently) | `project_files.rs:394-405,581-602` |
| Recovery snapshot cross-version | ❌ no defaults/version; missing `origin` → total failure | `project_files.rs:100-104` (P3-04) |
| Clipboard notes | ✅ fresh IDs, pitch/velocity clamped via `add_note` | `clipboard.rs:361-375` |
| Clipboard clips | ⚠ pushed unsanitized (length 0, pitch 200, gain ∞, arbitrary `file_path` all survive paste) | `clipboard.rs:218-235` (P3-05) |
| Worker `Render` job | ⚠ internal-only; `track_id` defaulted, everything else required; project unsanitized in worker | `plugin_worker.rs:13-23,98-118` |

**repro05 missing-field results (all `Project::from_json`):** missing `patch` ❌,
missing `transport` ❌, `filter:{}` ❌, `master_delay:{}` ❌, `master_reverb:{}` ✅,
missing `clips` ❌, missing `name` ❌, missing `tempo_points` ✅, missing clip
`notes` ❌, missing track `volume` ❌, missing `transport.bpm` ❌, missing
`patch.gain` ❌, missing note `velocity` ❌. Unknown fields ✅ load (then dropped
on resave). Unknown `Waveform` variant ❌. Duplicate JSON keys ❌ (good).
Truncated JSON ❌ (good, current project preserved). 100 000-deep nested arrays
in an unknown field ✅ Ok (no stack crash). Empty `tracks:[]` → sanitized
invents one `"Track 1"`. NaN track volume → saved as `"volume": null` → reload ❌.

## Findings

Severity: **P0** = data loss/crash/RT violation · **P1** = wrong
audio/timing/recording behaviour or lost edits · **P2** = confusing UX,
perf cliff, untested risky area · **P3** = polish/tech-debt.
**P0: 0 · P1: 5 · P2: 5 · P3: 7** (17 findings).

### P1 — Project JSON has no version and incomplete `#[serde(default)]` coverage

- **Where:** `crates/daw-core/src/model.rs:45-96,108-124,193-211,241-249,
  259-271,477-544,666-750,807-850` (struct definitions); load path
  `model.rs:1204-1226`. No `version` field exists on `Project` (grep-verified
  across `crates/`; the word appears only in a comment at `model.rs:522`).
- **Confidence:** Verified — repro05 (constructed and run): removing `patch`,
  `transport`, `clips`, `name`, `volume`, `bpm`, `patch.gain`, note
  `velocity`, or writing `filter:{}` / `master_delay:{}` each fails the
  **entire** load with `missing field …`, even though `SynthPatch`,
  `AdsrParams`, `FilterParams`, `MasterDelayParams`, `TransportState`,
  `LoopRegion`, `TimeSignature` all have `Default` impls that serde is never
  told to use. Only `MasterReverbParams` has container
  `#[serde(default)]` (`model.rs:150`) — repro05 confirms `master_reverb:{}`
  loads while `master_delay:{}` does not. The asymmetry proves the mechanism
  is accidental, not designed.
- **Reachable path:** open any project written by a build with a different
  field set — e.g. a future build adds a required-feeling field or renames
  one; or a hand-edited/merged JSON. The file opens in the *current* build
  fine today; the failure is guaranteed at the first schema change that
  touches a non-defaulted struct. This has already bitten once:
  `legacy_clap_effect` rename (`model.rs:522-524`) and the
  `projects_saved_before_master_reverb_load_with_it_off` test (2343-2355)
  exist precisely because a field was added without a full audit.
- **Impact:** whole-project open failure (user keeps current project, but the
  target file is bricked with only a serde `missing field` message), or —
  the mirror image — a newer file opened in this build loads with unknown
  fields silently dropped and **destroyed on the next save** (repro05 F:
  resaved JSON contains neither the future fields nor any marker they
  existed). Silent downgrade data loss.
- **Fix direction + proof:** add `#[serde(default)]` to every field whose
  containing struct implements `Default` (whole-struct
  `#[serde(default)]` on `SynthPatch`, `AdsrParams`, `FilterParams`,
  `MasterDelayParams`, `TransportState`, `LoopRegion`, `TimeSignature`,
  `TempoPoint`, `MidiNote` (field-level for `notes`/`clips`/`patch`), or a
  container default where the Default impl is the intended fallback).
  Introduce `format_version: u32` with `#[serde(default)]` (= legacy v0);
  current writer emits 1; loader rejects `> SUPPORTED` with an actionable
  "written by a newer OverDAW" error instead of silently dropping fields,
  and warns when unknown fields were dropped. Proof: golden-fixture tests —
  one JSON per historical shape (the legacy 5A fixture at
  `model.rs:2928-2954` is the pattern), plus a test that deletes each field
  in turn from a current save and asserts load still succeeds (catches the
  next missing default).

### P1 — `sanitized()` silently truncates and repairs projects on load, with no report to the user

- **Where:** `crates/daw-core/src/model.rs:967-1196` (`Project::sanitized`,
  called by `from_json` at 1204-1207); UI open path
  `crates/daw-ui/src/project_files.rs:216-224` (status is only
  `Opened {path}`).
- **Confidence:** Verified — code + repro05 K (20-track project loads as
  `Ok` with 16 tracks). Silent-drop sites: `tracks.truncate(MAX_TRACKS)`
  (971), `clap_effects.truncate(MAX_TRACK_EFFECTS)` (1119),
  `param_automation.truncate(MAX_PARAM_LANES)` (1138), invalid CLAP configs
  dropped (1108-1118), excess returns demoted after their clips/sends were
  already cleared (1142-1164), return-track clips/audio/frozen/instrument
  cleared (1145-1153), empty `tracks` replaced by an invented track (972-997).
- **Reachable path:** open a project from a newer build with raised limits,
  a hand-merged JSON, or any file whose limits were legitimately exceeded;
  then save. The dropped tracks/lanes/effects are gone forever, and nothing
  in the UI ever said they were dropped. Combined with P1-01's missing
  version, an older binary cannot distinguish "my limits" from "corrupt".
- **Impact:** silent, permanent loss of musical content on a routine
  open→save round-trip. This is the worst kind of persistence bug: the save
  *succeeds* and reports `Saved …` (`project_files.rs:310`).
- **Fix direction + proof:** make sanitization accountable —
  `sanitized_with_report()` returning counts (tracks dropped, effects
  dropped, lanes dropped, clips cleared, IDs repaired, values clamped);
  `Project::from_json` keeps the simple signature, UI uses the reporting
  variant and shows a persistent status/warning ("Loaded with repairs: 4
  tracks dropped (limit 16)"). Proof: unit tests asserting report counts for
  the repro05 K case and each drop site; UI test that the warning appears.

### P1 — Truncated/corrupt audio decodes as a successful shortened clip

- **Where:** `crates/daw-engine/src/audio_file.rs:110-138,209-223`;
  baked into the project at `crates/daw-ui/src/media.rs:234-252`
  (`duration_secs = buffer.duration_secs()` of the partial buffer).
- **Confidence:** Verified — repro05 (constructed and run): a valid 44 100-frame
  WAV truncated to 50% / 90% of its bytes decodes as
  `Ok(22044 frames)` / `Ok(39688 frames)`. Mechanism in code: packet
  `UnexpectedEof` breaks the loop as if at natural end (111-117), and a
  decoder `IoError` also breaks (132); anything decoded so far is returned
  as success (216-222). Garbage/empty files correctly `Err` (repro05).
- **Reachable path:** import (drag-drop, picker, `MediaLoader`) any
  truncated WAV/FLAC/MP3/OGG — copied incompletely, damaged card, partial
  download. Also every project referencing such a file at open/export:
  launch/playback and WAV export silently use the shortened audio;
  `MissingMedia` machinery never triggers because decode "succeeded".
- **Impact:** wrong audio and wrong clip duration with no warning; on
  import the truncation is cemented into the saved project
  (`duration_secs`), so even replacing the file later keeps the short
  window. Silent data loss of the tail of the recording.
- **Fix direction + proof:** symphonia's `CodecParameters` carries
  `n_frames: Option<u64>` (verified in symphonia-core 0.5.5
  `codecs.rs:267`). After the loop, if `n_frames` is `Some(expected)` and
  decoded frames < expected (allowing a small tolerance for formats whose
  header counts are approximate), return `Err(Decode("…truncated…"))` so
  the existing `MissingMedia`/relink flow engages; at minimum surface a
  partial-decode warning distinct from success. Proof: repro05's two
  truncated-WAV cases must become `Err`; add them as regression tests next
  to `decode_audio_bytes_and_file_extract_stereo_samples_and_peaks`
  (`audio_file.rs:604-630`), plus a mid-stream-corrupt FLAC/MP3 case.

### P1 — MIDI import/export silently discards most of the SMF and mangles overlapping notes

- **Where:** `crates/daw-core/src/midi.rs:67-177` (import),
  `:186-302` (export); project adoption `model.rs:1547-1594`.
- **Confidence:** Verified — repro05 MIDI1/overlap/empty-track cases
  (constructed and run) plus code reading:
  - Only NoteOn/NoteOff, Tempo, TrackName are read; CC, pitch-bend,
    programme change, aftertouch, SysEx and all other meta hit `_ => {}`
    (133,136). Channel is used only to pair notes, then thrown away (109);
    export reassigns `idx % 16` (231).
  - Time signature is never imported (no field in `ImportedMidi`,
    22-28), so a 6/8 file imported into a 4/4 project gets clip lengths
    rounded to the wrong bar grid (`model.rs:1566-1577`).
  - Tracks with no notes (empty, CC-only) are dropped (156); repro05's
    `OnlyCC` track vanished.
  - Unclosed NoteOn at EOF becomes a fabricated 1-tick note (140-154).
  - Overlapping same-pitch/same-channel notes export→import with swapped
    durations (repro05: 1920/480 → 960/1440) because export emits
    off-before-on at equal ticks (257) and import pairs FIFO (117-131).
  - A half-truncated SMF returned `Ok` with 0 tracks (midly partial parse)
    — UI then reports the generic "file is empty or track limit reached"
    (`project_files.rs:776`), not "file is truncated".
  - Tempo adoption in `Project::import_midi` triggers when there are no
    existing *notes* — it does not consider existing audio clips
    (`model.rs:1551-1564`), so importing MIDI into an audio-only project
    changes BPM/tempo map (audio is retimed to keep seconds, follow-tempo
    clips change duration). Track-limit truncation *is* reported by the UI
    (`project_files.rs:769-773`), event-type loss is not.
- **Reachable path:** Import MIDI… / drag a `.mid` from any other DAW;
  Export MIDI…. Pitch-bend/CC-driven performances (vibrato, expression,
  sustain pedal — CC64 is just a controller here) come back as plain notes
  with no warning.
- **Impact:** silently wrong musical performance on import; meter errors;
  corrupted rhythms for repeated-note figures. Users cannot tell what was lost.
- **Fix direction + proof:** extend `ImportedMidi` with loss accounting
  (`dropped: {cc, pitch_bend, program, sysex, channels: HashSet<u8>,
  time_signature: Option<…>}`) and surface it in the import status
  ("Imported 3 tracks; dropped 41 CC, 12 pitch-bend events; file is 6/8,
  project is 4/4"). Adopt the file's time signature when the project is
  empty of musical content, mirroring the existing BPM rule (1556-1564).
  For same-pitch overlaps, assign overlapping notes distinct channels on
  export (≤16 voices) and group by channel on import — or document and
  test the limitation. Treat a truncated parse (midly track iterator
  ending mid-track) as an `Err` naming truncation. Proof: repro05 overlap
  case must round-trip durations; import-count assertions in
  `midi.rs` tests.

### P1 — No size/count caps on any untrusted read path; decoded-audio cache is unbounded

- **Where:** project load `model.rs:1223-1226` (`read_to_string` whole file);
  recovery read `project_files.rs:581-583` (`fs::read` whole file);
  MIDI `midi.rs:180-183` (`fs::read` whole file); sanitization caps only
  track/effect/lane counts *after* full parse (`model.rs:971,1119,1138`) —
  notes per clip, clips per track, automation points, markers, tempo
  points and `state_blob` length are uncapped; audio cache
  `audio_file.rs:286-290,377-395` (per-clip cap 64M frames at 151-155, but
  `entries` + `tempo_audio` grow without a global budget);
  `compile_sequence` on open (`model.rs:2058-2147`, called from
  `replace_project` via `sync_project_to_engine`,
  `project_files.rs:264`) expands every note ×2 and sorts on the UI thread.
- **Confidence:** Verified (code) for unbounded reads/allocations; Likely
  for crash magnitude — no giant-file run was performed (see Not checked).
  serde_json's own recursion behaviour is safe (repro05: 100 000-deep
  nesting in an unknown field loads `Ok`, no stack overflow), so the
  exposure is breadth (object counts) and retained bytes, not depth.
- **Reachable path:** open a crafted/shared `.overdaw.json` (e.g. a project
  with a clip containing millions of notes, or a 100 MB `state_blob` number
  array), a large/crafted `.mid`, or a project referencing many distinct
  large media files. Parse allocations are several × file size before
  `sanitized()` truncates anything; the audio cache then retains every
  referenced buffer (512 MiB per clip × N clips) plus stretched
  follow-tempo copies.
- **Impact:** UI freeze or OOM-kill on open/import — with the current
  project in memory. Recovery snapshots (10 s, only while dirty) may or may
  not cover the loss window, so a crash-while-opening can cost unsaved edits.
- **Fix direction + proof:** reject regular files above a generous cap
  (e.g. project/MIDI/recovery > 256 MiB → actionable error) before reading;
  stream project JSON via `serde_json::from_reader(File)` to avoid the
  `String` copy; add count caps in `sanitized()` for notes/clips per track,
  automation points, markers, tempo points and `state_blob` bytes, with the
  P1-02 report surfacing drops; give `AudioBufferCache` a global byte
  budget with eviction (the per-clip 512 MiB guard at `audio_file.rs:151`
  stays as the local backstop). Proof: tests with a generated 1M-note clip
  asserting load is rejected/capped without multi-GB allocation; cache
  budget unit test.

### P2 — Single media-loader thread has no timeout; a hung/panicked decode wedges all media loading and strands `pending` paths

- **Where:** `crates/daw-ui/src/media.rs:39-96` (one spawned thread,
  sequential `recv` loop at 45-58; session check only *between* jobs),
  send-failure handling at 80-95; callers ignore the `bool`:
  `sync_audio_clips_to_engine` inserts into `pending` *before* requesting
  (99-110), `import_audio_at`/`relink_audio` ignore it (160-167).
- **Confidence:** Verified (code) for the stuck-state logic; Unknown for
  the trigger (whether a specific crafted file hangs/panics symphonia
  0.5.5 — not fuzzed here).
- **Reachable path:** import/open a project referencing a pathological
  audio file ( crafted FLAC/MP3 that loops the decoder, or a FIFO/device
  path — `decode_audio_file`'s `File::open` at `audio_file.rs:56` blocks
  forever on a FIFO; **hypothetical repro**, not run). If the worker thread
  dies (panic) the channel closes: every later `request()` returns `false`,
  callers discard it, `pending` keeps the path forever (so it is never
  retried), and no status ever explains why media stopped loading. The
  CLAP scan path already solves this shape with a subprocess + 15 s timeout
  (`plugin_worker.rs:32-33,212`).
- **Impact:** permanent loss of audio import/playback loading for the
  session with no diagnosis; restart required.
- **Fix direction + proof:** apply the pending-set accounting only on
  successful send (or remove on failure + record a cache failure);
  run decodes behind a timeout (subprocess like scan, or a watchdog that
  abandons+respawns the loader thread — session counter already exists at
  `media.rs:43,69-74`); also `metadata().is_file()`-check paths before
  open in `decode_audio_file`/`import_midi_file`/`load_from_file`.
  Proof: unit test with a closed receiver asserting `pending` is cleared
  and a failure is recorded; FIFO-path test asserting prompt `Err`.

### P2 — Non-finite floats poison the saved project file (serialized as `null`, then unloadable)

- **Where:** save path `model.rs:1215-1220` + `project_files.rs:275-302`
  (clones the in-memory project and serializes **without** `sanitized()`);
  serde_json writes `null` for NaN/±∞ f32/f64.
- **Confidence:** Verified for the serialization behaviour — repro05 L:
  `volume = NaN` → saved JSON contains `"volume": null` → reload fails
  `invalid type: null, expected f32`. Likely for reachability: normal UI
  sliders are finite and load-time sanitize cleans files, but
  `paste_clips` bypasses sanitize entirely (`clipboard.rs:218-235`, P3-05),
  so a crafted clipboard JSON with `"gain": 1e999` (→ ∞) pasted as an audio
  clip, then saved, bricks the project file. **Hypothetical end-to-end
  repro** (paste→save not driven through the GUI); the two halves
  (unsanitized paste, null-on-save) are each code/repro-verified.
- **Impact:** a project that saves "successfully" cannot be reopened —
  total loss of that file (current in-memory project still exists until
  restart, recovery snapshot has the same poisoned value if taken after).
- **Fix direction + proof:** sanitize (or at least finite-check every float
  field) in `finish_save`/`save_to_file_with_overwrite` before serializing,
  and/or custom `serialize` f32/f64 helpers mapping non-finite → the
  field's documented default. Proof: test that round-trips a project with
  NaN/∞ injected into each float-bearing struct (volume, pan, patch gain,
  ADSR, filter, master fxs, automation points/curves, param lanes, audio
  gain/offset/duration) and reloads it.

### P2 — Recorded takes are written directly to their final path (not staged atomically)

- **Where:** `crates/daw-engine/src/audio_input.rs:388-407`
  (`WavWriter::create(path)` truncates/creates in place);
  `crates/daw-ui/src/recording.rs:660-680` (unique-name search, direct
  write, clip added only on success), `:690-698` (clip-add failure after
  the file is already written returns `false` with the WAV orphaned).
- **Confidence:** Verified (code). Mitigations already present: the
  per-take filename search (662-672) means an existing take is never
  truncated by a new one, and no project clip references the file until
  the write succeeds — so previous takes and the project file are safe.
- **Reachable path:** disk-full or kill during `finish_recording`, or the
  clip-add failure path. The take's samples exist only in memory; on write
  error the user gets a status message but the performance is gone and a
  partial WAV orphan sits in the Recordings folder (next take gets the
  `-1` suffix). Clip-process/render paths are better (see Checked-OK).
- **Impact:** lost take on transient I/O failure + on-disk partials;
  violates the stage-then-commit rule the rest of the app follows
  (`AtomicFile`, `daw-core/src/file_io.rs:25-37`).
- **Fix direction + proof:** write takes through `AtomicFile` with
  `commit(false)` (noclobber) inside the unique-name retry loop, so the
  suffix search and the commit are one atomic decision; keep the clip-add
  failure case from orphaning (delete or keep-and-reference the file).
  Proof: fault-injection test (read-only directory / full-device double)
  asserting no file appears at the take path and the error is surfaced
  with the take retained for retry.

### P2 — Corrupt settings are silently reset to defaults and then overwritten (no crash loop, but silent loss)

- **Where:** `crates/daw-ui/src/app_settings.rs:76-84`
  (`load_from … .ok()?` → `load()` `unwrap_or_default()`); autosave
  `crates/daw-ui/src/main.rs:1322-1326,577-589`.
- **Confidence:** Verified (code + existing sanitize test passes).
  Explicitly **not** a crash loop: load has no panic path, `ui_zoom` is
  clamped to 0.5–2.5 (92-96) and `inspector_width` to 240–420 (97-101), so a
  corrupt file cannot wedge the UI invisible at startup.
- **Reachable path:** hand-edited or torn `settings.json`, or any single
  field with the wrong JSON type (container default only covers *missing*
  fields). `load_from` returns `None`, the app starts with defaults —
  recent projects, input device, record offset, zoom all gone — then the
  layout autosave writes defaults over the file. `save_settings` also
  records the *attempted* settings as persisted even on `Err` (main.rs:581),
  so a transient write failure is not retried until a setting changes again
  (status is shown once).
- **Impact:** silent loss of user preferences (recoverable only by
  re-doing them); no diagnostic anywhere.
- **Fix direction + proof:** on parse failure, rename the bad file to
  `settings.json.corrupt` (timestamped) before falling back, and surface a
  one-time status; or parse field-by-field from `serde_json::Value` so one
  bad field doesn't reset the rest. Proof: test with
  `{"metronome_gain": 0.7, "ui_zoom": "big", "record_offset_ms": 12}` —
  gain/offset survive, the corrupt file is preserved under the new name,
  and the app still starts.

### P2 — CLAP state persistence: native restore is in-process, and save failures are swallowed

- **Where:** restore `crates/daw-engine/src/clap_host.rs:816-820`
  (`try_load_instance_state` → plugin `state` extension load),
  `crates/daw-ui/src/clap_sync.rs:253-262` (mounts happen in-process on
  the UI thread during project sync); capture
  `clap_sync.rs:147` (`&& let Ok(blob) = loaded.save_state()` — errors
  silently skipped); bundled path restriction
  `clap_host.rs:742-751` (good, see Checked-OK).
- **Confidence:** Verified (architecture/code); Unknown for exploitability
  (depends on an installed plugin's state parser tolerating a crafted blob).
  Contrast with scan/export, which are subprocess-isolated
  (`plugin_worker.rs:35-79,175-186`): mounting/restoring is not.
- **Reachable path:** open a foreign project referencing an *installed*
  plugin id with a crafted `state_blob` (JSON number array — size uncapped,
  P1-05). The blob is handed to native code in the DAW process; a parser
  bug there crashes the host (project + possibly unsaved edits in this
  session rely on the 10 s recovery snapshot). Separately, if a plugin's
  `save_state` errors during Save/recovery, the stale blob is written and
  the UI reports success — the preset change is lost on reload with no trace.
- **Impact:** crash on open (plugin-dependent) or silent preset loss.
- **Fix direction + proof:** cap `state_blob` size in `sanitized()` and
  surface blob-load failures per plugin in the rack (not just `first_err`,
  `clap_sync.rs:282-293`); make `snapshot_clap_states_into_project` return
  failures so Save can warn ("could not save state for X") instead of
  silently writing the stale blob. Long-term, mount/restore in the worker
  subprocess. Proof: a fake plugin whose state-save fails → Save warns and
  does not claim clean success; oversized-blob fixture is dropped with a
  report entry (ties to P1-02).

### P3 — Media path portability: relativization is best-effort, no Collect-All, non-UTF8 names are lossy

- **Where:** save `project_files.rs:278-299`; open
  `project_files.rs:1122-1151`; path→string conversions
  `media.rs:241-246`, `recording.rs:693`, `track_render.rs`/`clip_process`
  render references, `model.rs:360` (`file_path: String`).
- **Confidence:** Verified (code); hypothetical repros not run through the
  GUI (symlinked project folder case).
- **Reachable path / impact:** (a) Relativization succeeds only when the
  stored string `strip_prefix`es the lexically-absolute project folder —
  symlinked folders (`/tmp`→`/private/tmp`), `.`/`..` components, or
  CWD-relative legacy refs leave **absolute paths** (host layout, usernames)
  baked into shared projects; there is no "Collect All & Save" to copy
  external media in, so moving the project breaks every external ref
  (MissingMedia flow is the only remedy). (b) On open, a missing
  project-relative file falls back to the *same relative path from the
  process CWD* if that exists (1128-1132) — a foreign project can silently
  bind to a same-named file in the launch directory. (c) All media/plugin
  paths pass through `to_string_lossy()`: a Linux file with non-UTF8 bytes
  in its name imports/decodes fine as `PathBuf`, but the stored clip path
  is corrupted with U+FFFD and the media is missing after reload.
- **Fix direction + proof:** canonicalize both sides before
  `strip_prefix` (resolve symlinks/`..` via `absolute`+component
  normalization or `canonicalize` when present); drop or explicitly warn on
  the CWD fallback; store paths as `PathBuf` (serde handles OsString on
  Unix) or reject lossy conversions at import with a clear error. Add a
  "collect media" action copying referenced files beside the project
  (tempfile+rename, noclobber). Proof: symlinked-folder save/load
  round-trip test; non-UTF8 filename test on Unix.

### P3 — MIDI export quantizes time signatures and silently omits non-note data

- **Where:** `crates/daw-core/src/midi.rs:193-194` (denominator →
  `trailing_zeros` capped at 7), `:215-221,267-270` (per-event delta capped
  at `u28::MAX`), `:250-251` (pitch/velocity clamps), `:230-297` (audio,
  automation, patch, loop, markers never written); UI
  `project_files.rs:725-743` (status: `Exported MIDI to …`, no caveats).
- **Confidence:** Verified — repro05: denominator 12 exports as `2^2=4`,
  denominator 3 as `2^0=1` (in-app `ticks_per_beat` uses the raw value,
  `time.rs:43-46`, so a hand-edited 12-based sig plays one way in OverDAW
  and exports as a different meter); empty tracks export fine but vanish
  on any re-import.
- **Reachable path:** Export MIDI… on a project with a non-power-of-two
  denominator (only reachable via hand-edited JSON today — UI offers
  standard sigs), gaps >268M ticks, pitches >127 (unsanitized), or any
  expectation that audio/automation/patch travel along.
- **Impact:** wrong meter in other DAWs; silent omissions mislead users who
  treat the `.mid` as a project export.
- **Fix direction + proof:** reject or clearly map non-power-of-two
  denominators at export (error naming the track/sig), and add the export
  status caveat ("notes and tempo only; audio/automation not included").
  Proof: denom 3/6/12 unit tests asserting the chosen behaviour; conductor
  track should extend to the last note end so strict importers don't
  truncate the song at the last tempo point.

### P3 — `AtomicFile` has no directory sync, owner-only mode, and no orphan cleanup

- **Where:** `crates/daw-core/src/file_io.rs:13-44` (staging +
  `sync_all` + persist; no parent-dir fsync); users:
  project save, settings, MIDI export, recovery, blacklist (`plugin_worker.rs:228`),
  WAV export staging (`export.rs:377,424`).
- **Confidence:** Verified (code) for missing dir-sync; Likely for the
  0600 mode (tempfile crate default on Unix — not stat-verified here).
- **Reachable path / impact:** power loss immediately after a successful
  save can lose the rename (old file reappears / new file vanishes) even
  though the data was synced — the UI already reported `Saved`. A kill -9
  mid-write leaves the staging temp file (a full copy of the project/WAV)
  in the destination directory; nothing sweeps project-dir staging files
  (only recovery-dir locks are swept, `project_files.rs:119-133`).
- **Fix direction + proof:** fsync the parent directory after persist
  (best-effort per-platform); sweep `.<name>*.tmp` staging leftovers next
  to recent projects on open, or stage in the data dir. Proof: kill-mid-write
  test asserting the destination is intact (already covered for the
  commit boundary by `file_io.rs:57-76` test) plus a dir-fsync presence
  check in code review; mode assertion test if 0644 is intended.

### P3 — Export/render subprocess has no watchdog timeout (scan has one)

- **Where:** `crates/daw-ui/src/plugin_worker.rs:175-186`
  (`child("--render-wav", …, None, cancel)` — no deadline);
  `track_render.rs` render jobs have no cancel at all; WAV export dialog
  cancel exists (`project_files.rs:929-940`).
- **Confidence:** Verified (code).
- **Reachable path / impact:** a plugin that hangs in `process()` wedges
  the export (cancel button works) or a track freeze/bounce (no cancel —
  the `track_render` job slot stays occupied and further renders are
  refused) indefinitely. If the app is killed, the orphan child can still
  finish and commit the WAV to the user's destination (`export.rs:424`)
  after the app is gone. Scan timeout is 15 s (`plugin_worker.rs:33,212`)
  — renders legitimately run long, so this needs a heartbeat/idle timeout,
  not a fixed cap.
- **Fix direction + proof:** progress heartbeat from the worker (frames
  rendered) with an idle-progress watchdog that only fires when no frames
  advance; kill the child on parent exit paths already covered by `Drop`
  ordering. Proof: fake hanging plugin fixture → export aborts with a
  timeout error instead of spinning forever.

### P3 — Clipboard clip paste bypasses `sanitized()`

- **Where:** `crates/daw-ui/src/clipboard.rs:52-55` (decode),
  `:218-235` (`paste_clips` pushes cloned `Clip`/`AudioClip` directly).
- **Confidence:** Verified (code). Note paste (`paste_notes` →
  `add_note`, 361-375) *does* clamp pitch/velocity/duration.
- **Reachable path:** paste OverDAW-header JSON from the system clipboard
  (another window is the intended source; any app/website that can write
  the clipboard is the untrusted source) carrying `length_ticks: 0`,
  pitch 200, velocity 0, `gain: 1e999`, arbitrary `file_path`, u64::MAX
  ticks. Playback clamps most of it at compile time
  (`model.rs:2077-2078`), but the values persist in the project and feed
  the P2-02 save-poisoning chain and unbounded-count issues (P1-05).
- **Impact:** malformed project state from a paste; mostly latent until save.
- **Fix direction + proof:** sanitize pasted clips individually (reuse the
  load-time clamps) or run `project.sanitized()` on the affected tracks
  after paste while keeping the fresh IDs `paste_clips` assigns. Proof:
  clipboard fixture with out-of-range values asserting clamped state after
  paste (pattern exists at `clipboard.rs:468-488`).

### P3 — Recovery dialog does not identify the project or snapshot time, and snapshots are version-fragile

- **Where:** `crates/daw-ui/src/project_files.rs:100-104`
  (`RecoverySnapshot` no defaults), `:545-575` (dialog text is generic —
  `origin` path and snapshot mtime are never shown), `:576-613`
  (failed parse → status error, `previous` cleared in memory, corrupt file
  left on disk).
- **Confidence:** Verified (code).
- **Reachable path / impact:** after a crash with multiple projects in
  play, the modal offers "Recover / Discard" for the newest snapshot
  without saying which project it belongs to or when it was taken —
  Recover replaces the current project. A snapshot from another build
  missing `origin` (or any future required field) fails parse: editor keys
  stay blocked while the modal is up (`blocks_editor_keys`,
  `project_files.rs:62-73`), the user must Discard what might be their
  only copy of unsaved work, and if the app crashes again before a newer
  snapshot lands, the same corrupt file is offered again next launch.
- **Fix direction + proof:** show `origin` (or "unsaved new project") and
  the snapshot's modified time in the dialog (both are available:
  `snapshot.origin`, file mtime already computed in `discover` at
  162-168); add `#[serde(default)]` to `RecoverySnapshot` fields; on parse
  failure rename the file to `*.corrupt` and offer Discard-with-quarantine
  instead of leaving it as the newest candidate. Proof: fixture snapshot
  without `origin` loads (origin `None`); dialog text test.

### P3 — Installer script executes downloads from a predictable temp path without integrity checks

- **Where:** `scripts/install-free-clap-plugins.ps1:47`
  (`$env:GITHUB_TOKEN` → `Authorization: Bearer …` header),
  `:55` (asset URL/name taken from the GitHub API response),
  `:86-95` (`Install-WithInstaller`: `Join-Path $env:TEMP $asset.Name` →
  `Invoke-WebRequest` → `Start-Process`), `:69` (`Expand-Archive`).
- **Confidence:** Verified (read the script; not executed — no PowerShell
  run in this Linux environment). Whether `Invoke-WebRequest` forwards the
  `Authorization` header across the redirect to the CDN asset host is
  PowerShell-version dependent: **Unknown**.
- **Reachable path / impact:** a user running the opt-in
  `-IncludeInstallers` flow downloads an `.exe` to a *predictable* shared
  temp path (another local user/process can pre-plant or swap it) and runs
  it with no hash/signature pinning against the manifest. The zip path is
  better (GUID work dir, `finally` cleanup at 61-81) but also unhashed.
  The token header is sent to `api.github.com` and passed along to the
  asset download request (line 66 uses the same `$headers` for the asset
  URL, which redirects off-origin).
- **Fix direction + proof:** GUID temp dir for installers too (mirror the
  zip path), pin expected SHA-256 per asset in
  `plugins/free-clap-plugins.json` and verify before `Start-Process`, and
  don't attach the `Authorization` header to asset downloads (only to the
  API calls). Proof: script-level test with a stubbed download asserting
  hash-mismatch abort; manual review on Windows (not done here).

## Checked OK (evidence-backed)

- **Torn/foreign project JSON fails safe:** `Project::from_json`
  (`model.rs:1204-1207`) → `load_from_file` wraps serde errors as
  `InvalidData` (1223-1226); the Open action only replaces the current
  project on `Ok` (`project_files.rs:216-224`), and dirty projects are
  guarded by the save-first modal before any replace
  (`project_files.rs:197-204,502-543`; test `dirty_project_is_preserved…`
  passes). repro05: truncated and duplicate-key JSON both `Err`.
- **Unknown fields / deep nesting do not crash:** no `deny_unknown_fields`
  anywhere; repro05 loaded unknown `version`/`future_feature` fields and a
  100 000-deep nested unknown value without error or stack overflow.
  (The *loss* side is P1-01/P1-02.)
- **Load-time value hygiene:** BPM clamped 20–300
  (`time.rs:176-181`, `model.rs:1010`), non-finite floats replaced,
  volumes/pans/gains/fades/offsets clamped, pitch ≤127, velocity 1–127,
  IDs de-duplicated with trimmed-note halves kept linked
  (`model.rs:1031-1093`), sends validated against return tracks
  (1155-1185), `next_id` repaired (1194, 898-916), `playing` forced off
  (1009). Existing tests cover each (`model.rs:2343-2365,2594-2604,
  2824-2841,2862-2907,2910-2954,2978-3008,3011-3071,3074-3094,3144-3154`).
- **Atomic user-data writes (project/settings/MIDI/recovery/blacklist/WAV
  export):** `AtomicFile` stages in the destination directory, `sync_all`s,
  then `persist`/`persist_noclobber` (`file_io.rs:14-44`, test 57-76);
  WAV export re-validates the destination after rendering, before commit
  (`export.rs:423-424`); destination-vs-input identity uses same-file
  checks (hardlink/symlink-aware, `file_io.rs:46-55`), with a passing test
  that a hardlinked alias of source media is refused (`export.rs:587-618`).
  Missing-media export requires explicit permission (test 732-775 passes).
- **Recovery mechanics:** dirty-only snapshots every 10 s on a worker
  thread (UI thread only snapshots CLAP state + clones the COW project),
  atomic write, per-session `try_lock` files so two instances don't fight,
  newest *acquirable* snapshot chosen, orphan-lock sweep, old file removed
  only after the replacement snapshot exists (`project_files.rs:119-184,
  367-447,580-602`). Gaps are dialog/version issues (P3-04), not mechanics.
- **Settings cannot crash-loop the app:** missing/corrupt file → defaults
  (`app_settings.rs:76-84`); zoom/width/count/offset clamped on load
  (85-108); container default covers missing fields (repro via existing
  test `settings_round_trip_and_sanitize`, passes). See P2-04 for the loss side.
- **MIDI basics:** SMPTE rejected (`midi.rs:70-73`), garbage → typed
  `Err`, 480→960 PPQ rescale exact (test 362-406), tempo µs=0 guarded
  (93), tick accumulation saturates (87), basic export→import round-trip
  test passes (322-359), export writes atomically (`midi.rs:305-309`).
- **Audio decode basics:** garbage/empty/wrong-RIFF files → `Err` (repro05
  + symphonia probe at `audio_file.rs:82-96`); zero-channel packets skipped
  then `EmptyAudio` (144-148, 212-214); zero sample rate → error (209-211);
  non-finite samples → 0, clamped ±16 (226-232); per-clip 64M-frame cap
  checked *before* copying samples (151-155); missing-media failures are
  cached (no 60 fps re-probing), relinkable, and reported as
  `MissingMedia` (`audio_file.rs:268-281,331-367,505-516`); tests pass
  (14/14 in the audio_file/export filter run).
- **CLAP bundle trust boundary:** project-referenced bundles outside the
  configured CLAP search paths (or without a `.clap` extension) are refused
  before any `dlopen` (`clap_host.rs:738-751`); discovery scanning runs in
  a subprocess with a 15 s timeout and an mtime blacklist
  (`plugin_worker.rs:188-231`); built-in `ODP1` state loader caps count at
  1024, clamps values, skips unknown param ids (`framework.rs:386-410`).
  (In-process *restore* is P2-05.)
- **WAV export guards:** sample rate clamped 8k–192k, tail 0–10 s, empty
  range and >u32 RIFF size rejected, NaN→0 and ±1 clamp (float32 track
  renders preserve headroom), latency-change during render aborts
  (`export.rs:271-306,389-416,524-570`); PCM16/Float32 outputs verified by
  tests 948-1007. Clip-process and track-render outputs are staged via
  `reserve_render_path` TempPaths and only committed to the project after
  a successful write+decode (`clip_process.rs`, `track_render.rs:283-293`
  poll paths) — the non-atomic direct write is confined to take staging
  there, unlike recorded takes (P2-03).
- **`Shared<T>` serde transparency:** serializes exactly like the inner
  value, no format-visible wrapper (`shared.rs:80-90`, test 108-115).
- **Clipboard foreign text:** decode requires the exact header and a full
  parse, else `None` and the in-app copy is forgotten
  (`clipboard.rs:52-55,173-181`, test 405-415).

## Not checked

- **Parser fuzzing/robustness corpora:** no fuzz runs of symphonia or
  midly. Only handcrafted cases were executed (repro05): garbage/empty/
  truncated WAV, garbage/truncated/SMPTE/Format-2 SMF. Truncated or
  mid-stream-corrupt FLAC/MP3/OGG/Vorbis, multi-channel/spec-changing
  audio packets, and decompression-bomb behaviour past the 64M-frame
  pre-copy check (the decoder's own packet allocation happens *before*
  that check, `audio_file.rs:129-155`) were **not** run.
- **Huge-input behaviour:** no oversized project/MIDI/audio file was
  actually loaded (P1-05 is code-verified unboundedness + Likely impact,
  not a measured OOM). FIFO/device-file blocking is a **hypothetical
  repro** from POSIX semantics + unchecked `File::open`/`read_to_string`,
  not executed.
- **Settings corrupt-file end-to-end:** inferred from the `Option` chain in
  `load_from` (code-verified) and the passing sanitize test; a
  wrong-typed-field file was not fed to the real binary (the `AppSettings`
  type is private to the `daw-ui` binary crate).
- **GUI interactions:** recovery modal, missing-media dialog, save-guard
  bypass via keyboard/palette/window-close, and the P2-02
  paste→save chain were code-read, not driven. No listening checks.
- **Native CLAP crash on crafted `state_blob`:** not attempted (would need
  a hostile/buggy plugin binary); P2-05 trigger is Unknown.
- **Windows/macOS path semantics:** symlink/hardlink destination checks,
  `persist` over symlinks, `\private\tmp` style prefix mismatches, and the
  0600 staging mode were reasoned from the shared code + crate behaviour,
  executed only on Linux.
- **Feature-gated backends:** `asio`/`jack`/`pipewire`/`realtime*` were not
  compiled (`cargo test` used default features); they forward to cpal and
  do not touch persistence formats, but a feature-only compile break would
  be invisible here.
- **Installer scripts:** `install-free-clap-plugins.ps1` read-only review
  (no PowerShell on this host; token-forwarding behaviour marked Unknown).
  The two `build-overdaw-clap.*` scripts (15 lines each) were inventoried
  but not deep-read.
- **Full test suite / fmt / clippy:** not run. Results claimed above are
  limited to the three exact commands in the header.

## Compatibility & test recommendations

1. **Freeze the current shape as golden fixtures before changing anything.**
   Check in one `Project` JSON per historical shape (starting from the
   legacy 5A fixture at `model.rs:2928`) plus the current writer's output,
   and assert they all load (with the P1-02 repair report where expected).
   Add a field-deletion sweep: for every field in a current save, assert
   removal still loads with a sensible default — this single test would
   have caught every repro05 A/B/N/O/Q/R/S/T/U failure mode and prevents
   the next one.
2. **Introduce the version field now, while v0 is the only version.**
   `format_version` defaulting to 0 on read, written as 1; loader:
   `>1` → actionable error, unknown fields → counted in the repair report.
   This converts both horns of P1-01/P1-02 into explicit, testable behaviour.
3. **Make `sanitized()` return a report** and thread it through
   `Project::from_json` callers (open, recovery) into a status-bar warning.
   Add the repro05 K case (20 tracks → report says 4 dropped) as a test.
4. **Truncated-audio tests:** truncated WAV (50%/90%), truncated FLAC
   header/data, and a WAV whose header promises more frames than the file
   holds must produce `Err`/warning, never a silent short clip. Generate
   fixtures with hound in-test like `audio_file.rs:530-549` does today.
5. **MIDI loss accounting tests:** SMF fixtures containing CC, pitch-bend,
   programme change, time-signature 6/8, overlapping same-pitch notes, an
   unclosed final note, and a CC-only track; assert the import report
   counts and the status text. Decide and pin the Format-2 and
   denominator-quantization behaviours with tests either way.
6. **Size/count caps with tests:** oversized project file rejected before
   parse; 1M-note clip capped with a report entry; `AudioBufferCache`
   global byte budget eviction test; `state_blob` byte cap.
7. **Save-path hardening tests:** NaN/∞ injection round-trip (P2-02);
   take-write failure leaves no file and retains the take (P2-03);
   settings with one bad-typed field preserves the rest and quarantines
   the corrupt file (P2-04).
8. **Subprocess isolation parity:** extend the existing scan timeout
   pattern to a render heartbeat watchdog (P3), and evaluate moving audio
   decode behind the same worker pattern used for CLAP scanning
   (15 s-class timeout, `plugin_worker.rs:188-231`) to close P2-01/P2-05's
   hang/crash wedges.
9. **CI:** add the above fixtures to the default `cargo test --workspace`
   run (they are fast, pure `daw-core`/`daw-engine` tests — the pattern at
   `midi.rs:318-407` and `audio_file.rs:524-700` already fits); consider a
   `cargo-fuzz` target for `import_midi_bytes` + `decode_audio_bytes` +
   `Project::from_json` once the caps in (6) land, since those three are
   the untrusted-input boundaries this audit exercised.
10. **Manual verification still owed:** open a pre-master-reverb-era file
    and a current file in the built app and confirm the repair-report UI;
    import a pitch-bend/CC-heavy MIDI file from another DAW and confirm
    the loss warning; play a project with a truncated WAV and confirm the
    media error instead of a shortened clip. None of these were driven
    through the GUI in this audit (headless environment).
