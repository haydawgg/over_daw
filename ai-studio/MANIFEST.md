# OverDAW - AI Studio context manifest

- Snapshot: `1fd465d` (main) on 2026-12-11 21:56
- Repository: https://github.com/haydawgg/over_daw.git
- Working tree: modified tracked files (packs contain the working tree)
- Approximate tokens use bytes / 3.5; AI Studio reports the exact count.

## Recommended upload sets

| Set | Files | Size | ~Tokens | Notes |
|---|---:|---:|---:|---|
| Backend / engine | 10 | 2.84 MB | 852085 | 00, 01, 02, B1-B7. Best for engine, CLAP, DSP, persistence, recording and tests. |
| UI | 7 | 3.16 MB | 946415 | 00, 01, B2, U1-U4. Near the 1M-token limit; drop a pack if AI Studio truncates. |
| Everything | 14 | 5.27 MB | 1580163 | Exceeds a 1M-token context. Use only as a reference inventory. |

## Pack inventory

| Pack | Source files | Source size | Pack size | ~Tokens | SHA-256 (first 16) |
|---|---:|---:|---:|---:|---|
| `02-AUDIT-AND-DESIGN-NOTES.md` | 15 | 161.9 KB | 164.4 KB | 48085 | `71cd1c7e445c9734` |
| `B1-MANIFESTS-AND-CI.md` | 10 | 27.5 KB | 29.1 KB | 8509 | `7d86f00b7832a40e` |
| `B2-DAW-CORE.md` | 17 | 709.5 KB | 712.1 KB | 208335 | `a45fdbbe252565b1` |
| `B3-DAW-ENGINE-GRAPH-RENDER.md` | 12 | 676.4 KB | 678.4 KB | 198474 | `2c178b7aa327dea9` |
| `B4-DAW-ENGINE-IO-CLAP.md` | 13 | 576.5 KB | 578.7 KB | 169323 | `c1092f6cec26718d` |
| `B5-DAW-ENGINE-AUDIO-TO-MIDI.md` | 10 | 383.4 KB | 385.5 KB | 112783 | `8175a6a4828dc215` |
| `B6-DAW-PLUGINS.md` | 19 | 284.7 KB | 287.6 KB | 84155 | `60e2c28841286f77` |
| `B7-TESTS-AND-GOLDENS.md` | 11 | 40.2 KB | 42.4 KB | 12417 | `8b49e2d3b043abed` |
| `U1-DAW-UI-SHELL-TIMELINE.md` | 10 | 774.7 KB | 776.4 KB | 227141 | `cc86601f79340528` |
| `U2-DAW-UI-EDITING-PIANO-ROLL.md` | 15 | 568.9 KB | 571.3 KB | 167156 | `ceb95a1304a105e2` |
| `U3-DAW-UI-MIXER-RECORDING.md` | 11 | 734.1 KB | 736.0 KB | 215347 | `60233e8fed89f789` |
| `U4-DAW-UI-PROJECT-PLUGINS.md` | 7 | 403.5 KB | 404.8 KB | 118433 | `4a5dec87d1773dde` |

## Hand-maintained files

| File | Size | SHA-256 (first 16) |
|---|---:|---|
| `00-START-HERE.md` | 7.3 KB | `22545108e5e2fa0e` |
| `01-PROJECT-CONTEXT.md` | 26.9 KB | `f1dd7dc60c3f9995` |

## Pack contents

### `02-AUDIT-AND-DESIGN-NOTES.md`

- `audit/AUDIT_FINDINGS.md`
- `audit/IMPLEMENTATION_STATUS.md`
- `audit/ROADMAP-2026-12-11.md`
- `audit/REVIEW_BRIEF.md`
- `audit/ARCHITECTURE_IMPLEMENTATION_PLAN.md`
- `audit/DEEP_ANALYSIS-2026-12-11.md`
- `audit/DEEP_ANALYSIS-2026-12-09-verify.md`
- `audit/REMEDIATION-2026-12-11.md`
- `audit/REMEDIATION-2026-12-11-pass2.md`
- `audit/REMEDIATION-2026-12-11-pass3.md`
- `audit/REMEDIATION-2026-12-11-pass4.md`
- `audit/REMEDIATION-2026-12-12-pass5.md`
- `audit/DESIGN-routing-plan.md`
- `audit/DESIGN-plugin-isolation.md`
- `audit/DESIGN-streaming-io.md`

