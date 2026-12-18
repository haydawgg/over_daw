# Beat-to-export study

**Status:** protocol, not yet run. **Gates:** making Pattern Desk the default workspace. It does not gate OverDAW 1.0, which ships with Classic as the default and Pattern Desk opt-in (View › Pattern Desk, or `--pattern-desk`).

The 1.0 design review asked for OverDAW to be *pattern-fast, not pattern-only*: one transport, one Undo history, one project. Before Pattern Desk becomes the first thing people see, we need evidence from real musicians that it gets them to a finished, exported idea faster than Classic, without editing the wrong thing.

## Questions

1. **Time to first sound.** How long from launch until the participant hears a beat they made?
2. **Completion without help.** Can they finish the whole task unaided?
3. **Wrong-track edits.** Do they ever change the original when they meant the copy, or a different track from the one the editor names?
4. **Undo.** After editing the variation, does one Undo put back exactly what was there?
5. **Keyboard only and 1080p at 150%.** Do both still work end to end?

## Participants

| Group | Who | How many |
| --- | --- | --- |
| New | Has made music for less than a year, or never used a DAW | 6 |
| Experienced | Uses FL Studio, Ableton Live, Logic, Reaper or Bitwig weekly | 6 |

Two of each group do the keyboard-only session (below). Recruit at least one participant who uses a screen reader, if possible, for the keyboard session.

## Setup

- **Build:** the published OverDAW 1.0 installer for the participant's platform, not a dev build. Record the version and OS.
- **Displays:** half of each group at 1600×900 at 100%, half at 1920×1080 with 150% display scaling (1280×720 logical).
- **Audio:** the platform's default output. Headphones.
- **Fresh profile:** delete the OverDAW settings folder first so the start screen and the default layout appear.
- **Recording:** screen and audio capture, plus think-aloud. Keep each session's saved project file.

## Conditions

Each participant does the task twice, once in **Classic** and once in **Pattern Desk**, with the order counterbalanced (half start in each). Between conditions, start a new project.

## The task

Read this aloud. Don't name buttons or menus.

> 1. Start a new beat.
> 2. Make a one-bar drum pattern you like. Play it.
> 3. Put a copy of it at bar 5.
> 4. Change the copy so it's different (a fill, an extra snare, anything). Leave the first one as it was.
> 5. Undo your last change to the copy, then redo it.
> 6. Export the song to a WAV file on the desktop.

**Recording-first variant** (Pattern Desk condition only, at the end): "Now record a short idea on the Lead Synth into the song." This checks that **● Record into timeline** and the **RECORDING TO** chip lead people out of the desk correctly.

## Moderator rules

- Stay neutral. Answer "What do you think it does?" to questions about the interface.
- **Assist** only after 3 minutes without progress on a step, or if the participant asks to stop. Give the smallest hint that unblocks them and log it. That step counts as *assisted*.
- Never touch the mouse or keyboard.

## What to measure

| Measure | How |
| --- | --- |
| Time to first sound | From the first frame of the app window to the first playback of a pattern the participant changed (from the recording). |
| Step times | Start and end of each task step. |
| Unaided completion | All six steps with no assist. |
| Wrong-track edits | Any edit to the original pattern while the participant was working on the copy, or to a track other than the one in the **EDITING** chip. Count them from the recording, then confirm in the saved project: the bar-1 clip's pattern must match what they made in step 2. |
| Undo restores | After step 5's Undo, the copy matches its state before the last edit and the original is unchanged. |
| Export | The WAV exists, is longer than 5 bars, and is not silent. |
| Recording target | In the variant: the take lands on Lead Synth, and they could say where it would go before pressing Record. |
| Layout problems | Clipped or unreadable controls, anything they had to scroll to find (150% sessions especially). |
| Confidence | After each condition: "How sure were you about which clip you were changing?" (1–5). |

## Keyboard-only session

Unplug the mouse. Use only what OverDAW shows: Tab, arrows, Enter, F7 for the step grid, Shift+arrows for velocity, Alt+arrows for timing, the command palette and the menus. Record every point where the participant needed the mouse, and stop that step there.

## Decision rule

Make Pattern Desk the default only if **all** of these hold:

