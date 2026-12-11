# OverDAW Deep Analysis — 2026-12-11

- **Mode / scope:** `full` — what to improve next, across `daw-core`, `daw-engine`, `daw-plugins`, `daw-ui`, `overdaw-clap`, plus the open plan items in `audit/IMPLEMENTATION_STATUS.md`. Checklists 1–9 were walked; the deep pass concentrated on recording crash-safety (just landed), nested-bus latency, freeze/bounce tails, and the still-open audit item. UI polish and a line-by-line DSP kernel listen were not repeated.
- **Tree:** `1147fcb` “feat(recording): crash-safe take journal (Plan 7.1, step 1)”. `git status` clean.
- **Commands run:** `.opencode/skills/daw-deep-analysis/scripts/metrics.ps1` (exit 0). `cargo fmt`, `cargo clippy`, and `cargo test` were **not** re-run this session. A prior session on this same commit reported those three at exit 0; that result is not claimed here.
- **Metrics:** script output is appended.

## Executive summary

The tree is in good shape for a DAW that just landed plug-in probing, spread mounts, and a recording journal: no new audio-callback lock or panic turned up in the real-time lead list, and the previous open P0s stay fixed. The next work is not a new feature.

1. **The crash-safe journal does not survive the crash it was written for.** A take that dies before the first 2 s header patch is deleted on recovery, and a relaunch inside 30 s never mentions the file.
2. **Nested buses with plug-in latency are aligned to one stage, not to the path.** `Track → send → Return → Group(latent)` is delayed twice; nested latent groups are delayed once and arrive late. `output_latency_frames()` reports one stage either way.
3. **Freeze and bounce still cut plug-in tails at 1.5 s.** Export can extend for tails; track render cannot.

Do the journal recovery holes first. They are small, they are on the commit that just landed, and a short punch-in is a normal take. Streaming the take to disk (7.1 step 2) comes right after, so an hour-long record stops living entirely in RAM. Plan 5.1 is the next structural batch, because the latency bug is real and a local special-case in `align_sends` will miss the nested-group case. Leave out-of-process plug-in hosting and the `DawApp` split until those two are in.

## Findings

### P1 — Crash recovery drops an unpatched journal and hides a fresh one

- **Where:** `crates/daw-ui/src/recording_journal.rs:18` (`HEADER_INTERVAL` = 2 s), `:107-110` (header rewrite only after that interval), `:186-200` (files younger than 30 s are skipped; a WAV whose header duration is 0 is deleted). Startup calls this once from `crates/daw-ui/src/main.rs:173` via `recover_journaled_takes` (`recording.rs:1446-1468`).
- **Confidence:** Verified (source). The unit test `header_is_valid_mid_recording_so_a_crash_keeps_audio` sleeps past the 2 s interval and then `mem::forget`s the journal, so the writer thread is still alive and the header has already been patched. It does not simulate process death inside the first interval, and it never calls `recover_orphans` on a 0-frame file.
- **Reachable path:** Record, and kill the process (or lose power) before the writer has flushed a header that includes samples. hound 3.5.1 `WavWriter::create` writes through a `BufWriter` and only `flush()` rewrites the data-chunk size (`hound` `write.rs` `flush`, used at `recording_journal.rs:88` and `:108`). Until that flush, `WavReader::duration()` is 0 even after the buffer has spilled sample bytes to disk. Reopen immediately: `ACTIVE_GRACE` (30 s) treats the file as another live OverDAW and skips it, so the status line never appears. Reopen after 30 s: duration is 0, and `recover_orphans` deletes the file.
- **Impact:** A punch-in shorter than 2 s, or a crash in the first 2 s of any take, is removed on the recovery pass that was supposed to keep it. A longer take that already patched once is kept on disk, but the relaunch right after the crash — the one the user actually does — stays silent. The samples also still live in `AudioTake.samples` (`recording.rs:136`); the journal is a mirror, and a killed process does not run `Drop` to finalize it.
- **Fix direction:** Patch the header on every append (the UI drain is already the cadence; one seek per drain). In `recover_orphans`, if the file is longer than a 0-frame header, set the data-chunk size from the byte length (stereo f32, 8 bytes/frame) and keep the file. Decide “another instance is recording” from the pid in the filename (`recording_journal.rs:76-80`) being alive, and recover a dead pid immediately. Add a test that writes samples, drops the writer without `finalize`, reopens, and asserts `recover_orphans` returns a readable WAV with those frames. A second test passes `now` equal to the file mtime and asserts the dead-pid file is still moved.

