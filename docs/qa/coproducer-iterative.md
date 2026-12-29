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

## Round 3 · December 28, 2026 · source identity, expressive MIDI editing and plug-in controls

**Five more player-facing defects, confirmed with actual Co-Producer sessions.** A preview did not protect edited clips whose existing WAV changed; mismatched inherited/explicit MIDI channels lost performed accents and could chase a released pedal; duplicate plug-in selectors produced contradictory readback; and a portable project with relative timeline media could not bounce when opened from another working directory.

**Baseline:** repository main still `be8e0ff83aa06e7bb4359144e5b0bba79d9b78f8` at the start. The prior two rounds are retained at `1c11b8a8a49e783255e42b6708387a32a47b96b3`. Native scenarios were run with exact current main, then the branch's fixes. Only the test's own source files were replaced.

| Original song sketch | Workflow | Render |
| --- | --- | --- |
| **Salt Envelope** · 112 BPM, 4/4 | Two placements of an independently synthesized original pulse plus low and high MIDI phrases; gain preview, intentional source replacement, fresh approval, portable-folder reopen. | 3 tracks, 25 MIDI notes, 2 audio clips, 10.71 s |
| **Moth Semaphore** · 102 BPM, 5/4 | Three-part uneven-meter phrase with tracked pressure accents; precise note moves, grid alignment and trim after a pedal release. | 3 tracks, 25 MIDI notes, 11.76 s |
| **Copper Fog** · 120 BPM, 4/4 | A reverb-colored lead, low drone and sparse glints; contradictory aliases vs a single deliberate wet-mix setting. | 3 tracks, 24 MIDI notes, 8.00 s |

### R3-01 · Changed existing audio clip ignored the source-file approval receipt · fixed

1. Generate an original two-second stereo pulse WAV and place it twice via `search_samples` and `place_audio_sample`. Stage `edit_audio_clips` with `operation:"gain", gain:0.64` on the first existing clip. An independent unchanged-file control is staged, approved and bounced.
2. Atomically replace the referenced WAV at the same path with a different original two-second pulse (same sample rate, frames and channels). **On main:** Apply accepts the staged change and mutates the project. The resulting WAV differs from the reviewed-source control in **96,774 of 514,286 stereo frames** (max 4,015 PCM16 counts).
3. **After:** the receipt covers changed clip contents even when ID and filename are unchanged; source changes make Apply fail without changing the project. Restoring the exact original bytes permits approval; the fresh proposal's complete render matches the independent control (0 differing samples), Undo restores the pre-edit project/audio, and a new native session reproduces the approved bounce. Completely unchanged audio clips are not newly fingerprinted simply for unrelated MIDI edits. This is a receipt fix, not a claim that every existing media byte is captured in a review or that the desktop's live decoded sample cache is isolated.

### R3-02 · Note moves and quantize lost key pressure across equivalent MIDI channel spellings · fixed

1. In *Moth Semaphore*, write one inherited MIDI note, one explicit channel-0 note, and another inherited note. Add pressure using the opposite representations: explicit channel 1 in the MCP UI (zero-based channel 0) and “track”. On the default track they have the same effective channel.
2. Move pitches 61 → 63 and 66 → 68 with onset offsets +120 and +80 ticks; quantize the third note's attack 4,370 → 4,320 ticks. **On main:** all three pressure points stay attached to their former pitches/ticks despite the note moves. The 564,706-frame WAV differs from an independently retargeted pressure control in **27,254 frames**, maximum 2,097 PCM16 counts.
3. **After:** values/channels stay as originally stored while the effective key and tick follow their note: (330, 63), (1540, 68), (4420, 70). The entire rendition matches the independent hand-addressed control (0 differing samples). The regression also checks non-default track channels, another distinct channel, and ambiguous shared voices that must not be retargeted.

### R3-03 · Trimming a clip chased both sides of a released pedal · fixed

