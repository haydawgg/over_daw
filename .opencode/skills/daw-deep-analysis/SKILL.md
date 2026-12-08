---
name: DAW Deep Analysis
description: Deep, evidence-based analysis and audit of the OverDAW Rust codebase (daw-core, daw-engine, daw-plugins, daw-ui, overdaw-clap) — real-time audio-thread safety, timing/tempo math, CLAP hosting and latency/PDC, recording and project-file data safety, DSP correctness, UI focus/DPI behaviour, persistence compatibility, and test gaps. Use when asked to audit, deep-review, assess codebase health, verify AUDIT_FINDINGS.md, or analyse risk/perf before a batch of changes. Read-only by default; produces a prioritised findings report and does not fix code unless explicitly asked.
---

# DAW Deep Analysis (OverDAW)

Produce a deep, evidence-backed audit of this DAW — not a generic code-style
review. A finding without a file, line, reachable code path, and user-visible
impact is a hypothesis, not a finding. Label it as such.

## Read first

1. `references/architecture-map.md` — crate map, dependency rules, key files,
   invariants, and build/test commands. Re-verify it against the tree; do not
   trust it blindly if crates/files have moved.
2. `references/checklists.md` — the per-subsystem audit questions. Work through
   the ones relevant to the requested scope.
3. `references/report-template.md` — required report shape. Mirror the style of
   the repo-root `AUDIT_FINDINGS.md` (prioritised, file-anchored, imperative).

## Non-negotiable rules

- **Read-only by default.** Analysis never edits source, runs formatters that
  rewrite files, deletes files, or "quickly fixes" something noticed along the
  way. If the user wants fixes, that is a separate, explicitly approved step
  after they have read the findings.
- **Evidence before synthesis.** Every finding cites `path:line`, the exact
  behaviour, how it is reachable (call path / user action / input), and its
  impact. Raw metric counts (e.g. `unwrap()` totals) are *leads*, never
  findings — trace each lead to a reachable path before reporting it.
- **Never claim a check passed that you did not run.** "Tests pass" requires
  the command, its exit status, and its scope in the report. If you did not
  run `cargo test`/`cargo clippy`, say so under *Not checked*.
- **Distinguish verdicts.** Mark each item `Verified` (read the code and/or ran
  it), `Likely` (strong static evidence, not executed), or `Unknown`
  (needs a listen, a device, or a manual DAW run to confirm).
- **Re-verify prior audits.** `AUDIT_FINDINGS.md` at the repo root is a prior
  audit, not ground truth, and may be uncommitted or stale. In `verify` mode,
  give every item a verdict — Done / Still open / Regressed / Obsolete — with
  current evidence. Never re-report a fixed item as new.
- **Check `git status` first.** This repo is worked in batches; uncommitted
  user work is not yours to overwrite, revert, or "clean up". Note a dirty
  tree in the report header and never run destructive git commands.
- **No style-nit inflation.** Formatting, naming taste, and "extract a helper"
  are P3 tech-debt at most, listed separately. DAW defects that drop audio,
  corrupt recordings, shift tempo, or lose project edits outrank all of them.

## Scope modes

Ask (or infer from the request) which mode applies; default to `full` only
when the user asks for the whole codebase.

| Mode | Scope |
| --- | --- |
| `full` | All five crates + scripts + CI, checklists 1–9 |
| `crate:<name>` | One crate deep, plus its direct neighbours for boundary issues |
| `subsystem:<name>` | One subsystem (e.g. `recording`, `clap`, `piano-roll`, `timing`) across crates |
| `diff` | Only code changed since a ref the user names (commits, branch, or staged tree) |
| `verify` | Re-check every open item in `AUDIT_FINDINGS.md` against current code |

State the mode, the exact scope, and anything deliberately excluded in the
report header.

## Workflow

### Phase 0 — Inventory (always, ~5 minutes)

1. Run `scripts/metrics.ps1` from this skill directory and keep its output as
   the report's evidence appendix. It is read-only.
2. Record `git log --oneline -15`, `git status --short`, workspace members and
   dependencies from the root `Cargo.toml` and each crate `Cargo.toml`.
3. Note features (`asio`, `jack`, `pipewire`, `realtime`) — a finding may only
   bite under a non-default feature; say which.
4. Skim the last batch commit messages: recent batches name the subsystems
   that just changed, and freshly changed code is where regressions hide.

### Phase 1 — Architecture and boundaries

