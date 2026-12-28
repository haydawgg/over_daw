# Does the beat and recorded lead survive reopening?

This is the engineering gate for the first test installer, not a declaration of release readiness. Classic stays the default and Pattern Desk stays optional.

## Run the native Linux rehearsal

Build a local desktop and companion plug-in host. From a private virtual display or a Linux desktop:

```sh
cargo build --locked -p daw-ui --bin daw-ui -p daw-engine --bin overdaw-plugin-host
python3 -I scripts/beat_walk/test_verify.py
xvfb-run -a -s '-screen 0 1440x960x24' bash scripts/walk-beat-to-export.sh \
  target/debug/daw-ui /tmp/overdaw-beat-lead-01
```

The output path **must not exist**. No project, device settings or prior evidence is overwritten. Install PulseAudio (daemon and utilities), ALSA's Pulse plug-in, ffmpeg, and optionally Xvfb/xauth. The runner starts a private PulseAudio server with one null output and its monitor; it never asks for a microphone or connects a physical MIDI device. Use `WALK_SIZE=1280x720` for an additional narrow-window run; `WALK_TIMEOUT` is seconds **per process**. GUI videos are frames of interaction at 12 fps, not recordings of real-time note lengths.

1. The real desktop starts with the step demo. Edit the beat, save a bar-1 checkpoint, use **Make Variation** to open an independent copy at bar 5, change and undo/redo the copy. With the drums selected and the lead armed, check that the **ARMED** chip names the lead (it turns into a red **RECORDING TO** chip once a take runs). Explicitly arm the drums, then select Lead Synth and check the arm follows it, both on the transport's recording button, and leave Pattern Desk via **Record into timeline**.
2. With the starter loop off, jump to bar 6, over the four-bar drum copy, after the demo lead has ended. Use the app's computer keyboard to record a held C4, a rest, and a held D5. The DAW's output clock drives the waits. **Stop**, Save As, and quit. The runner does not fabricate an imported take.
3. Start a fresh process, use **Open Project**, and play the new phrase on the private output. Export the full mix. Open again in another process and use **Export Stems**. The checks compare the *entire* original clip with the checkpoint, check the exact copy and real armed/recorded track, and look for both distinct notes in captured playback, the isolated lead, and the master after subtracting the time-aligned drum stem. The duration must also match the 600-tick input gesture within the 120-tick minimum tolerance; matching damaged MIDI and audio cannot validate each other. The late part of the final note must be present; drum energy cannot satisfy that test.

Inspect `record.mp4`, `mix.mp4`, `walk.overdaw.json`, `walk.wav`, `stems/`, and `checks.txt` in the output directory or in CI's **beat-lead-evidence** artifact. This is synthetic MIDI through the native app using a virtual output. It says nothing about real interface drivers, physical recording latency, comfort at high display scale, hearing the mix on speakers, or whether a new musician could find the controls unaided.

## Cut an unpublished, exact installer candidate

Use the reviewed commit with green checks, **not** an older release or a moving checkout. This pass began on main `7eef3c2ec8a0c40059ad01731c693b6f335b8cd9`. For a candidate, use **Actions → Release installers → Run workflow** on the reviewed non-tag branch. Record the resulting run URL and full `head_sha`; discard the result if it differs from the approved SHA. Download the Linux and Windows artifact from **that same run**. Record exact installer filenames and SHA-256 (`sha256sum` or `Get-FileHash -Algorithm SHA256`). No tag, draft/public release, or public distribution is needed. Do not mix a local build with a candidate artifact in the acceptance record.

## Physical smoke (one Windows and one Linux row)

Use a separate OS account or fresh disposable profile, headphones, and a new project. Do not use or erase a musician's settings. Record OS, exact build SHA, installer checksum, interface/driver, sample rate, buffer, UI scale, and who tested. Each row starts **not tested**.

| Platform | Physical path to cover | Result / evidence |
| --- | --- | --- |
| Windows | Installed x64 app; real interface output and input, e.g. WASAPI or supported ASIO | Not tested |
| Linux | Installed .deb or AppImage; real interface output and input on the supported backend actually selected | Not tested |

- Launch the installed build, pick the physical interface by name and confirm the output. Make a bar-1 beat and a bar-5 variation; Undo/Redo only the variation.
- Say the intended destination before arming. Record an identifiable short phrase on it, pause, and play a distinctive final note up to near Stop. For **physical audio input**, record a short second take from the named input with a clear final transient (do not substitute MIDI or a loopback for this take). Stop, save, quit the app completely, and reopen from disk.
- Check track, take start, late note/transient and end by auditioning the lead **solo**, then re-enable the drums and export the mix. Listen to the exported WAV and identify the same tail. Log any lost take, wrong-track placement, glitch, silent output, truncation or unexpected overwrite; keep a shareable test fixture, not someone's own song.
- **Block wider beta** on any data loss, wrong-track take, missing tail, unplayable WAV or required platform row without evidence. See also the [hardware validation matrix](../PERFORMANCE_AND_WORKFLOW_PLAN.md#hardware-validation-matrix).

Once these gates pass, a small exploratory pilot (two beat-first and two audio-first musicians) can test first-song friction. Record wrong-track edits, any help, and whether they finish and hear the export. Those four are **not** the 12-person [counterbalanced Classic/Desk study](beat-to-export-study.md); do not fill its sheet from automated runs or change defaults based on the pilot.
