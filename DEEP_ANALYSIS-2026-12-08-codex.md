# OverDAW Deep Analysis — 2026-12-08

- **Mode and scope** — Full audit of `daw-core`, `daw-plugins`, `daw-engine`, `daw-ui`, `overdaw-clap`, packaging scripts, and CI. Three independent subagents covered core, engine/plugins, and UI. Findings were checked against code at the integration points.
- **Audited snapshot** — Clean local `main` commit `f8258abce49a6c999735e9937cf70d779bd16a61` in the existing detached checkout at `/tmp/opencode/overdaw-main`. All line references below are to this snapshot.
- **Active workspace** — `polish/m3-ui-followups` at `9dbdb8e59594c3325d314dfade41f69d63285ca0`, with an untracked `.opencode/` directory at intake. It is an ancestor of `3731e26` and lacks the Sampler, Note FX, Group buses, Devices, and other features in the proposed plan. Both checkouts stayed on their original commits. Only this report was added to the working workspace.
- **Fixup scope** — `3731e26..f8258ab` is a single commit containing all five batches. The ordered crate tests below replay the checks on that combined snapshot. The historical test results at the individual batch boundaries cannot be reconstructed from its Git history.

## Executive summary

The workspace gate passes, and the built-in DSP and callback tests cover important paths. Recording safety, arrangement edits, and export routing still have reachable defects. Save Take As can replace a WAV still referenced by the project, and opening a project can eagerly expand loop repeats until memory is exhausted. Ordinary loop moves and splits alter the music. The next fix should protect project media in the Save Take As path and retain the parked take when the destination is rejected.

## Findings

### P0 — Protect project media when saving a parked take

**Verified by static trace.** Save Take As in `crates/daw-ui/src/project_files.rs:1030–1047,1093–1095` drops the picker overwrite decision and skips `check_destination` at `:1878–1909`. The recording path treats every forced path as overwrite-approved and commits the WAV before adding the clip (`crates/daw-ui/src/recording.rs:1208–1226,1249–1265`). A user recovering a failed take can select a source WAV used by an active or alternate take. The new recording replaces the previous performance for every reference, and project Undo cannot recover the prior bytes. A file created between selection and commit can also be replaced.

Reuse project-media identity checks including aliases, carry explicit overwrite consent through the picker, and enforce no-clobber at commit when consent was absent. Verify with a parked take and a sentinel WAV used only by an inactive take. The sentinel should survive and the parked PCM should remain retryable. The checked-in prior deep analysis already flagged this path. Fixup 5 makes the project guard route to it more often.

### P0 — Bound loop preparation before opening a project

**Verified by static trace.** Project load sanitizes loop lengths and admits a one-tick cycle with a very large arranged length (`crates/daw-core/src/model.rs:1843–1849,1906–1929`). Opening replaces the project and eagerly compiles it (`crates/daw-ui/src/project_files.rs:296–301,368`, `crates/daw-ui/src/main.rs:834–836`). The sequencer materializes each MIDI repetition (`model.rs:4569–4615`), and the audio scheduler allocates one entry per repeat (`crates/daw-engine/src/audio_file.rs:499–530`). A clip with one note, a one-tick cycle, and a billion-tick length can request roughly two billion note events before playback. This also affects large edits through the same preparation paths.

Represent repeating patterns once and bound sequence/schedule preparation before replacing the current project. If a project exceeds the supported budget, retain the current document and report why. Test a short valid loop and reject an extreme fixture via the public load path without actually generating billions of events.

### P1 — Preserve loop length and audible source phase through arrangement edits

**Verified by execution and static trace.** A same-tempo move through `AudioClip::retime` treats the source window as the arranged duration, then scales the cycle by the resulting length ratio (`crates/daw-core/src/model.rs:639–688`, called by `crates/daw-ui/src/clip_edit.rs:59` and `crates/daw-ui/src/clipboard.rs:230`). At 120 BPM, a 0.5 s source with a 960-tick cycle arranged across 3,840 ticks became 960 ticks with a 240-tick cycle when moved. The existing test supplies the full arranged duration as source metadata (`model.rs:6828–6861`).

The section operations invoked by the timeline menu (`crates/daw-ui/src/timeline.rs:4758–4772`) slice only stored clip contents and clear looping and alternate takes (`model.rs:4004–4074,4215–4256,4276–4302,4395–4446`). In the probe, inserting time halfway through four repetitions yielded one MIDI note in the first half and zero in the second. The expected count is two per half. Regular audio Split also clears looping on both pieces after applying a modulo offset (`clip_edit.rs:174–205`), so halves longer than one source window read adjacent source audio or fall silent.

