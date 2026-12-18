# Groove Studies: three ways to shape one bar

A native, opt-in design lab inside OverDAW. All three instruments edit **Velour**, the same original one-bar drum pattern: four voices, 16 sixteenths, 108 BPM. Switch views without losing the selected hit or resetting the song.

| Phase Dial · place | Accent Press · shape | Pocket Bench · nudge |
|:---:|:---:|:---:|
| [![Phase Dial](gallery/dial.webp)](gallery/dial.webp) | [![Accent Press](gallery/press.webp)](gallery/press.webp) | [![Pocket Bench](gallery/bench.webp)](gallery/bench.webp) |

**Design question:** If the drummer asks for a little more movement, which surface makes the answer easiest to find?

1. **Phase Dial** puts one voice on each concentric ring and aligns shared attacks on a spoke. Click a dot to place or erase a hit. *Rotate* moves the selected voice a sixteenth against the others. The outer ring is the kick; the inner ring is the rim.
2. **Accent Press** turns velocity into the height of a two-ink print. Drag from left to right to draw a phrase, including across empty steps. One Undo reverses the whole stroke.
3. **Pocket Bench** magnifies timing around the nearest sixteenth instead of making you zoom a piano roll. Each row is one beat. Drag a hit left or right of its center mark to lead or trail the grid; the inspector reports ticks and milliseconds. Rests stay silent. The downbeat cannot move before the start of the bar.

## Try it

From a checkout of `ui/native-form-studies`, with the usual [OverDAW build prerequisites](../../README.md):

```sh
cargo run --locked -p daw-ui -- --groove-studies
```

Use the tabs or **1 / 2 / 3**. Choose Hi-hat, press **2**, paint a rising accent, then press **3** and nudge one of those hits late. Press **P** to hear that version. Switch back to **1** to see its pattern. Use **Undo** (Ctrl/Cmd+Z) to walk the gestures back separately.

- **← / →** select a step. **↑ / ↓** select the voice. **X** toggles the selected hit. **A / D** rotate, adjust velocity, or change timing according to the active view. The same edits have visible controls. Short windows scroll vertically.
- **Audition bar / P** snapshots the score, synthesizes one bar with OverDAW Drums, and sends it to the default output through OverDAW’s native preview path. It does not loop, record, scan plug-ins, or start on launch. Without audio output, the editors and MIDI export still work.
- **Export MIDI / Ctrl/Cmd+E** saves a new Standard MIDI File: tempo, note velocities, microtiming, and General MIDI percussion channel 10. Import it in OverDAW with a drum instrument to bring it into a real project. Existing destination files are never replaced.
- The scratch score is not saved between launches. **Reset demo** is undoable. Launch without the flag to open the regular DAW. Compare the [original step editor](gallery/original.webp); the lab does not replace it.
- **In the regular editor since OverDAW 1.0:** Accent Press is the step editor's velocity lane (drag a contour across the selected drum's steps; one drag is one Undo), and Pocket Bench is the selected hit's **Timing** ruler (Alt+←/→ in the grid). Timing is saved with the project. Phase Dial stays here. See [the editor at 1600×900](gallery/in-editor.webp) and [at 1080p with 150% scaling](gallery/in-editor-150.webp).

## Checks

```sh
cargo test --locked -p daw-ui --bin daw-ui
```

The three screenshots are real 1060×790 Linux app windows, with the same hi-hat selected. Compare [the 520×470 layout](gallery/compact.webp) and [the editing actions after scrolling](gallery/compact-actions.webp). The regular editor is a separate, no-flag capture at the same 1060×790.

Seven focused tests cover pointer editing and gesture Undo, keyboard switching, timing bounds, MIDI round-trip and overwrite protection, sample-timed synthesis, and preview through the DAW master. The [desktop smoke run](https://github.com/haydawgg/over_daw/actions/runs/50190699366) exported the 20-hit bar, changed one hi-hat from velocity 72 at tick 1458 to 80 at tick 1452, then recovered the original MIDI byte-for-byte with two Undos. Its chooser returns a temporary test destination; playback uses virtual Linux audio, not a physical interface. These are design prototypes, not changes to arrangement, project persistence, or the production audio engine.
