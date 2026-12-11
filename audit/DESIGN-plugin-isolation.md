# Design — Plug-in crash isolation (Plan 7.4, audit P1)

Status: proposed (2026-12-10). Interim probe first; out-of-process hosting
is the end state and a separate project.

**Update 2026-12-11 (pass 4):** the in-process transport was corrected
before it is considered for integration. It now moves preallocated blocks
through two bounded SPSC rings (capture → host request → host result →
client), so no `UnsafeCell` or `&mut Slot` aliasing remains. The client uses
a fixed processing quantum and reports two quanta of latency; variable
callback slices are buffered across quanta, late results are recycled,
missed deadlines are zero-filled and counted, and the host wake is a sticky
`Thread::unpark` token rather than a condition variable. Releases reserve
16 of the 64 event slots and an unrepresentable release burst becomes one
global reset. The crash test waits on the host-exit channel with a bounded
deadline, not sleeps. This is still a **test transport with a Rust host
thread**, not crash protection: the child process and shared-memory
milestones below remain open.

## Problem

Third-party CLAP plug-ins load, activate, process and draw inside the DAW
process (`daw-engine/src/clap_host.rs`); `process()` runs on the audio
callback. A crash takes the whole app down (the crash-recovery snapshot
limits data loss to the last autosave), and a hang wedges the audio thread.
Built-in OverDAW plug-ins are trusted and unaffected.

Useful facts for the design:
- The app already runs plug-in work in a subprocess for **scanning**
  (`--scan-clap`) and **offline renders** (`--render-wav`,
  `daw-ui/src/plugin_worker.rs`), with timeouts and an idle watchdog.
- Plug-in GUIs are **floating** windows (`floating_gui`), never embedded in
  the egui window, so a GUI can live in another process without reparenting.
- Node swaps are already budgeted and handed back to the main thread for
  stop/deactivate (`AUDIT_FINDINGS.md`), so the audio thread already treats
  a plug-in as something that can appear and disappear between blocks.

## Phase A — pre-mount probe (interim, S–M)

Before the **first live mount** of a plug-in version that has never been
probed, run it in the worker: load the bundle, instantiate, activate at the
session's sample rate and max block size, process one silent block and one
noise block with a note-on/off pair, save and reload state, deactivate,
destroy. The parent waits with a timeout (10 s) and records the result.

- **Cache:** `plugin-probes.json` in the data dir, keyed by
  `(plugin_id, plugin_version, bundle path, bundle mtime+size)`. Outcomes:
  `ok`, `crashed` (worker exit with a signal/exception code), `hung`
  (timeout), `failed` (error message).
- **Policy:** `ok` mounts normally. `crashed`/`hung` do not mount; the device
  card shows "This plug-in crashed during a safety check" with **Mount
  anyway** (per project, remembered) and **Retry check**. `failed` shows the
  message. Built-ins skip the probe.
- **Costs:** one worker launch per new plug-in version (~0.3–2 s), off the UI
  thread, overlapping with Plan 6.5's off-frame loading placeholder.
- **Limits:** catches load/activate/first-process crashes and hangs, which
  are the common cases (missing dependencies, bad SSE paths, license
  dialogs). It cannot catch crashes that depend on later state, automation
  or GUI interaction.

## Phase B — out-of-process hosting (end state, XL)

One **host process per plug-in instance** (option: per vendor, to share
memory) running the existing `clap_host` code without eframe.

- **Audio:** a shared-memory region per instance holding three preallocated
  block slots plus a pointer-free header (frames, steady time, transport,
  event count, event payload area). The audio thread writes input block *N*
  and reads output block *N−2*; it posts a wake token and never waits. The
  host processes queued blocks and returns them. Missing deadlines output
  silence for that node, count an overrun, and keep going: a slow plug-in
  degrades only itself. This adds two processing quanta of latency per
  out-of-process node, reported to PDC (and the RoutingPlan, 5.1).
- **Control:** parameters, state save/load, latency/tail changes and GUI
  open/close travel over the 7.3 JSON-lines channel. Parameter changes from
  automation use the shared-memory event area so they stay sample-accurate.
- **Crash handling:** the parent watches the child process. On exit it
  marks the node **crashed** (silence + red card + "Reload plug-in"), keeps
  the last saved state blob, and the session continues. Reload spawns a
  new host and restores that state.
