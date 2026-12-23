//! The main thread of `overdaw-plugin-host`.
//!
//! The child process runs two threads. The protocol thread (see
//! `child_host::run_protocol`) reads the parent's requests and runs the
//! audio. This, the process's main thread, owns what a plug-in format
//! confines to a main thread: the CLAP instance (state, timers,
//! `request_callback`, posix fds) and, on Linux, the plug-in's own editor
//! in a top-level X11 window. A slow editor therefore never delays a block.
//!
//! LV2 instances stay on the protocol thread (lilv's world is not `Send`);
//! only their editor lives here, see `lv2_ui.rs`. A VST3 instance (Linux)
//! lives here with its editor; its block processor is on the protocol
//! thread, see `vst3_host.rs`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::child_host::{ChildDescriptor, LoadSpec};
use crate::clap_host::{ClapAudioNode, LoadedClapPlugin};

/// What INIT_OK reports about a loaded plug-in.
pub(crate) struct LoadReport {
    pub(crate) latency: u32,
    pub(crate) tail: u32,
    pub(crate) descriptor: ChildDescriptor,
    pub(crate) has_editor: bool,
}

pub(crate) type ClapLoadResult = Result<(Box<ClapAudioNode>, LoadReport), String>;
pub(crate) type ClapRestartResult = Result<Box<ClapAudioNode>, String>;
#[cfg(target_os = "linux")]
pub(crate) type Vst3LoadResult = Result<(Box<crate::vst3_host::Vst3Audio>, LoadReport), String>;

/// Work the protocol thread hands to the main thread.
pub(crate) enum MainRequest {
    LoadClap(Box<LoadSpec>, mpsc::Sender<ClapLoadResult>),
    #[cfg(target_os = "linux")]
    LoadVst3(Box<LoadSpec>, mpsc::Sender<Vst3LoadResult>),
    SaveState(mpsc::Sender<Option<Vec<u8>>>),
    LoadState(Vec<u8>, mpsc::Sender<bool>),
    /// Restarts the CLAP plug-in: takes its audio half back, and answers
    /// with the new one.
    RestartClap(Box<ClapAudioNode>, mpsc::Sender<ClapRestartResult>),
    /// `Some(title)` opens the editor, `None` closes it. No reply: the
    /// shared editor flag reports the outcome.
    Editor(Option<String>),
    /// An LV2 plug-in's editor, found while loading on the protocol thread.
    #[cfg(all(lv2_host, target_os = "linux"))]
    AttachLv2Ui(Box<crate::lv2_ui::Lv2UiSpec>),
    Exit(i32),
}

/// The protocol thread's handle on the main thread.
#[derive(Clone)]
pub(crate) struct MainLink {
    tx: mpsc::Sender<MainRequest>,
    waker: Waker,
    /// The editor window is opening or open (reported in BLOCK_OUT).
    pub(crate) editor: Arc<AtomicBool>,
    /// The plug-in requested a restart on the main thread. The protocol
    /// thread restarts it before the next block.
    pub(crate) restart: Arc<AtomicBool>,
}

impl MainLink {
    pub(crate) fn send(&self, request: MainRequest) -> bool {
        let sent = self.tx.send(request).is_ok();
        self.waker.wake();
        sent
    }

    /// Runs a request on the main thread and waits for its answer.
    pub(crate) fn call<T>(&self, make: impl FnOnce(mpsc::Sender<T>) -> MainRequest) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        if !self.send(make(tx)) {
            return None;
        }
        rx.recv().ok()
    }
}

/// Wakes the main thread from its wait: a pipe on Linux, which the wait
/// polls next to the X11 connection and the plug-in's own descriptors.
#[derive(Clone)]
struct Waker {
    #[cfg(target_os = "linux")]
    pipe: Arc<WakePipe>,
    #[cfg(not(target_os = "linux"))]
    thread: std::thread::Thread,
}

#[cfg(target_os = "linux")]
struct WakePipe {
    read: std::os::fd::OwnedFd,
    write: std::os::fd::OwnedFd,
}

