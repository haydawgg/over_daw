# OverDAW Deep Analysis — 2026-12-08 (Post-Fixup 5)

- **Mode / scope:** `full` audit of all five crates + scripts + CI (checklists 1–9), combined with a `diff vs 3731e26` implementation review of `f8258ab` ("Fixup 5: consolidated 4-pass audit fixup", the OverDAW Consolidated Fixup Pass plan). Seven parallel read-only subsystem dives; every P0/P1 below was personally re-read against the tree.
- **Tree:** `origin/main` `f8258ab` (audited in a detached worktree); `git status` clean. At audit time a parallel checkout sat on `polish/m3-ui-followups` `9dbdb8e`, **36 commits behind** and missing plan prerequisites (`note_fx.rs`, `loudness.rs`, etc.); it was deliberately not used for code or test evidence.
- **Commands run (this pass, at `f8258ab`):**
  - `cargo fmt --all -- --check` → exit 0
  - `cargo clippy --workspace --all-targets -- -D warnings` → exit 0
  - `cargo test --workspace` → exit 0 (**379 passed, 1 ignored**: daw-core 87, daw-engine 135 + 1 ignored, daw-plugins 26, daw-ui 131, overdaw-clap 0)
- **Metrics:** equivalent bash inventory appended (the skill's `metrics.ps1` aborts on Linux — see P3).

## Executive summary

The plan is implemented with high fidelity: fmt/clippy/tests are green, the real-time paths touched allocate nothing, and most plan sub-bullets are present and correct. **No P0s.** However, nine P1s remain, concentrated in four areas: (1) a `duration_secs` semantics change that makes **looped audio clips change length/content when moved and lose repeats in section edits**; (2) **Return-stem export** mixes feeder gain/pan incorrectly and drops frozen/group-routed feeds; (3) **Note FX** (chord collapse, arp note-off leaks, wrong-source releases); and (4) **take/automation protection** in the project guard. Top 3 risks: silent looped-clip corruption, wrong return stems, and the guard-Save take-loss path. **Single most important next fix:** make looped-clip duration semantics consistent (or revert to total duration) before any more loop editing ships.

## Findings

Ordered P0 → P3. Severity: **P0** data loss/crash/RT violation · **P1** wrong audio/timing/recording behaviour or lost edits · **P2** confusing UX, perf cliff, untested risky area · **P3** polish/tech-debt.

### P1 — Moving/pasting/tempo-changing a looped audio clip collapses or rescales it

- **Where:** `crates/daw-core/src/model.rs:598-614` (looped `set_length_ticks` keeps `duration_secs` = one source window), `:639-682` (`retime` still treats `duration_secs` as the **whole** clip), `:3018-3028` (`move_audio_clip` → `retime`), `crates/daw-ui/src/media.rs:275-277` / `recording.rs:1267-1268` (`duration_secs = Some(...)` on every imported/recorded clip), `crates/daw-engine/src/tempo_clip.rs:35-43` (loop window assumes one cycle).
- **Confidence:** Verified — read the full path.
- **Reachable path:** Import audio → enable Loop → extend to N cycles (`set_length_ticks` now leaves `duration_secs` at one cycle) → drag, paste, or change tempo. `retime` skips its same-tempo early return because `duration_secs.is_some()` and recomputes `length_ticks` from that one-window duration; the loop cycle is rescaled by the same ratio.
- **Impact:** A looped clip silently changes timeline length and which part of the source loops (e.g. a 0.5 s looped region of a 2 s file becomes a 2 s clip on first drag). Undoable, but saved projects keep the wrong arrangement; legacy **follow-tempo** looped clips whose `duration_secs` is total length now render as if it were one cycle.
- **Fix direction:** Define `duration_secs` once: either keep it total (and derive per-cycle frames in `TempoClipRender`/scheduling) or keep per-cycle and make `retime`/`set_follow_tempo`/migrations multiply by `length_ticks / loop_cycle_ticks`. Add a test with the real state (duration = one cycle, length = 3 cycles) that moves, pastes, changes BPM, and toggles Follow Tempo.

### P1 — Insert/Delete/Duplicate Time and split/comp destroy looped MIDI and audio repetitions

- **Where:** `crates/daw-core/src/model.rs:4004-4036` (`split_midi_at` clears `looped`, slices the single stored pattern cycle), `:4108-4114` (`insert_time`), `:4215-4255` (`delete_time`), `:4395-4414` (`duplicate_time`), `:4046-4069` (`split_audio_at`), `:3185-3201/3260-3295` (comp paths); `crates/daw-ui/src/clip_edit.rs:175-200` + `source_seconds` `:275-286`; reachable from `crates/daw-ui/src/timeline.rs:4763-4768`.
- **Confidence:** Verified — read all split/section paths.
- **Reachable path:** A looped MIDI clip stores one cycle of notes. Edit ▸ Insert/Delete Time (or Split/comp) on a later cycle: the code slices `clip.notes` only, clears `looped`, and produces halves whose later cycles are empty — at a cycle boundary the right half gets **zero notes**. Looped audio is worse: `split_audio_at` clears looping and scales the one-cycle `duration_secs` by `segment / total_length` (fractions as small as `1/N`), and the right half's offset advances by the full multi-cycle delta rather than modulo the cycle; `SelectedClip::split` has the same phase error for looped follow-tempo clips (`source_seconds` divides by `length_ticks`, not `loop_cycle_ticks`).
- **Impact:** A routine bar insert/delete silently empties or truncates looped clips; saving makes it permanent. `comp_*_take_range` inherits the same loss.
- **Fix direction:** Unroll loop cycles before slicing (notes/controls and source windows), or keep `looped` on loop-aligned pieces and compute per-cycle source phases/offsets. Test insert/delete/duplicate at a tick in cycle 2 of a 3-cycle loop and assert cycle count/notes survive; test looped follow-tempo split with a cycle shorter than the clip.

### P1 — Return-stem export makes pre-fader sends fader-dependent and loses pan/automation on post-fader sends

- **Where:** `crates/daw-engine/src/export.rs:366-377` (every feeder send is forced pre-fader and `send.level *= track.volume`), `crates/daw-engine/src/graph.rs:1674-1698` (post-fader tap is panned/gained; pre-fader tap is not), `graph.rs:290-292` (frozen tracks ignore the fader).
- **Confidence:** Verified — read the export rewrite and the engine send taps.
- **Reachable path:** Select a Return track in Stems export where a feeder uses a **pre-fader** send (canonical fader-0 reverb send): the exporter multiplies the send by 0 → silent wet stem; at other faders the gain is wrong. For **post-fader** sends the wet signal should include the panned fader gain, but the rebuilt pre-fader tap only has the scalar volume — pan is dropped and the send is centre-panned; volume automation is cleared to a static value.
- **Impact:** Return stems do not match what is heard: silent files in the common send-reverb workflow, wrong stereo placement, and wrong automation.
- **Fix direction:** Preserve original send semantics: leave pre-fader levels untouched; for post-fader either keep the tap and mute only the dry path, or bake gain **and pan** (and automation) into the send tap. Test a fader-0/pre-fader project and a hard-panned post-fader project against the live engine RMS/stereo.

### P1 — Return stems drop frozen and group-routed feeder contributions

- **Where:** `crates/daw-engine/src/export.rs:333-353` (only direct senders are retained), `:381` (`track.muted = track.is_frozen()`), `crates/daw-engine/src/audio_file.rs:425-433` (muted tracks are excluded from the export schedule), `crates/daw-engine/src/graph.rs:1500-1502/1739-1758` (group sums only retained members), `crates/daw-ui/src/track_render.rs:205-227` (freeze preserves sends).
- **Confidence:** Verified — read selection, scheduling, and group passes.
- **Reachable path:** (a) **Frozen feeder**: exporter mutes it; the schedule then omits its frozen clip, so the send receives nothing — the comment claiming the pre-fader tap still feeds the return is false. (b) **Group-fed return**: the group is retained but its member tracks are not, so the group sums silence into the return.
- **Impact:** Common mixdown routings export an empty or dry return stem with no warning.
- **Fix direction:** Recursively retain a feeder group's members; for frozen feeders schedule the frozen clip despite dry-muting (or add an engine dry-mute flag) and do not bake the fader (frozen audio already carries it). Test frozen and group-fed return stems.

### P1 — Chord expansion retriggers one voice: only the last chord tone sounds on sequencer tracks

- **Where:** `crates/daw-engine/src/note_fx.rs:587-599` (`chord_notes` pushes every interval with the **same** `note_id`), `crates/daw-engine/src/synth.rs:220-232` (sequencer `note_on` retriggers an existing voice by `note_id` only), `crates/daw-engine/src/graph.rs:646-668` (dispatch).
- **Confidence:** Verified — read the chain and synth matching.
- **Reachable path:** Enable Chord on a MIDI clip played by the built-in synth. Root + intervals all carry the source note's `Some(id)`; every tone matches the same voice, overwriting pitch — a triad sounds as one note (the last interval). Live notes (no ID) still work, which masks it.
- **Impact:** The Chord note FX is audibly broken for every sequencer clip; the existing test only inspects `FxOut`.
- **Fix direction:** Give each interval a distinct derived note ID (or match synth voices by source + ID + pitch and release by pitch+ID). Add a `TrackMixer`/`Synth` chord test asserting multiple active pitches.

### P1 — Arpeggiator leaks note-offs when a chunk spans more than one step

- **Where:** `crates/daw-engine/src/note_fx.rs:350-372` (bounded catch-up loop), `:569` (`arp_sounding_count = 0` with no offs), `:582-583` (next/gate phase), `crates/daw-engine/src/graph.rs:654-668`.
- **Confidence:** Verified — code path + timing.
- **Reachable path:** Live/sequencer arp with a short grid (1/32, or 1/16 at high BPM) and a host buffer large enough to contain >1 step (e.g. 2048 frames at 300 BPM). The catch-up loop calls `arp_step` repeatedly; each call overwrites `arp_sounding` without emitting the previous step's note-off, because the gate check happened once at tick start. Those voices sustain until stop/panic.
- **Impact:** Stuck/sustained arp cluster on legitimate buffer/BPM combinations; only All-Notes-Off clears it.
- **Fix direction:** Emit offs for existing `arp_sounding` entries at the start of each `arp_step` (or process the catch-up steps sample-accurately); rescale `next_step_phase` when step length changes. Test frames=2048 at BPM 180/300 with gate 0.9 and assert every note-on gets an off / voice count stays bounded.

### P1 — Note-FX config edits dispatch releases with the wrong source and dropped IDs

- **Where:** `crates/daw-engine/src/graph.rs:590-617` (`set_note_fx` → `dispatch_fx_out` hardcodes `NoteSource::Sequencer` and passes `None` IDs), `crates/daw-engine/src/note_fx.rs:141-151` + `:479-486` (`set_configs`/`release_all` emit real sources/IDs).
- **Confidence:** Verified — read both dispatch sites.
- **Reachable path:** Hold a live key (or CLAP arp note with an ID) → any edit that re-syncs track Note FX (`sync_project_to_engine` sends `SetTrackNoteFx` for every track; `device_chain.rs:773` sends it on toggle). `set_configs` releases held notes correctly, but dispatch sends them as Sequencer/None: live synth voices are not released, and CLAP notes queued with an ID are not matched. The later key-up is swallowed by the now-empty chain.
- **Impact:** Stuck notes on a routine Note FX toggle/project sync; the plan explicitly required dispatching all `FxOut` calls with `note.source`.
- **Fix direction:** Use `note.source`/`note.note_id` in `dispatch_fx_out`; add a test that holds a live note and toggles Arp/Chord/Scale, asserting voice count returns to zero.

### P1 — Guard “Save” commits a take without dirty/undo bookkeeping; the next Close/New can discard it silently

- **Where:** `crates/daw-ui/src/project_files.rs:787-810` (guard Save calls `finish_recording` directly), `crates/daw-ui/src/recording.rs:609-668` (success paths only mutate the project), contrast the normal wrappers at `recording.rs:336-340`/`1330-1333` that record a snapshot + dirty; guard predicates `project_files.rs:271-283/526-545`; recovery gated on `is_dirty` `:612-630`.
- **Confidence:** Verified — read both call paths.
- **Reachable path:** Clean project → record MIDI/audio → File ▸ New/window Close → guard → Save → no current path, so the Save picker opens; cancel it (or let an existing-path save fail). The take is now committed to the project, but `is_dirty` is still false and no recovery snapshot exists. Cancel the guard; the next Close/New applies immediately and the take is gone.
- **Impact:** Unrecoverable loss of a just-performed take on the exact dialog meant to protect it.
- **Fix direction:** Wrap the guard's finish in `before = project.clone(); if finish_recording(...) { record_snapshot(&before); update_dirty_state(); }` (or make successful `finish_recording` do this). Add a canceled-picker test that a second Close still prompts.

### P1 — Hardware All-Notes-Off/CC123 leaves built-in CLAP instruments sustaining while the pedal is down

- **Where:** `crates/daw-engine/src/graph.rs:2344-2358` (`LiveMidiEvent::AllNotesOff` only clears the synth damper and sends live note-offs), `crates/daw-engine/src/midi_in.rs:58/82` (CC120/CC123/0xFF map here), `crates/daw-plugins/src/framework.rs:903-909` (CLAP damper latches those note-offs), `crates/daw-engine/src/clap_host.rs:1642-1662` (`queue_all_notes_off` sends CC64-up/CC123 but is only reached through `Command::AllNotesOff` → `graph.rs:1063`, not the hardware event).
- **Confidence:** Verified — read the event, plugin, and panic paths.
- **Reachable path:** Live sustain pedal down (forwarded to the armed track's CLAP instrument) → note on/off (latched) → hardware CC123/CC120 or MIDI System Reset. The synth damper clears and live note-offs are sent; the plugin's damper latches them, and no CC64-up/CC123 reaches the rack. Voices ring until the pedal is lifted or the UI panic is used.
- **Impact:** All-Notes-Off is the emergency path; a controller panic produces stuck audio.
- **Fix direction:** In `AllNotesOff`, broadcast CC64=0 (or NoteChoke) to every in-use CLAP instrument after the live note-offs. Test a mounted built-in FmKeys with CC64=127 + note off + hardware CC123 → silence.

### P2 — Warped clip split/delete/duplicate/comp offsets ignore warp markers

- **Where:** `crates/daw-core/src/model.rs:3995-4000` (`source_secs_between` is linear/tempo-linear), used by `:4067-4068/4292-4293/4435-4436/3257-3269`; markers are retained with absolute `source_secs` `:4058-4074`.
- **Confidence:** Verified.
- **Reachable path / impact:** Cut a warped clip at a tick not exactly on a marker: the right piece's `offset_secs` disagrees with its retained markers, so playback jumps/overlaps at the cut (negative warp spans can drop audio).
- **Fix direction:** Compute source seconds at the cut by piecewise-linear interpolation over sorted markers (modulo cycle when looped); test a marker at tick 960/source 1.0 with a cut at 1440.

### P2 — Master plug-in removal bypasses the live-state snapshot (plan item 13 sub-bullet missing)

- **Where:** `crates/daw-ui/src/mixer.rs:1656-1658` removes `project.master_effects[index]` inline during draw; `crates/daw-ui/src/main.rs:2794-2797` only syncs CLAP after; `crates/daw-ui/src/clap_ui.rs:1083` snapshots **before** a parameter gesture.
- **Confidence:** Verified.
- **Reachable path / impact:** Tweak a master effect → remove it → Undo. The pre-removal snapshot holds the pre-edit `state_blob`, so Undo restores stale settings (lost edits). The plan required deferring removal through `MixerOutput` and snapshotting in `main.rs`.
- **Fix direction:** Defer removal like `fx_remove_request`; snapshot before mutating. Test tweak → remove → undo → parameter values preserved.

### P2 — Mixer insert rack is still interactive on frozen tracks (plan item 13 sub-bullet missing)

- **Where:** `crates/daw-ui/src/mixer.rs:478-581` (rack bypass at `:504`, remove request at `:546`, drag/drop at `:555`); the later `ui.disable()` at `:863` does not cover the rack.
- **Confidence:** Verified.
- **Reachable path / impact:** Freeze a track → toggle bypass on an insert or drag/copy it in the Mixer. Bypass mutates `track.clap_effects[i].bypassed` even though frozen playback ignores inserts; remove/drop are rejected later but still offered.
- **Fix direction:** Wrap the rack in `ui.add_enabled_ui(!track.is_frozen(), ...)`; defer bypass like other FX edits if it should stay undoable.

### P2 — Touch/Latch first write frame disables the lane and poisons the undo snapshot

- **Where:** `crates/daw-ui/src/device_chain.rs:127-146` (`writing` requires an existing `auto_session`), mirrored `crates/daw-ui/src/clap_ui.rs:1090-1091`; session creation `crates/daw-ui/src/auto_write.rs:62-70`; finish snapshot `:205-211`.
- **Confidence:** Verified.
- **Reachable path / impact:** On the first Touch/Latch parameter-write frame the session does not exist yet, so the lane is switched Off; the session's `before` is captured after the switch-off. Undo #1 restores “lane Off”, a second undo is needed. Any session (even for another track/param) is treated as “writing”.
- **Fix direction:** Decide `writing` from mode + transport and matching track/kind, not `session.is_some()`; add a fresh-app Touch drag test.

### P2 — Touch live-write still creates two Undo steps in real frame order

- **Where:** `crates/daw-ui/src/auto_write.rs:204-211` (`record_snapshot(&session.before)` + `cancel_gesture`), `crates/daw-ui/src/main.rs:1544` (`poll_auto_write` at frame start), `:2828-2838` (release-frame `commit_frame_undo` ends the gesture first); test `auto_write.rs:312-325` calls them in the opposite order.
- **Confidence:** Likely (deterministic by frame order; test masks it).
- **Reachable path / impact:** Release a Touch-driven fader: the release frame closes the slider gesture; ~50 ms later `poll_auto_write` records another snapshot. Two undo entries for one gesture, the second slightly different.
- **Fix direction:** Merge the auto-write finish into the gesture snapshot or suppress the extra record when finishing the same gesture; test the real order.

### P2 — Latch auto-write is invisible to dirty/close guards and recovery

- **Where:** `crates/daw-ui/src/auto_write.rs:115-119/191-212` (points written while Latch runs; dirty/undo only on finish), guard predicates `crates/daw-ui/src/project_files.rs:271-283/526-545`, replacement clears `auto_session` `:350-353`.
- **Confidence:** Verified.
- **Reachable path / impact:** Latch an automation move on an otherwise clean project, then File ▸ New/Close: no prompt, automation dropped, no recovery snapshot. (Lost edits, not a take.)
- **Fix direction:** Include `auto_session.is_some()` in the guards and mark dirty/record periodically; test Latch then New opens the guard.

### P2 — Stem export normalizes every stem independently

- **Where:** `crates/daw-engine/src/export.rs:823-834` (pure-peak mode now sets gain outright), stems reuse `job.config` unchanged `crates/daw-ui/src/plugin_worker.rs:319-359`, UI offers Loudness in Stems mode `crates/daw-ui/src/project_files.rs:1384-1417`.
- **Confidence:** Verified.
- **Reachable path / impact:** Export stems with “−1 dB Peak”: each quiet stem (e.g. a sparse hi-hat) is boosted to −1 dBFS, so the stem set no longer sums to the mix. (Previously ceiling-only code attenuated only.)
- **Fix direction:** Disable/aggregate normalization for stem sets or normalize the summed mix and apply that gain to every stem; add a stem-sum test.

### P2 — EnvFollower `last_chunk_peak` is a callback-wide running max, not the previous chunk

- **Where:** `crates/daw-engine/src/graph.rs:1788-1792` updates `last_chunk_peak` from block peaks, `:2059` resets block peaks only once per callback (sub-chunks are 256 frames).
- **Confidence:** Verified.
- **Reachable path / impact:** With automation active, release decay sees the maximum peak since callback start, delaying decay by up to a callback (~170 ms at 256-frame chunks / 44.1 kHz). The test uses one-chunk buffers, masking it.
- **Fix direction:** Snapshot/reset per-chunk peaks separately from telemetry peaks; test a multi-chunk callback and silence rest.

### P2 — Offline export loses sidechain after a plug-in restart

- **Where:** `crates/daw-engine/src/export.rs:723-762` re-sends only `SetNode`; the new cleanup `crates/daw-engine/src/clap_host.rs:2247-2272` zeroes `sidechain_sources`; live UI re-sends `SetSidechain` (`crates/daw-ui/src/clap_sync.rs:112-119`), export does not.
- **Confidence:** Verified.
- **Reachable path / impact:** Any CLAP `request_restart` during a render permanently removes ducking for that effect in the exported file.
- **Fix direction:** Re-send sidechain routing after reactivation in `poll_offline_plugins`; test with a restart-requesting compressor.

### P2 — Same-pass group→group sidechain reads freshly zeroed silence

- **Where:** `crates/daw-engine/src/graph.rs:1329-1344` (each pass zeroes its slots before rendering), `:1353` (dependency sort only for pass 0), `:1410-1414` (groups use slot order); UI offers groups as sidechain sources `crates/daw-ui/src/clap_ui.rs:109-115`.
- **Confidence:** Verified.
- **Reachable path / impact:** A group compressor sidechained to a later-ordered group gets zero for the whole chunk; earlier groups work. (Distinct from the cross-pass one-chunk staleness the fixup intends.)
- **Fix direction:** Run the dependency sort for pass 1 too, or snapshot the previous chunk's group outputs before zeroing.

### P2 — Sampler one-shot ignores Stop/Undo and can strand a looped voice when toggled

- **Where:** `crates/daw-plugins/src/sampler.rs:390-401` (`note_off` returns for **all** keys/voices while `one_shot`), `:419-421` (global cache); engine release `crates/daw-engine/src/graph.rs:1198`; transport stop path releases by note-off only.
- **Confidence:** Verified.
- **Reachable path / impact:** One-shot sample → transport Stop/Pause/seek or Undo: note-offs are ignored and there is no choke, so the sample plays to its end (up to ~85 s). Conversely, toggling One-Shot on while a looped voice is held swallows its key-up and it rings indefinitely.
- **Fix direction:** Store `one_shot` per voice at `note_on` and check that; give Stop/Undo a force-choke path. Test stop-after-one-shot and toggle-on-while-looped.

### P2 — CC64-down reaches only the armed track; note-offs route to the originating track

- **Where:** `crates/daw-engine/src/graph.rs:2302-2311` (note-off uses `midi_held_track`), `:2313-2336` (CC64 down goes to `armed_id` only; CC64 up is broadcast).
- **Confidence:** Verified.
- **Reachable path / impact:** Hold a note on Track A → switch arm to B → press sustain → release the key. The off goes to A, whose plugin never saw pedal-down, so it releases instead of sustaining.
- **Fix direction:** Broadcast CC64-down like CC64-up, or route it to every track owning a held live pitch; test the arm-switch scenario.

### P2 — Undo after “Load Sample” keeps the sample when the pre-load blob has no `ODX1`

- **Where:** `crates/daw-plugins/src/framework.rs:553-575` (no-marker blobs are non-destructive by design), `crates/daw-plugins/src/lib.rs:59-85` (factory `preset_state` emits no `ODX1`), `crates/daw-ui/src/clap_sync.rs:411-433` (state restore), `crates/daw-ui/src/project_files.rs:1096-1117`.
- **Confidence:** Likely (code path; needs a preset→sample→undo run).
- **Reachable path / impact:** Apply a factory sampler preset → load a sample → Undo. The restored param-only blob leaves `shared.extra` intact, so the undone sample keeps sounding and is re-snapshotted into the project.
- **Fix direction:** Stamp an explicit empty `ODX1` when applying a sampler factory preset (or normalize no-sample snapshots to marker-bearing blobs). Test preset → sample → undo.

### P2 — Instrument replacement leaves slot-0 modulator targets pointing at the new plug-in

- **Where:** `crates/daw-ui/src/track_inspector.rs:471-476`, `crates/daw-ui/src/command_palette.rs:335-342` (param automation for slot 0 dropped; `remap_modulator_slots` not called).
- **Confidence:** Verified.
- **Reachable path / impact:** Swap a CLAP instrument; LFO/EnvFollower targets with `slot: 0` survive and now drive whatever parameter shares that ID on the new instrument.
- **Fix direction:** Call `remap_modulator_slots(|s| (s != 0).then_some(s))` at both sites; test swap with a slot-0 target.

### P2 — Note-FX bookkeeping residuals (release cap, duplicate holds, pitch-only matching)

- **Where:** `crates/daw-engine/src/note_fx.rs:49-67` (20-note `FxOut` truncates bulk releases), `:269-285` (`note_off` matches by pitch before ID), `crates/daw-engine/src/graph.rs:2677-2683` (`refresh_instrument_notes` re-chases sequencer notes into the chain without releasing existing held entries), `note_fx.rs:363-372` (<4-step backlog).
- **Confidence:** Verified (code); one Likely (refresh duplication).
- **Impact:** >4 held chord notes partly release; overlapping same-pitch notes release the wrong voice; instrument mount/replace duplicates held notes and the later off removes only one; very short grids permanently lag.
- **Fix direction:** Partition/raise release dispatch and fall back to an all-notes-off, match `(source, note_id)` first, dedupe held notes on refresh, and rescale/allow enough catch-up steps; add the overlap/refresh tests.

### P2 — Standalone `OverDAW.clap` install duplicates the built-in plug-ins in the browser

- **Where:** `crates/daw-ui/src/plugin_worker.rs:489-531` (`scan` seeds built-ins then appends every scanned bundle without cross-checking IDs), `crates/daw-engine/src/clap_host.rs:375-425` (dedup is per `(bundle_path, id)`), scripts install to `~/.clap` / the Windows CLAP dir.
- **Confidence:** Verified.
- **Reachable path / impact:** Installing the standalone bundle adds a second entry for every `org.overdaw.*` ID; a project can reference the external path instead of `builtin:overdaw`, breaking portability.
- **Fix direction:** Filter scanned IDs already provided by built-ins (or skip the packaged bundle); test one entry per built-in ID.

### P2 — CI never compiles the declared audio backends or macOS

- **Where:** `.github/workflows/ci.yml:17/30-32` (default features only, Ubuntu/Windows), `crates/daw-engine/Cargo.toml:7-13`, `crates/daw-ui/Cargo.toml:19-26`.
- **Confidence:** Verified (workflow); feature breakage Likely.
- **Impact:** `jack`, `pipewire`, `asio`, `realtime*` and macOS code can fail to build while the advertised gate is green; no packaging smoke test for `overdaw-clap`.
- **Fix direction:** Add a Linux feature job (`cargo check --features jack,pipewire,realtime,realtime-dbus` with dev headers), a macOS check, and a release `-p overdaw-clap` build/`clap-validator` smoke test.

### P2 — The plan's required regression-test matrix is incomplete

- **Confidence:** Verified (test inventory + reading tests).
- **Missing or weaker than the plan requires:**
  - Guard Save with no current path + canceled Save picker (would catch the P1), and audio takes through the guard; current test covers only the saved-path MIDI branch.
  - Real frame-order auto-write (release-frame `commit_frame_undo` **before** `poll_auto_write`), fresh-app Touch first frame, and Latch-then-New guard.
  - Mixer frozen rack and master-FX snapshot (item 13's two missing sub-bullets have no tests).
  - `ExpandTakes` with `active_take == 1`; `ControllerRamp` R→L under `GridDivision::Off`; Devices frozen/cache behavior.
  - Soloed group export proving CLAP mounting (the test passes with audio alone); group→instrument sidechain; EnvFollower silence rest and multi-chunk callback.
  - Return-stem pre-fader/fader-0, frozen, group-fed, pan/automation cases.
  - CC64 through `BuiltinProcessor::process` (helper-only today); Drums preset tick-0 through `process`; hardware CC123 with pedal on a CLAP instrument.
  - Looped `TempoClipRender`, section-op loops, and >61-transient slicing.
- **Impact:** `cargo test` can stay green while the plan's stated acceptance criteria regress.

### P2 — Slice-to-Sampler packs 92 slices but the generated clip only reaches key 96

- **Where:** `crates/daw-ui/src/audio_clip_editor.rs:879-885` (`truncate(92)`) vs `:949` (`pitch: (36 + idx.min(60)) as u8`).
- **Confidence:** Verified.
- **Reachable path / impact:** A clip with >61 transients maps all later notes to key 96, retriggering slice 60; slices 61–91 are unreachable.
- **Fix direction:** Use `36 + idx` (`idx < 92`); test 70 transients produce distinct keys.

### P2 — Frozen take-lane swipe still comps clips

- **Where:** `crates/daw-ui/src/timeline.rs:2650-2688` (take-lane interaction not guarded by `frozen`; labels/layout are), `crates/daw-core/src/model.rs` comp functions have no frozen check.
- **Confidence:** Likely (code path).
- **Reachable path / impact:** Expand takes → freeze the track → swipe the take row: clips are split/comped on a frozen track, but the frozen render does not reflect it.
- **Fix direction:** Skip take-lane interaction when frozen; test freeze-after-expand.

### P2 — Parked failed takes remain RAM-only with no recovery snapshot

- **Where:** `crates/daw-ui/src/recording.rs:1153-1161` (parked samples), `crates/daw-ui/src/project_files.rs:132-137/612-630` (recovery serializes only `Project`, gated on `is_dirty`).
- **Confidence:** Verified (carried over from the prior audit; still open).
- **Reachable path / impact:** A commit fails on a clean project; `is_dirty` stays false, no recovery file is written. A crash/kill loses the only copy.
- **Fix direction:** Force a recovery write (or a sidecar WAV) when parking; stream takes to disk as the long-term fix.

### P3 — grouped backlog

- **`metrics.ps1` is Windows-only:** `-match "\\$crate\\"` (lines 36-37, 53, 86, 98) leaves `$cs` empty on Linux, then `$cs.FullName` is null and `Select-String` throws; `$PWD.Path + '\'` (66, 100, 105) is wrong there too. Fix separators (`[\\/]`, `[IO.Path]::DirectorySeparatorChar`) and guard empty path lists. This pass used a bash inventory.
- **Committed audit docs are stale:** `DEEP_ANALYSIS.md:3-6/315-318` was committed in `f8258ab` but says tree `3731e26` and 341/349 tests; `AUDIT_FINDINGS.md:8/232` says three commits/328 tests. Current tree is 380 tests (379 passed +1 ignored). Annotate or regenerate at the commit that includes them.
- **`clack-extensions` is not workspace-pinned:** `crates/daw-plugins/Cargo.toml:10` repeats `version = "0.2"` while `clack-plugin.workspace = true`; a future root bump can resolve two versions and break entry/host type identity.
- **UI crosses the engine boundary for plugin DSP/IDs:** `crates/daw-ui/src/device_chain.rs:1079/1357`, `audio_clip_editor.rs:915`, `clap_ui.rs:1293-1297` call `daw_plugins` helpers/IDs directly. Re-export through `daw-engine` to avoid drift.
- **Warp-marker split bounds are inclusive:** `model.rs:4058-4059/4072-4074` keep markers at the half's start (`>= start`/`>= cut`), contradicting the stated `[start, end)` strictness. Cosmetic today (`TempoClipRender` ignores start markers) but breaks the invariant.
- **EnvFollower “no source” cleanup means “follow self”:** `model.rs:2064-2073/2825-2834` set `source_track_id = None`, which the engine reads as the host track's own peak (`graph.rs:709-720`). Deleting a source can wake a previously silent follower.
- **Meter param descriptor violates its range:** `framework.rs:446-454` declares `0.0..=1.0`; `:476-479` returns drum masks up to 4095 / GR dB. OverDAW doesn't clamp, but a validating host would.
- **Preview decode error clears a newer request:** `media.rs:230-233` unconditionally clears `preview_pending`; an error for bad file A wipes a newer request for B. Clear only when the path still matches.
- **Stale stem selection:** `project_files.rs:1265-1274/1291-1306/1699-1702` can keep dead IDs so `can_export` is true while `stem_items()` is empty (silent no-op), and a mid-render project switch keeps `initialized=true`.
- **`MoveEffect` boundary arithmetic:** `device_chain.rs:1263` `(index as i32 + dir) as u8 + 1` underflows/overflows if called at `index=0, dir=-1`; the UI disables the arrow today, but any new caller is unsafe.

## Plan item verdicts (f8258ab implementation)

| # | Verdict | Evidence |
| --- | --- | --- |
| 1 | **Partial** | Loop resize/retime/markers/frozen guards present, but `retime`/section ops use inconsistent loop duration semantics → P1. Frozen straddle intentionally drops the freeze. |
| 2 | **Correct** | Curve preservation, batch carry + clipboard use, same-plugin guard, modulator remap, EnvFollower cleanup all present; note `None` = self on cleanup (P3). |
| 3 | **Partial** | Comp early return/sync/unique IDs, scale length, SMF mute correct; history labels present but `active_take` often reports “Edit Notes” and slip+resize falls through; label tests cover only three cases. |
| 4 | **Correct (code)** | CC64 damper/latch/retrigger/clear paths and Drums `sync_params`/meter encoding are correct. Tests are helper-level; see P2 test matrix. |
| 5 | **Correct (code)** | One-shot cache, ODSL clamp, explicit empty-ODX1 save/load + restart correct; markerless-preset Undo remains P2. |
| 6 | **Partial** | Normalization math exact; `solo_audible` used at both sites. Return stem only correct for direct, non-frozen, post-fader, centre-panned feeders → two P1s. |
| 7 | **Correct** | Slot-reset, frozen utility, compensation resets, pre-fader fast path, send snap, CC123 synth-damper removal all present and tested. |
| 8 | **Partial** | EnvFollower source/smoothing/unipolar and CLAP slot cleanup correct; peak is callback-wide max (P2); same-pass group→group sidechain still silent (P2). |
| 9 | **Partial** | Sources/IDs, release APIs, scale table, comment correct; `dispatch_fx_out` missed the source/ID requirement, chord/arp regressions → three P1s. |
| 10 | **Correct** | Transients silence/DC guard and looped TempoClip window correct; looped path untested. |
| 11 | **Partial** | Guard-take safety except the direct-`finish_recording` dirty/undo hole (P1); transient clears, touch underlying, drop-to-new-track, preview all present; latch/double-undo P2s. |
| 12 | **Correct** | Export dialog, stem-init/pruning, palette guards, CLAP reactivation/sidechain/remaps, master automation suppression, audio settings, tempo Apply all match. |
| 13 | **Partial** | Devices cache/eq_drag/frozen cards/snapshots/remaps/slider undo correct. **Both Mixer sub-bullets missing**: frozen rack guard and master-removal deferral (P2). |
| 14 | **Partial** | MIDI unroll, take offsets, waveform, ExpandTakes, drop filter, lane index, warp add, fade gate, slicing present; looped audio split is still lossy (P1), mixed swipe gate remains. |
| 15 | **Correct** | Speed ratios, ArrowRight clamp, reversed ramp, ghost frozen, drum step/gesture, scale-lock, clipboard batch, slider step, overview height all match; ramp/ExpandTakes tests missing. |

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Healthy | Touched paths allocate/lock/log nothing; `assert_no_alloc` covers arp/modulators; new peak bookkeeping is RT-safe. |
| Timing & tempo | At risk | Looped `duration_secs` semantics break move/retime/section ops (P1); core non-loop timing math holds. |
| CLAP & built-in plugins / PDC | At risk | Sustain/state/sidechain cleanup correct, but hardware panic leaves CLAP voices (P1), one-shot stop, offline restart sidechain (P2). |
| Recording, export & file safety | At risk | Atomic core holds; guard-Save take loss (P1), return-stem math/routing (P1s), stem normalization (P2). |
| Persistence & formats | Healthy | No new serialized fields; SMF mute skip correct; looped legacy `duration_secs` meaning is the semantic exception. |
| DSP correctness | Healthy | No new NaN/denormal/clamping regressions found in built-in kernels; chord/arp issues are MIDI routing, not DSP. |
| UI focus, shortcuts & DPI | Healthy | Guard routing, Escape ownership, frozen/device gating, docked dialogs hold; only P2/P3 polish. |
| Undo / clipboard / automation | At risk | Batch automation correct; guard-Save dirty loss (P1), Touch/Latch first-frame and double-undo (P2s). |
| Perf & scalability | Healthy | No new unbounded work; chart: 74k LOC, largest files unchanged in kind. |
| Tests & CI | At risk | Gate green at 379/1, but several plan acceptance criteria are untested; CI skips feature backends/macOS. |

## Prior audit re-verification (DEEP_ANALYSIS at f8258ab)

- P1-1 (guard Save take), P1-2 (parked-take overwrite), P1-3 (undo mid-recording), P1-4 (hand-edit lane state) — **Done**, with tests (`guard_save_*`, `start_recording_refuses_while_a_take_is_parked`, `undo_redo_and_history_jump_are_guarded_during_recording`, `device_param_edit_*`). The guard-Save fix is incomplete for the no-path/cancel case (P1 above).
- P1-5 (in-process live CLAP isolation) — **Still open** (known deferred).
- P2s: RAM take streaming, total decoded-cache bound, strict truncated-media rejection, PluginTail, audio-thread drain budgeting, control-chase indexing — **Still open**; stem-overwrite and non-finite guards **Done**.
- The committed `DEEP_ANALYSIS.md` header/test counts are stale (P3).

## Recommended sequence

1. **Take safety:** guard-Save dirty/undo bookkeeping; then real-frame-order auto-write tests and Latch guard.
2. **Loop semantics (single coordinated change):** decide `duration_secs` meaning; fix `retime`, `set_follow_tempo`, section ops, UI split/trim, and legacy migration; add the loop matrix tests.
3. **Note FX:** distinct chord IDs, per-step note-offs in the catch-up loop, source/ID dispatch; tests at 2048 frames/BPM 300, chord-through-synth, live toggle.
4. **Return stems:** preserve pre/post semantics, pan, automation, frozen/group recursion; compare exported RMS/stereo against live.
5. **Hardware panic:** broadcast CC64-up/choke in `AllNotesOff`; fix CC64-down routing; test with a mounted built-in CLAP instrument.
6. **Item 13 gaps:** defer master-FX removal through `MixerOutput`; freeze-guard the mixer rack.
7. **Test/CI gate:** add the plan's missing acceptance tests, feature/macOS/overdaw-clap CI jobs; fix `metrics.ps1` for Linux and refresh the committed audit docs.
8. P2/P3 polish (EnvFollower chunk peak, offline sidechain restart, stem normalization, slice keys, take-lane freeze, preview/stem-selection edges).

## Not checked

- Manual GUI, listen, device, and 150% DPI passes; no human ear verification of chord/arp/return-stem output.
- Live third-party CLAP crash/hang behaviour and `PluginTail` (known deferred).
- Windows/macOS builds and `--features asio,jack,pipewire,realtime*` (not compiled here).
- The primary `polish/m3-ui-followups` checkout was not tested: it is 36 commits behind and missing `note_fx.rs`/`loudness.rs`, so it cannot host this plan.
- No fuzzing of project JSON/SMF/audio decode.

## Appendix — metrics (bash equivalent; `metrics.ps1` failed on Linux)

```
Root: repo @ f8258ab
daw-core        files=10  LOC=10655  #[test]=87
daw-engine      files=16  LOC=19269  #[test]=136 (135 run + 1 ignored)
daw-plugins     files=13  LOC=4756   #[test]=26
daw-ui          files=30  LOC=39534  #[test]=131
overdaw-clap    files=1   LOC=6      #[test]=0
Total           files=70  LOC=74220

Largest files:
  7743 crates/daw-ui/src/timeline.rs
  7164 crates/daw-core/src/model.rs
  5718 crates/daw-engine/src/graph.rs
  4958 crates/daw-ui/src/piano_roll.rs
  3549 crates/daw-engine/src/clap_host.rs
  3392 crates/daw-ui/src/main.rs
  2901 crates/daw-ui/src/theme.rs
  2383 crates/daw-ui/src/recording.rs
  2369 crates/daw-ui/src/mixer.rs
  2116 crates/daw-ui/src/project_files.rs
  1967 crates/daw-engine/src/export.rs
  1659 crates/daw-engine/src/sequencer.rs
  1571 crates/daw-ui/src/device_chain.rs
  1477 crates/daw-ui/src/clap_ui.rs

Gate: fmt exit 0 · clippy exit 0 · test exit 0 (379 passed, 1 ignored).
```
