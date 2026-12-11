# Reliability remediation pass 4 — 2026-12-11

Base: `9a5254a7cf5086e1902fb8b8aa53c6310f6f29d2` on `main`.
Previous baseline: `5e41ac65ddda0f29d2acd2ec3ce79fc3bbbe6d9e`.
Nothing in this pass is committed or pushed. The worktree contains the pass-4
changes plus the user's pre-existing edits.

Status key: **Fixed** (code + regression test), **Open** (verified, not
implemented), **Verified** (claim checked, no code change needed).

## Implementation checklist

| Phase | Finding or gate | State and evidence |
|---|---|---|
| A | Windows crash-test failure | **Fixed.** The old test allowed four 5 ms sleeps and the condition-variable protocol could miss a wake for 50 ms. The transport now publishes host exit through the existing completion channel; the test waits for that bounded disconnect (10 s deadline), then checks liveness, silence, zero completed blocks, exact overruns and the stalled flag. No sleeps remain in the isolation tests. |
| A | `UnsafeCell<[Slot; 2]>` aliasing / undefined behaviour | **Fixed.** The in-process prototype no longer shares payloads through `UnsafeCell` or exposes `&mut Slot`. Captured blocks are moved through two bounded `rtrb` SPSC rings: client capture → request ring → host → result ring → client. Only the current owner can borrow a block's audio/event payload; Rust's ownership rules enforce exclusivity. No `unsafe` remains in `plugin_isolation.rs`. |
| A | Variable block sizes, stale output, elapsed-time latency | **Fixed.** The client always processes fixed `quantum` blocks internally, buffers callback fragments and reports `2 * quantum` frames of latency. A result is played only for its own sequence; late results are recycled, missing results are zero-filled, and every missed deadline is counted once. The engine already handles irregular callback sizes, so a callback can span any number of quanta. |
| A | Missed wake, blocking waits, event overload | **Fixed for the in-process transport.** Submission uses `Thread::unpark` (sticky wake token, no mutex and no audio-thread wait). The host drains every queued block before parking again. Releases (`NOTE_OFF`, `CHOKE`, `RESET`) reserve 16 of the 64 event slots; ordinary events are evicted before releases, and an unrepresentable release burst becomes one global `RESET`. Rejected input also schedules a reset so overload cannot leave stuck notes. |
| A | Initial priming / stall accounting | **Fixed.** The first two quanta are priming, not misses. `overruns()` counts only completed playback deadlines without a host result; `rejected_inputs()` counts input quanta that could not be submitted. The crash test observes exactly `STALL_AFTER_MISSES` overruns and then a stalled node. |
| B | Journal lock released before adoption | **Fixed.** `FinishedJournal` owns the `JournalLease`; the writer, finalization worker and parked `UnsavedTake` share the same OS file lock. Adoption/re-encoding/parking keeps it until the permanent file is published or the user explicitly discards the take. `recover_orphans` cannot claim a locked journal. |
| B | Premature partial-journal deletion | **Fixed.** `finalize_take` retains an incomplete journal as the parked recovery source and never deletes it before a complete replacement is published. A failed replacement leaves the in-memory take and its journal lease intact. Offset re-encoding only cleans up the superseded journal after publication succeeds. |
| B | Flush is not durable persistence | **Fixed.** The writer tracks `captured`, `queued`, `written`, `header-patched` and `file-synced` samples. Header patching happens on every append; `sync_all` runs at most one second behind and at finalization. `finish_keep` returns a complete journal only when every captured sample is both header-covered and file-synced. The real-time callback never syncs; the writer does. Expected recovery window: a process crash should retain the header-patched file; a sudden power loss can lose up to about one second of the newest samples, bounded by the sync interval. |
| B | File publication edge cases | **Fixed.** `move_file_unique` returns a `PublishedMove` carrying the destination even when source removal fails. Hard-link publication is atomic/no-clobber; cross-volume/no-hard-link paths fall back to a staged copy; source removal happens only after publication. Fault-injection and concurrent-publication tests cover the source-cleanup-failure and multi-recoverer cases. |
| C | Asynchronous recording finalization | **Fixed.** Stop starts a named background worker, returns immediately, and the UI polls a completion channel with a “Finalizing recording…” state. Finalization includes draining the residual input exactly once, journal finish, offset application, loop-pass offsets, WAV publication and decoded-buffer creation. Completion lands one undoable edit. Project replacement during finalization parks every take instead of dropping it. Start/record/save/close guards wait for finalization. |
| C | Finalization and timing lock | **Fixed.** Tempo and loop stay pinned from record start until finalization completes, so a user edit cannot retime the file while it is being placed. The lock is released on completion, cancellation, or a worker-start failure that parks the take. |
| C | Disk-backed take ownership / streamed playback | **Open.** `AudioTake.samples` still holds the full take in RAM, and committed clips are fully decoded into `AudioBufferCache`. Finalization no longer blocks the UI, and parked takes are file-backed, but long-recording memory and streaming playback remain separate gates. |
| C | Master-insert sidechain PDC | **Fixed.** Master sidechain taps accumulate per sub-slice, then one re-timing line per master insert delays the tap from the source's output time to that insert's input: `master_arrival - source_out_time + earlier_master_insert_latency`. The source is reset when routing changes. Regression: `master_sidechain_tap_is_retimed_to_the_master_arrival` (74-frame master path + 37-frame first master insert = 111-frame tap). Existing ducking and sub-slice tests still pass. |
| C | Lossless over-budget recovery saves | **Open.** Normal save/load still reject a project that exceeds the compiled event/schedule budgets. The edit guard prevents ordinary edits from crossing the budget, but recording can still do so. The audio schedule now caps per-clip requests by the remaining global schedule budget, which is a prerequisite for a future recovery-mode loader; the loader/save policy itself is unchanged. |
| D | Real out-of-process CLAP hosting | **Open.** The corrected transport is still an in-process prototype with a Rust host thread. There is no `overdaw-plugin-host` child, named shared memory, control plane, real crash/hang/slow test through a child, or production graph slot yet. It is not claimed as user-facing isolation. |
| E | Prior editing/persistence fixes | **Verified by the existing regression suite.** No new defect was found in the checked areas during this pass: rejected-edit engine sync, undo/redo, selection restoration, media cleanup, note/control budgets, duplication, MIDI import, loop materialization, time duplication, warp markers, retiming, CLAP UID migration, recovery retry, save durability, SoundFont reporting, track capacity, MIDI-Learn Touch and failed plug-in startup. |
| E | Real-world transcription validation | **Open.** The synthetic harness remains. No licensed real recordings, six-stem/MuScriptor model run, GPU/CPU benchmark, or model smoke test was executed here. Do not treat the synthetic F1 figures as real-world accuracy. |
| E | Runtime / hardware / cross-platform CI | **Partially verified.** Local Windows debug tests, clippy, ONNX checks and feature-gated test-plugin builds are recorded below. No hosted CI run was made for this uncommitted patch, and no audio hardware, microphone, real CLAP child, native editor or GPU inference was exercised. |
| F | User-facing feature batches | **Open.** Kept gated on the reliability work; no roadmap feature was started. |

