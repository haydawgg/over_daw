# Remediation pass 2 — 2026-12-11

> **Pass 3 (same day)** continues this work: recording commits adopt the
> finished journal by moving it, parked takes are disk-backed, the first
> two plug-in isolation milestones landed, and live GUI checks were run.
> See `REMEDIATION-2026-12-11-pass3.md`.

- **Base:** `main` @ `5e41ac6` (CI green on Linux/Windows/macOS). Working
  tree was clean; nothing committed by this pass.
- **Supersedes** the "open" rows of `REMEDIATION-2026-12-11.md` listed
  below; that file is otherwise still accurate.
- Nothing here was listened to, run on audio hardware, or exercised in the
  GUI. All results are from `cargo test` / `cargo clippy`.

## Implementation checklist

| # | Item | Status | Where / tests |
|---|---|---|---|
| A1 | Budget rejection left the engine holding rejected tracks; selection could point at rejected entities; generated renders orphaned | **Fixed** | `edit.rs`: rejection restores the project, does a full engine resync (`Sync::TRACKS`: removes tracks, unmounts plug-ins, rebuilds routing/sequence/audio), refreshes dirty state; `edit()` restores the pre-edit selection; frame guard extracted (`main.rs::guard_frame_edits`). `media.rs` no longer sends commands for a rejected edit; freeze/bounce and clip-process renders delete their files on rejection. Engine-backed tests (real headless `AudioEngine`, `mixer_track_ids()`): `rejected_track_duplication_…`, `rejected_note_insertion_and_clip_duplication_roll_back`, `rejected_widget_frame_edit_resyncs_the_engine`, `rejected_dense_midi_import_adds_nothing`, `rejected_audio_to_midi_import_keeps_project_engine_and_review` |
| A2 | Growth ops allocated before the budget check (`chop_notes` could ask for ~9e18 slices) | **Fixed** | `Project::compiled_note_events` / `note_events_fit`; overflow-safe preflight in `chop_notes`, `duplicate_track`, `import_midi` (project untouched when refused). Clip/time duplication and loop materialization are bounded by existing content and stay guarded by the funnel. `oversized_chop_is_refused_before_allocating`, `duplicate_track_and_midi_import_preflight_the_note_budget` |
| A2b | Lossless "recovery save" for already-over-budget projects | **Open (investigated)** | The loader rejects over-budget files; recorded takes can still exceed (kept with a warning). Allowing such saves needs a loader change (accept + warn, compile already bounded). Not changed here. |
| A3 | Recovery publication TOCTOU (`unique_destination` + `rename`) | **Fixed** | `file_io::move_file_unique` publishes with `hard_link` (atomic no-clobber), removes the source only after, syncs directories, falls back to `copy_file_unique` without hard links. Recovery always takes (creates) the journal lock, so two instances never publish the same take. `move_file_unique_never_overwrites_and_removes_the_source_last` (16-thread race), `concurrent_recovery_publishes_every_take_exactly_once` (4 recoverers) |
| A3b | WAV > 4 GiB | Documented | Repair caps the header at `u32::MAX` and never truncates audio past it; plain WAV stops at ~6.2 h stereo f32 @ 48 kHz. RF64 not added. |
| A4 | `abandon()` deleted staging under a running worker | **Fixed** | `retire_job`: detaches the folder, a reaper thread waits for the worker's channel to close, then deletes (late writes included). `abandoning_a_running_job_keeps_staging_until_the_worker_exits` |
| A4b | Partial imports via the engine entry point | **Fixed** | `apply_import_result_with_options` is all-or-nothing at `MAX_TRACKS`. `engine_import_entry_point_is_all_or_nothing_at_the_track_limit` |
| A5 | MIDI-Learn Touch behaved like Latch | **Fixed** | Origin read once per gesture from the mounted plug-in (track and master); controller sweeps count as "held" until the 300 ms MIDI-Learn gesture window lapses (`auto_write_control_held`). Writing into a *disabled* lane starts fresh and Touch returns to the static value. `controller_touch_returns_to_the_static_value_when_the_sweep_ends`, `controller_touch_over_an_existing_lane_returns_to_the_lane`, `touch_into_a_disabled_lane_returns_to_the_static_value` |
| B1 | Stage-based PDC (return→latent group flam; nested groups under-compensated) | **Fixed** | Live path model in `graph.rs` (`PathLatencies`, `path_latencies()`): per-node arrival/out time by topological walk over output buses and sends (track ids, engine-side slot resolution); one output-edge delay per node and one delay line per send edge, sends tapped before output compensation; stage maxima, `align_sends`, and return alignment removed. Automation timing (fader/sends at `out_time`, inserts at `arrival` + chain) and reported latency (`master`) derive from the same table. Offline engines size send lines on first use (`grow_inline`); live engines use the existing growth protocol. |
| B1 tests | | | Previously ignored `pdc_return_into_latent_group_aligns_with_the_dry_track` and `pdc_nested_latent_groups_align_with_a_parallel_track` now run and pass unchanged; new: `pdc_multiple_returns_on_different_paths_align` (pre+post sends, return→group, latent return), `pdc_is_independent_of_slot_order`, `pdc_live_engine_matches_offline_rendering` (growable engine + host growth = offline), `live_path_latencies_match_the_routing_plan_compiler` (independent implementations agree), `path_latency_computation_is_cheap_at_the_track_limit`. Golden fixtures: unchanged, **no re-bless**. `automation_is_read_at_the_latency_of_each_stage` gained the send its expectations assumed (values unchanged). |
| B1 open | Master-insert sidechain taps are still pre-compensation (trigger ahead of the compensated master sum by the source's alignment). Muted/soloed nodes still count toward latency (unchanged policy). **Pass 4 fixed the master tap alignment** (source output time → master arrival → each insert input); see `REMEDIATION-2026-12-11-pass4.md`. |
| C1 | Journal queue not byte-bounded; full queue re-copied the whole backlog; `Drop` did a blocking send + join | **Fixed** | Fixed 32 Ki-sample chunks × 32 in flight (≤ 4 MiB per take); only what can be queued is copied; written vs. durable (header-patched) counters; `Drop` never blocks — the writer owns the lock, finalizes and deletes itself. `slow_disk_backpressure_is_byte_bounded_and_loses_nothing`, `written_and_durable_counters_track_the_writer`, `dropping_a_journal_never_waits_for_a_stalled_writer` |
| C2 | Take audio resident in RAM (`AudioTake.samples`) | **Open** | Playback decodes whole clips into `AudioBufferCache`, so a disk-only take only moves the 1.38 GB/h cost to commit. Next steps (in order): parked `UnsavedTake`s become journal paths (re-read + `apply_record_offset` on retry); commit by moving the journal instead of rewriting; then disk-streamed playback. |
| D1 | Out-of-process CLAP hosting | **Not started** | Design + milestones in `DESIGN-plugin-isolation.md` (addendum). Deliberately not rushed. |
| D2 | Failed `start_processing` not visible | **Fixed** | Per-slot failed-start bitmask in `SharedTelemetry` (track + master racks), red notice on the device card. `plugin_failure_flags_are_per_track_and_role`, `failed_start_processing_drops_the_nodes_latency` (extended) |
| E1 | Transcription accuracy never measured | **Harness added** | `crates/daw-engine/tests/transcription_accuracy.rs`: synthetic ground truth, mir_eval-style matching (pitch + 50 ms onset). See measurements below. |
| E2 | DSP bass transcription fragmented notes, ~0.1–0.37 s early onsets, wrong semitones | **Fixed** | `transcribe.rs`: rise-derived onsets only re-articulate after a real decay (`onsets_from_rise`); low-register onsets refined from a 46 ms energy envelope (`refine_low_onsets`); low-band neighbour-peak suppression. Basic Pitch (ONNX) decoding path unchanged. |

## Measurements (debug build unless noted)

Transcription harness, default (non-ONNX) build, synthetic material only:

| Case | P | R | F1 | Onset err | Note |
|---|---|---|---|---|---|
| Bass line (before E2) | 0.16 | 1.00 | 0.28 | 16.6 ms | ~6 notes per real note |
| Bass line (after) | 1.00 | 1.00 | 1.00 | 5.4 ms | |
| Lead line | 1.00 | 1.00 | 1.00 | 9.6 ms | velocity r = 0.91 |
| Piano triads | 0.69 | 1.00 | 0.82 | 8.2 ms | |
| Drums (kick/snare/hat) | 0.73 | 0.96 | 0.83 | 3.5 ms | snare recall 0.75; tempo 119.8 BPM (truth 120) |

Synthetic tones are far easier than recordings. Guitar, vocals, rock,
electronic, orchestral and live-drum accuracy, MuScriptor vs 6-stem, peak
memory and ONNX model timing were **not** measured (no licensed material or
model downloads in this pass).

Path-latency computation at 64 tracks / 8 returns / 8 nested groups:
55 µs per call in a debug build, **4.8 µs** optimized (`--config
profile.dev.opt-level=3`); a 128-frame block at 48 kHz is 2,670 µs.

## Remaining ignored tests

The two ONNX model smoke tests in `daw-engine` (they download models).

## Needs manual / hardware validation

- PDC by ear and on a real device: return→latent group, nested latent
  groups, sends while changing plug-in latency during playback.
- Device-card failed-start warning with a plug-in that actually refuses
  `start_processing`.
- Hardware-controller Touch with a real MIDI controller.
- Audio-to-MIDI panel close/project switch during a real ONNX run.
- Recording a long take on a slow/full disk.
