//! Exports OverDAW's built-in plugins as a CLAP entry so other hosts can load them.
//!
//! Build with `cargo build --release -p overdaw-clap`, then copy the library to a CLAP folder
//! renamed to `OverDAW.clap` (see `scripts/` for helpers).

clack_plugin::clack_export_entry!(daw_plugins::OverDawEntry);
