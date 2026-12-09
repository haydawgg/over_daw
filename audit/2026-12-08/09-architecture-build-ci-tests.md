# OverDAW Deep Analysis 09 — Architecture, dependencies, build & test health

- **Mode / scope:** subagent 09/10, lens = checklists Phase 1+2 (crate map vs reality,
  dependency direction, god-files with proven mechanisms, build/test/CI health,
  feature matrix, test counts/gaps, dead code/unused deps, `scripts/`+`plugins/`,
  cross-crate duplication). Read-only except this file; `cargo` writes to `target/` only.
- **Tree:** HEAD `9dbdb8e59594c3325d314dfade41f69d63285ca0`
  ("Review fixes: contain status pill width, viewport-based dialog scroll heights").
  `git status --porcelain -u` at start and end: no tracked modifications; only untracked
  `.opencode/skills/daw-deep-analysis/**` (SKILL.md + 3 references + metrics.ps1) and
  root `DEEP_ANALYSIS-2026-12-08*.md` (3 files, pre-existing, not trusted/overwritten).
  Plus this report under `audit/2026-12-08/` (created by this audit).
- **Toolchain actually used:** `cargo`/`rustc` are **not on the default PATH** in this
  shell (first attempt: `cargo: command not found`, exit 127). All green runs below used
  `export PATH="$HOME/.cargo/bin:$PATH"` → `cargo 1.100.1 (3acc79c0c 2026-11-05)`,
  `rustc 1.100.1 (20ddd0171 2026-11-25)`. No `rust-toolchain.*` file pins this — see F‑P2‑4.

## Files read (count honestly)

- **60/60 `.rs` under `crates/*/src` skimmed** (the brief said 56; reality is 60:
  daw-core 10, daw-engine 14, daw-ui 26, daw-plugins 9, overdaw-clap 1; 47,419 lines total).
  Skim = module doc + pub surface + test/lock/unwrap counts per file via script, then
  targeted deep reads where this lens needs them.
- **Deep-read:** all 6 Cargo manifests (root + 5 crates), `crates/daw-core/src/lib.rs`,
  `crates/daw-engine/src/lib.rs`, `crates/daw-plugins/src/lib.rs` (head+tests),
  `crates/overdaw-clap/src/lib.rs` (whole, 6 lines), `.github/workflows/ci.yml` (whole),
  `.opencode/skills/daw-deep-analysis/references/{architecture-map,checklists,report-template}.md`,
  all 3 `scripts/*`, `plugins/README.md`, `plugins/free-clap-plugins.json` (17 entries, parsed),
  and mechanism sections of the god-files (`timeline.rs`, `piano_roll.rs`, `graph.rs`,
  `model.rs`, `main.rs`, `clap_host.rs`, `theme.rs`) plus every duplication pair cited below.
- **Not** deep-read line-by-line: the other ~45 mid-size `.rs` files (skim + grep evidence only).

## Executive summary (≤10 lines)

Build health is genuinely green as far as it goes: fmt, clippy `-D warnings`, and all
215 runnable workspace tests pass, and every non-default feature at least
`cargo check`s on Linux. The risk is what is *not* exercised: CI never compiles a
feature, a release/cdylib, or a pinned toolchain, and 8 high-risk files have zero tests.
Architecture is directionally clean (acyclic, daw-core has no driver/UI deps) but
encapsulation is nominal — daw-engine publishes every module and daw-ui reaches into
`clap_host` internals at 16 sites, while `DawApp` is a god-struct mutated from 13 files.
The one concrete audio-safety duplication is `sanitize_sample`: decode clamps ±16,
CLAP output does not clamp at all. Fix that first, then close the CI/test blind spots.

## Crate / dependency diagram — as-is vs intended

Intended (architecture-map.md:8-14, `daw-core/src/lib.rs:4-6`): core pure →
engine → ui; plugins leaf used by engine and by the overdaw-clap shim only.

As-is (verified from the 6 manifests + `cargo metadata --no-deps`, exit 0; actual imports grepped):

```
daw-ui ──► daw-engine ──► daw-core        (serde, serde_json[tests+model], midly, tempfile, same-file)
  │            │  ▲
  │            │  └──── daw-plugins (leaf: clack-plugin/ext only)   engine loads builtins:
  │            │        clap_host.rs:275,283-292 (OverDawEntry, DELAY_ID/REVERB_ID, fully_wet_state)
  ├──► daw-core (direct: model/time/command/file_io)
  └──► eframe/egui, rtrb, rfd, tempfile, serde[_json]
overdaw-clap ──► daw-plugins (+ clack-plugin)   [cdylib, 6-line shim: lib.rs:6 export macro]
daw-plugins ──► (nothing internal)  daw-core ──► (nothing internal)
```

Deviations from intended, with evidence:

1. **daw-engine publishes everything.** `crates/daw-engine/src/lib.rs:5-16` declares
   `pub mod audio_edit/audio_file/audio_input/clap_host/export/fx/graph/host/metronome/
   midi_in/sequencer/synth` (only `tempo_clip` is private, re-exported at :45). The curated
   root re-exports (:19-45) are therefore optional, and daw-ui uses the long path
   `daw_engine::clap_host::…` at **16 sites** (`engine_commands.rs:4,193`,
   `plugin_worker.rs:96,190,202`, `clap_sync.rs:9`, `clap_ui.rs:10,47,219,363`,
   `main.rs:401,772`, `project_files.rs:1126,1170`, `track_inspector.rs:4,355`,
   `recording.rs:10`) for symbols never re-exported at the root
   (`ClapTrackCommand`, `ClapPluginRole`, `LoadedClapPlugin`, `builtin_clap_plugins`,
   `is_builtin_bundle`, `BUILTIN_BUNDLE_PATH`, `builtin_return_effect`,
   `scan_clap_plugins_in`, `clap_bundle_paths`, `ClapPluginGarbage`).
   Renaming any `clap_host` internal breaks the UI; there is no API boundary to defend.
