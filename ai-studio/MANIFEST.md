# OverDAW - AI Studio context manifest

- Snapshot: `587a62c` (main) on 2026-12-11 14:38
- Repository: https://github.com/haydawgg/over_daw.git
- Working tree: clean tracked tree (untracked files ignored)
- Approximate tokens use bytes / 3.5; AI Studio reports the exact count.

## Recommended upload sets

| Set | Files | Size | ~Tokens | Notes |
|---|---:|---:|---:|---|
| Backend / engine | 10 | 2.69 MB | 807071 | 00, 01, 02, B1-B7. Best for engine, CLAP, DSP, persistence, recording and tests. |
| UI | 7 | 3.09 MB | 927223 | 00, 01, B2, U1-U4. Near the 1M-token limit; drop a pack if AI Studio truncates. |
| Everything | 14 | 5.08 MB | 1522470 | Exceeds a 1M-token context. Use only as a reference inventory. |

## Pack inventory

| Pack | Source files | Source size | Pack size | ~Tokens | SHA-256 (first 16) |
|---|---:|---:|---:|---:|---|
| `02-AUDIT-AND-DESIGN-NOTES.md` | 14 | 158.3 KB | 160.6 KB | 46987 | `43e19a4ab68cfa32` |
| `B1-MANIFESTS-AND-CI.md` | 10 | 27.5 KB | 29.1 KB | 8502 | `049d03fa424350ae` |
| `B2-DAW-CORE.md` | 17 | 689.4 KB | 692.0 KB | 202467 | `be057eeaf0bc62d5` |
| `B3-DAW-ENGINE-GRAPH-RENDER.md` | 12 | 638.1 KB | 640.1 KB | 187262 | `23d154a3b96604bf` |
| `B4-DAW-ENGINE-IO-CLAP.md` | 11 | 507.6 KB | 509.5 KB | 149067 | `9f962b346c06bc69` |
| `B5-DAW-ENGINE-AUDIO-TO-MIDI.md` | 10 | 368.3 KB | 370.3 KB | 108338 | `0f7b555487b7e50e` |
| `B6-DAW-PLUGINS.md` | 19 | 279.6 KB | 282.6 KB | 82678 | `81d4351988c999ae` |
| `B7-TESTS-AND-GOLDENS.md` | 11 | 40.2 KB | 42.4 KB | 12414 | `b431db9b6e725517` |
| `U1-DAW-UI-SHELL-TIMELINE.md` | 10 | 771.9 KB | 773.6 KB | 226320 | `dbcf06c0070f45e2` |
| `U2-DAW-UI-EDITING-PIANO-ROLL.md` | 15 | 567.4 KB | 569.8 KB | 166717 | `f50781a2dedbe332` |
| `U3-DAW-UI-MIXER-RECORDING.md` | 11 | 696.8 KB | 698.7 KB | 204421 | `43ed00d1bfc6b63c` |
| `U4-DAW-UI-PROJECT-PLUGINS.md` | 7 | 401.8 KB | 403.1 KB | 117942 | `ea38a8ba5540fa78` |

## Hand-maintained files

| File | Size | SHA-256 (first 16) |
|---|---:|---|
| `00-START-HERE.md` | 7.3 KB | `76df6425e27609d0` |
| `01-PROJECT-CONTEXT.md` | 24.7 KB | `577a5a38e59a5290` |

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
