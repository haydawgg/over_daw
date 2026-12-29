# Co-Producer: ongoing native song tests

This is the running findings log. Each round names the revision it tested. “Fixed” means the **same musical edit** was replayed and its output checked, not just that a unit test passed. A software-rendered comparison is not a human listening verdict.

## Round 1 · December 28, 2026 · MIDI editing in three original pieces

**Two player-facing defects reproduced on main and fixed on this branch.** An inverted melody lost its performed accents; Humanize nearly silenced a short pickup at an arrangement edge. Neither needed an external plug-in. The phrase suggestion, preview, approval, undo and reopen control passed.

**Baseline:** [`be8e0ff`](https://github.com/haydawgg/over_daw/commit/be8e0ff83aa06e7bb4359144e5b0bba79d9b78f8). Testing started at `f2b737b`. When [#203](https://github.com/haydawgg/over_daw/pull/203) merged, the original scenarios were rebuilt from empty projects on the new main and tested again. The issues below are not restatements of #203.

| Original song sketch | What the session did | Final render |
| --- | --- | --- |
| **Nickel Ferry** · 116 BPM, 7/8 | An uneven bass pulse and glass counterline accompany a three-section reed melody. Invert only the final two bars, retaining the player's key-pressure accents. | 3 tracks, 75 notes, 14.48 s |
| **Bracken Clock** · 98 BPM, 4/4 | A syncopated lead, sub, offbeat chords and a dry brush part. Humanize the two-note sign-off without changing velocity. Check it both once and as a cropped repeat. | 4 tracks, 142 notes, 19.59 s |
| **Linen Orbit** · 84 BPM, 3/4 | Three soft voices; ask for three D-Dorian endings. Stage and approve the “Falling answer” only over the last three bars. | 3 tracks, 67 notes, 19.29 s |

### R1-01 · Invert lost the expression attached to a melody · fixed

1. Write a pitched MIDI phrase containing notes 62 and 69. During each note, add polyphonic key pressure addressed to its key using `edit_midi_expression`. Include another note or channel as an unaffected control.
2. Preview and approve `transform_notes` with `operation: "invert"`. Inspect `list_midi_expression`; bounce and compare with an independent rendition that explicitly addresses each accent to the resulting note.
3. **On main:** the note pitches moved, but six pressure events still targeted 62, 62, 69, 69, 69 and 64. They should target 69, 69, 62, 62, 62 and 67. **80,184 of 695,172 stereo frames** differed from the hand-addressed control; the largest difference was 4,115 PCM16 counts.
4. **After:** all six targeted the correct keys. The entire render matched the independent control, both channels, **0 differing samples**. The operation does not move the message in time or change its value/channel. When a stationary voice shares a key/channel, the edit conservatively leaves ambiguous pressure alone. Channel pressure and orphan points are not inverted.

### R1-02 · Humanize could turn the final pickup into a one-tick click · fixed

1. In a 3,840-tick plain clip, add a 120-tick note at 3,720. In the song fixture it is note 195. Preview `transform_notes` with `operation: "humanize"`, `timing_ticks: 180`, `velocity_range: 0`, `seed: 5`. (Timing is seeded with the note ID; the regression checks 64 seeds rather than relying on this particular ID.)
2. **On main:** the note still *said* its duration was 120 ticks, but its attack moved to 3,839. Only **1 of 120 ticks** played. At 98 BPM that turned 76.5 ms of playing time into 0.64 ms. The pickup-window level fell **33.96 dB**, from −19.61 to −53.57 dBFS RMS.
3. A second session reproduced the same fault in a shortened final repetition: use a 3,840-tick cycle, arrange it for 5,730 ticks, and place that 120-tick note at 1,800 within the cycle. The second copy normally plays 90 ticks; on main Humanize left **1 of 90**, lowering the window from −19.51 to −52.32 dBFS RMS. A separate full-cycle-edge control did **not** reproduce the fault.
4. **After:** the plain pickup retained all 120 audible ticks (−19.61 dBFS RMS); the cropped copy retained all 90 (−19.51 dBFS RMS). An earlier note can still move in either direction. Hidden attacks remain hidden, and existing two-sided timing behavior on full, sustained loop cycles is unchanged.

### Passed controls and limits

- **Phrase generation and safe approval:** three deterministic coda candidates were returned for *Linen Orbit*. Staging did not mutate the project; approving the selected ending changed 250,599 stereo frames, with **no changes in the first six bars**.
- **Persistence and Undo:** for each song, closing and reopening the edited project in a different native Co-Producer process reproduced the final bounce sample-for-sample. Single-step Undo restored the pre-edit project and audio. Both cropped-repeat controls also tested Undo.
- **Method:** the native `overdaw-beat-eval serve` MCP server handled track creation, patches, notes, expression, section markers, proposals and approval. `bounce_and_analyze` used the native renderer. Audio checks used decoded stereo 48 kHz / 16-bit PCM with no gain matching, normalization or postprocessing. Final renders contained no clipped samples.
- **Verification:** 9 fresh native MCP sessions, 72 tool calls and 19 full-song bounces on each side (main and final patch; 38 bounces total). All five new regressions failed on pristine main and passed on the fix. The Linux core/MCP/eval unit and integration suites passed **639 tests**. Rustfmt, patch whitespace checks, core all-target Clippy with warnings denied, and the two library doc-test invocations passed. The full multi-platform workspace suite is left to hosted CI.
- **Regression command:** `cargo test --locked -p daw-core --test coproducer_transform_expression`. Covers same-tick swapped notes, selected/unselected voices and channels, release edges, short pickups, overhanging gates, hidden notes and cropped repeats.
- **Not tested:** desktop input/device playback, external instruments, Windows/macOS runtime, human mix preference. These short instrumental arrangements test musical behavior; they are not an assessment of release-ready mastering.

For the next round, vary workflow rather than repeating these fixtures: e.g. a longer arranged song using original printed audio, a send-effect tail, and a deliberately rejected revision. Recheck current main and append confirmed findings here.

## Round 2 · December 28, 2026 · monitoring, persistent transport and recovering an interrupted session

**Three new confirmed defects, fixed on the same review branch.** A metronome-like guide routed to the first hardware pair contaminated the exported Master; a loop toggle was not saved; and an edit obstructed by a concurrent external save could be lost when the MCP client's response pipe disconnected.

**Baseline:** fresh remote lookup still showed main at `be8e0ff83aa06e7bb4359144e5b0bba79d9b78f8` after #203. Each of the two song scenarios below was performed with that exact main's native server, then repeated on this branch, preserving Round 1's already-published `e447704baa60a44468db9a51e7c7ec00dbafb40f` changes.

| Original song sketch | Workflow | Render |
| --- | --- | --- |
| **Cloud Lantern** · 106 BPM, 6/8 | Three-part, gently syncopated reed/bass/tin arrangement; preserve bars 3–4 as the loop and test last-call persistence plus Undo/Redo. | 3 tracks, 46 MIDI notes, 10.19 s |
| **Mint Circuit** · 124 BPM, 4/4 | Brighter pulse and bass; use an intentional monitor-only guide, then explicitly route into Master, Undo, and add a quiet reverb return. | 3 tracks + an optional return, 70 MIDI notes, 11.61 s |

### R2-01 · A successful loop toggle was lost on close · fixed

1. Author the arrangement over MCP. Set `loop_start:"3.1.1"`, `loop_end:"5.1.1"`, and `loop_enabled:false` using `set_tempo_meter_loop`. Bounce and run a session with no further edits after `transport {"loop_enabled":true}`.
2. **On main:** the live overview says enabled, but the saved file still says false. Closing and reopening leaves it false; in a separate session, Undo/Redo after changing only the loop returns “nothing to undo/redo.”
3. **After:** the toggle is a labeled project edit, saved immediately and retained across a fresh native process. A repeated true request adds no history step. Undo restores false, Redo restores true, and the 5,760–11,520-tick endpoints stay intact. The 489,057-frame whole-song bounce matches the pre-toggle render exactly (a full-song export should not repeat the playback loop). No change to ephemeral Play, Seek, or metronome controls.

### R2-02 · Monitor-only hardware Out 1/2 leaked into a Master export · fixed

1. Create *Mint Circuit* through MCP, then open a disposable copy with its existing guide track's `hardware_output` set to pair 0 (Out 1/2). A second otherwise-identical copy was configured to pair 1 (Out 3/4). This fixture represents a desktop routing choice; the native MCP exposes readback and allows a move back to Master, but does not currently expose assigning a hardware pair.
2. Bounce both with `bounce_and_analyze`, range song, tail 0, stereo 48 kHz PCM16. The hardware-direct signal intentionally bypasses the Master bus, so the Master file should be identical for both pairs. **On main:** Out 1/2 contributed unintended dry signal: **127,485 of 557,419 stereo frames** differed, with maximum 3,665 PCM16 counts. With an actual reverb return receiving a 0.45-level send from that track, 127,498 frames differed (same maximum delta).
3. **After:** the master-only offline path does not fold any direct device-monitor pair into the exported mix. Both dry cases and both return-fed cases match their respective Out 3/4 controls, **0 differing samples**. The reverb send still contributes to the Master: the wet reference differs from the dry reference in 557,388 frames (maximum 395 counts). Explicitly routing the guide to Master produces the original all-voices render sample-for-sample; Undo restores the dry hardware-routed render. Existing native live-monitor and direct track stem tests remain green. The live audio device callback still includes hardware monitors; we did not mute the track or remove its sends to achieve the fix.

### R2-03 · A disconnected response pipe skipped saving the recovery copy · fixed

1. Open a disposable copy of *Cloud Lantern*. While its MCP server is active, publish the valid, different *Mint Circuit* project to the same file path using an atomic replacement. Close the client-side stdout reader; then send a pan edit to *Cloud Lantern*'s first instrument (`pan:0.66`).
2. **On main:** the server correctly refuses to overwrite the independently published song. But the next response fails with Broken Pipe, skips the normal finalize/save-recovery step, exits 1, and leaves **zero** recovery projects. The user's unsaved edit vanishes with the process.
3. **After:** normal EOF, read errors, response write/flush errors and call-log flush errors all pass through the same dirty-save finalizer. The disconnect still returns an I/O failure, with the recovery information included; one recovery project retains the three original tracks and the exact requested pan 0.66. The independently replaced song's SHA-256 remains unchanged. Existing clean-session no-rewrite and ordinary conflicting-save controls still pass. This does not claim filesystem transactions have become atomic between independent desktop and headless writers, or that abrupt OS process termination can be recovered.

### Verification and limits

- **Native musical replay:** 18 fresh stdio MCP sessions (9 per revision), 98 tool calls (48 baseline, 50 final), and 18 whole-song WAVs (9 per revision). Every batch was staged as a dry run, checked for unchanged project contents, then approved. All expected intentional failed calls were observed: baseline missing Undo/Redo and the obstructed write; final only the deliberately obstructed write. Full reopened or routed mix/control comparisons were exact where expected. Both original full compositions have no PCM16-clipped samples. No original user project was modified.
- **Red/green:** the new engine first-pair export test failed before the fix (reported peak 0.27094868 instead of silence), and both new server tests failed before the fix (loop Undo depth did not increase, disconnected response contained no recovery information). All passed afterward. Six server regressions and 18 focused hardware/monitor/stem tests passed. The export test also compares return-fed WAV samples exactly.
- **Broader tests:** Linux core, engine, MCP and eval unit/integration suites: **1,121 passed, 0 failed, 6 existing ignored** (including native isolated CLAP program-change, golden renders and the previous round’s regressions). A first attempt exhausted temporary storage; relocating test scratch space fixed those I/O failures. The final run built the CI-required CLAP fixture/worker before running the tests. All-target Clippy for the three changed crates passed with warnings denied, and formatting and patch whitespace checks passed. Hosted multi-platform CI follows the PR.
- **Commands:** `cargo build --locked -p daw-engine --example clap_test_entry --bin overdaw-plugin-host`; `cargo test --locked -p daw-core -p daw-engine -p daw-mcp -p daw-eval --lib --bins --tests --no-fail-fast`; `cargo clippy --locked -p daw-engine -p daw-mcp -p daw-eval --all-targets -- -D warnings`; `cargo test --locked -p daw-eval --bin overdaw-beat-eval serve::tests::`; `cargo test --locked -p daw-engine --lib hardware_`; `cargo fmt --all -- --check`; `git diff --check`.
- **Scope:** native Linux headless sessions, internal synths and built-in reverb, offline wav measurement and native engine routing tests. No subjective listening claims, actual hardware monitoring, GUI or external commercial plug-in behavior.
- **Next possibilities:** native sample-backed arrangement vs a discarded preview loading replacement bytes; duplicate plug-in parameter selectors and restored-state acknowledgements; verification of >30-second protected comparisons. These remain hypotheses here, not fixed or reproduced findings.
