---
name: Audit Fix PR
description: Run an end-to-end Audit → Fix → Pull Request workflow on this repository. Spawns 8 parallel read-only audit sub-agents (model/persistence, engine RT safety, warp/tempo/cache, recording/export I/O, plugins/host sync, undo/edit funnel, audio-to-MIDI/async media, cross-feature seams), deduplicates and verifies findings, fixes up to 8 top-severity bugs with failing regression tests and a 2-attempt circuit breaker, passes the fmt/clippy/test/golden gates, then pushes a branch and opens a PR with a scoreboard. Invoke explicitly with `@audit-fix-pr`; never auto-start this workflow.
metadata:
  opencode/autoinvoke: false
---

# Audit → Fix → Pull Request

Run an end-to-end **Audit → Fix → Pull Request** workflow on this repository. Follow every step in exact order.

## Preflight (do this before Step 1)

1. **Fill in identity.** Replace `<MODEL_NAME>` everywhere with your exact model name and version (e.g. `gemini-3-flash`, `claude-haiku-4-5`, `gpt-5-mini`). Use `<model-slug>` (lowercase, hyphens only — replace dots/spaces) in the branch name. Record both values and reuse them in every commit, the PR title, and the PR body.
2. **Clean-tree guard.** Run `git status --porcelain`. If non-empty, stop and ask the user how to handle the uncommitted work. Never let the circuit breaker's `git checkout -- .` destroy user changes.
3. **Base guard.** Confirm you are on `main`, the tree is clean, and `git fetch origin` + `git pull --ff-only` succeeds. If not, stop and report.
4. **Tooling guard.** Confirm `gh auth status` is green and the Rust toolchain + clippy are installed.
5. **Shell note (Windows).** The commands below are POSIX. Run them in Git Bash/WSL, or translate carefully for PowerShell (`$(date +%Y%m%d-%H%M)` → `Get-Date -Format 'yyyyMMdd-HHmm'`; `rm -f` → `Remove-Item -Force -ErrorAction SilentlyContinue`; backslash line continuations → one line or backticks). Do not change command semantics.

## HARD RULES (Read First)

1. **Model Identity:** Replace `<MODEL_NAME>` everywhere below with your exact model name and version (e.g. `gemini-3-flash`, `claude-haiku-4-5`, `gpt-5-mini`). Use `<model-slug>` (lowercase, hyphens only) in the branch name.
2. **No Golden Edits:** Never modify any golden corpus file (`*golden*`).
3. **Prove Before Fixing:** Every fix must be backed by a verified code defect and (whenever unit-testable) a failing regression test written *before* the fix.
4. **2-Attempt Circuit Breaker:** If a fix fails to compile, fails tests, or fails clippy after **2 attempts**, immediately run `git checkout -- .`, move that bug to `Deferred`, and continue to the next bug. Never spiral on one issue.
5. **Fix Cap:** Fix at most the **top 8** highest-severity confirmed bugs so every commit stays clean and minimal.

---

## Step 1: Create Branch

Run from a clean, up-to-date `main`:

```bash
git checkout main
git checkout -b audit/<model-slug>-$(date +%Y%m%d-%H%M)
```

Record `BASE_SHA=$(git rev-parse --short HEAD)`.

---

## Step 2: Run 8 Parallel Read-Only Sub-Agents

Spawn **8 parallel read-only sub-agents** — one per scope below. Launch all 8 in a single batch; do not run them sequentially. Sub-agents must NOT edit files, must not run mutating git commands, and must report only.

1. **Model & Persistence** (`crates/daw-core/`): Save/load mismatches, loop-budget violations, clip trim/resize math, ID overflow.
2. **Engine & RT Safety** (`crates/daw-engine/src/graph.rs`, `clap_host.rs`): Audio-callback allocations/locks/unbounded teardown, sidechain latency mismatch, NaN/buffer bugs.
3. **Warp, Time-Stretch & Cache** (`crates/daw-engine/src/tempo_clip.rs`, `audio_file.rs`, `crates/daw-ui/src/clip_process.rs`, `audio_clip_editor.rs`): Warp-marker rebasing/clearing, `follow_tempo`, `source_window_secs`, stale cache reuse.
4. **Recording & Export I/O** (`crates/daw-ui/src/recording.rs`, `plugin_worker.rs`, `crates/daw-engine/src/export.rs`): Multi-track drain/alignment, failed-take recovery, atomic stem commits, freeze/export tails.
5. **Plugins & Host Sync** (`crates/daw-plugins/`, `crates/daw-ui/src/clap_sync.rs`, `project_files.rs`): Swallowed `state.save` errors, automation overwriting saved presets, parameter bounds.
6. **Undo Funnel & Editing** (`crates/daw-ui/src/piano_roll.rs`, `timeline.rs`, `clipboard.rs`, `main.rs`): State edits bypassing `commit_edit`, loop-cycle bounds, slip/trim/clipboard bugs.
7. **Audio-to-MIDI & Async Media** (`crates/daw-engine/src/audio_to_midi/`, `crates/daw-ui/src/audio_to_midi.rs`, `media.rs`): Empty/corrupt input handling, memory spikes, worker races.
8. **Cross-Feature Seams** (across `crates/`): Undo/Redo during in-flight workers, Freeze + sidechain/tempo/warp, mutating/deleting tracks mid-recording or with open plugin UIs.

