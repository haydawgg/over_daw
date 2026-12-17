# Capture the phrase you actually played

Open [the synthetic session](layered-keys.overdaw.json). It is deliberately empty:
two monitored instruments are armed behind an armed, muted audio-input track. No
third-party media, plug-ins or private recordings are involved. Open the piano
keyboard, play a few notes, then click **Capture** beside the keys. Both
instruments should get editable clips; the mic should stay empty. One Undo
removes both; Redo restores both.

| Evidence | Look for |
|---|---|
| [Before](before.mp4) / [after](after.mp4) | Same native project, window and three mouse-played notes. On untouched main the only clip appears on Vocal Mic. The final candidate puts three notes on each of Electric Keys and Glass Pad around 00:05.92, selects Keys, and opens its piano roll. These are repeated performances, not cloned MIDI timestamps. |
| [Loop, Undo, Redo, reopen](loop-and-undo.mp4) | One computer-key note held over a one-beat loop. The palette is dismissed with Escape before using the keyboard-panel Capture button. Two clips appear at 00:05.00, disappear together at 00:06.08, and return at 00:07.17. They survive saving and reopening. Final saved note starts at song tick 722 and lasts 4,312 ticks, not the 472 ticks suggested by subtracting the wrapped endpoints. |
| [Three-chord workflow](workflow.mp4) | Play on Electric Keys, switch to the mic before Capture, use the new keyboard button, save and listen in Mixer. Around 00:06.17 the piano roll contains three triads, with nine notes on each original instrument. The mic stays empty. The end shows the Devices view and Reduce Motion control. |
| [Before FLAC](before.flac) / [after FLAC](after.flac) | Master mix from each GUI-saved project, native 48 kHz 24-bit export, 0.5 s tail, no dither or normalization. The baseline is intentionally preserved as exact digital silence. For this project the bug put the performance on a muted mic; the mic was not muted after the fact. |
| [Waveform](after-wave.png) / [spectrum](after-spectrum.png) | The after render contains both panned instruments. Peak 0.221 (-13.1 dBFS true peak), -19.1 LUFS integrated; left/right RMS 0.0867/0.0770; absolute DC below 0.000003 on both channels; zero clipped samples. A repeat native export is byte-for-byte identical. |

Recordings are from the optimized eframe app using software OpenGL and authenticated
Xvfb on Linux at 1340×880. Capture samples actual frames at 12 fps, normal speed;
late frames repeat. The comparison videos are silent; use their linked offline
mixes to compare sound. The loop and workflow movies include the private live
48 kHz virtual-output monitor recorded simultaneously, not a replacement
soundtrack. Occasional virtual-device underrun/I/O messages are visible. These
recordings cannot establish physical-device latency, uninterrupted hardware audio
or 1080p60 GPU behavior. Audio was evaluated by measurements rather than by ear.

No DSP, project-format or audio-callback code changes. The new event memory
runs on the UI thread; at most 4,096 events are retained. Immutable identical
route sets share storage. Tests also cover independent hardware ports/channels,
per-input All Notes Off, holding across the 24th loop, refused partial capture,
saving and project replacement. Opaque device/disconnect behavior isn't inferred
from simulated ports.