### `B1-MANIFESTS-AND-CI.md`

- `Cargo.toml`
- `.gitignore`
- `.github/workflows/ci.yml`
- `scripts/build-overdaw-clap.ps1`
- `scripts/build-overdaw-clap.sh`
- `scripts/install-free-clap-plugins.ps1`
- `plugins/README.md`
- `plugins/free-clap-plugins.json`
- `crates/overdaw-clap/Cargo.toml`
- `crates/overdaw-clap/src/lib.rs`

### `B2-DAW-CORE.md`

- `crates/daw-core/Cargo.toml`
- `crates/daw-core/src/lib.rs`
- `crates/daw-core/src/model.rs`
- `crates/daw-core/src/command.rs`
- `crates/daw-core/src/history.rs`
- `crates/daw-core/src/tempo.rs`
- `crates/daw-core/src/time.rs`
- `crates/daw-core/src/midi.rs`
- `crates/daw-core/src/file_io.rs`
- `crates/daw-core/src/takes.rs`
- `crates/daw-core/src/plugin_refs.rs`
- `crates/daw-core/src/master_fx_migration.rs`
- `crates/daw-core/src/track_template.rs`
- `crates/daw-core/src/voice.rs`
- `crates/daw-core/src/shared.rs`
- `crates/daw-core/src/intervals.rs`
- `crates/daw-core/src/base64.rs`

### `B3-DAW-ENGINE-GRAPH-RENDER.md`

- `crates/daw-engine/Cargo.toml`
- `crates/daw-engine/src/lib.rs`
- `crates/daw-engine/src/host.rs`
- `crates/daw-engine/src/graph.rs`
- `crates/daw-engine/src/routing_plan.rs`
- `crates/daw-engine/src/fx.rs`
- `crates/daw-engine/src/export.rs`
- `crates/daw-engine/src/tempo_clip.rs`
- `crates/daw-engine/src/metronome.rs`
- `crates/daw-engine/src/loudness.rs`
- `crates/daw-engine/src/synth.rs`
- `crates/daw-engine/src/fft.rs`

### `B4-DAW-ENGINE-IO-CLAP.md`

- `crates/daw-engine/src/clap_host.rs`
- `crates/daw-engine/src/plugin_isolation.rs`
- `crates/daw-engine/src/child_host.rs`
- `crates/daw-engine/src/bin/overdaw-plugin-host.rs`
- `crates/daw-engine/src/audio_file.rs`
- `crates/daw-engine/src/audio_input.rs`
- `crates/daw-engine/src/audio_edit.rs`
- `crates/daw-engine/src/sample_refs.rs`
- `crates/daw-engine/src/sequencer.rs`
- `crates/daw-engine/src/note_fx.rs`
- `crates/daw-engine/src/midi_in.rs`
- `crates/daw-engine/src/midi_out.rs`
- `crates/daw-engine/src/ext_tools.rs`

### `B5-DAW-ENGINE-AUDIO-TO-MIDI.md`

- `crates/daw-engine/src/audio_to_midi/mod.rs`
- `crates/daw-engine/src/audio_to_midi/ingest.rs`
- `crates/daw-engine/src/audio_to_midi/worker.rs`
- `crates/daw-engine/src/audio_to_midi/stems.rs`
- `crates/daw-engine/src/audio_to_midi/transcribe.rs`
- `crates/daw-engine/src/audio_to_midi/multi_instrument.rs`
- `crates/daw-engine/src/audio_to_midi/drum_kit.rs`
- `crates/daw-engine/src/audio_to_midi/musical.rs`
- `crates/daw-engine/src/audio_to_midi/profile.rs`
- `crates/daw-engine/src/audio_to_midi/soundfont.rs`

### `B6-DAW-PLUGINS.md`

- `crates/daw-plugins/Cargo.toml`
- `crates/daw-plugins/src/lib.rs`
- `crates/daw-plugins/src/framework.rs`
- `crates/daw-plugins/src/host_api.rs`
- `crates/daw-plugins/src/presets.rs`
- `crates/daw-plugins/src/dsp.rs`
- `crates/daw-plugins/src/drum_rack.rs`
- `crates/daw-plugins/src/sampler.rs`
- `crates/daw-plugins/src/gm_player.rs`
- `crates/daw-plugins/src/keys.rs`
- `crates/daw-plugins/src/drums.rs`
- `crates/daw-plugins/src/chorus.rs`
- `crates/daw-plugins/src/compressor.rs`
- `crates/daw-plugins/src/delay.rs`
- `crates/daw-plugins/src/eq.rs`
- `crates/daw-plugins/src/limiter.rs`
- `crates/daw-plugins/src/reverb.rs`
- `crates/daw-plugins/src/saturator.rs`
- `crates/daw-plugins/src/test_plugins.rs`