The tempo-render cache also resamples just the first cycle and reuses it at a constant sample-rate ratio (`crates/daw-engine/src/tempo_clip.rs:31–40`, `crates/daw-engine/src/audio_file.rs:473–529`, `crates/daw-engine/src/graph.rs:2823–2854`). At 48 kHz, a 24,000-frame one-beat render from the 120 BPM region can leave half of the 48,000-frame repeat silent in a later 60 BPM region.

Model arranged duration and source-cycle duration separately. Share the same phase-aware slicing model between section operations and clip editing, with each take sliced where representable. Cache distinct tempo shapes where the clip repeats through a tempo change. Compare renders before and after a split on and between cycle boundaries, and cover a same-tempo move and a 120→60 BPM retime with one-cycle source metadata.

### P1 — Map warped split endpoints through the warp curve

**Verified by execution and static trace.** A section split computes source offsets and durations linearly (`crates/daw-core/src/model.rs:3994–3999,4045–4074`), while the renderer synthesizes endpoints from the split clips' offset and duration (`crates/daw-engine/src/tempo_clip.rs:94–108`). Splitting a one-second source at a marker mapping tick 960 to source 0.75 s produced a right-hand offset of 0.500 s. Ordinary Split clones the marker array and trim leaves the old marker bounds in the clip (`crates/daw-ui/src/clip_edit.rs:174–205,251–268`). The audio editor can also add points after the first cycle even though the loop renderer uses only first-cycle markers (`crates/daw-ui/src/audio_clip_editor.rs:770–795`, `tempo_clip.rs:94–104`).

Evaluate both piece boundaries through the same piecewise mapping as playback, keep interior pins per piece, and map editor interactions to the source cycle. Test source endpoints and rendered continuity at a marker and between markers.

### P1 — Synchronize section edits and preserve splice-boundary tempo

**Verified by static trace.** Section actions set sequence/audio/discrete flags (`crates/daw-ui/src/timeline.rs:4758–4772`), but edits can move tempo points and clear `track.frozen` (`crates/daw-core/src/model.rs:4143–4181,4312–4320,4352–4359,4497–4509,4548–4549`). The UI sends the tempo map only on the separate tempo flag and frozen state through track upserts (`crates/daw-ui/src/main.rs:949–976,2358–2362`). Live playback can retain old BPM and skip a track's instrument or inserts after the track appears unfrozen. Deleting a section also drops the effective BPM when its last change was inside the deleted region. At 48 kHz, a surviving 960-tick beat formerly at 60 BPM then plays in 24,000 frames at 120 BPM instead of 48,000.

Preserve the old boundary BPM at each splice and deliver changed tempo, track freeze, plug-in mounts, and schedules together. Verify the live render against a freshly constructed engine after each section operation, including a frozen track crossed by the edit.

### P1 — Render Return stems from the actual send graph

**Verified by execution and static trace.** Export retains direct feeders, multiplies every send by static fader gain, disables volume automation, makes the sends pre-fader, and mutes frozen feeders (`crates/daw-engine/src/export.rs:324–393`). This changes previously pre-fader sends, loses members of feeding Groups, and excludes frozen feeder media (`crates/daw-engine/src/audio_file.rs:425–432`). A zero-fader track with a pre-fader send produced a master peak of 0.056569 and a silent Return WAV. The existing test uses a unity fader and a direct feeder (`export.rs:1706–1756`).

Preserve the source graph and its automations, then suppress only dry summing for the stem. Expand routing dependencies for Group feeders and account for those sources in worker progress (`crates/daw-ui/src/plugin_worker.rs:242–259`). Compare isolated wet output against the same live mix for zero-fader pre, automated post, grouped, and frozen sources.

### P1 — Preserve transformed note identity and timing through Note FX

**Verified by static trace.** Fixup 5 sends the same sequencer ID with the root and every chord tone (`crates/daw-engine/src/note_fx.rs:247–255,587–598`, through `crates/daw-engine/src/graph.rs:1130–1135`). The synth treats a repeated sequencer ID as one retriggered voice (`crates/daw-engine/src/synth.rs:219–238`). A sequenced C with +4/+7 on the built-in synth therefore leaves only G sounding. Changing the chain while notes are held still dispatches some releases as Sequencer despite stored Live origin (`graph.rs:585–615`), and the synth filters by source (`synth.rs:298–322`). Keep checks also need the original input pitch for notes whose pitch was transformed (`crates/daw-engine/src/sequencer.rs:316–324`).

Arp catch-up emits due outputs before rendering the entire chunk (`note_fx.rs:337–371`, `graph.rs:644–666,743–759`). A 6,000-frame sixteenth note at 48 kHz/120 BPM can be advanced before the first audio in an 8,192-frame callback. Keep separate origin and output voice identities, release by origin, and split at arp boundaries or carry sample offsets through the graph. Test simultaneous chord pitches, live release after a chain edit, and identical note timing across callback sizes under `assert_no_alloc`.

