//! Host callbacks the plug-ins see: shared, main-thread and audio-thread handlers.

use super::*;

/// Thread-safe CLAP host handler storing atomic plugin notifications and queried extensions.
#[derive(Default)]
pub struct OverDawSharedHandler {
    pub(super) restart_requested: AtomicBool,
    pub(super) process_requested: AtomicBool,
    pub(super) callback_requested: AtomicBool,
    pub(super) flush_requested: AtomicBool,
    pub(super) params_applied: AtomicBool,
    pub(super) child_state: std::sync::Mutex<Option<crate::child_host::ChildState>>,
    pub(super) log_warning_or_error_count: AtomicU64,
    pub(super) audio_ports: OnceLock<Option<PluginAudioPorts>>,
    pub(super) note_ports: OnceLock<Option<PluginNotePorts>>,
    pub(super) params: OnceLock<Option<PluginParams>>,
    pub(super) state: OnceLock<Option<PluginState>>,
    pub(super) latency: OnceLock<Option<PluginLatency>>,
    pub(super) tail: OnceLock<Option<PluginTail>>,
    pub(super) gui: OnceLock<Option<PluginGui>>,
    pub(super) timer: OnceLock<Option<PluginTimer>>,
    #[cfg(target_os = "linux")]
    pub(super) posix_fd: OnceLock<Option<clack_extensions::posix_fd::PluginPosixFd>>,
    /// An embedded editor asked for a new size (`width << 32 | height`, 0 = none).
    pub(super) gui_resize_request: AtomicU64,
    /// The plug-in reported its floating editor window was closed (by the user or itself).
    pub(super) gui_closed: AtomicBool,
    pub(super) gui_show_requested: AtomicBool,
    pub(super) gui_hide_requested: AtomicBool,
}

impl OverDawSharedHandler {
    pub(super) fn child_state(&self) -> Option<crate::child_host::ChildState> {
        self.child_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn set_child_state(&self, state: crate::child_host::ChildState) {
        *self
            .child_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state);
    }

    pub(super) fn clear_child_state(&self) {
        *self
            .child_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Forgets editor show/hide/close requests left over from a previous editor window.
    pub(super) fn clear_gui_requests(&self) {
        self.gui_closed.store(false, Ordering::Release);
        self.gui_show_requested.store(false, Ordering::Release);
        self.gui_hide_requested.store(false, Ordering::Release);
    }

    /// Atomically reads and clears the plugin's `request_callback` flag.
    #[must_use]
    pub fn take_callback_requested(&self) -> bool {
        self.callback_requested.swap(false, Ordering::AcqRel)
    }

    /// Atomically reads and clears the plugin's `request_restart` flag.
    #[must_use]
    pub fn take_restart_requested(&self) -> bool {
        self.restart_requested.swap(false, Ordering::AcqRel)
    }

    /// Returns true if the plugin requested parameter flush.
    #[must_use]
    pub fn take_flush_requested(&self) -> bool {
        self.flush_requested.swap(false, Ordering::AcqRel)
    }

    /// Total warning/error/fatal logs emitted by the plugin.
    #[must_use]
    pub fn log_issue_count(&self) -> u64 {
        self.log_warning_or_error_count.load(Ordering::Relaxed)
    }
}

impl<'a> SharedHandler<'a> for OverDawSharedHandler {
    fn initializing(&self, instance: InitializingPluginHandle<'a>) {
        let _ = self.audio_ports.set(instance.get_extension());
        let _ = self.note_ports.set(instance.get_extension());
        let _ = self.params.set(instance.get_extension());
        let _ = self.state.set(instance.get_extension());
        let _ = self.latency.set(instance.get_extension());
        let _ = self.tail.set(instance.get_extension());
        let _ = self.gui.set(instance.get_extension());
        let _ = self.timer.set(instance.get_extension());
        #[cfg(target_os = "linux")]
        let _ = self.posix_fd.set(instance.get_extension());
    }

    fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::Release);
    }

    fn request_process(&self) {
        self.process_requested.store(true, Ordering::Release);
    }

    fn request_callback(&self) {
        self.callback_requested.store(true, Ordering::Release);
    }
}

