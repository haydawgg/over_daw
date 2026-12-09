# OverDAW Deep Analysis — Persistence & File Formats (05/10)

- **Mode / scope:** `subsystem:persistence` — checklist 5, adversarial malformed-input pass. Project JSON serde/evolution/sanitisation, recovery snapshots, settings, MIDI SMF, audio decode (untrusted files), paths/relink/Collect-All, install scripts and credentials. Other subsystems are other agents' lenses.
- **Tree:** branch `polish/m3-ui-followups`, HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0` ("Review fixes: contain status pill width, viewport-based dialog scroll heights"). Read-only: no source, manifest, config or target changes were made. `git status` is dirty only with pre-existing untracked `.opencode/skills/`, root `DEEP_ANALYSIS-2026-12-0*.md`, other agents' reports and `audit/`.
- **Commands run:** none — the parent owns build/test gates and this inspection was read-only. Verified by reading source plus the exact registry sources of the pinned dependencies (`serde`, `serde_json`, `midly 0.5.3`, `symphonia-format-ogg 0.5.5`, `tempfile 3.27`) where the finding depends on dependency behaviour. `scripts/metrics.ps1` was not run (PowerShell unavailable; read-only). Line-count inventory in the appendix.
- **Prior audits as leads only:** `audit/2026-12-08/05-persistence-formats.md` is at this same HEAD and was re-verified line-by-line; root `DEEP_ANALYSIS-2026-12-08*.md` describe an older branch with features absent here (`looped` clips, parked takes, per-note chord IDs) and are marked **Obsolete** where they do not map. `AUDIT_FINDINGS.md` is not present in this working tree.

## Executive summary

The write plumbing is good: project/MIDI/settings/recovery exports stage atomically, torn JSON fails without replacing the current project, and recovery uses per-session `try_lock` files plus a worker-thread snapshot. The *format and trust boundaries* are not: there is no format version and required-field defaults are accidental, so a newer or hand-merged project silently loses unknown data on the next save or refuses to open. Worse, `sanitized()` silently truncates tracks/effects/returns/lanes on load and the UI then marks that truncated project clean, so a routine open→save destroys content. Untrusted audio and MIDI are also silently shortened: any truncated WAV/FLAC/MP3/OGG, a valid chained OGG, or a single malformed SMF event imports as a successful partial file. Separately, an in-progress take exists only in RAM outside `Project`, is ignored by every New/Open/Close/undo guard and by recovery, and is lost by ordinary clicks (prior A4 P0-1; still open). The single most important next fix is the recording-session guard predicate; the single most important format fix is an accountable `sanitized_with_report()` plus `format_version`.

## Findings

### P0 — An in-progress take is invisible to save, recovery and every project guard; New/Open/Demo/Close discards it

- **Where:** `crates/daw-ui/src/project_files.rs:197-204` (`request_project_action` guards only `is_dirty || gesture_in_progress`), `:326-340` (window close guards only dirty/gesture/export), `:232-265` (`replace_project` sets `recording.session = None` at `:253`); `crates/daw-ui/src/main.rs:243-256` (`Drop` clears recovery and drops the session); `crates/daw-ui/src/recording.rs:32-48` (audio take is a `Vec<f32>` inside `RecordSession`, not `Project`), `:617-721` (the WAV is written only in `finish_audio_take`); recovery writer `crates/daw-ui/src/project_files.rs:379-405` serialises only `Project` and only while `is_dirty`.
- **Confidence:** Verified — static trace of every entry point; prior A4 F1–F4 / P0-1 reproduced the same paths. Cross-lens but included because checklist 5 asks whether recovery covers in-progress recording.
- **Reachable path:** clean project → Record (audio or MIDI) → File ▸ New / Open Demo / Open Recent / drag a `.json` / palette “Open demo” / window X: no prompt, `replace_project`/`Drop` drops the whole take. On a dirty project the guard appears, but **Save saves the project without the take** and then applies the action (`finish_save` clones the project at `:277`; `:311-313`), so choosing Save loses it too.
- **Impact:** the entire performance since Record — up to 1.3 GiB/hour of stereo f32 capture plus de-interleaved copies — is lost with no WAV, no project clip, no recovery file. Ordinary clicks, not corruption.
- **Fix direction:** add `self.recording.session.is_some()` to both guard predicates; guard-Save must call `finish_recording(true)` through the existing before-clone/undo wrapper *before* `finish_save`; Discard explicitly cancels. Long-term, stream takes to a staged WAV while recording and write a take sidecar so recovery can offer it. Proof: clean+dirty guard tests for New/Open/Demo/close (Cancel preserves the session; Save persists the committed clip); crash fixture with a parked/recording take.

### P1 — `sanitized()` silently truncates and repairs projects on load, then the app marks the truncated project clean and saves over the original

- **Where:** `crates/daw-core/src/model.rs:970-1196` (`Project::sanitized`): `tracks.truncate(MAX_TRACKS)` `:971`, invalid CLAP configs dropped `:1108-1119`, `param_automation.truncate(MAX_PARAM_LANES)` `:1138`, return-track clips/audio/frozen/instrument cleared `:1145-1153`, excess returns demoted after that clearing `:1156-1164`; `from_json` `:1204-1206`; UI open path `crates/daw-ui/src/project_files.rs:216-224`, clean marker `:250-251`, save `:275-323`, status only “Opened …” `:221` and “Saved …” `:310`.
- **Confidence:** Verified — code + prior repro05 K (20-track project loads as `Ok` with 16). The sanitizer returns only `Self`; there is no repair count or warning anywhere.
- **Reachable path:** open a project written by a build with higher limits, a hand-merged JSON, or any file that legitimately exceeds a limit; then Ctrl+S. `replace_project` sets `saved_project = Some(project.clone())` and `is_dirty = false` at `project_files.rs:250-251`, so the open→save round-trip rewrites the file without the dropped tracks/effects/lanes/returns and reports success. Additional silent changes: `normalize_armed_tracks` at `:245`, invalid CLAP configs (blank path/id) dropped, return instruments/clips cleared before demotion.
- **Impact:** permanent, silent loss of musical content on a routine open→save. The save *succeeds*; the user is never told. This is the worst persistence failure shape here.
- **Fix direction:** make sanitisation accountable — `sanitized_with_report()` returning counts (tracks/effects/lanes/returns dropped, clips cleared, IDs repaired, values clamped); `Project::from_json` keeps the simple signature, UI uses the report and shows a persistent warning (“Loaded with repairs: 4 tracks dropped (limit 16)”). Consider refusing to overwrite the source file until the user acknowledges truncation. Proof: 20-track / 5-return / 5-effect / 9-lane fixtures assert the report counts and the UI warning; verify recovery uses the same report.

### P1 — Project JSON has no format version and required-field/default coverage is accidental

- **Where:** `crates/daw-core/src/model.rs:830-850` (`Project` has no version/magic field); non-defaulted fields include `Project.name/transport/tracks`, all of `TransportState`, `Track.id/name/volume/pan/muted/solo/patch/clips`, `Clip.id/name/start_tick/length_ticks/notes`, all of `MidiNote`, `AudioClip.id/name/file_path/start_tick/length_ticks`, `SynthPatch`/`AdsrParams`, and partial `FilterParams`/`MasterDelayParams`. No `#[serde(deny_unknown_fields)]` anywhere. Load/save at `:1204-1226`.
- **Confidence:** Verified — code plus serde semantics read from the pinned crates. **Correction to prior audit:** missing `Option<T>` fields do **not** fail; serde’s `missing_field` deserialiser makes `Option` fields `None` (verified in `serde_core`/`serde_derive`). So `RecoverySnapshot.origin`, `Track.frozen/clap_instrument/color`, `AudioClip.duration_secs` may be absent; the failure cases are non-`Option` fields such as `patch`, `transport`, `clips`, `volume`, `bpm`, `notes`, `velocity`.
- **Reachable path:** open a project written by a newer build that added a required field: the whole load fails with only a serde `missing field` message (no file path, no “written by a newer version”). Open a newer file that only *added* fields: this build ignores them and the next save drops them silently (deterministic downgrade loss). A future enum variant (e.g. `TrackKind`, `Waveform`) fails the whole file.
- **Impact:** racked edits from another build are destroyed on the first save; a future schema change bricks every old file or silently strips new data. No migration hook exists.
- **Fix direction:** add `format_version: u32` defaulting to 0 (current) and written as 1; reject `> SUPPORTED` with “written by a newer OverDAW” and warn/count unknown fields. Add container `#[serde(default)]` to every struct with a `Default` impl (`TransportState`, `SynthPatch`, `AdsrParams`, `FilterParams`, `MasterDelayParams`, `TempoPoint`, `MidiNote`, etc.) or explicit field defaults where the current Default differs. Proof: one golden fixture per historical shape; a field-deletion sweep over a current save asserting each field removal still loads; an unknown-field round-trip preserving or explicitly reporting the unknown data.

