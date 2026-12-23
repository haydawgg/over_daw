# OverDAW performance and workflow plan

Planning baseline 9084d29881df8c080c1f48619eedf72a9d3e0f01 · 2026-12-12

Start with a musician recording against an existing arrangement. Can they hear themselves promptly, play in time, edit the take while playback continues and export the mix they heard? Use the same session throughout the work so an improvement in one area can be checked against the others.

All five phases have code changes and automated coverage. The measurements below are local results on Linux x86_64, AMD Ryzen 5 9600X. The workspace was based on the SHA above. Hardware latency, third-party compatibility and visual presentation still need independent checks.

To repeat the device-free measurements before a release, run `scripts/bench.sh` (or `scripts/bench.sh --full`). It runs the MIDI preparation, `perf_probe` and `session_bench` benchmarks in release mode and writes one comparable report per commit under `target/bench/`.

## First change — establish a timing baseline

- [x] Run the existing focused checks below. Reuse the impulse and latency fixtures in daw-engine/src/graph.rs and the loop recording helpers in daw-ui/src/recording.rs.
- [x] Generate a deterministic 48 kHz click track and timestamped MIDI notes with known expected frame positions. Include events immediately before, on and after block boundaries at 64, 128 and 256 frames. Use an independent table of expected positions and a fake input clock. Keep wall-clock timing out of correctness assertions.
- [x] Route synthetic input through recording, finalize the take, reopen it and compare stored audio and MIDI positions against the table. Start with zero offset and no effects. Repeat with positive and negative record offsets, punch boundaries, loop wraps and a known delay on a parallel track. Check clipped edges separately.
- [x] Require exact audio frame placement for integer-frame inputs and MIDI within the model's rounding resolution with quantization disabled. Require no missing, duplicate or stuck notes. Print expected and actual positions, block size, offset and loop iteration on failure.
- [x] Land the reproducible cases first. For each discrepancy isolate capture, timestamp conversion, compensation or finalization, then pair the smallest fix with a regression test. Preserve existing projects and recorded media.

Run from the repository root.

```sh
cargo build -p daw-engine --bin overdaw-plugin-host
cargo test -p daw-engine --lib pdc_live_engine_matches_offline_rendering
cargo test -p daw-engine --lib cross_pass_sidechain_impulse_alignment
cargo test -p daw-ui --bin daw-ui audio_loop_takes_stay_a_cycle_apart_at_any_record_latency
```

## 1. Recording latency and monitoring

### First implementation pass

The focused baseline checks passed. Four regression tests reproduced and then verified these changes on synthetic inputs.

- Anchor the block clock at callback entry so render time does not move recorded events.
- Trim the first input buffer in frames. The 64-frame fixture previously retained 11 extra frames. The reopened WAV now matches both channels exactly at 64, 128 and 256 frames with offsets of 0, +1 and −1 ms respectively.
- Round the signed timestamp interval to the nearest audio frame. At 48 kHz the 64-frame test previously saved a note exactly at punch-out. The reopened project now contains only the expected notes, including the one a frame before punch-out. Tests model 0 and 37 frames of compensated delay.
- Respect the rounded playback boundary at 44.1 kHz. Tick 977 at 120 BPM lands on frame 22,440. MIDI now excludes that frame at punch-out. The input clock conversion also covers recording at 48 kHz against 44.1 kHz playback.

### Loop boundaries and capture

- A UI poll arrived 912 frames after the loop edge. The old code used the drain length as the split and lost the second take boundary. The new code derives that boundary from the locked tempo map and take sample rate. The reopened second take starts at 2.000 s. A stop before the first UI poll also uses the sample clock.
- A real built-in limiter on a parallel track reported 240 frames of delay. A synthetic MIDI batch straddling the wrap produced two takes at ticks 3744 and 10, each 72 ticks long. Reopening and exporting the project placed the active take at frame 250.
- The allocation-free monitor test feeds 100 blocks per combination at 44.1 and 48 kHz with 64, 128 and 256 frames. It checks both channels throughout priming and playback. Existing tests cover switching monitoring off, draining queued input and resampling.