### P1 — Complete sidechain and envelope timing across chunk boundaries and restarts

**Verified by static trace.** Group-to-Instrument reads an earlier Group output for the current frame count without a valid-length field (`crates/daw-engine/src/graph.rs:1323–1343,1548–1564,1734–1736`). A 256-frame consumer after a 64-frame producer can read stale frames 64–255 from an older chunk. The EnvFollower snapshots the accumulating callback meter as its previous-chunk peak (`graph.rs:1788–1791,2054–2059`), so an impulse in the first 256 frames of a 1,024-frame callback keeps feeding the same peak during the later silent chunks. Initial export mounts set the sidechain, but offline restart remounts only the node after detach clears routing (`crates/daw-engine/src/export.rs:527–538,723–763`, `crates/daw-engine/src/clap_host.rs:2248–2255`).

Use a timestamped or length-checked sidechain buffer, track independent chunk and callback peaks, and restore routing on offline reactivation. Test alternating chunk sizes, an impulse followed by silent chunks in one callback, and restart of a sidechained export plug-in.

### P1 — Preserve source automation and restore the pre-drag value on Undo

**Verified by static trace.** Batch move drains lanes before checking destination plug-in identity or capacity (`crates/daw-ui/src/clipboard.rs:350–369`, `crates/daw-core/src/model.rs:2447–2457,2540–2556,2603–2645`). If the destination cannot accept the points, the track left behind loses automation. The test checks only whether a destination lane was created (`model.rs:7084–7088`).

Touch finishes after 50 ms without an update, even while the pointer remains down (`crates/daw-ui/src/auto_write.rs:99–114`). The Inspector only requests writes on value changes, and the session snapshot is captured after the first fallback fader edit. Completion then cancels the pre-edit frame gesture (`crates/daw-ui/src/track_inspector.rs:263–270,319–326`, `crates/daw-ui/src/main.rs:1544,2196–2204`, `auto_write.rs:62–70,205–211`). Pausing mid-drag can therefore write a premature return and create multiple Undo steps. Undo can also restore the first edited value instead of the value before the drag.

Plan compatible transfers before removing points. Give Touch explicit held and release signals and use the pre-widget snapshot. Test a multi-clip move to an incompatible plug-in and one real fader drag with a pause longer than 50 ms.

### P1 — Reject non-recordable targets and relink inactive takes

**Verified by static trace.** Record can auto-arm a selected Group when no track is armed. The recording path rejects Return/Frozen but omits the same `accepts_clips` predicate used by ordinary arming. Finishing MIDI consumes the session and then fails clip insertion. Audio can write an orphan WAV and park the data (`crates/daw-ui/src/recording.rs:491–532,609–613,695–700,876–909,1225–1265,1715–1720`, `crates/daw-core/src/model.rs:1025–1027`). Use the same predicate across entry points and keep recorded data recoverable if a target becomes invalid.

Missing Media locates inactive takes using all media paths, but its relink loop rewrites only the active clip's `file_path`. It reports success and clears the export error even when the inactive take still points to the missing file (`crates/daw-ui/src/media.rs:328–360,372–377`). Update both clip and take references and test with distinct paths, take switching, and Undo.

### P1 — Defer Mixer removal and freeze all interactive insert controls

**Verified by static trace.** Batch 5 omitted the Mixer changes. Bypass on a frozen track still mutates during draw, while add and drag controls remain interactive (`crates/daw-ui/src/mixer.rs:478–583`). Master removal deletes the configuration during draw (`mixer.rs:1643–1658`), and the output handler only resynchronizes (`crates/daw-ui/src/main.rs:2794–2797`). For deferred track FX, `frame_before` is cloned before the snapshot at the actual mutation site, so the Undo before-image can still carry a stale plug-in blob (`main.rs:1612,2772–2787`). The Devices path already takes a dedicated snapshot after pulling CLAP state (`crates/daw-ui/src/device_chain.rs:1219–1220,1251–1252`).

Disable the whole insert rack while frozen and use one deferred mutation path that captures live state before committing the undo snapshot. Verify by removing and undoing a Master insert whose live state has changed since the last project snapshot.

### P1 — Keep MIDI loop exports and time transforms consistent with playback

**Verified by execution and static trace.** SMF export writes only the stored pattern (`crates/daw-core/src/midi.rs:274–307`), while playback repeats it (`crates/daw-core/src/model.rs:4569–4615`). The four-cycle probe exported one note. Half Speed extends the arranged length, but playback still rejects notes beyond the old cycle and clips releases at that boundary (`model.rs:3485–3488,4570–4577,4596–4615`). A 600-tick note in a 960-tick cycle can become 1,200 ticks in the editor yet sound for at most 960 ticks.

Share bounded repeat traversal between playback and SMF, preserving mute and control timing. Define whether time scaling changes the pattern cycle or materializes the clip first, then assert compiled note lengths after both transformations.

