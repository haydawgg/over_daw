# Codex Review — OverDAW

Canonical, cumulative audit log for ChatGPT and Codex reviews of this repository.

## Review policy

- Whenever a ChatGPT model or Codex performs an audit, code review, reliability review, or regression review of OverDAW, read this file and append the results here, even if no issues are found.
- Record the date, reviewer/model (if known), branch, exact reviewed commit SHA, scope, verification performed, limitations, findings, and prioritized next steps.
- Use stable finding IDs; reference previous IDs when rechecking a finding. Distinguish confirmed static defects, runtime reproductions, known limitations, and hypotheses. Do not call a finding fixed without evidence.
- Keep historical entries intact. Append new entries at the bottom; report status changes and corrections in the new entry. Do not overwrite earlier findings or silently delete them.
- Commit the updated file to the reviewed repository after the audit (on the requested branch, or main when no branch is specified). If write access is unavailable, provide an append-ready entry and explicitly report the blocker.
- Review-only commits do not require another audit solely because this log changed. No source-code changes are implied by logging a review.
- Before pushing, re-read the current file and preserve any entries added by other reviewers. When reviewing old findings, inspect current source, not stale AI context packs.

Severity: P0 = critical crash, corruption, or fundamental functionality failure; P1 = major reliability or correctness issue; P2 = improvement or lower-priority issue. Severity is provisional until verified.

---

## 2026-12-11 — ChatGPT (GPT-6.2): Reliability pass 5 and subsequent fixes