1. On the independent damper line in the same song, write CC64 down (127) at tick 100 explicitly on channel 1 and CC64 up (0) at tick 200 via “track”. Trim the start past both events to source tick 300.
2. **On main:** it chases two effective-same-channel CC64 points at tick zero, up then down, so the previously released damper is held across the remaining notes. **404,633 of 564,706 stereo frames** differ from a render that removes the stale down message, maximum 9,191 PCM16 counts; whole-mix RMS is −23.08 rather than −25.62 dBFS.
3. **After:** there is one effective-channel chase: CC64 up at tick zero. The fixed WAV exactly matches the current correctly edited phrase plus the independent release-only control (0 differing samples). The regression checks a physically different channel remains independent, an authored boundary release prevents a false chased-down value, and an outward trim after serialize/reload reconstructs the original recorded controller events. Single-step Undo and reopened renders pass. This does not change the separate question of reproducing a pending bank select versus the committed program at a trim boundary.

### R3-04 · Duplicate numeric/name plug-in selectors can never both acknowledge · fixed

1. Mount built-in Reverb on the lead in *Copper Fog*. `list_plugin_params` identifies Mix as ID 4 with default 0.30. Call `set_plugin_params` with `params:{"4":0.14,"Mix":0.82}` directly, then stage the same conflicting object in a batch.
2. **On main:** the live call reports two updates for ID 4, chooses 0.82 and simultaneously returns `readback_pending:true` because readback cannot match both values. The dry-run batch also stages 82% as though the request were unambiguous. The uncontrolled live change affects 377,995 of 384,000 stereo frames, max 6,239 PCM16 counts, with mix RMS moving from −25.74 to −21.48 dBFS.
3. **After:** both direct and staged paths reject duplicate *resolved* parameter IDs before any edit; original 30% and persisted project remain unchanged. A single Mix=0.42 request still works, changes the audio, reopens exactly, and Undo restores the original mix. The shared resolver also serves external plug-in edits; this built-in native session directly proves ambiguous parameter dispatch/readback, **not** that the separate asynchronous external CLAP change→restore save-ACK problem has been fixed.

### R3-05 · Headless bounce of portable, project-relative audio failed outside the song folder · fixed

1. During private export packaging, copy the original *Salt Envelope* pulse into `Media/salt-grains.wav` beside an editable song, update its two clip references to this normal portable path, and start the native MCP with the existing project from a different launch folder. The app's desktop save already uses project-relative paths. **On exact main:** both real audio clips report “No such file or directory” despite the media existing beside the song; no requested bounce is produced.
2. **After:** the Co-Producer bounce resolves the portable timeline paths using the app's existing project-folder resolver on a temporary render copy. The relocated full song's decoded 514,286-frame PCM matches the original absolute-path project's approved render sample-for-sample. It does not rewrite the original relative paths. Already-absolute projects remain borrowed without cloning tracks. The new regression includes master and per-track renders and protects a relative media destination even when that source file is currently missing.
3. This specifically covers the Co-Producer bounce and its output preflight. It is not an assertion that every non-MCP export entry point or copying a relative-media project with `serve --start FILE` into an unrelated directory has been corrected.

### Verification and limits