### P1 — Respect the Sampler trigger range and reject oversized sample loads

**Verified by static trace.** Slice to Sampler packs 92 slices starting at MIDI 36, but still caps generated note index at 60. Slices 62–92 all trigger slice 61 (`crates/daw-ui/src/audio_clip_editor.rs:879–909,941–949`). Independently, packing can accept audio larger than the four-million-frame kernel cap. The loader silently returns while CLAP state load reports success (`crates/daw-plugins/src/sampler.rs:49–65,120–123,301–313`, `crates/daw-plugins/src/framework.rs:557–575`). A 90-second 48 kHz file has 4.32 million frames and can appear to load while the preview plays the fallback sample.

Generate each trigger from its validated slice index and reject unplayable sample data before replacing the current state. Verify all 92 pitches and preserve the last playable sample after an oversized load.

### P1 — Release the live CLAP pedal on hardware panic

**Verified by static trace.** Hardware CC 120 and CC 123 map to the same AllNotesOff event (`crates/daw-engine/src/midi_in.rs:81–83`). The engine clears only built-in synth pedal state and forwards note-offs for physically held keys (`crates/daw-engine/src/graph.rs:2344–2358`). A released key latched by FM Keys' CLAP damper is no longer in that held-key table and receives neither pedal-up nor panic. Keep live/sequencer pedal scope and give CLAP instrument routing explicit panic behavior. Test MIDI → graph → built-in CLAP with note-on, pedal down, key-up and each panic message.

### P1 — Isolate third-party native CLAP execution

**Verified by static trace and carried forward.** Scanning and export use subprocesses, but live plug-ins are instantiated in process and their native processors run on the audio callback (`crates/daw-engine/src/clap_host.rs:820,1813–1833`). A native failure or stall can kill the application or stall playback. Keep this a separate hosting project. Test render deadline handling and project recovery using an isolated failing test plug-in.

### P2 — Address remaining worker, DSP, and responsiveness gaps

| Finding | Reachable behavior and verification direction |
| --- | --- |
| Preview results can invalidate a newer request | The failure for preview A unconditionally clears the pending field even after selecting B. B is ignored when it arrives (`crates/daw-ui/src/media.rs:230–244`, `crates/daw-ui/src/sample_browser.rs:195–210`). Match completion by request ID, including cancel/restart of the same path. **Verified**. |
| Stem cancellation can leave already committed output | The worker commits each stem separately and cancellation kills it between stems (`crates/daw-ui/src/plugin_worker.rs:113–119,278–339`). The dialog says nothing was written (`crates/daw-ui/src/project_files.rs:1505–1507`). Stage the set or report completed files. Test cancellation after stem one and before stem two. **Verified**. |
| Escape can discard a take while a context menu is open | The global Escape path checks dialog ownership but can continue to recording cancellation when a clip/track context menu is open (`crates/daw-ui/src/keyboard_input.rs:94–106,158–173`). Give the menu first refusal. **Verified by static trace**, manual focus behavior **Unknown**. |
| Real-time work has no per-callback drain budget | Command, CLAP, and MIDI queues drain to empty (`crates/daw-engine/src/graph.rs:2055–2058,2282–2289,2364–2366,2592–2594`). The producer can replenish during a callback. Chase still scans the preceding control prefix (`crates/daw-engine/src/sequencer.rs:680–722`). Budget work without starving panic/release commands and measure callback times under command floods and dense CC. **Verified mechanism**, device timing **Unknown**. |
| Media and loudness work can exhaust memory or time out | In-progress recordings retain PCM; decoded cache has no global byte budget; partial decode can return the valid prefix (`crates/daw-ui/src/recording.rs:609–613,1165–1185`, `crates/daw-engine/src/audio_file.rs:110–155,209–222,286–397`). Normalization accumulates stereo f32 PCM and rewrites it without corresponding analysis/write progress (`crates/daw-engine/src/export.rs:576–581,635–639,661–688`), about 2.76 GB for two hours at 48 kHz. Use bounded or disk-backed storage and phase-aware heartbeats. **Verified static paths**, timeout threshold impact **Likely**. |
| Plug-in tails and RT param tables remain partial | Tail extension registration exists, but export length uses user-configured tail alone (`crates/daw-engine/src/clap_host.rs:571,701–711,744`, `crates/daw-engine/src/export.rs:438–443,614`). CLAP rescan invalidates UI caches even though the RT node's param range table is captured at activation (`crates/daw-ui/src/clap_sync.rs:45–56`, `clap_host.rs:1276–1281`). Test a long-tail effect and a dynamic param change, then stage any table refresh off-callback. **Verified**. |
| Low-level noise can still trigger transient slicing | The threshold now excludes silence and DC but lacks the requested near-silent peak floor (`crates/daw-engine/src/audio_edit.rs:300–315`). A tiny isolated impulse can exceed a threshold normalized to itself. Add the peak floor and test a nonzero sub-threshold impulse. **Verified**. |
| Devices repaints rescan unchanged Sampler state bytes | The cache key hashes all embedded bytes on each draw (`crates/daw-ui/src/device_chain.rs:1150,1175–1188`). A 60-second stereo float sample at 48 kHz is ~23 MB, or ~1.38 GB/s of reads at 60 Hz before hash overhead. Key by state generation or shared blob identity. **Verified complexity**, frame timing **Unknown**. |
| SMF loses imported meter and channel isolation | Export writes meter, but import drops it and song import rounds against existing meter. Format 0 channels are paired correctly during parse but later share one track and controller stream (`crates/daw-core/src/midi.rs:92–161,224–240`, `crates/daw-core/src/model.rs:2859–2885`). Test a 3/4 round trip into an empty project and independent bend/sustain on two MIDI channels. **Verified**. |
| Plug-in packaging scripts can replace working installs on copy failure | Linux and Windows helpers hard-code `target/release` despite Cargo target-dir overrides (`scripts/build-overdaw-clap.sh:8–14`, `scripts/build-overdaw-clap.ps1:10–13`). The ZIP installer deletes the current bundle before copying its replacement, and its installer path never checks the child exit code (`scripts/install-free-clap-plugins.ps1:74–80,88–100`). Resolve build artifacts from Cargo and stage the whole replacement before publishing it. Use a failing copy and a nonzero installer exit as fixtures. **Verified**. |