### P1 — Stage latency double-delays a return into a latent group, and under-delays nested groups

- **Where:** `crates/daw-engine/src/graph.rs:636-654` (`uncapped_latencies` is the max chain per stage, not the sum along a path), `:2112-2117` and `:2212-2218` (every instrument send is delayed by the whole `group_latency` whenever any group is latent), `:2249-2255` and `:2289-2303` (a bus-bound node is summed into its target with no path delay; master alignment is `group_latency + return_latency` for a top-level track and `return_latency` for a group). `output_latency_frames` adds the three stage maxima (`:2702-2704`, `total_latency` at `:657-660`).
- **Confidence:** Likely — traced, not rendered. `nested_returns_and_return_into_group_render` (`:7628-7658`) asserts the nested path is audible. It uses the demo project, whose plug-ins report 0 latency, so it cannot see this.
- **Reachable path:** Put a latent plug-in on a group (lookahead limiter, linear-phase EQ) and route a return into that group: track send → return → group. Or nest two groups that each report latency and route a track through both.
- **Impact:** Sample numbers at 48 kHz, instrument latency 0, return latency 0, one group plug-in at 1000 samples (20.83 ms):
  - Dry track to master is delayed by `align_delay = 1000` and arrives at sample 1000. Reported latency is 1000.
  - Send → return → that group: `align_sends` delays the send by 1000 before the return, then the group plug-in adds another 1000. The wet path arrives at sample 2000. The return is a 21 ms slap behind the dry track, and PDC tells the rest of the session the mix is aligned to 1000.
  - Two nested groups of 1000 each: `group_latency` is `max = 1000`, not 2000. The inner plug-in adds 1000 and the outer plug-in adds another 1000, so the path arrives at 2000 while a sibling track was delayed only to 1000. The nested bus is late by 21 ms, and the reported latency is still 1000.
  - Flat projects and zero-latency buses stay where the existing tests put them. Goldens skip `output_latency_frames`.
- **Fix direction:** This is Plan 5.1 (`audit/DESIGN-routing-plan.md`), not a tweak to `align_sends`. A special case for “return whose output is a group” leaves the nested-group case late. Phase 1 only: compile the plan off the audio thread and null-diff it against the current walk on the golden corpus before any live switch. Prove the two examples above with a latent test plug-in: the return→group path and the dry path peak on the same sample, and two nested 1000-sample groups report `output_latency_frames() == 2000` with the nested path and a parallel track peaking together.

### P2 — Freeze and bounce still cut tails at 1.5 s

- **Where:** `crates/daw-ui/src/track_render.rs:119-125` builds `ExportConfig` with `..ExportConfig::default()`. The default is `tail_secs: 1.5` and `auto_plugin_tail: false` (`crates/daw-engine/src/export.rs:252-264`). The clip length is that render’s duration (`track_render.rs:203-207`).
- **Confidence:** Verified (source). The 2026-12-09 probe already showed an 8 s song with a 100 %-wet delay writing 9.5 s on this config and 10.625 s with `auto_plugin_tail: true`. The call site has not changed.
- **Reachable path:** Freeze or Bounce a track whose insert is a delay, reverb, or any CLAP with a tail longer than 1.5 s. The export dialog’s tail option does not apply to this path.
- **Impact:** The frozen clip ends while the live track would still be ringing. The missing tail is what gets committed.
- **Fix direction:** Set `auto_plugin_tail: true` on the track-render config (the 30 s cap in `MAX_AUTO_TAIL_SECS` already bounds it). Add a freeze test whose delay tail is past 1.5 s and assert the frozen clip’s duration covers a sample that is still above the noise floor.

### P2 — A long take is still one `Vec` in RAM, and a journal failure is silent

