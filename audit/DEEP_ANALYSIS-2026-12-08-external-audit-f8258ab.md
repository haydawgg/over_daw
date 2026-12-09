> Provenance: user-supplied audit report, added verbatim 2026-12-08 alongside the
> 10-subagent audit in this directory. It is grounded in source snapshot `f8258ab`,
> which differs from this checkout (`9dbdb8e`); several files it cites do not exist
> in this tree. Included as supplied — not re-verified or reconciled against local code.

OverDAW is a well-architected multi-crate Rust desktop DAW (`daw-core`, `daw-engine`, `daw-plugins`, `daw-ui`, `overdaw-clap`) built on `egui`/`eframe`, `cpal`, `rtrb`, `symphonia`, `midly`, `midir`, and `clack`. The core real-time audio path demonstrates strong discipline—lock-free SPSC queues, copy-on-write `Shared<Track>` snapshots, pre-allocated compensation delays, and `assert_no_alloc` test coverage—while scanning and offline WAV exports are isolated in subprocess workers. However, deep inspection of the source snapshot (`f8258ab`) reveals critical data-loss and availability risks in project loading, take saving, looped/warped clip editing, return-stem rendering, Note-FX voice tracking, and live engine synchronization.

Scope note: This analysis is grounded directly in the provided 10-part source snapshot. The bundle excludes `Cargo.lock`, `crates/daw-ui/assets/`, `.opencode/`, the `daw-ui` modules `recording`, `keyboard_input`, `midi_input`, `status_bar`, `track_render`, and `clip_process`, and the final lines of `daw-core/src/command.rs`; findings touching those boundaries are scoped strictly to what is verifiable in the included code.

---

## High Priority

### 1. Unbounded Loop Expansion Causes UI Hang or OOM on Project Load

* **Category:** Security / Bug
* **Location:** `crates/daw-core/src/model.rs` (`Project::sanitized`, `Project::compile_sequence`), `crates/daw-engine/src/audio_file.rs` (`AudioBufferCache::build_schedule_for`), `crates/daw-ui/src/timeline.rs` (`TimelineView::ui` MIDI loop preview, `paint_loop_dividers`, `draw_arranged_waveform`)
* **Impact:** Neither `Project::sanitized` nor sequence/schedule builders cap `clip.length_ticks.div_ceil(cycle)`. Opening a crafted or corrupted JSON project with `looped: true`, `length_ticks: u64::MAX`, and `loop_length_ticks: Some(1)` causes `compile_sequence` and `build_schedule_for` (invoked eagerly on project open) to attempt ~$1.8 \times 10^{19}$ iterations on the UI thread, freezing or OOM-crashing the application. In release builds, `iter_start += cycle` in `timeline.rs` can also wrap on `u64::MAX`, producing an infinite paint loop.
* **Recommended Fix:** Enforce explicit iteration and total compiled event budgets (e.g., `MAX_LOOP_ITERATIONS` / `MAX_SEQUENCE_EVENTS`) during `sanitized()`, `compile_sequence()`, and `build_schedule_for()`, returning a user-visible load error before replacing the active project. Use `saturating_add` and viewport-clamped iteration bounds in `timeline.rs` drawing loops.



### 2. "Save Take As" Can Overwrite Media Already Referenced by the Project

* **Category:** Security / Bug
* **Location:** `crates/daw-ui/src/project_files.rs` (`DawApp::run_file_picker` — `FilePicker::SaveTakeAs` branch)
* **Impact:** Unlike `finish_save` and `ExportMidi` (which call `check_destination` to block overwriting the project file, active/frozen audio clips, inactive alternate takes, or plug-in bundles via `paths_refer_to_same_file`), `SaveTakeAs` invokes `self.commit_unsaved_take_to(&path, ui_time)` with no destination check. Choosing a WAV already used by the project permanently destroys referenced source audio on disk in a way Undo cannot recover.
* **Recommended Fix:** Run `check_destination(&self.project, &path, self.current_project_path.as_deref())` before calling `commit_unsaved_take_to`; on error, keep the parked take intact and surface the error in the status bar.



### 3. Extended Looped Audio Clips Truncate and Corrupt Cycle Length on Move or Tempo Change

