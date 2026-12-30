# Installers

OverDAW ships as:

| Platform | Files | Notes |
| --- | --- | --- |
| Windows x64 | `overdaw_<version>_x64-setup.exe` | NSIS installer. Installs for the current user without an admin prompt, with Start menu and uninstall entries. |
| macOS (Apple Silicon and Intel) | `OverDAW_<version>_<arch>.dmg`, `OverDAW_<version>_<arch>.app.zip` | Drag-to-Applications disk image, plus the bare app in a zip. Needs macOS 11 or newer. |
| Linux x64 | `overdaw_<version>_amd64.deb`, `overdaw_<version>_x86_64.AppImage` | The `.deb` installs `overdaw` and a desktop entry. The AppImage runs anywhere with glibc 2.35+ and FUSE 2 (`libfuse2`). |

Every package puts the DAW (`overdaw`) and its out-of-process CLAP host
(`overdaw-plugin-host`) side by side, where the engine looks for the host.
The app icon lives in `crates/daw-ui/assets/icon/` (PNG sizes, `.ico` and
`.icns`); the window uses the same artwork.

## Building

The [Release installers](../.github/workflows/release.yml) workflow builds all
of them on GitHub's runners:

- **Manually:** Actions → Release installers → Run workflow. The installers
  are attached to the run as build artifacts.
- **A `packaging/...` branch:** every push test-builds them the same way.
- **A version tag:** push `v0.1.0` (it must match `version` in the root
  `Cargo.toml`) and the workflow also creates a **draft** GitHub Release with
  the installers attached. Nothing is public until you publish the draft.

To build locally for the machine you are on:

```sh
cargo install cargo-packager --locked --version 0.11.8
python3 scripts/package.py            # writes dist/<target>/
python3 scripts/package.py --formats deb
```

Linux needs the same headers as a normal build plus JACK's
(`libjack-jackd2-dev`). On macOS, `--target x86_64-apple-darwin` builds the
Intel version on an Apple Silicon Mac.

## What each build includes

- **Linux:** ALSA and JACK. JACK is loaded at runtime, so the app still
  starts where JACK is not installed. PipeWire works through its ALSA and
  JACK layers. LV2 plug-ins are hosted through lilv: the `.deb` depends on
  `liblilv-0-0` and the AppImage bundles it. Building needs `liblilv-dev`.
- **macOS:** Core Audio.
- **Windows:** WASAPI. ASIO is not included: the ASIO SDK comes under
  Steinberg's own license (proprietary or GPLv3), which needs a decision
  before an ASIO build is distributed. Build with `--features daw-ui/asio`
  once that is settled.
- **Neural Audio to MIDI** (all but Intel Macs, which ONNX Runtime no longer
  supports): ONNX Runtime plus three small models, Basic Pitch (notes), OaF
  Drums and CREPE Tiny (pitch), in a `neural` folder with their licenses.
  `packaging/neural/manifest.json` pins every file by SHA-256. The runtime is
  opened on first use; where it cannot load, the built-in detectors are used.
  `scripts/smoke-neural.py` checks it inside a built package.
- **Not included anywhere:** HTDemucs stem separation (258 MB, several GB of
  memory) and the noncommercial MuScriptor and guitar models. Splitting a full
  song uses the built-in filters. Build with `--features daw-ui/onnx` for these.

## Opening songs

`overdaw Song.overdaw.json` opens that song.

- **Linux:** the packages register the song file type, so a double-click in
  the file manager opens it in OverDAW. (The AppImage needs an integration
  tool such as AppImageLauncher for that.)
- **Windows and macOS:** no file type is registered. Both go by what follows
  the last dot, so songs look like any other `.json` file, and claiming those
  would take every JSON file away from the user's editor. On Windows,
  *Open with → Choose another app* works. macOS hands files over in an
  Apple event, which OverDAW does not read yet: use *Open* or drop the song on
  the window.

## Signing

Without certificates the builds are unsigned, so the first launch shows a
warning:

- **Windows:** SmartScreen says "Windows protected your PC". Choose
  *More info → Run anyway*.
- **macOS:** the app is ad-hoc signed. macOS says it cannot check the app
  for malware; open *System Settings → Privacy & Security* and choose
  *Open Anyway*.

To sign, add these repository secrets and the workflow picks them up:

- **macOS** (Apple Developer Program): `APPLE_SIGNING_IDENTITY` (for example
  `Developer ID Application: Your Name (TEAMID)`), `APPLE_CERTIFICATE`
  (the `.p12` export, base64), `APPLE_CERTIFICATE_PASSWORD`, and for
  notarization `APPLE_ID`, `APPLE_PASSWORD` (an app-specific password) and
  `APPLE_TEAM_ID`. Signed builds use the hardened runtime with the
  entitlements in `macos/entitlements.plist` (audio input, third-party
  CLAP plug-ins).
- **Windows:** not wired up yet. cargo-packager supports
  `windows.certificateThumbprint` or a custom `windows.signCommand` (for
  example Azure Trusted Signing) in `Packager.toml`.