- **Where:** `crates/daw-ui/src/recording.rs:136` (`AudioTake.samples`), `:169-174` (the journal copies newly appended samples), `:178-185` (`start_journal` returns `None` with no status when the data dir or the file cannot be created). Disk-full stops the writer and keeps going (`recording_journal.rs:101-106`). Parked takes still hold the buffer (`recording.rs:218-231`).
- **Confidence:** Verified (source).
- **Reachable path:** Record one stereo track at 48 kHz for an hour, or fill the disk during a take, or run with `LOCALAPPDATA` unset so `data_dir()` is `None` (`app_settings.rs:9-19`).
- **Impact:** One hour, stereo, f32 is about 1.4 GB resident per recorded track, plus a second copy queued to the journal thread (`recording_journal.rs:140` allocates the unsent slice). A crash after the journal has stopped still loses everything since the last successful patch, and the UI never said the journal stopped. This is the remainder of Plan 7.1; step 1 did not change the commit path.
- **Fix direction:** After the P1 recovery holes, make the writer thread the take (Plan 7.1 step 2 in `audit/DESIGN-streaming-io.md`): temp WAV next to the destination, peaks only in the UI, parked takes are paths. Surface a status when `start_journal` fails or the writer drops on I/O error. Prove it with the design’s kill test (drop the writer, reopen, read every patched frame) and a disk-full injection that ends the take and tells the user.

### P1 — Third-party CLAP plug-ins still process in-process (mitigated, deferred)

- **Where:** Live `process()` is still in `crates/daw-engine/src/clap_host.rs` on the audio callback. First mount of a third-party bundle is now gated in `crates/daw-ui/src/clap_sync.rs:551-574` through `plugin_probe` / `plugin_worker::probe`.
- **Confidence:** Verified (source). Same deferral as `audit/AUDIT_FINDINGS.md`, with Plan 7.4 phase A now landed (`cf6cf96`).
- **Reachable path:** A bundle that passes the probe (load, activate, one silent block, one note, state round-trip) and then crashes on later state, automation, or GUI. “Mount anyway” skips the block.
- **Impact:** That crash still takes down the process. Built-ins are not probed and are not the risk. Phase A covers the common first-load failure; it is not isolation.
- **Fix direction:** Leave Plan 7.4 phase B (`audit/DESIGN-plugin-isolation.md`) until the journal and the routing plan have landed. The probe cache and the “Mount anyway” path are the right interim.

### P3 — Smaller residuals (still true)

- **Failed `start_processing` keeps its latency.** `clap_host.rs:1766-1771` `latency()` ignores `start_failed`; `:2252-2256` latches the failure and the effect then passes dry audio. Other tracks stay delayed by a plug-in that is no longer processing. Clear latency to 0 when `start_failed` is set, and surface it on the device card.
- **`AtomicFile::commit` does not sync the parent directory** (`crates/daw-core/src/file_io.rs:70-77`). The staged file is `sync_all`’d, then renamed. A power loss in the gap after “Saved” can still lose the directory entry on some filesystems.
- **Installer replaces a plug-in by deleting it first** (`scripts/install-free-clap-plugins.ps1:115-116`). A failed copy leaves no working install. Stage to a sibling, then swap.
- **Shift on a stepped slider still moves a full step** (`crates/daw-ui/src/theme.rs:2167-2185`). `unit` becomes 0.2, then `steps.signum() * step` throws the magnitude away.
- **Meter parameter id is still `METER_PARAM_ID` (`0xFFFF_0001`)** in `crates/daw-plugins/src/framework.rs:39`. Plan 6.2 (`com.overdaw.meter/1`, read the old id for one version) is unfinished and is not user-visible until another host consumes the bundle.

