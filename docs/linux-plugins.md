# Third-party plug-ins on Linux

Status: phase 1 (LV2) and phase 2 (VST3) implemented, both with the
plug-ins' own editors. Third-party CLAP plug-ins run isolated by default, with
their editors. All three show their editors from `overdaw-plugin-host` (see
"Editors" below).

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
  (L+R)/2 and a mono output feeds both sides. Ports beyond two and CV inputs
  get silence. Atom inputs other than the MIDI one carry only the editor's
  messages (see "Editors"). Each atom port's buffer is 32 KiB, or the port's
  `rsz:minimumSize` when larger (up to 64 MiB).
- **MIDI:** notes, CC, pitch bend, channel and poly pressure go to the first
  atom input that supports `midi:MidiEvent`, at their sample offsets.
  All-notes-off sends CC 123 and a sustain release on all 16 channels.
- **Parameters:** each input control port is one generic parameter, with the
  port index as ID, through the existing generic-controls path. Toggled,
  integer and enumeration ports are stepped. Scale points become value
  labels. A port's `units:unit` sets how its value shows: the units
  extension's own units (dB, Hz, ms and so on), or the plug-in's
  `units:render` template or `units:symbol`. Modulation adds to the base
  value, clamped to the range.
- **Latency:** read from the `lv2:latency` control output after one silent
  block at load, the way jalv does it, and again after every block. Each
  block's reply carries it to the DAW, so delay compensation follows a
  change without reopening the project.
- **Sidechain:** audio inputs with `lv2:isSideChain` are fed from the
  track's sidechain route (a mono one hears both sides averaged, an unrouted
  one hears silence). They are not counted as main inputs.
- **State:** the LV2 State extension through lilv, including port values.
  The blob saved in the project is `ODLV2` + version + a port-value table +
  the lilv state as Turtle. The value table refreshes the generic controls
  after a save without another round trip. Loading accepts plain Turtle too.
- **Robustness:** the child moves its protocol pipe to a private file
  descriptor and points fd 1 at stderr, so a plug-in that prints to stdout
  cannot corrupt the protocol. Scans have a timeout and kill the helper.

### Not in phase 1

- Gtk, Qt and external (`kx:Widget`) LV2 editors. Only `ui:X11UI` editors
  open, which is what most current LV2 plug-ins ship (x42, LSP, DPF-based
  plug-ins). Others keep the generic controls. x42's meters, for example,
  ship only an external OpenGL editor, so they report no editor.
- Time and transport (`time:Position` atoms) for tempo-synced plug-ins.
- Multi-bus output, CV, MIDI output.
- Presets (`pset:Preset`) in the browser. State save and restore works.
- Plug-in-written files in state (`state:makePath`, `state:mapPath`).
  Plug-ins that save sample paths keep absolute paths.
- Parameter output from plug-ins as DAW parameters (`patch:Set` on atom
  outputs, control outputs other than latency). The plug-in's own editor
  gets both; the generic controls and automation do not.

## Editors, in the child

`overdaw-plugin-host` runs two threads. The protocol thread reads the DAW's
requests and runs the audio. The process's main thread (`child_main.rs`)
owns everything a format confines to a main thread, plus the editor: a
top-level X11 window (Xwayland on Wayland desktops), `child_editor.rs`. Its
loop polls the X11 connection, a wake pipe from the protocol thread, and the
descriptors and timers the plug-in registered. Opening or closing an editor
never blocks a block. The child answers `EDITOR` at once and reports the
window's state in each `BLOCK_OUT`. Wire version 5 → 6.

- **CLAP:** embedded X11 editors (`set_parent`, resizing both ways),
  falling back to the plug-in's own floating window. `posix-fd-support` is
  offered only in the child, where the loop polls the descriptors. Since
  isolation no longer costs the editor, third-party CLAP plug-ins now
  default to isolated on Linux, as on Windows and macOS.