### `B7-TESTS-AND-GOLDENS.md`

- `crates/daw-engine/tests/golden.rs`
- `crates/daw-engine/tests/transcription_accuracy.rs`
- `crates/daw-engine/tests/golden/fx_chain.txt`
- `crates/daw-engine/tests/golden/group_and_return.txt`
- `crates/daw-engine/tests/golden/hires_resample_pitch.txt`
- `crates/daw-engine/tests/golden/lfo_and_automation.txt`
- `crates/daw-engine/tests/golden/looped_audio.txt`
- `crates/daw-engine/tests/golden/note_fx_chord_arp.txt`
- `crates/daw-engine/tests/golden/sampler.txt`
- `crates/daw-engine/tests/golden/sidechain_from_group.txt`
- `crates/daw-engine/tests/golden/synth_dry.txt`

### `U1-DAW-UI-SHELL-TIMELINE.md`

- `crates/daw-ui/Cargo.toml`
- `crates/daw-ui/src/main.rs`
- `crates/daw-ui/src/timeline.rs`
- `crates/daw-ui/src/theme.rs`
- `crates/daw-ui/src/transport.rs`
- `crates/daw-ui/src/status_bar.rs`
- `crates/daw-ui/src/workspace_layout.rs`
- `crates/daw-ui/src/app_settings.rs`
- `crates/daw-ui/src/modal_focus.rs`
- `crates/daw-ui/src/capture.rs`

### `U2-DAW-UI-EDITING-PIANO-ROLL.md`

- `crates/daw-ui/src/piano_roll.rs`
- `crates/daw-ui/src/audio_clip_editor.rs`
- `crates/daw-ui/src/clip_edit.rs`
- `crates/daw-ui/src/clip_process.rs`
- `crates/daw-ui/src/clipboard.rs`
- `crates/daw-ui/src/edit.rs`
- `crates/daw-ui/src/auto_write.rs`
- `crates/daw-ui/src/keyboard_input.rs`
- `crates/daw-ui/src/command_palette.rs`
- `crates/daw-ui/src/midi_learn.rs`
- `crates/daw-ui/src/chord_detect.rs`
- `crates/daw-ui/src/tempo_lane.rs`
- `crates/daw-ui/src/track_templates.rs`
- `crates/daw-ui/src/clap_matcher.rs`
- `crates/daw-ui/src/track_render.rs`

### `U3-DAW-UI-MIXER-RECORDING.md`

- `crates/daw-ui/src/mixer.rs`
- `crates/daw-ui/src/device_chain.rs`
- `crates/daw-ui/src/track_inspector.rs`
- `crates/daw-ui/src/recording.rs`
- `crates/daw-ui/src/recording_journal.rs`
- `crates/daw-ui/src/audio_settings.rs`
- `crates/daw-ui/src/sample_browser.rs`
- `crates/daw-ui/src/spectrum.rs`
- `crates/daw-ui/src/tuner.rs`
- `crates/daw-ui/src/engine_commands.rs`
- `crates/daw-ui/src/midi_input.rs`

### `U4-DAW-UI-PROJECT-PLUGINS.md`

- `crates/daw-ui/src/project_files.rs`
- `crates/daw-ui/src/audio_to_midi.rs`
- `crates/daw-ui/src/clap_ui.rs`
- `crates/daw-ui/src/plugin_worker.rs`
- `crates/daw-ui/src/clap_sync.rs`
- `crates/daw-ui/src/plugin_probe.rs`
- `crates/daw-ui/src/media.rs`

## Notes

- Every source file is verbatim at the snapshot above; paths match the repository.
- Packs are kept under 900 KB by default to stay below AI Studio's roughly 1 MB text-file upload limit.
- Re-run `scripts/make-ai-context.ps1` after source changes. It rewrites 02, B*, U* and this manifest; 00 and 01 are hand-maintained.
- The audit/design notes in 02 may contain line numbers from earlier commits; trust the source packs when they disagree.
