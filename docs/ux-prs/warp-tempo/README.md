# Warped audio across a tempo change

[Watch the 7-second A/B](comparison.mp4) or listen to the two 48 kHz stereo captures: [before](before.flac), [after](after.flac). The high click on the left is the grid reference; the lower sound on the right is the warped recording. The video is a visualization of exported samples, not a screen recording of the DAW.

**Listen to the second beat.** The source is four beats at 120 BPM. There is one neutral warp pin on beat 3. The timeline drops to 60 BPM at beat 2. Before the fix, the reference clicks alone, then the recording answers a quarter second later. After the fix they strike together. The third-beat pin is in the right place in both versions.

| Beat | Grid at 48 kHz | Recording before | Recording after |
| --- | ---: | ---: | ---: |
| 2 | 24,000 | 36,000 | 24,000 |
| 3 | 72,000 | 72,000 | 71,999 |
| 4 | 120,000 | 119,999 | 119,999 |

These are zero-based sample frames. Onset is the first sample exceeding 0.1 in absolute magnitude near each beat. Repitch interpolation can cross the threshold one frame before the grid (about 21 microseconds). Both WAV exports contain precisely 168,000 stereo frames. The live callback and exported WAV also match within 1e-6 on every sample in the test. The FLAC copies preserve the mixes at 24-bit PCM resolution.

**Reproduce:** Run `cargo test -p daw-engine --test warp_tempo`. Set `OVERDAW_WARP_TIMING_WAV` to a new output path to keep the floating-point WAV. The same test was run against the original implementation to capture the before result. This synthetic fixture uses the actual decoder, scheduling, engine callback and WAV exporter, without a hardware device.