- **LV2:** `ui:X11UI` editors load directly (no suil), `lv2_ui.rs`. The host
  provides `ui:parent`, `ui:resize`, `ui:idleInterface`, `ui:portMap`,
  `ui:noUserResize`/`fixedSize`, `options` (sample rate, update rate, scale
  factor), `instance-access`, and `urid:map`/`unmap` shared with the DSP.
  Control values flow both ways through shared state. Editor edits mark the
  state dirty, so the DAW's controls follow at the next save. Atom messages
  (`atom:eventTransfer`) flow both ways through two preallocated byte rings:
  what the editor writes to an atom input becomes an event at the start of
  the DSP's next block, and while an editor is open, every event the DSP
  writes to an atom output reaches it at its next idle. The audio thread
  never blocks or allocates for this. A full ring drops the newest
  messages; DSP messages from before an editor opened are discarded. This
  is how LSP's LV2 editors draw their graphs and how its samplers load
  files.
- **VST3:** `IPlugView` embedded in our window, with the host `IRunLoop` its
  frame provides (see below).

## Phase 2: VST3, in the child

We took option A from the earlier plan, done locally. `plughost-formats`
0.4.2 and `plughost-core` 0.4.2 are vendored under `vendor/` with a Linux
backend and patched in with `[patch.crates-io]`. `vendor/*/OVERDAW.md` lists
every change. The changes add:

- Linux module loading (`ModuleEntry`/`ModuleExit`,
  `Contents/<arch>-linux/*.so`).
- X11 editors (`kPlatformTypeX11EmbedWindowID`).
- A host `IRunLoop` on the editor frame.
- An editor probe.
- A controller-only value update.

On Windows and macOS the vendored crates behave exactly as upstream, and the
bridge keeps using them through `plughost`.

- **Out of process, always**, like LV2. Even the scan runs in the helper:
  `overdaw-plugin-host --scan-vst3 <bundle>` loads the module and lists its
  effect and instrument classes, with a timeout. A module that crashes while
  loading takes only the helper down.
- **IDs and state match the bridge.** The ID is `vst3:<class id>`, and the
  project stores `plughost_core::PluginState` bytes, so a VST3 plug-in's
  settings move between Linux, Windows and macOS. The helper's save reply
  wraps the state with the current control values (`ODVS3` + table), which
  refresh the DAW's generic controls; the project keeps only the state.
- **Threads:** the instance (controller, state, editor) lives on the child's
  main thread (`vst3_host::Vst3Main`). Its `BlockProcessor` runs on the
  protocol thread (`Vst3Audio`). Automation from the DAW goes to the
  processor with the block, and to the controller (so its editor follows)
  through a queue the main thread drains. The audio thread never waits on
  that queue. Edits made in the editor reach the processor through plughost
  and mark the state dirty.
- **Audio:** the plug-in's own main-bus widths first, then stereo
  (instruments: no input, or stereo when the plug-in insists). A mono input
  hears the average of both sides, and a mono output plays on both, as for
  CLAP. MIDI as for LV2. An effect's first auxiliary input bus is prepared
  beside the main buses, as the Windows/macOS bridge does, and fed from the
  track's sidechain route (silence when unrouted). A plug-in that refuses it
  runs on its main buses alone.
- **State is restored after the plug-in is prepared**, as the bridge does.
  LSP's VST3s crash when given a state before `setupProcessing`.
- **Parameters:** visible, writable parameters become generic controls,
  0..1 for continuous ones and whole steps (with the plug-in's choice names
  up to 128 steps) for stepped ones. Bypass is the host's. Values show as
  the plug-in's own text with its units (`-6.0 dB`), refreshed with each
  state save. Values between saves show as numbers.
- **Latency:** a latency change arrives as a restart request; the child
  prepares the plug-in again and reports the new latency with the next
  blocks.
- **Search paths:** `VST3_PATH`, then `~/.vst3`, `/usr/lib/vst3`,
  `/usr/local/lib/vst3`.