Stem-set commit is no longer the partial-replace bug from 2026-12-09. `commit_staged_stems` (`crates/daw-ui/src/plugin_worker.rs:555-619`) moves destinations to `.bak`, then restores them on failure.

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Healthy | CPAL callback still renders through `AudioEngine`; metrics’ `.lock()` / `panic!` hits are MIDI connect, audio-to-MIDI workers, plugin state, and tests. Analyzer publish is atomics (`command.rs:975-991`). |
| Timing & tempo | At risk | Tick/sample math was not re-audited. Nested-bus PDC (above) shifts audio by whole plug-in latencies on paths 5.4 allows. |
| CLAP & built-in plugins / PDC | At risk | Flat PDC and phase-A probing are in place. Stage-max compensation is wrong once a latent plug-in sits on a nested bus. In-process `process()` remains. |
| Recording, export & file safety | At risk | Journal exists and a patched header is a real WAV. Recovery deletes the unpatched case and ignores a file younger than 30 s. Takes are still RAM-resident. Export streaming for normalize/FLAC is still the full-buffer path (`export.rs` `collected: Vec<f32>`). |
| Persistence & formats | Healthy | No new format bug in this pass. Format 3 master Delay/Reverb migration is already documented as a sound change. Parent-directory fsync remains P3. |
| DSP correctness | Healthy | Not re-listened. Recent spectrum/tuner read the existing telemetry ring; the FFT butterfly fix is already on `main`. |
| UI focus, shortcuts & DPI | Healthy | Not re-walked end to end. Shift+stepped-slider is the only shortcut miss reconfirmed. |
| Undo / clipboard / automation | Healthy | No new mutation path outside the edit funnel showed up in the recording and render paths that were read. |
| Perf & scalability | At risk | Hour-long takes are O(duration) RAM. Drum-rack state compare still expands inline PCM on the UI thread (`clap_sync.rs:503-511`), which is the leftover of plan 6.5. `model.rs` / `timeline.rs` / `graph.rs` are 11k / 8.4k / 8.3k lines; size alone is not a defect. |
| Tests & CI | Healthy | 730 `#[test]` across the workspace. CI `cargo check`s `jack,pipewire` and `asio`; it does not run those backends. The new journal tests miss the crash window they name. |

Checked and left alone: real-time lead sites are off the CPAL callback (MIDI `try_lock` is on the midir callback; `framework` `extra.lock` is state save/load). Loop/tempo lock during record and the audible-closure freeze discard are already tested. Worker IPC is still polled files (`plugin_worker.rs`), as Plan 7.3 describes; that is a design item, not a new defect.

## Prior audit re-verification

`audit/AUDIT_FINDINGS.md` has one open item.

- **P1 in-process third-party CLAP — Still open, mitigated.** Phase A probe is in `clap_sync.rs:551` and `plugin_probe.rs`. `process()` is still in-process. See the finding above.
- **P2 freeze/bounce tail (2026-12-09 verify, not in `AUDIT_FINDINGS.md`) — Still open.** `track_render.rs:119-125`.
- **P2 installer digest — Done.** `AUDIT_FINDINGS.md` “Resolved” 2026-12-10; pins live in `plugins/free-clap-plugins.json`. Not re-hashed this pass.
- **P3 stem-set partial commit — Done.** `plugin_worker.rs:555-619` rolls back `.bak` files.
- **P3 `start_processing` latency — Still open.** `clap_host.rs:1766`.
- **P3 `AtomicFile` parent sync — Still open.** `file_io.rs:70-77`.
- **P3 installer delete-before-copy — Still open.** `install-free-clap-plugins.ps1:115-116`.
- **P3 Shift on stepped sliders — Still open.** `theme.rs:2185`.

## Recommended sequence

1. **Journal recovery (small, do this next).** Patch the WAV header every drain, recover from file length, replace the 30 s mtime grace with a dead-pid check, and add the two tests in the P1 finding. This finishes what `1147fcb` claims.
2. **7.1 step 2, streaming take.** Writer thread owns the WAV; the UI keeps peaks; parked takes are paths. Do it immediately after step 1 so the recovery rules are not rewritten twice.
3. **Freeze/bounce auto-tail.** One config flag and one test. Independent of recording; fine in the same week.
4. **Plan 5.1 phase 1.** Compile `RoutingPlan` off the audio thread and null-diff goldens before switching the live walk. The return→group and nested-group numeric cases above are the acceptance tests. Splitting `graph.rs` in the same change would mix a refactor with the latency fix; split only after the plan is the live path.
5. **Then, not before:** 7.2 streaming normalize/FLAC, 7.3 JSON-lines worker, 6.2 meter id, 6.5 drum-rack live meta (only if pad edits hitch), 7.4 phase B out-of-process hosting, 6.4 `DawApp` / `timeline.rs` / `piano_roll.rs` decomposition.

