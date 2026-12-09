# OverDAW Deep Analysis 09 — Architecture, build/CI/tests, perf & scalability

- **Mode / scope:** subagent 09/10; lens = architecture (crate boundaries, dependency direction,
  god-files with proven mechanisms, API surface), build/CI/test health, packaging/scripts, and
  checklist 9 perf/scalability. Read-only; no source/config edits. Working tree also gained
  other agents' reports during the pass; only this file was written by me.
- **Tree:** `9dbdb8e` (`polish/m3-ui-followups`, 38 commits behind `origin/main` `d3d8df1` /
  f8258ab line). `git status --porcelain` before and after: no tracked modifications; only
  untracked `.opencode/`, the four `DEEP_ANALYSIS-2026-12-08*.md` files, and `audit/`.
- **Commands run:** no `cargo` (parent owns the gate/shared target). Parent gate read from
  `/tmp/opencode/gates.log`: `fmt` exit 0, `clippy --workspace --all-targets -D warnings`
  exit 0, `test --workspace` exit 0 — **215 passed, 1 ignored** (daw-core 56, daw-engine
  80 + 1 ignored, daw-plugins 12, daw-ui 67, overdaw-clap 0; 0 doc-tests). All other
  evidence below is source reading + read-only `wc`/`grep`/`git`. Durations/feature builds/
  release profiles were not run (see Not checked).
- **Metrics:** 60 `.rs`, 47,419 lines; 216 `#[test]` attrs; 25 `assert_no_alloc` sites;
  10 `unsafe` lines (2 production); 4 `.lock()` calls; 497 `.unwrap()` / 42 `.expect()` /
  10 `panic!` lines workspace-wide (test-heavy; production sites read in context).

## Executive summary

The workspace direction is clean and the default gate is genuinely green: `daw-core` has no
driver/UI dependency, `daw-engine` has no `daw-ui`/`eframe` dependency, and the graph is
acyclic. The risk is not the DAG but the **cost of the paths that use it**: saving a project
deep-clones every track, the status bar and arrangement previews rescan all notes/selected
notes every frame, and the engine/UI queues can accumulate whole-project payloads with no
byte budget. Builds are green only for the default feature set; CI never compiles the
advertised CPAL backends, macOS, or the shipped `OverDAW.clap`, and the installer can delete
a working plug-in before installing its replacement. **No P0.** Top three: (1) CLAP output
and decoded audio still disagree on `sanitize_sample` (unbounded finite output can reach
float exports and feedback tails), (2) Save's path-rewrite unshares every `Shared<Track>`
(defeating the CoW commit and doubling peak memory), (3) the arrangement paints every note
of every visible clip each frame (unbounded imported MIDI). The single next fix is the shared
sample-sanitize contract; the cheapest large win after that is caching the per-clip note
preview.

## Files read / coverage

All **60** `.rs` files under `crates/` were opened (line counts in the appendix). Production
sections were read end-to-end, in line-ordered chunks for the large files: `timeline.rs`
1–4,423, `piano_roll.rs` 1–2,830, `model.rs` 1–3,166, `graph.rs` 1–1,739,
`clap_host.rs` 1–2,170, `main.rs` 1–3,024, `mixer.rs` 1–1,365, `transport.rs` 1–1,212,
`sequencer.rs` full, `recording.rs`/`project_files.rs`/`clap_ui.rs`/`clap_sync.rs` full;
`theme.rs` was read through the widget kit (1–1,699, with the remaining item definitions
grepped). Test modules were inventoried for `#[test]`/`#[ignore]`
counts and read where a test's coverage claim is cited. Also read: all six `Cargo.toml`
files, `Cargo.lock` structurally (529 packages), `.github/workflows/ci.yml` (32 lines), the
three `scripts/*`, `plugins/README.md` + `free-clap-plugins.json` (17 entries, valid JSON),
the three skill references, and the prior `DEEP_ANALYSIS-2026-12-08*.md` /
`audit/2026-12-08/*` reports used as leads.

## Findings

### P1 — `sanitize_sample` has two contracts: decode clamps ±16, CLAP output does not

- **Where:** `crates/daw-engine/src/audio_file.rs:226-232` (decoded samples clamp to
  `-16.0..=16.0`, non-finite → 0) vs `crates/daw-engine/src/clap_host.rs:1664-1667`
  (non-finite → 0 only), used for plugin output at `clap_host.rs:1552-1563`; float track
  export deliberately preserves headroom (`crates/daw-engine/src/export.rs:319-321`) and
  skips the final clamp (`export.rs:544-553`).
- **Confidence:** Verified for the divergence and export path (both helpers and both call
  sites read). Audible consequence Likely (needs a misbehaving external plug-in; built-ins
  are bounded).
