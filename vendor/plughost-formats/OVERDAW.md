# OverDAW changes to plughost-formats 0.4.2

Linux VST3 hosting, used only inside `overdaw-plugin-host` (see
`crates/daw-engine/src/vst3_host.rs`). Upstream supports macOS and Windows.

- `Cargo.toml`: `libloading` on Linux too.
- `src/vst3/module.rs`: a Linux `platform` module. It dlopens
  `Contents/<arch>-linux/<name>.so` with `RTLD_NOW | RTLD_LOCAL` and calls
  `ModuleEntry(handle)` / `ModuleExit()`, as the VST3 SDK specifies. The
  `compile_error!` allows Linux.
- `src/vst3/run_loop.rs` (new): the host side of
  `Steinberg::Linux::IRunLoop`. Event handlers and timers are kept per thread,
  and the host's main loop drives them with `watched_fds`, `dispatch_fd`,
  `next_timer` and `fire_due_timers`.
- `src/vst3/mod.rs`: declares `pub mod run_loop` on Linux.
- `src/vst3/editor.rs`:
  - `kPlatformTypeX11EmbedWindowID` on Linux.
  - `PlugFrame` also implements `IRunLoop` there, forwarding to `run_loop`.
  - `Editor::probe` creates and releases a view to tell whether one exists.
- `src/vst3/plugin.rs`:
  - `Plugin::has_editor` (the probe).
  - `Plugin::show_parameter` sets the controller's value only, for automation
    the processor already has.
  - `Plugin::restore` calls `setupProcessing` first when the plug-in is not
    prepared (`set_up_unprepared` in `src/vst3/engine.rs`). plughost-helper
    restores into a fresh, unprepared instance on Windows and macOS, and LSP's
    VST3s crash on a state given before `setupProcessing`.

The same plug-in (with an X11 view that uses the run loop) is exercised end
to end by the `vst3_*` tests in
`crates/daw-engine/src/clap_host/child_node_tests.rs`.
