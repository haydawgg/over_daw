---
name: daw-stacked-audit
description: Runs a parallel 8-sub-agent read-only codebase audit, fixes up to 8 verified Critical/High bugs with permanent regression tests, and opens a model-attributed stacked Pull Request targeting the current branch. Use when the user asks to run a stacked audit, audit and fix bugs into a PR, or run the next audit wave.
compatibility: opencode
---

Execute an end-to-end **Audit → Fix → Stacked Pull Request** wave on this repository. Follow every step in exact order.

### HARD RULES (Read First)
1. **Model Identity:** Replace `<MODEL_NAME>` everywhere below with your exact model name and version (e.g., `gemini-3-flash`, `claude-haiku-4-5`, `gpt-5-mini`). Use `<model-slug>` (lowercase letters, digits, hyphens only) in the branch name.
2. **Stacked Branching (Never Reset to `main`):** Always branch from the **currently checked-out branch** (`BASE_BRANCH`) and open the PR with `--base "$BASE_BRANCH"`. Running this skill repeatedly automatically stacks PRs (`main` ← PR 1 ← PR 2 ← PR 3).
3. **No Golden Edits:** Never modify any golden corpus file (`*golden*`).
4. **Prove Before Fixing:** Every fix must be backed by a verified code defect and (whenever unit-testable) a failing regression test written *before* the fix.
5. **2-Attempt Circuit Breaker:** If a fix fails to compile, fails tests, or fails clippy after **2 attempts**, revert your uncommitted edits for that bug, add it to `Deferred`, and move to the next bug. Never spiral on one issue.
6. **Fix Cap:** Fix at most the **top 8** highest-severity confirmed bugs per PR so every layer stays small and reviewable.

---

### Step 1: Create Stacked Branch
1. Verify `git status --porcelain` is clean (ignore pre-existing untracked review artifacts if present, do not commit them).
2. Record the current branch and commit, then cut the next branch off it without switching to `main`:
   ```bash
   BASE_BRANCH=$(git branch --show-current)
   BASE_SHA=$(git rev-parse --short HEAD)
   git checkout -b audit/<model-slug>-<YYYYMMDD-HHMM>
   ```
   *(Use the current UTC timestamp for `<YYYYMMDD-HHMM>`.)*

---

### Step 2: Run 8 Parallel Read-Only Sub-Agents
Spawn **8 parallel read-only sub-agents** (one per scope below) against the current branch. Sub-agents must NOT edit files.

1. **Model & Persistence** (`crates/daw-core/`): Save/load mismatches, loop-budget violations, clip trim/resize math, ID overflow.
2. **Engine & RT Safety** (`crates/daw-engine/src/graph.rs`, `clap_host.rs`): Audio-callback allocations/locks/unbounded teardown, sidechain latency mismatch, NaN/buffer bugs.
3. **Warp, Time-Stretch & Cache** (`crates/daw-engine/src/tempo_clip.rs`, `audio_file.rs`, `crates/daw-ui/src/clip_process.rs`, `audio_clip_editor.rs`): Warp-marker rebasing/clearing, `follow_tempo`, `source_window_secs`, stale cache reuse.
4. **Recording & Export I/O** (`crates/daw-ui/src/recording.rs`, `plugin_worker.rs`, `crates/daw-engine/src/export.rs`): Multi-track drain/alignment, failed-take recovery, atomic stem commits, freeze/export tails.
5. **Plugins & Host Sync** (`crates/daw-plugins/`, `crates/daw-ui/src/clap_sync.rs`, `project_files.rs`): Swallowed `state.save` errors, automation overwriting saved presets, parameter bounds.
6. **Undo Funnel & Editing** (`crates/daw-ui/src/piano_roll.rs`, `timeline.rs`, `clipboard.rs`, `main.rs`): State edits bypassing `commit_edit`, loop-cycle bounds, slip/trim/clipboard bugs.
7. **Audio-to-MIDI & Async Media** (`crates/daw-engine/src/audio_to_midi/`, `crates/daw-ui/src/audio_to_midi.rs`, `media.rs`): Empty/corrupt input handling, memory spikes, worker races.
8. **Cross-Feature Seams** (across `crates/`): Undo/Redo during in-flight workers, Freeze + sidechain/tempo/warp, mutating/deleting tracks mid-recording or with open plugin UIs.