- **Reachable path:** Mount any external `.clap` effect/instrument whose `process()` emits a
  large finite value (e.g. `1e30`). `ClapAudioNode::process_block` passes it through
  `sanitize_sample`, then the track graph, built-in filter/delay and master reverb
  (`fx.rs:520-541` also only checks non-finite) before the master soft clip. A Float32
  track render/bounce disables that soft clip and writes the raw value to a WAV; repeated
  huge values also overflow a reverb comb sum to `inf`, which is then zeroed at the output
  but remains in the comb store, silencing/corrupting the tail. The decoded-audio path
  (same helper name) would have clamped the same value.
- **Impact:** One buggy/third-party plug-in can put out-of-range samples in a delivered
  float WAV and permanently poison a track's reverb/delay state; the two paths disagree on
  what a sanitized sample is, so a fix applied to one misses the other.
- **Fix direction:** One shared helper with an explicit policy (e.g. non-finite → 0 and
  finite clamp to ±16, or a documented ±4/±8 plugin limit) in `daw-engine`, called at
  decode, every CLAP output, and every built-in effect input. Prove with a test CLAP effect
  emitting `1e30`/`f32::MAX` through `process_block` and a Float32 export; assert finite,
  bounded output and an undamaged reverb tail. (The prior 10-agent synthesis/09 report
  already rated this P1; it is still open at this commit.)

### P2 — Saving a project deep-clones every track, defeating the copy-on-write design

- **Where:** `crates/daw-ui/src/project_files.rs:277-299`: `let mut saved = self.project.clone();`
  then `for track in &mut saved.tracks { let track = &mut **track; ... }`; the deref goes
  through `Shared<Track>::deref_mut` → `Arc::make_mut` (`crates/daw-core/src/shared.rs:54-57`).
- **Confidence:** Verified (Rust ownership/CoW semantics read; no runtime measurement).
- **Reachable path:** File ▸ Save / Save As on any project whose tracks are still shared
  with `saved_project`, history, or a frame snapshot (the normal state after Open, Save,
  Undo, or any edit frame). `project.clone()` is only Arc bumps, but the very next loop
  dereferences every track mutably, so each `Shared<Track>` is deep-cloned *before* any
  path is actually rewritten. The function then serializes the cloned project to a second
  full JSON string (`model.rs:1215-1219`) while the live project is still alive.
- **Impact:** Peak memory roughly doubles for the duration of Save: 16 tracks × 100k notes
  × 32 B ≈ 51 MB of notes alone (plus clips/strings/state blobs and the JSON string); at
  1M-note tracks it is hundreds of MB. Save runs on the UI thread, so this is a visible
  pause/OOM risk exactly on the large projects the `Shared` commit was meant to protect.
  The rewrite exists only to make media/plugin paths relative; tracks with no path under
  the destination are cloned for nothing.
- **Fix direction:** Do not mutate a full project copy. Either (a) collect path rewrites per
  track and clone only tracks that actually contain a path under `folder` (still
  track-granular, but bounded by referenced-media tracks), or (b) serialize through a
  wrapper that rewrites paths without owning the project. Add a test/benchmark that Saves a
  16×100k-note project and asserts a bounded allocation/peak or that only tracks with media
  are unshared; also assert the on-disk relative paths and a reopen round-trip.

### P2 — Status-bar selection summary is O(notes × selected notes) every frame

- **Where:** `crates/daw-ui/src/status_bar.rs:220,234-238` calls
  `piano_roll.selection_summary(&project)` on every status-bar frame;
  `crates/daw-ui/src/piano_roll.rs:230-239` scans every note in the open clip and runs
  `self.selected_notes.contains(&n.id)` per note, then allocates a `Vec<u8>` of pitches.
- **Confidence:** Verified code path; frame-time impact Likely (unmeasured).
- **Reachable path:** Open any MIDI clip in the Piano Roll (the status bar is drawn every
  frame regardless of pointer movement). With no notes selected, 100k notes means 100k
  `contains` calls on an empty Vec per frame; select-all on a 100k-note clip means 10^10
  u64 comparisons per frame in this single summary, in addition to the existing paint
  loops. The summary is recomputed even while the user is not changing the selection.
- **Impact:** A dense imported clip makes the always-on status bar a primary UI-thread
  cost; select-all can freeze the app before the next paint. This is a second, independent
  `selected_notes.contains` site beyond the piano-roll paint loops already reported.
- **Fix direction:** Maintain selection membership/count/min/max incrementally when the
  selection changes (a `HashSet<u64>` or sorted `Vec` plus cached summary), or compute the
  summary only on selection change. Add a headless frame test with 100k notes/100k selected
  asserting the summary path visits O(selection) not O(notes×selection).

