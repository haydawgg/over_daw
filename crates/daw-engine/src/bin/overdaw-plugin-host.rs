//! `overdaw-plugin-host`: one child process per isolated plug-in instance
//! (CLAP, and LV2 and VST3 on Linux). Thin binary over
//! `daw_engine::child_host::run_child_host` — see that module for the wire
//! protocol. Spawned by the DAW when a plug-in is marked "run in separate
//! process" (LV2 always is); a crash here cannot take the DAW down (the
//! parent node just hears silence and reports crashed).
//!
//! `overdaw-plugin-host --scan-lv2 <bundle>` describes the LV2 plug-ins in
//! one bundle instead, so the DAW never reads LV2 data itself, and
//! `--scan-vst3 <bundle>` the classes of a VST3 module (Linux), so the DAW
//! never runs VST3 code.

fn main() -> std::process::ExitCode {
    #[cfg(plugin_bridge)]
    if plughost_helper::started_as_helper() {
        return plughost_helper::run();
    }
    let mut args = std::env::args_os().skip(1);
    if let Some(mode) = args.next() {
        let scan: Option<fn(&std::path::Path) -> i32> = if mode == "--scan-lv2" {
            Some(daw_engine::child_host::run_lv2_scan)
        } else if mode == "--scan-vst3" {
            Some(daw_engine::child_host::run_vst3_scan)
        } else {
            None
        };
        if let Some(scan) = scan {
            let Some(bundle) = args.next() else {
                eprintln!("usage: overdaw-plugin-host --scan-lv2|--scan-vst3 <bundle>");
                std::process::exit(2);
            };
            std::process::exit(scan(std::path::Path::new(&bundle)));
        }
    }
    std::process::exit(daw_engine::child_host::run_child_host());
}
