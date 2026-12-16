# OverDAW

OverDAW is a desktop digital audio workstation written in Rust. It records and
edits audio and MIDI, hosts CLAP plug-ins (optionally in a separate process),
ships its own instruments and effects, and can turn recorded or imported audio
into MIDI.

## Workspace

| Crate | What it holds |
| --- | --- |
| `daw-core` | The project model, editing operations, tempo and meter maps, and project file loading and saving. |
| `daw-engine` | The real-time audio graph, sequencer, synth, effects, audio file decoding, export, MIDI input and output, audio devices, and CLAP hosting. |
| `daw-plugins` | The built-in instruments and effects, listed in [plugins/README.md](plugins/README.md). |
| `daw-transcribe` | Audio to MIDI: stem separation, transcription and import. See [AUDIO_TO_MIDI.md](AUDIO_TO_MIDI.md). |
| `daw-ui` | The egui desktop application. |
| `overdaw-clap` | Packages the built-in plug-ins as `OverDAW.clap` for other hosts. |

## Building

The repository pins its Rust version in `rust-toolchain.toml`, so `rustup`
installs the right toolchain on the first build.

On Linux, install the audio and windowing headers first:

```sh
sudo apt-get install libasound2-dev libudev-dev libxkbcommon-dev
```

Then run the app:

```sh
cargo run --release -p daw-ui
```

Optional features, passed to `daw-ui`:

- `jack`, `pipewire`, `asio`: extra audio backends.
- `onnx`: neural stem separation and transcription through ONNX Runtime.
  `cuda`, `directml`, `coreml`, `rocm` and `migraphx` add GPU providers.

## Testing

CI runs the same steps on Linux, Windows and macOS:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build -p daw-engine --bin overdaw-plugin-host
cargo test --workspace
```

The plug-in isolation tests need the `overdaw-plugin-host` binary, so build it
before running the tests.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