### P2 — Arrangement clip previews paint every note of every visible clip each frame

- **Where:** `crates/daw-ui/src/timeline.rs:1655-1688`: for each visible MIDI clip, a full
  fold over `clip.notes` for min/max pitch, then a second full pass drawing one
  `line_segment` per note (`:1665-1688`). Clip registration happens before the visibility
  cull at `:1567-1586`.
- **Confidence:** Verified code; frame-time impact Likely (unmeasured).
- **Reachable path:** Import a dense MIDI file (the importer has no note cap —
  `daw-core/src/midi.rs:80-166`; `daw-core/src/model.rs:1550-1594` adds every parsed note)
  and open Arrangement. Each frame every visible clip does two O(notes) passes; notes are
  mapped into the whole-clip preview rect, not the visible x-range, so off-screen notes in
  a visible clip are still tessellated and discarded by the painter clip rect. A 100k-note
  clip is 100k line segments/frame; 16 such clips are 1.6M/frame before egui tessellation.
- **Impact:** Arrangement playback/edit frame rate collapses on exactly the large projects
  that also stress history/cache; the culling comment applies to clips, not to their
  contents. `register_clip` also creates an accessibility node for every clip before the
  off-screen check.
- **Fix direction:** Precompute per-clip note-preview bins when the clip changes (same idea
  as `DecodedAudio.peaks`), or cull notes by clip-local x range and merge runs; cache
  min/max pitch in the clip edit path. Add a paint-count/frame-time test at 100k notes and
  cull `register_clip` after the visibility test where focus/screen-reader semantics allow.

### P2 — Compiled-sequence backlog behind a stalled audio callback is unbounded

- **Where:** `crates/daw-ui/src/engine_commands.rs:10,21-42` (`VecDeque<Command>` pending,
  flush only while ring slots exist; coalescing only against `pending.back()`),
  `:100-111` for the CLAP queue; `crates/daw-ui/src/main.rs:717-720` builds a new
  `PreparedSequence` whenever the sequence is dirty; `crates/daw-core/src/model.rs:2058-2146`
  compiles all clips/notes and clones automation; `crates/daw-engine/src/graph.rs:30,1218`
  drains the 512-slot command ring in one callback.
- **Confidence:** Verified mechanisms; Likely stall/memory impact (no callback-stall run).
- **Reachable path:** Drag notes/clips/automation in a large project while the audio
  callback is stalled or slow (device hiccup, 512-slot ring full, CLAP process block).
  Every dirty frame sends a `SwapPreparedSequence`; a `SetTrack*`/`NoteOn`/`NoteOff` between
  frames defeats the back-coalescing, so each pending frame can retain a separate
  whole-project event Vec + HashMap index (a 1M-note project is roughly tens of MB per
  snapshot). The UI backlog has no capacity or byte budget and no back-pressure signal to
  the editors.
- **Impact:** A transient audio stall turns a drag into unbounded UI-thread memory growth and
  then a spike of 512 whole-sequence swaps when the callback recovers; no telemetry counter
  or user-visible indication. On a healthy engine the same per-frame compile is the
  drag-time UI cost reported by the prior perf audit.
- **Fix direction:** Coalesce any queued `SwapPreparedSequence` (scan/replace, not only the
  back), cap the pending queue by count/bytes and surface drops, and sync sequence state at
  a throttled rate during gestures with a final sync on release. Test with a capacity-1 ring
  and interleaved commands: N drag frames ⇒ at most one pending swap; add a memory bound
  check for a synthetic 1M-note sequence.

### P2 — CI never compiles the declared backends, macOS, or the release CLAP bundle

- **Where:** `.github/workflows/ci.yml:16-17` (Ubuntu/Windows only), `:21` floating
  `dtolnay/rust-toolchain@stable`, `:30-32` (fmt/clippy/test with default features);
  `crates/daw-engine/Cargo.toml:7-13` declares `asio/jack/pipewire/realtime/realtime-dbus`;
  `crates/daw-ui/Cargo.toml:17-22` forwards them. macOS code exists at
  `crates/daw-engine/src/clap_host.rs:177-183`, `crates/daw-ui/src/app_settings.rs:12-14`,
  `crates/daw-ui/src/project_files.rs:1102-1107`.
- **Confidence:** Verified for CI contents; feature/macOS breakage Likely (the parent did not
  run feature builds; prior local checks at this tree passed `--all-features`, but that is
  not CI).