The private PipeWire loopback sent 100 clicks, 50 ms apart, per configuration. The test opens OverDAW input and output through ALSA Pulse. It uses an isolated server with a stereo null sink and no hardware devices. The loaded variant renders 50 synth tracks with filters, silences their master output and feeds the clicks through preview. Input ran at 48 kHz throughout. Output callback size is the last observed size.

| Output Hz | Requested frames | Observed frames | Idle first arrival, input frames | Loaded first arrival, input frames | Loaded overruns |
|---:|---:|---:|---:|---:|---:|
| 48000 | 64 | 42 | 1270 | 1186 | 0 |
| 48000 | 128 | 85 | 1268 | 1013 | 1 |
| 48000 | 256 | 170 | 928 | 928 | 0 |
| 44100 | 64 | 42 | 1365 | 947 | 0 |
| 44100 | 128 | 85 | 822 | 823 | 0 |
| 44100 | 256 | 170 | 731 | 1008 | 0 |

All 1,200 clicks arrived. Median, p95 and maximum absolute timing error relative to the first click were zero input frames in every run. No reported driver underruns, stream errors or dropped input frames. First arrival includes queueing and capture already in flight, so it cannot establish physical round-trip latency. The sub-millisecond hardware target remains unverified.

## 2. Large sessions and uninterrupted playback

The release benchmark alternates MIDI and audio tracks with two buses included in the count. The processed version adds filters, gain automation, sends, group routing and pan changes. A disposable 100-track file opens with the 64-track warning, marks the project dirty and leaves the original bytes intact.

**Solo routing** — The mixer previously traversed the routing graph once per channel. It now computes a single 64-bit mask per render slice and reuses it for all channels. With 64 tracks, 64 frames and one soloed track, the median of three p99 measurements fell from 1.379 ms to 0.327 ms. Across 6,750 blocks per version, engine overruns fell from 99 to zero. The callback budget is 1.333 ms.

**Full workload** — Each cell below includes three 60-second passes after 30 seconds of warm-up. Times are rendered audio durations. The live graph runs as fast as possible without a driver. The table shows the highest p99 across three passes in milliseconds and the sum of engine overruns. The audio cache held 4,726,784 bytes. The peak process RSS observed across the matrix and first soak was 28,416 KiB. The command producer checks every enqueue. Driver and display counters are unavailable in this mode.

| Tracks | Frames | Dry p99 | Dry overruns | Processed p99 | Processed overruns |
|---:|---:|---:|---:|---:|---:|
| 10 | 64 | 0.055 | 20 | 0.043 | 0 |
| 10 | 128 | 0.054 | 0 | 0.071 | 0 |
| 10 | 256 | 0.098 | 0 | 0.145 | 0 |
| 50 | 64 | 0.222 | 11 | 0.255 | 7 |
| 50 | 128 | 0.260 | 3 | 0.348 | 0 |
| 50 | 256 | 0.459 | 0 | 0.648 | 0 |
| 64 | 64 | 0.246 | 0 | 0.330 | 8 |
| 64 | 128 | 0.335 | 0 | 0.499 | 3 |
| 64 | 256 | 0.663 | 0 | 0.947 | 1 |

Every p99 was under 80% of its block budget. The zero-overrun goal was missed with 53 overruns over 1,417,500 blocks. Some passes overlapped builds. At 64 tracks and 256 frames, a ten-minute processed soak had six overruns and a 25.0 ms maximum. A repeat pinned to logical CPU 4 without builds had zero overruns, a 0.825 ms p99 and a 1.708 ms maximum. This does not isolate the cause. No affinity change was made to the app. [Raw measurements](benchmarks/session-2026-12-12.csv)

## 3. Piano roll and arrangement