### P3 — Keep change labels tied to the actual edit

**Verified by static trace.** History checks note payload differences before take state, and marker changes before clip position (`crates/daw-core/src/history.rs:240–248,275–298`). Comp selection can read as Edit Notes, and moving a warped clip can read as Warp Markers. Prefer the triggering edit, or check the more specific state changes first. The Inspector section jump and precise fade fields also remain open in the prior audit.

## Five-batch verification

| Batch | Verified progress | Remaining behavior or coverage |
| --- | --- | --- |
| 1 · Core | Looped resize preserves source duration, section marker ticks rebase, automation keeps curves, lane compatibility is checked, active-take comp is a no-op, and muted SMF export is covered. | Loop source duration and warped split endpoints are wrong in realistic fixtures. Incompatible move loses source automation. Comp ID fixture has disjoint notes and empty controllers (`model.rs:7092–7161`), so it misses sibling duplicates for a note spanning the cut and fails to exercise controller IDs. |
| 2 · Plug-ins | Sustain state, sampler one-shot release, slice clamping, drum meter encoding, and the explicit empty state chunk are present. | FM Keys test drives the sustain helpers directly (`framework.rs:1020–1058`), and the Drums fixture supplies the preset values and calls sync directly (`drums.rs:390–403`). These bypass MIDI dispatch and preset load plus the first process block. Hardware panic can still leave CLAP sustain latched. |
| 3 · Engine | Peak normalization, group audibility checks, slot reset, frozen utility guard, compensation resets, and transients/DC tests are present. | Return routing, Note FX, sidechain restart, and per-chunk peaks have residuals. The Group export test only checks an audible buffer with the compressor configured, which also passes if the compressor never mounts (`export.rs:1669–1703`). The EnvFollower test checks rise only, and the arp panic test is sequenced rather than live (`graph.rs:3968–4052`). The existing zero-fader pre-fader test uses MIDI/synth (`graph.rs:5048–5089`); it misses the clip fast path. No direct Group-source sidechain test was found. |
| 4 · UI shell | Active/parked Save paths, Undo during recording, project transient reset, new-track import after decode, and stems dialog guards have implementation and targeted coverage where present. | Save Take As can overwrite a prior recording. Preview failures need request matching. Pending-export cancellation and relink remain incomplete. |
| 5 · UI editors | Speed/ArrowRight tests pass, looped MIDI Split has a dedicated fixture, and Devices param edits exercise lane override and Undo. | Mixer requirements are missing. The audio Split fixture checks modulo arithmetic without listening to the source sequence. Direct regressions for reverse Controller Ramp with grid Off, Expand Takes with active index 1, and frozen Devices plus immediate cache write were not found. |

## Subsystem health