### Sub-Agent Output Contract (strict)

- Return **at most 3** highest-impact bugs. Skip formatting, naming nits, and anything caught by `clippy`.
- Use this exact format for each finding (example shown):
  ```text
  - Severity: Critical | High | Medium
  - Location: crates/daw-core/src/model.rs:4550
  - Trigger: Resize a looped clip past 4096 iterations, save, then reload.
  - Impact: Project saves cleanly but fails to reopen (data loss).
  - Fix: Clamp loop iterations on resize and validate loop budgets on save.
  ```

---

## Step 3: Deduplicate & Select Targets (Lead Agent)

1. Merge duplicates across the 8 reports.
2. Open and read the cited `file:line` for every **Critical** (crash, data loss, audio corruption, deadlock) and **High** (broken feature, undo corruption, RT violation) candidate. Drop false positives prevented by upstream guards.
3. Rank the confirmed bugs and select up to **8** to fix (Critical first, then High). Put any remaining confirmed bugs in your `Deferred` list.

---

## Step 4: Fix Loop (One Bug at a Time)

Repeat this exact loop for each selected bug:

1. **Reproduce first:** Add a minimal permanent regression test using public/reachable APIs and run `cargo test <test_name>`.
   - Confirm it **fails** before your fix.
   - If it passes (not reproducible) and is not a code-only RT/external-CLAP bug, delete the test and drop the finding.
2. **Apply minimal fix:** Keep all invariants intact (`commit_edit` undo funnel, `Sync::AUDIO`, lock-free audio callback, Windows-safe file renames). Do not refactor unrelated code.
3. **Verify locally:** Run:
   ```bash
   cargo test -p <crate>
   cargo clippy -p <crate> --all-targets -- -D warnings
   ```
   - **Circuit breaker:** If still failing after 2 fix attempts, run `git checkout -- .`, add the bug to `Deferred` with the reason, and move to the next bug.
4. **Commit immediately (1 commit per bug):**
   ```bash
   git add -A
   git commit -m "fix(<crate>): <short summary> [<ID>]" \
     -m "Root cause: <1 sentence>" \
     -m "Fix: <1 sentence>" \
     -m "Regression test: <test_name or code-verified>" \
     -m "Model: <MODEL_NAME>"
   ```

---

## Step 5: Mandatory Final Gate

Run all 4 checks before pushing. Every check must pass:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
git diff main -- '*golden*'
```

- `git diff main -- '*golden*'` must return empty output.
- If `fmt` fails, run `cargo fmt --all` and amend/commit cleanly.

---

## Step 6: Push & Open Pull Request

1. Push your branch: `git push -u origin HEAD`
2. Write the PR description to a temporary file `.pr_body.md` using this exact template:

```markdown
## Model Attribution
- **Audited & Fixed By:** `<MODEL_NAME>`
- **Committed By:** `<MODEL_NAME>`
- **Branch:** `<branch_name>`
- **Base Commit:** `<BASE_SHA>`

## Audit Scoreboard
| Severity | Found (Raw) | Verified | Fixed in PR | Deferred | Regression Tests Added |
|---|---:|---:|---:|---:|---:|
| Critical | | | | | |
| High | | | | | |
| Medium | | | | | |
| **Total** | | | | | |

## Fixed Issues
| ID | Severity | Location | Root Cause | Fix Summary | Regression Test | Commit |
|---|---|---|---|---|---|---|
| C-01 | Critical | `file:line` | ... | ... | `test_name` | `sha` |

## Deferred / Skipped
- `<ID>` (`<Severity>`): `<file:line>` — <reason>

## Verification Gate
- `cargo fmt --all -- --check`: PASS
- `cargo clippy --workspace --all-targets -- -D warnings`: PASS
- `cargo test --workspace`: PASS (`<passed>` passed, `<failed>` failed, `<ignored>` ignored)
- Golden corpus diff: Clean
```

3. Create the PR and delete the temp file:
```bash
gh pr create --title "[Audit Fix] <MODEL_NAME>: <N> Critical, <M> High fixes" --body-file .pr_body.md
rm -f .pr_body.md
```

---

## FINAL CHECKLIST (Do Not Skip)

- `<MODEL_NAME>` appears in the branch name, every commit footer (`Model: <MODEL_NAME>`), the PR title, and the PR body.
- `.pr_body.md` is deleted and `git status` is clean.
- Reply with only the **PR URL** and a **5-bullet summary** of the highest-impact fixes.