Resize now moves the original edge by the pointer delta, preserving the grab offset. Previously four of eight test cases ended at 912 or 936 ticks. All eight now end at 960 ticks across two zoom levels, snap on/off and 1/50 tracks. Tests verify meter changes, selection, undo/redo, split and duplicate with hidden tracks. A headless debug comparison of 96 two-drag samples per build measured p95 of 6.87 ms before and 7.29 ms after. The change improves accuracy. It has no demonstrated speedup.

The release test recorded a synthetic MIDI phrase and ran 48 drags with undo at alternating zooms while a 50-track engine rendered concurrently. The final run measured 0.337 ms p95 per drag including sequence sync, 13,440 rendered frames, zero overruns and zero dropped commands. This excludes GPU presentation and physical input latency.

## 4. Mixing, automation and export

Gain and pan writing now retains short turns near block boundaries and loop wraps. Thinning only replaces the affected slice and avoids copying unrelated lane data. The live callback and 32-bit float WAV export matched sample for sample at 48 kHz for dry and routed cases including a nonzero reverb tail. The routed test uses two 240-frame limiters, a parallel group and a sidechained return. Peak residual was zero. Separate checks cover reference isolation, meter readings, smooth gain changes, bypass, seek, mute and solo.

### Larger mixes and hardware outputs · 2026-12-15

Projects now support 128 tracks including buses, 16 inserts per rack, 16 group buses, 16 returns, and 64 plug-in automation lanes per track or on the master. The slot bitmask is sized from `MAX_TRACKS` (two 64-bit words at 128), so solo and routing order stay allocation-free. The 128-node, 16-send path-latency cost check completes in about 0.56 ms per call in a debug build after skipping sidechain alignment when no track insert has a sidechain source. Idle slots do not reserve delay buffers: live engines grow compensation lines on demand, while offline engines reserve dry/output lines only for active channels at load and add the stem-only alignment line when stems are selected.

The mixer exposes up to 8 stereo hardware output pairs (16 channels; `Out 1/2` through `Out 15/16`) in the track Output menus. A direct hardware route replaces the track/bus output-bus edge and bypasses the Master fader, inserts, mono check and master-bus routing. A Return track routed to a hardware pair works as an independent cue/headphone mix fed by ordinary track sends. Direct pairs are delayed by the Master insert latency so they stay phase-aligned with the main mix, and their buffers are included in the callback's soft-clip stage. Audio export remains the stereo main mix; tracks routed exclusively to higher hardware pairs are not folded into that main mix, but track/stem renders tap hardware-routed nodes so freezing and stems still work.

On startup the audio host prefers the widest supported output layout up to 16 channels, falling back to a narrow stereo/default layout with a note if the driver refuses to open the wider layout. When a project saved with a higher output pair is opened on a smaller device, the menu keeps that pair visible and marked unavailable instead of silently changing the route.

Focused tests cover direct pairs 1/2, 3/4 and 7/8 bypassing a zeroed Master fader, a send-fed return as a separate hardware cue mix, phase alignment with a 37-frame Master insert, stereo stem tapping of a hardware-direct track, host layout ranking, model persistence/conflict repair, and selecting `Out 3/4` from the mixer menu.

### Expressive MIDI, automation and long exports · 2026-12-15

Recorded MIDI keeps each note's and controller's source channel through takes, saves, Standard MIDI File import/export, sequencer playback, hardware MIDI out and plug-in dispatch, including isolated plug-ins. Recorded notes keep their real length down to one tick (the earlier 60-tick floor is gone). Channel pressure and polyphonic key pressure are recorded (2-byte `0xDn` messages included), saved, exported, edited (piano-roll Aftertouch lane for channel pressure) and delivered as MIDI aftertouch, or as CLAP pressure note expressions to CLAP-note-only instruments. Poly pressure follows transposed notes and is not chased on seek. The helper protocol is now v3; a stale `overdaw-plugin-host` fails loudly instead of misreading events. The built-in synth and MPE controls are covered in the Studio update below.