- **GUI:** the child creates the floating window itself (no reparenting).
- **Opt-in first:** per-plug-in "Run in separate process" toggle, defaulting
  to on for anything that failed the Phase A probe, then default on for all
  third-party plug-ins once overhead is measured (target: < 3 % CPU per
  instance at 128-frame blocks, the plan's control block size).

## Testing

- A deliberately crashing and hanging test plug-in built in the workspace
  (feature-gated CLAP bundle): probe classifies each correctly; Phase B keeps
  the session running and renders silence for the dead node.
- Shared-memory round trip is bit-identical to in-process processing on the
  golden corpus with every built-in forced out of process (test switch).

## Open questions

- Per-instance vs per-vendor processes (memory vs blast radius).
- macOS: GUI windows from a child process need the app to stay frontmost
  correctly; verify activation-policy handling early.
- Whether offline renders (`--render-wav`) should also isolate per plug-in or
  keep one worker per render (today's model is probably enough).

## Addendum 2026-12-11 — RT contract, overhead, compatibility, migration

Phase A (probe) is landed (`cf6cf96`). This addendum tightens Phase B so it
can be built in independently testable milestones.

### Real-time contract (no waiting on the audio thread)

The "signal and wait with a deadline" sketch above still blocks the audio
callback for up to the deadline. Prefer a **pipelined** exchange instead:

- The corrected in-process prototype uses a **fixed processing quantum**
  and three owned blocks: one capture block, one in the request ring, one
  in the result/playback path. Variable host callback slices are buffered
  into and out of quanta. The host gets a full quantum of scheduling time
  after capture; the client reads block *N* two quanta after it was
  captured. A shared-memory child should keep this same protocol.
- Cost: two quanta of extra latency per isolated node, reported to PDC as
  plug-in latency (so it composes with the routing plan, 5.1). Use a
  128–512-frame quantum; the client never changes allocation size on the
  audio thread.
- Wake-up: the audio thread only posts a sticky wake token (`Thread::unpark`
  in the prototype; Windows `SetEvent` / Linux futex wake / macOS
  `semaphore_signal` for the child) — non-blocking, no mutex.
- If the result for a playback quantum is missing (host late or dead):
  output silence (or dry pass-through for effects), bump an overrun counter
  in telemetry, never block. Three consecutive misses mark the node
  *stalled*; priming is not a miss.
- Events: fixed-capacity event area per slot (same reserve rule as
  `RELEASE_RESERVE`); overflow drops non-release events and counts them.
- No allocation, lock or syscall other than the post on the audio path;
  `assert_no_alloc` tests cover the client side with a fake host thread.

### Control plane

JSON-lines (7.3) over the child's stdin/stdout for: load/activate, state
save/load (blob bytes base64 or via a temp file above a size threshold),
param info and value queries, latency/tail/param-rescan notifications from
the plug-in, GUI open/close, deactivate. All of it runs on the UI/main
thread with timeouts, exactly where the in-process equivalents run today.

### Crash and hang handling

- Child exit (any status) → node marked **crashed**, outputs silence, card
  shows "Plug-in crashed — Reload". Last good state = the blob captured by
  the existing dirty-gated snapshot (1.1), so reload restores it.
- Hang: a process heartbeat (control channel ping) plus the stalled flag;
  the parent kills a child that misses both for 2 s.
- State safety: never trust a state blob produced by a crashing session for
  auto-reload more than once; a second crash on reload leaves the node
  bypassed with the saved blob untouched in the project.

### Measured-overhead targets (to verify, not yet measured)

| Cost | Expectation | Gate |
|---|---|---|
| Extra latency | 2 quanta (e.g. 256–1024 frames) per isolated node | reported via PDC |
| CPU per node | context switch + 2 copies of the block | < 3 % of one core at 128 frames, 48 kHz |
| Memory per node | process (~10–40 MB) + 3 slots | per-vendor process option if needed |
| Glitch on crash | ≤ 2 blocks of silence on that node only | test plug-in |

### Compatibility risks

- Plug-ins that assume host-thread identity (`thread-check`), the `timer`
  and `posix-fd` extensions: the child must implement them on its own
  main loop (the current `OverDawClapHost` does — reuse it unchanged).
- Sidechain / multi-port plug-ins: slot layout must carry every port; reuse
  `PortMap` so mapping is identical in and out of process.
- Sample-accurate automation: events carry block-relative times; identical.
- Transport / steady time: copied into the slot header per block.
- `latency.changed` / `tail.changed` / `params.rescan` must round-trip to
  the UI exactly as today (mount restart path).
- GUIs: floating windows from the child; macOS activation policy must be
  verified first (open question above).
- Offline render (`--render-wav`) keeps in-process loading inside the
  render worker (already isolated from the UI).

### Migration milestones

1. **Test plug-ins** — **landed (2026-12-11, pass 3)**: `daw-plugins/src/
   test_plugins.rs` exports `org.overdaw.test.crash`, `.hang` and `.slow`
   behind the `test-plugins` feature; `overdaw-clap` forwards the feature
   (`cargo build -p overdaw-clap --features test-plugins`). Never enabled by
   the DAW build. A factory test checks the ids.
2. **Client ring + fake host thread** — **landed and corrected (pass 4)**:
   `daw-engine/src/plugin_isolation.rs` implements three owned blocks moving
   through two bounded SPSC rings, a fixed processing quantum, an in-process
   host thread, two-quantum latency reporting, overrun/stall counters, and
   release-reserved event overflow accounting. There is no `UnsafeCell` and
   no custom `unsafe`. Tests cover a bit-identical Chorus render through the
   ring across irregular callback sizes, exact latency, event order/overflow,
   a slow host (client never waits), a panicking host (silence + stalled,
   caller survives), repeated start/stop, and a host-exit wait with no sleeps.
   Not yet wired into `graph.rs`; the child process remains milestone 3.
3. **`overdaw-plugin-host` child** using the same ring over real shared
   memory; JSON-lines control plane; opt-in per plug-in toggle.
4. Crash/hang handling + Reload UI; probe failures default to isolated.
5. Default-on for third-party plug-ins once the overhead gate passes.