- **Reachable path:** A PR can change `cpal` usage or a `cfg(feature)` path and still pass
  all three default-feature jobs. `cargo build --release -p overdaw-clap` (the shipped
  `OverDAW.clap`) and `scripts/build-overdaw-clap.*` are never exercised; a release-only
  cdylib/link failure or an entry-export regression reaches users under a green gate.
- **Impact:** Advertised audio backends, macOS users, and the standalone product can break
  undetected; the default-feature gate gives false confidence. No toolchain/MSRV pin means
  a floating rustfmt/clippy update can flip an unchanged tree red.
- **Fix direction:** Add a Linux `--all-features` check (install JACK/PipeWire/dbus headers
  as needed), a Windows ASIO job only where the SDK is provisioned (otherwise document the
  blind spot), a macOS `cargo check --workspace`, and a release `-p overdaw-clap` build +
  a load/enumerate smoke test (`clap-validator` if available). Pin `rust-toolchain.toml`
  and declare `rust-version`; run the gate with `--locked` (or state why not).

### P2 — High-risk lifecycle modules have zero tests; the regressions they would miss are known

- **Where / evidence:** per-file `#[test]` counts (source): `daw-engine/src/host.rs` 0/288
  lines; `daw-ui/src/plugin_worker.rs` 0/231; `clap_sync.rs` 0/308; `media.rs` 0/310;
  `keyboard_input.rs` 0/339; `audio_settings.rs` 0/254; `tempo_lane.rs` 0/265;
  `track_inspector.rs` 0/674; `command_palette.rs` 0/242; `status_bar.rs` 0/367;
  `midi_input.rs` 0/65; `capture.rs` 0/120 (dev-only). `project_files.rs` has 2 tests and
  `recording.rs` 2; `daw-ui` has 67 tests total, so most UI logic is untested.
- **Confidence:** Verified counts; each pair is the concrete failure that would escape.
- **Reachable path / regression pairs:**
  - `host.rs`: sample-format fallback (`:187-211`) — a device whose default format is
    unsupported but which offers I16/I32 makes the app report “audio offline” instead of
    selecting the supported range; no test/device fixture.
  - `plugin_worker.rs`: scan/render watchdog (`:33-79,188-230`) — a child that sleeps past
    the 15 s scan deadline must be killed; `--render-wav` has **no** deadline/cancel
    (`:180`), so freeze/bounce can hang forever. The scan path is correct but untested.
  - `clap_sync.rs`: restart/reactivation ordering (`:45-120,167-307`) — a plug-in that
    requests restart while live can leave a slot with `SetNode`/garbage ordering wrong; no
    test, and a restart returning the wrong instance is only caught at runtime.
  - `media.rs`: session-stale replies (`:169-201`) — after Open/New, an old decode reply must
    not insert a clip into the new project; only the `session` check implements it and no
    test exercises the race.
  - `keyboard_input.rs`: QWERTY on/off pairing and focus loss (`:80-131`) — a missed
    `key_released` produces stuck notes; no synthetic-input test.
  - `tempo_lane.rs`: `apply_edit` insert/delete/normalize (`:220-237`) — duplicate/misplaced
    tempo points or an unretimed audio clip; no test for the point-editing path (only the
    UI-independent `tap_tempo`/transport helpers are tested elsewhere).
  - `track_inspector.rs`: instrument swap/automation-lane retention (`:315-398,664-668`) —
    slot-0 lanes are dropped on a swap (good) but no test pins the policy, and the
    unconditional `active_track_mut` at `:122` adds the CoW cost on every draw.
  - `project_files.rs`: no test for `resolve_project_paths`/`finish_save` relative media
    round-trip (`:275-323,1122-1151`); a move of the project folder can produce wrong/
    missing media with no failing test.
  - `daw-plugins/src/lib.rs:184-206`: the param-table test loops only Drums/FmKeys/Chorus/
    Compressor, omitting `Reverb::INFO` and `Delay::INFO` even though both are in the
    factory (`:90-97`). A duplicate param ID or out-of-range default in either kernel
    would pass, and `overdaw-clap` exposes those IDs to foreign hosts; `fully_wet_state`
    only exercises Reverb.
- **Impact:** `cargo test` stays green while the worker timeout, session race, restart
  ordering, focus/pairing, and path-portability contracts regress.
- **Fix direction:** Extract pure helpers and add the cheapest tests first: fake-child
  timeout test, session-stale media test, keyboard pairing synthetic test, tempo lane
  insert/delete test, path save/reload fixture, and a `clap_sync` restart test using the
  existing fake CLAP entries. Device-only tests stay `#[ignore]` but get one CI-adjacent
  smoke job.

### P2 — Free-plugin installer can destroy a working install and executes unverified downloads