| Area | Verdict | Evidence |
| --- | --- | --- |
| Real-time audio | At risk | CPAL calls `AudioEngine::render_interleaved_with` in `crates/daw-engine/src/host.rs:456–477`. The graph drains rings, runs sequencer chunks, built-in synth/FX, CLAP, master effects, monitoring and telemetry (`graph.rs:2048–2211`). Prepared interval lookup, fixed CLAP event buffers, and garbage handoff keep the traced paths allocation-free. CLAP logging callbacks increment an atomic counter (`clap_host.rs:588–595`). Plugin extra-state locks are on load/activation. The tests exercise fixed-size payloads, clip render, monitoring, PDC, and mount/retirement. Drain budgeting, native processors, and frame-deadline measurements remain open. |
| Timing and tempo | At risk | Constant/variable map conversions and loop/chase scheduling have numeric tests. Loop edit and tempo splice defects change playback duration. |
| CLAP, routing and PDC | At risk | Stage compensation and frozen utility have numeric coverage. Return stems, group sidechains, and restart have the gaps above. |
| Recording, export and file safety | At risk | Default take WAV writes use `AtomicFile` with no-clobber (`crates/daw-engine/src/audio_input.rs:489–515`). Save Take As lacks the destination protections used by project save and export. Export watchdog starts at launch (`crates/daw-ui/src/plugin_worker.rs:44–69,98`). |
| Persistence and formats | At risk | Driver- and UI-free core dependencies, defaulted serde fields, load sanitization, and staged JSON save were traced. Unbounded loop expansion and incomplete media/SMF translation remain. Exhausted persisted IDs also merit a guard because the saturating allocator reaches the reserved master ID (`model.rs:30,1548,1725,2142–2145,4710–4716`). |
| DSP | At risk | Non-finite input guards, limiter derivative/ceiling tests, delay/reverb tests, sampler one-shot, and loudness calibration provide coverage. Chunk-sensitive modulation and near-silent transient detection remain. |
| UI behavior | At risk | Timeline, Piano Roll, clip editor, Devices, Mixer, transports, settings, palette, and file guards were sampled through their normal handlers. Small-window scroll sizing is viewport-relative for major dialogs. Native dialog, focus and DPI feel require manual verification. |
| Undo and automation | At risk | Project track snapshots share unchanged tracks; frame coalescing and project replacement are tested. Touch release, Mixer before-images, and incompatible transfer remain lossy. |
| Performance | At risk | Indexed intervals and copy-on-write tracks reduce steady-state work. Loop expansion, aggregate cache, normalization buffers, and repeated Sampler hashes create input-size-dependent cliffs. |
| Tests, shim and CI | Passing on Linux | All five crates build in the workspace checks. The standalone shim exports the same built-in factory (`crates/overdaw-clap/src/lib.rs:6`). CI uses the three gate commands on Linux and Windows with default features (`.github/workflows/ci.yml:13–32`). |

## Prior audit re-verification

`AUDIT_FINDINGS.md` is tracked on audited `main` and absent from the active branch. Verdicts refer to `f8258ab`. The existing checked-in `DEEP_ANALYSIS.md` describes the previous snapshot and was preserved.

| Prior item or group | Current verdict and evidence |
| --- | --- |
| Clean/dirty project guard, parked take, Undo during recording | **Done for guard entry, active Save/Discard, blocked second recording and history operations.** Guard and recording regressions cover these paths (`crates/daw-ui/src/project_files.rs:271–280,738–821`, `crates/daw-ui/src/recording.rs:2235–2360`). **Still open** for source overwrite during Save Take As. |
| Watchdog, installer token, atomic takes, tempo-on-import, sole instrument, saturated paste | **Done on the stated paths.** Launch watchdog (`plugin_worker.rs:44–69,98`), distinct download headers (`scripts/install-free-clap-plugins.ps1:46–53,69,95`), atomic recording writes (`audio_input.rs:489–515`), tempo import and sole-Instrument guard (`model.rs:2638–2655,2683–2698`), saturating paste (`clipboard.rs:420–450`). |
| Orchestrator P0-1–P0-5 | **Done on the originally diagnosed paths.** Sampler full-state packing and restart plus normalized Start/End (`sampler.rs:76–125`, `framework.rs:557–575`), sample folder picker (`project_files.rs:975–1006`), fresh split IDs (`model.rs:4004–4028`), off-barline editor render and automation-lane gutter layout (tests `audio_clip_editor.rs`, `timeline.rs`). **Still open** for the distinct loop/warp and Sampler limits above. |
| Orchestrator P0-6/P0-7 sidechain and Group stems | **Done** for initial live and export routing, missing-group Master fallback, and Group/member stem regression scenarios. **Still open** for variable previous-chunk lengths, Group-dependent Returns, and export plug-in restart (`graph.rs:1548–1564`, `export.rs:324–393,723–763`). |
| Orchestrator P1-1/P1-2/P1-4/P1-6/P1-7 | **Done on checked paths.** Limiter moving-average derivative test, stage delay and master-transport tests, Group labeling and controls, audio capability cache, and calibrated loudness tests passed. Additional routing corners are captured above. |
| Orchestrator P1-3 Touch/Latch and P1-5 export mode/folder | **Still open** for Touch hold/release and the true Undo before-image (`auto_write.rs:62–114,205–213`). **Done** for export mode and folder target (`project_files.rs:1248–1278,1631–1648`). |
| P2 editor/sample-browser polish, alternate-take protection | **Done** for visible-row drum editing, right dock, preview retirement, Master window toggle, palette actions, and export protection of inactive takes. **Still open** for preview completion races, inactive-take relink, and Save Take As protection (`media.rs:230–244,328–377`, `project_files.rs:1093–1095`). |
| Post-`b0d9887` fixup and previous deep analysis | **Done in sampled paths** for fixed RT payloads, lane UI and dirty signals, sampler slice-state format, empty-project focus, and themed Trim/Width. **Still open or regressed** for Note FX routing/identities, warp clip boundaries, Touch edge cases, and multi-surface Mixer state. Expanded evidence is above. |
| Explicitly deferred | **Still open** for native live CLAP isolation, streaming takes, cache bounding, strict truncated-media rejection, audible-tail export, and dynamic RT spec refresh. The old keyboard-shortcuts search-reset item is **Obsolete** because the pane has no search field. Manual Inspector alignment and DPI claims remain **Unknown**. |