* **Category:** Bug
* **Location:** `crates/daw-core/src/model.rs` (`AudioClip::set_length_ticks`, `AudioClip::retime`, `Project::move_audio_clip`, `Project::retime_audio_for_tempo`), `crates/daw-ui/src/media.rs` (`MediaUse::Import`, `MediaUse::ImportNewTrack`)
* **Impact:** Imported audio clips store a single-window `duration_secs`, and extending a looped clip via `set_length_ticks` intentionally leaves `duration_secs` at one cycle. However, `AudioClip::retime` treats `duration_secs` as the entire clip length and does not take its fast path when `duration_secs.is_some()`. Moving an extended 4-bar looped clip by even one beat (at the same constant tempo) collapses `length_ticks` back down to 1 bar and then scales `loop_length_ticks` by `new_length / old_length` (shrinking each cycle to 1/4 of a bar).
* **Recommended Fix:** Short-circuit pure same-tempo moves (`before == after && before.is_constant()`) to shift only `start_tick` and `warp_markers`. When retiming a looped clip across a tempo change, compute the new single-cycle tick length from `duration_secs` (for non-follow clips) and derive total `length_ticks` from the preserved repetition ratio rather than clamping total length to one cycle.



### 4. Split, Section Edits, Comping, and Join Destroy Looped Repetitions and Ignore Warp Curves

* **Category:** Bug
* **Location:** `crates/daw-core/src/model.rs` (`split_midi_at`, `split_audio_at`, `source_secs_between`, `insert_time`, `delete_time`, `duplicate_time`, `comp_midi_take_range`, `comp_audio_take_range`, `join_clips`, `set_audio_clip_take`), `crates/daw-ui/src/clip_edit.rs` (`SelectedClip::split`, `unrolled_notes`)
* **Impact:**
* `split_midi_at` and `join_clips` operate only on raw `clip.notes` and clear `looped`, silently dropping every tiled repetition past cycle 1 during section edits, comping, and joins.
* `split_audio_at` clears `looped` and advances `right.offset_secs` linearly across multi-cycle ticks, pushing the right half past the source window into silence. Even `clip_edit.rs`'s cycle-modulo audio split clears `looped` on both halves, dropping remaining repeats in multi-cycle halves, while `unrolled_notes` clamps notes to `length` rather than `cycle_end` (diverging from `compile_sequence`).
* `source_secs_between` ignores `warp_markers` completely, causing warped splits/copies to jump in source time; `set_audio_clip_take` and `comp_audio_take_range` swap `file_path`/`offset_secs` while leaving stale `warp_markers` from the previous take attached.


* **Recommended Fix:** Share one cycle-aware unrolling/slicing helper across `model.rs` and `clip_edit.rs` (clamping notes to each cycle end). Evaluate split/copy source offsets through the same piecewise-linear warp curve used by `tempo_clip.rs`, retain only strictly interior warp markers per piece, and clear or remap `warp_markers` when switching to a different take file.



### 5. Return-Track Stem Exports Break Pre-Fader Sends, Pan, Automation, Frozen Feeders, and Group Feeders

* **Category:** Bug
* **Location:** `crates/daw-engine/src/export.rs` (`export_tracks_to_wav`), `crates/daw-engine/src/audio_file.rs` (`build_export_schedule`), `crates/daw-engine/src/graph.rs` (`TrackMixer::render_chunk`)
* **Impact:** When exporting a Return track stem, `export_tracks_to_wav` multiplies every feeder send by static `track.volume`, forces `pre_fader = true`, clears `volume_automation`, sets `muted = track.is_frozen()`, and only retains direct non-return senders. Consequently:
* Pre-fader sends from tracks with fader at `0.0` export complete silence.
* Post-fader sends lose stereo panning (pre-fader taps are pre-pan in `graph.rs`) and volume automation.
* Frozen feeders are marked `muted`, causing `build_export_schedule` to exclude their clips.
* Group buses feeding a return are retained without their member tracks, summing silence.


* **Recommended Fix:** Introduce an explicit engine flag (e.g., `dry_muted` / `send_only`) on `TrackChannel` instead of mutating `volume`, `pre_fader`, `volume_automation`, and `muted` in `export_tracks_to_wav`, and transitively include member tracks for any retained Group feeder.