**Sub-Agent Output Contract (strict):**
- Return **at most 3** highest-impact bugs. Skip formatting, naming nits, and anything caught by `clippy`.
- Format each finding exactly like this:
  ```text
  - Severity: Critical | High | Medium
  - Location: crates/daw-core/src/model.rs:4550
  - Trigger: Resize a looped clip past 4096 iterations, save, then reload.
  - Impact: Project saves cleanly but fails to reopen (data loss).
  - Fix: Clamp loop iterations on resize and validate loop budgets on save.
  ```

---

### Step 3: Deduplicate & Select Targets (Lead Agent)
1. Merge duplicates across the 8 reports.
2. Open and read the cited `file:line` for every **Critical** (crash, data loss, audio corruption, deadlock) and **High** (broken feature, undo corruption, RT violation) candidate. Drop false positives prevented by upstream guards.
3. Rank the confirmed bugs and select up to **8** to fix (Critical first, then High). Put any remaining confirmed bugs in `Deferred`.

---

### Step 4: Fix Loop (One Bug at a Time)
Repeat this exact loop for each selected bug:

1. **Reproduce first:** Add a minimal permanent regression test using public/reachable APIs and run `cargo test <test_name>`.
   - Confirm it **fails** before your fix.
   - If it passes (not reproducible) and is not a code-only RT/external-CLAP bug, delete the test and drop the finding.
2. **Apply minimal fix:** Preserve all invariants (`commit_edit` undo funnel, `Sync::AUDIO`, lock-free RT audio callback, Windows-safe file ops). Do not refactor unrelated code.
3. **Verify locally:**
   ```bash
   cargo test -p <crate>
   cargo clippy -p <crate> --all-targets -- -D warnings
   ```
   - **Circuit breaker:** If still failing after 2 fix attempts, revert modified files (`git checkout -- .`), delete any new test file you created for this bug, record it under `Deferred` with the reason, and move on.
4. **Commit immediately (stage only the files you changed for this bug):**
   ```bash
   git add <changed files>
   git commit -m "fix(<crate>): <short summary> [<ID>]" \
     -m "Root cause: <1 sentence>" \
     -m "Fix: <1 sentence>" \
     -m "Regression test: <test_name or code-verified>" \
     -m "Model: <MODEL_NAME>"
   ```

---

### Step 5: Mandatory Final Gate
All 4 checks must pass before pushing:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
git diff "$BASE_BRANCH" -- '*golden*'
```
- `git diff "$BASE_BRANCH" -- '*golden*'` must return empty output.
- If `fmt` fails, run `cargo fmt --all` and commit the formatting fix cleanly.

---

### Step 6: Push & Open Stacked Pull Request
1. Ensure `$BASE_BRANCH` exists on `origin` and push the new branch:
   ```bash
   git push -u origin "$BASE_BRANCH"
   git push -u origin HEAD
   ```
2. Write the PR description to `.pr_body.md` using this exact template:

```markdown
## Model Attribution
- **Audited & Fixed By:** `<MODEL_NAME>`
- **Committed By:** `<MODEL_NAME>`
- **Branch:** `<branch_name>`
- **Stacked On (Base):** `<BASE_BRANCH>` (`<BASE_SHA>`)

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
- Golden corpus diff vs `<BASE_BRANCH>`: Clean
```

3. Create the stacked PR targeting `$BASE_BRANCH`, then delete `.pr_body.md`:
   ```bash
   gh pr create --base "$BASE_BRANCH" --title "[Audit Fix] <MODEL_NAME>: <N> Critical, <M> High fixes" --body-file .pr_body.md
   rm -f .pr_body.md
   ```

---

### FINAL CHECKLIST (Do Not Skip)
- `<MODEL_NAME>` appears in the branch name, every commit footer (`Model: <MODEL_NAME>`), the PR title, and the PR body.
- PR targets `$BASE_BRANCH` (stacked cleanly on the branch you started from) and stays checked out on the new branch for the next wave.
- `.pr_body.md` is deleted and no stray untracked files were committed.
- Reply with only the **PR URL**, the **stacked base branch**, and a **5-bullet summary** of the highest-impact fixes.