## Validation executed

| Command / scenario | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test --workspace` | 855 passed, 2 ignored (the opt-in live input-device test and a model-download smoke test) |
| `cargo test -p daw-engine plugin_isolation::` | 7 passed |
| Same command repeated 12× with 12 test threads and four CPU-load jobs | passed every run |
| `cargo check -p overdaw-clap` | clean |
| `cargo check -p overdaw-clap --features test-plugins` | clean |
| `cargo test -p daw-plugins --features test-plugins isolation_test_plugins_are_exported` | 1 passed |
| `cargo check -p daw-ui --features onnx` | clean |
| `cargo clippy -p daw-engine --features onnx --all-targets -- -D warnings` | clean |
| Miri | not available on the installed stable Windows toolchain (`cargo-miri` component absent) |

The two ONNX model smoke tests remain ignored because they download models.
No long-duration recording/playback memory benchmark was run; the full-take
buffer and decoded-playback paths are still present.

## Remaining risks

1. **Out-of-process hosting is not implemented.** A native plug-in crash can
   still take down the process, and a hung plug-in can still block the audio
   callback. Do not integrate the prototype into the production graph until a
   real child process and shared-memory protocol exist.
2. **Recording still holds the full take in RAM** and playback still decodes
   whole clips. The finalization worker removes the UI stall, but not the
   memory growth.
3. **Over-budget recovery saving** still needs a loader/save policy that
   distinguishes serialization safety from playback limits.
4. **Master sidechain alignment is implemented; track/group/return sidechain
   alignment is not audited to the same sample level.** The live path table and
   the independent `RoutingPlan` compiler still duplicate the latency maths
   (cross-checked by `live_path_latencies_match_the_routing_plan_compiler`).
5. **No real-world transcription, real audio hardware, or hosted CI evidence**
   exists for this pass. The local tests are not a substitute for listening,
   recording, or testing a real crashing plug-in child.