### 6. Note-FX Chord Voice-ID Collisions and Arpeggiator Catch-Up Drop Note-Offs

* **Category:** Bug
* **Location:** `crates/daw-engine/src/note_fx.rs` (`chord_notes`, `TrackNoteFxChain::tick`, `arp_step`, `note_on`, `FxOut`), `crates/daw-engine/src/synth.rs` (`Synth::note_on`), `crates/daw-engine/src/graph.rs` (`TrackMixer::set_note_fx`, `dispatch_fx_out`, `refresh_instrument_notes`)
* **Impact:**
* `chord_notes` emits every chord interval with the root's `note_id` (and hardcoded velocity `100`). Because `Synth::note_on` treats a matching sequencer `note_id` as a retrigger, every chord interval overwrites the same voice—only the final interval sounds.
* In `TrackNoteFxChain::tick`, up to four catch-up `arp_step` calls can execute at the same `arp_phase`. Because `gate_off_phase` is set ahead of `arp_phase` on step 1, step 2 skips gating off and overwrites `arp_sounding[0]` without emitting a `NoteOff`, leaving stuck voices under large buffers or fast tempos.
* `TrackMixer::set_note_fx` calls `dispatch_fx_out` with hardcoded `NoteSource::Sequencer` and `note_id = None`, stranding live or ID-tracked voices on config changes; `refresh_instrument_notes` re-chases into `note_on` without deduplicating `held`, duplicating arp entries.


* **Recommended Fix:** Derive deterministic distinct `note_id`s per chord interval and propagate the incoming velocity. Emit note-offs for all currently sounding arp pitches at the start of every `arp_step`, re-anchor `next_step_phase` if catch-up hits its limit, pass each `FxNote`'s actual `source` and `note_id` in `dispatch_fx_out`, and deduplicate `held` entries by `(source, note_id, pitch)`.



### 7. Project-Close Guard "Save" Commits Active Recording Without Dirty or Undo State

* **Category:** Bug
* **Location:** `crates/daw-ui/src/project_files.rs` (`DawApp::apply_project_guard_choice`, `DawApp::poll_file_jobs`)
* **Impact:** In `apply_project_guard_choice("Save")`, `self.finish_recording(ui_time, true)` is called without capturing `before`, recording an undo snapshot, or calling `update_dirty_state()` (unlike `toggle_play_or_finish_recording` in `main.rs`). If the project was clean before recording and the user cancels the Save As picker (or the save fails), the newly committed take sits in `self.project` with `is_dirty == false` and no undo entry; the next Close/New will skip the prompt and silently discard the recording.
* **Recommended Fix:** Wrap `finish_recording` in `apply_project_guard_choice("Save")` with the same snapshot + `update_dirty_state()` sequence used in `main.rs`, and include `self.files.pending_action.is_some()` in the `close_requested()` guard inside `poll_file_jobs`.



### 8. Section Edits Leave Live Engine Tempo Map and Unfrozen Tracks Stale

* **Category:** Bug
* **Location:** `crates/daw-ui/src/timeline.rs` (`TimelineView::apply_clip_action` — `InsertSilence` / `DeleteTime` / `DuplicateTime`), `crates/daw-ui/src/main.rs` (`DawApp::ui`)
* **Impact:** `Project::insert_time`, `delete_time`, and `duplicate_time` shift/remove `tempo_points` and clear `track.frozen = None` on straddled frozen tracks. However, `timeline.rs` only sets `sequence_dirty` and `audio_clips_dirty`—leaving `tempo_changed == false` and never triggering track upserts or CLAP re-mounts. Live playback continues using the pre-edit tempo map and frozen track state until an unrelated full project sync occurs.
* **Recommended Fix:** Set `out.tempo_changed = true` when section edits modify `tempo_points`, and signal `main.rs` to run `sync_project_to_engine(false, Some(ui_time))` whenever a section edit unfreezes any track.



### 9. Hardware All-Notes-Off / Panic Leaves Built-In CLAP Sustain Pedal Latched