impl Waker {
    fn new() -> Self {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::FromRawFd;
            let mut fds = [0; 2];
            // SAFETY: pipe2 writes two new descriptors into `fds`, which the
            // OwnedFds below take over.
            let ok = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
            assert_eq!(ok, 0, "could not create the plug-in host wake pipe");
            // SAFETY: both descriptors are fresh and owned by nothing else.
            let (read, write) = unsafe {
                (
                    std::os::fd::OwnedFd::from_raw_fd(fds[0]),
                    std::os::fd::OwnedFd::from_raw_fd(fds[1]),
                )
            };
            Self {
                pipe: Arc::new(WakePipe { read, write }),
            }
        }
        #[cfg(not(target_os = "linux"))]
        Self {
            thread: std::thread::current(),
        }
    }

    fn wake(&self) {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // A full pipe already holds a wake-up; ignore EAGAIN.
            // SAFETY: writes one byte from a live local to an owned descriptor.
            let _ = unsafe { libc::write(self.pipe.write.as_raw_fd(), [1_u8].as_ptr().cast(), 1) };
        }
        #[cfg(not(target_os = "linux"))]
        self.thread.unpark();
    }

    #[cfg(target_os = "linux")]
    fn drain(&self) {
        use std::os::fd::AsRawFd;
        let mut buf = [0_u8; 64];
        // SAFETY: reads into a live local buffer from an owned, non-blocking descriptor.
        while unsafe {
            libc::read(
                self.pipe.read.as_raw_fd(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        } > 0
        {}
    }
}

/// Whether this process is `overdaw-plugin-host` (set before any plug-in
/// loads). The CLAP host offers `posix-fd-support` only here, where the
/// main loop polls the descriptors; the DAW's own loop does not.
static CHILD_PROCESS: AtomicBool = AtomicBool::new(false);

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn in_child_process() -> bool {
    CHILD_PROCESS.load(Ordering::Acquire)
}

/// Longest wait when nothing is due: CLAP `request_callback` raises a flag
/// without waking us, so check it at least this often.
const IDLE_WAIT: Duration = Duration::from_millis(30);
/// An open editor redraws on its own timers and descriptors. This bounds
/// the wait for editors that rely on host idle calls instead (LV2 idle).
const EDITOR_WAIT: Duration = Duration::from_millis(16);

/// Runs the child: `protocol` on its own thread, the main loop here.
/// Returns the process exit code.
pub(crate) fn run(protocol: impl FnOnce(MainLink) -> i32 + Send + 'static) -> i32 {
    CHILD_PROCESS.store(true, Ordering::Release);
    let (tx, rx) = mpsc::channel();
    let waker = Waker::new();
    let editor = Arc::new(AtomicBool::new(false));
    let restart = Arc::new(AtomicBool::new(false));
    let link = MainLink {
        tx,
        waker: waker.clone(),
        editor: Arc::clone(&editor),
        restart: Arc::clone(&restart),
    };
    let spawned = std::thread::Builder::new()
        .name("plugin-host-protocol".to_owned())
        .spawn(move || {
            let code = protocol(link.clone());
            link.send(MainRequest::Exit(code));
        });
    if spawned.is_err() {
        return 1;
    }
    let mut main = MainSide::new(editor, restart);
    loop {
        loop {
            match rx.try_recv() {
                Ok(MainRequest::Exit(code)) => {
                    main.shutdown();
                    return code;
                }
                Ok(request) => main.handle(request),
                Err(mpsc::TryRecvError::Empty) => break,
                // The protocol thread died without saying why.
                Err(mpsc::TryRecvError::Disconnected) => {
                    main.shutdown();
                    return 1;
                }
            }
        }
        main.poll();
        main.wait(&waker);
    }
}

/// Everything the main thread owns.
struct MainSide {
    editor_flag: Arc<AtomicBool>,
    restart_flag: Arc<AtomicBool>,
    plugin: Option<LoadedClapPlugin>,
    /// The sample rate and longest block `plugin` was activated with.
    activation: (u32, usize),
    #[cfg(target_os = "linux")]
    vst3: Option<crate::vst3_host::Vst3Main>,
    #[cfg(target_os = "linux")]
    editor: crate::child_editor::EditorHost,
}

impl MainSide {
    fn new(editor_flag: Arc<AtomicBool>, restart_flag: Arc<AtomicBool>) -> Self {
        Self {
            restart_flag,
            #[cfg(target_os = "linux")]
            editor: crate::child_editor::EditorHost::new(Arc::clone(&editor_flag)),
            editor_flag,
            plugin: None,
            activation: (0, 0),
            #[cfg(target_os = "linux")]
            vst3: None,
        }
    }

    fn handle(&mut self, request: MainRequest) {
        match request {
            MainRequest::LoadClap(spec, reply) => {
                let _ = reply.send(self.load_clap(&spec));
            }
            #[cfg(target_os = "linux")]
            MainRequest::LoadVst3(spec, reply) => {
                let result = crate::vst3_host::load(&spec).map(|(main, audio, report)| {
                    self.vst3 = Some(main);
                    (audio, report)
                });
                let _ = reply.send(result);
            }
            MainRequest::SaveState(reply) => {
                #[cfg(target_os = "linux")]
                if let Some(vst3) = &mut self.vst3 {
                    let _ = reply.send(vst3.save_state());
                    return;
                }
                let blob = self.plugin.as_mut().and_then(|p| p.save_state().ok());
                let _ = reply.send(blob);
            }
            MainRequest::LoadState(blob, reply) => {
                #[cfg(target_os = "linux")]
                if let Some(vst3) = &mut self.vst3 {
                    let _ = reply.send(vst3.load_state(&blob));
                    return;
                }
                let ok = self
                    .plugin
                    .as_mut()
                    .is_some_and(|p| p.load_state(&blob).is_ok());
                let _ = reply.send(ok);
            }
            MainRequest::RestartClap(node, reply) => {
                let _ = reply.send(self.restart_clap(node));
            }
            MainRequest::Editor(title) => self.editor(title),
            #[cfg(all(lv2_host, target_os = "linux"))]
            MainRequest::AttachLv2Ui(spec) => self.editor.attach_lv2(*spec),
            MainRequest::Exit(_) => {}
        }
    }

    fn load_clap(&mut self, spec: &LoadSpec) -> ClapLoadResult {
        let (mut loaded, mut node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(&spec.bundle),
            &spec.plugin_id,
            &spec.plugin_name,
            spec.role,
            spec.sample_rate,
            spec.max_frames,
            spec.state.as_deref(),
        )
        .map_err(|err| err.to_string())?;
        if spec.midi_channel != 0 {
            node.set_midi_channel(spec.midi_channel);
        }
        let report = LoadReport {
            latency: node.latency() as u32,
            tail: node.tail_frames(),
            descriptor: crate::child_host::clap_descriptor(&mut loaded, &node),
            has_editor: Self::clap_has_editor(&mut loaded),
        };
        self.plugin = Some(loaded);
        self.activation = (spec.sample_rate, spec.max_frames);
        Ok((node, report))
    }

    /// Deactivates and activates the same instance, as its restart request
    /// asks: it keeps its state, its editor window and what it has learned
    /// about its latency, none of which would survive a new process.
    fn restart_clap(&mut self, node: Box<ClapAudioNode>) -> ClapRestartResult {
        let plugin = self
            .plugin
            .as_mut()
            .ok_or_else(|| "no plug-in is loaded".to_owned())?;
        plugin.deactivate_node(node);
        let restarted = plugin
            .reactivate(self.activation.0, self.activation.1)
            .map_err(|err| err.to_string());
        // This activation is the answer to anything it asked for meanwhile.
        let _ = plugin.take_restart_requested();
        restarted
    }

    fn clap_has_editor(loaded: &mut LoadedClapPlugin) -> bool {
        #[cfg(target_os = "linux")]
        {
            crate::child_editor::x11_available() && loaded.x11_editor().is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = loaded;
            false
        }
    }

    fn editor(&mut self, title: Option<String>) {
        #[cfg(target_os = "linux")]
        {
            if let Some(vst3) = &mut self.vst3 {
                match title {
                    Some(title) => self.editor.open_vst3(vst3, &title),
                    None => self.editor.close_vst3(vst3),
                }
                return;
            }
            match title {
                Some(title) => self.editor.open(self.plugin.as_mut(), &title),
                None => self.editor.close(self.plugin.as_mut()),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = title;
            self.editor_flag.store(false, Ordering::Release);
        }
    }

    fn poll(&mut self) {
        if let Some(plugin) = &mut self.plugin {
            plugin.poll_main_thread();
            if plugin.take_restart_requested() {
                self.restart_flag.store(true, Ordering::Release);
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(vst3) = &mut self.vst3 {
            vst3.poll();
            self.editor.poll_vst3(vst3);
            return;
        }
        #[cfg(target_os = "linux")]
        self.editor.poll(self.plugin.as_mut());
    }

    fn deadline(&self) -> Duration {
        let mut wait = IDLE_WAIT;
        if self.editor_flag.load(Ordering::Acquire) {
            wait = EDITOR_WAIT;
        }
        let due = self.plugin.as_ref().and_then(LoadedClapPlugin::next_timer);
        #[cfg(target_os = "linux")]
        let due = if self.vst3.is_some() {
            due.into_iter()
                .chain(crate::child_editor::vst3_next_timer())
                .min()
        } else {
            due
        };
        if let Some(due) = due {
            wait = wait.min(due.saturating_duration_since(Instant::now()));
        }
        wait
    }

    fn wait(&mut self, waker: &Waker) {
        let timeout = self.deadline();
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let mut fds = vec![libc::pollfd {
                fd: waker.pipe.read.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            let watched = self.editor.watched_fds(self.plugin.as_ref());
            fds.extend(watched.iter().map(|&(fd, events)| libc::pollfd {
                fd,
                events,
                revents: 0,
            }));
            let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
            // SAFETY: `fds` is a live, correctly sized array of pollfd.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
            if ready > 0 {
                if fds[0].revents != 0 {
                    waker.drain();
                }
                let fired: Vec<(i32, i16)> = fds[1..]
                    .iter()
                    .filter(|pfd| pfd.revents != 0)
                    .map(|pfd| (pfd.fd, pfd.revents))
                    .collect();
                if self.vst3.is_some() {
                    self.editor.vst3_fds_ready(&fired);
                } else {
                    self.editor.fds_ready(self.plugin.as_mut(), &fired);
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = waker;
            std::thread::park_timeout(timeout);
        }
    }

    fn shutdown(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(vst3) = &mut self.vst3 {
            self.editor.close_vst3(vst3);
        }
        #[cfg(target_os = "linux")]
        self.editor.close(self.plugin.as_mut());
        self.editor_flag.store(false, Ordering::Release);
    }
}
