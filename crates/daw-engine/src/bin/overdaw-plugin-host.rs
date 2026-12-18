//! `overdaw-plugin-host`: one child process per isolated plug-in instance
//! (CLAP, and LV2 on Linux). Thin binary over
//! `daw_engine::child_host::run_child_host` — see that module for the wire
//! protocol. Spawned by the DAW when a plug-in is marked "run in separate
//! process" (LV2 always is); a crash here cannot take the DAW down (the
//! parent node just hears silence and reports crashed).
//!
//! `overdaw-plugin-host --scan-lv2 <bundle>` describes the LV2 plug-ins in
//! one bundle instead, so the DAW never reads LV2 data itself.

fn main() -> std::process::ExitCode {
    #[cfg(plugin_bridge)]
    if plughost_helper::started_as_helper() {
        return plughost_helper::run();
    }
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|mode| mode == "--scan-lv2") {
        let Some(bundle) = args.next() else {
            eprintln!("usage: overdaw-plugin-host --scan-lv2 <bundle.lv2>");
            std::process::exit(2);
        };
        std::process::exit(daw_engine::child_host::run_lv2_scan(std::path::Path::new(
            &bundle,
        )));
    }
    std::process::exit(daw_engine::child_host::run_child_host());
}