- **Where:** `scripts/install-free-clap-plugins.ps1:46-47` puts `GITHUB_TOKEN` in the shared
  `$headers`; `:67` and `:90` pass the same headers to asset URLs; `:77-78` deletes the
  destination before copying the replacement; `:88-92` downloads an `.exe` to a predictable
  temp name and runs it without checking exit status. `scripts/build-overdaw-clap.sh:11-14`
  and `.ps1:13` hard-code `target/release` (ignores `CARGO_TARGET_DIR`) and overwrite the
  installed `.clap` in place. No `Get-FileHash`, SHA-256, or Authenticode check exists.
- **Confidence:** Verified by reading all three scripts; token-forwarding across the GitHub
  asset redirect remains Unknown (PowerShell-version dependent), but the destructive copy
  and unchecked installer are unconditional.
- **Reachable path:** Rerun the documented installer when a working plug-in already exists,
  with a transient download/expand/copy failure: the old destination is gone and the new
  one absent. With `-IncludeInstallers`, a failed installer still counts as installed; a
  compromised release matching the asset regex runs with user privileges. If
  `GITHUB_TOKEN` is set for rate limits, it is attached to the asset request as well
  (whether PowerShell forwards it across the release redirect is version-dependent, so the
  credential-leak half is Unknown; the token is definitely sent to github.com for the API
  and asset URLs).
- **Impact:** Loss of a working plug-in installation; supply-chain code execution; a
  successful `cargo build` can still fail at `cp` under a custom target dir; an installed
  bundle can be replaced while a host has it mapped.
- **Fix direction:** Download to a GUID temp file, verify a pinned SHA-256 in the manifest
  (and signature for `.exe`), copy into a staging directory, then atomically replace with a
  backup; check `Start-Process -PassThru ... ExitCode`; send `Authorization` only to
  `api.github.com`; honor `CARGO_TARGET_DIR` or resolve the artifact via `cargo metadata`;
  stage the `.clap` before replacing. Add a tampered-hash fixture and a failing-copy test.

### P2 — No central focus/consume dispatcher: one arrow press both seeks and navigates

- **Where:** `crates/daw-ui/src/timeline.rs:2236-2244` (ruler-focused ArrowLeft/Right uses
  `key_pressed_once` and only sets `out.seek_tick`) and `:2713-2721` (`navigate_clips` later
  in the same `ui()` call uses the same raw scan); `crates/daw-ui/src/main.rs:2663-2671`
  (`key_pressed_once` scans `input.events`, ignoring egui consumption and widget focus).
- **Confidence:** Verified code path; exact keyboard feel Likely (needs a manual focus run).
- **Reachable path:** Click the arrangement ruler (it takes focus), then press ArrowLeft/
  ArrowRight. The ruler handler schedules a seek; `owns_shortcuts` is true (editor focus
  Timeline), and `navigate_clips` then selects/moves the previous/next clip on the same
  event because neither handler consumes the key. A focused non-editor widget (e.g. a
  slider) is similarly invisible to the raw scan; this is the same class the prior UI lens
  found for the CLAP parameter window.
- **Impact:** A single key press moves the playhead and changes the clip selection (and
  Alt+arrow can move the clip), an easy-to-miss edit while navigating; focus ownership
  remains unenforceable because every pane re-reads raw events.
- **Fix direction:** One consume-based dispatcher per frame (innermost dialog/control →
  focused editor → transport), or gate editor shortcuts on egui's focused widget and
  consume the event. Add tests: ruler focused + ArrowRight ⇒ seek only; slider focused +
  ArrowRight ⇒ value only; CLAP parameter window focused + ArrowRight ⇒ parameter only.

### P3 — grouped architecture/build hygiene (examined, lower risk)

- **`daw-engine` has no API boundary:** `crates/daw-engine/src/lib.rs:5-16` makes every
  module `pub` (only `tempo_clip` is private) while the root re-exports a curated subset;
  `daw-ui` uses `daw_engine::clap_host::…` at 16 sites (`engine_commands.rs:4,193`,
  `plugin_worker.rs:96,190,202`, `clap_sync.rs:9`, `clap_ui.rs:10,47,219,363`,
  `main.rs:401,772`, `project_files.rs:1126,1170`, `track_inspector.rs:4,355`) for symbols
  never re-exported at the root (`ClapPluginRole`, `ClapTrackCommand`, `LoadedClapPlugin`,
  `builtin_clap_plugins`, `BUILTIN_BUNDLE_PATH`, `is_builtin_bundle`, `scan_clap_plugins_in`,
  `clap_bundle_paths`, `builtin_return_effect`). A rename/split breaks six UI files with no
  compile-time facade; several root re-exports (`Sequencer`, `StereoDelay`, `ClapAudioNode`,
  `scan_clap_plugins`, …) have no in-workspace consumer. Re-export the used surface and make
  unexported modules `pub(crate)`. Proof: `cargo check --workspace` + grep
  `daw_engine::clap_host` in `daw-ui` → 0 after the change.
