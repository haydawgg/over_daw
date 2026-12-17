# Delay: the same return, one tempo change

Start with the 15-second [workflow](performance.mp4). The track feeds a delay return; its fader still carries the original sound. Watch the repeat spacing when the tempo changes and the **Duck** readout while notes play. Duck is *wet gain reduction*, not the input level. The live detector does not change the repeats already in the feedback loop.

| Clip | In the app | Evidence |
| --- | --- | --- |
| Before | Dotted Eighth at 1.00 s. The first and last generic sliders move: 500 ms and an insert-style 35% Mix on a return. No sync. | [1080p60](before.mp4) · [FLAC](before.flac) · [waveform and spectrum](before.png) |
| After | Same input. Return remains wet. 375 ms at 120 BPM → 468.8 ms at 96 BPM (4 s) → 375 ms when looping (9 s). Space pauses and resumes at 13.50/14.25 s. | [1080p60](after.mp4) · [FLAC](after.flac) · [waveform and spectrum](after.png) |
| Workflow | Dotted Eighth → Ducked Lead at 1.80 s. Drag Duck from 80 to 18%; Undo/Redo at 4.12/5 s. Escape dismisses the open grid without committing at 6.62 s. Select triplets at 7.97 s. Free at 10.53 s restores the stored milliseconds. Adjust Time, compare Slapback and Ducked Lead. | [1280×800](performance.mp4) · [FLAC](performance.flac) · [waveform and spectrum](performance.png) |
| Parameter window | Open Params, step through three presets, close it, drag Tone from 4.8 to 1.3 kHz then double-click to reset to 6 kHz. | [1280×800](panel.mp4) |
| While recording | Enter a one-bar count-in at 0.40 s, apply Ducked Lead at 3 s while recording, stop at 5.05 s. No physical input was recorded. | [1280×800](recording.mp4) |
| Small screens | Select a preset and scroll to the bottom at 0.72 s. Timing, live reduction and all six sliders share one view. Reduce Motion enabled. | [960×540](compact.mp4) · [768 logical pixels wide at 125%](zoom.mp4) |

### What the recordings caught

- [Pass 1](pass1.mp4), 0 and 4 s: a negative zero on Duck and a stale disabled Time thumb when the text changed to 468.8 ms. [Pass 2](pass2.mp4) uses the actual synced value and formats zero consistently. The first 74,400 audio frames cancel exactly. The slightly wider column gap moves the same pointer input to a different Duck value during the drag (difference peak −54.56 dBFS, RMS −79.02 dBFS).
- [Pass 2 at 960×540](pass2-small.mp4), 0.72 s: the row holding Sync and the reduction meter scrolled away. The [corrected view](compact.mp4) shortens the ruler and puts reduction on the timing row. The two final compact renders produced identical audio.
- These three diagnostic clips are intermediate builds. The baseline uses `b51f448` with capture instrumentation only. The final after/workflow/panel/recording/compact/zoom clips use the submitted code (`01c68f0`; subsequent changes here are documentation and evidence only).

### Audio checks

Measured from the engine's original 48 kHz stereo float samples, **not by ear**. Files for review use 16-bit FLAC or AAC in the MP4. Each PNG shows both channels above the logarithmic spectrum across the same 15 seconds. No normalization. The only obvious break in the comparison spectrum is the scripted pause and decaying tail.

| Render | Sample peak, dBFS | RMS, dBFS | Integrated LUFS | Max absolute channel mean |
| --- | ---: | ---: | ---: | ---: |
| Before | −5.36 | −21.05 | −18.934 | 0.000298 |
| After | −6.28 | −21.62 | −19.733 | 0.000277 |
| Workflow | −6.74 | −22.10 | −20.229 | 0.000187 |
| Recording | −5.07 | −23.42 | −20.945 | 0.000246 |
| Panel | −7.36 | −21.79 | −19.969 | 0.000360 |

LUFS uses daw-engine's loudness implementation. Before and after null for exactly 48,000 stereo frames. The full difference peaks at −13.80 dBFS with −29.20 dBFS RMS; both routing and repeat time change. L/R correlation after is 0.875. At preset, tempo and loop boundaries the largest absolute channel step is respectively 0.03787, 0.12639, 0.09471, below the surrounding 5 ms maxima of 0.09880, 0.20400, 0.23375. At recording stop the step is 0.00544 vs 0.18009 nearby. This check rules out a conspicuous isolated large step there, not all audible artifacts. The impulse regression in `live_export` isolates timing independently of the musical recording and checks the written WAV too.