- New users' median time to first sound in Pattern Desk is under 2 minutes and no slower than Classic.
- At least 10 of 12 participants finish Pattern Desk without help.
- No more than 1 wrong-track edit in total across Pattern Desk sessions, and Undo recovered it.
- Undo restores correctly in every session.
- Both keyboard-only participants per group finish, or every blocker found has a fix merged.
- No blocking layout problem at 1080p and 150%.

If Pattern Desk fails any item, file each finding as an issue, fix, and rerun the failing part with new participants.

## Data sheet

Record each participant in [`beat-to-export-study-sheet.csv`](beat-to-export-study-sheet.csv), one row each:
- **Times:** seconds.
- **Yes/no columns:** `yes` or `no`.
- **`group`:** `new` or `experienced`.
- **`display`:** `1600x900` or `1080p150`.
- **`order`:** `CD` (Classic first) or `DC`.
- **Unknowns:** leave a cell blank until you know its value.

`scripts/beat-study.py` reads the session files and the sheet.

- **After each session:** check the saved project and exported WAV:

  ```bash
  scripts/beat-study.py check P01-desk.overdaw.json P01-desk.wav
  ```

  It finds the beat at bar 1 and the copy at bar 5. It checks that the copy was changed, and that the WAV is longer than 5 bars, isn't silent, and plays bar 5. It prints how many notes bar 1 plays, so you can compare it with the step-2 beat in the recording.
- **Any time:** score the sheet against the decision rule:

  ```bash
  scripts/beat-study.py tally docs/qa/beat-to-export-study-sheet.csv
  ```

  Each rule reads PASS, FAIL or INCOMPLETE. A rule already lost on a partial sheet reads FAIL straight away, for example a second wrong-track edit. The exit code is 0 for a pass, 1 for a fail and 2 while the sheet is incomplete.

## Automated coverage today

These tests run on every PR and cover the mechanics, not the human questions above:

- `pattern_desk::tests::beat_to_export_keeps_the_original_and_undo_restores_the_variation`: places a copy at bar 5, edits it, undoes, exports, and checks that bars 1 and 5 are audible.
- `pattern_desk::tests::record_into_timeline_leaves_the_desk_with_the_record_track_armed`.
- `step_editor::tests::accent_press_and_timing_edit_the_real_pattern_one_undo_at_a_time` and `at_1080p_150_percent_the_velocity_lane_and_three_grid_rows_stay_in_view`.

## Scripted walk in the real app

`scripts/walk-beat-to-export.sh` drives a built desktop binary through the same task with real clicks and keys:

1. Add a kick hit in the rack, add a stray one, and take it back with Ctrl+Z.
2. Open the full step editor, focus the grid with F7, and nudge the closed hat twice with Alt+→.
3. Place a copy from the playlist.
4. Back in the rack, pick the copy by its bar (**STEP / Step pattern · bar 5**), add a snare hit, then Undo and Redo it.
5. Save with Ctrl+S.
6. Export through the command palette.

Capture frames answer the save and export file pickers (`"pick"`) and hold until the render ends (`"wait"`), so no native dialog opens. The script then checks:

- The saved project:
  - two pattern clips, with the copy on a bar line
  - the kick added and the stray hit undone
  - the hat at 80 ticks late
  - the snare only on the copy
- The exported WAV: a real WAV, long enough to cover the copy, and audible overall and under the copy.

It needs a display, so it isn't in CI. Run it before a release:

```bash
cargo build --release -p daw-ui && scripts/walk-beat-to-export.sh target/release/daw-ui /tmp/overdaw-walk
```

Then run the per-session check on the walk's files: it should print no `FAIL`.

```bash
python3 -I scripts/beat-study.py check /tmp/overdaw-walk/walk.overdaw.json /tmp/overdaw-walk/walk.wav
```

On a headless machine, prefix the script with `xvfb-run -a`. If the run times out on a Wayland desktop, the compositor is probably throttling a window that isn't on screen: rerun with `WAYLAND_DISPLAY=` and a longer `WALK_TIMEOUT`. The output folder also gets `walk.mp4` (when ffmpeg is installed) for a quick look at the run.
