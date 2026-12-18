# Sound Field and Cue Desk

Two signature tools placed where you already work, not separate windows. **Sound Field** is the Mixer's **Field** mode, beside its precise faders. **Cue Desk** docks beside the arrangement, opened from the **Cue** button in the Sections lane. Both use the one main transport and the one Undo history. No project-format change, plug-in install or browser is required.

1. Check out this PR and run `cargo run --locked -p daw-ui --bin daw-ui` (see the [desktop build notes](../../README.md) for system dependencies). For projects using isolated third-party CLAP plug-ins, also build `cargo build --locked -p daw-engine --bin overdaw-plugin-host` in the same profile.
2. Open any project normally. For a direct comparison with the prototype, use **File → Open Project** and select [glass-transit.overdaw.json](glass-transit.overdaw.json), included next to the prebuilt executables. It contains the original 112 BPM written score and starting mix: four tracks, sixteen clips, 61 MIDI notes, and the sections Wake, Climb, Fold and Rush. It uses only OverDAW’s built-in sounds. Without the file, **File → Start Screen → Sketch a song** works too.
3. For Sound Field, switch to **Mixer** and choose **Field** in its header (**Faders** returns to the strips). For Cue Desk, click **Cue** in the Sections lane header; its × closes it. Find Command knows both as *Mixer: Sound Field* and *Sections: Cue Desk*. If Play is disabled, select an output under **Audio**.

### 02 / Sound Field

Play the project and drag the Glass dot left, then down. Side-to-side sets stereo pan; height uses the mixer's fader scale. Press Undo to hear both axes return together. The numbered track roster is useful if several dots overlap. Selecting a dot selects that track in the Mixer, and the reverse. Click a dot and use arrows to nudge it (Shift = finer); the selected track also has precise pan/level sliders, mute and Undo/Redo. The halo follows the engine's stereo peaks.

A dot moves exactly like its fader: Read automation holds the automated axis during playback, and Touch, Latch, Write and Trim write the same lanes a fader would. A **VCA** appears as a wide level-only handle at the centre: moving it scales its tracks, whose own dots keep their pre-VCA positions.

These are the project's real faders, not monitor-only offsets: save the song to keep your mix edits. Selecting a dot does **not** select or arm a track in the DAW. Routing, sends, groups and inserts are unchanged. Frozen faders stay locked. While playing in Read mode an automated axis displays its lane value and cannot be overridden here. Touch/Latch uses the existing per-track write mode; use the normal mixer to set it.

### 03 / Cue Desk

With the pointer over the Cue Desk and playback stopped, press **2** to stage Climb, then **Space** to play. The 1–9 keys pick sections only while the pointer is over the panel; elsewhere they keep their usual jobs. While playing, select Rush: it is marked **NEXT** until the audio thread launches it at the next reachable bar line. A later selection replaces it; the same selection again or **Cancel cue** clears it. The downbeat is calculated in the song’s meter and tempo map, not with a UI timer. The dial shows beat position and up to four source-track rings of MIDI onsets or audio-clip occupancy in the current bar; they describe the written score, not measured loudness.

**Hold section** temporarily loops the current section, following subsequent launches. Releasing Hold, closing the Cue Desk, stopping or seeking restores the original loop. The project arrangement and saved loop are never rewritten by Cue Desk. If the project already has Loop enabled, that loop takes precedence: turn it off to cue outside its bounds or use Hold. A sub-bar loop with no reachable downbeat cannot launch a quantized cue. Recording/count-in/finalization locks cue navigation. Playback confirmation comes from engine telemetry, so visual feedback can trail the rendered boundary by a frame or buffer.

### Same song, three native screens

[Watch the 9-second silent native walkthrough](evidence/06-native-walkthrough.mp4): drag the Kick in Sound Field, then stage Climb and cue Rush from the running song. The next-section indicator stays on screen until the engine confirms the launch. [After the fader drag](evidence/07-field-after-drag.webp) · [Rush queued while Climb is playing](evidence/08-desk-rush-queued.webp). The full untrimmed 13-second recording is also in the CI gallery.

[Normal Arrangement](evidence/01-arrangement.webp) · [02 Sound Field](evidence/02-sound-field.webp) · [03 Cue Desk](evidence/03-cue-desk.webp)

![Sound Field in the desktop DAW on the Glass Transit session](evidence/02-sound-field.webp)

![Cue Desk in the desktop DAW on the same session](evidence/03-cue-desk.webp)

Compact window at 160% UI scale: [Sound Field](evidence/04-compact-field.webp) · [Cue Desk](evidence/05-compact-desk.webp). Sound Field reflows into one column. The Cue Desk needs a little width beside the arrangement; in a window too narrow to dock it, it closes and says so.

### Review evidence

The **Native live views** check builds the actual desktop entry point (not a mock renderer). Its Linux gallery contains a baseline of the same project in Arrangement, both views and compact-width captures and a silent, scripted pointer/keyboard walkthrough recorded from that same binary. The preview uses a virtual audio output, not a physical interface. Build artifacts include the DAW and its matching isolated plug-in host for testing on Linux and Windows; these are unsigned preview builds, not an installer or release.

The native tests cover the Mixer and Sections entry points, input routing, compact layout, actual rendered stereo changes, preserving sends/arming and Undo, Read/Touch behavior, variable tempo and meter, loop-wrap boundaries, Hold and transport cancellation. Hardware audio latency, physical MIDI, and native screen-reader behavior need hands-on review.
