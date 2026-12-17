# Create Submix evidence

All visuals come from OverDAW itself. The 1920×1080 before and after clips use the same factory Starter Mixer state and scale. The **before** build is the pre-work main (09a905f). The desktop **after** capture uses source tree c05e763102f90761fa64bef8fb582660cc8de4fd, integrated with 0c4ba64 (#95). The compact and live-session captures use the preceding source tree 1862f5c713692979d4334495f086d1f4dae9a80a, integrated with c96a4f8 (#92). The intervening recording publication changes do not affect those captures. The evidence commit only adds this directory.

| Recording | Where to look | What to check |
|---|---:|---|
| [Before](before.mp4) | 00:11.5, 00:19.5 | Both strips route to the manual Group. One Undo later Bass is back on Master, but Lead and the Group remain. |
| [After](after.mp4) | 00:05.8, 00:07.4 | Two chosen channels, Master preview; the app selects Music at 0 dB, and both source strips say Music. Lead's 35% Reverb send remains. |
| [After](after.mp4) | 00:09.2, 00:11.3 | One Undo removes Music and restores both routes. Redo reinstates the bus and both routes. |
| [Compact](compact.mp4) | 00:06.1, 00:07.9, 00:13.3 | At 768×540 with Reduce Motion on, list columns and footer fit; Music comes into view; choosing Music and Lead together displays their output mismatch and disables Create. Escape clears the chooser without changing those routes. |
| [Live session](session.mp4) | 00:02, 00:15.5, 00:29.7 | The group is established before playback. The re-opened chooser explains why it cannot create a bus while playback continues. With the chooser closed, Music moves to −6.0 dB and its meter responds; the individual controls and send stay in place. |

The workflow clips encode scripted framebuffer input at 16 fps (before/after) or 12 fps (compact) independent of capture wall time. The session clip trims the beginning using the original virtual ALSA sample clock and contains the sound produced by the running app. Software-rendered video readbacks can cause engine overrun indicators; these recordings are not GPU, device, or hard-real-time acceptance tests. Comparing the successive preview, creation, cancel and history frames at normal, half and quarter-speed equivalents exposed the staggered output labels, overly remote first-pass entry, old generic Undo name, and later header/row alignment. The final clips re-check all four corrections.

## Reproducing the visuals

Use the repository's native developer capture entry point with `OVERDAW_CAPTURE=-`, `OVERDAW_CAPTURE_SCENARIO=mixer`, `OVERDAW_CAPTURE_SIZE=1920x1080` (or `768x540` for compact), and `OVERDAW_CAPTURE_SCRIPT` pointing to the corresponding input JSON. Run on a clean profile. Pipe the PPM stream to an encoder or inspect decoded frames. The inputs use logical coordinates; a different platform, UI scale or font may need adjusted coordinates. The live clip's input JSON is untrimmed.

## Audio and timing

[Audio comparison](export-comparison.flac) and [waveform](waveform.png): **00:00–00:08** separate channels, **00:08–00:16** unity submix, **00:16–00:24** submix at half amplitude. This compressed listening copy is derived from the 48 kHz stereo Float32 exporter. All three original WAVs produced by the exact #95-integrated build were byte-for-byte identical to those used to generate these assets. Measurements are on the original float WAVs, not the FLAC.

| Render | Frames per channel | Sample peak | RMS | Integrated loudness | True peak |
|---|---:|---:|---:|---:|---:|
| Individual | 384,000 | 0.178294107 | 0.039730636 | −25.5 LUFS | −14.9 dBTP |
| Unity submix | 384,000 | 0.178294107 | 0.039730636 | −25.5 LUFS | −14.9 dBTP |
| Half amplitude | 384,000 | 0.089147054 | 0.019865318 | −31.5 LUFS | −20.9 dBTP |

The individual and unity float WAVs are byte-identical. The half render nulls exactly against the first multiplied by 0.5. Audio was analyzed with the Float32 null, waveform, sample peak/RMS and FFmpeg EBU R128, not by ear.

Run `cargo run --release -p daw-engine --example submix_proof -- <empty-output-dir>` for the three renders and a 24-channel simulated callback benchmark. [Raw timing results](engine-results.txt) used the preceding #92-integrated build, in two passes per configuration in A/B/B/A order at each 48 kHz buffer size on one pinned cloud EPYC CPU. They are engine render timings without a hardware audio callback, not on either target desktop/laptop; scheduling outliers are reported as blocks over budget rather than device xruns.
