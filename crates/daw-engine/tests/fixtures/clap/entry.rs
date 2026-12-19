//! Standalone, well-behaved CLAP bundle for the Linux offline-host regression.
use clack_plugin::entry::prelude::*;
use std::ffi::CStr;
use std::io::Write;

struct TracedEntry(daw_plugins::OverDawEntry);

impl Entry for TracedEntry {
    fn new(path: Option<&CStr>) -> Result<Self, EntryLoadError> {
        let entry = daw_plugins::OverDawEntry::new(path)?;
        if let Some(file) = std::env::var_os("OVERDAW_TEST_CLAP_INIT_LOG")
            && let Ok(mut log) = std::fs::OpenOptions::new().append(true).open(file)
        {
            let _ = writeln!(log, "{}", std::process::id());
        }
        Ok(Self(entry))
    }

    fn declare_factories<'a>(&'a self, builder: &mut EntryFactories<'a>) {
        self.0.declare_factories(builder);
    }
}

clack_plugin::clack_export_entry!(TracedEntry);
