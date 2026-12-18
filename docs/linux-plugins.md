# Third-party plug-ins on Linux

Status: phase 1 (LV2) implemented. Phase 2 (VST3) not started.

## Where we are

On Windows and macOS, OverDAW hosts VST3, AU and CLAP through the `plughost`
crate (pinned `=0.4.2`, enabled by `cfg(plugin_bridge)` in
`crates/daw-engine/build.rs`). `plughost` has no Linux backend, so before this
work a Linux build could load only CLAP plug-ins.

Every build can run a third-party plug-in in a separate process, the portable
`overdaw-plugin-host` child (`crates/daw-engine/src/child_host.rs`). The DAW
talks to it over stdin/stdout. Audio crosses through the ring transport in
`plugin_isolation.rs`, so a crash or a hang in the plug-in silences one node and
marks it crashed instead of taking the DAW down.

Linux users mostly have LV2 plug-ins (x42, LSP, Calf, Dragonfly, ZynAddSubFX,
Surge XT, Vital ports, distribution packages), plus a growing set of CLAP and
Linux VST3 builds. A public release has to cover LV2 first, then VST3.

## Phase 1: LV2, only in the isolated child

### Decisions

- **Out of process, always.** LV2 plug-ins never load in the DAW process. Even
  their metadata is read by `overdaw-plugin-host`. The DAW keeps no in-process
  "shadow" instance, which CLAP isolation does keep for parameter lists.
