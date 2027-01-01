# Sound Field and Cue Desk

Two signature tools placed where you already work, not separate windows. **Sound Field** is the Mixer's **Field** mode, beside its precise faders. **Cue Desk** docks beside the arrangement, opened from the **Cue** button in the Sections lane. Both use the one main transport and the one Undo history. No project-format change, plug-in install or browser is required.

1. Check out this PR and run `cargo run --locked -p daw-ui --bin daw-ui` (see the [desktop build notes](../development.md) for system dependencies). For projects using isolated third-party CLAP plug-ins, also build `cargo build --locked -p daw-engine --bin overdaw-plugin-host` in the same profile.
2. Open any project normally. For a direct comparison with the prototype, use **File → Open Project** and select [glass-transit.overdaw.json](glass-transit.overdaw.json), included next to the prebuilt executables. It contains the original 112 BPM written score and starting mix: four tracks, sixteen clips, 61 MIDI notes, and the sections Wake, Climb, Fold and Rush. It uses only OverDAW’s built-in sounds. Without the file, **File → Start Screen → Sketch a song** works too.
3. For Sound Field, switch to **Mixer** and choose **Field** in its header (**Faders** returns to the strips). For Cue Desk, click **Cue** in the Sections lane header; its × closes it. Find Command knows both as *Mixer: Sound Field* and *Sections: Cue Desk*. If Play is disabled, select an output under **Audio**.

### 02 / Sound Field

Play the project and drag the Glass dot left, then down. Side-to-side sets stereo pan; height uses the mixer's fader scale. Press Undo to hear both axes return together. Names appear wherever they fit, and the numbered roster keeps crowded tracks accessible. Dots stay at their exact pan and gain coordinates. Click overlapping dots to cycle between them, then drag the selected source or use its controls on the right. The signal path lists the selected channel’s inserts and send count. Selecting a dot selects that track in the Mixer, and the reverse. Click a dot and use arrows to nudge it (Shift = finer); the selected track also has precise pan/level sliders, mute and Undo/Redo. The halo follows the engine's stereo peaks.

A dot moves exactly like its fader: Read automation holds the automated axis during playback, and Touch, Latch, Write and Trim write the same lanes a fader would. A **VCA** appears as a wide level-only handle at the centre: moving it scales its tracks, whose own dots keep their pre-VCA positions.

Save the song to keep your mix edits. Selecting a dot follows the same record-arm preference as selecting a track. Routing, sends, groups and inserts are unchanged. Frozen faders stay locked. While playing in Read mode an automated axis displays its lane value and cannot be overridden here. Touch/Latch uses the existing per-track write mode; use the normal mixer to set it.

### 03 / Cue Desk

On wide screens choose **Perform** for larger section pads above the arrangement.
**Previous section** and **Next section** step from the queued section or playhead,
skipping starts outside an active loop. The progress bar follows the current section.
If the pads span several pages, **Earlier pads** and **More pads** let you
browse without moving the playhead. Browsing pauses page changes during playback.
Click **Follow NOW** or use **Previous section** or **Next section** to resume
following the current or queued section. Opening Perform closes the Browser.
You can reopen it from the header.
Choose **Arrange** or close Perform with **×** to restore the previous
**Tracks**, **Split** or **Editor** layout.

In Perform, press **2** with playback stopped to stage Climb, then **Space** to play. The numbered keycaps always map **1–9** to the first nine sections, regardless of the page or pointer position. In Arrange, hover over the docked Cue Desk first. Text fields, dialogs and popups keep keyboard priority. While playing, select Rush: it is marked **NEXT** until the audio thread launches it at the next reachable bar line. A later selection replaces it; the same selection again or **Cancel cue** clears it. The downbeat is calculated in the song’s meter and tempo map, not with a UI timer. The dial shows beat position and up to four source-track rings of MIDI onsets or audio-clip occupancy in the current bar; they describe the written score, not measured loudness.

**Hold section** temporarily loops the current section, following subsequent launches. Releasing Hold, closing the Cue Desk, stopping or seeking restores the original loop. The project arrangement and saved loop are never rewritten by Cue Desk. If the project already has Loop enabled, that loop takes precedence: turn it off to cue outside its bounds or use Hold. A sub-bar loop with no reachable downbeat cannot launch a quantized cue. Recording/count-in/finalization locks cue navigation. Playback confirmation comes from engine telemetry, so visual feedback can trail the rendered boundary by a frame or buffer.

### Same song, three native screens

The **Native live views** CI check records a silent walkthrough from the real binary: it drags the Kick in Sound Field, then, with the pointer on the Cue Desk, stages Climb, starts the main transport with Space and cues Rush from the running song. The NEXT indicator stays on screen until the engine confirms the launch.

[Normal Arrangement](evidence/01-arrangement.webp) · [02 Sound Field](evidence/02-sound-field.webp) · [03 Cue Desk](evidence/03-cue-desk.webp)

![Sound Field in the desktop DAW on the Glass Transit session](evidence/02-sound-field.webp)

![Cue Desk in the desktop DAW on the same session](evidence/03-cue-desk.webp)

Compact window at 160% UI scale: [Sound Field](evidence/04-compact-field.webp) · [Cue Desk](evidence/05-compact-desk.webp). Sound Field reflows into one column. The Cue Desk takes its height from the note editor and switches to a slim bar on short screens (it docks at 1080p with 150% scaling); in a window too short for even that, it stays closed and says so.

### Review evidence

The **Native live views** check builds the actual desktop entry point (not a mock renderer). Its Linux gallery contains a baseline of the same project in Arrangement, both views and compact-width captures and a silent, scripted pointer/keyboard walkthrough recorded from that same binary. The preview uses a virtual audio output, not a physical interface. Build artifacts include the DAW and its matching isolated plug-in host for testing on Linux and Windows; these are unsigned preview builds, not an installer or release.

The native tests cover the Mixer and Sections entry points, input routing, compact layout, actual rendered stereo changes, preserving sends/arming and Undo, Read/Touch behavior, variable tempo and meter, loop-wrap boundaries, Hold and transport cancellation. Hardware audio latency, physical MIDI, and native screen-reader behavior need hands-on review.