* **Category:** Bug
* **Location:** `crates/daw-engine/src/graph.rs` (`AudioEngine::drain_midi_events`), `crates/daw-plugins/src/framework.rs` (`handle_event`, `dispatch_note_off`)
* **Impact:** On `LiveMidiEvent::AllNotesOff` (triggered by MIDI CC 123, CC 120, or `0xFF` System Reset), `drain_midi_events` clears `slot.synth.set_damper(false)` for the built-in synth and sends `note_off` only for keys still in `midi_held_track`. Mounted CLAP instruments never receive CC 64 = 0 or a choke event, so keys already released under a held sustain pedal remain latched in `BuiltinProcessor::sustained` and ring indefinitely.
* **Recommended Fix:** In `LiveMidiEvent::AllNotesOff`, send CC 64 = 0 (and `queue_all_notes_off()` or live note-off + damper release) to mounted CLAP instruments as well, and broadcast hardware CC 64 down to every track holding live pitches (matching CC 64 up) so armed-track switches cannot orphan a held pedal.



### 10. Live Third-Party CLAP Hosting Runs In-Process Without Crash Isolation

* **Category:** Security / Improvement
* **Location:** `crates/daw-engine/src/clap_host.rs` (`LoadedClapPlugin::load_from_path`, `ClapAudioNode::process_block_sc`, `open_editor`), `crates/daw-ui/src/clap_sync.rs` (`sync_clap_plugins_to_engine`)
* **Impact:** While CLAP scanning and offline exports run safely in subprocesses (`plugin_worker.rs`), live plug-in loading (`unsafe { PluginEntry::load(&path) }`), state deserialization, audio processing, and native GUIs execute directly in the DAW process. Any third-party plug-in that crashes, panics across FFI, or deadlocks during instantiation, state load, or audio processing terminates the entire DAW and risks unsaved work.
* **Recommended Fix:** As an interim safeguard, add a timed subprocess instantiate/activate/state probe (feeding the existing `clap-scan-failures.json` blacklist) before first in-process mount; long-term, move live third-party plug-in hosting behind an out-of-process audio/GUI bridge.



---

## Medium Priority

### 1. PDC Clamps Combined Group+Return Latency; Sidechain & EnvFollower Timing Drift

* **Category:** Bug
* **Location:** `crates/daw-engine/src/graph.rs` (`TrackChannel::new`, `TrackMixer::render_chunk`, `TrackMixer::latency_capped`, `TrackMixer::advance_modulation`), `crates/daw-engine/src/export.rs` (`poll_offline_plugins`)
* **Impact:**
* `return_alignment` is sized for a single `MAX_CHAIN_LATENCY` (32,768 frames), yet pass-0 tracks request `align_delay = group_latency + return_latency` (up to 65,536 frames). `CompensationDelay::process` silently clamps the excess, misaligning dry vs. wet audio without setting `latency_capped`.
* Pass-0 sidechain sources populate `out_l`/`out_r` *after* `track_compensation` while consumers run insert effects *before* it, making zero-latency sidechains lag whenever any unrelated track has plug-in latency; group-bus sidechain sources are one full chunk late; and `poll_offline_plugins` does not re-send `SetSidechain` after an offline plug-in restart (which clears `sidechain_sources`).
* `block_peak_l`/`block_peak_r` are reset only once per audio callback rather than per sub-chunk, so `last_chunk_peak` carries a callback-wide running max into `EnvFollower` across all subsequent sub-chunks.


* **Recommended Fix:** Size `return_alignment` to `2 * MAX_CHAIN_LATENCY` (or cap the sum and report it in `latency_capped`), track per-chunk peaks separately from callback telemetry peaks, tap sidechain feeds at a consistent pre-compensation point (or align consumers), and re-send `SetSidechain` after `reactivate` in `export.rs`.



### 2. Sampler UI Re-Hashes Full Embedded PCM Blob Every Frame

* **Category:** Performance
* **Location:** `crates/daw-ui/src/device_chain.rs` (`DawApp::sampler_peaks_for`)
* **Impact:** Every repaint in the Devices tab iterates over every byte of `cfg.state_blob` to compute a polynomial hash for cache lookup. For a 60-second stereo 48 kHz float sample (~23 MB), this hashes ~1.4 GB/s on the UI thread at 60 fps, causing severe frame-time spikes and sluggish controls.
* **Recommended Fix:** Because `ClapPluginConfig::state_blob` is an immutable `Arc<[u8]>`, cache peaks keyed by `(Arc::as_ptr(&cfg.state_blob) as usize, cfg.state_blob.len())` (or a monotonic state generation ID bumped when `state_blob` is replaced).



