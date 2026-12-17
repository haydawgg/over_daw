# Bounce to New Audio Track: return routing

**Reproduce:** Open the four-bar demo. On the synth track add a pre-fader send at 100% to a return. Close the synth fader and pan the dry signal hard left. The return still plays in stereo. Run **Bounce Track to Audio on New Track** from Find a Command, then save and reopen the project.

On the old build the print is flat and the return goes silent. The fixed build prints the audio at the pre-fader tap; the new track keeps the closed fader, hard-left pan and unmodified pre-fader send. All-post-fader bounces still print the source fader and pan as before. Send automation, including a route established only by a lane, follows the new track.

| Before | Fixed |
|---|---|
| ![Old native view: the bounced clip and waveform are flat](before.webp) | ![Fixed native view: the fader is closed, with signal in the bounced clip](after.webp) |

[Play the comparison](listen.mp4). Four seconds with the old bounce (silence), then the same four seconds with the fix. The pictures are native app frames, not a live recording; the audio is the actual return from each independently saved project. No normalization or gain matching.

## Check it locally

The tests use the real engine to render the source, the UI's normal completion path to commit the new track, and the real engine to render the return again. They cover a wet-only pre-fader mix and a post-fader return with no static send and two moving automation lanes. To also write their generated projects and before/after 8 kHz float WAVs:

```sh
OVERDAW_BOUNCE_PROOF_DIR="$(mktemp -d)" cargo test -p daw-ui --lib bounce_to_new_track_preserves
```

For the native comparison, both builds used the same generated wet-only project, 1280 × 800 Linux app window, 48 kHz synthetic/virtual audio setup and scripted Start Screen → Recent → command palette → Bounce → Save. A fresh export-worker process then opened each saved document and rendered its return over the original four bars. The old return was zero across all 768,000 channel samples. The fixed return peaks at 0.509838 against 0.509838 before bouncing. Its maximum sample error after the first 8 ms is below 0.000001; the audio clip's existing short anti-click fade changes the onset. No physical interface, third-party plug-in or native Windows/macOS session was used.
