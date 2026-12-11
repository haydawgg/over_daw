# OverDAW Audit Findings — Open Items

- **Status as of:** 2026-12-09, branch `feat/tier2-plugin-tail-cache-budget` (based on `main` `b35db17`).
- **Sources:** every audit report written on 2026-12-08/09 (`f8258ab` consolidated findings, the
  external `f8258ab` audit, the Codex pass, and the three ten-agent passes on `9dbdb8e`). Each
  P0/P1 was re-checked against current source. Fixed or obsolete findings were removed. The
  full reports remain in git history: `git show f8e7423:audit/<file>` (for example
  `audit/DEEP_ANALYSIS-2026-12-09-10agent-independent.md`) and `b35db17:audit/AUDIT_FINDINGS.md`.
- **Gate at this status:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace` and `cargo check -p overdaw-clap` all exit 0.

## Resolved since the reports (verified in source)

- Live/parked takes block New/Open/Close/Demo/undo/redo/history; guard-Save commits the take first;
  takes are written through `AtomicFile`; Save Take As refuses project media (`check_destination`).
- Clip-process and track-render jobs are dropped on project replacement; frozen-track clip-process no longer panics.
- Load repairs are reported and leave the project dirty; non-finite floats are sanitized before save.
- Loop/tile budgets on open; looped/warped split/trim/move semantics; looped MIDI export tiles cycles.
- Note-FX voice identity, arp catch-up note-offs, hardware All-Notes-Off/CC64 to CLAP instruments.
- Compensation-delay changes crossfade instead of resetting; fader automation is read after compensation.
- Return stems, sidechain taps before compensation, CLAP state sync and stable lane keys.
- At least one instrument track is guaranteed on load and on delete.
- MIDI import keeps CC, pitch-bend, meter and channel identity.
- Installer never forwards `GITHUB_TOKEN` to download hosts.
- **Tier 2 (2026-12-09):** CLAP `tail` support plus export auto-tail; LRU byte budget for `AudioBufferCache`.
- **This pass (2026-12-09):**
  - Input-ring overflow is padded with silence (keeps the take aligned) and input stream errors are reported.
  - Loop and tempo are locked while a take records (model + engine).
  - Frozen renders follow tempo; near-1:1 spans are not needlessly stretched.
  - Built-in effects clamp and sanitize input centrally; CLAP output is clamped to ±16.
  - Mono CLAP main inputs receive an L+R downmix.
  - The plug-in installer verifies GitHub's published SHA-256 asset digests.
  - CLAP node swaps are budgeted to 4 per audio callback, in order (export renders unbudgeted).
    Closing or restarting the audio device first hands every mounted node back for a main-thread
    stop/deactivate (1 s bound).
  - Plug-ins without the CLAP `state` extension save a parameter-value snapshot (`ODPV` blob) that
    is replayed on load; undo of such a plug-in reloads it with the snapshot.
  - Audio ports are mapped once at activation: the `IS_MAIN` port is main wherever it sits, two
    unflagged leading mono ports are read as split stereo, and the sidechain is the first other input.
  - The export dialog exposes the opt-in plug-in auto-tail toggle (off by default).
- **2026-12-10:** Release assets GitHub publishes no digest for (Surge XT, Odin 2, ChowKick,
  clap-info) have SHA-256 pins in `plugins/free-clap-plugins.json`; the installer verifies against
  every available checksum (GitHub and pinned) and only warns for assets with neither.

## Still open

### P1 — Third-party CLAP plug-ins run in-process (known, deferred)
Load, activate, `process()`, GUI and teardown of third-party plug-ins run inside the DAW process
and on its audio callback. A crashing or hanging plug-in takes down or wedges the app.
Fix: out-of-process hosting. Deferred by decision; built-ins are unaffected.
**Mitigated (2026-12-10, Plan 7.4 phase A):** before a plug-in version's first live mount
it is loaded, activated, run and state-round-tripped in a worker process; crashed, hung
or failed plug-ins are not mounted unless the user chooses "Mount anyway". This catches
load/activate/first-process failures, not crashes that depend on later state or the GUI.
See `DESIGN-plugin-isolation.md`.