## Verification commands

| Command | Fixup `f8258ab` | Active branch `9dbdb8e` |
| --- | --- | --- |
| `cargo fmt --all -- --check` | Exit 0 | Exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | Exit 0 | Exit 0 |
| `cargo test --workspace` | Exit 0, 379 passed, 1 ignored | Exit 0, 215 passed, 1 ignored |
| `cargo test -p daw-core` | Exit 0, 87 passed | Workspace run |
| `cargo test -p daw-plugins` | Exit 0, 26 passed | Workspace run |
| `cargo test -p daw-engine` | Exit 0, 135 passed, 1 ignored | Workspace run |
| `cargo test -p daw-ui` | Exit 0, 131 passed | Workspace run |
| `cargo build --release -p overdaw-clap` and `nm -D --defined-only` | Exit 0. Exported `clap_entry` confirmed. | Outside packaging check |
| `sh -n scripts/build-overdaw-clap.sh` and PowerShell AST parse of `scripts/*.ps1` | Exit 0 | Outside packaging check |

The first build attempts reused one target directory across branches and produced cross-branch type mismatches in the active checkout. Fresh per-snapshot target directories eliminated those mismatches. The table uses the isolated builds for Clippy and tests.

A temporary public-API probe ran with `cargo run --offline` and exited 0. It reproduced these results:

| Probe | Observed | Expected |
| --- | ---: | ---: |
| Same-tempo move of four audio repeats | 960 ticks, 240-tick cycle | 3,840 ticks, 960-tick cycle |
| Section split exactly on a warp pin | 0.500 s right offset | 0.750 s right offset |
| SMF export of four MIDI repeats | 1 note | 4 notes |
| Insert time halfway through four MIDI repeats | 1 and 0 notes | 2 and 2 notes |
| Zero-fader pre-fader Return routing | Master peak 0.056569, Return stem 0.000000 | Audible Return stem |

## Recommended sequence

1. Protect recorded media and validate recording targets, then put a bound on loop preparation at project open.
2. Repair loop/warp splice semantics and push coherent tempo and freeze changes to the live engine.
3. Preserve the send graph for Return stems, then verify Note FX identities, live panic, sidechain restart, and sample-accurate timing under `assert_no_alloc`.
4. Complete Touch and Mixer Undo handling and the omitted required regressions. Keep hosting isolation and streaming storage separately scoped.

## Not checked

- Windows, physical input/output and hot-unplug, third-party host playback, and actual plug-in installation. The optional `asio`, `jack`, `pipewire`, `realtime`, and `realtime-dbus` configurations were inventoried and were outside the default-feature gate.
- Manual listening, native plug-in window focus, high-DPI interaction, real callback deadline profiling, crash injection during writes, and parser fuzzing. Static evidence and numeric render tests are labeled separately.
- The other agent's private/uncommitted state and original per-batch checkpoints. Findings refer to the committed audited snapshot. Prior-audit wording was re-verified by related issue group, with the remaining edge cases called out above.

## Appendix — metrics

