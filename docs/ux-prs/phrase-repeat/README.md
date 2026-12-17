# Repeating a phrase: capture notes

The matched videos are `baseline.mp4` and `after.mp4`. Both use the same
336 pointer/key samples, a 1280 × 720 window at 100%, and three demo clips
inside a 16-bar loop. The dot is the injected pointer, blue while pressed.
These stopped-transport captures are played at 24 samples per second, not
a measurement of the renderer’s frame rate.

To replay the comparison on this branch, use a disposable profile at 100%
display scale. These are real UI inputs, not an animation. Run from the
repo root with a display, FFmpeg and built release binaries:

```sh
OVERDAW_CAPTURE=- OVERDAW_CAPTURE_SCENARIO=repeat \
OVERDAW_CAPTURE_SIZE=1280x720 OVERDAW_CAPTURE_SCALE=1 \
OVERDAW_CAPTURE_SCRIPT=docs/ux-prs/phrase-repeat/compare.json \
target/release/daw-ui | ffmpeg -f image2pipe -framerate 24 -vcodec ppm -i - \
  -c:v libx264 -pix_fmt yuv420p -movflags +faststart comparison.mp4
```

The session, take and live examples use actual engine output captured to
a virtual 48 kHz device; their frame holds reflect the PCM clock. They do not
represent a physical hardware test. The 4-second FLAC excerpts begin at
6.50 seconds in the loop exports. Run the diagnostic to generate the complete
32-second float WAVs and compare against three manual copies:

```sh
cargo test --release -p daw-ui --lib phrase_repeat_render_comparison -- --ignored --nocapture
```

`pass1.mp4`, `pass2.mp4` and `meter-pass.mp4` are development diagnostics,
not recordings of the final behavior.