Anything that needs ears: the 21 ms return→group flam once a latent plug-in is on the group, and a frozen reverb tail past 1.5 s. The journal bug does not need a listen; a killed process and a reopen are enough.

## Not checked

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo check -p overdaw-clap` — not run this session.
- No listening pass, no audio device, no ASIO/JACK/PipeWire session. CI only `cargo check`s those features.
- Timing round-trips, SMF malformed-file cases, shortcut/Escape/DPI, and per-kernel NaN/denormal tests were not re-executed. Prior coverage is assumed only where a current `path:line` is cited above.
- Plan 7.4 phase B and Plan 5.1 are designs, not code; they were not implemented and not benchmarked.
- `assert_no_alloc` tests were not re-run. The callback sites read for this pass (mixer render, `push_analyzer`) do not allocate; that is not a proof of every block the callback can reach.

## Appendix — metrics

```
=== OverDAW metrics ===
Root: C:\Users\jhdga\OneDrive\Documents\ChatGPT\over_daw
Date: 2026-12-11 00:48

--- Git ---
1147fcb feat(recording): crash-safe take journal (Plan 7.1, step 1)
cf6cf96 feat(clap): safety-check third-party plug-ins before their first mount (plan 7.4 phase A)
f99cbe3 refactor: move master Delay/Reverb onto the CLAP master rack (plan 6.3)
fd2ed49 docs: 6.5 status
4672dd2 feat(clap): spread plug-in mounts across frames (plan 6.5)
d4f1a9b docs: design notes for streaming I/O (7.1-7.3) and plug-in isolation (7.4)
67e1794 feat: track templates
5bf3dab fix(ui): stack card contents vertically inside horizontal rows
072d123 feat: chromatic tuner in the track inspector
6d2c03e feat(eq): live spectrum analyzer behind the EQ curve
eaf04cd fix(audio-to-midi): correct the FFT butterfly in the spectral transcriber
7990ce4 fix(installer): pin SHA-256 for release assets without GitHub digests
e6be370 ci: fix bindgen args for the ASIO check
9fa6070 ci: add the ASIO SDK root to the include paths
fb68e72 ci: fetch the ASIO SDK ourselves on Windows
Status:
(clean)

--- Size & tests per crate ---
daw-core       files=16   LOC=16328   #[test]=164
daw-engine     files=26   LOC=31260   #[test]=275
daw-plugins    files=16   LOC=6768    #[test]=51
daw-ui         files=38   LOC=49802   #[test]=240
overdaw-clap   files=1    LOC=5       #[test]=0

--- Largest files (top 15) ---
 11038  crates\daw-core\src\model.rs
  8441  crates\daw-ui\src\timeline.rs
  8262  crates\daw-engine\src\graph.rs
  5693  crates\daw-ui\src\piano_roll.rs
  4759  crates\daw-engine\src\clap_host.rs
  3739  crates\daw-ui\src\recording.rs
  3727  crates\daw-ui\src\main.rs
  3505  crates\daw-engine\src\export.rs
  2776  crates\daw-ui\src\project_files.rs
  2740  crates\daw-ui\src\theme.rs
  2689  crates\daw-ui\src\device_chain.rs
  2401  crates\daw-ui\src\mixer.rs
  1565  crates\daw-engine\src\sequencer.rs
  1548  crates\daw-ui\src\clap_ui.rs
  1503  crates\daw-engine\src\audio_file.rs

--- Pattern counts: ALL crates ---
unsafe blocks                14
lock() calls                 14
Mutex/RwLock mentions        12
alloc-shaped calls           1881
unwrap()                     1934
expect()                     116
panic/todo/unimplemented     34
TODO/FIXME/XXX/HACK          0

--- Pattern counts: RT crates (daw-engine + daw-plugins) ---
unsafe blocks                14
lock() calls                 14
Mutex/RwLock mentions        12
alloc-shaped calls           449
unwrap()                     844
expect()                     42
panic/todo/unimplemented     10
TODO/FIXME/XXX/HACK          0

