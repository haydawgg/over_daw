# OverDAW · Form studies

Three playable alternatives to tracks-and-faders. They all use **Glass Transit**, an original four-bar, four-voice score at 112 BPM. Change a note, move a source, or reorder a bar; switch studies and the same session keeps playing. These are design experiments, not a new mode in the desktop DAW.

## Preview without a build

**[Download the offline preview ZIP](OverDAW-Form-Studies.zip?raw=true)**, extract it, and open `OverDAW-Form-Studies.html` in your browser. All three studies run locally. `Start-here.txt` has one gesture to try per study. You do not need to clone the repo or install anything.

Open [index.html](index.html) **from a local copy of this folder** in a modern browser. No web server, npm, Rust toolchain, audio input, account, or internet connection is required. GitHub's source browser shows the code, not the running lab.

To share a single file instead, run this from the repository root with Node:

```sh
node experiments/form-studies/pack.cjs OverDAW-Form-Studies.html
```

Open the resulting HTML file in a browser. Use the three numbered tabs to compare, and **Play demo** to hear the score from the same transport position in any study. Nothing plays until you choose it; playback stops when the tab is hidden. Edits live only in this tab. **Undo** backs out score and mix edits; **Reset demo** restores the fixture. **Export score MIDI** downloads four named instrument tracks with the written order, notes, accents, and tempo. It does not export mix levels, pan, mute state, live cues, or the demo synth sounds. In OverDAW, choose **File → Import MIDI**; use an empty project to adopt the demo tempo and meter.

## The comparison: try these three gestures

| Study | What to try | Why this shape? |
| --- | --- | --- |
| **01 · Cut Sheet** | Drag **Wake** after **Climb** (or select it and use Earlier/Later). Click a step to rotate through rest, hit, and accent. Editing a strip leaves the transport alone; **Play from Wake** starts from that strip. | A printed score with moveable paper strips makes a song's form legible before showing its small notes. Each section has a distinct pattern as well as a label. Best candidate for a native Sections-workflow experiment; not a substitute for sample-accurate editing. |
| **02 · Sound Field** | During playback, move **Wire** from one side of the field to the other; move it down to turn it down. Mute it, then Undo. | A phosphor instrument plots real stereo pan on the horizontal axis and level in dB vertically. The roster and numeric controls stay useful when sources overlap. This tests *placing* a sound by ear, not replacing every precision fader. |
| **03 · Cue Desk** | Play, enable **Hold**, then launch another section by name or **1–4**. The current section finishes its bar before the queued one takes over. | A stage prompter gives the current bar and next cue separate visual weight. The radial score is drawn from the actual notes; the clock and transport update as it plays. Latest cue wins; pressing it again or stopping clears it. At the downbeat, the current display and live status confirm that the new section started. Picking a cue while stopped sets the shared starting section. |

With focus on the step grid, arrow keys move and Enter/Space edits. On a focused field source, arrows change pan and level (Shift makes horizontal nudges finer). Each gesture also has visible buttons or native sliders. A narrow screen shows eight steps at a time, with **1–8 / 9–16** paging. Try the [same three screens at phone width](evidence/phone.webp) or the [silent eleven-second walkthrough](evidence/walkthrough.mp4).

| Cut Sheet | Sound Field | Cue Desk |
| :-: | :-: | :-: |
| ![Cut Sheet's section strips and step editor](evidence/cut.webp) | ![Sound Field's pan and level plot](evidence/field.webp) | ![Cue Desk's current section, radial score and launch list](evidence/cue.webp) |

## Reproduce the checks

```sh
node --test experiments/form-studies/session.test.cjs
# Verify the downloadable ZIP matches the current source and guide (Python 3 + Node).
python3 experiments/form-studies/bundle.py --check
# After editing the lab or its guide, run without --check to rebuild the ZIP.
# Optional UI checks. Use a Python environment with Playwright and its Chromium installed.
python experiments/form-studies/browser_smoke.py
# Test a packed file instead; optionally pass --browser /path/to/chromium.
python experiments/form-studies/browser_smoke.py --entry OverDAW-Form-Studies.html
```

The model tests decode the exported MIDI events, including note lengths, accents and order. The browser tests open the same local file as a reviewer and check real drag, keyboard and touch interactions, the shared stopped playhead, strip audition, bar-boundary cue feedback and cancellation, the named MIDI export, and measured post-master stereo output and mute. The original and an edited browser export were also fed through OverDAW's native MIDI importer and sequencer (61 and 62 notes across four tracks, respectively). The native application's import dialog, physical audio and touch hardware, Safari, Firefox, and Windows/macOS runtime behavior were not tested in this study. Browser synth and timing are not meant to represent native engine latency or sound quality.