- **`clack-extensions` is not workspace-pinned:** `crates/daw-plugins/Cargo.toml:10` repeats
  `version = "0.2"` while the root owns the version at `Cargo.toml:29`. A future root bump
  can resolve two 0.2.x/0.3 versions for host vs plug-in sides and split the trait/entry
  types. Use `clack-extensions.workspace = true` with local features.
- **Every engine preallocates ~40–44 MiB of latency delay lines:** `graph.rs:49,106-108`
  gives each of 16 `TrackChannel`s three `CompensationDelay`s (65,536 + 131,072 + 131,072
  frames × 8 B = 2.62 MB/channel); `TrackMixer::new` builds all 16 (`:218-220`), plus the
  metronome's 262,145-frame line (`metronome.rs:69`), master delay/reverb. This is paid even
  for the one-track empty project and again in the export subprocess. Size the delay lines
  lazily from the actual maximum chain latency, or share one allocation per channel family;
  measure RSS on the empty project.
- **`MAX_PARAMS` is not compile-time enforced:** `daw-plugins/src/framework.rs:436-438`
  indexes `self.params[index]` (array length 16) for `0..K::INFO.params.len()`; the only
  guard is a runtime test over four of the six kernels (`lib.rs:184-206`). A new kernel
  with >16 params panics on the audio callback (`index out of bounds`) rather than failing
  the build. Add a `debug_assert`/constructor check in `BuiltinProcessor::activate` (or a
  const assertion on each concrete kernel) and include Reverb/Delay in the test.
- **Theme blanket dead-code suppression:** `crates/daw-ui/src/theme.rs:13`
  `#![allow(dead_code)]` plus per-item allows at `:398,410,413,1447,1458` hides widgets lost
  in the M3 port; 2,835 lines with 9 tests (tokens/contrast only). Drop the module-wide
  allow and keep justified per-item allows.
- **`inputs_listed` is a one-way latch:** set at `crates/daw-ui/src/audio_settings.rs:115`,
  never reset on backend/device change or Refresh (`:86-98`); after a backend switch the
  Input dropdown still lists the old backend's devices and selecting one fails with only a
  transient status. Reset it in `start_audio_device`/Refresh and add a backend-switch test.
- **Docs/metrics drift:** `.opencode/skills/daw-deep-analysis/references/architecture-map.md:3`
  says ~58k LOC (actual 47,419) and `:12` lists non-existent Eq/Limiter/Sampler/presets; the
  in-skill `metrics.ps1` uses Windows-only `-match "\\$crate\\"` and `'\'` paths and fails on
  Linux pwsh. The committed/untracked audit docs also carry stale tree/test counts. Re-run
  the inventory at the commit that includes the report.
- **No integration tests/benches/examples/doc-tests:** `find` has no `tests/`, `benches/`,
  or `examples/` dirs in any crate and zero doc examples. Cross-crate contracts (project →
  export → decode, `overdaw-clap` entry loading) are only covered by inline unit tests; a
  `cargo build -p overdaw-clap` smoke test or a `tests/` round-trip would catch the next
  API/bundle break.

## Subsystem health

| Area | Verdict | One-line basis |
| --- | --- | --- |
| Crate boundaries & dependency direction | Healthy (surface wide) | core→no driver/UI, engine→core+plugins, ui→core+engine, no cycles; every engine module is `pub` and UI reaches internals (P3). |
| God-files | At risk | `timeline.rs` 5,650 / `piano_roll.rs` 3,441 / `main.rs` 3,024 carry the per-frame note scans, focus scatter, and frame-undo protocol; `graph.rs` is test-heavy and RT-safe. |
| Build & CI | At risk | Default-feature gate green (215/1); features, macOS, release cdylib, and scripts are never compiled (P2). |
| Tests | At risk | 216 attrs but 20 zero-test files, including host/worker/sync/media/keyboard/settings (P2). |
| Perf & scalability (UI) | At risk | Save CoW clone (P2), status-summary O(N×S) (P2), arrangement O(all notes)/frame (P2), history labels/undo and TempoMap rebuilds per frame (still open). |
| Perf & scalability (engine) | At risk | Fixed ~40 MiB latency buffers; unbounded command backlog with whole-sequence payloads (P2). |
| Scripts & packaging | At risk | Destructive install, unverified downloads, hard-coded target dir, token forwarding (P2). |
| Public API | At risk | No engine facade; long-path UI imports and unused exports (P3). |

