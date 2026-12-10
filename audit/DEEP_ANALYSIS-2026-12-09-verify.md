# OverDAW Deep Analysis — 2026-12-09 (verification pass)

- **Mode / scope:** `verify` — every open item in `audit/AUDIT_FINDINGS.md`, plus a diff audit of
  the fixes in `b35db17` and `9f4632e` and a re-check of the consolidated P0–P3 list in
  `git show b35db17:audit/AUDIT_FINDINGS.md`.
- **Tree:** `9f4632e` “Tier 2: CLAP plug-in tails, export auto-tail, decoded-cache LRU budget”.
  No source changes are uncommitted; only the untracked `diffs/` snapshot artifacts.
- **Commands run:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D
  warnings`, `cargo test --workspace` and `cargo check -p overdaw-clap` all exit 0.
  Test counts: daw-core 112, daw-engine 176 (1 ignored), daw-plugins 35, daw-ui 155 — **478
  passed, 1 ignored**.
- **Metrics:** `scripts/metrics.ps1` was attempted, but it is Windows-path-specific and fails on
  Linux (`Cannot bind argument to parameter 'Path' because it is null`). Test counts below are
  from Cargo.

## Executive summary

The current `AUDIT_FINDINGS.md` is substantially accurate. Every prior P0/P1/P2 except the two
listed “Still open” items has a current code fix and, for almost all of them, a regression test;
the build gate is green. The genuinely remaining user-facing risks are:

1. **P1 — third-party CLAP plug-ins still run in-process.** A crashing or hanging plug-in takes
   down or wedges the app. This is a real user-facing crash/data-loss risk, deliberately deferred.
2. **P2 — freeze/bounce truncates plug-in tails.** `track_render.rs` uses the default 1.5 s export
   tail and does not enable the new plug-in-tail option, so a long delay/reverb tail is cut off
   when a track is frozen or bounced. This is not in `AUDIT_FINDINGS.md`; verified with a probe.
3. **P2 — the installer still installs older release assets without a digest.** Genuine
   supply-chain risk, not an in-app functional bug; it cannot be fixed without the release files.

The audit’s other “Still open” caveat (in-process CLAP) is the only P1. I found no regressions in
the fixes that the report marks resolved. A few P3 residuals remain below; they are real but
low-frequency or polish-level.

## Findings

### P1 — Third-party CLAP plug-ins run in-process

- **Where:** `crates/daw-engine/src/clap_host.rs:794` (`load_from_path`), `:1450` (`activate`),
  `:1990` (`process_block` calls the plug-in’s `process`); `crates/daw-ui/src/clap_sync.rs:487`
  mounts/loads on the UI path; `crates/daw-ui/src/clap_ui.rs` owns the plug-in window.
- **Confidence:** Verified (source read). Unchanged from the prior report.
- **Reachable path:** Insert or open any third-party CLAP plug-in. Load/activate/state/GUI run on
  the main thread; `process()` runs on the audio callback. A bundle that passes scanning but
  crashes or hangs in any of those calls kills or freezes the DAW and can lose unsaved work.
- **Impact:** One bad plug-in can take down the whole application. Scanning and export already
  run in a worker subprocess; live hosting does not.
- **Fix direction:** Out-of-process live hosting is the durable fix. Interim: probe/blacklist a
  bundle in a subprocess before the first in-process mount; wrap GUI/state calls with a timeout and
  make the audio thread fail the node closed rather than unwinding through it. Verify with a
  deliberately crashing and a deliberately hanging test bundle.

### P2 — Freeze and bounce truncate plug-in tails

- **Where:** `crates/daw-ui/src/track_render.rs:115-122` builds the render `ExportConfig` with
  `..ExportConfig::default()`. `crates/daw-engine/src/export.rs:187` sets the default
  `tail_secs: 1.5`, and `:191` sets `auto_plugin_tail: false`. The auto-tail branch is only in
  `export.rs:691-695`; `render_track` never enables it. The frozen clip’s length is the render
  duration (`track_render.rs:193-197`), so the missing tail is permanent.
- **Confidence:** Verified by probe. With an 8 s song and a 100 %-wet built-in delay on the
  rendered track, the freeze/bounce configuration wrote 9.5 s and cut the remaining decay; the
  same render with `auto_plugin_tail: true` wrote 10.625 s and retained audible tail beyond 9.5 s.
- **Reachable path:** Freeze or Bounce a track whose insert chain contains a delay, reverb, or
  another long-tailed plug-in. Play the frozen/bounced track past the old song end: the tail is
  gone. The export dialog’s “Extend for CLAP tails” option does not affect freeze/bounce, so there
  is no workaround in the track-render path.
- **Impact:** Freeze/bounce is not sonically identical to the live track; long reverb/delay tails
  end abruptly. A 1.5 s default is enough for short ambience but not for a long tail.
- **Fix direction:** Set `auto_plugin_tail: true` for track renders, or derive `tail_secs` from the
  longest active plug-in tail (capped at 30 s) in `track_render.rs`; then add a freeze/bounce test
  with a long-tail delay that asserts the frozen clip includes audible tail. Confirm whether a
  30 s maximum is acceptable for freeze file size; otherwise expose the value.

### P2 — Installer still installs older release assets without a digest

- **Where:** `scripts/install-free-clap-plugins.ps1:67-70` — when `$asset.Digest` is absent,
  `Assert-Digest` writes a warning and returns; the archive or EXE is then executed
  (`:91`, `:118`).
- **Confidence:** Verified (source read). The current report lists this as open.
- **Reachable path:** Run the installer for a plug-in whose GitHub release predates asset digests.
  The user sees a warning, and an unverified binary is installed/run.
- **Impact:** Supply-chain compromise of the installer’s download path. This is real but is a
  security/trust issue, not an in-app DAW behaviour; if the goal is strictly “user-facing DAW
  bugs”, it belongs in the install/security bucket, not the audio-bug list.
- **Fix direction:** Pin per-release SHA-256 values in `plugins/free-clap-plugins.json` for the
  assets that lack GitHub digests; refuse to install when a pinned hash is absent or mismatched.
  This requires the actual release files, so it is a network-access task.

### P3 — Stem-set commit can leave a partial or missing set

- **Where:** `crates/daw-ui/src/plugin_worker.rs:394-413`. Each destination is removed before its
  staged file is renamed. A failure after the remove (rename, permissions, AV lock) loses the old
  destination; earlier stems in the same set are already replaced, and `cleanup_staged` only
  deletes the remaining temp files. The preflight at `:271-293` prevents the common failures but
  not a mid-commit failure.
- **Confidence:** Verified (source read). Not reproduced by fault injection.
- **Reachable path:** Export a stem set with overwrite consent; make one destination unremovable
  or one rename fail after at least one earlier stem has committed.
- **Impact:** A failed export can leave a mixed old/new stem set or a missing stem, while the
  dialog reports an error. The project itself is unaffected.
- **Fix direction:** Rename destinations to backups first, rename all staged files, then delete
  backups; on any failure restore the backups and keep all staged files. Add a test that injects a
  rename failure after the first commit and asserts the previous set is intact.

### P3 — A failed CLAP `start_processing` keeps its latency while passing dry audio

- **Where:** `crates/daw-engine/src/clap_host.rs:1579-1585` (`latency()` ignores `start_failed`);
  `:1978-1984` latches `start_failed`; `:2025-2030` passes the dry input through for effects.
- **Confidence:** Verified (source read). No test covers a plug-in whose `start_processing` fails.
- **Reachable path:** A plug-in activates and reports latency but its `start_processing` returns an
  error on the first audio block. The node keeps `latency_samples`, so the graph’s PDC delays the
  other tracks; this track is dry and early by that latency. The node remains silent/dry until
  remounted; no status is shown.
- **Impact:** Audible timing/phase error and a silently failed plug-in for the rest of the session.
- **Fix direction:** Set `latency()` to 0 once `start_failed`, report a device/plugin status, and
  retry or replace the node on the next mount instead of latching forever. Add a test plug-in whose
  `start_processing` fails and assert the track remains aligned (dry at latency 0) and the graph
  can recover.

### P3 — `AtomicFile::commit` does not fsync the parent directory

- **Where:** `crates/daw-core/src/file_io.rs:29-37` — the staged file is `sync_all`ed, then
  persisted; the directory entry is not synced.
- **Confidence:** Verified (source read).
- **Reachable path:** Save a project, then lose power/crash immediately after the rename. On some
  filesystems the rename may not be durable even though the app reported “Saved”.
- **Impact:** Rare but real project-file loss/revert after a crash. This is data safety, not a
  normal-operation bug.
- **Fix direction:** On Unix, open the parent directory and `sync_all` it after `persist`; on
  Windows use the equivalent directory flush where supported. Test the helper with an injectable
  sync hook, or document the platform guarantee.

### P3 — Installer deletes the working plug-in before copying the new one

- **Where:** `scripts/install-free-clap-plugins.ps1:101-102` — `Remove-Item` the existing
  destination, then `Copy-Item`. A failed copy leaves no working install.
- **Confidence:** Verified (source read).
- **Reachable path:** Install into a target where the existing file can be removed but the new copy
  fails (permissions change, disk full, AV lock). The old plug-in is already gone.
- **Impact:** A failed update destroys a previously working plug-in installation.
- **Fix direction:** Copy to a sibling staging path, then swap/rename; keep the old path as a
  backup until the copy succeeds.

### P3 — Stepped sliders ignore Shift fine-step

- **Where:** `crates/daw-ui/src/theme.rs:2164-2184` — `unit` is 0.2 with Shift, but for a stepped
  slider the applied movement is `steps.signum() * step`, discarding the 0.2 magnitude.
- **Confidence:** Verified (source read).
- **Reachable path:** Focus a stepped slider and press Shift+Arrow. It moves one full step, the
  same as an unmodified arrow.
- **Impact:** A UI shortcut does not do what it advertises; minor polish.
- **Fix direction:** Either apply the fractional unit to the step for stepped sliders or make
  Shift a documented no-op on stepped values.

### P3 — Auto-tail ignores built-in instrument tails

- **Where:** `crates/daw-plugins/src/framework.rs:221-223` gives `Kernel::tail_frames` a default of
  0; the Sampler/FmKeys/Drums kernels do not override it. `export.rs:688-695` therefore adds no
  tail for a long one-shot sample or a long instrument release.
- **Confidence:** Verified (source read); the effect is obvious from the default, but not probed.
- **Reachable path:** Enable “Extend for CLAP tails” and export a project whose last event is a
  long one-shot sampler note or a long instrument release. The sample is cut at the song end plus
  the configured/auto-tail from effect plug-ins.
- **Impact:** The opt-in auto-tail feature does not cover the built-in instruments, which can be
  the very source of a long tail.
- **Fix direction:** Implement `tail_frames` for Sampler (remaining sample frames for one-shots /
  loop release) and the instrument kernels (ADSR release and any effect tail), or label the option
  “effect plug-in tails” and document the limitation.

## Prior audit re-verification

Statuses are for the consolidated `b35db17:audit/AUDIT_FINDINGS.md` list, re-checked against
`9f4632e`. A “Done” line names the witness; the full test list is in the appendix.

| Prior item | Status | Current evidence |
| --- | --- | --- |
| P0-1 Save Take As overwrites project media | **Done** | `recording.rs:1457-1470` calls `check_destination`; `save_take_as_refuses_project_media_and_keeps_take_parked`. |
| P0-2 Unbounded loop preparation on open | **Done** | `model.rs:2777-2880`; `extreme_loop_project_is_rejected_and_valid_loop_compiles`. |
| P1-1 looped audio move/tempo truncation | **Done** | `looped_audio_move_preserves_length_and_repetitions`, `audio_duration_stays_fixed_across_tempo_edits_and_moves`. |
| P1-2 split/section/comp/trim/join loop semantics | **Done** | `section_insert_preserves_looped_midi_repetitions`, `split_looped_audio_offsets_by_cycle_modulo_and_unloops`, `split_looped_midi_materializes_repeats_in_both_halves`, `trim_looped_audio_start_slices_partial_then_loop`. |
| P1-3 warp endpoints / take markers | **Done** | `warped_split_offset_follows_the_warp_curve`, `audio_take_switch_clears_or_shifts_warp_markers`, `warp_markers_rebase_on_move_split_and_delete`. |
| P1-4 return-track stems | **Done** | `return_stem_covers_zero_fader_pre_fader_and_group_feeders`, `return_stem_export_is_wet_only_and_audible`, `return_stem_does_not_leak_group_dry_mix`. |
| P1-5 Note-FX voice identity | **Done** | `chord_tones_get_distinct_ids_and_sound_as_separate_voices`, `identical_note_fx_config_does_not_release_held_arp`; `note_fx.rs:559-572` releases each step. |
| P1-6 Arpeggiator catch-up offs | **Done** | `arp_catchup_releases_every_step`; `note_fx.rs:563-572` unconditionally releases the previous step. |
| P1-7 Guard Save dirty/history | **Done** | `guard_save_commits_the_active_take_before_replacing_the_project`, `guard_save_without_path_keeps_take_dirty_and_undoable`. |
| P1-8 Recording to Group/Return | **Done** | `recording_target_refuses_frozen_return_and_group_arming`, `recording_target_rejects_group_and_return_tracks`. |
| P1-9 CLAP parameter edits vs unrelated Undo | **Done** | `snapshot_clap_states_into_project` (`clap_sync.rs:309`) writes post-gesture state; `device_param_edit_keeps_lane_read_while_touch_writing`. |
| P1-10 Section edits leave tempo/frozen stale | **Done** | `frozen_clip_shifts_with_section_ops_and_unfreezes_on_straddle`; section ops now re-sync (`main.rs` sync paths). |
| P1-11 MIDI loop export/time transforms | **Done** | `midi_export_tiles_looped_clips`, `half_speed_looped_note_compiles_at_scaled_length`. |
| P1-12 Sidechain/EnvFollower timing | **Done** | `sidechain_trigger_ignores_unrelated_latent_track`, `latent_return_effects_stay_in_time_with_the_dry_tracks`, `group_sidechaining_from_later_group_ducks`. |
| P1-13 Hardware panic leaves sustain latched | **Done** | `arp_voices_release_cleanly_on_all_notes_off`; graph now broadcasts CC64-up and clears instrument/live damper. |
| P1-14 In-process third-party CLAP | **Still open** | `clap_host.rs:794/1450/1990`; see P1 above. |
| P2-1 Master Mono/soft clip in stems | **Done** | `master_mono_does_not_fold_track_stems`, `master_limiter_bounds_full_mix_peak_and_stems_bypass_it`. |
| P2-2 Per-stem normalization | **Done** | `plugin_worker.rs:318-324` clears normalization for stem configs. |
| P2-3 CLAP structural undo/master removal | **Done** | `main.rs:2809-2869` snapshots before deferred remove/bypass/add; `apply_fx_remove`/`apply_fx_drop` capture before mutation. |
| P2-4 Touch/Latch bookkeeping | **Done** | `touch_uses_pre_widget_snapshot_for_return_ramp`, `touch_finish_does_not_double_record_with_slider_gesture`, `latch_keeps_writing_after_release_until_stop`. |
| P2-5 Batch automation drain | **Done** | `automation_batch_to_incompatible_plugin_keeps_source_param_points`, `automation_batch_at_lane_capacity_keeps_source_param_points`. |
| P2-6 Loop recording wraps/offsets | **Done** | `loop_stop_after_wrap_selects_last_nonempty_pass`, `sparse_loop_recording_keeps_pass_indices_across_silent_wrap`, `audio_loop_take_offsets_follow_record_latency`. |
| P2-7 Comp/take data | **Done** | `audio_comp_preserves_slipped_active_take_on_untouched_half`, `comp_midi_active_take_is_noop_and_pieces_have_unique_ids`, `split_copies_takes_to_both_halves_for_comping`. |
| P2-8 Param-lane indices | **Done** | `AutoParam::Plugin { slot, param_id }` stable key (`timeline.rs:65`); `plugin_lane_key_stays_stable_after_earlier_lane_removal`. |
| P2-9 Mixer frozen rack | **Done** | `mixer.rs:484-547` disables/hides bypass/remove/drag when frozen; `frozen_track_insert_bypass_clicks_do_nothing`. |
| P2-10 Escape with context menu open | **Done** | `keyboard_input.rs:72-112` uses `ctx.any_popup_open()` / `popup_open_last_frame`; recording test. |
| P2-11 Sampler caps/one-shot/slices | **Done** | `load_extra_clamps_slice_ends_to_loaded_frames`, `one_shot_released_during_attack_still_reaches_full_peak`, `toggling_one_shot_mid_note_does_not_block_release_and_choke_stops_one_shot`; `audio_clip_editor` truncates to 92 triggers. |
| P2-12 CC64-down only armed | **Done** | `graph.rs:2506-2530` broadcasts pedal-down to armed + held-live tracks; `hardware_midi_note_tracks_originating_armed_track_on_note_off`. |
| P2-13 Load Sample undo | **Done** | Empty `ODX1` is always emitted (`framework.rs:530-545`); `sampler_preset_carries_empty_sample_payload`. |
| P2-14 Instrument replacement modulator slots | **Done** | `track_inspector.rs:489-490` / `command_palette.rs:341-342` remap slot 0. |
| P2-15 Frozen take-lane swipe | **Done** | `timeline.rs:2652` wraps take lanes in `if !frozen`; mixer frozen test. |
| P2-16 Stem cancellation/preflight | **Done with residual** | `plugin_worker.rs:271-413` stages all stems and preflights all destinations; the commit is not fully atomic — see P3 above. |
| P2-17 Preview decode race | **Done** | `media.rs:236-250` matches completion by pending path; `sample_browser` clears only the matching request. |
| P2-18 SMF meter/channel identity | **Done** | `format0_two_channels_split_and_time_signature_parsed`, `midi_import_keeps_tempo_when_project_has_audio_but_no_notes`, `midi_round_trip_preserves_sustain_mod_and_pitch_bend`. |
| P2-19 Devices tab re-hashes sampler blob | **Done** | `device_chain.rs:23-37` caches by `Weak<[u8]>` identity; no per-frame byte hash. |
| P2-20 CI missing backends/macOS | **Done** | `.github/workflows/ci.yml` now runs macOS, JACK/PipeWire, ASIO and CLAP-symbol checks. |
| Current report “This pass” input/loop/tempo/freeze/clamp/mono/ports/tail items | **Done except freeze tail** | `input_overflow_is_padded_with_silence_to_keep_the_take_aligned`, `loop_and_tempo_stay_locked_while_a_take_records`, `frozen` tempo test, `huge_or_non_finite_input_cannot_poison_builtin_effects`, `mono_main_input_hears_both_channels`, `port_map_honours_the_main_flag`, `auto_plugin_tail_extends_export_with_delay_echoes`; freeze/bounce does not use auto-tail (P2 above). |

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | **At risk** | Callback paths look allocation-free and tested, but third-party CLAP `process` is in-process (P1). |
| Timing & tempo | **Healthy** | Loop/warp/tempo tests cover move, split, trim, section ops and frozen tempo. |
| CLAP & built-in plugins / PDC | **At risk** | Tail support works on export, but live hosting is in-process and `start_failed` keeps latency. |
| Recording, export & file safety | **Mostly healthy** | Takes/guards/atomic writes tested; freeze tail, stem commit and parent fsync remain. |
| Persistence & formats | **Healthy** | JSON/round-trip/SMF/recovery tests; state blobs and legacy fallbacks present. |
| DSP correctness | **Healthy** | Input/output clamps, reverb/delay DC/feedback tests, sampler edge tests. |
| UI focus, shortcuts & DPI | **Healthy** | Escape/menu ownership, frozen rack and take-lane guards; stepped-slider Shift is P3. |
| Undo / clipboard / automation | **Healthy** | Touch/Latch, batch moves, CLAP state and stable lane keys covered. |
| Perf & scalability | **Improved** | LRU byte budget and no per-frame blob hash; project media remains pinned by design. |
| Tests & CI | **Healthy** | 478 passed / 1 ignored; macOS and optional backends now in CI. |

## Recommended sequence

1. **Freeze/bounce tail (P2):** small, user-facing, and directly enabled by the new auto-tail
   plumbing. Use `auto_plugin_tail` or a computed `tail_secs` in `track_render.rs`, then add the
   long-delay freeze/bounce test.
2. **Installer checksum pin (P2):** needs network; generate/record the missing per-release hashes
   in `plugins/free-clap-plugins.json`, then make a missing digest a hard failure.
3. **Data-safety P3s:** stem-set rollback, parent-directory fsync, installer stage/swap. These are
   low-frequency but cheap to harden.
4. **CLAP failure handling (P3):** `start_failed` latency/status/recovery; then the built-in
   instrument tail reporting for auto-tail.
5. **Out-of-process CLAP (P1):** the largest change; sequence it as a separate epic. Do not let it
   block the small fixes above.
6. **UI polish:** stepped-slider Shift semantics.

## Not checked

- Manual DAW/listening pass (tails, freeze, PDC, CLAP GUI, recording).
- Audio-device hot-plug/fallback, 125–150 % DPI and native CLAP window focus.
- Feature builds (`asio`, `jack`, `pipewire`, `realtime*`) and Windows/macOS; only
  `cargo check -p overdaw-clap` was run.
- Fuzzing of project JSON/SMF/audio decode.
- Fault injection for the stem commit, parent fsync, installer copy and `start_processing` failure;
  those P3s are source-verified, not reproduced.
- `scripts/metrics.ps1` (Linux path failure noted above).

## Appendix — evidence

- `cargo test --workspace`: daw-core 112, daw-engine 176 (1 ignored), daw-plugins 35, daw-ui 155;
  all pass. `cargo fmt`, `cargo clippy -D warnings`, `cargo check -p overdaw-clap` exit 0.
- Freeze-tail probe (external `/tmp` crate, no repo changes):
  - 8 s song, 100 %-wet built-in delay, `ExportConfig::default()` freeze/bounce settings:
    `frames=76000` (9.5 s), peak after 9.5 s = 0.
  - Same render with `auto_plugin_tail: true`: `frames=85000` (10.625 s), audible tail after 9.5 s
    (peak 0.0041).
  - A 0-s tail configuration showed the same cut at 8.0 s.
- Current `AUDIT_FINDINGS.md` “Still open” P1/P2 are the only items in its open section that
  survive re-checking; the remaining P3s above are additions, not contradictions of its
  “Resolved” section.
