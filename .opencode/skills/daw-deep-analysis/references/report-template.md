# Deep analysis report template

Write to `audit/DEEP_ANALYSIS.md` by default (dated filename if one already
exists; never overwrite `audit/AUDIT_FINDINGS.md` unless asked). Match the
tone of `audit/AUDIT_FINDINGS.md`: prioritised, file-anchored, imperative, no
filler.
Delete template guidance in brackets before saving.

---

# OverDAW Deep Analysis — YYYY-MM-DD

- **Mode / scope:** [full | crate:X | subsystem:Y | diff vs REF | verify]
- **Tree:** [commit SHA + short subject; `git status` clean/dirty summary]
- **Commands run:** [exact fmt/clippy/test commands + scope + pass/fail, or "none — see Not checked"]
- **Metrics:** [`scripts/metrics.ps1` output appended at the end]

## Executive summary

[≤10 lines: overall health in one sentence; the top 3 risks; the single most
important next fix. Name subsystems as healthy/unhealthy explicitly.]

## Findings

Ordered P0 → P3. One block per finding:

### P<N> — [short imperative title]

- **Where:** `crates/.../file.rs:line` (and any second site)
- **Confidence:** Verified | Likely | Unknown — [how you know: read the code / ran X / needs a listen or device]
- **Reachable path:** [user action / input / call chain that reaches it]
- **Impact:** [what the user loses: take, project edits, audio glitch, tempo shift, crash…]
- **Fix direction:** [concrete change + how to prove it: test to add/run, manual scenario, numeric example]

Severity guide: **P0** data loss, crash, or real-time-thread violation ·
**P1** wrong audio/timing/recording behaviour or lost edits ·
**P2** confusing UX, perf cliff, untested risky area ·
**P3** polish / tech-debt (listed last, grouped briefly if there are many).

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Real-time thread & engine | Healthy / At risk / Broken / Not checked | [evidence pointer] |
| Timing & tempo | … | |
| CLAP & built-in plugins / PDC | … | |
| Recording, export & file safety | … | |
| Persistence & formats | … | |
| DSP correctness | … | |
| UI focus, shortcuts & DPI | … | |
| Undo / clipboard / automation | … | |
| Perf & scalability | … | |
| Tests & CI | … | |

## Prior audit re-verification

[Only if `AUDIT_FINDINGS.md` exists or mode is `verify`. One line per prior
item: **Done** / **Still open** / **Regressed** / **Obsolete** + current
`path:line` evidence. Items marked Done get one line of proof, not zero.]

## Recommended sequence

[Ordered fix batches: what to do first and why, what can wait, what needs a
human ear/device check. Call out any refactor whose blast radius is large
(e.g. splitting a god-file) and sequence it after the bug fixes it enables.]

## Not checked

[Explicit list: scope excluded, commands not run and why, anything needing a
listening/device/manual DAW pass, feature-gated code not compiled. An empty
section must say "Nothing in scope was left unchecked."]

## Appendix — metrics

[Paste `scripts/metrics.ps1` output verbatim.]