Live automation writes one session per lane, so a fader ride, a pan move and hardware-controller parameters can be written together. Each lane keeps its own Touch release, Latch hold and loop-wrap split; the batch commits one undo step when its last lane finishes. Tracks and the master bus can override the toolbar write mode (Inspector, master level menu; a header badge shows overrides). Templates reset the override.

Normalized exports spool the clean render to a temporary Float32 file beside the destination while measuring peak and BS.1770 loudness, then stream it through the gain, dither and quantizer. Memory stays bounded; disk use is about `seconds × rate × 2 × 4` bytes (≈230 MB for 10 minutes at 48 kHz), removed on success, error or cancel. FLAC reads the staged WAV block by block and writes each encoded frame straight to the destination, patching STREAMINFO at the end; the output is byte-identical to flacenc's whole-stream encoder.

Audio & MIDI Settings has a per-pair test tone (`Out 1/2` … `Out 15/16`) on multi-output devices: two seconds of 440 Hz at −18 dBFS with 10 ms ramps, injected after the mix on that pair only. It stops on close, on transport start and when the engine restarts, and never reaches exports. Diagnostics reports the number of output pairs, direct routes per pair, routes to pairs the device lacks, and whether the driver fell back to a narrower layout (counts only, no device names).

### Hardware validation matrix

Automated tests cannot cover these; run them on real devices and record the results here.

| Platform / backend | Interfaces | Checks |
|---|---|---|
| Windows WASAPI (shared and exclusive) | 2, 4, 8, 16 ch | Per-pair tone lands on the labelled outputs; cue return on `Out 3/4`; Diagnostics pair count matches the device; unplug falls back cleanly |
| Windows ASIO | 8, 16 ch | Same as above; buffer changes keep direct pairs aligned with the main mix |
| macOS CoreAudio | 2, 8 ch aggregate | Per-pair tone; aggregate device channel order; fallback note on a stereo-only device |
| Linux ALSA / JACK / PipeWire | 2, 8 ch | Per-pair tone; JACK port naming; PipeWire layout fallback reported in Diagnostics |

For each row:

1. Route a track directly to `Out 3/4` with a Master insert reporting latency (for example a lookahead limiter). Loop `Out 1/2` and `Out 3/4` back into two inputs and record both: they must stay phase-aligned.
2. Build a cue mix with a Return routed to a hardware pair and pre-fader sends; confirm moving track faders leaves the cue level unchanged.
3. Start playback with a pair tone sounding: it must stop immediately without a click.
4. Disconnect the interface while playing, then reconnect: Diagnostics shows the fallback or offline state, and saved routes to missing pairs stay marked unavailable.
5. With a MIDI controller that sends channel or poly aftertouch, record a take into a VST3/CLAP instrument that responds to pressure; play it back and export it to MIDI and audio.

## 5. Plug-in compatibility and recovery

Linux tests used OverDAW 0.1.0 built-ins in native and isolated modes. The child provides the state snapshot. Pending child edits delay background snapshots and prevent forced capture of stale state. A terminated child reports the affected slot, passes dry effects through or silences the instrument and offers reload from the last captured state. Reload can lose changes since that snapshot. The test duplicates and reopens a saved project, kills the test child, checks an unrelated instance, reloads and compares stereo output. Invalid preset bytes and mismatched plug-in IDs are rejected.

On Windows x64 and Apple Silicon, the helper hosts VST3 and isolated CLAP instances, including supported native editors. Apple Silicon also has an Audio Unit bundle path. The live bridge adds two processing blocks of delay, included in latency compensation. Offline workers use the same formats and state through a synchronous endpoint without the extra live delay. The portable CLAP helper uses generic controls and a 512-frame pipeline. Both helpers now receive tempo and transport.

