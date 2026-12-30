# Plug-ins for OverDAW

## Built in

These ship inside OverDAW and appear in every track's **Plug-ins** list without scanning:

| Plug-in | Type | What it does |
| --- | --- | --- |
| OverDAW Drums | Instrument | Synthesized kit on the General MIDI drum map: kick C2 (36), rim C♯2, snare D2, clap D♯2, closed hat F♯2, open hat A♯2, toms, crash, ride, cowbell. Kick tune/decay, snare snap/decay, open-hat decay, tom tune, drive, level. |
| OverDAW FM Keys | Instrument | Eight-voice two-operator FM synth for electric pianos and bells. Ratio, brightness, tine decay, ADSR, velocity, stereo detune. |
| OverDAW Chorus | Effect | Stereo chorus with rate, depth, delay, width, feedback and mix. |
| OverDAW Compressor | Effect | Stereo-linked soft-knee compressor with makeup gain and parallel mix. |
| OverDAW Reverb | Effect | Stereo Freeverb-style room with size, damping, pre-delay, width and mix. |
| OverDAW Delay | Effect | Free or tempo-synced stereo echo with wet ducking, feedback, ping-pong, tone and mix. |
| OverDAW Dynamic EQ | Effect | One band that turns down only while it gets too loud. It can listen to another track. A second version looks 5 ms ahead. |
| OverDAW Transient Shaper | Effect | Makes attacks and sustain louder or softer. |
| OverDAW EQ | Effect | Parametric equalizer with high-pass, peaking bands, low/high shelves and low-pass. |
| OverDAW Limiter | Effect | Brick-wall limiter with input gain, release and ceiling; reports gain reduction. |
| OverDAW Sampler | Instrument | Plays a loaded audio file with start/end, loop and one-shot modes, pitch and level. |

All parameters are automatable and saved with the project. The source is in `crates/daw-plugins`.
They pass every applicable [clap-validator](https://github.com/free-audio/clap-validator) test.

To use them in another DAW, build `OverDAW.clap` with `scripts/build-overdaw-clap.ps1` (Windows)
or `scripts/build-overdaw-clap.sh` (Linux).

### Delay: keep the lead out front

In **Devices**, choose **Dotted Eighth** for a repeating three-sixteenth pattern, or **Ducked Lead** to hear repeats rise in the gaps between notes. **Duck** reduces just the wet output, not the dry signal or what stays in the feedback line. The number beside the timing diagram is the live reduction in dB; the bars show the first four quarter notes, not a recording of the signal.

- **Sync** follows the tempo map. **T** means triplet, **D** means dotted. At 120 BPM a dotted eighth is 375 ms; at 96 BPM it's 468.75 ms. A meter change by itself does not change note length.
- **Free** uses the **Time** slider and its tape glide. Old projects open this way with Duck off, including saved copies of the old 500 ms preset. Applying a new preset changes these settings.
- On a Delay return, factory presets leave **Mix** at 100% so a send doesn't add another dry copy. On a track insert, use Mix for the dry/wet balance. On short windows, scroll **Devices** vertically to reach the controls.
- An external host without tempo information starts at 120 BPM. Sync is bounded to 20–300 BPM. Auto Tail may add extra silence because it must budget for slow tempos before playback starts.

## Loading third-party plug-ins

Open **Scan Plug-ins** and look under **Third-Party** in the browser. The format appears next to each name. Scanning uses standard CLAP directories and any extra directories in `CLAP_PATH`.

On Windows x64, VST3 scanning includes `%COMMONPROGRAMFILES%\VST3` and `%LOCALAPPDATA%\Programs\Common\VST3`. On Apple Silicon, the user and system `Library/Audio/Plug-Ins` folders are searched for VST3 and Components bundles. Add extra VST3 directories with `VST3_PATH`. Single-file and directory VST3 bundles are supported. VST2 DLLs are skipped.

On these platforms, new third-party instances run in a helper process. VST3 and Audio Unit bundles always use it. Existing CLAP projects keep their saved setting. For trusted CLAP plug-ins, turning off **Isolated** removes the extra live buffering and allows plug-in code to run inside the DAW. The helper adds two blocks of latency, with a minimum block size of 128 samples. The DAW compensates during playback. Offline rendering waits for each block. The main mono or stereo bus and one auxiliary input are supported. Native editors depend on the plug-in. Use **Parameters** when no editor is available.

If a helper stops responding, open the plug-in and select **Reload last captured state**. Any changes made since that snapshot may be lost. Process isolation protects against crashes and does not restrict the plug-in's access to files.

## Windows bridge tests

Build the helper and two test bundles from the repository root. The gain example comes from the VST3 bindings already downloaded by Cargo. The variables below apply only to the current shell.

```powershell
cargo build -p daw-engine --bin overdaw-plugin-host
cargo build -p overdaw-clap
$fixtures = New-Item -ItemType Directory -Force target/plugin-tests
$gain = (cargo metadata --format-version 1 | ConvertFrom-Json).packages |
    Where-Object { $_.name -eq 'vst3' -and $_.version -eq '0.3.0' }
cargo build --manifest-path $gain.manifest_path --example gain --target-dir target/plugin-tests/build
Copy-Item target/plugin-tests/build/debug/examples/gain.dll target/plugin-tests/Gain.vst3
Copy-Item target/debug/overdaw_clap.dll target/plugin-tests/OverDAW.clap
$env:OVERDAW_TEST_BUNDLES = $fixtures.FullName
$env:CLAP_PATH = $fixtures.FullName
cargo test -p daw-engine --lib clap_host::bridge::tests -- --include-ignored --test-threads=1
```

## Free third-party plug-ins

[`free-clap-plugins.json`](free-clap-plugins.json) lists free CLAP plug-ins that work in OverDAW.
On Windows, install them with:

```powershell
.\scripts\install-free-clap-plugins.ps1              # Surge XT, Dexed, OB-Xf, Six Sines, Shortcircuit XT, Floe
.\scripts\install-free-clap-plugins.ps1 -List        # everything in the list
.\scripts\install-free-clap-plugins.ps1 -IncludeLarge -IncludeInstallers -IncludeTools   # + Cardinal, Odin 2, ChowKick, clap-info, clap-validator
.\scripts\install-free-clap-plugins.ps1 -Only dexed,surge-xt
.\scripts\install-free-clap-plugins.ps1 -OpenLinks   # open download pages for Vital, u-he, BlauKraut, Full Bucket
```

The installer verifies the release asset's SHA-256 (or a checksum pinned in
the manifest) before extracting a ZIP or running an installer. If neither is
available, it skips the package and reports why; an existing install is left
alone.

The script downloads each plug-in from its official GitHub release and copies it to
`%LOCALAPPDATA%\Programs\Common\CLAP`. That folder needs no admin rights, and OverDAW scans it
along with `C:\Program Files\Common Files\CLAP`. Afterwards, press **Scan** in the Plug-ins section.

The plug-ins themselves are not stored in this repository. The freeware ones (Vital, Zebralette 3, Tyrell N6,
Charlatan 3, Full Bucket Music/DrumTraqs) don't allow redistribution. The open-source ones are
hundreds of megabytes of GPL binaries that are better fetched fresh from their authors.