## Known gaps (all formats in the child)

- Gestures made in a plug-in's own editor are not recorded as automation; the
  edit itself is kept (it is in the plug-in's state).
- Multi-bus output and MIDI output.
- A change to the total latency of the longest signal path during an offline
  export stops the export with a latency
  error, as for CLAP, rather than rendering misaligned audio.
- During **live** Linux playback, an isolated CLAP plug-in still has an
  inactive copy in the DAW for its parameter list (the "shadow" instance).
  Offline exports and health probes honor the saved isolation setting:
  external isolated CLAP runs only in the helper, with no shadow or added
  transport latency; opting out still uses the local host. LV2 and VST3
  always use the helper. Install the DAW and its `overdaw-plugin-host`
  from the same build: an old helper did not report CLAP sidechains.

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
| `plughost-formats` / `plughost-core` 0.4.2 (vendored, patched) | MIT OR Apache-2.0 | Changes listed in `vendor/*/OVERDAW.md` |
| `vst3` 0.3 | MIT OR Apache-2.0 | Bindings; the test plug-in is its `gain` example |
| `x11rb` 0.13 | MIT OR Apache-2.0 | Pure-Rust X11 client for editor windows |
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
  compiled with `cc` during the tests: a stereo gain effect (with a unit, a
  mode that changes its latency, and a mono sidechain input) and a
  MIDI-driven instrument. The round-trip, state, MIDI and crash tests use them and skip
  when no C compiler is available.
- A smoke test loads the first installed stereo LV2 effect it finds and skips
  when there is none.
- The crash test kills the child mid-playback and checks that the node turns
  silent and reports a crash.
- The LV2 fixture has X11 editors (`overdaw_test_ui.c`). They draw nothing.
  The gain's editor writes a control value back, so the test checks that an
  editor edit reaches the DSP and the DAW's controls. The echo plug-in's
  editor sends an atom message. The DSP plays it as a level and replies on
  its atom output, but only when that output got its `rsz:minimumSize`.
  Hearing the reply, the editor sends a second message. So the test covers
  atoms in both directions and the buffer size. Both skip without a display.
- The VST3 tests bundle the `vst3_test_gain` example
  (`tests/fixtures/vst3/gain.rs`, built by `cargo test`). They cover the
  scan, a broken module, offline and live audio, automation, state in the
  bridge's format, and an editor view whose run-loop timer edits the gain.
  They skip when the example was not built (for example `cargo test --lib`).
  The example also has a mono-only class, and like LSP it refuses a state
  given before `setupProcessing`.
- Two opt-in tests run what is installed on the machine through the app's
  own load path (CLAPs are isolated as `clap_sync` does):

  ```bash
  cargo build -p daw-engine --bin overdaw-plugin-host --example vst3_test_gain
  # every plug-in: load, play, move a control, save, reload, play live
  cargo test -p daw-engine --lib installed_plugins_sweep -- --ignored --nocapture
  # editors by exact name, all formats, with screenshots
  OVERDAW_EDITORS="Surge XT|Compressor Stereo" OVERDAW_EDITOR_SHOTS=/tmp/shots \
    cargo test -p daw-engine --lib installed_editors_open -- --ignored --nocapture
  # LSP Sampler (LV2) loads a file sent the way its editor sends it
  cargo test -p daw-engine --lib installed_lsp_sampler -- --ignored
  ```

  `OVERDAW_SWEEP=<text>` limits the sweep to names, IDs or paths containing
  that text. On 2026-12-18 it passed all 675 plug-ins from LSP 1.2.37,
  Surge XT 1.3.4 and x42-plugins (200 CLAP, 275 LV2, 200 VST3), and the
  X11 editors of Surge XT, LSP and x42 opened in every format they ship.
  With atom messages, LSP's LV2 editors draw their graphs (compressor,
  equalizer, spectrum analyzer) like its CLAP and VST3 builds.