- **Library:** [`livi`](https://crates.io/crates/livi) 0.9, a maintained Rust
  host library over [lilv](https://drobilla.net/software/lilv.html), the
  reference LV2 host library. livi handles URID mapping, options, the worker
  extension, atom sequences and the State extension.
- **Cargo feature:** `lv2` on `daw-engine`, on by default. The `livi` and
  `libc` dependencies are Linux-only, so the feature does nothing on Windows
  and macOS. `build.rs` turns it into `cfg(lv2_host)` (Linux and feature on).
  `--no-default-features` builds a Linux DAW without lilv; LV2 bundles are
  then neither listed nor loadable.
- **Stable ID:** `lv2:<plugin URI>` in `ClapPluginConfig::plugin_id`, the
  same format-prefixed scheme as `vst3:` and `au:`. `bundle_path` is the
  `.lv2` bundle directory, which lets a project relink to a bundle that moved.

### Discovery

`clap_host/lv2.rs` and `clap_host/discovery.rs`:

1. Search directories: every entry of `LV2_PATH`, then `~/.lv2`,
   `/usr/local/lib/lv2`, `/usr/lib/lv2`, the 64-bit (`lib64`) and Debian
   multiarch (`lib/<triplet>`) variants. They join the CLAP search list, so
   `bundle_path_loads_here` and project relinking cover LV2 too.
2. Bundles: directories named `*.lv2`. Specification bundles (`atom.lv2`,
   `core.lv2`, ...) are skipped by reading `manifest.ttl` and keeping only
   bundles that declare an `lv2:Plugin`. This is a small prefix-aware scan,
   not a Turtle parser.
3. Each bundle is described by `overdaw-plugin-host --scan-lv2 <bundle>`,
   which loads only that bundle into a lilv world and writes one record per
   plug-in (URI, name, author, classes, audio in/out counts, MIDI input). The
   app's existing per-bundle scan worker calls this, with a timeout, so
   neither lilv nor plug-in code runs in the DAW.
4. Records become `DiscoveredClapPlugin` entries, so the browser lists them
   with no UI change. A plug-in is an **instrument** if it has the
   `lv2:InstrumentPlugin` class, or has audio outputs, a MIDI input and no
   audio inputs. It is an **effect** if it is not an instrument and has
   audio inputs and outputs. Anything else (analysers, MIDI-only tools,
   CV-only modules) is not listed. LV2 class names become browser search
   features (`lv2:DelayPlugin` → `delay`), plus `instrument` or `audio-effect`.
   Plug-ins requiring host features livi lacks are dropped during the scan.

### Hosting

- `LoadedClapPlugin::load_configured` and `load_from_path` send any `lv2:` ID
  to the child. The UI always shows LV2 as isolated (the same "always runs in
  a separate process" label VST3 gets).
- The INIT handshake reply now carries a **descriptor**: audio input and
  output counts, whether there is a MIDI input, and the parameter list
  (ID, name, group, range, default, current value, stepped flag, scale-point
  labels). The child sends it for CLAP too. Wire version 4 → 5.
- The DAW builds a **child-only node** from the descriptor: the same
  `ClapAudioNode` and `LoadedClapPlugin` types, with an `AudioInstance::Child`
  / `MainInstance::Child` variant instead of an in-process plug-in. All
  existing rack, automation, bypass, crash and latency code is reused.
- **Live playback** uses the ring transport (two 256-frame quanta of added
  latency, reported for delay compensation). **Offline** loads (export, the
  safety probe) use a synchronous pipe instead, because the ring plays each
  quantum on a wall-clock deadline and a faster-than-real-time render would
  miss them all.
- **Audio:** stereo in and out on the DAW side. A mono plug-in input hears
  (L+R)/2 and a mono output feeds both sides. Ports beyond two, CV inputs and
  extra atom inputs get silence or empty sequences.
- **MIDI:** notes, CC, pitch bend, channel and poly pressure go to the first
  atom input that supports `midi:MidiEvent`, at their sample offsets.
  All-notes-off sends CC 123 and a sustain release on all 16 channels.
- **Parameters:** each input control port is one generic parameter, with the
  port index as ID, through the existing generic-controls path. Toggled,
  integer and enumeration ports are stepped. Scale points become value
  labels. Modulation adds to the base value, clamped to the range.
- **Latency:** read from the `lv2:latency` control output after one silent
  block at load, the way jalv does it.
- **State:** the LV2 State extension through lilv, including port values.
  The blob saved in the project is `ODLV2` + version + a port-value table +
  the lilv state as Turtle. The value table refreshes the generic controls
  after a save without another round trip. Loading accepts plain Turtle too.
- **Robustness:** the child moves its protocol pipe to a private file
  descriptor and points fd 1 at stderr, so a plug-in that prints to stdout
  cannot corrupt the protocol. Scans have a timeout and kill the helper.

### Not in phase 1

- Native editors (LV2 UI extension, X11/Gtk/Qt embedding). Generic controls
  only. Later: host the UI in the child with `suil`, as a floating window.
- Time and transport (`time:Position` atoms) for tempo-synced plug-ins.
- Sidechain inputs, multi-bus output, CV, MIDI output.
- Presets (`pset:Preset`) in the browser. State save and restore works.
- Plug-in-written files in state (`state:makePath`, `state:mapPath`).
  Plug-ins that save sample paths keep absolute paths.
- Parameter output from plug-ins (`patch:Set` on atom outputs, control
  outputs other than latency).

## Phase 2: VST3 on Linux (options)

| Option | What it takes | For | Against |
| --- | --- | --- | --- |
| A. Linux backend in `plughost` upstream | X11/`XEmbed` editor hosting, `.so` loading, run loop (`IRunLoop`) | One VST3 code path on all OSes; shared-memory transport and editors come with it | Depends on upstream accepting and maintaining it; we pin `=0.4.2` |
| B. Own VST3 host in the child (`vst3` bindings crate) | Module loading, `IComponent`/`IAudioProcessor`, `IEditController`, parameter sync, state (`IBStream`), bus arrangement | Full control; reuses the child protocol and generic controls from phase 1 | Most code; VST3's COM model and threading rules are easy to get wrong |
| C. Wrap with an external bridge (`yabridge`-style) | Nothing native | Little work | Not shippable as our default; Windows plug-ins under Wine are a different product |

Recommendation: start with **A**. Upstream has the abstractions, and macOS and
Windows already prove our integration. If upstream does not want it within a
release cycle, fall back to **B** in the child, reusing the child-only node,
the descriptor handshake and the synchronous offline transport built here.
Editors are the hard part on Linux in either case: VST3 Linux editors expect
an X11 parent window and an `IRunLoop` from the host.

## Build dependencies

- Debian/Ubuntu: `sudo apt-get install liblilv-dev` (pulls in `lv2-dev`,
  `libserd-dev`, `libsord-dev`, `libsratom-dev`).
- Fedora: `sudo dnf install lilv-devel`.
- Arch: `sudo pacman -S lilv`.

The `lilv` crate finds the library with `pkg-config` (`lilv-0`). No bindgen or
libclang is needed. To build without it: `--no-default-features` on
`daw-engine` (the app then lists no LV2 plug-ins).

## Licensing

| Component | License | Notes |
| --- | --- | --- |
| `livi` 0.9 | MIT | |
| `lilv` crate 0.3 / `lilv-sys` 0.3 | MIT | Bindings only |
| `lv2-sys` 2 | MIT OR Apache-2.0 | |
| `lv2_raw` 0.3 | ISC OR MIT OR Apache-2.0 | |
| `ringbuf` 0.5 | MIT OR Apache-2.0 | |
| `libc` 0.2 | MIT OR Apache-2.0 | |
| lilv (C library) | ISC | Linked dynamically from the system |
| serd, sord, sratom, zix (lilv's dependencies) | ISC | |
| LV2 specification and headers | ISC | |

All are permissive and compatible with OverDAW's MIT OR Apache-2.0. ISC needs
the copyright notice kept in distributions that bundle the libraries. That
matters only if a release ships lilv inside an AppImage or Flatpak rather
than depending on the distribution package.

Plug-ins themselves are separate programs loaded at run time in a separate
process. Their licenses (x42 and LSP are GPL) do not affect OverDAW's.

## Testing

- Unit tests: search-path assembly, manifest filtering, classification, the
  scan record format, the descriptor and state-blob formats.
- A tiny C test plug-in pair (`crates/daw-engine/tests/fixtures/lv2/`) is
  compiled with `cc` during the tests: a stereo gain effect and a MIDI-driven
  instrument. The round-trip, state, MIDI and crash tests use them and skip
  when no C compiler is available.
- A smoke test loads the first installed stereo LV2 effect it finds and skips
  when there is none.
- The crash test kills the child mid-playback and checks that the node turns
  silent and reports a crash.
