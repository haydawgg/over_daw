# Remediation pass — 2026-12-11

> Pass 2 (`REMEDIATION-2026-12-11-pass2.md`) fixed B1 (PDC), A6's queue bounds, the
> MIDI-Learn Touch gap and the budget-rejection engine sync; read it for current status.

- **Base:** `main` @ `49ff410` (fast-forwarded from `7746d1c`; the review
  brief was written against `e584c53`). Working tree was clean.
- **Gate after the pass:** `cargo fmt --all -- --check` ✔,
  `cargo clippy --workspace --all-targets -- -D warnings` ✔,
  `cargo test --workspace` ✔ (808 passed, 4 ignored; baseline was 761
  passed, 2 ignored), `cargo clippy -p daw-engine --features onnx
  --all-targets -- -D warnings` ✔, `cargo check -p daw-ui --features onnx` ✔,
  `cargo check -p overdaw-clap` ✔. JACK/PipeWire/ASIO backends not built
  locally (Windows host; CI covers them).
- Nothing was listened to, run on audio hardware, or exercised in the GUI.

Status key: **Fixed** (code + regression test), **Already fixed** (landed
before this pass, verified in source), **Confirmed/open** (verified, not
fixed here), **Not a defect** (claim did not hold).

## Phase A — data integrity

| # | Finding | Where | Status | Sev | Fix | Tests |
|---|---|---|---|---|---|---|
| A1 | Active MIDI take went through duplicate-ID repair → every take clip reported corrupt / dirty on open | `model.rs::sanitized_with_report` | Fixed | P1 | Clamp `active_take` first; skip the active take in repair (it is overwritten from the clip) | `takes.rs`: `valid_midi_takes_load_without_repair_notes`, `json_round_trip_of_take_clip_reports_nothing`, `out_of_range_active_take_is_clamped_before_repair`, `genuinely_duplicated_inactive_take_ids_are_still_repaired` |
| A2 | Audio-to-MIDI stems / sampled kits written to the OS model cache and referenced by projects; stems written even for MIDI-only imports | `worker.rs`, `drum_kit.rs`, UI `audio_to_midi.rs` | Fixed | P1 | Per-job `TempDir` staging (`PipelineConfig::audio_staging_dir`, `None` = no WAVs); `adopt_import_media` copies only selected stems/kit pads via `file_io::copy_file_unique` (staged, synced, no-clobber) into `<recordings dir>/Audio to MIDI`, remaps sample refs, rolls back copies on failure; staging deleted on commit/cancel/error; new "Offer stem audio & sampled drum kit" option | engine `import_media_is_adopted_into_the_project_and_survives_cache_loss`, `midi_only_import_needs_no_media_and_failed_adoption_leaves_nothing`; UI `panel_import_lands_tracks_and_one_undo_step` (extended), `cancelled_or_failed_jobs_delete_their_staged_stems`; core `copy_file_unique_numbers_collisions_and_never_overwrites` |
| A3 | Edits could push a project past the save/load budgets → unsaveable | `model.rs::validate_loop_budgets` vs all mutations | Fixed | P1 | Enforced once in the edit funnel (`DawApp::commit_edit` + frame widget commit): an edit that turns a saveable project unsaveable is rolled back whole with an explanation; recorded takes are kept with a warning (never discarded); edits on an already-over-budget project are allowed so material can be removed. Core helper `Project::edit_budget_error` | `edit.rs`: `edit_that_would_make_the_project_unsaveable_is_rolled_back_whole`, `recorded_takes_are_kept_even_past_the_budget_with_a_warning` |
| A4 | Looped warp markers only projected from cycle 0 → lost when slicing later cycles | `model.rs::rebase_warp_markers` | Fixed | P2 | Project every intersecting cycle; keep markers strictly increasing across cycle boundaries; respect partial last cycle | `splitting_a_looped_warped_clip_keeps_pins_in_every_cycle`, `looped_rebase_handles_boundaries_and_partial_last_cycle`, `comping_a_later_cycle_of_a_looped_warped_clip_keeps_its_pin` |
| A5a | WAV header patched periodically; 30 s grace; 0-frame header deleted | `recording_journal.rs` | Already fixed in `49ff410` (per-append patch, OS-lock liveness, header repair) | — | — | existing |
| A5b | Repair read the whole file, assumed 8-byte frames, did not trim torn frames or sync, and deleted files it could not read | `recording_journal.rs` | Fixed | P1 | `repair_wav_header_from_file_len`: RIFF chunk walk reading headers only, `fmt ` `block_align`, skips `fact`/others, trims partial frame, rewrites sizes, `sync_all`; I/O/format errors leave the file alone | `crash_right_after_recording_starts_is_recovered_not_deleted`, `repair_handles_extra_chunks_and_partial_frames`, `unreadable_journals_are_left_alone_and_empty_ones_removed` |
| A5c | Recovered takes renamed over existing files (POSIX rename overwrites) | `recover_orphans` | Fixed | P2 | `file_io::unique_destination` + parent-dir sync | `recovered_takes_never_overwrite_each_other` |
| A5d | WAV created before the liveness lock → another instance could treat it as debris | `TakeJournal::start` | Fixed | P2 | Lock first, then create; clean up both on failure | covered by recovery tests |
| A6 | Unbounded writer queue; `sent` advanced on failed sends; writer death silent; only the first take's error surfaced | `TakeJournal::sync`, `recording.rs` | Fixed | P2 | `sync_channel(32)` + `try_send`; full queue defers (never drops); disconnect reported once; every take's error surfaced as "no longer crash-protected" | `full_writer_queue_defers_audio_instead_of_dropping_it`, `writer_failure_is_reported_through_the_take` |
| A7 | Recording data resident in RAM | `AudioTake.samples` | Confirmed/open | P2 | Plan 7.1 step 2 (writer owns the take, UI keeps peaks, parked takes as paths) — see `DESIGN-streaming-io.md` | — |

