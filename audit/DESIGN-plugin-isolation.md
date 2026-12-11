# Design — Plug-in crash isolation (Plan 7.4, audit P1)

Status: proposed (2026-12-10). Interim probe first; out-of-process hosting
is the end state and a separate project.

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

- **Audio:** a shared-memory region per instance holding input/output
  buffers for one block plus a header (frames, steady time, transport, event
  count, event payload area). The audio thread writes inputs and events,
  signals the host (Windows: auto-reset event; Linux: futex; macOS:
  semaphore), and waits for completion with a **deadline** of a fraction of
  the block period. On deadline miss it outputs silence for that node,
  counts an overrun, and keeps going: a slow plug-in degrades only itself.
  This adds one block of latency per out-of-process node, reported as plug-in
  latency so PDC (and the RoutingPlan, 5.1) compensates it.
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