```text
=== OverDAW metrics ===
Root: /tmp/opencode/overdaw-main
Date: 2026-12-08 21:48

--- Git ---
f8258ab Fixup 5: consolidated 4-pass audit fixup (items 1-15, batches 1-5)
3731e26 Fixup 4: post-b0d9887 review pass (17 High/Medium findings)
b0d9887 Fixup 3: polish and regression tests (P2 #1-#5, tests #1-#7)
fe41708 Phase 6: PARAM_MOD host modulators, note FX chain, warp markers + transient slicing
2cfea7c Phase 5: CLAP meter params, device chain with built-in faces, mixer insert rack + GR bars
f121a59 Phase 4: retrospective MIDI capture, scale lock + note transforms, ghost switch, CC ramps, drum step mode
8f5f209 Phase 3: collapsible group folders, vertical take lanes + swipe comping, zebra shading + status hover hints
a325fcd Phase 2: raise ceilings (64 tracks/8 FX), track utility + master mono, 24-bit/dither/LUFS export, clip mute+color
55b0524 Phase 1: group labels/solo dimming, async sample browser with favorites, drop-to-new-track, plugin docs
39402f8 Fixup 2: DSP, PDC and audio/RT hardening (P1-1..P1-7 + deep P2s)
fd76941 Fixup 1: crashes and data loss (P0-1..P0-7, still-open 1-5)
7e6cc0e Add codebase audit report and daw-deep-analysis skill
fa3b41f Batch 6.2: dynamic command palette, Collect All & Save, sample browser, master LUFS
77561d8 Batch 6.1: OverDAW Sampler and factory/user preset system
20b1311 Batch 5.2: touch/latch live automation, expandable sub-lanes, automation follows clips
Status:
(clean)

--- Size & tests per crate ---
daw-core       files=10   LOC=9985    #[test]=87
daw-engine     files=16   LOC=17981   #[test]=136
daw-plugins    files=13   LOC=4422    #[test]=26
daw-ui         files=30   LOC=38067   #[test]=131
overdaw-clap   files=1    LOC=5       #[test]=0

--- Largest files (top 15) ---
  7549  crates/daw-ui/src/timeline.rs
  6786  crates/daw-core/src/model.rs
  5444  crates/daw-engine/src/graph.rs
  4767  crates/daw-ui/src/piano_roll.rs
  3260  crates/daw-engine/src/clap_host.rs
  3256  crates/daw-ui/src/main.rs
  2737  crates/daw-ui/src/theme.rs
  2288  crates/daw-ui/src/mixer.rs
  2281  crates/daw-ui/src/recording.rs
  2047  crates/daw-ui/src/project_files.rs
  1870  crates/daw-engine/src/export.rs
  1532  crates/daw-engine/src/sequencer.rs
  1529  crates/daw-ui/src/device_chain.rs
  1439  crates/daw-ui/src/clap_ui.rs
  1318  crates/daw-ui/src/audio_clip_editor.rs

--- Pattern counts: ALL crates ---
unsafe blocks                10
lock() calls                 6
Mutex/RwLock mentions        7
alloc-shaped calls           1160
unwrap()                     964
expect()                     67
panic/todo/unimplemented     19
TODO/FIXME/XXX/HACK          0

--- Pattern counts: RT crates (daw-engine + daw-plugins) ---
unsafe blocks                10
lock() calls                 6
Mutex/RwLock mentions        7
alloc-shaped calls           196
unwrap()                     413
expect()                     20
panic/todo/unimplemented     4
TODO/FIXME/XXX/HACK          0

--- Lead sites in RT crates (unsafe / lock / panic-todo) ---
crates/daw-plugins/src/framework.rs:273: if let Ok(mut slot) = self.extra.lock() {
crates/daw-plugins/src/framework.rs:280: .lock()
crates/daw-plugins/src/presets.rs:250: panic!(
crates/daw-plugins/src/presets.rs:261: .unwrap_or_else(|| panic!("{}: no param {id} on {}", preset.name, info.name));
crates/daw-engine/src/clap_host.rs:381: let Ok(entry) = (unsafe { PluginEntry::load(&bundle_path) }) else {
crates/daw-engine/src/clap_host.rs:820: let entry = unsafe { PluginEntry::load(&path) }
crates/daw-engine/src/clap_host.rs:3042: unsafe { PluginEntry::load_from_raw(&LONG_LATENCY_ENTRY, c"/virtual/long-latency.clap") }
crates/daw-engine/src/clap_host.rs:3047: unsafe { PluginEntry::load_from_raw(&LATENCY_ENTRY, c"/virtual/latency.clap") }.unwrap()
crates/daw-engine/src/clap_host.rs:3052: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:3054: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:3221: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:3223: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:3315: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:3317: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates/daw-engine/src/clap_host.rs:3389: .unwrap_or_else(|| panic!("{id} missing"))
crates/daw-engine/src/graph.rs:3093: panic!("expected retired tempo map");
crates/daw-engine/src/midi_in.rs:126: .or_else(|| self.handoff.lock().ok().and_then(|mut g| g.take()));
crates/daw-engine/src/midi_in.rs:130: .or_else(|| self.record_handoff.lock().ok().and_then(|mut g| g.take()));
crates/daw-engine/src/midi_in.rs:282: self.producer = handoff.lock().ok().and_then(|mut g| g.take());
crates/daw-engine/src/midi_in.rs:283: self.record_producer = record_handoff.lock().ok().and_then(|mut g| g.take());

--- TODO/FIXME sites (all crates, case-sensitive) ---

```
