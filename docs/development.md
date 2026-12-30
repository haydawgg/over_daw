# Building and developing OverDAW

To install and use OverDAW, start with the [README](../README.md). This page is for building it from source.

## Workspace

| Crate | What it holds |
| --- | --- |
| `daw-core` | The project model, editing operations, tempo and meter maps, and project file loading and saving. |
| `daw-engine` | The real-time audio graph, sequencer, synth, effects, audio file decoding, export, MIDI input and output, audio devices, and CLAP hosting. |
| `daw-plugins` | The built-in instruments and effects, listed in [plugins/README.md](../plugins/README.md). |
| `daw-transcribe` | Audio to MIDI: stem separation, transcription and import. See [docs/AUDIO_TO_MIDI.md](AUDIO_TO_MIDI.md). |
| `daw-mcp` | Live Co-Producer tools, musical notation, offline analysis and the local MCP bridge. |
| `daw-eval` | `overdaw-beat-eval`: scores how well models make beats with the co-producer tools. See [docs/mcp/beat-evals.md](mcp/beat-evals.md). |
| `daw-save` | Saving projects off the UI thread, crash-recovery snapshots, project-relative media paths and Collect All. See [docs/saving-and-recovery.md](saving-and-recovery.md). |
| `daw-ui` | The egui desktop application. |
| `overdaw-clap` | Packages the built-in plug-ins as `OverDAW.clap` for other hosts. |

## Building

The repository pins its Rust version in `rust-toolchain.toml`, so `rustup`
installs the right toolchain on the first build.

On Linux, install the audio and windowing headers, and lilv for LV2
plug-ins, first:

```sh
sudo apt-get install libasound2-dev libudev-dev libxkbcommon-dev liblilv-dev
```

On Fedora the lilv package is `lilv-devel`; on Arch it is `lilv`. To build
without LV2 support (and without lilv), pass `--no-default-features` to
`daw-engine`.

Build the isolated CLAP host and run the app:

```sh
cargo build --release -p daw-engine --bin overdaw-plugin-host
cargo run --release -p daw-ui
```

On Linux, keep `overdaw-plugin-host` beside `daw-ui` when installing the
release binaries. LV2 plug-ins (from `LV2_PATH`, `~/.lv2`, `/usr/lib/lv2`
and `/usr/local/lib/lv2`) always run inside it, so they also need the
helper. See [docs/linux-plugins.md](linux-plugins.md). The debug helper built for tests is not used by a release
build. Projects with isolated plug-ins need the helper to play them; OverDAW
will not silently switch those plug-ins to in-process playback.

Optional features, passed to `daw-ui`:

- `jack`, `pipewire`, `asio`: extra audio backends.
- `onnx`: neural stem separation and transcription through ONNX Runtime.
  Installers use `bundled-neural`: transcription only, with ONNX Runtime and
  small models as files that `scripts/package.py` adds beside the app.
  `cuda`, `directml`, `coreml`, `rocm` and `migraphx` add GPU providers.
- `youtube`: import audio from a YouTube or other video URL through `yt-dlp`
  and `ffmpeg`. Off by default; check the site's terms before downloading.

## Testing

CI runs the same steps on Linux, Windows and macOS:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build -p daw-engine --bin overdaw-plugin-host
cargo test --workspace
```

The plug-in isolation tests need the `overdaw-plugin-host` binary, so build it
before running the tests. The LV2 tests compile a small test plug-in with the
system C compiler (`cc`, or `$CC`) and skip when there is none.

## Installers

The [Release installers](../.github/workflows/release.yml) workflow builds the installers for every
platform. See [packaging](../packaging/README.md) for what each one includes, how to build them
locally, and signing.

## Experiments and evaluations

- The [Form studies design lab](../experiments/form-studies/README.md) compares three experimental
  interfaces. It is separate from the desktop application.
- [Beat evaluations](mcp/beat-evals.md) score how well models make beats with the Co-Producer tools.