- Three songs authored through the native MCP and no protected external music. All project edits were staged, checked for unchanged state and approved except intentionally invalid/rejected cases. Each accepted version reopened and rendered sample-exactly; Undo restored the appropriate prior project/audio. No clipped PCM16 samples in the accepted full songs.
- **Native method:** stereo 48 kHz PCM16, no normalization or gain matching. A/B references were independently performed using exact desired edits. The additional portable packaging test opens the extracted relative path in a fresh native process, not by changing working directory. Both song and source were copies.
- **Red/green:** five added regressions reproduced their respective failures before the fixes, then passed. All five Round 1 transform cases and the prior Round 2 transport/monitor/save regressions passed again. Final Linux core/engine/MCP/eval unit and integration suites: **1,126 passed, 0 failed, 6 existing ignored** (native isolated CLAP and golden render controls included). Core and MCP all-target Clippy with warnings denied, rustfmt and whitespace checks passed.
- **Exact main/final native count:** 20 stdio sessions, 152 tool calls and 37 successful complete bounces, including the failed main/working final relocation case. The three tested rejections on final were the changed sample source and the duplicate parameter live/batch calls. Another exploratory intermediate-build relocation failure and the repeated development render are not included in those totals.
- **Commands:** `cargo test --locked -p daw-core --test coproducer_transform_expression`; `cargo test --locked -p daw-mcp --lib`; `cargo test --locked -p daw-core -p daw-mcp -p daw-eval -p daw-engine --lib --bins --tests --no-fail-fast` (with the CI fixture and worker built first); `cargo clippy --locked -p daw-core -p daw-mcp --all-targets -- -D warnings`.
- **Limitations:** no subjective listening judgment, physical instrument or desktop playthrough. The external CLAP state-acknowledgment edge case, desktop discarded-preview sample cache contamination, committed-versus-pending MIDI program-bank chase, and >30-second protected comparisons are separate follow-ups, not solved here. Avoid repeating these five already-fixed cases in future discovery rounds.

## Round 4 · December 28, 2026 · long automation arcs and mix-aware musical feedback

**Three more confirmed defects, fixed and measured.** Repeating a section changed a steep automation tail just outside that section. A parked muted-group draft still polluted the beat and key report. A deliberately wet-only lead was misdiagnosed as silent under a zero-valued automated dry fader; an active send lane at zero was incorrectly counted as an audible wet path.

**Baseline:** exact remote main `be8e0ff83aa06e7bb4359144e5b0bba79d9b78f8`. Prior three rounds retained at `4d842b67a0492ff9334cc19e18b97cec0fe6a8b5`. Both songs were built from empty projects and replayed on exact main and final implementation.

| Original song sketch | Workflow | Render |
| --- | --- | --- |
| **Longglass Relay** · 192 BPM, 4/4 | 33-bar original relay melody, glass answers and low beacon; copy the first bar into the arrangement under a long, steep fader rise. | 3 tracks, 249 MIDI notes after copy, 42.50 s |
| **Night Cabinet** · 110 BPM, 4/4 | Eight-bar reed and bass song with a wet-only bell and a deliberately parked rejected draft in a muted group; verify score/mix judgments against independent native audio controls. | 6 tracks including group and return, 73 MIDI notes (8 parked), 17.45 s |

### R4-01 · Section duplication reshaped a steep fader ramp outside the copied region · fixed

1. Write a 33-bar song, with a rising track-volume lane from tick 3,839 (value 0, curve −1) to tick 126,719 (value 1). The muted first bar ends just before that rise; copy the opening section to tick 3,840 with `edit_arrangement`. Its original subsequent automation should shift by exactly one bar without changing shape.
2. **On main:** the original tick 3,868 played value 0.228463; after the copy the corresponding shifted tick played 0.165434 (about −2.8 dB fader gain). The largest error within the first shifted bar was **0.0630291**. The copied arrangement's 2,040,000-frame stereo WAV differs from a separately authored mathematical reference in 38,946 frames, at most **339 PCM16 counts**. The first 200 ms after the copied section have −52.66 dBFS difference RMS.
3. **After:** adaptive linear subdivisions stop at tick resolution rather than at an arbitrary 10-level recursion depth, with a bounded budget of 4,096 generated refinements per cut. The lane grows from 218 to 397 points on this real long song. Maximum first-bar value error is **0.0000099343** (about 6,345× smaller); the 42.5-s WAV matches the independent exact power-curve reference within **one PCM16 count** everywhere, not necessarily bit-for-bit. The first 200-ms difference RMS is −110.79 dBFS (58.13 dB smaller), with window loudness −28.94692 vs −28.94684 dBFS. Undo and a separate reopened render are exact. The original input is a deliberately steep but legal musical automation curve, not a synthetic assertion disconnected from rendering.

