//! A loaded plug-in instance on the main thread: state, timers, editor and parameters.

use super::*;

/// Resolve a configured external CLAP once; both the local and helper paths
/// use the same bundle checks before initializing it.
fn checked_clap_bundle(path: &Path) -> Result<PathBuf, ClapHostError> {
    let path = lexically_normalized(path)
        .filter(|path| path.exists())
        .ok_or_else(|| ClapHostError::EntryLoad(format!("{} not found", path.display())))?;
    let trusted = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("clap"))
        && is_inside_search_paths(&path, &default_clap_search_paths());
    if !trusted {
        return Err(ClapHostError::InvalidInput(
            "Install the plugin in a configured CLAP directory before loading this project".into(),
        ));
    }
    Ok(path)
}

impl LoadedClapPlugin {
    /// Use the same format and isolation policy on tracks, buses and the master.
    /// Only an offline worker may use the synchronous endpoint.
    pub fn load_configured(
        cfg: &daw_core::ClapPluginConfig,
        role: ClapPluginRole,
        sample_rate: u32,
        max_frames: usize,
        state: Option<&[u8]>,
        live_buffer: Option<usize>,
    ) -> Result<(Self, Box<ClapAudioNode>), ClapHostError> {
        let path = Path::new(&cfg.bundle_path);
        // LV2, and VST3 on Linux, never load in process, whatever the
        // isolation setting.
        #[cfg(target_os = "linux")]
        if is_vst3_plugin_id(&cfg.plugin_id) {
            return child_node::load_vst3(
                path,
                &cfg.plugin_id,
                &cfg.plugin_name,
                role,
                sample_rate,
                max_frames,
                state,
                live_buffer.is_some(),
            );
        }
        if is_lv2_plugin_id(&cfg.plugin_id) {
            return child_node::load_lv2(
                path,
                &cfg.plugin_id,
                &cfg.plugin_name,
                role,
                sample_rate,
                max_frames,
                state,
                live_buffer.is_some(),
            );
        }
        // Live Linux CLAP still uses a local shadow for its parameter list.
        // An export or probe has no such UI and must process synchronously
        // in the helper, never by opening a local shadow or falling back.
        #[cfg(target_os = "linux")]
        if cfg.isolated && live_buffer.is_none() && !is_builtin_bundle(path) {
            let bundle = checked_clap_bundle(path)?;
            return child_node::spawn_child_node(
                &bundle.to_string_lossy(),
                &cfg.plugin_id,
                &cfg.plugin_name,
                role,
                sample_rate,
                max_frames,
                state,
                false,
            );
        }
        #[cfg(plugin_bridge)]
        if requires_plugin_bridge(path) || (cfg.isolated && !is_builtin_bundle(path)) {
            return bridge::load(
                path,
                &cfg.plugin_id,
                role,
                sample_rate,
                max_frames,
                state,
                live_buffer,
            );
        }
        #[cfg(not(plugin_bridge))]
        let _ = live_buffer;
        Self::load_from_path(
            path,
            &cfg.plugin_id,
            &cfg.plugin_name,
            role,
            sample_rate,
            max_frames,
            state,
        )
    }

