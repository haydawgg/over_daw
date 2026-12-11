# Remediation pass 3 — 2026-12-11 (recommended next batch)

- **Base:** `main` @ `5e41ac6` plus the uncommitted pass-2 work; this pass
  builds on those files. Nothing is committed or pushed.
- Scope: the "recommended next batch" from pass 2 — finish the recording
  storage step, land the first isolation milestones, run live checks, and
  re-measure.
- Nothing here was listened to or validated on audio hardware. The live
  checks below are GUI/runtime observations on this machine only.

## Implementation checklist

| # | Item | Status | Where / tests |
|---|---|---|---|
| R1 | Finished takes re-encode the whole journal on commit | **Fixed** | `TakeJournal::finish_keep` flushes the unsent tail (blocking only on the stop path), waits for the final header patch, releases the liveness lock and returns the WAV. `commit_audio_take` adopts it with `file_io::move_file_unique` (hard link + no-clobber, copy fallback across volumes) when no record offset needs applying. Tests: `finish_keep_flushes_the_unsent_tail_and_releases_the_lock`, `finish_keep_keeps_a_partial_journal_when_the_writer_died`, `commit_adopts_the_finished_journal_by_moving_it`. |
| R2 | Failed takes stay resident in RAM | **Fixed** | `UnsavedTake` now holds `ParkedSamples::{Memory, File}`; a take with a complete journal is parked as its file (0 resident bytes), Retry reads it back (`read_parked_take`) and applies the record offset. Explicit Discard deletes the file; normal drop leaves it for manual recovery. Tests: `parked_take_on_disk_pins_no_ram_and_lands_on_retry`, `failed_commit_parks_the_journal_file_not_the_take_buffer`; existing `failed_take_is_parked_and_retry_commits_it` and multi-track test still pass. |
| R3 | A failed header patch would be moved as if valid | **Fixed** | A journal with `error`/`complete == false` is never adopted; the complete in-memory copy is used (and becomes a `Memory` park), the partial file removed. `move_journal` is only set when `journal_warning.is_none()`. |
| R4 | Orphaned take WAV when clip placement fails after writing | **Fixed** | `commit_audio_take` returns `TakeCommitError::Orphan(path)`; the caller parks that file (offset already applied) instead of leaking it. |
| R5 | Streaming playback from disk; asynchronous finalization | **Open** | Take audio is still decoded into `AudioBufferCache` at commit, and `finish_keep` waits for the writer at stop (bounded by the ≤ 4 MiB queued window in normal operation). Next steps in order: asynchronous finalization handle, then disk-streamed playback with peaks/metadata in RAM. WAV still caps at 4 GiB. |
| I1 | Crashing / hanging / slow test plug-ins | **Landed (feature-gated)** | `daw-plugins/src/test_plugins.rs`: `org.overdaw.test.crash` (aborts after 2 blocks), `.hang` (sleeps forever in `render`), `.slow` (20 ms/block). `test-plugins` feature forwarded by `overdaw-clap`; factory test `isolation_test_plugins_are_exported`. Not enabled in the DAW build and not yet exercised through a real probe/child. |
| I2 | Two-slot pipelined isolation transport + fake host thread | **Landed (transport level)** | `daw-engine/src/plugin_isolation.rs`: fixed input/output planes and fixed event area per slot, state/sequence atomics, host wake via `Condvar` (audio side only calls `notify_one`), one-block reported latency, overrun/dropped-event/host-block counters, `stalled` after 3 misses, host-dead detection. Tests: bit-identical Chorus render with one-block shift, exact pass-through delay, event order and overflow, slow host never blocks the caller, panicking host yields silence and does not take the caller down. |
| I3 | Wire isolation into `graph.rs` / child process | **Not started** | The ring is not yet used by the live graph; milestone 3 (real shared memory + `overdaw-plugin-host` + control plane) is documented in `DESIGN-plugin-isolation.md`. |

## Live checks performed (Windows, 2026-12-11)

Launched `target/debug/daw-ui.exe` from the workspace:

- App opened, created a MIDI clip on Track 1, switched the piano roll to
  Draw, drew a C4 note, and played it back: transport advanced and the
  master meter showed signal. Stop returned to 01:1:000.
- Mixer view showed the track strip and master loudness (-29.9 LUFS during
  playback); Devices view showed the built-in synth/modulators; Ghosts and
  Insert Chord controls were present.
- Audio & MIDI settings reported the real device: Speakers (Realtek(R)
  Audio), 48 000 Hz, 2 channels, WASAPI; input "System default", stereo,
  record latency 0 ms.
- Export dialog opened and showed master/stems, WAV/FLAC/MP3/OGG, 16/24/32
  bit, dither, loudness and tail options. No file was written.
- Closed with "Don't Save"; the process exited cleanly.

Not validated live: recording with a real input device (the record button
was pressed with "Audio In" selected while the export dialog was open; the
take was stopped and the project discarded, so this is **not** a recording
pass), plug-in hosting with a third-party or test plug-in, audio-device
hotplug, and the Arrange/Devices tab switch (one click while dialogs were
closing did not change the view; not reproduced or diagnosed).

## Tests executed

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy -p daw-ui -p daw-engine -p daw-plugins --all-targets -- -D warnings` | clean |
| `cargo clippy -p daw-engine --features onnx --all-targets -- -D warnings` | clean |
| `cargo check -p daw-ui --features onnx` | clean |
| `cargo check -p overdaw-clap` | clean |
| `cargo check -p overdaw-clap --features test-plugins` | clean |
| `cargo check -p daw-plugins --features test-plugins` | clean |
| `cargo test --workspace` | **850 passed, 0 failed, 2 ignored** (was 837/2) |
| `cargo test -p daw-engine plugin_isolation::` | 6 passed |
| `cargo test -p daw-ui recording_journal::` | 15 passed |
| `cargo test -p daw-ui recording::tests::` | 37 passed |
| `cargo test -p daw-plugins --features test-plugins isolation_test_plugins_are_exported` | 1 passed |

The two ignored tests are still the ONNX model smoke tests that download
models.

## New / changed files in this pass

- `crates/daw-engine/src/plugin_isolation.rs` (new)
- `crates/daw-plugins/src/test_plugins.rs` (new)
- `crates/daw-engine/src/lib.rs` (module export)
- `crates/daw-plugins/{Cargo.toml,src/lib.rs}` (`test-plugins` feature)
- `crates/overdaw-clap/Cargo.toml` (feature forward)
- `crates/daw-ui/src/recording.rs` (journal finish, adopt by move, parked
  files, orphan parking, discard cleanup)
- `crates/daw-ui/src/recording_journal.rs` (`finish_keep`, completion flag,
  finalize error reporting, tests)
- `crates/daw-ui/src/project_files.rs` (discard uses the new cleanup)
- `audit/DESIGN-streaming-io.md`, `audit/DESIGN-plugin-isolation.md`

## Recommended next batch

1. Milestone 3 of isolation: a real `overdaw-plugin-host` child over named
   shared memory, JSON-lines control plane, used by one opt-in plug-in slot;
   then run the feature-gated crash/hang plug-ins through it.
2. Streaming recording, second half: asynchronous finalization (UI polls a
   finished-journal channel) and playback directly from disk for long takes.
3. Lossless recovery-save for projects already over budget.
4. Real-material transcription benchmarks (licensed audio + downloaded
   models), then the first user-facing feature on the roadmap
   (audio-clip right-click actions), now that the media/adoption path is
   file-backed.