**Branch:** main  
**Reviewed HEAD:** [1fd465d0c4a58ccf78c279d4aafecf976374cea5](https://github.com/haydawgg/over_daw/commit/1fd465d0c4a58ccf78c279d4aafecf976374cea5)  
**Baseline:** 587a62c (reliability pass 4)  
**Scope:** 13 subsequent commits, selected diffs and current source, recording/streaming/isolation/PDC, five audio/editing/I/O/host/transcription fix batches, and AI context packs.  
**Verification:** [CI run #80](https://github.com/haydawgg/over_daw/actions/runs/48903345946) reported success. Pass-5 remediation report records 862 passed and 2 ignored tests at that phase, not an independently counted HEAD total. Static source review only; no independent compilation, hardware audio tests, or runtime reproduction.

### Changes reviewed

| Commit | Summary |
|---|---|
| da0c42d | Safe-mode save/load, decode silence, external commit sync, finalization timeout |
| a53a73d | Durable recording transaction manifest and ordered publication |
| 969ef1d | Writer-owned streaming takes, RIFF part rolling, splice publication |
| 11a05c5 | Memory-mapped clip playback and cache eviction |
| 4fcd85b | Per-insert sidechain PDC and stale tap retiming |
| 7d75b27 | Opt-in child-process CLAP audio hosting |
| e765dae | Solo isolation, sustain, note FX, chase order, gate and EQ |
| 681b6b2 | Trim IDs, warp pins, tempo following, sanitize order and stretch |
| caa06f5 | SoundFont paths, relative sample references, rack budget and weak cache |
| 37c44b8 | PDC cap parity, device config, sample rate, export teardown and sinc |
| 5464189 | Transcription phase/contours, hashes, drum stitching and WAV source |
| cdc3a8d | Cargo.lock dependency sync |
| 1fd465d | AI Studio context packs |

### Findings (open at reviewed HEAD)

| ID | Severity | Finding and evidence | Acceptance criteria |
|---|---|---|---|
| CR-001 | P0 | Mapped PCM ownership race: deterministic temporary paths can be independently opened, truncated and deleted by separate decoder/mapping owners. [audio_file.rs L116–338](https://github.com/haydawgg/over_daw/blob/1fd465d0c4a58ccf78c279d4aafecf976374cea5/crates/daw-engine/src/audio_file.rs#L116-L338). Static risk of corrupt playback, mapping fault, or temp-file leakage; not reproduced. | Unique staging, atomic publication, shared ownership and no truncation of mapped files; concurrent same-source and cross-process tests; Windows cleanup coverage. |
| CR-002 | P0 | Isolation retains in-process plugin initialization/GUI/state and falls back to in-process on child failure. [clap_sync.rs L620–670](https://github.com/haydawgg/over_daw/blob/1fd465d0c4a58ccf78c279d4aafecf976374cea5/crates/daw-ui/src/clap_sync.rs#L620-L670). Known incomplete isolation, not full crash protection. | Fail closed for isolated plugins; move untrusted initialization and state into supervised child; explicitly distinguish any remaining GUI risk. |
| CR-003 | P1 | Child INIT uses blocking pipe reads without deadline; mounting caller may hang. [child_host.rs L369–488](https://github.com/haydawgg/over_daw/blob/1fd465d0c4a58ccf78c279d4aafecf976374cea5/crates/daw-engine/src/child_host.rs#L369-L488). | Supervised off-UI initialization with deadline, kill/reap, visible error and hang test. |
| CR-004 | P1 | Audio child state may diverge from shadow instance used for project snapshots. [clap_sync.rs L755–802](https://github.com/haydawgg/over_daw/blob/1fd465d0c4a58ccf78c279d4aafecf976374cea5/crates/daw-ui/src/clap_sync.rs#L755-L802), child_host.rs L179–196. | Child-authoritative state, parameter/preset/GUI synchronization, save/reopen and export/freeze parity tests; bounded failure handling. |
| CR-005 | P0 | Standard stereo port handling in process_isolated reads left twice; writes child right into channel zero, leaving channel one silent. [clap_host.rs L2247–2312](https://github.com/haydawgg/over_daw/blob/1fd465d0c4a58ccf78c279d4aafecf976374cea5/crates/daw-engine/src/clap_host.rs#L2247-L2312). Static defect for conventional two-channel planar ports. | Separate L/R impulses, stereo asymmetry, split mono and mono port tests, direct-vs-isolated render parity. |
| CR-006 | P0 | process_isolated requires an audio input port, so inputless instruments return false and produce silence. Same code as CR-005. | Provide preallocated silent input for instruments without audio inputs; test note-on/off on synth and sampler. |
| CR-007 | P1 | Isolation integration test returns success on any child startup error. [clap_host.rs L4476–4510](https://github.com/haydawgg/over_daw/blob/1fd465d0c4a58ccf78c279d4aafecf976374cea5/crates/daw-engine/src/clap_host.rs#L4476-L4510). CI success therefore does not prove isolation ran. | Build/locate child explicitly; fail on initialization error in required integration gate; crash/hang survival and stereo/instrument tests on supported platforms. |
| CR-008 | P1 | AI Studio source packs and orientation are frozen at 587a62c despite 12 intervening code commits. Their claims about full-take RAM and in-process-only isolation are outdated. | Regenerate from current source; update orientation and manifest; automated freshness check or separate generated artifacts. |

### Remaining work and validation

- Forward transport/tempo and dynamic latency to isolated plugins; verify bypass/reset, state round-trip and real-time behavior.
- Measure mapped playback cold-cache page faults, seek behavior and audio underruns on actual hardware; memory mapping alone does not guarantee real-time-safe disk streaming.
- Test recording manifest recovery with forced process termination at each publication boundary, disk-full behavior, long takes and multi-part RIFF publication.
- Finish compiled RoutingPlan execution, bounded-memory streaming export and worker IPC.
- Validate transcription on real licensed recordings; synthetic metrics are not real-world accuracy.
- Preserve existing golden fixtures unless an intentional audible change is documented.

### Assessment

Provisional engineering grade: B+ (85/100), subjective rather than a measured release score. Recording durability and safe-mode project handling are meaningful improvements; the opt-in isolation path and mapped-file ownership need stabilization before expanding major features. Prioritize CR-005, CR-006, CR-001 and CR-002, then the integration gate (CR-007), initialization and state correctness (CR-003/004). No fixes were applied during this review.

---

## 2026-12-11 20:53 ET — ChatGPT (GPT-6.2): continued recording and isolation audit

**Branch:** main  
**Reviewed HEAD:** 4cad0ffbea84d533b9a1f3cb5637609dff8c51a9  
**Baseline:** 1fd465d; intervening commits 3ffe9c8 and 4cad0ff only add audit documentation. No application source changes since the previous review; CR-001–008 remain open, with no evidence of remediation.  
**Scope:** recording publication, journal liveness and recovery, recovery snapshot ordering, decode memory limits, child lifecycle and event handling.  
**Verification:** targeted static inspection of current source, not an independent build or runtime reproduction. The prior CI result is not proof of the newly examined failure paths.

### New findings

| ID | Severity | Finding and evidence | Acceptance criteria |
|---|---|---|---|
| CR-009 | P0 | Recording publication reloads the entire WAV through read_parked_take and recording_to_decoded, defeating bounded-memory capture. [recording.rs L3062–3096](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording.rs#L3062-L3096), [L3260–3284](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording.rs#L3260-L3284). At 48 kHz stereo float, 1 hour is 1.38 GB of raw PCM before copies. | Publish into mapped/streamed playback without full-take allocation; measure peak RSS on long takes, including retry. |
| CR-010 | P1 | Rolling journal parts are merged into a single conventional RIFF WAV by hound::WavWriter. [recording.rs L3101–3200](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording.rs#L3101-L3200). The final asset still encounters the ~4 GiB RIFF limit (about 3 h 6 min at 48 kHz stereo float). | RF64 or logical multipart media, explicit limits if unsupported, tests over size boundary and offset application. |
| CR-011 | P0 | journal_path_for_manifest uses with_extension("wav") on take.manifest.json, yielding take.manifest.wav instead of take.wav. [recording_journal.rs L184–192](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording_journal.rs#L184-L192). Recovery checks the wrong journal/lease. | Correct reversible mapping; live manifest recovery test with real original lease. |
| CR-012 | P0 | write_recovery_now returns no success result; recovery_snapshot_exists checks only path existence. A previous snapshot can survive a failed or skipped new write, causing recording cleanup before current placement is durable. [project_files.rs L765–865](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/project_files.rs#L765-L865); [recording.rs L1968–1981](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording.rs#L1968-L1981). | Return durable acknowledged project generation; inject failed write with existing snapshot and verify journal/manifest retained. |
| CR-013 | P0 | Initial journal owns a lease; rolled parts have no corresponding lease, while recovery enumerates and locks each WAV independently. [recording_journal.rs L437–474](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording_journal.rs#L437-L474), [L983–1024](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording_journal.rs#L983-L1024). A second instance can attempt to recover a live part. | One canonical transaction lease across all parts; recovery groups parts; two-process rollover and crash recovery tests. |
| CR-014 | P0 | Recovery unconditionally moves published media to Recovered Takes when manifest exists, even if project/recovery snapshot already references it (crash between snapshot completion and manifest cleanup). It does not reconcile persisted references and only transiently acquires the lease in the condition. [recording_journal.rs L937–982](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording_journal.rs#L937-L982). The published WAV may disappear from a valid project. | Idempotent transaction protocol; keep published referenced asset in place, hold lease through reconciliation, preserve sidecar on error, test kill at each boundary including after snapshot commit. |
| CR-015 | P1 | Pending recording PCM grows without a hard limit when journal queue is full, dead or absent; append_interleaved keeps extending samples, append_pending stops draining when backpressured. [recording.rs L176–238](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording.rs#L176-L238), [recording_journal.rs L540–568](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-ui/src/recording_journal.rs#L540-L568). | Hard pending byte budget; stop/park with explicit error before exhausting RAM; stalled disk and disconnected writer tests. |
| CR-016 | P1 | Mapped decode selection depends entirely on declared frame count; unknown/underestimated length remains heap-backed and hits the old 512 MiB limit. [audio_file.rs L300–350](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-engine/src/audio_file.rs#L300-L350), [L390–445](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-engine/src/audio_file.rs#L390-L445). | Dynamically spill heap sink to unique mapped staging at threshold; unknown-length/underestimated stream tests. |
| CR-017 | P1 | Isolated reset/bypass still operate on shadow processor; bypass path returns without draining iso_events or advancing child transport, reset clears only input_events and shadow held notes. [clap_host.rs L2314–2398](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-engine/src/clap_host.rs#L2314-L2398). Risk of stale events/audio, missed automation and stuck notes on re-enable or seek. | Explicit child reset/bypass protocol, clear/reprime queued audio/events, test bypass automation, seek and note release parity. |
| CR-018 | P1 | Child event decoding passes None for note identity in note-on/off. [child_host.rs L492–518](https://github.com/haydawgg/over_daw/blob/4cad0ffbea84d533b9a1f3cb5637609dff8c51a9/crates/daw-engine/src/child_host.rs#L492-L518). Overlapping same-pitch CLAP voices cannot retain distinct IDs across isolation. | Carry full note IDs and preserve release targeting; overlapping-note direct/isolated parity test. |

### Next steps

Prioritize recording data integrity (CR-011–014) and mapped ownership (CR-001), then fundamental isolated audio correctness (CR-005/006) and fail-closed supervised isolation (CR-002/003/007). Fix bounded-memory finalization/capture (CR-009/015), then large-file support (CR-010/016) and child event/lifecycle fidelity (CR-004/017/018). Do not treat pass 5 as production-ready based solely on CI. The eight previous findings remain open; this pass adds ten, for 18 tracked findings. No application source was changed. Severity and impacts are static assessments; failure injection and actual audio/OS testing are still required.

---

## 2026-12-11 — ChatGPT (GPT-6.2): MIDI, project media, export, freeze/bounce audit

**Branch:** main  
**Reviewed HEAD:** b8c16d210158319c78960175efc6006381414a17  
**Baseline:** 4cad0ff; intervening b8c16d2 is audit-only. CR-001–018 remain open with no source remediation.  
**Scope:** targeted current-source inspection of MIDI SMF import/export, hardware MIDI worker and queue, project media collection, export render/preflight, edit funnel, track-render jobs and routing dependencies. No independent build, runtime reproduction or exhaustive routing/piano-roll audit.  
**Verification:** static code evidence; earlier green CI does not establish the behavior of these newly identified cases.

| ID | Severity | Finding and evidence | Acceptance criteria |
|---|---|---|---|
| CR-019 | P1 | Multi-channel SMF tracks split only for Format 0; Format 1 tracks with multiple channels merge notes and channel-specific CC/bend data. [midi.rs L198-L279](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-core/src/midi.rs#L198-L279). Source channel assignments also not represented in ImportedMidiTrack in this path. | Preserve independent channel content for all supported formats and source channel assignments where appropriate; multichannel format-1 regression. |
| CR-020 | P1 | Oversize MIDI delta times are clamped, silently shortening gaps in tempo and track events. [midi.rs L324-L337](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-core/src/midi.rs#L324-L337), [midi.rs L449-L484](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-core/src/midi.rs#L449-L484). Edge case for very long/sparse timelines. | Encode legal intermediate delta events or reject with descriptive error; exact tick round-trip at boundary. |
| CR-021 | P1 | MIDI worker disconnect drops connection without explicit release/sustain reset; shutdown exits and consumer replacement discards pending events. [midi_out.rs L108-L193](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-engine/src/midi_out.rs#L108-L193). Hardware may retain sounding notes. | Explicit per-port note/pedal cleanup before disconnect/replacement/shutdown; deterministic mock output tests, including slot reuse. |
| CR-022 | P1 | Collect All skips absent sources silently and can report success when other sources copy. [project_files.rs L570-L656](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-ui/src/project_files.rs#L570-L656), [project_files.rs L2275-L2330](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-ui/src/project_files.rs#L2275-L2330). | Report every absent source; distinguish complete vs partial collection and preserve unresolved references. |
| CR-023 | P1 | Collect All checks destination existence then calls std::fs::copy directly. [project_files.rs L2275-L2330](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-ui/src/project_files.rs#L2275-L2330). Interrupted copy can leave incomplete file; concurrent collection may overwrite a late-arriving file. | Atomic staged no-clobber publication, failure cleanup, explicit partial-result reporting and race/fault tests. |
| CR-024 | P1 | Normalized export stores all rendered samples in collected Vec before normalization and writing. [export.rs L1230-L1362](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-engine/src/export.rs#L1230-L1362). A long otherwise legal PCM export can exhaust RAM; 1 h stereo float working buffer is 1.38 GB at 48 kHz. | Spool one deterministic render to disk with bounded blocks and streaming peak/LUFS analysis; second pass writes normalized output; compare normalized output and peak RSS. |
| CR-025 | P0 | Offline export/freeze creates engine directly without validate_loop_budgets preflight, bypassing UI safe mode; compile_sequence caps events silently and occurrence expansion constructs large vectors before the cap. [export.rs L1007-L1048](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-engine/src/export.rs#L1007-L1048), [graph.rs L2871-L2895](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-engine/src/graph.rs#L2871-L2895), [model.rs L413-L478](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-core/src/model.rs#L413-L478), [model.rs L7470-L7535](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-core/src/model.rs#L7470-L7535). Can produce successful but incomplete renders or exhaust memory on oversized projects. MIDI export also directly materializes capped loop occurrences. | Shared render/export preflight at entry points, explicit error before destination commit, bounded/lazy occurrence expansion; over-budget audio/MIDI export and freeze tests. |
| CR-026 | P1 | Hardware MIDI output ring push failure ignored for all event types, including note-off and pedal-up. [graph.rs L1490-L1520](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-engine/src/graph.rs#L1490-L1520). Queue saturation may leave external notes held with no diagnostic. | Reserve release capacity or deterministic panic/resync on overflow; counters and visible diagnostic; saturate queue in test. |
| CR-027 | P1 | Freeze/bounce ignores snapshot_all_clap_states_into_project failures unlike normal save/export, risking rendering with stale plugin parameters. [track_render.rs L112-L140](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-ui/src/track_render.rs#L112-L140), [project_files.rs L2149-L2164](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-ui/src/project_files.rs#L2149-L2164). | Abort render launch on failed snapshot, preserve track unchanged, show failure; failing state-save test. |
| CR-028 | P1 | Bounce bakes fader/pan and converts original pre-fader sends to post-fader on new track, changing send signal when original fader is non-unity or automated. [track_render.rs L238-L279](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-ui/src/track_render.rs#L238-L279), [export.rs L501-L515](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-engine/src/export.rs#L501-L515). A zero-fader source with audible pre-fader return is a clear regression scenario. | Preserve original send signal or refuse/warn for unsupported bounce topology; compare pre/post bounce master and returns at zero/non-unity fader and with automation. |
| CR-029 | P1 | Freeze/bounce staleness validation checks only tracks in original dependency closure; newly added or newly audible feeder/sidechain dependency can enter closure while worker renders, without modifying an original member (e.g. another track changes output/send to a tapped bus). [track_render.rs L142-L180](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-ui/src/track_render.rs#L142-L180), [track_render.rs L305-L313](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-ui/src/track_render.rs#L305-L313), [export.rs L457-L497](https://github.com/haydawgg/over_daw/blob/b8c16d210158319c78960175efc6006381414a17/crates/daw-engine/src/export.rs#L457-L497). Reachability depends on allowed tapped track and routing configuration; treat as candidate pending integration repro. | Recompute dependency closure at completion, compare IDs and snapshots; test newly audible dependencies and changed routing, including allowed track types. |

### Remediation order for this pass

1. CR-025: enforce playback-budget safety across export, freeze/bounce and MIDI export; never report a truncated render as successful.
2. CR-021/026: hardware MIDI release and queue saturation.
3. CR-022/023: portable, atomic project media collection.
4. CR-024: bounded-memory normalized export.
5. CR-027/028/029: freeze/bounce state and audio parity, validate the candidate dependency scenario.
6. CR-019/020: Standard MIDI File fidelity.

No source changes. The 18 earlier findings plus 11 new items yield 29 tracked findings (28 static findings/known limitations and one candidate in this pass; none independently runtime-reproduced). RoutingPlan compiler and edit funnel were inspected selectively; no separate confirmed routing or undo defect claimed here. Recording data integrity remains the leading overall remediation priority.

---

## 2026-12-11 — ChatGPT (GPT-6.2): arrangement, piano roll and automation audit

**Branch:** main  
**Reviewed HEAD:** eddee3f7fac7cc1f682a59c4b87321edec87cbc3  
**Baseline:** b8c16d2; eddee3f is an audit-only commit. No source remediation since the prior audit; CR-001–029 remain tracked (CR-029 remains a candidate).  
**Scope:** targeted static inspection of automation writes, lane transfer, clip clipboard and piano-roll pattern editing, and undo interaction. No independent build, UI exercise or rendered-audio reproduction.

| ID | Severity | Finding and evidence | Acceptance criteria |
|---|---|---|---|
| CR-030 | P1 | Touch writes a point at the gesture start without preserving the original envelope just before it when an enabled lane already has points. Return processing inserts a pre-start anchor only for empty lanes. [auto_write.rs L103-L129](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/auto_write.rs#L103-L129), [auto_write.rs L202-L285](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/auto_write.rs#L202-L285), [model.rs L2208-L2224](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-core/src/model.rs#L2208-L2224). Example: a constant 0.8 lane with points at ticks 0 and 1920; touch 0.2 at tick 960 changes interpolation before tick 960. | Preserve original evaluated envelope outside touched range, including curved segments, with appropriate boundary splitting/anchors; test start/end and curved lane before/after playback. |
| CR-031 | P1 | New/disabled lane in Latch has no pre-write anchor; automation evaluator extends first value backward to tick zero. [auto_write.rs L62-L139](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/auto_write.rs#L62-L139), [auto_write.rs L202-L285](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/auto_write.rs#L202-L285), [model.rs L2208-L2224](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-core/src/model.rs#L2208-L2224). | Capture original control value at session start and preserve pre-write playback for volume/pan/send/parameters in both modes; test first write at a nonzero tick. |
| CR-032 | P1 | Clip automation transfer preflights parameter lanes but drains send points unconditionally. Destination insertion rejects sends that create routing cycles or exceed capacity, discarding extracted points. [model.rs L4320-L4415](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-core/src/model.rs#L4320-L4415), [model.rs L4517-L4717](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-core/src/model.rs#L4517-L4717). | Stage and validate all lane transfers, preserve rejected source points, report rejected targets; test destination downstream of return and capacity exhaustion. |
| CR-033 | P1 | Piano roll uses arranged clip length as edit/display bound, but compiled loop playback ignores all notes starting beyond the first loop cycle. [piano_roll.rs L2399-L2422](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/piano_roll.rs#L2399-L2422), [piano_roll.rs L2678-L2712](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/piano_roll.rs#L2678-L2712), [piano_roll.rs L3488-L3518](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/piano_roll.rs#L3488-L3518), [model.rs L413-L450](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-core/src/model.rs#L413-L450). In a one-bar pattern stretched to four bars, editing/duplicating a note in bar 2 can appear successful but never sound. Controller edits and paste share the need for cycle-aware behavior. | Clearly expose pattern length vs arranged span; restrict or map edits to cycle, or offer explicit unroll; test note and CC insert, drag, quantize and paste into repeated regions, playback and MIDI export parity. |
| CR-034 | P1 | Multi-track paste clamps out-of-range target rows to the last track and independently snaps unavailable rows to nearest clip-capable track. [clipboard.rs L239-L288](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/clipboard.rs#L239-L288). Several source rows can collapse onto one destination, mixing different instruments and breaking arrangement shape without warning. | Preflight an injective row mapping; create missing tracks with consent or reject/preview the entire paste when layout cannot fit; test pasting at bottom and across group/return/frozen rows. |
| CR-035 | P2 | Clipboard track_offset is deserialized as usize without bound validation; paste computes top + entry.track_offset with unchecked addition. [clipboard.rs L20-L33](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/clipboard.rs#L20-L33), [clipboard.rs L52-L105](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/clipboard.rs#L52-L105), [clipboard.rs L239-L259](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/clipboard.rs#L239-L259). Malformed tagged clipboard can panic with overflow checks or wrap in release. Related extreme tick values also need validation. | Bound clipboard bytes/counts/offsets before allocation or mutation; checked arithmetic; malformed payload regression tests, no panic or silent wrap. |
| CR-036 | P1 | Live write handles backwards playhead by setting start_tick to the current tick and using min(last_write_tick,tick) as from. [auto_write.rs L103-L129](https://github.com/haydawgg/over_daw/blob/eddee3f7fac7cc1f682a59c4b87321edec87cbc3/crates/daw-ui/src/auto_write.rs#L103-L129). At loop wrap this writes only current point and leaves original automation between last pre-wrap point and loop end, and between loop start and first post-wrap point; a forward seek is treated as continuous write, deleting intervening points. | Explicitly distinguish loop wrap/seek from normal transport advancement; split written spans at loop boundaries and end/restart on seek; tests with pre-existing points near both boundaries and forward/backward seek. |

### Next steps

Prioritize CR-033 (visible but inaudible loop edits), CR-032 (automation data loss), and CR-030/031/036 (automation fidelity), then CR-034 and CR-035. Preserve historic findings and avoid changing the model format unnecessarily. Verify the automation undo history for edits interleaved with a long Latch session; full-project pre-gesture snapshot suggests a possible conflict, but no additional finding is claimed until UI reachability is established.

Seven new tracked findings: six P1, one P2. Cumulative 36 (10 P0, 25 P1, 1 P2, including earlier candidate CR-029). No source code changed. These are static findings and proposed acceptance tests, not runtime test results.