impl HostLogImpl for OverDawSharedHandler {
    fn log(&self, severity: LogSeverity, _message: &str) {
        // Real-time safe: never allocate, lock, or print on the audio thread.
        if severity >= LogSeverity::Warning {
            self.log_warning_or_error_count
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl HostGuiImpl for OverDawSharedHandler {
    fn resize_hints_changed(&self) {}

    fn request_resize(&self, new_size: GuiSize) -> Result<(), HostError> {
        // Floating editors own their window and resize it themselves. An
        // embedded one (plug-in host on Linux) waits for the host window.
        if new_size.width > 0 && new_size.height > 0 {
            self.gui_resize_request.store(
                (u64::from(new_size.width) << 32) | u64::from(new_size.height),
                Ordering::Release,
            );
        }
        Ok(())
    }

    fn request_show(&self) -> Result<(), HostError> {
        self.gui_show_requested.store(true, Ordering::Release);
        Ok(())
    }

    fn request_hide(&self) -> Result<(), HostError> {
        self.gui_hide_requested.store(true, Ordering::Release);
        Ok(())
    }

    fn closed(&self, _was_destroyed: bool) {
        self.gui_closed.store(true, Ordering::Release);
    }
}

impl HostParamsImplShared for OverDawSharedHandler {
    fn request_flush(&self) {
        self.flush_requested.store(true, Ordering::Release);
    }
}

/// Allocation-free output-event sink that only records whether the plug-in
/// reported a parameter change (value or gesture end). Plug-in-generated
/// events are not routed anywhere; the flag lets the host know the plug-in's
/// saved state is stale without polling `save_state` every frame.
#[derive(Default)]
pub(super) struct ParamOutputDetector {
    pub(super) changed: bool,
}

impl OutputEventBuffer for ParamOutputDetector {
    fn try_push(&mut self, event: &UnknownEvent) -> Result<(), TryPushError> {
        if matches!(
            event.as_core_event(),
            Some(CoreEventSpace::ParamValue(_) | CoreEventSpace::ParamGestureEnd(_))
        ) {
            self.changed = true;
        }
        Ok(())
    }
}

/// Main-thread CLAP host handler receiving non-RT extension notifications.
pub struct OverDawMainThreadHandler<'a> {
    pub(super) shared: &'a OverDawSharedHandler,
    pub(super) state_dirty: AtomicBool,
    pub(super) params_rescan_flags: AtomicU32,
    pub(super) latency_changed: AtomicBool,
    pub(super) ports_rescan_requested: AtomicBool,
    pub(super) timers: std::cell::RefCell<Vec<(TimerId, std::time::Duration, std::time::Instant)>>,
    pub(super) next_timer: std::cell::Cell<u32>,
    /// Descriptors the plug-in asked the host to watch (plug-in host only).
    #[cfg(target_os = "linux")]
    pub(super) fds: std::cell::RefCell<Vec<(i32, clack_extensions::posix_fd::FdFlags)>>,
}

impl<'a> OverDawMainThreadHandler<'a> {
    pub(super) fn new(shared: &'a OverDawSharedHandler) -> Self {
        Self {
            shared,
            state_dirty: AtomicBool::new(false),
            params_rescan_flags: AtomicU32::new(0),
            latency_changed: AtomicBool::new(false),
            ports_rescan_requested: AtomicBool::new(false),
            timers: Default::default(),
            next_timer: Default::default(),
            #[cfg(target_os = "linux")]
            fds: Default::default(),
        }
    }

    #[must_use]
    pub fn take_state_dirty(&self) -> bool {
        self.state_dirty.swap(false, Ordering::AcqRel)
    }

    #[must_use]
    pub fn shared(&self) -> &OverDawSharedHandler {
        self.shared
    }
}

impl<'a> MainThreadHandler<'a> for OverDawMainThreadHandler<'a> {}

impl HostTimerImpl for OverDawMainThreadHandler<'_> {
    fn register_timer(&self, ms: u32) -> Result<TimerId, HostError> {
        let id = self
            .next_timer
            .get()
            .checked_add(1)
            .ok_or(TimerError::RegisterError)?;
        self.next_timer.set(id);
        let period = std::time::Duration::from_millis(ms.max(1).into());
        self.timers
            .borrow_mut()
            .push((TimerId(id), period, std::time::Instant::now() + period));
        Ok(TimerId(id))
    }
    fn unregister_timer(&self, id: TimerId) -> Result<(), HostError> {
        let mut timers = self.timers.borrow_mut();
        let index = timers
            .iter()
            .position(|t| t.0 == id)
            .ok_or(TimerError::UnregisterError)?;
        timers.swap_remove(index);
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl clack_extensions::posix_fd::HostPosixFdImpl for OverDawMainThreadHandler<'_> {
    fn register_fd(
        &self,
        fd: std::os::fd::RawFd,
        flags: clack_extensions::posix_fd::FdFlags,
    ) -> Result<(), HostError> {
        let mut fds = self.fds.borrow_mut();
        if fds.iter().any(|&(known, _)| known == fd) {
            return Err(HostError::Message("descriptor already registered"));
        }
        fds.push((fd, flags));
        Ok(())
    }

    fn modify_fd(
        &self,
        fd: std::os::fd::RawFd,
        flags: clack_extensions::posix_fd::FdFlags,
    ) -> Result<(), HostError> {
        let mut fds = self.fds.borrow_mut();
        let entry = fds
            .iter_mut()
            .find(|(known, _)| *known == fd)
            .ok_or(HostError::Message("descriptor not registered"))?;
        entry.1 = flags;
        Ok(())
    }

    fn unregister_fd(&self, fd: std::os::fd::RawFd) -> Result<(), HostError> {
        let mut fds = self.fds.borrow_mut();
        let index = fds
            .iter()
            .position(|&(known, _)| known == fd)
            .ok_or(HostError::Message("descriptor not registered"))?;
        fds.swap_remove(index);
        Ok(())
    }
}

impl HostStateImpl for OverDawMainThreadHandler<'_> {
    fn mark_dirty(&self) {
        self.state_dirty.store(true, Ordering::Release);
    }
}

impl HostLatencyImpl for OverDawMainThreadHandler<'_> {
    fn changed(&self) {
        self.latency_changed.store(true, Ordering::Release);
    }
}