### R4-02 · Muted subgroup polluted beat/key feedback despite no rendered contribution · fixed

1. In *Night Cabinet*, put an intentionally rejected low-note phrase on a fourth instrument routed to a muted group. Leave the child track itself unmuted. Run `beat_report` and bounce; compare with explicitly muting that child in a disposable copy.
2. **On main:** the score reports four instrumental parts including the parked child. It emits two extra warnings about that child (low notes and out-of-key) although the 837,818-frame Master render is **sample-identical** between group mute and direct child mute.
3. **After:** beat score, key input, groove/shape and listening-cue evidence use the possible Master route in the selected window, including group mute and solo. The report identifies three actual possible musical contributors, exactly as direct mute does, retaining the same genuine remaining warning about the audible reed. Route/solo changes that alter the audible part set make the preview beat-check refresh; ordinary non-silencing fader adjustments need not invalidate it. This is still project-event analysis, not inferred listening perception. The actual Master audio did not change.

### R4-03 · Automated faders and sends confused wet/dry diagnostic classification · fixed

1. The reflection bell is set to dry volume 0 with an enabled constant-zero volume lane and a 0.65 pre-fader send to a real reverb return. **On main:** the bell's dry stem is silent, so the report wrongly sets `silent_warning:true, wet_only:false`. Muting the bell completely changes **817,587 of 837,818 stereo frames** (maximum 5,242 PCM16 counts): this confirms it really contributed to the reverberant mix.
2. A second copied-project fixture uses the established static pre-fader send route but adds a desktop-authored send-automation lane at a constant zero; its dry fader remains zero. (MCP presently allows send routing but not authoring that send lane.) On main the report calls this wet-only and audible even though its Master WAV is exactly identical to the full mute control.
3. **After:** active fader/send automation takes precedence over the corresponding static value. A possible positive level in the selected span is found from the endpoints and interior points of a monotonic curve. The real wet-only bell reports audible/wet-only with no silent warning; the closed-send control reports inaudible, not wet-only, and no instrument-silence warning. The actual song's Master is unchanged across before/fixed builds, and closed-send vs mute remains byte-identical. This also keeps normal pre-fader routes possible when a dry fader is zero. Route evidence remains a possibility calculation, not proof that every concurrently modulated route overlaps in time or that a plug-in audibly generates sound.

### Verification and limits

- **14 fresh native stdio MCP sessions**, 90 tool calls and **22 complete bounces**, 11 on each exact revision. There were zero native tool failures in these two deliberate musical work flows. Every edit was staged and checked before approval; both accepted songs reopened sample-identically, and Undo or Undo/Redo restored the expected song and PCM. No accepted composition clipped.
- Three new regressions failed before these fixes and passed afterward. Full Linux native core, engine, MCP and eval suites: **1,129 passed, 0 failed, 6 existing ignored** (including isolated CLAP, golden audio, and all earlier round regressions). Core/MCP all-target Clippy with warnings denied, rustfmt and whitespace checks passed. Hosted multi-platform checks follow the PR.
- Commands: `cargo test --locked -p daw-core --test coproducer_automation_curve`; `cargo test --locked -p daw-mcp --lib`; `cargo test --locked -p daw-core -p daw-mcp -p daw-eval -p daw-engine --lib --bins --tests --no-fail-fast` (build the CI's CLAP example/worker first); `cargo clippy --locked -p daw-core -p daw-mcp --all-targets -- -D warnings`.
- **Not claimed as fixed:** The 42.5-second full-song native bounce is not the desktop protected-comparison worker's long excerpt path. The latter, committed vs pending MIDI bank/program chase at trims, GUI decoded-preview cache isolation, and external CLAP state-ack sequencing still need dedicated actual reproductions. No subjective listening, physical hardware or GUI claims.
