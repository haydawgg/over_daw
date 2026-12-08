# OverDAW Audit Findings

Prioritize project and take safety, predictable recording and editing, and visual polish at common laptop sizes and 125–150% scaling.

## 1. Engine and file safety

### Start the export watchdog before the first heartbeat

In `crates/daw-ui/src/plugin_worker.rs` (`wait_for_child`), the 120-second idle timeout starts only after the first update to the worker's `.progress` file. A hang during startup, project loading, or media decoding can leave WAV export running indefinitely. Initialize the last-progress timestamp at subprocess launch and refresh it when the marker changes. Check that the worker times out both when no heartbeat arrives and when an active render stops reporting progress.

### Keep the GitHub token on API requests

In `scripts/install-free-clap-plugins.ps1`, `Find-Asset` uses authenticated GitHub API headers, and both installer paths reuse them for public release asset downloads that can redirect to a CDN. Use a separate download header set without `Authorization` for both ZIP and EXE assets. Stage each EXE in a GUID-named temporary directory and clean it up in `finally`, matching the ZIP path. Keep the floating release lookup used by `plugins/free-clap-plugins.json`, including nightly builds.

### Write recorded WAV takes atomically

`write_recording_wav` in `crates/daw-engine/src/audio_input.rs` writes directly to the destination. A disk-full error or interrupted write can leave a truncated WAV, and the separate existence check in `commit_audio_take_to_path` (`crates/daw-ui/src/main.rs`) cannot enforce overwrite policy during the write. Stage the take with `daw_core::file_io::AtomicFile`, finalize the WAV writer, then call `commit(overwrite)`. Verify that a failed write leaves an existing destination intact and the take available to retry.

### Preserve tempo on MIDI import when the project contains audio

`Project::import_midi` in `crates/daw-core/src/model.rs` checks for MIDI notes before adopting an imported tempo. A project with audio clips and no MIDI notes can therefore change tempo without rescaling clip lengths and fades. Treat existing audio clips as musical content for this check. Import a MIDI file with a different BPM into an audio-only project and verify that tempo, clip length, and fades stay intact.

### Keep at least one instrument track

`Project::delete_track` in `crates/daw-core/src/model.rs` counts all tracks, so a return track can let the last instrument track be deleted. Reject deletion of the last non-return track and explain the restriction in the UI. Verify that return tracks can still be deleted normally.

### Route Command Palette Play / Pause through the recording guard

In `crates/daw-ui/src/command_palette.rs`, Play / Pause toggles transport directly and can leave a count-in or take active against a paused playhead. Share the Spacebar behavior for an active record session and guard ordinary playback on an available audio output. Exercise the command during count-in, during a take, and with audio offline.

### Saturate the note-paste bar-length calculation

In `paste_notes` (`crates/daw-ui/src/clipboard.rs`), round up with `end.div_ceil(bar).saturating_mul(bar)` so a note end near `u64::MAX` cannot overflow when rounded to the next bar.

## 2. Failed takes and crash recovery

- **Protect edits when discarding a failed take.** `draw_project_guard` in `crates/daw-ui/src/project_files.rs` already offers **Discard Take Only** when the project also has unsaved edits. Verify that choosing it clears only `unsaved_take`, brings up the normal project save prompt, and lets the user save their edits before continuing New, Open, Demo, or Close.
- **Identify the recovery copy.** Show the project name and snapshot timestamp in `draw_recovery_dialog` before the user chooses **Recover** or **Discard**. Keep the existing single-step Discard actions in the recovery modal and the unsaved-take banner.

## 3. Recording polish

- **Stop input testing on every settings close.** Centralize cleanup of `input_testing` in `crates/daw-ui/src/audio_settings.rs` and `crates/daw-ui/src/main.rs`. Check the window close button, Escape, the top-bar toggle, and the status-bar toggle. The test stream should close when no monitoring or recording still needs it.
- **Report which audio backend is active.** Audio & MIDI Settings already invalidates its input list when the backend changes. Verify that `available_inputs` lists devices for the backend that actually opened, including after fallback. Show the effective backend and explain a fallback or rejected device setting. Keep input errors actionable with a route back to Audio & MIDI Settings, and explain when MIDI setup requires an active audio output.
- **Verify Escape cancellation.** `route_escape` already calls `finish_recording(ui_time, false)` for an active record session. Check that Escape ends both a count-in and an active take without creating a clip or writing a WAV, while dialogs that own Escape still receive it first.
- **Make the source and destination visible.** Use `Icon::Mic` for audio monitoring and retain the speaker icon for MIDI monitoring. Use consistent **Audio** and **MIDI** labels, show the armed target beside Record even when monitoring is off, and show the active input in the Record popover with a route to change it. With Track 1 armed and Track 2 selected, the displayed target should match the track that receives the take. Keep the transport monitor control compact. See `transport.rs`, `main.rs`, and `theme.rs` under `crates/daw-ui/src/`.

## 4. MIDI editing, shortcut focus, and automation