--- Lead sites in RT crates (unsafe / lock / panic-todo) ---
crates\daw-engine\src\audio_to_midi\stems.rs:119: .lock()
crates\daw-engine\src\audio_to_midi\stems.rs:142: .lock()
crates\daw-engine\src\audio_to_midi\stems.rs:152: .lock()
crates\daw-engine\src\audio_to_midi\stems.rs:163: .lock()
crates\daw-engine\src\audio_to_midi\transcribe.rs:829: .lock()
crates\daw-engine\src\audio_to_midi\transcribe.rs:850: .lock()
crates\daw-engine\src\audio_to_midi\transcribe.rs:860: .lock()
crates\daw-engine\src\audio_to_midi\transcribe.rs:1143: .unwrap_or_else(|| panic!("expected A4 (69) from the model, got {notes:?}"));
crates\daw-engine\src\audio_to_midi\worker.rs:509: PipelineProgress::Error(message) => panic!("worker error: {message}"),
crates\daw-engine\src\audio_to_midi\worker.rs:540: panic!("cancellation reported as an error: {message}");
crates\daw-engine\src\clap_host.rs:465: let Ok(entry) = (unsafe { PluginEntry::load(&bundle_path) }) else {
crates\daw-engine\src\clap_host.rs:937: let entry = unsafe { PluginEntry::load(&path) }
crates\daw-engine\src\clap_host.rs:3704: unsafe { PluginEntry::load_from_raw(&INFINITE_TAIL_ENTRY, c"/virtual/infinite-tail.clap") }
crates\daw-engine\src\clap_host.rs:3711: unsafe { PluginEntry::load_from_raw(&MONO_ENTRY, c"/virtual/mono.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:3832: unsafe { PluginEntry::load_from_raw(&SPLIT_STEREO_ENTRY, c"/virtual/split.clap") }
crates\daw-engine\src\clap_host.rs:4027: unsafe { PluginEntry::load_from_raw(&STATELESS_ENTRY, c"/virtual/stateless.clap") }
crates\daw-engine\src\clap_host.rs:4191: unsafe { PluginEntry::load_from_raw(&LONG_LATENCY_ENTRY, c"/virtual/long-latency.clap") }
crates\daw-engine\src\clap_host.rs:4196: unsafe { PluginEntry::load_from_raw(&LATENCY_ENTRY, c"/virtual/latency.clap") }.unwrap()
crates\daw-engine\src\clap_host.rs:4201: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4203: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4394: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4396: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4488: unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4490: unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
crates\daw-engine\src\clap_host.rs:4562: .unwrap_or_else(|| panic!("{id} missing"))
crates\daw-engine\src\graph.rs:4333: panic!("expected retired tempo map");
crates\daw-engine\src\midi_in.rs:320: self.producers[slot] = handoff.lock().ok().and_then(|mut guard| guard.take());
crates\daw-engine\src\midi_in.rs:322: .lock()
crates\daw-engine\src\midi_in.rs:357: .or_else(|| state.handoff.lock().ok().and_then(|mut guard| guard.take()));
crates\daw-engine\src\midi_in.rs:361: .lock()
crates\daw-engine\tests\golden.rs:196: other => panic!("unknown fixture {other}"),
crates\daw-engine\tests\golden.rs:227: .unwrap_or_else(|e| panic!("render {}: {e}", out.display()));
crates\daw-plugins\src\framework.rs:350: if let Ok(mut slot) = self.extra.lock() {
crates\daw-plugins\src\framework.rs:356: self.extra.lock().is_ok_and(|slot| slot.as_slice() == bytes)
crates\daw-plugins\src\framework.rs:361: .lock()
crates\daw-plugins\src\host_api.rs:289: .unwrap_or_else(|| panic!("{}: param {id} missing", preset.name));
crates\daw-plugins\src\presets.rs:284: panic!(
crates\daw-plugins\src\presets.rs:295: .unwrap_or_else(|| panic!("{}: no param {id} on {}", preset.name, info.name));

--- TODO/FIXME sites (all crates, case-sensitive) ---
```

Pattern counts are leads. The locks and panics above were traced: MIDI connect/disconnect and `try_lock` on the MIDI callback, audio-to-MIDI workers and their tests, CLAP `unsafe` loads (tests plus bundle open), plugin state blobs, and test assertions. None of those `.lock()` or `panic!` sites sit on the CPAL output callback.