### 3. CLAP Structural Edits, Shared Gesture Flag, and Touch/Latch Ordering Corrupt Undo State

* **Category:** Bug
* **Location:** `crates/daw-ui/src/main.rs` (`DawApp::ui`, `duplicate_track`), `crates/daw-ui/src/mixer.rs` (Master plug-in removal), `crates/daw-ui/src/clap_ui.rs` (`draw_clap_editor_window`), `crates/daw-ui/src/device_chain.rs` (`apply_device_param_edits`, `apply_chain_request`), `crates/daw-ui/src/auto_write.rs` (`note_auto_write`)
* **Impact:**
* `frame_before` in `main.rs` is cloned before deferred mixer FX edits and `duplicate_track` call `snapshot_clap_states_into_project()`; Master effect removal in `mixer.rs` and `AddEffect` in `device_chain.rs` do not snapshot live CLAP state before mutating, so Undo can revert live plug-in parameter tweaks to stale blobs.
* `clap_ui.rs` and `device_chain.rs` both overwrite the same `self.clap.param_gesture` flag (`self.clap.param_gesture = param_held;`), allowing whichever surface draws second to clear the first surface's active drag state.
* In `main.rs` and `track_inspector.rs`, fader drags mutate `track.volume`/`track.pan` *before* calling `note_auto_write()`, causing `AutoWriteSession::before` to capture the post-mutation value as both the undo baseline and Touch's empty-lane return target.


* **Recommended Fix:** Snapshot live CLAP state before capturing the undo `before` image for all structural edits (including deferring Master effect removal via `MixerOutput`), track `param_gesture` per surface or OR it across the frame, and pass the pre-drag fader value into `note_auto_write` (or start the session from `frame_before`).



### 4. Master Mono Leaks into Stems/Freeze Renders and Stem Normalization Breaks Mix Balance

* **Category:** Bug
* **Location:** `crates/daw-engine/src/export.rs` (`export_tracks_to_wav`), `crates/daw-ui/src/plugin_worker.rs` (`run_requested` stems loop), `crates/daw-ui/src/project_files.rs` (`draw_export_dialog`)
* **Impact:** `export_tracks_to_wav` resets `master_volume`, `master_delay`, `master_reverb`, and `master_effects`, but forgets `render_project.master_mono = false;`—so exporting stems or freezing tracks with Master Mono enabled silently collapses all outputs to mono. Additionally, `plugin_worker.rs` applies `ExportConfig`'s LUFS/peak normalization independently to each stem (boosting quiet stems to full target loudness so they no longer sum to the mix), and commits stems one by one so cancelling mid-export leaves partial files on disk despite the tooltip promising `"nothing is written"`.
* **Recommended Fix:** Set `render_project.master_mono = false` in `export_tracks_to_wav`. For stem sets, disable per-stem loudness normalization (or compute one shared gain across the summed mix), preflight all destination paths with `validate_destination`, and stage stem files before committing them together.



### 5. Sampler Silently Drops >4M-Frame Audio, One-Shot Ignores Stop, and Slice-to-Sampler Clamps Keys Above 61

* **Category:** Bug
* **Location:** `crates/daw-plugins/src/sampler.rs` (`MAX_SAMPLE_FRAMES`, `Sampler::load_extra`, `Sampler::note_off`), `crates/daw-ui/src/project_files.rs` (`LoadSampleAudio`), `crates/daw-ui/src/audio_clip_editor.rs` (`slice_clip_to_sampler`)
* **Impact:**
* `LoadSampleAudio` accepts any audio file and reports success, but `Sampler::load_extra` silently rejects buffers over `4_000_000` frames (~83 s at 48 kHz), leaving the fallback bass synth sounding instead of the loaded file.
* `Sampler::note_off` ignores all releases while `self.one_shot` is true; since transport Stop/Pause/seek sends `NoteOff` (not `NoteChoke`), long one-shot samples keep playing after stopping the DAW, and toggling One-Shot mid-note can strand a looping voice.
* `slice_clip_to_sampler` packs up to 92 slices (`36..=127`), but generates MIDI trigger notes with `pitch: (36 + idx.min(60)) as u8`, causing slices 61–91 to all trigger key 96 (slice 60).