## Prior audit re-verification

Both checked-in `DEEP_ANALYSIS-2026-12-08.md` / `-codex.md` and the `audit/2026-12-08/*`
reports audit **f8258ab**, 36+ commits ahead of this tree. I verified by file/feature presence:
`note_fx.rs`, `loudness.rs`, `sampler.rs`, `presets.rs`, groups, looped/warped clip fields,
stem export, take lanes and Save Take As do **not** exist here. Items below are against
`9dbdb8e`; "Obsolete" is not "Done".

| Prior claim group | Verdict at `9dbdb8e` |
| --- | --- |
| Looped-clip retime/repeats, section ops destroying loops, warp splits, Note FX identity/arp, Sampler slices/limits, Groups/EnvFollower/sidechain, Return stems, Touch/Latch, stem normalization, master-FX removal, Save-Take-As overwrite | **Obsolete** — feature/files absent (grep + file inventory). |
| In-progress take invisible to project guards; guard-Save / undo during recording loses the take | **Still open** — `project_files.rs:197-204,502-543` only checks `is_dirty || gesture_in_progress`; `main.rs:881-936` has no session check; `recording.rs:32-48,391-421`. |
| Take written non-atomically to final path; write failure drops PCM | **Still open** — `audio_input.rs:388-407` `WavWriter::create` on destination; `recording.rs:673-680` drops `samples` on error; no park/retry. |
| In-process live third-party CLAP; no isolation/catch_unwind | **Still open** — `clap_host.rs:752` unsafe load, `:1525-1545` process on callback; no catch_unwind; scan/render are subprocesses. |
| Hardware All-Notes-Off / CC64 never correctly reaches CLAP instruments | **Still open** — `graph.rs:1199-1212` clears synth damper/held notes only; `:1179-1188` CC64-down armed-only; `midi_in.rs:82`. |
| Engine/UI command and render queues drain without budget/backpressure | **Still open** — `graph.rs:1149,1218,1416` while-pop; `engine_commands.rs` unbounded VecDeque; P2 above. |
| CI feature/macOS/release-cdylib blind spots | **Still open** — `.github/workflows/ci.yml:16-17,30-32`. |
| `sanitize_sample` contract divergence | **Still open** — `audio_file.rs:226-232` vs `clap_host.rs:1665-1667` (P1). |
| Unbounded project/MIDI/clipboard ingestion and decoded-cache memory | **Still open** — `model.rs:1223-1226`, `midi.rs:180-182`, `audio_file.rs:150-155,286-395`; no aggregate budget. |
| Zero tests in worker/sync/media/host/keyboard/settings modules | **Still open** — counts above (P2). |
| Installer destructive copy / unverified assets / hard-coded target dir | **Still open** — scripts lines above (P2). |
| `clack-extensions` unpinned; `metrics.ps1` Windows-only; theme dead-code blanket; docs drift | **Still open** — P3 above. |
| Mixer frozen-rack interactivity, slot-0 modulator remap, non-recordable auto-arm, inactive-take relink | **Done (equivalents)** — `track_inspector.rs:67-79` short-circuits frozen; `:389-393` drops slot-0 lanes on swap; `recording.rs:304-328` rejects Return/Frozen; `media.rs:270-287` rewrites every referencing clip. |
| `AUDIT_FINDINGS.md` | **Not present** in this tree; not verified. |

## Recommended sequence

1. **Sample sanitation (P1):** one shared clamp/finite policy at decode, CLAP output, and
   effect inputs; test `1e30`/`f32::MAX` through a test effect and Float32 export.
2. **Cheap UI-thread wins (P2):** cache the per-clip note preview (arrangement), maintain an
   incremental selection summary (status bar), and stop rebuilding `TempoMap`/undo labels
   every frame. These are independent and each has a headless test path.
3. **Save path (P2):** rewrite only tracks that need path changes, or serialize through a
   path-rewriting wrapper; test a 16×100k-note save's peak allocation and a reopened project.
4. **Back-pressure (P2):** coalesce any queued sequence swap, cap the UI backlog by
   count/bytes, and throttle sequence compilation during gestures; test a stalled ring.
5. **Gate (P2):** add feature/macOS/release-cdylib jobs, pin the toolchain, and fill the
   highest-value test gaps (worker timeout, media session race, keyboard pairing, tempo
   lane, save-path round-trip) before the next large refactor.