The Windows fixture checks use the Rust VST3 gain example and the standalone OverDAW CLAP bundle. They cover uneven callback slices, state reload, helper failure, timed notes, and track and master gain in a WAV render. See [plug-in test instructions](../plugins/README.md).

## Reproduction

Run from the repository root. Benchmark output is CSV. Linux virtual loopback requires PipeWire, WirePlumber, Pulse utilities, the ALSA Pulse plug-in and dbus-run-session. It runs a temporary server and leaves the desktop sound session alone.

```sh
cargo run --release -p daw-engine --example session_bench -- --solo
cargo run --release -p daw-engine --example session_bench -- --full
cargo run --release -p daw-engine --example session_bench -- --soak
taskset -c 4 target/release/examples/session_bench --soak
scripts/virtual-loopback.sh
scripts/virtual-loopback.sh --loaded
cargo test --release -p daw-ui editing_during_playback -- --ignored --nocapture
cargo test -p daw-engine --test live_export
```

Formatting, strict workspace Clippy, the plug-in host build and the CI split workspace tests passed locally. The 1,031 regular tests include the two serial timing checks. The three opt-in tests also ran separately, including live input against a private virtual source.

## Remaining checks

- Connect a physical line loop with input monitoring disabled. Measure round-trip delay and calibrated timeline placement separately. Target median absolute placement error below 1 ms. Use a hardware MIDI loop and a separate recorder for monitored delay.
- Repeat long runs with a real driver and monitor scheduling spikes. The synthetic benchmark cannot certify a dropout-free buffer size on a particular interface.
- Verify end-to-end display response and focus at different DPI settings. Listen to transitions and try third-party instruments and effects with their native windows on supported systems.

## Recording and production follow-up · 2026-12-12

### Calibrating a recording path

Stop transport, disable Monitor input and hardware direct monitoring, and apply the devices, channel map, sample rate and buffer size. Connect a line output to a line input. In Audio & MIDI Settings, select Calibrate latency under Recording input, then Measure loopback. Disconnect the loop before re-enabling monitoring. The current and measured offsets appear above Apply. Apply accepts the measurement and Cancel keeps the previous setting.

Changing the device, backend, channel map, rate or buffer clears a measured offset on Apply. Choose Keep as manual to retain the number deliberately. OverDAW also checks the resolved device names and rates when opening streams, since system defaults can change. Recalibrate after changing the audio path. Manual offsets persist until edited or replaced by a measurement.

Five low-level sweeps use unequal spacing. The engine timestamps the preview at callback entry. The estimator uses the input drain clock, matches either channel and polarity, and requires four consistent returns within 1 ms of the median. This measures the offset for recording placement, including software queueing. Physical monitoring latency and placement after calibration still need an interface test.

The private PipeWire script supports two additional checks. The first sweeps output rates and buffer requests. The second exercises settings through Apply on a fresh virtual device.

```sh
bash scripts/virtual-loopback.sh --calibrate
bash scripts/virtual-loopback.sh --settings
```

### Third-party editors

DPF 1.7 MVerb initially failed to create its editor because the host lacked CLAP timer support. With main-thread timers, Xvfb reported mapped native windows at 636 × 108 and 456 × 108, with neither left open afterwards. Both plugins produced finite, non-silent output. A fresh instance restored MVerb Damping at 65 and Nekobi Tuning at 3.6. The probe changes a parameter through the host. Manual interaction, other platforms and isolated native windows remain outside this check.

Run only against a dedicated folder containing trusted bundles. The probe loads the plugins in process and expects a writable continuous parameter and state support.

```sh
CLAP_PATH=/path/to/test-bundles cargo run -p daw-engine --example clap_probe -- /path/to/test-bundles
```

### Editing and production

The piano roll now processes the last pointer position when motion and release share a frame. A playback test verifies both a move and a resize followed by two undo operations. The shortcut matrix covers active transport with modal focus. The 50-track release workload measured 0.330 ms p95 for 48 headless drags with sequence sync, zero dropped commands and zero overruns. This excludes display latency.