* **Recommended Fix:** Validate the `MAX_SAMPLE_FRAMES` cap in `LoadSampleAudio` before packing and surface a clear error. Latch `one_shot` per voice on `note_on` and send a choke/stop-override on transport stop. Change `(36 + idx.min(60))` to `(36 + idx).min(127)` in `slice_clip_to_sampler`.



### 6. MIDI Export Drops Looped Repetitions and Meter; Time Scaling Clips Looped Notes

* **Category:** Bug
* **Location:** `crates/daw-core/src/midi.rs` (`export_project_to_midi_bytes`, `import_midi_bytes`), `crates/daw-core/src/model.rs` (`Project::scale_notes_time`)
* **Impact:** `export_project_to_midi_bytes` exports only raw `clip.notes` and `clip.control_events`, omitting all repeats of looped clips. `import_midi_bytes` never handles `MetaMessage::TimeSignature`, dropping non-4/4 meters on import. Meanwhile, `scale_notes_time` (Half Speed) grows `clip.length_ticks` when scaled notes overrun the clip, but leaves `loop_length_ticks` unchanged so `compile_sequence` clips or drops those notes past the old cycle.
* **Recommended Fix:** Reuse bounded loop-tiling logic in `export_project_to_midi_bytes`, parse `MetaMessage::TimeSignature` into `ImportedMidi` (applying it on import into an empty project), and either update `loop_length_ticks` or unloop in `scale_notes_time`.



### 7. Cross-Track Batch Automation Moves Permanently Drop Rejected Parameter Points

* **Category:** Bug
* **Location:** `crates/daw-core/src/model.rs` (`Project::carry_automation_batch`, `take_automation_in_span`, `insert_automation_points`)
* **Impact:** When moving clips across tracks with Auto Follow enabled, `carry_automation_batch` drains all points from the source track first. If the destination track does not host the same plug-in ID at that slot or is at `MAX_PARAM_LANES`, `insert_automation_points` silently skips those points—permanently deleting them from the source track without placing them on the destination.
* **Recommended Fix:** Check destination slot plug-in identity and lane capacity *before* removing `AutoLaneKey::Param` points from the source track (leaving unmovable points in place rather than draining them).



### 8. Mixer Insert Rack Remains Interactive on Frozen Tracks

* **Category:** Bug
* **Location:** `crates/daw-ui/src/mixer.rs` (`MixerView::ui`)
* **Impact:** The strip's insert rack (`if show_fx { for fx_idx in 0..track.clap_effects.len() ... }`) is drawn *before* `let frozen = track.is_frozen();` is checked. On a frozen track, clicking an insert's bypass dot mutates `track.clap_effects[fx_idx].bypassed` directly (out of sync with the frozen render), while remove and drag-drop requests are silently rejected later with no user feedback.
* **Recommended Fix:** Compute `let frozen = track.is_frozen();` at the top of the strip and wrap the insert rack in `ui.add_enabled_ui(!frozen, ...)` (with a disabled hover hint matching the fader and pan controls).



### 9. Automation Lane Indices, Slot-0 Modulators, and Deleted EnvFollower Sources Desync

* **Category:** Bug
* **Location:** `crates/daw-ui/src/timeline.rs` (`AutoParam::Plugin`), `crates/daw-ui/src/track_inspector.rs` (instrument dropdown), `crates/daw-ui/src/command_palette.rs` (`PaletteAction::AddPlugin`), `crates/daw-core/src/model.rs` (`Project::delete_track`, `sanitized`), `crates/daw-engine/src/graph.rs` (`TrackMixer::advance_modulation`)
* **Impact:**
* `AutoParam::Plugin(u8)` indexes `track.param_automation` by vector position; removing/replacing plug-ins outside the lane context menu shifts remaining elements so open lanes display and edit the wrong parameter.
* Replacing an instrument in `track_inspector.rs` or `command_palette.rs` removes slot-0 parameter lanes (`param_automation.retain(|p| p.slot != 0)`) but never calls `remap_modulator_slots`, leaving slot-0 modulators targeting unrelated parameters on the new instrument.
* Deleting a track referenced by `ModSource::EnvFollower` sets `source_track_id = None` (documented as `"fall back to no source"`), but `graph.rs` interprets `None` as self-following the track's own peak.