    /// Loads a `.clap` bundle from disk, restores optional state bytes, activates audio
    /// processing at `sample_rate`, and returns `(LoadedClapPlugin, Box<ClapAudioNode>)`.
    pub fn load_from_path(
        path: &Path,
        plugin_id: &str,
        plugin_name: &str,
        role: ClapPluginRole,
        sample_rate: u32,
        max_frames: usize,
        initial_state: Option<&[u8]>,
    ) -> Result<(Self, Box<ClapAudioNode>), ClapHostError> {
        // No live buffer here: offline transport (export, probes, tests).
        #[cfg(target_os = "linux")]
        if is_vst3_plugin_id(plugin_id) {
            return child_node::load_vst3(
                path,
                plugin_id,
                plugin_name,
                role,
                sample_rate,
                max_frames,
                initial_state,
                false,
            );
        }
        if is_lv2_plugin_id(plugin_id) {
            return child_node::load_lv2(
                path,
                plugin_id,
                plugin_name,
                role,
                sample_rate,
                max_frames,
                initial_state,
                false,
            );
        }
        #[cfg(plugin_bridge)]
        if requires_plugin_bridge(path) {
            return bridge::load(
                path,
                plugin_id,
                role,
                sample_rate,
                max_frames,
                initial_state,
                Some(512),
            );
        }
        if is_builtin_bundle(path) {
            return Self::load_from_entry(
                &builtin_entry()?,
                BUILTIN_BUNDLE_PATH,
                plugin_id,
                plugin_name,
                role,
                sample_rate,
                max_frames,
                initial_state,
            );
        }
        let path = checked_clap_bundle(path)?;
        // SAFETY: the checked external bundle is loaded through the CLAP entrypoint.
        let entry = unsafe { PluginEntry::load(&path) }
            .map_err(|err| ClapHostError::EntryLoad(err.to_string()))?;

        Self::load_from_entry(
            &entry,
            &path.display().to_string(),
            plugin_id,
            plugin_name,
            role,
            sample_rate,
            max_frames,
            initial_state,
        )
    }

    /// Instantiates a CLAP plugin from an already-loaded [`PluginEntry`], activates it, and
    /// prepares an RT-safe [`ClapAudioNode`].
    #[allow(clippy::too_many_arguments)]
    pub fn load_from_entry(
        entry: &PluginEntry,
        bundle_path: &str,
        plugin_id: &str,
        plugin_name: &str,
        role: ClapPluginRole,
        sample_rate: u32,
        max_frames: usize,
        initial_state: Option<&[u8]>,
    ) -> Result<(Self, Box<ClapAudioNode>), ClapHostError> {
        let trimmed_id = plugin_id.trim();
        if trimmed_id.is_empty() {
            return Err(ClapHostError::InvalidInput(
                "plugin_id must not be empty".to_owned(),
            ));
        }
        let id_cstr = CString::new(trimmed_id)
            .map_err(|err| ClapHostError::InvalidInput(format!("invalid plugin_id: {err}")))?;
        let host_info = OverDawClapHost::host_info()?;

        let factory = entry
            .get_plugin_factory()
            .ok_or(ClapHostError::NoPluginFactory)?;
        let resolved_name = factory
            .plugin_descriptors()
            .find(|d| d.id() == Some(id_cstr.as_c_str()))
            .and_then(|d| d.name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| {
                if plugin_name.trim().is_empty() {
                    trimmed_id.to_owned()
                } else {
                    plugin_name.to_owned()
                }
            });

        let mut instance = PluginInstance::<OverDawClapHost>::new(
            |_| OverDawSharedHandler::default(),
            |shared| OverDawMainThreadHandler::new(shared),
            entry,
            id_cstr.as_c_str(),
            &host_info,
        )
        .map_err(|err| ClapHostError::Instance(err.to_string()))?;

        if let Some(blob) = initial_state
            && !blob.is_empty()
        {
            try_load_instance_state(&mut instance, blob)?;
        }

        let node = ClapAudioNode::activate_from_instance(
            &mut instance,
            role,
            trimmed_id.to_owned(),
            resolved_name.clone(),
            sample_rate,
            max_frames,
        )?;

        let loaded = Self {
            meter: node.meter.clone(),
            instance_id: node.instance_id(),
            bundle_path: bundle_path.to_owned(),
            plugin_id: trimmed_id.to_owned(),
            plugin_name: resolved_name,
            role,
            instance: MainInstance::Local(instance),
            has_sidechain: node.has_sidechain(),
            gui_open: false,
            dirty: false,
            tail_frames: node.tail_frames(),
        };
        Ok((loaded, Box::new(node)))
    }

    /// Unique instance ID linking this main-thread handle with its [`ClapAudioNode`].
    #[must_use]
    pub const fn instance_id(&self) -> u64 {
        self.instance_id
    }

    /// Whether the plug-in declared a second (sidechain) input port.
    #[must_use]
    pub const fn has_sidechain(&self) -> bool {
        self.has_sidechain
    }