Lanterns is a 16-bar, 108 BPM session. A scripted MIDI performance goes through the recorder. The arrangement adds a reprise, chords, bass, an automated arpeggio and built-in drums. The test compares all five tracks after reopening, then checks duration, signal in every bar and both channels for clipping. Use an empty output directory to keep the editable project and 48 kHz stereo bounce.

```sh
OVERDAW_SONG_DIR="$PWD/target/lanterns-session" cargo test -p daw-ui lanterns_production_session -- --ignored
cargo test --release -p daw-ui editing_during_playback -- --ignored --nocapture
```


### Compact controls and EQ

When space is limited, open Master for the fader and meters, the record options for Capture Recent MIDI, the automation mode menu for row height and automation controls, and Notes for Ghosts and the Note Editor. Selecting a track or shrinking the timeline brings the selected row into view. F1 explains when the timeline owns F2.

In Devices, use Expand on an OverDAW EQ to enlarge the graph. Drag a handle to change frequency and gain, or use the wheel over it to change Q. Collapse returns to the small graph. The developer capture scenario `expanded-eq` opens the large graph with playback running.

## Studio update · 2026-12-15

Open **View → Studio** or search for Studio in the command palette. Older projects start with independent edits, no folder assignments and MPE off.

### Try it with Lanterns

On Windows, extract the whole package and keep `overdaw-plugin-host.exe` beside `daw-ui.exe`. Launch `daw-ui.exe` and open `Lanterns.overdaw.json`. The project uses built-in sounds.

1. Play from the start. In **Studio → Mix**, switch between **Recall A** and **Recall B**. A has the full band. B mutes the drums, lowers the bass and changes the stereo placement of the keys and lead.
2. Open **Arrange** and fold **Rhythm**. The bass and kit keep playing in A while their rows are hidden. Expand the folder again.
3. Drag **Bridge** onto the top half of **Theme**. The four-bar bridge and its arpeggio volume automation now start at bar five. Undo to restore the original order.
4. Open **Plug-ins** during playback to see the drum instrument's processing time. In **Library**, save the current layout under a name you can recall in another project.

Use **Save As** to keep your version. The included stereo WAV is the original A mix.

### Arrange

- In the inspector, give each microphone track the same **Edit group** number. With matching audio clips, moving horizontally, splitting, dragging either edge, adjusting fades, selecting a take and swiping the take lanes apply across the group. Overlaps use the existing automatic crossfade. One Undo restores the edit. Each member needs one unfrozen clip at exactly the same start and length. For swipes, the active take and requested take must agree across the group. Select a whole take first if necessary. Linked moves stay on their original tracks. Slip editing and offline audio processing remain individual clip edits.
- Set **Folder** to a path such as *Drums/Room*. Fold the parent or a subfolder in Studio. This keeps the current mixer routing intact.
- **Mark at playhead** names a section starting at the current tick. The next marker ends it. The last section extends to the end of the clips, with a one-bar minimum for an empty final section. Click a section to seek. Drop a section in the top or bottom half of another row to insert it before or after that row. The edit splits crossing clips and carries their automation, markers, tempo and meter. Unfreeze tracks first. Loop and punch locators keep their absolute timeline positions.

### Takes

The latest recording lists duration, dropped input frames and stream errors per placed track. The report opens automatically on loss. Red marks on the arrangement and waveform show the silence inserted by the recorder. The jump buttons follow the active take, source offset and loop repetitions. A driver error alone provides no exact position. The latest summary is session-only. Gap positions and error counts travel with saved clips. The waveform editor includes a horizontal scroll slider when zoomed in and a **Playhead** shortcut.

### Mix and plug-ins