Use `references/architecture-map.md`. Check dependency direction
(`daw-core` must stay dependency-pure; UI must not reach into engine internals
it should go through `daw-engine`'s public API for), and identify god-files
and cross-crate coupling. Current hotspots to re-measure, not assume:
`crates/daw-ui/src/timeline.rs`, `piano_roll.rs`, `main.rs`;
`crates/daw-core/src/model.rs`; `crates/daw-engine/src/graph.rs`,
`clap_host.rs`. A large file is a finding only when it demonstrably causes a
bug class (duplicated logic drifting apart, focus/shortcut handling scattered
across handlers, untestable branching) — name that mechanism.

### Phase 2 — Build and test health

Run, and record exact results (see commands in `architecture-map.md`):
`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
`cargo test --workspace`. These mirror `.github/workflows/ci.yml`; a local
pass that CI would fail (or vice versa) is itself a finding. If the full
workspace run is too slow for the session, run per-crate and say exactly what
ran. Map test counts per crate from the metrics output and name the
high-risk areas with *no* tests — a coverage gap is a finding only when
paired with the failure it would miss. (Re-measure counts; do not assume
any crate is "thin" — at creation time every crate except the 5-line
`overdaw-clap` shim had substantial tests.)

### Phase 3 — Subsystem deep-dives (checklists 1–9)

Work `references/checklists.md` in this priority order; stop descending once
the requested scope is covered, but never skip checklist 1 (real-time thread)
or 4 (data safety) in `full` mode:

1. **Real-time audio thread** — allocations, locks, blocking calls, panics,
   logging, unbounded work in the CPAL callback path and everything it calls
   (`graph`, `sequencer`, `synth`, `fx`, `clap_host`, `daw-plugins` kernels).
   Cross-check existing `assert_no_alloc` tests: a path *without* one is a lead.
2. **Timing & tempo math** — tick/sample/beat conversions, rounding mode,
   loop wrap, tempo-map changes, swing/snap, overflow saturations.
3. **CLAP hosting & built-in plugins** — latency/PDC reporting and
   compensation, tail, param/state round-trips, sidechain routing, GUI sync,
   scan/load failure isolation.
4. **Recording, export & file safety** — atomic writes, overwrite policy,
   take/failure recovery, export watchdog and progress, missing-media relink.
5. **Persistence & formats** — project (de)serialisation compatibility,
   MIDI SMF import/export round-trips, audio decoding of untrusted files.
6. **DSP correctness** — NaN/Inf/denormal behaviour, clipping, param
   clamping/smoothing, sample-rate assumptions.
7. **UI behaviour** — egui focus ownership, shortcut routing, Escape order,
   layout stability, 125–150% DPI and small-window reachability.
8. **Undo/history, clipboard, automation** — every mutating path must be
   undoable, described, and redo-safe; automation read/write/override rules.
9. **Perf & scalability** — whole-project clones, waveform/sample scanning,
   per-frame UI/engine polling, behaviour on large projects.

### Phase 4 — Parallelise when large (optional)

For `full` scope, delegate one subagent per crate (or per checklist 1–9
cluster) with the crate map, the evidence rules above, and an instruction to
return `path:line`-anchored findings only. Reconcile and personally re-verify
every P0/P1 before it enters the report — subagent output is a lead, not
evidence. Do not delegate `diff` or small `subsystem` scopes; the overhead
is not worth it.

### Phase 5 — Report

Write the report per `references/report-template.md`:

- Default path: `DEEP_ANALYSIS.md` at the repo root. Never overwrite
  `AUDIT_FINDINGS.md` unless the user explicitly asks; if `DEEP_ANALYSIS.md`
  exists, write `DEEP_ANALYSIS-<YYYY-MM-DD>.md` instead and say so.
- Lead with a ≤10-line executive summary: overall health, the top 3 risks,
  and the single most important next fix.
- Order findings P0 → P3. Each finding: severity, confidence, `path:line`,
  reachable path, impact, and a concrete verification/fix direction (what to
  change and how to prove it — mirroring `AUDIT_FINDINGS.md`'s style).
- End with: subsystem health table, `AUDIT_FINDINGS.md` re-verification
  verdicts (in `verify` mode, or whenever it exists), *Not checked* list,
  and the raw metrics appendix.
- In chat, summarise: path to the report, mode/scope, top findings, and what
  was not checked. Do not paste the whole report into chat.

## Anti-patterns this skill exists to prevent

- Reporting "`unwrap()` used 305 times in daw-engine" as a finding. The
  finding is a *specific* unwrap reachable from the audio callback, a plugin
  `process()` call, or untrusted-file parsing — with the panic's consequence.
- Claiming the real-time thread is allocation-free because *some* paths have
  `assert_no_alloc` tests. Enumerate the callback call graph and check each
  block; flag untested blocks as leads.
- Auditing UI polish (colours, spacing) while a recording path can truncate
  a WAV. Checklist order is the priority order.
- Recommending a refactor whose blast radius (e.g. splitting `timeline.rs`)
  dwarfs the bug it fixes, without saying so and sequencing it last.
- Suggesting changes to `daw-core` timing math without a numeric example
  (tick in → sample out, before vs after) proving the error.
- Treating a clean `cargo test` as proof of audio correctness — DSP and
  timing need the numeric/ear checks the checklists name, and some items
  stay `Unknown` until a human listens.

## Invocation examples

- "Deep-analyse the codebase" → `full` mode.
- "Audit the engine for real-time safety before I add oversampling" →
  `subsystem:realtime` (checklists 1, 6, 9 over `daw-engine`/`daw-plugins`).
- "Verify AUDIT_FINDINGS.md against what's actually in the tree now" →
  `verify` mode.
- "Analyse what changed in Batch 6.2" → `diff` mode against that commit.