2. **daw-core is driver/UI-free but not dependency-pure.** `crates/daw-core/Cargo.toml`
   pulls `serde, serde_json, midly, tempfile, same-file`; `cargo tree -p daw-core` shows
   `midly → rayon → crossbeam-*` transitively. The `lib.rs:4-6` claim ("zero audio-driver
   or UI dependencies") is literally true — imports in core are only
   `std/core/serde/serde_json/midly/tempfile/same_file` (grepped) — but `file_io.rs:9,20,51`
   drags filesystem deps into every core consumer, and consumers reach it as
   `daw_core::file_io::{AtomicFile,write_atomically,paths_refer_to_same_file}`
   (`daw-engine/src/export.rs:6`, `daw-ui/src/plugin_worker.rs:228`,
   `daw-ui/src/app_settings.rs:123`, `daw-ui/src/project_files.rs:4`) because
   `file_io` is a `pub mod` (`daw-core/src/lib.rs:9`) with no root re-export.
3. **engine → plugins coupling is by design but one-way-hard:** daw-engine cannot be
   embedded/used without the built-in plugin crate (normal dep, `clap_host.rs:275` loads
   `daw_plugins::OverDawEntry` in-process). No cycle (plugins depends on nothing internal);
   flagged as coupling, not a violation. daw-ui correctly does **not** depend on
   daw-plugins directly — checked OK.
4. No dependency cycles, no ui→plugins, no core→engine/ui, no plugins→engine/core
   (manifests + import grep). DAG as intended in direction; only the *surface* is wider
   than intended (points 1-2).

## Build / test results (exact commands, exit, scope/duration)

All runs with `PATH="$HOME/.cargo/bin:$PATH"`, cwd `/home/haydend/over_daw`, tracked tree
unchanged. Durations are incremental/cache-warm (`target/` pre-populated; other audits ran
concurrently — one run printed "Blocking waiting for file lock on package cache"), so
treat durations as lower bounds; exit codes and test execution are real (cargo fingerprint
validates sources).

| # | Command (exact) | Exit | Duration / scope | Tail evidence |
|---|---|---|---|---|
| 1 | `cargo fmt --all -- --check` | **0** | 0.39s, whole workspace | (no diff output) |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | **0** | 0.26s (cached) | `Finished dev profile … in 0.23s` |
| 3 | `cargo test --workspace` | **0** | 1.27s wall; test exec: core 0.05s, engine 0.46s, plugins 0.27s, ui 0.16s | core 56 passed; engine 80 passed **1 ignored**; plugins 12 passed; ui 67 passed; overdaw-clap 0; doc-tests 0×3 suites |
| 4 | `cargo check -p daw-engine --features realtime` (and separately `realtime-dbus`, `jack`, `pipewire`, `asio`) | **0 each** | 0.34–0.77s each | `Finished dev profile` each time |
| 5 | `cargo check -p daw-engine --all-features` | **0** | 0.40s | `Finished … in 0.40s` |
| 6 | `cargo check -p daw-ui --all-features` | **0** | 1.70s | checked cpal/daw-engine/daw-ui |
| 7 | `cargo clippy -p daw-engine --all-features --all-targets -- -D warnings` | **0** | 0.99s | `Finished … in 0.99s` |
| 8 | `cargo build -p overdaw-clap` | **0** | 0.43s | produced `target/debug/liboverdaw_clap.so` (12M) |
| 9 | `cargo tree -d`; `cargo tree -p daw-core`; `cargo metadata --no-deps --format-version 1` | **0** | — | duplicate-version tree (bitflags 1.3.2+2.13.2, rustix, calloop — all transitive, none workspace-direct); metadata: 5 members, `rust_version=None` for every package |
| 10 | `sh -n scripts/build-overdaw-clap.sh` | **0** | — | syntax OK |
| 11 | `python3 -m json.tool plugins/free-clap-plugins.json` | **0** | — | valid JSON, 17 plugin entries |
| 12 | `pwsh -NoProfile -File scripts/install-free-clap-plugins.ps1 -List` (Linux pwsh) | **1** | — | fails at :34 `Join-Path $env:LOCALAPPDATA … cannot bind … null` — script is Windows-only by design (README), **not** counted as a product failure; Windows behaviour Not checked |

First-ever attempt without the PATH fix: exit 127 (`cargo: command not found`) — environment
note only, not a repo finding. **No check above was claimed without running it.** Release
profile, MSRV/older toolchain, macOS, Windows linking, and real-device tests were not run
(see Not checked).

### vs `.github/workflows/ci.yml`

CI (`.github/workflows/ci.yml:30-32`) runs exactly commands 1–3 above on
`ubuntu-latest` + `windows-latest`, stable floating toolchain (`dtolnay/rust-toolchain@stable`
with rustfmt+clippy components), Linux apt deps `libasound2-dev libudev-dev libxkbcommon-dev`,
`Swatinem/rust-cache@v2`. Local parity confirmed for the default feature set. Gaps vs local
reality are findings F‑P2‑4/F‑P2‑5 below: CI enables **no** features, builds no release/
cdylib, pins no toolchain/MSRV, and never runs `cargo test --doc` explicitly (workspace test
includes doc-tests, but there are 0 doc examples in the tree — grepped `` ``` ``: none).

## Test counts per crate/file

Counted with `grep -c '#\[test\]'` per file (216 total `#[test]` attrs; 215 run, 1 ignored).
No `tests/` integration-test dirs, no benches/examples anywhere (`find` verified).

| Crate | #[test] | Run result | Files with 0 tests (prod lines) |
|---|---|---|---|
| daw-core | **56** | 56 passed | `lib.rs` (43, re-exports only — benign) |
| daw-engine | **81** | 80 passed, 1 ignored (`audio_input.rs:465` "opens the default audio input device") | **`host.rs` (288)**, `lib.rs` (45, benign) |
| daw-plugins | **12** | 12 passed | `chorus.rs`(107) `delay.rs`(118) `drums.rs`(357) `keys.rs`(234) `reverb.rs`(172) — but all 6 kernels *are* covered indirectly from `lib.rs` tests (see below) |
| daw-ui | **67** | 67 passed | **`audio_settings.rs`(254) `capture.rs`(120) `clap_sync.rs`(308) `command_palette.rs`(242) `keyboard_input.rs`(339) `media.rs`(310) `midi_input.rs`(65) `plugin_worker.rs`(231) `status_bar.rs`(367) `tempo_lane.rs`(265) `track_inspector.rs`(674)** |
| overdaw-clap | **0** | 0 tests (build verified #8) | `lib.rs` (6, shim — benign) |
| **Total** | **216** | **215 passed, 0 failed, 1 ignored** | 19 files with zero `#[test]` |

Per-file counts (nonzero): core — `model.rs` 30, `time.rs` 8, `tempo.rs` 7, `history.rs` 3,
`command.rs` 2, `midi.rs` 2, `shared.rs` 2, `file_io.rs` 1, `intervals.rs` 1.
Engine — `graph.rs` 24, `export.rs` 10, `sequencer.rs` 9, `clap_host.rs` 8, `fx.rs` 7,
`audio_edit.rs` 6, `synth.rs` 4, `audio_file.rs` 4, `metronome.rs` 3, `audio_input.rs` 3,
`tempo_clip.rs` 2, `midi_in.rs` 1. Plugins — `lib.rs` 8, `dsp.rs` 2, `compressor.rs` 1,
`framework.rs` 1. UI — `timeline.rs` 18, `piano_roll.rs` 13, `theme.rs` 9, `clipboard.rs` 5,
`main.rs` 4, `transport.rs` 4, `mixer.rs` 3, `engine_commands.rs` 2, `project_files.rs` 2,
`recording.rs` 2, `app_settings.rs`/`clap_ui.rs`/`clip_edit.rs`/`clip_process.rs`/
`track_render.rs` 1 each.

High-risk gaps paired with the failure they would miss — see F‑P2‑3. Note daw-plugins
per-kernel files look uncovered but `daw-plugins/src/lib.rs` tests exercise every kernel
(chorus dry/wet :299, compressor gain :312, GM drums+no-alloc, fm_keys polyphony,
reverb+delay tail), so plugins coverage is adequate for kernels; the gap is engine/ui glue.

## Cross-crate duplication pairs (with drift evidence)

| # | Logic | Sites (path:line) | Same or drifted? |
|---|---|---|---|
| D1 | `sanitize_sample` (non-finite→0) | `daw-engine/src/audio_file.rs:226-233` vs `daw-engine/src/clap_host.rs:1665-1667` | **DRIFTED (verified):** decode clamps finite to ±16.0; CLAP output passes any finite value through unbounded. Same name, different contract → F‑P1‑1 |
| D2 | `db_to_gain`/`gain_to_db` | `daw-plugins/src/dsp.rs:6-13` vs `daw-ui/src/mixer.rs:1353-1366` (+ inline reimplementations `mixer.rs:1316,1481,1557`, `status_bar.rs:262`) | **DRIFTED semantics:** plugins: `gain.max(1e-9).log10()*20`, unclamped, no silence special-case (≈−180 dB floor). Mixer: clamps to −60…+3.5 dB, `db_to_gain(≤−60)=0.0`, `gain_to_db(0)=−60`. Different domains (plugin LEVEL param vs fader), but identical names invite the wrong reuse |
| D3 | smoothing coefficient `1−exp(−1/τ·sr)` | `daw-engine/src/fx.rs:560-563`, `daw-engine/src/synth.rs:517-520` (identical `compute_smooth_coeff`), `daw-engine/src/graph.rs:1570-1573` (`compute_gain_smooth_coeff`, τ hardcoded 0.01s), `daw-plugins/src/dsp.rs:28-30` (`smoothing_coefficient`) | Formula same; guard differs: engine `τ_samples.max(1.0)` vs plugins `seconds.max(1e-5)` before ×sr. Two identical copies in one crate is pure duplication |
| D4 | MIDI note → Hz | `daw-engine/src/synth.rs:67-68` (`midi_note_to_freq`, f64, u8) vs `daw-plugins/src/dsp.rs:16-17` (`midi_to_hz`, f32, fractional keys) | Same formula `440·2^((n−69)/12)`, different types — benign today; a tuning change (A4) must be made twice |
| D5 | volume/pan sanitize (clamp 0…1.5 / −1…1, non-finite→0.8/0.0) | `daw-core/src/model.rs:1024,1054-1061` (master non-finite→`default_master_volume()`=0.8 at :864) vs `daw-engine/src/graph.rs:1539-1553` (`sanitize_volume`/`sanitize_pan`) | Currently **consistent** (same ranges and 0.8 fallback — verified); duplicated literals `1.5`/`0.8` in two crates with no shared constant |
| D6 | clip source window `(offset_secs·rate, source_duration·rate)` | `daw-ui/src/clip_process.rs:79-84` vs `daw-engine/src/tempo_clip.rs:29-33` | Near-identical formula; UI alone does `offset_secs.max(0.0)` (:80), engine relies on float→usize saturation. A rounding/offset fix in one silently misses the other (reverse/normalize vs tempo-stretch paths) |
| D7 | Ctrl+wheel zoom around pointer | `daw-ui/src/piano_roll.rs:1209-1231` vs `daw-ui/src/timeline.rs:3001-3039` | **DRIFTED:** px/beat clamp `32.0…240.0` (piano) vs `0.01…160.0` (timeline); anchor stored as float offset (piano) vs rounded tick `left_tick.max(0).round() as u64` (timeline :3038). Same gesture, different limits/rounding per editor |
| D8 | count-in beats remaining | `daw-engine/src/metronome.rs:113-118` (`count_in_beats_left`, sample-based) vs `daw-ui/src/recording.rs:140-167` (UI clock fallback `bpm_at_tick(start_tick)`) | Documented fallback (:149-151 "Prefer the engine's count…"), but fallback uses only the start-tick BPM — a tempo change during count-in is invisible to the UI flash/count until engine telemetry arrives (`recording.rs:176-188` repeats the same beat_secs formula) |
| D9 | tick↔sample wrappers | `daw-core/src/time.rs:201,216` (free fns) → `daw-core/src/tempo.rs:174,185,199` (methods delegate) → `daw-engine/src/sequencer.rs:22-24` **and** `:530-532` (two identical `tick_to_sample` wrappers on `AudioRenderContext` and `Sequencer`) | Delegation chain is clean/single-source in core (checked OK); the duplicated sequencer wrapper pair is cosmetic duplication |
| D10 | BPM clamping | single source `daw-core/src/time.rs:176-181` `clamp_bpm`, used at every entry (`model.rs:1010,1561`, `tempo.rs:28,96`, `midi.rs:94,191`, `sequencer.rs:127`); UI only references imported `MIN_BPM/MAX_BPM` (`transport.rs:532`, `tempo_lane.rs:42,106,201`) | **Checked OK — no duplication.** This is the pattern D1–D8 should follow |
| D11 | automation `value_at` | `daw-core/src/command.rs:93-99` (`ParamAutomation::value_at`) and `daw-core/src/model.rs:695-698` (`AutomationLane::value_at`) both delegate to `automation_value` | Checked OK (wrappers, not copies) |

## Findings (P0 → P3)

Severity per template: P0 data-loss/crash/RT violation · P1 wrong audio/timing/behaviour ·
P2 confusing UX/perf cliff/untested risky area · P3 polish/tech-debt.

### P1 — Unify `sanitize_sample`: CLAP output is unbounded while decoded audio is clamped ±16

- **Where:** `crates/daw-engine/src/audio_file.rs:226-233` (`clamp(-16.0, 16.0)`, non-finite→0)
  vs `crates/daw-engine/src/clap_host.rs:1665-1667` (non-finite→0 only), used at
  `clap_host.rs:1555,1561-1562`.
- **Confidence:** Verified (code read, both sites) for the divergence; Likely for audible impact.
- **Reachable path:** scan+load any third-party CLAP effect/instrument (core feature,
  `clap_ui.rs` rack) whose `process()` emits large finite samples → `process_block`
  (`clap_host.rs:1455`) passes them into the track graph; only the master stage soft-clips
  (`graph.rs:1089-1090`, and that is bypassable via `disable_output_soft_clip` :983 for
  export). Feedback delay/reverb lines downstream store the unbounded values before any clip.
- **Impact:** a misbehaving/buggy plugin can poison tails with huge finite energy
  (clicks, stuck feedback) that the decode path would have bounded at ±16; the two paths
  disagree on what "sanitized" means, so fixing one (a past bug class in checklist §6
  "single NaN must not poison lines") does not fix the other.
- **Fix direction:** one shared helper (e.g. in `daw-engine/src/fx.rs` or `daw_core::command`)
  with one contract, called from both sites; add a test feeding `1e30`/`±inf` through a test
  CLAP effect (pattern exists: `clap_host.rs:2497-2534` test FX) asserting bounded output.
  Proof: `cargo test -p daw-engine sanitize` style test + existing 24 graph tests still pass.

### P2 — daw-engine has no API boundary: every module is `pub`, daw-ui bypasses its own re-exports

- **Where:** `crates/daw-engine/src/lib.rs:5-16` (all `pub mod`), curated re-exports :19-45;
  16 `daw_engine::clap_host::` sites in daw-ui listed in the diagram section above.
- **Confidence:** Verified (manifests + grep).
- **Reachable path:** any future engine refactor (rename/split `clap_host.rs`, hide
  `LoadedClapPlugin`) breaks daw-ui in 6 files; conversely several root re-exports are
  unused by the only consumer — `StereoDelay/StereoReverb/StereoSvfFilter`, `Sequencer`,
  `AudioRenderContext`, `NoteSink`, `MAX_VOICES`, `ClapAudioNode`, `ClapPluginRack`,
  `scan_clap_plugins`, `write_audio_buffer_wav`, `decode_audio_bytes`, `parse_midi_bytes`
  have **0 occurrences in daw-ui** (counted; several are used internally via `crate::`).
  They are public API surface with no in-workspace consumer defending them.
- **Impact:** encapsulation theatre — "must go through public APIs" (architecture-map.md:14)
  is unenforceable; dead public surface will rot or silently constrain refactors.
- **Fix direction:** make engine modules `pub(crate)` except the re-exported types; add the
  missing root re-exports (`ClapTrackCommand`, `ClapPluginRole`, `LoadedClapPlugin`,
  `builtin_*`, `is_builtin_bundle`, `scan_clap_plugins_in`, `clap_bundle_paths`,
  `ClapPluginGarbage`, `BUILTIN_BUNDLE_PATH`) so ui stops using long paths; delete or
  `#[doc(hidden)]` unused re-exports. Proof: `cargo check --workspace` + grep
  `daw_engine::clap_host` in daw-ui returns 0.

### P2 — God-struct + scattered focus/Escape: `DawApp` mutated from 13 files, `EditorFocus` assigned inline ~30×

- **Where:** struct `crates/daw-ui/src/main.rs:162` (~60 fields); `impl DawApp` in
  `main.rs:258` plus clip_process:117, command_palette:49, recording:94, media:98,
  track_render:71, keyboard_input:8, clap_sync:15, audio_settings:10, clap_ui:63,
  project_files:187, status_bar:51, track_inspector:12. Focus enum `main.rs:64`;
  inline `*editor_focus = EditorFocus::Timeline` at `timeline.rs:397,448,464,808,888,1011,
  1272,1292,1342,1387,1428,2327,2334,2357,2438,3511,4263` and PianoRoll assignments at
  `piano_roll.rs:382,401,418,525,558,597,628,683,775,1166` (+ a `focus_piano_roll` helper
  at :2535 that most sites bypass). Escape handled independently at
  `keyboard_input.rs:68` (panic-all-notes), `main.rs:1230,1665`, `mixer.rs:358`,
  `timeline.rs:958,2780,2841` — there is no `route_escape` (grep: absent).
- **Confidence:** Verified for scatter; Likely for user impact (shortcut-to-wrong-pane bugs
  are exactly checklist §7's invariant list).
- **Reachable path:** `main.rs:1378` calls `handle_keyboard_input` **before** the editors
  draw (:2052 timeline, :2387 piano roll), and it uses non-consuming `key_pressed(Escape)`
  (:68) — so one Escape press is seen by the global handler *and* later by whichever
  rename/dialog checks it that frame. Renames are triplicated in timeline
  (track/clip/marker state fields `timeline.rs:269-274`, cancel checks :958/:2780/:2841).
  Adding a focus side-effect (e.g. releasing held QWERTY notes on focus loss) requires
  editing every inline assignment — the ones missed become the bug.
- **Impact:** wrong-pane Delete/typing, double-handled Escape, stale focus after
  New/Open (checklist §7 items) — each fix must be re-applied at N sites inside
  5650/3441-line files; piano_roll alone suppresses `too_many_arguments` at 9 fns
  (:278,1274,1429,1481,1927,1984,2262,2382,2583) passing the whole editor state around.
- **Fix direction:** single `set_editor_focus()` on DawApp used by all sites; central
  Escape routing consumed once per frame (innermost dialog → editor → transport);
  extract timeline rename flows into one helper. Proof: new tests pressing Escape during
  each rename/dialog asserting exactly one consumer acts; grep `EditorFocus::` assignments
  collapses to the setter + tests. (God-file note: size alone is not the finding —
  `timeline.rs` prod is ~4,449 lines before its test mod at :4450, `piano_roll.rs` ~2,826
  before :2827; the mechanism above is why size hurts here.)

### P2 — Zero tests in high-risk files: host, clap_sync, plugin_worker, keyboard_input & friends

- **Where:** `daw-engine/src/host.rs` (288 lines, 0 tests), `daw-ui/src/clap_sync.rs` (308, 0),
  `daw-ui/src/plugin_worker.rs` (231, 0), `daw-ui/src/keyboard_input.rs` (339, 0),
  `daw-ui/src/audio_settings.rs` (254, 0), `daw-ui/src/tempo_lane.rs` (265, 0),
  `daw-ui/src/media.rs` (310, 0), `daw-ui/src/track_inspector.rs` (674, 0),
  `daw-ui/src/command_palette.rs` (242, 0), `daw-ui/src/status_bar.rs` (367, 0),
  `daw-ui/src/midi_input.rs` (65, 0), `daw-ui/capture.rs` (120, 0, dev-only — lower risk).
- **Confidence:** Verified (per-file `#[test]` counts; full table above).
- **Reachable path / missed failures, concretely:**
  - `host.rs` — CPAL host/device resolution (`resolve_host` :76, `list_output_devices` :86,
    `AudioHost::start` :149) incl. all feature backends: a wrong-default-device or
    panic-on-no-device regression ships silently; the only device test in the crate is
    `#[ignore]`d (`audio_input.rs:465`).
  - `plugin_worker.rs` — subprocess scan/export with timeouts (`SCAN_TIMEOUT` :25,
    `child()` watchdog :34-75): architecture-map invariant "watchdog starts at launch"
    has no test; a hang regression = frozen export dialog, exactly checklist §4.
  - `clap_sync.rs` — mount/save/retire plugin state into the project: stale-state or
    leaked-instance regression corrupts saved projects invisibly.
  - `keyboard_input.rs` — Escape panic-all (:68), QWERTY note on/off pairing (:84-117),
    octave clamp: a missed `key_released` pairing = stuck notes.
  - `tempo_lane.rs` — y↔BPM mapping across MIN/MAX (:42,:106): off-by-range drag writes
    wrong tempo points; `transport.rs` tap-tempo *is* tested (:1164) but the lane is not.
  - `media.rs` — async decode/tempo-clip preparation queue (`MediaLoader`): race yields
    wrong/stale clip audio with no test to catch it.
- **Fix direction:** pure-function extraction + unit tests first (worker timeout with a
  fake child, keyboard pairing with synthetic input events — patterns already used in
  `timeline.rs` tests :4450+ and `engine_commands.rs` tests), device tests stay
  `#[ignore]` but get a CI-adjacent `cargo test -- --ignored` smoke job on a runner with a
  dummy device. Proof: per-file `#[test]` counts >0 for the 7 files above.

### P2 — CI proves only the default configuration: no features, no release/cdylib, no pinned toolchain

- **Where:** `.github/workflows/ci.yml:30-32` (only `fmt`/`clippy -D warnings`/`test`,
  default features); features defined `daw-engine/Cargo.toml:9-14`, forwarded `daw-ui/Cargo.toml:17-22`;
  no `rust-toolchain.toml`, no `rust-version` in any manifest (`cargo metadata`: all `None`).
- **Confidence:** Verified for CI contents; Verified (locally) that the features are *not*
  currently broken at `cargo check` level on Linux (commands #4-7 all exit 0) — so this is a
  blind-spot finding, not a known breakage. **Not verified:** Windows ASIO linking/runtime,
  JACK/PipeWire runtime device open (check ≠ link ≠ open), release profile.
- **Reachable path:** a contributor breaks `--features jack` (e.g. cpal API change);
  CI stays green on both OSes; Windows ASIO users (the `asio` feature's only real target —
  on Linux `cargo check --features asio` passes while compiling no ASIO code path, since
  there is not one `cfg(feature)` in the tree: grepped, zero hits) discover it at release.
  Likewise `scripts/build-overdaw-clap.*` + the cdylib target are never built in CI
  (locally `cargo build -p overdaw-clap` works, command #8), and floating `stable` +
  floating rustfmt means a formatter update can flip `fmt --check` on an unchanged tree,
  while edition 2024 with no declared MSRV leaves the minimum compiler unstated.
- **Impact:** feature/release breakage reaches users undetected; non-reproducible CI.
- **Fix direction:** add a `features` job (`cargo check --workspace --all-features` +
  `cargo build -p overdaw-clap --release`) on ubuntu+windows; pin toolchain
  (`rust-toolchain.toml`) and set `rust-version` in `[workspace.package]`; consider
  `cargo test --workspace --locked` since `Cargo.lock` is tracked. Proof: CI run showing
  the new job green; deliberately breaking a feature cfg locally turns it red.

### P2 — Free-plugin installer downloads and executes code with no integrity check (and reuses its auth header)

- **Where:** `scripts/install-free-clap-plugins.ps1:47` (GITHUB_TOKEN→`Authorization: Bearer`),
  `:67,:90` (same `$headers` passed to asset downloads), `:69` (`Expand-Archive` to temp),
  `:92` (`Start-Process` the downloaded installer exe), asset picked as newest release
  matching a regex (`Find-Asset` :50-58, `per_page=15`, draft-skipping only). Manifest:
  `plugins/free-clap-plugins.json` (17 entries; binaries correctly **not** in-repo).
- **Confidence:** Verified for code flow (read the script; JSON parses). Token-forwarding
  across GitHub's asset redirect (release-assets/S3 signed URL) is **Unknown** — whether
  `Invoke-WebRequest` forwards custom headers on redirect is PowerShell-version dependent;
  I did not run the Windows download path.
- **Reachable path:** user runs the documented installer (`plugins/README.md`); a compromised
  or typo-squatted upstream release matching the regex is downloaded, extracted, copied into
  the CLAP search folder (later loaded in-process by OverDAW), and for `installer`-type
  plugins executed immediately — with no checksum/signature pinning anywhere in the script
  or manifest. If `$env:GITHUB_TOKEN` is set (documented for rate limits), the credential
  rides the same header block used for the binary download.
- **Impact:** supply-chain code execution from a manual script; potential credential leak to
  a redirect target. Mitigating: entirely opt-in/manual, TLS 1.2 forced (:45), per-user
  destinations, no admin.
- **Fix direction:** pin expected SHA256 per asset in the manifest (or verify via GitHub
  release digest API field `digest` when present) and abort on mismatch; send
  `Authorization` only to `api.github.com`, never to asset URLs; print publisher+URL for
  installer exes and require explicit confirmation. Proof: tampered-hash fixture fails
  closed; `-List` output unchanged.

### P3 — Duplicated helpers with quiet semantic drift (db/gain, smoothing, source-window, zoom, count-in)

- **Where:** duplication table D2–D8 above (`daw-plugins/src/dsp.rs:6-30` vs
  `daw-ui/src/mixer.rs:1353-1366`; `fx.rs:560`≡`synth.rs:517`; `clip_process.rs:79` vs
  `tempo_clip.rs:29`; `piano_roll.rs:1209` vs `timeline.rs:3001`; `metronome.rs:113` vs
  `recording.rs:140`).
- **Confidence:** Verified (both sides read). Impact Likely/minor per pair — e.g. zoom
  limits differ by editor (D7), UI count-in flash ignores mid-count-in tempo changes (D8),
  reverse/normalize window rounding can diverge from tempo-stretch window (D6).
- **Fix direction:** promote the shared kernels into `daw-core` (db↔gain with explicit
  floor policy parameter, smoothing coefficient, source-window calc) or at minimum pin the
  divergent constants side-by-side with a comment naming the intentional difference and a
  test per side. Proof: grep for `20.0 * …log10()` / `powf(db / 20.0)` returns one site.

### P3 — `daw-core` purity caveat: filesystem + rayon transitively inside the "pure" crate

- **Where:** `crates/daw-core/Cargo.toml` (`tempfile`, `same-file`, `midly`);
  `crates/daw-core/src/file_io.rs:9,20,51`; `cargo tree -p daw-core` → `midly→rayon`.
- **Confidence:** Verified. No RT-path call into `file_io` was found in core itself
  (core imports are std/serde/midly/tempfile only), so this is a boundary-hygiene finding,
  not an RT violation.
- **Impact:** every consumer of daw-core links a thread-pool-capable dep tree and a
  filesystem layer; "unit-tests quickly in isolation" (lib.rs:5) still holds, but the
  crate is pure-*domain*, not pure-*dependency*. `file_io` also being `pub mod` without
  root re-export forces the long-path imports noted in the diagram section.
- **Fix direction:** either document the intended impurity in `lib.rs` (one sentence:
  "file_io is the deliberate exception") or move `file_io` to daw-engine (its heaviest
  user, export) and re-export. Proof: `cargo tree -p daw-core` shrinks / docs updated.

### P3 — Theme blanket dead-code suppression hides unused kit

- **Where:** `crates/daw-ui/src/theme.rs:13` `#![allow(dead_code)]` (module-wide, comment
  admits "full kit is ported ahead of the surfaces"), plus per-item allows at
  :398,:410,:413,:1447,:1458 ("not drawn anywhere yet").
- **Confidence:** Verified.
- **Impact:** genuinely dead widgets/icons accumulate invisibly; a *newly* orphaned widget
  (lost its last call site in a refactor) produces no warning. Theme is 2,634 prod lines —
  the largest single UI module after timeline/piano_roll — with 9 tests covering tokens/
  contrast only (:2635+), 2 render tests.
- **Fix direction:** drop the blanket allow, keep per-item allows with the existing
  justifications; add the orphaned count to the PR description when intentionally unused.
  Proof: `cargo clippy -p daw-ui` still `-D warnings` clean with the blanket removed
  (may require trimming/repairing a few items — that list is the value).

### P3 — Architecture-map / checklist documentation drift (phantom modules, stale sizes)

- **Where:** `.opencode/skills/daw-deep-analysis/references/architecture-map.md:3` ("~58k LOC"
  — actual 47,419 lines), :12 (plugins "Eq, Limiter, Sampler" + `presets.rs` — none exist;
  actual plugins are Drums/FmKeys/Chorus/Compressor/Reverb/Delay, `crates/daw-plugins/src/lib.rs:92-99`),
  :11 ("loudness" in daw-engine — no such module; checklist §6 `loudness.rs` likewise phantom),
  :24-27 hotspot sizes (timeline "~6.5k" actual 5,650 total / ~4,449 prod; model "~5k" actual
  3,166; piano_roll "~4.1k" actual 3,441; graph "~3.9k" actual 3,287). Also the audit brief's
  "56 files" vs actual 60.
- **Confidence:** Verified (`wc -l` + directory listings).
- **Impact:** future auditors (including subagents told to "re-verify before trusting")
  chase phantom files and misjudge which god-file dominates; metrics.ps1 in the same
  untracked skill dir was not run (PowerShell/Windows-oriented; Linux `wc`/grep used instead).
- **Fix direction:** update the three numbers/lists or replace absolutes with
  "re-measure with wc -l"; delete `loudness.rs`/`presets.rs`/Eq/Limiter/Sampler mentions
  until such modules exist. Note the whole skill dir is **untracked** in git — decide
  whether it is canonical (commit it) or scratch.
- **Fix proof:** re-run the counts in this report against the edited map.

### P3 — No integration tests, benches, examples, or doc-tests anywhere

- **Where:** no `tests/`, `examples/`, `benches/` dirs in any crate (verified by `find`);
  all 216 tests are inline `#[cfg(test)]` unit tests; zero doc-test code fences in crates.
- **Confidence:** Verified.
- **Impact:** cross-crate contracts (serde project round-trip through engine export,
  cdylib entry loading in a foreign host, plugin_worker subprocess protocol) are only
  covered indirectly by unit tests inside one crate; public-API breakage like F‑P2‑1's
  long-path imports has no integration test to trip over it. `overdaw-clap` (the shipped
  foreign-host bundle) has 0 tests — its only proof today is that it links (command #8).
- **Fix direction:** one `crates/daw-engine/tests/` round-trip (project→export→decode),
  one `overdaw-clap` smoke test loading the cdylib entry via clack in a test harness,
  doc examples on `clamp_bpm`/`tick_to_sample` public fns. Proof: `cargo test --workspace`
  test count rises and `--doc` runs >0.

## God-files — size verdicts (only where a mechanism is proven)

| File | Total / prod* | Verdict |
|---|---|---|
| `daw-ui/src/timeline.rs` | 5,650 / ~4,449 | **Finding (F‑P2‑2):** 2 impl blocks (`TimelineView` :315–3293, :3604–4084), triplicated rename/Escape flows, ~17 inline focus assignments, own shortcut block (:2632) duplicating piano_roll's gate (:875) |
| `daw-ui/src/piano_roll.rs` | 3,441 / ~2,826 | **Finding (F‑P2‑2):** impl :221–2534, 9× `too_many_arguments`, focus helper bypassed by inline sites, zoom dup D7 |
| `daw-ui/src/main.rs` | 3,024 / ~2,888 | **Finding (F‑P2‑2):** god-struct `DawApp` :162 mutated from 13 files; `ui()` :1361–~2500 orchestrates palette→keyboard→panels in one fn |
| `daw-core/src/model.rs` | 3,166 / ~2,166 | Watch: 20 impl blocks (Project core + sanitize :721,1010 + compile + import) in one file, but single impl per type and 30 tests concentrated here; sanitize literals duplicated engine-side (D5, P3) |
| `daw-engine/src/graph.rs` | 3,287 / ~1,739 | Watch: ~47% of file is tests (24 tests, 13 `assert_no_alloc` sites :1753+) — healthy ratio; residual issue is helper duplication D3/D5, not size per se |
| `daw-engine/src/clap_host.rs` | 3,028 / ~2,183 | Watch: discovery+loading+RT rack+GUI in one file, 41 impl blocks (mostly trait/test impls), 8 tests incl. no-alloc (:2829+); becomes a finding only via F‑P2‑1 (everyone reaches into it) |
| `daw-ui/src/theme.rs` | 2,835 / ~2,634 | **Finding (P3):** blanket `#![allow(dead_code)]` :13 — size × suppression hides orphans |

\* prod ≈ lines before the first `#[cfg(test)] mod tests` (timeline's field-level
`#[cfg(test)]` at :277 ignored).

## Checked OK (examined, no finding)

- **Dependency DAG direction:** core→(nothing internal), plugins→(nothing internal),
  engine→core+plugins, ui→core+engine, overdaw-clap→plugins. Acyclic (all builds pass;
  `cargo metadata` confirms 5 members, deps as diagrammed). No ui→plugins direct dep.
- **daw-core driver/UI purity (literal claim):** grepped imports in all 10 core files —
  only `std/core/serde/serde_json/midly/tempfile/same_file`. Zero `cpal/egui/clack/rtrb`
  references. (Caveat filed as P3, not a violation of the stated claim.)
- **overdaw-clap shim:** 6 lines, `clack_export_entry!(daw_plugins::OverDawEntry)` (:6);
  builds and links a 12 MB `.so` locally (command #8). `publish=false`, cdylib type correct.
- **All declared direct deps are used** (static word-count evidence, Likely tier):
  every dep in all 5 manifests has ≥2 `name::` uses in its crate (lowest: same-file 1 use
  in `file_io.rs:51` + engine/ui re-uses; audio-stretch 1 use `audio_edit.rs` — both real).
  No dep is *provably* unused; `cargo-udeps`/`cargo machete` not run (marked Not checked).
- **BPM/tick single-sourcing:** `clamp_bpm` (time.rs:176) is the only clamp; UI/engine
  delegate to core `TempoMap` methods (D9/D10/D11 checked OK).
- **`cargo tree -d` duplicates are transitive-only** (bitflags/rustix/calloop via
  symphonia/egui/cpals) — no workspace crate pins two versions of one dep directly.
- **`plugins/` contains no binaries:** only `README.md` + `free-clap-plugins.json`
  (valid JSON, 17 entries); README accurately lists the 6 built-ins matching `lib.rs:92-99`.
- **`scripts/build-overdaw-clap.sh`:** `set -eu`, `sh -n` OK, Darwin explicitly refused.
  `.ps1` sibling uses `Push-Location`/`try/finally` correctly (read-only review).
- **fmt/clippy/tests green** on the default feature set locally, matching CI's three commands.

## Not checked

- **Windows/macOS builds at all** — including ASIO feature link/run (its only real target),
  `build-overdaw-clap.ps1`, and the installer script's Windows execution (Linux `pwsh`
  fails early on `$env:LOCALAPPDATA`, command #12 — expected, Windows-only script).
- **Runtime device behaviour** for jack/pipewire/asio/realtime (cpal host open, device
  enumeration): `cargo check` proves compilation only; the one device test is ignored.
- **Release profile** (`--release` build/test, LTO/panic settings — no profile overrides
  exist in the root manifest), **MSRV/older or newer-than-local toolchains**, and a cold
  (non-cached) full build timing.
- **`cargo-udeps` / `cargo-machete`** for formally unused deps (static evidence only, hence
  "Likely" above); `scripts/metrics.ps1` (Windows-oriented, not run — Linux equivalents used);
  `SKILL.md` in the untracked skill dir (references were read; the skill entry was not).
- **Listening/ear verification** of any audio consequence (P1's poisoned-tail impact is
  code-traced, not listened to); performance/scalability measurements (Phase 9 items
  beyond test/CI parity are other subagents' lens).
- Root `DEEP_ANALYSIS-2026-12-08*.md` files: deliberately not read/trusted per brief.

## Severity counts

**P0: 0 · P1: 1 · P2: 5 · P3: 5** (11 findings; P2 = API boundary, god-struct/focus scatter,
zero-test high-risk files, CI blind spots, installer supply-chain; P3 = duplicated-helper
drift, core purity caveat, theme dead-code blanket, doc drift, missing integration tests).