### Reproduce the sequence

This is the desktop app under headless Weston, Mesa software rendering. The white pointer shows injected native egui input. Only the developer capture scenario replaces physical devices: a deterministic 60 Hz clock advances the actual live graph 800 stereo frames per picture in chunks of at most 128 frames. The **Audio Offline** badge reflects the lack of a physical output, not a dubbed soundtrack. Capture can take longer than real time. The fixture loads OverDAW's own starter demo and opens Devices with an 85% send from track 1 to a Delay return, master 60%, 120 BPM/4:4 to 96 BPM/3:4 at tick 7680, loop ending at 15360. No external song or plug-in is required. Transport readouts follow the UI refresh: allow a frame (16.7 ms) either side of an audio boundary.

With FFmpeg on Linux and a display at least as large as the requested frame, from the repository root:

```sh
set -eu
cargo build --release -p daw-engine --bin overdaw-plugin-host
cargo build --release -p daw-ui --bin daw-ui
out=$(mktemp -d)
mkfifo "$out/run.ppm"
ffmpeg -nostdin -loglevel error -f image2pipe -framerate 60 -vcodec ppm \
  -i "$out/run.ppm" -c:v libx264 -crf 19 -preset veryfast -pix_fmt yuv420p "$out/screen.mp4" &
encoder=$!
OVERDAW_CAPTURE="$out/run.ppm" OVERDAW_CAPTURE_SCENARIO=delay \
OVERDAW_CAPTURE_SCRIPT=docs/ux-prs/tempo-delay/performance.txt \
OVERDAW_CAPTURE_SIZE=1280x800 OVERDAW_CAPTURE_FRAMES=900 \
  target/release/daw-ui
wait "$encoder"
ffmpeg -nostdin -loglevel error -i "$out/screen.mp4" -i "$out/run.wav" \
  -c:v copy -c:a aac -b:a 192k -movflags +faststart "$out/workflow.mp4"
echo "$out"
```

The text files are event lists: zero-based frame, logical x, logical y, action. Use `after.txt` at 1920x1080 for 900 frames, `panel.txt` for 315 or `recording.txt` for 360 at 1280x800. For 168-frame compact runs set `OVERDAW_CAPTURE_REDUCE_MOTION=1` and use `compact.txt` at 960x540, or `zoom.txt` at 960x720 with `OVERDAW_CAPTURE_SCALE=1.25`. The old build needs the capture-only shim to replay `before.txt`; replaying it on this version produces the new behavior.

### Callback budget

`cargo test --release -p daw-engine --test live_export delay_budget -- --ignored --nocapture`. Linux cloud CPU, optimized build (opt level 2, LTO off, 16 codegen units), 48 kHz stereo, 100 warmups and 12,000 unpaced callbacks per run, A/B/B/A. Same demo, loop/tempo, one insert, old Dotted Eighth vs new Dotted Eighth plus Duck 80%. Averages combine two runs per side; worst time and over-budget count include both. This is elapsed wall time including scheduler stalls, **not** hardware xrun telemetry.

| Frames | Mean µs before → after | Load before → after | Worst ms before → after | Over deadline out of 24k |
| ---: | ---: | ---: | ---: | ---: |
| 64 | 23.26 → 23.95 | 1.74 → 1.80% | 5.25 → 24.28 | 10 → 3 |
| 128 | 34.96 → 30.75 | 1.31 → 1.15% | 4.70 → 8.73 | 4 → 2 |
| 256 | 54.53 → 62.44 | 1.02 → 1.17% | 2.58 → 38.25 | 0 → 3 |

Results were noisy: a second A/B/B/A pinned to one busy core measured up to 74.71 ms after and 46.85 ms before, with 290 and 176 late callbacks across sizes respectively. This is not a speedup claim. At 1080p, after five warm-up frames, app UI work excluding framebuffer readback, audio rendering and encoding had median/p95/max of 1.043/2.683/226.378 ms before and 1.057/1.882/48.284 ms after. These are not display frame times. A stereo instance preallocates an extra 364,800 bytes at 48 kHz for the slowest quarter note.
