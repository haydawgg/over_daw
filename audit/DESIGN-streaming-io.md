# Design — Streaming recording, streaming export, worker IPC (Plan 7.1–7.3)

Status: proposed (2026-12-10). Each part ships on its own; 7.1 has the most
user impact (a crash mid-take currently loses the whole take).

**Update 2026-12-11 (pass 4):** stop is now asynchronous for audio. A named
`recording-finalization` worker finishes the journal, applies the record
offset, publishes the WAV and builds the decoded buffer; the UI polls a
completion channel and shows “Finalizing recording…”. Project switching,
save/close guards and tempo/loop locking cover the in-flight take. Published
takes are parked rather than dropped if the project changed, and the worker
never touches the live input ring. The full `AudioTake.samples` buffer still
exists while recording, and committed clips are still decoded whole into
`AudioBufferCache`; ownership by the disk writer and streamed playback remain
open. See `REMEDIATION-2026-12-11-pass4.md`.

**Update 2026-12-11 (pass 3):** a finished take's journal is now adopted
into project media by moving the WAV instead of re-encoding it
(`TakeJournal::finish_keep` flushes the unsent tail, finalizes the header,
releases the liveness lock and returns the path; `commit_audio_take` moves
it with `file_io::move_file_unique`). Takes that fail to land are parked as
that file — `UnsavedTake` holds a path, not `Vec<f32>` — and Retry reads the
file back and applies the record offset. The take buffer still exists in
RAM while recording, and playback still decodes whole clips, so step 2 is
only half done: next is asynchronous finalization, then streaming playback
(see `REMEDIATION-2026-12-11-pass3.md`).

**Update 2026-12-11 (pass 2):** the journal queue is byte-bounded (32 Ki-sample chunks × 32 in flight ≤ 4 MiB per take), copies only what it can queue, tracks written vs. header-durable samples, and its `Drop` never blocks (the writer finalizes/deletes and releases the lock itself). The take buffer itself is still in RAM; see `REMEDIATION-2026-12-11-pass2.md` C2 for the remaining order of work.

**Update 2026-12-11:** 7.1 step 1 (the take journal) is hardened: header
patched on every append, OS-lock liveness (lock taken before the file
exists), header repair by RIFF chunk walk that trims torn frames and never
deletes unreadable files, collision-safe recovered names, a bounded writer
queue that defers rather than drops, and per-take failure reporting (see
`REMEDIATION-2026-12-11.md`). The "every 2 s" header interval below is
superseded by per-append patching. Step 2 (the writer owns the take; the UI
keeps peaks; parked takes become paths) is still open: the journal writer
is the natural seed for `TrackRecorder`'s writer thread, so step 2 should
promote it rather than add a second writer.

## Where memory and risk are today

- **Recording** (`daw-ui/src/recording.rs`): the input ring
  (`audio_input.rs`, `rtrb`, `BUFFER_SECONDS` deep) is drained on the UI
  thread into `AudioTake.samples: Vec<f32>` (interleaved stereo) for the
  primary track and each `extra_audio` take. Nothing reaches disk until
  `finish_recording` → `commit_audio_take` writes the whole WAV through
  `AtomicFile`. A 1-hour stereo take at 48 kHz is ~1.4 GB of RAM per track,
  and a crash or power loss before stop loses all of it. Failed commits are
  parked in `unsaved_takes` (in memory) for Retry / Save As.
- **Export** (`daw-engine/src/export.rs`): plain WAV already streams through
  `hound::WavWriter`. Normalization (`normalize_target_lufs` /
  `normalize_peak_ceiling_db`) instead collects the entire render in
  `collected: Vec<f32>` and measures it (`normalization_gain`). FLAC renders a
  temp WAV, then `encode_flac_file` reads it **fully** into `Vec<i32>` and uses
  `flacenc::source::MemSource`.
- **Worker IPC** (`daw-ui/src/plugin_worker.rs`): the app re-executes itself
  (`--scan-clap`, `--render-wav`) and talks through files (`progress.txt`,
  `cancel.flag`) polled by both sides, with an idle watchdog.

## 7.1 Streaming recording

