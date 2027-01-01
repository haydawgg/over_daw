# Co-Producer production intelligence

This is the development log and local validation report for the changes based on `7c7da8f`. The [Co-Producer guide](mcp/co-producer-guide.md#background-production-review) covers the public calls. No project, recording, external reference or rendered test audio is included.

## Audit and initial measurements

The original synchronous bounce shares a 45 s watchdog between the Master and up to 16 optional stems. Its `partial` flag means missing Master media. The desktop worker and `get_last_bounce` recover a previous RPC. Continuing incomplete pages and comparing sources across page boundaries previously needed a client to manage each request. The native exporter already pre-rolls from zero. The reduced graph falls back for complex dependencies.

The previous musical review combined bounded MIDI and arrangement evidence, 125 ms dry-stem blocks and sampled FFT overlap. The existing desktop already had approval receipts, guarded Apply, Undo, matched playback and audition media validation. The native CLAP framework had a dedicated sidechain connection flag, metering, state and automation. The eval CLI already served the tools over stdio. These are the paths extended here.

The first release baseline on a temporary reference-project copy took 46.03 s. It measured 8 of 11 eligible sources. A few tracks were still pending. The Master was complete. A repeat during compilation yielded 6 of 11 in 45.09 s. This reproduces the budget failure with different counts under load.

## Implementation log

| Phase | What changed | Verification |
| --- | --- | --- |
| 1. Coverage | Session jobs continue over the full selection. Jobs keep bounded checkpoints of measured rows, spectra, listening summaries and Master stats. Explicit tick ranges retain pre-roll. | More than 16 sources, warm vs fresh full graph, changing the stem subset, file replacement at the same byte length, edits, cancellation and resume. |
| 2. Mix | Up to 16384 aligned 4096-frame FFT windows per tap, 16 bands, mid/side energy, crest and active sub-blocks. Cues have time and bar positions, evidence, confidence, tuning ranges and audition arguments. | Controlled pairs, distorted and bright controls, phase inversion, repeated attack segments and the reference-project review. |
| 3. Devices | Stereo dynamic bell with internal or external filtered key, gain reduction meter, attack/hold/release and zero or fixed 5 ms compensated latency. Linked transient shaper. Seven staged workflows reuse existing plug-ins, sends and review. | Detector timing and isolation, unrelated high-band control, lookahead impulse, allocation guards, automation at two block sizes, route cycle rejection and Undo. |
| 4. Musicianship | Per-instrument attack offsets and quiet hits, repeated bar rhythms, velocity, reference timing, entrances and exits, density, motif reuse, band contrast, vocal occupancy and output headroom. | Intent and reference tests. Synthetic genre cases verify section and voice metadata, measured audio and read-only repeatability. |
| 5. Sound design | Background native processing from search results or a rendered bus/track. New take folders preserve WAVs and recipes. One Drum Rack variation group supports velocity and round-robin selection. | Seeded outputs, unchanged source bytes, relative paths, rack state and reset, sampler mapping and byte-identical reopened renders. |
| 6. Comparisons | Signed audition deltas and independent reference offsets. Sibling project comparison, blind identities and explicit save of a historical JSON report. | Level matching, source peak vs monitor gain, traversal rejection, reveal gating, file preservation, status and report persistence. |
| 7. Desktop | Production review shows progress, coverage, outstanding tracks, evidence and time links. The cut preview goes through the ordinary proposal path. | Desktop integration checks the path from analysis to a staged native cut, matched comparison, Apply, stale job detection and Undo. Lock and presence tests cover the new calls. |
| 8. Evaluation | Headless stdio benchmark and generated musical controls in `daw-eval`. Private integration and timing probes are opt-in. | See reproduction and results below. |

## What a cue means

For sustained competition, the two source windows must align, share at least two active sub-blocks, place at least 32% of their measured energy in the strongest shared band, differ by at most 9 dB and each have crest no higher than 12 dB. The run must cover at least 350 ms with no sampling gaps. The report keeps the longest such run per pair. It distinguishes a short layered hit from a sustained blend, but either can be musically right. A narrow sustained note can resemble ringing. Reverb evidence requires a selected bus with enabled native reverb, and high occupancy alone cannot identify an unwanted tail.

The targeted regression panel has five positive checks (290 Hz competition, centered 950 Hz competition, sustained kick/bass, a bright impulse and opposite-polarity channels) and five negative checks (alternating low mids, a short kick over bass, a sparse isolated event, saturated drum pulses and a steady bright tone). The observed confusion counts were **5 true positives, 5 true negatives, 0 false positives and 0 false negatives**. Thus the false-positive and false-negative rates were both 0/5 on the specified labels. These are narrow deterministic checks. They do not estimate accuracy for all findings or listeners. The negative tests allow unrelated cue categories.

The musical controls render native instruments for delayed offbeats in cloud rap, a straight electronic pattern, staggered acoustic-style keys, sparse experimental ambience and a dense 17-source hip-hop arrangement. They use verse markers, vocal intent, group routing, parallel sends and volume lanes. The controls measure implementation behavior. The genre labels are briefs and imply no quality ranking.

## Reference-project integration

The project was copied with its media outside the repository. A later save appeared after the first snapshot. The final validation uses a separate copy of that revision for both executables. Source scope covers eleven tracks. Two groups can be measured separately. The vocal track remains in coverage even if it carries no audible material in a section.

The local integration test performed all audio work in Rust through native processors and MCP tools.

| Operation | Observed result |
| --- | --- |
| Slice the supplied recording and load three pads on a new rack | 8 WAVs with 20,480 frames in the first |
| Trim a region, pitch up seven semitones, filter and load a gated sampler | 24,960 frames |
| Resample the first hook bar from a strings track, stretch 3×, add wow and seeded grains | 265,845 frames |
| Resample the first two hook bars from a beat bus with reverse, repitch and seeded grains | 177,231 frames |
| Play both new instruments, key the melodic layer from the rack with a 5 ms lookahead dynamic bell, save separately and reopen | First-bar float32 WAVs matched byte for byte, including the header, over 708,988 bytes |

The test checks for nonzero signal in the first output of each recipe. It compares the first bar of the edited project across save and reload. The full-song benchmark separately compares serialized analysis reports.


### Full-song measurements

Release binaries ran through `overdaw-beat-eval serve` on Windows x64 with an Intel Core i7-12650H. Settings were song, full graph, source scope, musical review, 48 kHz float32 and 0.5 s tail. Cold means a new server session with no application cache. The OS file cache was not flushed. Warm reused the exact settings. Fresh bypassed the application cache. The driver required a complete Master, full coverage, a cache hit only on warm, and identical full serialized reports on all three passes.

| Reference-project snapshot | Measured | Wall time | Worker | CPU time | CPU, one core = 100% | Process peak MiB | MCP calls including polls |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Original synchronous tool, no build load | 8/11 | 45.08 s | — | 44.00 s | 97.6% | 273.3 | 1 |
| Original synchronous tool, during build | 1/11 | 45.12 s | — | 44.19 s | 97.9% | 273.3 | 1 |
| Background cold | 11/11 | 61.72 s | 60.93 s | 99.03 s | 160.5% | 320.9 | 37 |
| Background warm | 11/11 | 0.34 s | 0.14 s | 0.28 s | 82.7% | 320.9 | 4 |
| Background fresh | 11/11 | 73.66 s | 73.08 s | 111.73 s | 151.7% | 322.9 | 43 |

All five Masters measured roughly −8.2 dBFS peak and −23.1 integrated LUFS with no omissions. The newer snapshot included added delay and reverb on the keys and reverb on the beat bus. The copy's project hash and all 131 files under Audio matched their originals at validation. The earlier project snapshot measured slightly lower. Do not infer a mix improvement across the two snapshots.

These are individual local observations. Both baseline repeats exhausted the time budget. The three background passes overlapped a release build. The baseline stopped on budget. Its elapsed time measures a smaller workload. It cannot establish a speed ratio for complete analysis. For an equal-work comparison on the **earlier** snapshot, sequential background analysis took 89.82 s cold at 283.4 MiB peak. Bounded parallelism and FFT reuse brought that to 59.71 s at 323.9 MiB peak, about 34% less elapsed time. Warm took 0.27 s and a fresh check 61.62 s. Up to three independent native renders run concurrently when the graph, host and frame budget permit.

Peak working set is the process high-water mark, so warm inherits the cold peak. CPU measures the server, with 100% representing one fully occupied core. Wall time includes the client's exponential polling delays, up to 2 s per poll. Polling does not choose pages. A caller can use one start and a final result when ready, or poll result directly. A staged cut and one audition need one call each to start, at least one audition status check, then one call per switch and one for Apply or Discard.

### Listening map from the current snapshot

A representative selection of the report's taps, with the evidence and listening question it produced. Times, track assignments and bands come from the reference project.

| Song time | Tracks | Evidence and listening question |
| --- | --- | --- |
| a sharp transient | a drum track | A 19.9 dB crest with 79.3% above 2 kHz, strongest band 6–10 kHz. Does this transient need its sharp edge? |
| a later passage | a chime track | 8.6 dB estimated mono loss. Does the chime still read on one speaker? |
| a sustained passage | two melodic tracks | Nine aligned windows in 500–800 Hz. Do strings and shimmer still have separate roles? |
| the following bars | two melodic tracks | Fifteen aligned windows in 500–800 Hz. Is the shimmer meant to carry the chime? |
| a later passage | a keys track | 9.1 dB estimated mono loss. Check whether the keys keep their center. |
| near the end | two tracks | Nine aligned windows in 320–400 Hz, final level gap 4.6 dB and minimum band share 57.4%. Try a small keyed bell on the chimes if the keys lose definition. |

These observations concern isolated taps. None establishes an audible defect. The analysis made no edits to an original project.

### A reversible edit on a third disposable file

I remeasured a two-bar range with full DSP history and only the two relevant tracks selected for stem diagnostics. On this test file alone, I staged and applied a dynamic cut on the chimes keyed by the keys. A fresh render of the same passage isolated the change.

```text
analysis_job({"action":"start","start_tick":<tick>,"end_tick":<tick>,"tail_secs":0,"stem_track_ids":[<chime>,"<keys>"],"stem_render_mode":"full_graph","fresh":true})
stage_mix({"workflow":"duck","trigger_track":<keys>,"target_track":<chime>,"frequency_hz":[320,400],"key_hz":358,"threshold_db":-48,"maximum_reduction_db":2.5,"attack_ms":2,"hold_ms":20,"release_ms":110})
```

| Measurement | Before | With proposed cut |
| --- | ---: | ---: |
| Chimes RMS | −39.2 dBFS | −39.8 dBFS |
| Chimes sample peak | −24.0 dBFS | −24.5 dBFS |
| Master loudness | −24.7 LUFS | −24.8 LUFS |
| Master true peak | −11.266 dBTP | −11.254 dBTP |
| Shared spectral distribution over 76 co-active windows | 39.1% | 38.6% |
| Cues | Low-mid competition and mono loss | Mono loss |

The low-mid rule stopped firing while the stereo question remained. There was a small increase in true peak. Undo restored the entire original report on a third fresh full-graph measurement. The trial used 176 calls with 350 ms polling, including nine essential operations (three starts, three results, stage, apply and undo). This is a candidate to audition. Only the desktop regression exercised matched monitoring. The reference-project experiment used headless source measurements and made no subjective listening judgment.

## Reproduce the checks

Use PowerShell 7 from the repository. Replace the example paths with disposable copies. Keep their relative media subdirectories intact. The benchmark opens the real headless MCP server. Its baseline mode creates a WAV. The opt-in local test creates new assets and a uniquely named edited project in the temporary folder.

```powershell
cargo fmt --all -- --check
cargo clippy -p daw-ui -p daw-mcp -p daw-plugins -p daw-engine -p daw-eval --all-targets -- -D warnings
cargo test -p daw-mcp -p daw-eval -p daw-engine -p daw-plugins -p daw-ui --no-fail-fast -- --test-threads=5
cargo test -p daw-plugins --release --lib
cargo test -p daw-plugins --release dynamics_block_budget -- --ignored --nocapture
cargo build --release -p daw-ui -p daw-engine -p daw-eval --bins

$env:OVERDAW_REFERENCE_COPY = 'C:\scratch\reference.overdaw.json'
# Copy the mechanical recording as deck.wav beside the temporary project.
cargo test -p daw-mcp local_reference_project -- --ignored --nocapture

# Use the pre-change executable from 7c7da8f for the first call.
./scripts/production-benchmark.ps1 -Project $env:OVERDAW_REFERENCE_COPY -Exe 'C:\scratch\baseline.exe' -Baseline
./scripts/production-benchmark.ps1 -Project $env:OVERDAW_REFERENCE_COPY -Exe 'C:\odw\target\release\overdaw-beat-eval.exe' -ShowCues
```

### Test results and playback timing

The five-crate debug suite passed 1,992 tests with 14 ignored. The optimized device suite passed 86 tests with one timing probe ignored. The local reference-project integration and that timing probe also passed when run explicitly. Formatting, whitespace checks and Clippy with warnings denied passed. The allocation guard dependency previously hid its test allocator in release mode. The test dependency now keeps it enabled.

On the i7-12650H the optimized probe ran 20,000 stereo blocks after 100 warmups. A 5 ms lookahead EQ with a changing frequency, external key and transient shaper at 48 kHz took 20.4 µs median, 27.7 µs at p99 and 118.5 µs worst for 128 frames. Zero blocks exceeded 2,667 µs in that run. The test checks finite output. Separate debug tests guard against allocations, check signal continuity on a controlled sweep and compare 64-frame and 1024-frame results. This measures the two kernels in process. A hardware interface, operating system audio driver, other devices and simultaneous recording can add latency or dropouts.

## Release verification

The local Windows x64 default-feature bundle contains the desktop executable, isolated plug-in host, headless evaluator, benchmark driver, guide and this report. The tested evaluator was copied byte for byte into the bundle. A second link of the same build produced an identical executable code section. The packaged desktop launched in non-activated capture mode using temporary settings, produced a 1280 × 800 framebuffer and exited successfully. The packaged desktop bounce worker also loaded the separate edited reference file and rendered a complete 48 kHz float32 loop with 88,615 frames, −14.9 dBFS sample peak and no Master omissions. This is a local build, without an installer or optional neural models.

## Remaining limitations and next steps

- The fast path is session-local. It reuses a report only when project state, path, parameters and referenced file contents match. It can reuse Master measurements across compatible stem selections or briefs. Song edits conservatively invalidate the whole snapshot. A new short-range job still renders the prefix. Finer dependency-level invalidation could reduce this cost.
- Status is progress. Retrieve the result for a fresh media hash. The desktop labels its displayed measurements as historical and verifies a proposed cut against current media. Hashing a very large library at result time can briefly delay the requesting thread. Jobs retain four IDs, allow one pending analysis and have cooperative cancellation. They cannot resume after restarting the host.
- Rendered sample inputs and saved-revision comparisons use native devices. Analysis jobs measure external plug-ins on the desktop, in separate processes, and list failures in `not_measured`. A headless host still refuses them. A full kit has one stereo output. Dedicated pad taps would allow more accurate keys than filtering the mixed kit.
- Window and event budgets can miss short or very long events. A range longer than the contiguous window span (about 23 minutes at 48 kHz) needs section checks, and the report sets `sustained_overlaps_checked` to false. This flag is also false when the review compared no source pair. Repeated sample-segment matches are conservative. Voice and instrument roles, vocal entries, resonance, room decay, and groove references are estimates. Genre and texture are preserved as context. There is no trained preference model, input gain measurement or taste score.
- A rack has one variation group. Beat reports use the saved velocity or round-robin settings and written note order. Automated changes to variation controls and live triggers can change which pad plays. File layers currently need a common rate and share a fixed frame budget. The recipe records a chain for rerunning it. It has no live graph editor. Keep external input files if a take will be remade.
- Reference playback and approval UI require the desktop. The JSON comparison record persists measurements. Reopen source projects to listen again. No vocals are separated, and external audio yields aggregate descriptors only. More annotated mixes and blinded human listening tests are needed for broader diagnostic calibration.