6. **Packaging (P2):** stage/verify installer assets and honor `CARGO_TARGET_DIR`.
7. **Architecture cleanup (P3):** prune the engine's `pub` surface and add the used root
   re-exports; size latency buffers lazily; drop the theme dead-code blanket. Sequence the
   god-file splits (timeline/piano_roll/main) after the P1/P2 fixes so their tests move with
   the code.

## Not checked

- No `cargo fmt`/`clippy`/`test`/feature/release command was run by me (parent owns the
  shared target); the gate figures are read from `/tmp/opencode/gates.log`. I did not
  independently reproduce the 215/1 count beyond the source `#[test]` inventory (216 attrs).
- No Windows/macOS build, no `--features asio/jack/pipewire/realtime*` compile, no runtime
  device/JACK/PipeWire/ASIO open, no release/LTO/MSRV build. Feature breakage is Likely, not
  proven.
- No manual GUI/listen/DPI/150% pass; no frame-time profiler, allocation profiler, or RSS
  measurement. All per-frame/per-save magnitudes are analytical (`Likely`), not measured.
- No crash/disk-full fault injection, fuzzing (project JSON/SMF/audio), `cargo-udeps`, or
  `cargo audit`; no semantic audit of `Cargo.lock` or plugin binaries. `metrics.ps1` was not
  run (Windows-oriented; Linux equivalents used). `.ttf` glyph contents were not audited.
- The primary checkout's working tree contains other agents' untracked reports; no tracked
  file was modified, and no pre-existing report was treated as a verified result.

## Appendix — inventory and metrics

`wc -l` per source file (all 60 under `crates/`):

```text
daw-core (10 files, 6,209 lines)
  818 command.rs      76 file_io.rs      457 history.rs      87 intervals.rs
   43 lib.rs         407 midi.rs        3166 model.rs       116 shared.rs
  471 tempo.rs       568 time.rs

daw-engine (14 files, 13,019 lines)
  447 audio_edit.rs   700 audio_file.rs   483 audio_input.rs 3028 clap_host.rs
 1094 export.rs       816 fx.rs          3287 graph.rs       288 host.rs
   45 lib.rs         359 metronome.rs     364 midi_in.rs     1278 sequencer.rs
  646 synth.rs        184 tempo_clip.rs

daw-plugins (9 files, 2,260 lines)
  107 chorus.rs      112 compressor.rs    118 delay.rs        357 drums.rs
  164 dsp.rs         600 framework.rs     234 keys.rs         396 lib.rs
  172 reverb.rs

daw-ui (26 files, 25,925 lines)
  167 app_settings.rs 254 audio_settings.rs 120 capture.rs    308 clap_sync.rs
  813 clap_ui.rs     542 clipboard.rs     251 clip_edit.rs    303 clip_process.rs
  242 command_palette.rs 212 engine_commands.rs 339 keyboard_input.rs 3024 main.rs
  310 media.rs        65 midi_input.rs    1682 mixer.rs       3441 piano_roll.rs
  231 plugin_worker.rs 1264 project_files.rs 986 recording.rs 367 status_bar.rs
  265 tempo_lane.rs  2835 theme.rs        5650 timeline.rs    674 track_inspector.rs
  368 track_render.rs 1212 transport.rs

overdaw-clap (1 file, 6 lines)
    6 lib.rs

Total: 60 files, 47,419 lines.
```

Tests per crate (source attrs / run): daw-core 56/56; daw-engine 81 attrs/80 run + 1
ignored (`audio_input.rs:465` device test); daw-plugins 12/12; daw-ui 67/67;
overdaw-clap 0/0. 216 attrs, 215 run, 1 ignored, 0 doc-tests. Zero-test files: 20
(`daw-core/lib.rs`, `daw-engine/lib.rs`, `daw-engine/host.rs`, five plugin kernels,
`daw-ui/{audio_settings,capture,clap_sync,command_palette,keyboard_input,media,midi_input,
plugin_worker,status_bar,tempo_lane,track_inspector}.rs`, `overdaw-clap/lib.rs`).

Pattern counts (whole workspace / production-only spot checks): `unsafe` 10 lines (2
production `PluginEntry::load` sites, `clap_host.rs:317,752`); `.lock()` 4 (MIDI handoff,
`midi_in.rs:126,130,282,283`, all `try_lock`/non-RT); `assert_no_alloc` 25 sites; no
`TODO/FIXME/XXX/HACK`; 497 `unwrap`/42 `expect` mostly tests, with production sites read
in context. Manifest inventory: root `Cargo.toml` 36 lines, five crate manifests, tracked
`Cargo.lock` (529 packages, one `clack-*`/`cpal`/`rtrb` version each, structurally checked).
CI: `.github/workflows/ci.yml` 32 lines. Scripts: 3 files. Plugins: README + valid JSON
manifest (17 entries).
