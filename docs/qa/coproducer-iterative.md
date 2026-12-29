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