### P1 — Truncated or chained audio decodes as a “successful” shortened clip, and the short duration is stored in the project

- **Where:** `crates/daw-engine/src/audio_file.rs:110-138` (packet `UnexpectedEof` breaks as natural EOF `:113-117`; any decoder `IoError` also breaks `:132`), `:209-223` (returns whatever `left` holds as `Ok`), `:98`/`:125-127` (one `track_id` fixed for the whole file), `:118-121` (`ResetRequired` only resets the decoder); baked into the project at `crates/daw-ui/src/media.rs:234-252` and `crates/daw-ui/src/recording.rs:681-701`.
- **Confidence:** Verified (code trace) for truncated WAV/FLAC/MP3/OGG — prior repro decoded a WAV cut to 50%/90% as `Ok(22044)`/`Ok(39688)` frames. For **chained OGG**, mechanism Verified from the pinned `symphonia-format-ogg 0.5.5` source (`demuxer.rs:47-65,224-338`): a new physical stream clears `tracks`/`streams` and returns `ResetRequired`; the new packet's track id no longer equals the captured id, so every later packet is skipped; the first chain is returned as success. End-to-end chained file not executed.
- **Reachable path:** import or open any incompletely copied/downloaded/cut WAV/FLAC/MP3/OGG, or a valid concatenated OGG (common for mixes/voice exports). Playback and WAV export silently use the short buffer; `MissingMedia` never fires because the decode “succeeded”, and `clip.duration_secs` is written from the partial buffer so replacing the source later keeps the short window.
- **Impact:** silent loss of the whole tail of a take/reference and a wrong clip length; for chained OGG a valid file loses every segment after the first.
- **Fix direction:** after the loop, compare decoded frames with `codec_params.n_frames` (and/or the container's declared duration) and return a distinct `PartialDecode`/`Err` when materially short; treat decoder `IoError` as a warning/error, not EOF. On `ResetRequired`, re-probe the format/track and recreate the decoder for the new physical stream, or reject chained streams explicitly. Proof: truncated-WAV/FLAC/MP3 tests next to `decode_audio_bytes_and_file_extract_stereo_samples_and_peaks` (`audio_file.rs:604-630`) and a two-chain OGG fixture; both must never return a silent short clip.

### P1 — MIDI import/export discards most SMF data and swaps durations of overlapping same-pitch notes

- **Where:** `crates/daw-core/src/midi.rs:108-136` (only NoteOn/NoteOff and Tempo/TrackName read; CC, pitch-bend, programme change, aftertouch, SysEx and time signature hit `_ => {}`), `:140-154` (unclosed NoteOn fabricated as 1 tick), `:156` (tracks with no notes dropped), `:117-131` (FIFO same-key pairing), `:186-302` (export writes notes/tempo/time signature only), `:193-194` (denominator → `trailing_zeros`, 12→4, 6→2, 3→1), `:231` (tracks get channel `idx % 16`), `:257` (NoteOff sorts before NoteOn at equal ticks); tempo adoption `crates/daw-core/src/model.rs:1550-1594` checks only existing *notes* and tempo points, not audio.
- **Confidence:** Verified — code + prior repro (CC1/99, bend, program 42 all gone; overlap 1920/480 → 960/1440; time signature ignored). Round-trip test `midi.rs:322-359` covers only non-overlap notes and tempo.
- **Reachable path:** Import MIDI… / drag a `.mid` from any DAW. A pitch-bend/CC64 sustain performance imports as plain notes; a 6/8 or 12/8 file imports into the current project meter; repeated same-pitch overlaps change rhythm. Export MIDI… then re-import changes durations for the same overlap and drops meter/audio/automation with no caveat.
- **Impact:** silently wrong musical performance/meter on import; a `.mid` exported from OverDAW is not a faithful project representation. Users cannot tell what was lost.
- **Fix direction:** add loss accounting to `ImportedMidi` (CC, pitch-bend, program, SysEx counts; source time signature) and surface it in the status; adopt the file's time signature when the project is empty of musical content (notes *or* audio), mirroring the BPM rule; pair same-key overlaps LIFO or assign voices to distinct channels on export; reject/ quantise non-power-of-two denominators explicitly. Proof: fixtures with CC/pitch-bend, 6/8 and 12/8, a CC-only track, and an overlap round-trip asserting original durations.

### P1 — `same_file` I/O errors block project save (and Save As/export) even though only the destination needs checking

- **Where:** `crates/daw-ui/src/project_files.rs:1153-1181` (`check_destination` does `if paths_refer_to_same_file(destination, input)?` for every media/plugin input), `crates/daw-core/src/file_io.rs:46-55` (only `NotFound` becomes `Ok(false)`; every other `same_file` error propagates), `crates/daw-engine/src/export.rs:505-530` (same shape), `project_files.rs:300-301` (`check_destination(...).and_then(save)`).
- **Confidence:** Verified (code); trigger Likely (permissions/offline share). `std::fs`/`same_file` return `PermissionDenied`, `EIO`/`ESTALE` etc. for an existing path whose directory/file cannot be opened; those are not `NotFound`.
- **Reachable path:** a project references media or a CLAP bundle on a network/FUSE share that goes offline, or a file whose read permission was later removed. Ctrl+S fails with “Permission denied”; **Save As to a different directory also fails** because the same input list is checked. The current project remains unsaved; quitting loses edits (recovery only if dirty and a snapshot is recent).
- **Impact:** an unrelated unreadable reference prevents committing any project edits. Missing files are handled (`NotFound`), so this is specifically the “exists but cannot be stat/opened” case.
- **Fix direction:** treat any `same_file` error other than `NotFound` as “not the destination” and continue (optionally warn once), or only compare inputs whose metadata opened successfully; keep the hardlink/symlink protection for readable files. Proof: a temp file chmod 000 (or a stub `same_file` failure) must not make `finish_save` fail; export likewise.

### P2 — Non-finite floats can be written successfully as JSON `null`, producing a project that cannot be reopened

- **Where:** save path `crates/daw-core/src/model.rs:1215-1219` + `crates/daw-ui/src/project_files.rs:275-301` (clone is serialised without `sanitized()`); `serde_json` serialises NaN/±∞ as `null` (verified in `serde_json-1.0.145/src/ser.rs`), and deserialising `null` into `f32`/`f64` fails with `invalid type: null`.
- **Confidence:** Verified (code/source) for serialisation; trigger Likely. Two concrete entry points:
  - **Clipboard audio clip:** `crates/daw-ui/src/clipboard.rs:227-233` pushes a decoded `AudioClip` without sanitising. `AudioClip.gain` is `f32` (`model.rs:370-371`). `serde_json` parses `"gain": 1e39` as a finite f64 then casts to f32 `inf` (serde’s f32 `visit_f64` uses `as`, verified); paste stores `inf`, save writes `"gain": null`, reload fails. **Correction to prior audit:** `1e999` is rejected by serde_json (`NumberOutOfRange`) before the cast, so that exact repro does not work; `1e39` does.
  - **CLAP parameter automation:** `crates/daw-ui/src/clap_ui.rs:610-618` copies `p.min_value`/`p.max_value`; `:701-708` normalises `p.value`; `crates/daw-engine/src/clap_host.rs:1060-1072` does not finite-check plugin-supplied bounds/values. A buggy/malicious plugin reporting NaN/±∞ makes a `ParamLane` whose `min`/`max`/point is non-finite; save writes `null` and the file is unloadable.
- **Reachable path / impact:** save reports “Saved …”, the file on disk cannot be opened on restart, and a recovery snapshot taken afterwards has the same null and also fails to load. The in-memory project survives only until restart.
- **Fix direction:** validate every float immediately before serialisation in `Project::save_to_file_with_overwrite` (or a `Project::sanitized_for_save()`), and either map non-finite to the field default or abort the save with an actionable error naming the field. Sanitize pasted clips. Proof: round-trip tests injecting NaN/±∞ into volume, pan, patch gain/ADSR/filter, master FX, automation points/curves, param lanes, audio gain/offset/duration, plus a clipboard `gain: 1e39` fixture that either clamps or refuses to paste/save.

### P2 — No size/count caps on project, recovery or MIDI reads, and the decoded-audio cache has no global bound

- **Where:** `crates/daw-core/src/model.rs:1223-1226` (`read_to_string` whole project), `crates/daw-ui/src/project_files.rs:581-583` (`fs::read` whole recovery snapshot), `crates/daw-core/src/midi.rs:180-183` (`fs::read` whole `.mid`); sanitisation caps only tracks/effects/lanes/returns after full parse (`model.rs:971,1118-1119,1138`) — notes per clip, clips per track, automation points, markers, tempo points and `state_blob` bytes are uncapped; `crates/daw-engine/src/audio_file.rs:286-290,377-395` caches every referenced decoded buffer (per-clip 512 MiB cap, no global budget) and every tempo-stretched copy; `model.rs:2058-2147` (`compile_sequence`) expands and sorts all notes on open.
- **Confidence:** Verified (code) for unbounded allocation; impact Likely (no giant file run). Deep nesting is *not* a stack risk: serde_json skips unknown fields iteratively and limits known-field recursion to 128, so the exposure is breadth (object counts) and retained bytes.
- **Reachable path:** open a crafted/shared `.overdaw.json` with a clip of millions of notes or a 100 MB `state_blob` (JSON number array), a large `.mid`, or a project referencing many large media files. Parsing allocates several × file size before sanitisation truncates anything; the UI thread then compiles the sequence and the audio cache retains every buffer.
- **Impact:** OOM-kill or multi-second freeze while opening/importing, with the current project in memory; recovery may be stale. A 16-track frozen project can retain gigabytes (source + frozen render + stretched copies).
- **Fix direction:** reject regular files above a generous cap before reading; stream project JSON via `from_reader`; add count caps in `sanitized()` (notes/clips/points/markers/tempo/state_blob) surfaced through the repair report; give `AudioBufferCache` a global byte budget with eviction. Proof: generated 1M-note clip rejected/capped without multi-GB allocation; cache budget unit test; oversized `state_blob` fixture.

### P2 — Corrupt settings silently reset and a failed settings write is remembered as persisted

- **Where:** `crates/daw-ui/src/app_settings.rs:76-84` (read/parse failure → defaults via `.ok()?`/`unwrap_or_default`), `:118-124` (atomic save), `:26-48` (container default); `crates/daw-ui/src/main.rs:577-589` (`save_settings` assigns `persisted_settings = settings` *before* checking `result`).
- **Confidence:** Verified (code). Explicitly not a crash loop: zoom/width/offset are clamped (`app_settings.rs:85-108`), so a bad file cannot make the UI invisible.
- **Reachable path:** hand-edited/torn `settings.json` or one wrong-typed field: the whole file falls back to defaults (recent projects, input device, zoom, layout, record offset gone), then the next layout change writes defaults over it. A non-UTF8 recent-project path (see P3 paths) instead makes every settings write fail at `serde_json` serialisation. On a write failure (full/read-only disk, non-UTF8 path) the attempted settings are marked persisted, so the save is not retried until another setting changes; the status appears once.
- **Impact:** silent loss of user preferences and layout; no diagnostic, no quarantine.
- **Fix direction:** rename a bad file to `settings.json.corrupt-<timestamp>` and surface one status; parse field-by-field from `serde_json::Value` so one bad field does not reset the rest; only set `persisted_settings` after `save()` succeeds (or keep a retry flag). Proof: a wrong-typed field preserves the other values and quarantines the file; a forced save error retries on the next change.

### P2 — CLAP state-save failures are swallowed; native state restore runs in-process

- **Where:** `crates/daw-ui/src/clap_sync.rs:142-152` (`let Ok(blob) = loaded.save_state()` silently skips errors), `:253-262` (mount/restore via `load_from_path`/`try_load_instance_state` in the UI thread); `crates/daw-engine/src/clap_host.rs:816-820` (`state_ext.load` in-process). Project save snapshots this stale blob and reports “Saved”.
- **Confidence:** Verified (code); exploitability of a crafted `state_blob` depends on the installed plugin parser — Unknown.
- **Reachable path:** a plugin’s `save_state` fails (or a plugin GUI change is not captured) during Save/recovery; the project writes the previous blob and the user sees success, so the preset is lost on reload. Opening a foreign project hands an uncapped native blob to the plugin in the DAW process; a plugin parser bug crashes the app and relies on the ≤10 s recovery snapshot.
- **Impact:** silent preset loss, or a project-open crash with unsaved edits at risk.
- **Fix direction:** return save failures from `snapshot_clap_states_into_project` and make Save warn (“could not save state for X”), not claim clean success; cap `state_blob` size in `sanitized()`; move mount/restore to the existing worker-subprocess pattern. Proof: fake plugin whose state save fails → Save warns; oversized blob is dropped with a report entry; crash-isolation test.

### P2 — Recorded WAVs are written directly to their final path; a failed write leaves a partial take and the performance is gone

- **Where:** `crates/daw-engine/src/audio_input.rs:388-407` (`hound::WavWriter::create(path, spec)` on the final path), `crates/daw-ui/src/recording.rs:660-703` (unique-name search then direct write at `:673`; clip add at `:690-701` can fail after the file exists).
- **Confidence:** Verified (code); prior A4/05 P2. No project clip references the file until the write succeeds, so existing takes/projects are safe — this is a take-loss/partial-file finding, not a project-file corruption.
- **Reachable path:** disk full/quota/permissions change/kill during `finish_audio_take`; the take’s samples exist only in RAM, the write returns an error and the samples are dropped. Or the WAV writes but `add_audio_clip` fails (track deleted/frozen), leaving an orphan and losing the take. The next take gets a `-1` suffix.
- **Impact:** lost performance on transient I/O failure, plus truncated/orphan WAVs in the Recordings folder.
- **Fix direction:** write through `AtomicFile` with `commit(false)` (noclobber) inside the unique-name retry loop; on clip-add failure keep/delete the file deliberately and report it. Proof: read-only directory/full-device double leaves no file at the take path and the status says the take can be retried.

### P2 — The single media-loader thread has no timeout and can strand `pending` paths forever

- **Where:** `crates/daw-ui/src/media.rs:39-96` (one thread, sequential `recv`/decode, session check only between jobs), `:80-95` (`request` false is ignored by import/relink), `:99-131` (`pending.insert` before request), `:160-167` (callers ignore the bool); `crates/daw-engine/src/audio_file.rs:55-60` (`File::open` before any regular-file check).
- **Confidence:** Verified (code) for the stuck-state logic; Unknown for a specific crafted file hanging symphonia 0.5.5 (not fuzzed). Prior 05 P2-01.
- **Reachable path:** import/open a project referencing a FIFO/character device (open blocks forever), a pathological FLAC/MP3 that loops the decoder, or a path on a hung network mount. The worker wedges; every later media import/relink is queued behind it. If the worker panics, the channel closes, `request` returns false, `pending` keeps the path (never retried), and no status explains why loading stopped. A panic in the worker also leaves `jobs > 0`, so the UI keeps requesting repaints.
- **Impact:** permanent loss of audio import/playback for the session; restart required. No actionable error.
- **Fix direction:** check `metadata().is_file()` before open; run decode behind a watchdog or the existing worker-subprocess pattern; only add to `pending` after a successful send and clear on failure with a recorded failure; respawn a panicked loader. Proof: closed-receiver test asserts `pending` cleared and a failure recorded; FIFO path returns promptly.

### P3 — Dropping an invalid insert effect shifts automation slots without remapping lanes

- **Where:** `crates/daw-core/src/model.rs:1108-1119` (`clap_effects.retain(ClapPluginConfig::is_valid)` then `truncate(MAX_TRACK_EFFECTS)`), `:1123-1139` (lanes validated by `usize::from(p.slot) <= effects`); contrast the correct UI remap in `crates/daw-ui/src/clap_ui.rs:404-446` (`ChainEdit::Remove`/`MoveUp`/`MoveDown` call `remap_param_slots`). The legacy `clap_effect` insert at `model.rs:1115-1117` likewise shifts slots without remapping existing lanes.
- **Confidence:** Verified (code); trigger requires a malformed/foreign project with an invalid effect config (UI cannot create one) — external-only.
- **Reachable path:** effects `[invalid A, valid B]` with param lanes for slots 1 (A) and 2 (B). Load: A is dropped, B becomes slot 1; the lane for A is retained and now drives B; B's lane at slot 2 is dropped. The user sees automation move to the wrong plugin parameter.
- **Impact:** wrong parameter automation on load, silently; potentially large audible changes.
- **Fix direction:** remap lanes while removing effects (drop the removed slot, shift later slots down), and shift all slots by +1 when inserting a legacy effect; only then validate. Proof: fixture above asserts lanes `[]` for A and `[(1,B)]`, plus a legacy+lanes fixture.

### P3 — ID allocator saturation persists duplicate IDs when `next_id`/an entity ID is `u64::MAX`

- **Where:** `crates/daw-core/src/model.rs:898-916` (`ensure_valid_next_id` uses `saturating_add`), `:1047` (`next_fresh = max_id.saturating_add(1)`), `:1229-1233` (`allocate_id` saturates), `:2158-2165` (`repair_unique_id` inserts an assigned ID even when `next_fresh` can no longer advance).
- **Confidence:** Verified by arithmetic: a hand-edited `"next_id": 18446744073709551615` (valid JSON) loads; `sanitized` keeps it; every new clip/note/track gets `u64::MAX`. With an entity at `u64::MAX`, a duplicate/zero ID is also assigned `u64::MAX` and remains a duplicate, contradicting the sanitizer’s “repairs any zero or duplicate entity IDs” contract.
- **Reachable path:** shared/hand-merged project or a future bug; then ordinary editing: `delete_notes` removes every note sharing the ID, `move_note` moves the first, `SequenceNoteIndex` pairs wrong, and selection/undo target multiple entities.
- **Impact:** corrupted editing semantics in a project that otherwise opens; difficult to diagnose.
- **Fix direction:** reject IDs at/above a safe bound (e.g. `i64::MAX`) in `sanitized`, or allocate by scanning `seen_ids` until a free ID (with a hard cap) instead of relying on the counter; clamp `next_id`. Proof: `next_id=u64::MAX` and max-ID duplicate fixtures load with unique IDs and a usable allocator.

### P3 — Media path portability is best-effort; no Collect All & Save; non-UTF8 paths break settings/recovery

- **Where:** save relativisation `crates/daw-ui/src/project_files.rs:278-299` (lexical `strip_prefix`, `to_string_lossy`), open resolution `:1122-1151` (falls back to the same relative path from the process CWD if it exists), media import `crates/daw-ui/src/media.rs:237-246`, recording `crates/daw-ui/src/recording.rs:693`, model `crates/daw-core/src/model.rs:360` (`file_path: String`); settings `crates/daw-ui/src/app_settings.rs:36` (`Vec<PathBuf>`), recovery `crates/daw-ui/src/project_files.rs:100-104` (`origin: Option<PathBuf>`).
- **Confidence:** Verified (code) for path handling and serde `PathBuf` serialisation (“path contains invalid UTF-8”); end-to-end GUI cases not driven.
- **Reachable path / impact:** (a) symlinked project folders, `.`/`..` or case-differing prefixes make `strip_prefix` fail, so absolute host paths are shared; moving the project breaks every external media ref. (b) A missing project-relative path silently binds to a same-named file in the launch CWD. (c) Non-UTF8 media names are corrupted by `to_string_lossy` and missing after reload. (d) A project opened from a non-UTF8 path cannot be serialised into `AppSettings.recent_projects` or `RecoverySnapshot.origin`, so the settings save fails and recovery snapshots are disabled for that session. There is no “Collect All & Save” action.
- **Fix direction:** canonicalise/lexically normalise both sides before relativising; drop the CWD fallback or warn; store paths as `PathBuf` (serde supports `OsString` on Unix) or reject lossy conversions at import; add Collect All copying referenced media beside the project atomically. Proof: symlinked-folder and non-UTF8 filename tests on Unix, plus a settings/recovery round-trip with a non-UTF8 project path.

### P3 — `AtomicFile` keeps tempfile's 0600 mode, does not fsync the parent directory, and replaces symlinks

- **Where:** `crates/daw-core/src/file_io.rs:13-44` (`NamedTempFile::new_in` → `sync_all` → `persist`/`persist_noclobber`), used by project save, settings, recovery, MIDI export, blacklist and WAV export. `tempfile 3.27` documents tempfiles as `0o600`; the rename preserves that mode. No parent-directory sync; `persist` replaces a symlink at the destination rather than writing through it; a kill between create and drop leaves a full staging copy in the destination directory (no sweep).
- **Confidence:** Verified for 0600 from the pinned `tempfile` docs; Verified (code) for missing dir sync/symlink replacement; orphan cleanup is code-level.
- **Reachable path / impact:** a project saved into a shared folder is unreadable by other users (project/MIDI/WAV exports 0600, while recorded WAVs created by hound inherit the process umask, typically 0644); power loss immediately after “Saved” can lose the rename without a parent fsync; saving a project opened through a symlink replaces the link and leaves the real target stale; kill-mid-write leaves multi-MB `.tmp` files beside the destination forever.
- **Fix direction:** set the staging mode to `0o666 & !umask` on Unix (or preserve the destination's mode), fsync the parent after persist on Unix, document/handle symlink destinations, and sweep stale staging files on open. Proof: permission/mode assertions, a symlinked-project save round-trip, and a kill-mid-write test asserting the destination is intact and no staging file remains.

### P3 — Recovery snapshots accumulate forever, the newest is chosen without validation, and the dialog hides project/time

- **Where:** `crates/daw-ui/src/project_files.rs:119-133` (only lock files without a JSON are swept), `:148-184` (`discover` selects the newest by mtime and locks it; other valid snapshots are never deleted), `:367-447` (`clear_recovery` removes only the current session path; removal errors ignored), `:545-614` (generic dialog; parse failure clears `previous`, leaves the corrupt file, no fallback to older snapshots).
- **Confidence:** Verified (code). Prior 05 P3-04, but its “missing `origin` fails” claim is wrong: `origin` is `Option`, so a snapshot without it loads as `None`; only a missing required `project`/Project field fails.
- **Reachable path / impact:** repeated crashes while dirty leave one full project JSON (including CLAP blobs) per crash in the data directory; a corrupt newest snapshot makes Recover fail and is re-offered on every launch until the user Discards it (which deletes it), only then can a later launch offer the older valid one. Older snapshots (including valid ones from long-past sessions) remain and can be offered later and mistaken for the current session. The dialog does not say which project or when, so recovering the wrong project can overwrite another on save.
- **Fix direction:** keep the newest N snapshots and delete older ones after a successful save/discard (with locks held); validate/parse before offering; on parse failure quarantine as `*.corrupt` and fall back to the next older valid snapshot; show `origin` or “unsaved new project” and the snapshot mtime. Proof: fixtures with three snapshots and a corrupt newest assert the chosen/offered order and cleanup; dialog text test.

### P3 — Generated audio (freeze/bounce/clip-process/take) is never garbage-collected after undo/delete

- **Where:** `crates/daw-ui/src/track_render.rs:177-187` (`render.file.keep()` on success), `:260-263` (cache/reference), `crates/daw-ui/src/clip_process.rs:203-218` (kept output path), `crates/daw-ui/src/recording.rs:660-703` (take WAV). Undo restores the previous clip/path; deleting a clip removes only the project reference. No code deletes unreferenced generated WAVs.
- **Confidence:** Verified (code); no GC function exists in `daw-ui`/`daw-engine`.
- **Reachable path / impact:** freeze a track, undo (or unfreeze); bounce, undo; reverse/normalize a clip, undo; delete a recorded clip. The new WAV stays in the project's Recordings folder forever, often several hundred MB each. Repeated experimentation grows the folder without bound and leaves project audio after the project is discarded.
- **Fix direction:** a reference-counted media registry with safe GC on project open/close/save (never delete a file still referenced by undo history or a recovery snapshot), or keep generated renders in a per-session temp directory and “collect” only on explicit save. Proof: undo/delete tests assert no unreferenced generated file remains after the history entry is evicted.

### P3 — Relinking missing media keeps the old clip duration/offset

- **Where:** `crates/daw-ui/src/media.rs:260-293` rewrites `clip.file_path` only; `crates/daw-core/src/model.rs:385-389` (`source_duration_secs` prefers the stored `duration_secs`).
- **Confidence:** Verified (code).
- **Reachable path / impact:** “Locate File…” on a missing clip and choose a different-length file (or a re-export). The clip keeps the old `duration_secs`/offset/length, so the new source is cut or padded with silence; follow-tempo stretches the old window. The media is “found” but plays the wrong region.
- **Fix direction:** after a successful decode in the Relink branch, recompute `duration_secs` from the decoded buffer, clamp `offset_secs`/`length_ticks`, and record it in the same undo step. Proof: relink a 1 s clip to a 2 s file and assert the clip duration/window updates.

### P3 — MIDI export quantises time signatures and silently omits non-note data

- **Where:** `crates/daw-core/src/midi.rs:193-194` (denominator → power of two via `trailing_zeros`), `:230-297` (only notes/tempo/time signature; audio, automation, patch/CLAP state, loop, markers never exported), UI status `crates/daw-ui/src/project_files.rs:725-743` (“Exported MIDI to …” with no caveat). The conductor track ends at the last tempo point, not the last note.
- **Confidence:** Verified — prior repro (12→4, 3→1); code.
- **Reachable path / impact:** a hand-edited 12/8 or 6/8 project exports the wrong meter; a user expecting a project export gets only notes/tempo and does not know audio/automation are absent.
- **Fix direction:** reject or map non-power-of-two denominators with a named error, end the conductor track at the last note end, and state in the export dialog/status “notes and tempo only; audio/automation/markers not included”. Proof: denominator 3/6/12 tests asserting the chosen behaviour and round-trip; status snapshot test.

### P3 — Installer downloads to a predictable temp path and sends the GitHub token to asset URLs with no integrity check

- **Where:** `scripts/install-free-clap-plugins.ps1:47` (`$env:GITHUB_TOKEN` → `Authorization: Bearer`), `:55` (asset URL/name from the GitHub API response), `:86-95` (`Install-WithInstaller`: `Join-Path $env:TEMP $asset.Name` → `Invoke-WebRequest` → `Start-Process`), `:69` (`Expand-Archive`); `plugins/free-clap-plugins.json` has no hashes.
- **Confidence:** Verified (script read; not executed — no PowerShell). Whether `Invoke-WebRequest` forwards `Authorization` across a CDN redirect is **Unknown** (PowerShell-version dependent).
- **Reachable path / impact:** `-IncludeInstallers`: another local user/process can pre-plant or swap a file at the predictable shared-temp path between download and `Start-Process`; `.exe` and `.zip` installers are run without SHA-256/signature pinning. The token header is attached to asset download requests that redirect off `api.github.com`; if forwarded, the token leaks to the CDN/asset host. Repo compromise or a malicious asset would execute code.
- **Fix direction:** use a GUID temp directory for installers too (mirror the zip path's `finally` cleanup), pin expected SHA-256 per asset in the manifest and verify before execution, and send the token only to `api.github.com` (not asset downloads). Proof: stubbed download/hash-mismatch test; manual Windows review still required.

## Checked OK (evidence-backed)

- **Torn/foreign project JSON fails safe:** `Project::load_from_file` wraps serde errors as `InvalidData` (`model.rs:1223-1226`); `ProjectAction::Open` replaces only on `Ok` (`project_files.rs:216-224`), and the save-first modal guards dirty/gesture (`:197-204,502-543`; test `dirty_project_is_preserved_until_the_pending_action_is_saved`). Duplicate known keys and wrong-typed fields error; unknown fields are ignored without panic.
- **Atomic project/MIDI/settings/recovery/WAV-export writes:** `AtomicFile` stages in the destination directory, `sync_all`s, then persist/no-clobber (`file_io.rs:13-44`, test `:61-75`); WAV export re-validates the destination after rendering before commit (`export.rs:423-424`); same-file protection is hardlink/symlink-aware (`file_io.rs:46-55`, export test `:587-618`). Gaps are mode/dir-sync/symlink/cleanup (P3), not torn writes.
- **Load-time value hygiene (finite values):** BPM 20–300 (`time.rs:176-181`, `model.rs:1010`), volumes/pans/gains/fades/offsets/pitch/velocity clamped, non-finite floats replaced, IDs de-duplicated with trimmed-note halves kept linked (`model.rs:1031-1093,2158-2165`), sends validated against returns (`1155-1185`), `next_id` repaired (`1194,898-916`), `playing` forced off (`1009`), loop repaired (`1016-1022`), empty tracks replaced (`972-997`). Existing tests: `model.rs:2343-2365,2594-2604,2824-2841,2862-2907,2910-2954,2978-3008,3011-3071,3074-3094,3144-3154`.
- **Recovery mechanics:** dirty-only snapshots every 10 s on a worker thread, atomic write, per-session `try_lock` files, newest *acquirable* snapshot, orphan-lock sweep, old file removed only after a replacement snapshot exists (`project_files.rs:119-184,367-447,580-602`). Gaps are dialog/version/accumulation (P3) and take coverage (P0).
- **MIDI basics:** SMPTE timing rejected (`midi.rs:70-73`), garbage → typed error, µs=0 tempo guarded (`:93`), tick accumulation saturates (`:87`), 480→960 rescale tested (`:362-406`), basic export→import test (`:322-359`), export writes atomically (`:305-309`), notes clamped to clip bounds on both sides (`:239-254,240-248`).
- **Audio decode basics:** garbage/empty/wrong-RIFF → `Err`; zero-channel packets skipped then `EmptyAudio` (`audio_file.rs:144-148,212-214`); zero sample rate → error (`:209-211`); non-finite samples → 0 and ±16 clamp (`:226-231`); per-clip 64M-frame cap checked before copying (`:151-155`); channel counts are bounded by format parsers (RIFF `try_channel_count_to_mask` accepts 1–32/known masks); per-packet decoder allocations are bounded by codec block sizes (FLAC ≤65535, Vorbis ≤8192, MP3 1152, WAV packet from file bytes) — giant header frame counts are not trusted for allocation here. Missing-media failures are cached, relinkable, and reported (`:268-281,331-367,505-516`); tests 14/14 in the prior run.
- **CLAP bundle trust boundary:** project-referenced bundles outside configured CLAP search paths or without `.clap` are refused before `dlopen` (`clap_host.rs:738-751`, path components checked); scan runs in a subprocess with a 15 s timeout and mtime blacklist (`plugin_worker.rs:32-33,188-231`); built-in `ODP1` state checks magic, caps count at 1024, clamps values and skips unknown ids (`daw-plugins/src/framework.rs:368-410`); a full state round-trip test exists (`clap_host.rs:2800,2858,3006`).
- **Settings cannot crash-loop:** missing/corrupt file → defaults, zoom 0.5–2.5 and widths clamped (`app_settings.rs:76-108`; test `:131-166`). See P2 for the loss side.
- **Paths as write destinations:** every write path is user-picked (project/export/import) or derived from the project's own file path (recordings/renders); no `AudioClip.file_path`, `ClapPluginConfig.bundle_path`, track/clip/plugin name or GUI name is used to write outside those roots. Project-controlled paths are read/decode/load only. `capture.rs` writes only `OVERDAW_CAPTURE` (developer env).
- **`Shared<T>` / history:** `Shared<T>` serialises exactly like the inner value (`shared.rs:80-90`, test 108-115); undo history is in-memory only (no serde/file IO in `history.rs`) — no persistence path.
- **Intervals / command index:** `Intervals` recursion is `O(log n)` in depth (`intervals.rs:36-73`) and only built in memory; no persistence input reaches it directly.
- **WAV export guards:** sample rate 8k–192k clamped, tail 0–10 s, empty range and >u32 RIFF size rejected, NaN→0/clamp, destination re-validated before commit (`export.rs:271-306,389-416,505-530`); PCM16/Float32 verified by tests `:948-1007`.

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Not checked | A1's lens; persistence review found no project-file path on the callback. |
| Timing & tempo | Not checked | A2's lens; tempo adoption/audio interaction noted in P1 MIDI. |
| CLAP & built-in plugins / PDC | At risk | State-save failures swallowed, native in-process restore, param bounds unvalidated (P2, P2). |
| Recording, export & file safety | At risk | Takes invisible to guards/recovery (P0) and written non-atomically (P2). |
| Persistence & formats | At risk | No version, silent sanitise truncation, partial audio/MIDI accepted, unbounded reads. |
| DSP correctness | Not checked | A6's lens; only state/format paths inspected. |
| UI focus, shortcuts & DPI | Not checked | A6/A7's lens. |
| Undo / clipboard / automation | At risk | Clipboard pastes bypass sanitise (P2 save poison); load drops effects without lane remap (P3). |
| Perf & scalability | At risk | Unbounded project/state/audio-cache memory and open-time compile (P2). |
| Tests & CI | At risk | No fixtures for limits/version, malformed MIDI, truncated/chained audio, save-side non-finite, same-file errors, recovery cleanup or ID saturation; CI does not compile feature backends. |

## Prior audit re-verification

`audit/2026-12-08/05-persistence-formats.md` at this HEAD: **no source fix landed between that report and HEAD**, so every item is Still open unless noted. Root `DEEP_ANALYSIS-2026-12-08*.md` describe an older branch and are Obsolete where their features are absent.

| Prior item | Status | Evidence / correction |
| --- | --- | --- |
| 01 P1 no version / incomplete defaults | **Still open** | `model.rs:830-850,1204-1226`; correction: missing `Option` fields (incl. `RecoverySnapshot.origin`) are `None`, not errors. |
| 02 P1 `sanitized()` truncates silently | **Still open** | `model.rs:971,1118-1119,1138,1145-1164`; UI marks clean `project_files.rs:250-251`. |
| 03 P1 truncated audio as success | **Still open** | `audio_file.rs:110-138,209-223`; chained OGG is an additional valid-file variant (`:98,118-127`). |
| 04 P1 MIDI discards most data / overlap | **Still open** | `midi.rs:108-136,117-131,156,186-302`; `model.rs:1551-1564` ignores audio for tempo adoption. |
| 05 P1 no size/count caps; cache unbounded | **Still open** (rated P2 here) | `model.rs:1223-1226`, `project_files.rs:581-583`, `midi.rs:180-183`, `audio_file.rs:286-395`; no giant-file run. |
| 06 P2 media loader no timeout / pending stranded | **Still open** | `media.rs:39-96,99-131,160-167`; FIFO path still unchecked `audio_file.rs:55-60`. |
| 07 P2 non-finite save poisoning | **Still open; repro corrected** | `model.rs:1215-1219`; `1e999` is rejected by serde_json, `1e39` into f32/gain is the working clipboard example; CLAP param bounds are the other entry. |
| 08 P2 takes written non-atomically | **Still open** | `audio_input.rs:388-407`, `recording.rs:660-703`; clip-add failure still orphans. |
| 09 P2 corrupt settings silently reset | **Still open** | `app_settings.rs:76-84`; `main.rs:577-589` marks attempted settings persisted. |
| 10 P2 CLAP restore in-process / save failures swallowed | **Still open** | `clap_sync.rs:142-152,253-262`, `clap_host.rs:816-820`; in-process restore is the trust boundary. |
| 11 P3 media path portability/no Collect All | **Still open; extended** | `project_files.rs:278-299,1122-1151`; non-UTF8 project paths additionally break `settings.json` and recovery `origin` (P3 paths). |
| 12 P3 MIDI export quantises meter/omits data | **Still open** | `midi.rs:193-194,230-297`; UI caveat still absent `project_files.rs:725-743`. |
| 13 P3 AtomicFile no dir sync/0600/no cleanup | **Still open; 0600 confirmed** | `file_io.rs:13-44`; tempfile docs confirm 0600; symlink replacement is an extra case. |
| 14 P3 export/render no watchdog | **Still open** | `plugin_worker.rs:175-186` (`None` timeout); `track_render.rs:131-133` has no cancel. |
| 15 P3 clipboard paste bypasses sanitise | **Still open; repro corrected** | `clipboard.rs:227-233`; use `gain: 1e39`, not `1e999`. |
| 16 P3 recovery dialog generic / version-fragile | **Dialog part Still open; fragility claim partly wrong** | `project_files.rs:545-614`; missing `origin` is `None`, not a parse failure; old valid snapshots still accumulate. |
| 17 P3 installer predictable temp/token | **Still open** | `install-free-clap-plugins.ps1:47,55,86-95`; token redirect behaviour remains Unknown. |
| Cross-lens A4 P0-1 recording guards | **Still open** (P0 here) | `project_files.rs:197-204,253,326-340`; recovery serialises only `Project` (`:379-405`). |
| Older-branch looped-clip/parked-take/chord-ID findings | **Obsolete** | No `looped`/parked-take/chord-ID fields/code at HEAD; not re-reported. |

## Recommended sequence

1. **P0 recording predicate and take durability first.** Add `recording.session.is_some()` to both guards, make guard-Save commit the take, and stream takes to a staged WAV/sidecar. This is the only routine-click data-loss chain and the cheapest high-value fix.
2. **Make load accountable before any schema work.** Add `sanitized_with_report()`, thread the counts into Open/Recover status, and stop marking truncated projects clean (or refuse to overwrite until acknowledged). Add a 20-track/5-return/5-effect/9-lane fixture. This also defines the surface that `format_version` and count caps need.
3. **Add `format_version` and complete serde defaults.** Freeze golden fixtures per historical shape; add a field-deletion sweep; reject newer versions with an actionable error and count unknown fields. Do this before adding any new project field.
4. **Harden save/load trust boundaries.** Finite-check before serialise; ignore `same_file` errors other than NotFound; cap project/MIDI/recovery sizes, note/clip/point counts and `state_blob`; global audio-cache budget. These are independent and testable in `daw-core`/`daw-engine` without GUI.
5. **Finish audio/MIDI completeness.** Compare decoded frames with declared counts, handle chained OGG, enable midly strict parsing, report CC/pitch/meter loss and fix overlap round-trip. Add the fixture set from the prior recommendations.
6. **P3 cleanup batch.** AtomicFile mode/dir-sync/symlink, Collect All & Save, recovery retention/quarantine/old-snapshot cleanup, generated-audio GC, relink duration, installer hashing. These can wait until the P0/P1/P2 fixes ship, but the recovery accumulation and orphan-audio growth compound over time.

Do **not** split `model.rs`/`project_files.rs` in the same batch as the P1 fixes: the sanitise-report signature change touches every `from_json` caller and the golden-fixture work depends on the current field order; sequence it after the fixes it enables.

## Not checked

- **No cargo/fmt/clippy/test runs** (read-only prompt; parent owns gates). No claim here is based on executing the current tree; prior repro results are cited as prior evidence, not re-run.
- **No fuzzing/ASAN/valgrind.** Truncated/mid-stream-corrupt FLAC/MP3/OGG, decompression bombs, and multi-channel/spec-changing packets were traced by code only. Chained OGG was not executed end-to-end. Giant project/MIDI/audio files were not loaded; unbounded-input findings are code-verified with Likely impact.
- **No GUI drive:** recovery modal/Recover/Discard, save picker cancel, missing-media/relink, guard-Save, clipboard paste→save, non-UTF8 paths, and Settings corruption were code-traced or source-verified, not clicked through. No listening/ear checks.
- **No Windows/macOS execution.** 0600 is a Unix/tempfile fact; symlink/hardlink/rename and recovery-lock deletion semantics on Windows were reasoned, not run. Installer was read, not executed (no PowerShell).
- **Feature-gated backends (`asio`, `jack`, `pipewire`, `realtime*`) not compiled.** They do not touch persistence formats, but a feature-only compile break is invisible here.
- **Large non-lens files were inventoried and read in targeted sections/heads + serde/fs/path greps,** not line-by-line end-to-end: `graph.rs`, `fx.rs`, `sequencer.rs`, `synth.rs`, `clap_host.rs`, `main.rs`, `timeline.rs`, `piano_roll.rs`, `theme.rs`, `mixer.rs`, `transport.rs`, `track_inspector.rs`, `clap_ui.rs`, `clap_sync.rs`, and the plugin kernels. Their persistence-relevant sites were read in full; RT/DSP/UI behaviour is A1/A3/A6/A7's scope.
- **`scripts/metrics.ps1` not run** (PowerShell unavailable). The appendix is a line-count inventory, not the metrics output.

## Appendix — file inventory

All 60 `.rs` files under `crates/*/src` were inventoried; `†` = read in full for persistence review, `*` = read in targeted sections/head plus `serde`/`fs`/`path` greps. Total 47,419 lines.

```
daw-core (10)            command.rs 818*   file_io.rs 76†    history.rs 457†   intervals.rs 87†
                         lib.rs 43†       midi.rs 407†      model.rs 3166†    shared.rs 116†
                         tempo.rs 471†    time.rs 568†
daw-engine (14)          audio_edit.rs 447*   audio_file.rs 700†   audio_input.rs 483†
                         clap_host.rs 3028*   export.rs 1094*      fx.rs 816*
                         graph.rs 3287*       host.rs 288†         lib.rs 45†
                         metronome.rs 359*    midi_in.rs 364*      sequencer.rs 1278*
                         synth.rs 646*        tempo_clip.rs 184†
daw-plugins (9)          chorus.rs 107†   compressor.rs 112†  delay.rs 118†    drums.rs 357*
                         dsp.rs 164*      framework.rs 600*   keys.rs 234*     lib.rs 396*
                         reverb.rs 172*
daw-ui (26)              app_settings.rs 167†   audio_settings.rs 254†  capture.rs 120†
                         clap_sync.rs 308*      clap_ui.rs 813*         clipboard.rs 542*
                         clip_edit.rs 251†      clip_process.rs 303†    command_palette.rs 242†
                         engine_commands.rs 212† keyboard_input.rs 339*  main.rs 3024*
                         media.rs 310†          midi_input.rs 65†       mixer.rs 1682*
                         piano_roll.rs 3441*    plugin_worker.rs 231†   project_files.rs 1264†
                         recording.rs 986†      status_bar.rs 367*      tempo_lane.rs 265†
                         theme.rs 2835*         timeline.rs 5650*       track_inspector.rs 674*
                         track_render.rs 368†   transport.rs 1212*
overdaw-clap (1)         lib.rs 6†
```

Manifests read in full (6): root `Cargo.toml` and `crates/{daw-core,daw-engine,daw-plugins,daw-ui,overdaw-clap}/Cargo.toml`. Pinned formats: `serde` 1.0 (`derive,rc`), `serde_json` 1.0, `midly` 0.5 (default features; **no `strict`**), `hound` 3.5, `symphonia` 0.5 (`wav,flac,mp3,ogg,vorbis,pcm`), `tempfile` 3.27, `same-file` 1.0. CI: `.github/workflows/ci.yml` (`fmt --check`, `clippy -D warnings`, `test --workspace`; Ubuntu+Windows; default features). Scripts: `build-overdaw-clap.{ps1,sh}`, `install-free-clap-plugins.ps1`. Read-only docs/manifests: `plugins/README.md`, `plugins/free-clap-plugins.json` (head), `.gitignore`.
