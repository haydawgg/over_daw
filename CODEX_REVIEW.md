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
