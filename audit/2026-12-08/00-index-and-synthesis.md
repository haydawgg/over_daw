# OverDAW Deep Analysis — Index & Synthesis (2026-12-08)

**Mode:** `full` (10 parallel subagent audits, one lens each, all files read by every agent)
**Tree:** HEAD `9dbdb8e` at audit start; working tree clean for tracked files
**Scope:** all crates under `crates/` (60 `.rs` files on disk — briefs said 56; every agent
recorded the discrepancy), all `Cargo.toml`s, CI, scripts. Pre-existing untracked
`DEEP_ANALYSIS-2026-12-08*.md` at repo root were **not** overwritten or trusted.
**This file:** reconciliation only. Findings live in the ten files below; cite those for evidence.

## Executive summary

The codebase builds clean and its test suite is green (215 passed, see §4), the PDC/timing
cores are verified sound, and only 2 production `unsafe` sites exist. The risk is concentrated
in **data loss on the recording/take path** (the only 2 P0s in the whole audit), **silent
loss/corruption in persistence and format handling**, and a **CLAP host that trusts plugins
more than the DAW's own audio never should** (no load/process isolation, no tail, no sidechain,
stateless plugins lose edits and undo). Several findings were found independently by 2–4
agents from different lenses — those corroborations (§2) are the highest-confidence items.

**Single most important next fix:** make the in-progress take visible to project guards and
write it crash-safely (04 P0-1/P0-2). Everything else is recoverable; a lost performance is not.

## 1. Index

| # | Lens | File | P0 | P1 | P2 | P3 | Headings |
|---|------|------|----|----|----|----|----------|
| 01 | Real-time audio thread | [01-realtime-thread-safety.md](01-realtime-thread-safety.md) | 0 | 3 | 5 | 4 | 12 |
| 02 | Timing & tempo math | [02-timing-tempo-math.md](02-timing-tempo-math.md) | 0 | 0 | 3 | 9 | 12 |
| 03 | CLAP hosting, latency/PDC | [03-clap-hosting-pdc.md](03-clap-hosting-pdc.md) | 0 | 5 | 10 | 6 | 21 |
| 04 | Recording, export & file safety | [04-recording-export-file-safety.md](04-recording-export-file-safety.md) | **2** | 4 | 10 | 3 | 19 |
| 05 | Persistence & format compatibility | [05-persistence-formats.md](05-persistence-formats.md) | 0 | 5 | 5 | 7 | 17 |
| 06 | DSP correctness | [06-dsp-correctness.md](06-dsp-correctness.md) | 0 | 2 | 5 | 5 | 12 |
| 07 | UI focus, shortcuts, DPI | [07-ui-focus-shortcuts-dpi.md](07-ui-focus-shortcuts-dpi.md) | 0 | 2 | 9 | 6 | 17 |
| 08 | Undo, clipboard, automation | [08-undo-clipboard-automation.md](08-undo-clipboard-automation.md) | 0 | 4 | 4 | 8 | 16 |
| 09 | Architecture, build, CI, tests | [09-architecture-build-ci-tests.md](09-architecture-build-ci-tests.md) | 0 | 1 | 5 | 5 | 11 |
| 10 | Performance, scalability, robustness | [10-perf-scalability-robustness.md](10-perf-scalability-robustness.md) | 0 | 2 | 7 | 5 | 14 |
| | **Total** | | **2** | **28** | **63** | **58** | **151** |

Notes on counts: 03's last P3 groups 4 polish items (21 headings ≈ 24 items). 04's return
message said "18 findings" but the file has 19 severity headings — the file wins.
Headings ≠ deduped bugs: §2 lists overlaps; the true distinct-issue count is lower.

## 2. Cross-cutting themes (found independently by multiple agents)

These are the most trustworthy findings in the set — different lenses, same root cause.

1. **The live take is invisible and unprotected.** 04 P0-1/P0-2 + 07 P1 (guards blind to
   `RecordSession`) + 08 P2 (undo during recording unguarded; record start bypasses
   history/dirty) + 10 P1 (session `take()`n before non-atomic commit; failed write = lost
   take) + 05 P2 (take written straight to final path, not staged). One fix cluster:
   guard visibility + staged/atomic take write + retry on failure.
2. **OS key-repeat is treated as fresh keypresses.** 07 P1 + 08 P1, both verified against
   egui 0.38 source: `consume_key` includes repeats → holding Space flickers transport,
   Ctrl+Z overshoots and floods the 100-entry history, Ctrl+T spams tracks. Correct
   repeat-proof API already used for Delete/timeline; apply globally.
3. **No caps on untrusted input sizes.** 05 P1 + 10 P1 + 08 P1 (crafted clipboard) +
   03 P2 (`Vec::with_capacity` from plugin-reported param count): project/MIDI/clipboard
   ingestion and the decoded-audio cache are unbounded → OOM/freeze from a shared file.
4. **Stateless CLAP plugins lose edits *and* undo.** 03 P1 (no state extension → empty blob,
   params never persisted) + 08 P1 (undo/redo of such params is a silent no-op mislabelled
   in History) + 08 P1 (GUI-window edits bypass history entirely). Persist param values
   host-side when the plugin has no state extension; route GUI edits through history.
5. **Export/bounce subprocesses can hang forever.** 03 P2 + 04 P1-3 + 05 P3 + 10 P2:
   plugin scan has a 15s kill + blacklist; export/freeze/bounce have no timeout, and
   bounce/freeze have no cancel or progress. Only escape today: kill the app.