    /// Tail length in frames reported through the plug-in's CLAP `tail`
    /// extension, `0` when the plug-in does not implement it.
    ///
    /// `clack-host` only exposes `tail.get` through the audio-processor
    /// handle, so the value is queried on this (main/export) thread right
    /// after activation, before the node ever reaches the audio thread, and
    /// reflects the state loaded at that point. Infinite tails are normalized
    /// to [`CLAP_INFINITE_TAIL`]; finite values are always below it.
    #[must_use]
    pub fn tail_frames(&mut self) -> u32 {
        #[cfg(plugin_bridge)]
        if let MainInstance::Remote(remote) = &self.instance {
            // Bridged plug-ins report tail changes through the helper.
            return remote.tail();
        }
        self.tail_frames
    }

    /// End-of-range fallback when no in-process audio node performed the render.
    /// A Linux isolated CLAP has authoritative automated state only in its child.
    pub(crate) fn processed_controller_tail(&mut self) -> Result<u32, ClapHostError> {
        if let MainInstance::Child(child) = &self.instance
            && !is_lv2_plugin_id(&self.plugin_id)
            && !is_vst3_plugin_id(&self.plugin_id)
            && let Some(frames) = child
                .state()
                .offline_tail(std::time::Duration::from_secs(2))
                .map_err(ClapHostError::ProcessingFailed)?
        {
            return Ok(frames.min(CLAP_INFINITE_TAIL));
        }
        Ok(self.tail_frames())
    }

    /// Whether this out-of-process plug-in announced a timing change
    /// (latency, or a restart request) that only a reload applies. The
    /// caller captures its state and remounts the slot.
    pub fn take_reload_requested(&mut self) -> bool {
        match &mut self.instance {
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => remote.take_reload(),
            MainInstance::Child(child) => child.state().take_reload(),
            // A shadow instance's isolated child reports through its state.
            MainInstance::Local(local) => local.access_shared_handler(|h| {
                h.child_state().is_some_and(|child| child.take_reload())
            }),
        }
    }