- **Verify the CLAP automation override.** `apply_param_edits` in `crates/daw-ui/src/inspector.rs` now switches an active parameter lane Off when edited and shows how to restore Read. Check that an edit in either the Inspector or floating **Parameters…** window changes the audible parameter and that a refresh from `crates/daw-engine/src/clap_host.rs` leaves the slider at the edited value. Verify that Undo restores Read. Invalidate `clap_param_cache` after a successful in-place state restore so undo and redo refresh the control.
- **Clear the Read state with the points.** Set `lane.enabled = false` in **Clear Automation** paths in `timeline.rs` and `automation_lane.rs`. Keep the gutter's **Read/Off** and **Clear** controls keyboard-accessible. Have the existing **Toggle volume automation** palette command reveal the affected lane when enabling it.
- **Verify Piano Roll note entry and fix snap bypass.** `crates/daw-ui/src/piano_roll.rs` now uses double-click to create a note in Edit and shares the Notes actions with the grid context menu. Check that single-click deselects in Edit, drag marquee-selects, and each click creates a note in Draw. Verify that right-click shows the applicable note actions. Use the effective snap step when calculating the minimum note length so Ctrl/Cmd snap bypass also works for short notes.
- **Give shortcuts to the visible editor or focused control.** Start an empty project in Arrangement focus and focus the Piano Roll when creating a MIDI clip from **+ Clip** or the Command Palette. In `replace_project`, reset `EditorFocus::Mixer` when switching back to Arrange after New, Open, or Demo. Let a focused Clip Gain or floating plug-in slider receive Arrow keys before background Arrangement and Piano Roll handlers. Verify that opening from Mixer restores editing shortcuts and that adjusting a slider leaves the clip selection and MIDI notes unchanged. See `project_files.rs`, `main.rs`, `timeline.rs`, and `piano_roll.rs` under `crates/daw-ui/src/`.
- **Wire Mixer Duplicate Track.** Route the advertised `Ctrl+Shift+D` to the selected track's duplicate action when the Mixer owns focus. Verify it works in Arrange and Mixer.

## 5. Visual and high-DPI polish

- **Keep the three floating dialogs reachable.** Add a vertical `ScrollArea` and viewport-relative `max_height` to **Export WAV**, following **Audio & MIDI Settings** and **Keyboard Shortcuts**. Raise the minimum window size to about **960×600** and verify that the bottom controls in all three dialogs are reachable at 125% and 150% scaling. Clear the Shortcuts search filter on Escape as on normal close. See `audio_settings.rs`, `main.rs`, and `project_files.rs` under `crates/daw-ui/src/`.
- **Verify stable track headers.** `crates/daw-ui/src/timeline.rs` reserves space for hidden controls in **Rows S** and exposes **Delete Track** in the track context menu. Sweep the pointer across compact headers and verify that Mute and Solo stay in place as Record, Input, and Automation controls appear. Keep deletion in the context menu and keep the header free of a hover-only **×** button.
- **Show real WAV export progress.** Put completed and total frame counts in the worker's existing heartbeat file, then show a progress bar and percentage in **Export WAV** and the status bar once totals are available. Keep the running export tied to its originating project, clear its destination and overwrite state when switching projects, and offer **Locate…** for a missing-media error even when the Export dialog is closed. See `plugin_worker.rs` and `project_files.rs` under `crates/daw-ui/src/` and `crates/daw-engine/src/export.rs`.
- **Apply Material 3 consistently through the shared theme.** Use the shared theme for the remaining stock sliders, combos, and buttons. Preserve the existing `theme::Slider::reset(...)` defaults supplied through `theme::param_with_reset` and the Mixer parameter controls. Verify double-click resets for built-in synth, Filter, Master Delay, and Master Reverb controls.

## Focused workflow follow-ups

- **Improve the existing Track Inspector.** Use a unified Instrument slot, cleaner FX cards, and drag-to-reorder. Have Mixer **INST** and **FX** jump to the relevant Inspector section, and collapse the Filter controls when off. Keep Mixer faders on a common baseline. If space above the faders gets tight, put expanded filter controls in the Inspector or a compact popover. Keep inline Controls for built-ins and use searchable **Parameters…** for third-party CLAP plug-ins.
- **Make short audio fades precise.** Add compact **Fade In** and **Fade Out** numeric drag fields in milliseconds in `crates/daw-ui/src/audio_clip_editor.rs`. In Arrangement, retain bar-aligned padding when resizing past the source and use a faint end-of-audio marker to show where silence starts.
- **Keep input modes visible.** Leave the Tip Strip off by default and put brief hints in the **Start arranging** empty state or relevant tooltips. Keep the on-screen Keyboard panel visible while **Computer Keys** is active. Keep chord velocity stems aligned to the grid and use note selection for individual velocity edits.
- **Make buried actions discoverable.** Add **Scan CLAP Plug-ins** to the palette, and use the existing track and transport controls for routine actions.