6. **Truncated audio imports as a silently shortened clip.** 04 P2-7 + 05 P1 (repro-verified:
   WAV cut at 50% decodes `Ok`, truncation baked into `duration_secs`, then bounced/exported).
7. **`sanitize_sample` divergence (reconciled).** 09 P1: decoded audio clamped ±16, live CLAP
   output unbounded for huge-but-finite samples → poisons downstream delay/reverb tails before
   the master soft-clip. 06 P1 adds: non-finite samples are sanitised *between* plugins in-app
   (so chorus/compressor poisoning is mitigated there) but are fatal on the standalone
   `overdaw-clap` bundle path. Net: unify the clamp + sanitise at every plugin boundary.
8. **Free-plugin installer executes downloads unchecked.** 09 P2 + 05 P3: predictable temp
   path, no integrity check, reused auth header.

## 3. Deduped top risks (remediation order)

1. **P0 — Protect the take** (04 P0-1, P0-2): guards must see `RecordSession`; stage take
   audio to disk incrementally/atomically with retry; never consume the session before commit.
2. **P1 — Version the project format + report repairs** (05 P1×2): format version field,
   complete `#[serde(default)]`, and surface `sanitized()` truncations to the user instead
   of loading `Ok` with 16/20 tracks. Unknown-field data must not be silently destroyed on save.
3. **P1 — Bound all ingestion** (05/10 P1, 08 P1, 03 P2): file-size + count caps on project,
   MIDI, clipboard, plugin-reported counts; byte budget on decoded-audio cache.
4. **P1 — Make plugins safe to load** (03 P1×2, 01 P1, 10 P3): load/process isolation (or at
   minimum a watchdog + documented trust boundary), honour `tail`, feed/warn on sidechain
   ports, persist params for stateless plugins.
5. **P1 — Kill key-repeat** (07/08 P1): repeat-proof key API everywhere; this also stops
   history flooding (08) and track-spam (07) in one change.
6. **P1 — Latency changes must not hole the mix** (03 P1): `CompensationDelay` reset-to-silence
   on any latency change (up to ~1.37s of silence); crossfade/repurpose instead.
7. **P1 — MIDI/SMF fidelity** (05 P1): stop silently dropping CC/pitch-bend/programme/SysEx/
   channel/time-signature, empty and CC-only tracks; fix overlapping-note duration swap.
8. **P1 — DSP poisoning + aliasing** (06 P1×2): non-finite guards inside chorus/compressor/
   reverbs (standalone bundle), anti-alias filter (or honest resampling) for clip/monitor.

## 4. Build & test health (agent 09, actually run)

- `cargo fmt --all -- --check` → exit 0
- `cargo clippy --workspace --all-targets -- -D warnings` → exit 0 (also `-p daw-engine --all-features`)
- `cargo test --workspace` → **215 passed / 0 failed / 1 ignored** (core 56, engine 80+1 ignored
  device test, plugins 12, ui 67, overdaw-clap 0, doc-tests 0); all features + `--all-features`
  `cargo check` pass on Linux; `cargo build -p overdaw-clap` links a working cdylib.
- Gaps (09 P2/P3): CI is default-features-only on floating stable (no `--all-features`, no
  release/cdylib build, no toolchain pin/MSRV — `rust_version=None` everywhere); zero tests in
  `host.rs`, `clap_sync.rs`, `plugin_worker.rs`, `keyboard_input.rs`, `audio_settings.rs`,
  `tempo_lane.rs`, `media.rs`, `track_inspector.rs`; no integration tests/benches/doc-tests.

## 5. Subsystem health snapshot

| Area | Verdict | Worst item |
|------|---------|-----------|
| Timing/tempo math | Sound core, edge cases only | 02: no P1; loop-end automation read (P2) |
| PDC (delay compensation) | Verified sound (09/03 numeric tests pass) | 03: latency *change* silences mix (P1) |
| Recording/take safety | **Weakest area** | 04: 2× P0 data loss |
| Persistence/formats | Fragile compat, silent repairs | 05: no version field, silent truncation (P1) |
| CLAP hosting | Functional, trusting | 03: no isolation/tail/sidechain/state (P1) |
| DSP plugins | Mostly correct, unguarded edges | 06: NaN poisoning, aliasing resample (P1) |
| UI focus/shortcuts | Scattered, repeat bugs | 07/09: no Escape router, key-repeat (P1) |
| Undo/clipboard/automation | Good core, plugin/clipboard holes | 08: stateless undo no-op, crafted paste (P1) |
| Realtime thread | No allocs found on main paths; burst risk | 01: unbounded detach burst (P1) |
| Perf/scalability | Fine at small scale, quadratic edges | 10: unbounded ingestion (P1) |

## 6. Not checked (consolidated)

Windows/ASIO runtime behaviour; release-profile builds; live-device/listening confirmation for
01/06 aural items (labelled Unknown/Likely in-file); 150%-DPI visual pass (07 Unknowns);
dense-MIDI realtime benchmarks (01 P1 Likely); plugin-by-plugin crash behaviour of third-party
`.clap` binaries (by definition unknowable statically — see 03/10 on isolation).
Agents ran different test subsets; only agent 09 ran the full workspace suite (§4).

## 7. Method note

Each agent was instructed to read every `.rs` file (skim-all, deep-read its lens), cite
`path:line` + reachable path per finding, label Verified/Likely/Unknown, and write only its
own file in this directory. Source was not modified by any agent (`git status` shows only
this new `audit/` directory plus pre-existing untracked items). Agent 05 additionally built
and ran a repro harness (`/tmp/opencode/repro05`, outside the repo).
