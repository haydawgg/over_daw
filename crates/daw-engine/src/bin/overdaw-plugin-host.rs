//! `overdaw-plugin-host`: one child process per isolated CLAP instance.
//! Thin binary over `daw_engine::child_host::run_child_host` — see that
//! module for the wire protocol. Spawned by the DAW when a plug-in is
//! marked "run in separate process"; a crash here cannot take the DAW
//! down (the parent node just hears silence and reports crashed).

fn main() -> std::process::ExitCode {
    #[cfg(plugin_bridge)]
    if plughost_helper::started_as_helper() {
        return plughost_helper::run();
    }
    std::process::exit(daw_engine::child_host::run_child_host());
}