## Phase B — engine reliability

| # | Finding | Status | Notes / tests |
|---|---|---|---|
| B1 | Stage-based PDC wrong for return→latent group and nested latent groups | **Confirmed by rendered audio**, open | Impulse lands at frames 293 and 330 (37-frame flam); nested groups report 37 instead of 74. Root cause: sends tap after the stage-wide compensation, so no stage retune can fix it; needs per-edge send delays tapped before output compensation (Plan 5.1 phases 2–3, `routing_plan.rs` compiler already exists, keyed by track id). Acceptance tests checked in as `#[ignore]`: `pdc_return_into_latent_group_aligns_with_the_dry_track`, `pdc_nested_latent_groups_align_with_a_parallel_track`; harness control `pdc_flat_latent_group_aligns_with_a_dry_track` runs. |
| B2 | Freeze/bounce cut tails at 1.5 s | Already fixed in `49ff410`; regression test added | `track_render_config` extracted; rendered test `freeze_render_keeps_plugin_tails_past_the_fixed_tail` (delay echoes past the old cut-off) |
| B3 | Failed `start_processing` kept its latency | Fixed | `latency()` returns 0 when start failed; `processing_failed()` accessor. `failed_start_processing_drops_the_nodes_latency`. Device-card surfacing still open (needs telemetry plumbing). |
| B4 | `trim_audio_clip_start`: seam fade-out on prepended piece; end drifted when loop budget clamped | Fixed | `partial_left_extension_of_a_looped_clip_has_no_seam_fade_out`, `whole_cycle_left_extension_clamped_by_loop_budget_keeps_the_end` |
| B5 | `duplicate_time` copy inherited the section's *end* tempo → fixed-tempo audio/MIDI copies drift | Fixed | Tempo point at copy start; `duplicating_a_tempo_changing_section_keeps_fixed_tempo_audio_timing` |
| B6 | `join_clips` ignored frozen tracks | Fixed | `join_clips_refuses_frozen_tracks` |
| B7 | `AtomicFile::commit` did not sync the parent directory | Fixed | `file_io::sync_parent_dir` (POSIX; no-op on Windows) |
| B8 | Recovery snapshot thread-spawn failure never retried | Fixed | `last_written` reset on spawn error (not unit-testable without fault injection) |

## Phase C — feature correctness