**Data path.** Audio thread → existing input ring (unchanged, still RT-safe)
→ UI thread drain (unchanged cadence) → per-track `TrackRecorder` that
demuxes by its own channel map (today's `apply_drained_raw`) and pushes
blocks into an `rtrb` ring owned by a **writer thread** → on-disk WAV.

- The writer thread owns a `hound::WavWriter<BufWriter<File>>` per take on a
  temp file next to the final take path (same directory, so the commit is a
  rename). Every 2 s it flushes and **patches the RIFF/data sizes** (seek to 4
  and 40, write, seek back), so a crash leaves a valid WAV up to the last
  patch. Write errors (disk full) are reported back on a small result
  channel; the take is ended and kept up to the failure, never silently
  truncated.
- **Recovery:** the temp file name encodes the project id and track
  (`.overdaw-rec-<project>-<track>-<n>.wav`); `Recovery::discover` lists
  orphaned ones next to crash snapshots and offers Import as clips / Delete.
- **Session shape:** `RecordSession { recorders: Vec<TrackRecorder> }`
  replaces `audio: Option<AudioTake>` + `extra_audio`; the primary track is
  just `recorders[0]`. Final drain, drop-padding (`pad_dropped`) and loop
  pass stamping (`pass_frames`) move into `TrackRecorder`, removing the
  per-take special cases fixed in H-05 / C-06.
- **Commit:** stop → drain once into every recorder → writer finalizes
  (final header patch, fsync) → rename temp → final name → land clips in one
  undoable edit (as today). Takes that fail to land stay as files on disk;
  `unsaved_takes` becomes a list of **paths** instead of sample buffers, so a
  parked take no longer pins RAM.
- **Waveform during recording:** the UI keeps a decimated peak buffer per
  recorder (as `peaks` does for decoded files) instead of the full samples.

**Tests.** Writer survives a kill: write N blocks, drop the thread without
finalize, reopen the temp WAV and read every patched frame. Multi-track take
demux equals today's in-memory result. Disk-full injection ends the take
cleanly. Recovery lists and imports an orphan.

## 7.2 Streaming export

- **Normalization:** render pass 1 to a temp **f32 WAV** while measuring
  (peak + the existing loudness meter in streaming mode), compute the gain,
  then pass 2 streams the temp file through gain + dither into the target
  writer. Memory stays O(block). The render stays deterministic because the
  plug-in graph runs once; pass 2 is pure arithmetic.
- **FLAC:** replace `MemSource` with a streaming source over the temp WAV
  (`flacenc` accepts any `Source`; implement one that reads blocks from a
  `hound::WavReader`). Encode per block, write through the `AtomicFile`.
- **Acceptance:** a 60-minute normalized FLAC export peaks under 200 MB RSS
  (today it holds the full float render plus the full `Vec<i32>`), and the
  output is bit-identical to the current path on the existing export tests.

## 7.3 Worker IPC

- Add an `overdaw-worker` binary target (no eframe/winit) built from the same
  workspace; the app spawns it instead of re-executing itself. Fallback to
  the current self-exec mode for one release if the binary is missing.
- Replace the polled files with **JSON lines over stdin/stdout**:
  parent → `{"cmd":"cancel"}`; worker → `{"progress":{"done":…,"total":…}}`,
  `{"done":{…summary…}}`, `{"error":"…"}`. A closed stdin means the parent
  died, so the worker stops and cleans up. The idle watchdog keys off message
  arrival instead of file mtimes.
- **Stem export staging:** render all stems into a sibling directory
  (`<dest>.overdaw-staging`) and swap it in with one rename, keeping the old
  directory until the rename succeeds. This replaces the per-file `.bak`
  two-phase commit from C-03/H-04 for directory exports.

## Order and risk

1. 7.3 IPC first (small, removes file polling that 7.1's progress reuses).
2. 7.1 writer thread + `TrackRecorder`, behind the current in-memory path
   for one release (setting), then remove the old path.
3. 7.2 last; it only affects normalized and FLAC exports.

## Open questions

- Header patch interval: 2 s trades at most 2 s of loss for one extra seek
  per interval; make it a constant, not a setting.
- Whether to write W64/RF64 for takes over 4 GB. Plain WAV caps at ~6.2 h of
  48 kHz stereo f32; refuse to arm beyond that rather than add a format now.