impl HostAudioPortsImpl for OverDawMainThreadHandler<'_> {
    fn is_rescan_flag_supported(&self, _flag: AudioPortRescanFlags) -> bool {
        true
    }

    fn rescan(&self, _flags: AudioPortRescanFlags) {
        self.ports_rescan_requested.store(true, Ordering::Release);
    }
}

impl HostNotePortsImpl for OverDawMainThreadHandler<'_> {
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::CLAP | NoteDialects::MIDI
    }

    fn rescan(&self, _flags: NotePortRescanFlags) {
        self.ports_rescan_requested.store(true, Ordering::Release);
    }
}

impl HostParamsImplMainThread for OverDawMainThreadHandler<'_> {
    fn rescan(&self, flags: ParamRescanFlags) {
        self.params_rescan_flags
            .fetch_or(flags.bits(), Ordering::AcqRel);
    }

    fn clear(&self, _param_id: ClapId, _flags: ParamClearFlags) {}
}

/// Audio-thread CLAP handler tracking tail updates without allocations or locks.
#[derive(Default)]
pub struct OverDawAudioProcessorHandler {
    pub(super) tail_changed: bool,
}

impl AudioProcessorHandler<'_> for OverDawAudioProcessorHandler {}

impl HostTailImpl for OverDawAudioProcessorHandler {
    fn changed(&mut self) {
        self.tail_changed = true;
    }
}

/// OverDAW `clack-host` host specification implementing the CLAP thread model and standard extensions.
pub struct OverDawClapHost;

impl OverDawClapHost {
    /// Returns OverDAW's standard CLAP [`HostInfo`] metadata descriptor.
    pub fn host_info() -> Result<HostInfo, ClapHostError> {
        HostInfo::new(
            "OverDAW",
            "OverDAW",
            "https://overdaw.local",
            env!("CARGO_PKG_VERSION"),
        )
        .map_err(|err| ClapHostError::InvalidInput(err.to_string()))
    }
}

impl HostHandlers for OverDawClapHost {
    type Shared<'a> = OverDawSharedHandler;
    type MainThread<'a> = OverDawMainThreadHandler<'a>;
    type AudioProcessor<'a> = OverDawAudioProcessorHandler;

    fn declare_extensions(builder: &mut HostExtensions<Self>, _: &Self::Shared<'_>) {
        builder
            .register::<HostLog>()
            .register::<HostAudioPorts>()
            .register::<HostNotePorts>()
            .register::<HostParams>()
            .register::<HostState>()
            .register::<HostLatency>()
            .register::<HostTail>()
            .register::<HostTimer>()
            .register::<HostGui>();
        // Only overdaw-plugin-host polls plug-in descriptors. The DAW's UI
        // loop does not, so a plug-in there must fall back to its own thread.
        #[cfg(target_os = "linux")]
        if crate::child_main::in_child_process() {
            builder.register::<clack_extensions::posix_fd::HostPosixFd>();
        }
    }
}