| # | Finding | Status | Notes / tests |
|---|---|---|---|
| C1 | Touch on a static plug-in param behaved like Latch | Fixed | Pre-gesture origin captured at the drag sites; anchor before the gesture for previously empty lanes; configurable Touch return (`touch_return_ms`, default 0 = previous behavior); last held point no longer thinned into an early ramp. `touch_on_a_static_plugin_parameter_returns_to_its_original_value`, `touch_return_time_glides_back_over_the_configured_span`, `stale_origin_is_not_applied_to_a_different_write`. MIDI-Learn-driven Touch still falls back to the last value (origin unknown there). |
| C2 | CLAP auto-match assigned any lone instrument (baseline score 1, substring "ep"/"fm") | Fixed | `MIN_MATCH_SCORE`, whole-word short tokens, explicit GM/built-in fallback. `an_unrelated_lone_instrument_is_not_auto_assigned` |
| C3 | GM SoundFonts as project dependencies | Collect/relink/relativize already handled (`sample_refs` GM support, `7535ca2`); missing `.sf2` was never reported → Fixed | Reported like a missing sample: export refuses without "allow missing media", live mount warns. `missing_gm_soundfont_is_reported_not_silently_rendered` |
| C4 | MuScriptor token budget exhaustion indistinguishable from EOS | Fixed | `generate_until_eos` returns EOS flag; truncated chunks surface a timestamped warning in progress + review. `generation_reports_whether_eos_was_reached`, `budget_warning_names_the_affected_span`. Dense-arrangement accuracy not measured (no models/ground truth run). |
| C5 | Audio-to-MIDI partial import at `MAX_TRACKS` | Fixed | `import_track_count` checked before applying; refused whole with an explanation, review kept. `import_larger_than_the_free_track_slots_is_refused_whole` |
| C6 | MuScriptor-only / ONNX-only settings | Already handled (engine-conditional sliders; ONNX-less builds label the engine as unavailable) | — |
| C7 | Separator/transcriber labels | Already shown in the completion status; MuScriptor warnings now added | — |
| C8 | YouTube duration probe not cancellable / unbounded | Fixed | `run_probe`: polled, killed on cancel, 30 s wall-clock cap, stdout via temp file. Three process-level tests |
| C9 | Quantize "Gentle" was a hidden per-instrument sentinel at 0.5 | Fixed | `ImportOptions::quantize_per_instrument`; 0.5 is now a real uniform 50 %; explicit menu entry. `per_instrument_quantize_is_an_explicit_option_not_a_magic_strength` |

## Phase D — smaller correctness

| # | Finding | Status | Tests |
|---|---|---|---|
| D1 | `ensure_valid_next_id` ignored plug-in uids | Fixed | `next_id_never_reuses_an_existing_plugin_uid` |
| D2 | Group-only project accepted; minimum instrument track; `MAX_TRACKS` on insert | Fixed | `group_only_project_gains_an_instrument_track`, `excess_buses_are_demoted_without_adding_a_track` |
| D3 | `MAX_RETURNS` / `MAX_GROUPS` | Already enforced | — |
| D4 | Discarded lanes poisoned `seen` | Fixed (track + master param lanes; sends/mappings had no other discard criterion) | `invalid_duplicate_param_lane_does_not_shadow_a_valid_one` |
| D5 | Non power-of-two meter denominators | Fixed (fallback 4 + repair note) | `unsupported_time_signature_denominator_falls_back_to_quarters` |
| D6 | Analyzer track-switch ordering / torn reads | Fixed | Seqlock-published switch, monotonic cursor, claim cursor for lap detection; `analyzer_reader_rejects_a_window_the_writer_is_lapping`, `analyzer_concurrent_reads_never_mix_tracks` |
| D7 | Loudness biquad denormals | Fixed | `biquad_state_never_goes_subnormal_after_silence` |
| D8 | `canonical_tempo_iters` quadratic for tempo-changing loops | Fixed (not profiled: the O(N²) scan over up to 4,096 cycles is algorithmic) | `canonical_iterations_map_each_repeat_to_its_first_occurrence` |
| D9 | Shift on stepped sliders moved a whole step regardless | Fixed | `stepped_slider_nudges_respect_shift_and_press_count` |
| D10 | Installer deleted the working plug-in before copying | Fixed (stage → swap → restore on failure) | PowerShell parse-checked only; not executed |
| D11 | ONNX build never compiled in CI (and had an `unused_mut` that `-D warnings` would reject) | Fixed | CI step: `clippy -p daw-engine --features onnx -D warnings` + `check -p daw-ui --features onnx`; no models downloaded |

## Phase E — architecture (not implemented here)

- **Routing plan (5.1):** see B1. Next step is phases 2–3 of
  `DESIGN-routing-plan.md` with the two ignored tests as acceptance.
- **Streaming recording (7.1 step 2):** see A7 and `DESIGN-streaming-io.md`.
- **Out-of-process plug-ins (7.4 phase B):** design extended in
  `DESIGN-plugin-isolation.md` ("Addendum 2026-12-11").

## Needs manual / hardware validation

- Touch return glide on real plug-in parameters while playing.
- Audio-to-MIDI import end to end with the ONNX build (stem staging, kit
  adoption next to a saved project, cleanup of the temp folder).
- Crash-kill during a real recording and relaunch (process death was
  simulated by writing a torn journal, not by killing the app).
- Installer stage/swap with a plug-in held open by a running host.
- Listening: no change to the stage PDC was made, so the 37-frame flam on
  return→latent-group paths is still audible.