    /// The shadow instance can outlive a crashed child. It must never
    /// stand in for the child when writing a project or user preset.
    pub fn child_exited(&self) -> bool {
        let local = match &self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(child) => return child.crashed(),
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.failed_now(),
        };
        local.access_shared_handler(|h| {
            h.child_state()
                .as_ref()
                .is_some_and(crate::child_host::ChildState::crashed)
        })
    }

    /// Saves the plugin's opaque state via the CLAP `state` extension if supported;
    /// otherwise a snapshot of its parameter values (see [`PARAM_SNAPSHOT_MAGIC`]), empty
    /// when it has neither extension.
    pub fn save_state(&mut self) -> Result<Vec<u8>, ClapHostError> {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(child) => return child.save(&self.plugin_id),
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.save(),
        };
        if let Some(child) = local.access_shared_handler(OverDawSharedHandler::child_state) {
            let state = child.save(std::time::Duration::from_millis(250)).ok_or_else(|| {
                ClapHostError::State(if child.crashed() {
                    "isolated plug-in exited or stopped responding. Reload the last captured state".to_owned()
                } else {
                    "isolated state unavailable or pending. Retry after processing".to_owned()
                })
            })?;
            // Refresh generic editor readback from the authoritative child.
            if !state.is_empty() {
                let _ = try_load_instance_state(local, &state);
            }
            return Ok(state);
        }
        let Some(state_ext) = local.access_shared_handler(|h| h.state.get().copied().flatten())
        else {
            return Ok(snapshot_param_values(local));
        };
        let mut buf = Vec::new();
        let handle = local.plugin_handle();
        state_ext
            .save(&handle, &mut buf)
            .map_err(|err| ClapHostError::State(err.to_string()))?;
        Ok(buf)
    }

    /// Restores the plugin's opaque state via the CLAP `state` extension if supported.
    ///
    /// A parameter snapshot from a plug-in without `state` can only be replayed while the
    /// instance is inactive; on an active instance this fails, so the caller reloads the
    /// plug-in with the blob as its initial state.
    pub fn load_state(&mut self, blob: &[u8]) -> Result<(), ClapHostError> {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => {
                return Err(ClapHostError::State(
                    "reload the isolated instance".to_owned(),
                ));
            }
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.restore(blob),
        };
        // Preset/undo changes must remount both halves together. Updating
        // just the shadow would leave the audible child on the old preset.
        if local.access_shared_handler(|h| h.child_state().is_some()) {
            return Err(ClapHostError::State(
                "reload the isolated instance".to_owned(),
            ));
        }
        try_load_instance_state(local, blob)
    }

    /// Timers may run even without a visible editor. Wake the idle UI for
    /// the next deadline without making every plugin poll continuously.
    pub fn next_timer(&self) -> Option<std::time::Instant> {
        let local = match &self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => return None,
            #[cfg(plugin_bridge)]
            MainInstance::Remote(_) => return None,
        };
        local.access_handler(|h| h.timers.borrow().iter().map(|t| t.2).min())
    }

    /// Dispatches any pending main-thread callbacks requested by the plugin.
    pub fn poll_main_thread(&mut self) {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => return,
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => {
                return {
                    remote.poll();
                };
            }
        };
        // Release handler borrows before entering plugin code. A callback can
        // unregister itself or another pending timer.
        if let Some(timer) = local.access_shared_handler(|h| h.timer.get().copied().flatten()) {
            let now = std::time::Instant::now();
            let due = local.access_handler(|h| {
                h.timers
                    .borrow()
                    .iter()
                    .filter(|t| t.2 <= now)
                    .map(|t| t.0)
                    .collect::<Vec<_>>()
            });
            for id in due {
                if local.access_handler(|h| {
                    let mut timers = h.timers.borrow_mut();
                    let Some(t) = timers.iter_mut().find(|t| t.0 == id) else {
                        return false;
                    };
                    t.2 = now + t.1;
                    true
                }) {
                    timer.on_timer(&local.plugin_handle(), id);
                }
            }
        }
        let needs_callback =
            local.access_shared_handler(OverDawSharedHandler::take_callback_requested);
        if needs_callback {
            local.call_on_main_thread_callback();
        }
    }

    pub fn take_params_rescan(&mut self) -> bool {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => return false,
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.take_rescan(),
        };
        local.access_handler(|h| h.params_rescan_flags.swap(0, Ordering::AcqRel) != 0)
    }

    pub fn take_restart_requested(&self) -> bool {
        let local = match &self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => return false,
            #[cfg(plugin_bridge)]
            MainInstance::Remote(_) => return false,
        };
        local.access_shared_handler(OverDawSharedHandler::take_restart_requested)
            | local.access_handler(|handler| {
                // A new latency only takes effect on re-activation, which a restart does.
                handler.ports_rescan_requested.swap(false, Ordering::AcqRel)
                    | handler.latency_changed.swap(false, Ordering::AcqRel)
            })
    }

    fn take_state_dirty(&self) -> bool {
        let local = match &self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(child) => return child.take_dirty(),
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.take_dirty(),
        };
        local.access_handler(|handler| handler.take_state_dirty())
            | local.access_shared_handler(|h| h.params_applied.swap(false, Ordering::AcqRel))
    }

    /// Folds pending dirty notifications into the sticky flag and returns it.
    /// Does not clear it: only a snapshot ([`Self::save_state_if_dirty`]) does.
    pub fn poll_dirty(&mut self) -> bool {
        self.dirty |= self.take_state_dirty();
        self.dirty
    }

    /// Marks the saved state stale (e.g. after the host changed it out of band).
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Saves state only when it may have changed since the last snapshot:
    /// the plug-in marked itself dirty, applied or emitted a parameter change,
    /// or its own editor is open (editors may change state without telling
    /// the host). Returns `None` when the last snapshot is still current.
    pub fn save_state_if_dirty(&mut self) -> Option<Result<Vec<u8>, ClapHostError>> {
        if !(self.poll_dirty() || self.gui_open) {
            return None;
        }
        // A partial quantum is normal during playback. Delay background
        // capture until the child confirms it, but reject forced saves.
        if self.edit_pending() {
            return None;
        }
        let result = self.save_state();
        if result.is_ok() {
            self.dirty = false;
        }
        Some(result)
    }

    fn edit_pending(&self) -> bool {
        let local = match &self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(child) => return child.pending(),
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.pending(),
        };
        local.access_shared_handler(|h| {
            h.child_state()
                .is_some_and(|child| !child.crashed() && child.edit_pending())
        })
    }

    /// Unconditionally saves state and clears the dirty flag (forced snapshots).
    pub fn save_state_clearing_dirty(&mut self) -> Result<Vec<u8>, ClapHostError> {
        self.poll_dirty();
        let result = self.save_state();
        if result.is_ok() {
            self.dirty = false;
        }
        result
    }

    /// Activates the same plug-in instance after its previous node has been returned and deactivated.
    pub fn reactivate(
        &mut self,
        sample_rate: u32,
        max_frames: usize,
    ) -> Result<Box<ClapAudioNode>, ClapHostError> {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => {
                return Err(ClapHostError::ActivationFailed(
                    "reload the isolated plug-in".into(),
                ));
            }
            #[cfg(plugin_bridge)]
            MainInstance::Remote(_) => {
                return Err(ClapHostError::ActivationFailed(
                    "reload the isolated plug-in".into(),
                ));
            }
        };
        let node = ClapAudioNode::activate_from_instance(
            local,
            self.role,
            self.plugin_id.clone(),
            self.plugin_name.clone(),
            sample_rate,
            max_frames,
        )?;
        self.meter = node.meter.clone();
        self.instance_id = node.instance_id();
        self.tail_frames = node.tail_frames();
        Ok(Box::new(node))
    }

    fn floating_gui(
        local: &mut PluginInstance<OverDawClapHost>,
    ) -> Option<(PluginGui, GuiConfiguration<'static>)> {
        // The native window would edit only the inactive shadow. Keep
        // isolated edits on the generic controls that reach child audio.
        let gui = local.access_shared_handler(|h| {
            if h.child_state().is_some() {
                return None;
            }
            h.gui.get().copied().flatten()
        })?;
        let handle = local.plugin_handle();
        floating_api_candidates()
            .into_iter()
            .flatten()
            .map(|api_type| GuiConfiguration {
                api_type,
                is_floating: true,
            })
            .find(|&configuration| gui.is_api_supported(&handle, configuration))
            .map(|configuration| (gui, configuration))
    }

    /// The child process of an isolated plug-in, which shows its editor.
    fn child_editor(&self) -> Option<crate::child_host::ChildState> {
        match &self.instance {
            MainInstance::Child(child) => Some(child.state().clone()),
            MainInstance::Local(local) => local.access_shared_handler(|h| h.child_state()),
            #[cfg(plugin_bridge)]
            MainInstance::Remote(_) => None,
        }
    }

    /// Whether the plug-in can open its own floating editor window.
    #[must_use]
    pub fn has_editor(&mut self) -> bool {
        if let Some(child) = self.child_editor() {
            return child.has_editor();
        }
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => return false,
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.has_editor,
        };
        Self::floating_gui(local).is_some()
    }

    /// Whether the plug-in's own editor window is open.
    #[must_use]
    pub const fn editor_open(&self) -> bool {
        self.gui_open
    }

    /// Opens (or re-shows) the plug-in's own floating editor window titled `title`.
    pub fn open_editor(&mut self, title: &str) -> Result<(), ClapHostError> {
        if let Some(child) = self.child_editor() {
            if !child.has_editor() {
                return Err(ClapHostError::Editor(
                    "this plug-in has no editor window in OverDAW yet. Use the generic controls"
                        .to_owned(),
                ));
            }
            child.editor(Some(title)).map_err(ClapHostError::Editor)?;
            self.gui_open = true;
            return Ok(());
        }
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => {
                return Err(ClapHostError::Editor(
                    "this plug-in has no editor window in OverDAW yet. Use the generic controls"
                        .to_owned(),
                ));
            }
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => {
                return {
                    remote.open()?;
                    self.gui_open = true;
                    Ok(())
                };
            }
        };
        let unsupported =
            || ClapHostError::Editor("this plug-in has no floating editor window".to_owned());
        let (gui, configuration) = Self::floating_gui(local).ok_or_else(unsupported)?;
        if !self.gui_open {
            local.access_shared_handler(|h| h.clear_gui_requests());
        }
        let handle = local.plugin_handle();
        if !self.gui_open {
            gui.create(&handle, configuration)
                .map_err(|err| ClapHostError::Editor(format!("could not create it: {err}")))?;
            self.gui_open = true;
            if let Ok(title) = std::ffi::CString::new(title.replace('\0', "")) {
                gui.suggest_title(&handle, &title);
            }
        }
        gui.show(&handle)
            .map_err(|err| ClapHostError::Editor(format!("could not show it: {err}")))
    }

    /// Hides and destroys the plug-in's editor window if it is open.
    pub fn close_editor(&mut self) {
        if let Some(child) = self.child_editor() {
            if self.gui_open {
                let _ = child.editor(None);
                self.gui_open = false;
                self.dirty = true;
            }
            return;
        }
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => return,
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => {
                return {
                    if self.gui_open {
                        remote.close();
                        self.gui_open = false;
                        self.dirty = true;
                    }
                };
            }
        };
        if !self.gui_open {
            return;
        }
        self.gui_open = false;
        // Editors may change opaque state without `mark_dirty`; closing the
        // window is the last chance to snapshot it. Keep the sticky dirty
        // flag set so `save_state_if_dirty` reads the plug-in again.
        self.dirty = true;
        local.access_shared_handler(|h| h.clear_gui_requests());
        if let Some(gui) = local.access_shared_handler(|h| h.gui.get().copied().flatten()) {
            let handle = local.plugin_handle();
            let _ = gui.hide(&handle);
            gui.destroy(&handle);
        }
    }

    /// Handles show/hide/close requests from the plug-in's editor. Call on the main thread.
    pub fn poll_editor(&mut self) {
        if let Some(child) = self.child_editor() {
            // The user closed the child's window, or the child exited.
            if self.gui_open && !child.editor_open() {
                self.gui_open = false;
                self.dirty = true;
            }
            return;
        }
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => return,
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => {
                return {
                    if self.gui_open && !remote.editor_open() {
                        self.gui_open = false;
                        self.dirty = true;
                    }
                };
            }
        };
        if !self.gui_open {
            return;
        }
        let (closed, show, hide) = local.access_shared_handler(|h| {
            (
                h.gui_closed.swap(false, Ordering::AcqRel),
                h.gui_show_requested.swap(false, Ordering::AcqRel),
                h.gui_hide_requested.swap(false, Ordering::AcqRel),
            )
        });
        let Some(gui) = local.access_shared_handler(|h| h.gui.get().copied().flatten()) else {
            return;
        };
        let handle = local.plugin_handle();
        if closed {
            // The user closed the floating window: release the editor's
            // resources, but keep a dirty flag so silent GUI state edits are
            // captured before recovery/save loses them.
            gui.destroy(&handle);
            self.gui_open = false;
            self.dirty = true;
        } else if hide {
            let _ = gui.hide(&handle);
        } else if show {
            let _ = gui.show(&handle);
        }
    }

    /// Returns the number of exposed CLAP parameters if the `params` extension is implemented.
    #[must_use]
    pub fn param_count(&mut self) -> u32 {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(child) => return child.param_count(),
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.params.len() as u32,
        };
        let Some(params_ext) = local.access_shared_handler(|h| h.params.get().copied().flatten())
        else {
            return 0;
        };
        let handle = local.plugin_handle();
        params_ext.count(&handle)
    }

    /// Reads the hidden read-only meter parameter of a built-in plug-in
    /// (`METER_PARAM_ID`): gain-reduction dB for dynamics, voice bitmask
    /// for drums (returned as an exact f32). `None` for plug-ins without it.
    pub fn read_builtin_meter(&mut self) -> Option<f32> {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => return None,
            #[cfg(plugin_bridge)]
            MainInstance::Remote(_) => return None,
        };
        let params_ext = local.access_shared_handler(|h| h.params.get().copied().flatten())?;
        let handle = local.plugin_handle();
        params_ext
            .get_value(&handle, ClapId::new(daw_plugins::METER_PARAM_ID))
            .map(|value| value as f32)
    }

    /// Lists all exposed CLAP parameters and their current values/formatted labels.
    #[must_use]
    pub fn list_params(&mut self) -> Vec<ClapParamInfo> {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(child) => return child.list_params(),
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.list_params(),
        };
        let Some(params_ext) = local.access_shared_handler(|h| h.params.get().copied().flatten())
        else {
            return Vec::new();
        };
        let handle = local.plugin_handle();
        // A buggy/malformed plug-in can report an absurd count: clamp it
        // before allocating (the unclamped capacity overflow panicked).
        let count = params_ext.count(&handle).min(MAX_PARAM_COUNT);
        let mut out = Vec::with_capacity(count as usize);
        let mut info_buf = ParamInfoBuffer::new();
        let mut text_buf = [0_u8; 128];
        for idx in 0..count {
            let Some(info) = params_ext.get_info(&handle, idx, &mut info_buf) else {
                continue;
            };
            if info.flags.contains(ParamInfoFlags::IS_HIDDEN) {
                continue;
            }
            // Validate the descriptor range before it reaches UI sliders.
            if !info.min_value.is_finite()
                || !info.max_value.is_finite()
                || info.min_value > info.max_value
            {
                continue;
            }
            let default_value = if info.default_value.is_finite() {
                info.default_value.clamp(info.min_value, info.max_value)
            } else {
                info.min_value
            };
            let raw_value = params_ext
                .get_value(&handle, info.id)
                .unwrap_or(default_value);
            let value = if raw_value.is_finite() {
                raw_value.clamp(info.min_value, info.max_value)
            } else {
                default_value
            };
            let display = params_ext
                .value_to_text(&handle, info.id, value, &mut text_buf)
                .ok()
                .map(|text| String::from_utf8_lossy(text).into_owned())
                .unwrap_or_else(|| format!("{value:.3}"));
            out.push(ClapParamInfo {
                id: info.id.get(),
                name: String::from_utf8_lossy(info.name).into_owned(),
                module: String::from_utf8_lossy(info.module).into_owned(),
                min_value: info.min_value,
                max_value: info.max_value,
                default_value,
                value,
                display,
                is_stepped: info.flags.contains(ParamInfoFlags::IS_STEPPED),
                is_readonly: info.flags.contains(ParamInfoFlags::IS_READONLY),
            });
        }
        out
    }

    /// Formats a parameter value using the plugin's `params.value_to_text` if available.
    #[must_use]
    pub fn format_param_value(&mut self, param_id: u32, value: f64) -> Option<String> {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(child) => return child.format(param_id, value),
            #[cfg(plugin_bridge)]
            MainInstance::Remote(remote) => return remote.format(param_id, value),
        };
        let params_ext = local.access_shared_handler(|h| h.params.get().copied().flatten())?;
        let clap_id = ClapId::new(param_id);
        let handle = local.plugin_handle();
        let mut text_buf = [0_u8; 128];
        params_ext
            .value_to_text(&handle, clap_id, value, &mut text_buf)
            .ok()
            .map(|text| String::from_utf8_lossy(text).into_owned())
    }

    /// Safely stops and deactivates a returned [`ClapAudioNode`] associated with this instance.
    pub fn deactivate_node(&mut self, node: Box<ClapAudioNode>) {
        let local = match &mut self.instance {
            MainInstance::Local(local) => local,
            MainInstance::Child(_) => return,
            #[cfg(plugin_bridge)]
            MainInstance::Remote(_) => return,
        };
        if node.is_isolated() {
            local.access_shared_handler(OverDawSharedHandler::clear_child_state);
        }
        let Some(stopped) = node.into_stopped() else {
            return;
        };
        local.deactivate(stopped);
    }
}
