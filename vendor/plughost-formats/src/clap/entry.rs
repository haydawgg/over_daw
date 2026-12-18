//! A loaded `.clap` module, which classes, plugins and preset providers are read from.
use std::path::{Path, PathBuf};

use clack_host::prelude::PluginEntry;
use plughost_core::PluginInfo;

use super::errors::ClapError;

/// A loaded `.clap` module. Its entry stays initialized while it or a plugin created from it
/// lives, and clones share it.
#[derive(Clone)]
pub struct Entry {
    entry: PluginEntry,
    path: PathBuf,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Entry {
    /// Loads and initializes the `.clap` bundle at `bundle`.
    ///
    /// # Safety
    ///
    /// The plugin's code runs in this process unchecked and can corrupt or end it. Load only
    /// trusted plugins, or load them in a separate process as `plughost`'s helper does.
    ///
    /// # Errors
    ///
    /// Fails when the bundle does not load or its entry does not initialize.
    pub unsafe fn load(bundle: &Path) -> Result<Entry, crate::Error> {
        // SAFETY: the caller accepts running the module's code.
        let entry = unsafe { PluginEntry::load(bundle) }.map_err(ClapError::Load)?;
        Ok(Entry {
            entry,
            path: bundle.to_path_buf(),
        })
    }

    /// The bundle the module was loaded from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The plugin classes the module's factory lists. A class without an ID, or with one that is
    /// not UTF-8, is left out.
    ///
    /// # Errors
    ///
    /// Fails when the module has no plugin factory.
    pub fn classes(&self) -> Result<Vec<PluginInfo>, crate::Error> {
        let factory = self
            .entry
            .get_plugin_factory()
            .ok_or(ClapError::NoFactory)?;
        Ok(factory
            .plugin_descriptors()
            .filter_map(super::plugin::info)
            .collect())
    }

    pub(super) fn native(&self) -> &PluginEntry {
        &self.entry
    }
}