* **Recommended Fix:** Key open automation lanes by stable `(slot, param_id)` instead of vector index. Call `track.remap_modulator_slots(|s| (s != 0).then_some(s))` whenever the instrument changes. Distinguish `EnvSource::SelfTrack` vs. `EnvSource::None` (or remove/disable the follower when its source is deleted).



### 10. Device Chain Bugs: Shared EQ Drag Key, Missing MoveEffect Bounds Guard, and Unrecoverable Empty Modulator

* **Category:** Bug
* **Location:** `crates/daw-ui/src/device_chain.rs` (`DeviceChainState::eq_drag`, `eq_face`, `apply_chain_request`, `modulators_card`)
* **Impact:**
* `eq_drag` stores only `(track_id, handle_index)` without `ClapPluginRole`; if a track has two OverDAW EQ inserts, dragging a band on one EQ edits the matching band on the other EQ simultaneously.
* In `apply_chain_request(ChainRequest::MoveEffect(index, dir))`, `remap_param_slots` and `remap_modulator_slots` run even if `dir < 0 && index == 0` (where `(0i32 + -1) as u8 + 1` wraps to `0`, corrupting slot 1's lanes/modulators into slot 0).
* `modulators_card` only edits `modulator.targets.first()` against slot-0 instrument parameters; if slot remapping empties `targets`, it prints `"No targets yet"` with no button to add one back.


* **Recommended Fix:** Key `eq_drag` by `(track_id, role_slot, handle_index)`. Guard `MoveEffect` to only remap when the swap actually occurs. Add a `+ Target` control (supporting both instrument and insert slots) in `modulators_card`.



### 11. Sample Browser Preview Error Race Clears Newer Pending Preview

* **Category:** Bug
* **Location:** `crates/daw-ui/src/media.rs` (`DawApp::poll_media`)
* **Impact:** When a `MediaUse::Preview` decode fails, `poll_media` unconditionally executes `self.samples.preview_pending = None;`. If the user clicks corrupt Sample A and immediately clicks valid Sample B before A's error arrives, A's error clears B from `preview_pending`, causing B's subsequent successful decode to be silently discarded.
* **Recommended Fix:** Only clear `preview_pending` when it matches the failed request's path:
```rust
if matches!(usage, MediaUse::Preview)
    && self.samples.preview_pending.as_deref() == Some(path.as_path())
{
    self.samples.preview_pending = None;
}
```[cite: 2]



### 12. Built-In CLAP Plug-ins Vulnerable to Non-Finite `ParamMod` and Low Sample-Rate Panic

* **Category:** Bug / Security
* **Location:** `crates/daw-plugins/src/framework.rs` (`handle_event` — `CoreEventSpace::ParamMod`), `crates/daw-plugins/src/dsp.rs` (`Svf::set`)
* **Impact:** Because `overdaw-clap` exports the built-in plug-ins for external CLAP hosts, malformed host inputs must be guarded:
* `handle_event` stores `ev.amount() as f32` into `mod_offsets` without checking `is_finite()`. A `NaN` modulation value survives `f32::clamp` as `NaN` and poisons DSP filter/envelope state.
* `Svf::set` executes `cutoff.clamp(10.0, sample_rate * 0.49)`. If a host activates at `sample_rate < 20.41` Hz, `min > max` triggers a Rust panic across FFI.


* **Recommended Fix:** Guard `ParamMod` with `if ev.amount().is_finite()`, sanitize `effective_params` back to `spec.default` if non-finite, and compute `let max_hz = (sample_rate * 0.49).max(10.0);` before clamping in `Svf::set`.



---

## Low Priority

### 1. CI Omits Optional Audio Backends, macOS Targets, and `overdaw-clap` Packaging

* **Category:** Improvement
* **Location:** `.github/workflows/ci.yml`, `crates/daw-engine/Cargo.toml`, `crates/daw-ui/Cargo.toml`
* **Impact:** CI only checks default features on `ubuntu-latest` and `windows-latest`. Optional backend feature flags (`asio`, `jack`, `pipewire`, `realtime`, `realtime-dbus`) and macOS-specific paths (`host.rs`, `app_settings.rs`, `clap_host.rs` `.clap` bundle directories) can silently bit-rot.
* **Recommended Fix:** Add a `macos-latest` matrix entry, a `cargo check` pass for Linux/Windows optional audio features (`jack`, `pipewire`, `asio`), and a release build check for `-p overdaw-clap`.



### 2. Direct UI-to-Plugin Coupling and Unpinned `clack-extensions` Dependency

* **Category:** Improvement
* **Location:** `crates/daw-plugins/Cargo.toml`, `crates/daw-ui/src/device_chain.rs` (`dynamics_face`, `eq_response_db`), `crates/daw-ui/src/clap_ui.rs` (`builtin_kind`), `crates/daw-ui/src/audio_clip_editor.rs` (`slice_clip_to_sampler`)
* **Impact:** `daw-plugins/Cargo.toml` specifies `clack-extensions = { version = "0.2", ... }` directly instead of inheriting `workspace = true`, risking version drift. Meanwhile, `daw-ui` imports `daw_plugins` DSP functions (`gain_reduction`, biquad coefficients) and IDs directly rather than routing through `daw-engine` host APIs, tightening cross-crate coupling.
* **Recommended Fix:** Inherit `clack-extensions.workspace = true` (or declare a shared workspace version) in `daw-plugins/Cargo.toml`, and expose built-in metadata/transfer-curve helpers through a thin facade in `daw-engine`.



### 3. ID Allocator Saturation and Missing Parent-Directory `fsync` on Atomic Saves

* **Category:** Improvement / Bug
* **Location:** `crates/daw-core/src/model.rs` (`Project::allocate_id`), `crates/daw-core/src/file_io.rs` (`AtomicFile::commit`)
* **Impact:** `allocate_id()` uses `self.next_id.saturating_add(1)`; a corrupted project containing an entity with `id == u64::MAX` causes `next_id` to stick at `u64::MAX` and emit duplicate IDs on every subsequent edit. Separately, `AtomicFile::commit` syncs file contents before `persist`, but does not fsync the parent directory on Unix after rename, leaving newly created saves/takes slightly exposed to sudden power loss.
* **Recommended Fix:** In `Project::sanitized()`, treat `u64::MAX` as an invalid ID requiring reassignment (or renumber IDs compactly when `max_id >= u64::MAX - 1024`). On Unix, open and `sync_all()` the destination's parent directory after `persist` in `AtomicFile::commit`.



### 4. Ghost-Note Renderer Displays Frozen/Muted Clips That Double-Click Ignores

* **Category:** Bug
* **Location:** `crates/daw-ui/src/piano_roll.rs` (`paint_ghost_notes`, `handle_grid_interactions`)
* **Impact:** `paint_ghost_notes` draws clips from frozen tracks and muted clips without filtering, whereas double-clicking a ghost note skips `track.is_frozen()`—resulting in visible ghost notes that fail to open when double-clicked, as well as ghost clutter from muted clips.
* **Recommended Fix:** Skip `track.is_frozen()` and `clip.muted` in `paint_ghost_notes` (and skip `clip.muted` in the double-click hit check) so visual ghosts match editable playback content.



### 5. Plug-in Installer Deletes Existing Bundles Before Copy Succeeds

* **Category:** Improvement
* **Location:** `scripts/install-free-clap-plugins.ps1` (`Install-FromZip`)
* **Impact:** `Install-FromZip` runs `Remove-Item -LiteralPath $dest -Recurse -Force` before `Copy-Item`. If the copy fails due to a locked file, permissions, or disk space, the user's previously working plug-in installation is already deleted.
* **Recommended Fix:** Copy into a sibling temporary path in `$target`, then swap/rename into `$dest` (cleaning up the backup only after the new bundle is in place).



---

Would you like me to draft concrete patches or a prioritized fix plan starting with the High Priority loop/warp and data-safety issues?