- Store A and B in the project. A snapshot includes the master fader and each strip's gain, pan, mute, solo, trim, width, polarity and sends. Recall uses stable track IDs, checks sends against current routing, and leaves automation and plug-ins in place. Automation can override recalled levels. The target loudness readout estimates a gain change using integrated LUFS and recent sample peaks. It does not apply gain or measure true peak.
- **Plug-ins** ranks mounted slots by measured time on the audio thread and shows latency in samples. Timing is enabled on demand and expires after another second of rendered audio. The chain estimate sums the slots on a track. Isolated helpers run separately, so their internal DSP time is excluded. The panel can open native editors, fall back to parameters, close all native windows and capture states. Open editors also trigger a background snapshot attempt every five seconds, subject to pending child edits. Save the project to persist those snapshots.

### MIDI and reusable presets

Enable **MPE** in the MIDI track inspector. Select a lower or upper zone, the member count and bend range. Each track uses one zone. Match the controller and external instrument settings. The built-in synth responds to pressure, member pitch bend and CC 74. CLAP-note-only instruments receive pressure, tuning and brightness expressions. The note editor uses channels 1 through 16, with 0 for the track default. Give simultaneous notes different member channels. The bottom lane follows the selected note's channel on MPE tracks. On other tracks, choose **Follow selected note channel** in the lane menu. Key pressure is also filtered by pitch.

Capture groove from the piano roll, then name and save it in **Library**. Recall a groove in another project and quantize on the sixteenth-note grid. Layouts remember the editor tab, arrangement height and zoom, inspectors, sample browser, keyboard and overview. Shortcuts opens the existing binding and preset editor.

### Verification

Run the silent output check with the duration in seconds after `--` for each requested buffer size. It opens the default output, runs 16 synth tracks with compressor inserts and sets the project master to zero. The simulated recording test exercises eight inputs while processing 24 compressor inserts. It checks each stereo sample against the original channel data.

~~~sh
cargo run --release -p daw-engine --example driver_check -- 10
cargo test --release -p daw-ui multitrack_capture_under_insert_load -- --ignored --nocapture
~~~

The output check leaves the input closed. It cannot measure microphone latency, cable routing, monitoring delay or alignment between physical output pairs. Use the hardware matrix above for those checks.

### Windows x64 results · 2026-12-15

Formatting, strict Clippy, 1,160 regular tests and two serial timing checks passed. The Windows bridge checks used the VST3 gain example and the standalone OverDAW CLAP bundle. Live processing, export, isolated state restoration, bundle discovery and transport checks passed. Native interaction with third-party commercial editors and a physical MPE controller remains unverified.

The Lanterns test saved and reopened all five tracks, four markers and both mixer snapshots. It recalled B and restored A, moved Bridge ahead of Theme and verified the arpeggio automation at the new boundary. The original arrangement rendered at 48 kHz with signal in every bar and no clipped samples.

The five-second synthetic input test checked 240,000 frames per channel across eight inputs with 24 compressors running. All samples matched. The release build had zero late blocks. In the debug run during compilation, 1,866 of 1,875 render blocks missed the 128-frame deadline. This test uses generated buffers. It bypasses the input driver and cannot establish physical recording reliability.

The release build ran 48 piano-roll drags with sequence updates during playback across 50 tracks. The 95th percentile was 1.31 ms, with zero overruns and zero dropped commands. This headless measurement excludes display latency. Native layout captures at 1280 × 800 at 100% and 1366 × 768 at 125% showed Studio below the transport controls.

On the default stereo WASAPI output, 64, 128 and 256 frame requests all produced 480-frame callbacks at 48 kHz. With concurrent compilation the optimized engine reported 0, 7 and 21 late blocks respectively over ten seconds each. All 16 inserts ran. The driver reported zero xruns and stream errors. These are three runs at the same actual buffer size.

After compilation stopped, each repeat rendered 480,000 frames in ten seconds with zero late blocks, xruns or stream errors. Smaller actual buffers, ASIO, disconnection during capture, physical loopback and multichannel cue alignment still need hardware checks.
