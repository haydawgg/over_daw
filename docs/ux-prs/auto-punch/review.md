# Auto Punch recording review

## What to try

Open **Sketch a song** in the desktop app. In Arrange, Shift-drag the ruler for an 8-bar playback loop. Ctrl/Command+Shift-drag the thin ruler strip for a smaller red Auto Punch range. Drag its right handle; repeat and press Esc before releasing. Use Undo and Redo. The gold loop, and the playhead while you edit, should stay put.

To punch a take, arm a track and choose its actual input. Set Punch In/Out for bars 5–7 and put the playhead around bar 6. Record with count-in and pre-roll both zero, then repeat from rolling playback with one bar of each. An active take owns the location and should refuse locator edits. The compact keyboard alternative is to open Search Commands and type “punch”; the ruler context menu offers exact snapped positions.

## Recording self-review

| Pass | Excerpt / observation | Result |
| --- | --- | --- |
| Baseline, native ruler | [Before locators](before-locators.mp4) at 00:10–00:14: the supposed punch chord shifts the gold loop; context menu has no Punch actions | The modifier reached the loop handler before any ruler punch action |
| Baseline, native take | [Before take](before-take.mp4) at 00:03–00:07: with both punch flags and a cursor inside bars 5–7, the WAV enters at tick 18,341, not 15,360 | The old pre-roll condition skipped seeking because the cursor had already passed Punch In |
| Initial implementation, local capture | Around 01:07, dragging an endpoint through the other appeared to erase the range; around 01:18, the options popup could bury the feature at its bottom | Changed crossed endpoints to refuse, moved Auto Punch above Count-in, surfaced both locators and disabled-state explanation |
| Refinement, native ruler | [After locators](after-locators.mp4) at 00:07–00:08 (new range), 00:16–00:18 (Esc), 00:26–00:32 (resize and history), and 00:38–00:40 (invalid drop) | Separate preview takes effect only at drop; Esc restores the original range; Undo/Redo affect the punch edit only; invalid crossing leaves the range intact |
| Refinement, native take | [After take](after-take.mp4) at 00:06–00:09 (lock), 00:16–00:17 (final WAV), 00:19–00:23 (Undo/Redo) | The take owns timing. The recorded clip starts at tick 15,360 and plays back without moving the loop; the attempted active edit does not move its endpoint |
| Refinement, native lead-in | [Count-in + pre-roll](count-in-and-preroll.mp4) at 00:03–00:12, including “Count In” near 00:04, “Pre-roll” near 00:07, “Recording” near 00:08 | Engine count-in, context playback and capture are separate phases. A rehearsal marker tests what actually lands on disk, not just what the UI says |
| Refinement, native MIDI | [MIDI punch](midi-punch.mp4) at 00:09–00:16 (notes) and 00:22–00:24 (kept clip) | New MIDI clip remains 2.25 bars, with both beat-level edges aligned. Before this refinement, MIDI bar rounding could extend the clip beyond both locators |
| Refinement, exact commands | [Precision commands](precision-commands.mp4) at 00:06–00:08, 00:12–00:14 and 00:16–00:18 | The same recorded clip range can be entered from selection, then one locator set at the playhead without moving the other bound | Contextual ruler commands use the displayed snap grid |
| Refinement, compact keyboard | [Compact commands](compact-commands.mp4) / [still](compact-commands.jpg) | The palette lists all four actions with mouse-independent keyboard entry at 960×650 and Reduce Motion |

[Before screenshot](before-locators.jpg) • [After screenshot](after-locators.jpg) • [Saved synthetic take](capture.flac) • [Measured waveform and spectrum](measured-recording.png)

## Measured audio

48,000 Hz stereo. The baseline app, the revised app and the comparisons use the same 120 BPM sample arrangement. The selected punch was 15,360–23,040 ticks (nominal 4.000 seconds). The clocked ALSA test input carries a 220 Hz decaying reference. In the lead-in run it emits an 880 Hz marker during the first 3.6 seconds after the input stream opens; Windows/macOS drivers and physical devices are outside this test. Playback audio in the clips is the application's native output; the FLAC is a lossless encoding of the emitted take's 24-bit rendition. Measurements below use the original float WAV.

| Take | Start tick | Frames | Duration | Peak | Clipped samples |
| --- | ---: | ---: | ---: | ---: | ---: |
| Before, no lead-in; cursor inside range | 18,341 | 117,475 | 2.447396 s | −15.93 dBFS | 0 |
| After, no lead-in; same cursor | 15,360 | 190,464 | 3.968000 s | −15.93 dBFS | 0 |
| After, one-bar count and pre-roll; already rolling | 15,360 | 192,000 | 4.000000 s | −15.93 dBFS | 0 |

The measured 880 Hz marker was at least 64.62 dB below the retained 220 Hz reference across 100 ms windows. The lead-in take left/right RMS was −24.89/−26.83 dBFS. The largest internal adjacent-sample step across the three emitted WAVs was 0.00603 full scale, and maximum absolute DC offset was 0.000030. The saved raw lead-in waveform can have non-zero boundary samples (as high as 0.132 full scale here); it is not a claim that raw edges are faded. The existing arrangement renderer applies its normal ~2 ms clip-edge de-click envelope in playback. Audio was evaluated by measurement, not by ear.
The new zero-lead recording starts at its intended tick, but the recorded audio is 1,536 frames (32 ms) short of the nominal 4 seconds in this virtual-stream run. The lead-in capture filled all 192,000 frames. This verifies the placement fix, not a guarantee of physical audio interface alignment or lossless callback scheduling.
Cases representing a late cursor, MIDI note before audible Punch In, and placement after project reload are separately asserted in the Rust regressions. These callbacks do not depend on the software video capture rate.

## Reproduction and provenance

- The baseline is `09a905ff895a6292bf45c6fbfc4ca9c2781eed2e`. It uses the same starter arrangement and the original app's recording UI, including its loop-bound setup. For the matched runtime scenarios, the app's existing “sections” fixture loads the sample arrangement through the native app. The regular **Sketch a song** entry and stock demo were also launched and inspected; no custom UI or edited output is used in the footage.
- The final native app was built from code tree `77cefa531d0ef860a76d878745f01dd743a814f2` (on top of `0c4ba64`, including the WAV recovery handoff). The optional asset commit leaves that Rust tree unchanged. This lane does not change the audio engine's render algorithm or project format.
- These are normal-speed iterations on a software-rendered Linux display, with uninteresting waits cut between excerpts. Pointer indicators are rendered by the app's own capture harness. Animations shown are actual native frames, not a frame-time benchmark.
- Linux software display sizes: regular 1920×1080, the compact search at 960×650, and supplementary Arrange/Mixer/Spectrum smoke views at 768 and 1280 wide and 125% interface scale. Native Windows/macOS, hardware devices, screen-reader output and GPU timing were not verified.
- Engine callback context (16 active stock inserts; 48 kHz synthetic playback, c96 verification build): p99 render work was 168/211/295 µs and max 697/312/399 µs at 64/128/256 frames respectively; median callback budget load was 4.6%/3.5%/3.1%. The clocked virtual driver reported 8/1/0 late callbacks and no stream errors or reported xruns over 1 second at each size. This is not a before/after performance claim or physical latency measurement.

Pure UI paint time without the debugger readback, and its additional overhead during recording, were not isolated by these clips. No target-PC frame-rate claim is made.
