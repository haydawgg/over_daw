//! Plug-in editor windows in `overdaw-plugin-host` on Linux.
//!
//! Each child shows at most one editor, in a top-level X11 window it owns
//! (through Xwayland on a Wayland desktop). CLAP editors embed in it, or
//! open their own floating window; LV2 X11 UIs embed in it (`lv2_ui.rs`).
//! The window lives on the child's main thread, next to the plug-in's
//! timers and descriptors, so a slow editor never delays audio.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use x11rb::connection::Connection;
use x11rb::properties::WmSizeHints;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    StackMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::clap_host::LoadedClapPlugin;

/// Whether an X server looks reachable. Checked at load, before the parent
/// is told the plug-in has an editor; a failed connection still reports
/// "closed" when the user tries to open it.
pub(crate) fn x11_available() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|display| !display.is_empty())
}

/// What happened to the editor window since the last poll.
enum WindowEvent {
    Close,
    Resized(u32, u32),
}

struct Atoms {
    wm_protocols: u32,
    wm_delete_window: u32,
    net_wm_name: u32,
    utf8_string: u32,
    net_wm_pid: u32,
}

/// The child's X11 connection.
pub(crate) struct X11 {
    conn: RustConnection,
    root: u32,
    black: u32,
    atoms: Atoms,
}

impl X11 {
    fn connect() -> Result<Self, String> {
        let (conn, screen) =
            x11rb::connect(None).map_err(|err| format!("no X11 display for the editor: {err}"))?;
        let setup = conn.setup();
        let screen = &setup.roots[screen];
        let (root, black) = (screen.root, screen.black_pixel);
        let intern = |name: &[u8]| -> Result<u32, String> {
            conn.intern_atom(false, name)
                .map_err(|err| err.to_string())?
                .reply()
                .map(|reply| reply.atom)
                .map_err(|err| err.to_string())
        };
        let atoms = Atoms {
            wm_protocols: intern(b"WM_PROTOCOLS")?,
            wm_delete_window: intern(b"WM_DELETE_WINDOW")?,
            net_wm_name: intern(b"_NET_WM_NAME")?,
            utf8_string: intern(b"UTF8_STRING")?,
            net_wm_pid: intern(b"_NET_WM_PID")?,
        };
        Ok(Self {
            conn,
            root,
            black,
            atoms,
        })
    }

    pub(crate) fn fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.conn.stream().as_raw_fd()
    }

    /// Creates and maps a top-level window `width` × `height` titled `title`.
    pub(crate) fn create_window(
        &self,
        (width, height): (u32, u32),
        title: &str,
        resizable: bool,
    ) -> Result<u32, String> {
        let err = |e: &dyn std::fmt::Display| format!("could not create the editor window: {e}");
        let (width, height) = clamp_size(width, height);
        let window = self.conn.generate_id().map_err(|e| err(&e))?;
        self.conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                self.root,
                0,
                0,
                width as u16,
                height as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new()
                    .background_pixel(self.black)
                    .event_mask(EventMask::STRUCTURE_NOTIFY),
            )
            .map_err(|e| err(&e))?;
        let title = title.replace('\0', "");
        let latin1: Vec<u8> = title
            .chars()
            .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
            .collect();
        let set = || -> Result<(), x11rb::errors::ConnectionError> {
            self.conn.change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                &latin1,
            )?;
            self.conn.change_property8(
                PropMode::REPLACE,
                window,
                self.atoms.net_wm_name,
                self.atoms.utf8_string,
                title.as_bytes(),
            )?;
            self.conn.change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                b"overdaw-plugin-host\0OverDAW\0",
            )?;
            self.conn.change_property32(
                PropMode::REPLACE,
                window,
                self.atoms.wm_protocols,
                AtomEnum::ATOM,
                &[self.atoms.wm_delete_window],
            )?;
            self.conn.change_property32(
                PropMode::REPLACE,
                window,
                self.atoms.net_wm_pid,
                AtomEnum::CARDINAL,
                &[std::process::id()],
            )?;
            Ok(())
        };
        set().map_err(|e| err(&e))?;
        self.set_size_hints(window, (width, height), resizable);
        self.conn.map_window(window).map_err(|e| err(&e))?;
        self.conn.flush().map_err(|e| err(&e))?;
        Ok(window)
    }

    fn set_size_hints(&self, window: u32, (width, height): (u32, u32), resizable: bool) {
        let mut hints = WmSizeHints::new();
        if !resizable {
            let size = (width as i32, height as i32);
            hints.min_size = Some(size);
            hints.max_size = Some(size);
        }
        if let Ok(cookie) = hints.set_normal_hints(&self.conn, window) {
            cookie.ignore_error();
        }
    }

    pub(crate) fn resize(&self, window: u32, (width, height): (u32, u32), resizable: bool) {
        let (width, height) = clamp_size(width, height);
        self.set_size_hints(window, (width, height), resizable);
        let _ = self.conn.configure_window(
            window,
            &ConfigureWindowAux::new().width(width).height(height),
        );
        let _ = self.conn.flush();
    }

    /// The size of `window`, if it exists.
    #[cfg(lv2_host)]
    fn geometry(&self, window: u32) -> Option<(u32, u32)> {
        if window == 0 {
            return None;
        }
        let reply = self.conn.get_geometry(window).ok()?.reply().ok()?;
        (reply.width > 0 && reply.height > 0)
            .then_some((u32::from(reply.width), u32::from(reply.height)))
    }

    /// Resizes an editor's own window inside ours.
    #[cfg(lv2_host)]
    fn resize_child(&self, window: u32, (width, height): (u32, u32)) {
        if window == 0 {
            return;
        }
        let (width, height) = clamp_size(width, height);
        let _ = self.conn.configure_window(
            window,
            &ConfigureWindowAux::new().width(width).height(height),
        );
        let _ = self.conn.flush();
    }

    /// Brings an open editor back to the front.
    pub(crate) fn raise(&self, window: u32) {
        let _ = self.conn.map_window(window);
        let _ = self.conn.configure_window(
            window,
            &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
        );
        let _ = self.conn.flush();
    }

    pub(crate) fn destroy(&self, window: u32) {
        let _ = self.conn.destroy_window(window);
        let _ = self.conn.flush();
    }

    fn events(&self, window: u32) -> Vec<WindowEvent> {
        let mut events = Vec::new();
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            match event {
                Event::ClientMessage(message)
                    if message.window == window
                        && message.type_ == self.atoms.wm_protocols
                        && message.data.as_data32()[0] == self.atoms.wm_delete_window =>
                {
                    events.push(WindowEvent::Close);
                }
                Event::ConfigureNotify(configure) if configure.window == window => {
                    events.push(WindowEvent::Resized(
                        u32::from(configure.width),
                        u32::from(configure.height),
                    ));
                }
                Event::DestroyNotify(destroyed) if destroyed.window == window => {
                    events.push(WindowEvent::Close);
                }
                _ => {}
            }
        }
        events
    }
}

/// X11 sizes are 16-bit; keep editors on screen-sized windows.
fn clamp_size(width: u32, height: u32) -> (u32, u32) {
    (width.clamp(16, 8192), height.clamp(16, 8192))
}

/// Which editor is open.
enum Open {
    /// Embedded in our window, which tracks the editor's size.
    ClapEmbedded {
        window: u32,
        size: (u32, u32),
        resizable: bool,
    },
    /// The plug-in's own floating window.
    ClapFloating,
    #[cfg(lv2_host)]
    Lv2 {
        window: u32,
        ui: Box<crate::lv2_ui::Lv2Ui>,
    },
    /// A VST3 view in our window. `size` is shared with the view's resize
    /// callback, which resizes the window itself.
    Vst3 {
        window: u32,
        size: Rc<Cell<(u32, u32)>>,
        resizable: bool,
    },
    /// A VST3 view in a window of its own.
    Vst3Floating,
}

/// The child's editor: at most one window, opened and closed on request.
pub(crate) struct EditorHost {
    /// Shared with the protocol thread, which reports it in BLOCK_OUT.
    flag: Arc<AtomicBool>,
    /// Shared with a VST3 editor's resize callback.
    x11: Option<Rc<X11>>,
    open: Option<Open>,
    #[cfg(lv2_host)]
    lv2: Option<crate::lv2_ui::Lv2UiSpec>,
}

impl EditorHost {
    pub(crate) fn new(flag: Arc<AtomicBool>) -> Self {
        Self {
            flag,
            x11: None,
            open: None,
            #[cfg(lv2_host)]
            lv2: None,
        }
    }

    #[cfg(lv2_host)]
    pub(crate) fn attach_lv2(&mut self, spec: crate::lv2_ui::Lv2UiSpec) {
        self.lv2 = Some(spec);
    }

    fn x11(&mut self) -> Result<&X11, String> {
        if self.x11.is_none() {
            self.x11 = Some(Rc::new(X11::connect()?));
        }
        Ok(self.x11.as_deref().expect("connected above"))
    }

    pub(crate) fn open(&mut self, plugin: Option<&mut LoadedClapPlugin>, title: &str) {
        let result = match &self.open {
            Some(Open::ClapEmbedded { window, .. }) => {
                if let Some(x11) = &self.x11 {
                    x11.raise(*window);
                }
                Ok(())
            }
            #[cfg(lv2_host)]
            Some(Open::Lv2 { window, .. }) => {
                if let Some(x11) = &self.x11 {
                    x11.raise(*window);
                }
                Ok(())
            }
            Some(Open::Vst3 { window, .. }) => {
                if let Some(x11) = &self.x11 {
                    x11.raise(*window);
                }
                Ok(())
            }
            Some(Open::ClapFloating | Open::Vst3Floating) => Ok(()),
            None => self.open_new(plugin, title),
        };
        if let Err(message) = result {
            eprintln!("overdaw-plugin-host: {message}");
            self.flag.store(false, Ordering::Release);
        } else {
            self.flag.store(true, Ordering::Release);
        }
    }

    fn open_new(
        &mut self,
        plugin: Option<&mut LoadedClapPlugin>,
        title: &str,
    ) -> Result<(), String> {
        #[cfg(lv2_host)]
        if self.lv2.is_some() {
            return self.open_lv2(title);
        }
        let plugin = plugin.ok_or_else(|| "no plug-in is loaded".to_owned())?;
        let embedded = plugin
            .x11_editor()
            .ok_or_else(|| "this plug-in has no X11 editor".to_owned())?;
        if !embedded {
            if let Err(message) = plugin.create_x11_editor(false, title) {
                plugin.close_editor();
                return Err(message);
            }
            self.open = Some(Open::ClapFloating);
            return Ok(());
        }
        // Connect before creating the editor, so a missing display leaves
        // nothing half-made.
        self.x11()?;
        let size = match plugin.create_x11_editor(true, title) {
            Ok(size) => size.unwrap_or((640, 480)),
            Err(message) => {
                plugin.close_editor();
                return Err(message);
            }
        };
        let resizable = plugin.x11_editor_can_resize();
        let x11 = self.x11.as_ref().expect("connected above");
        let window = match x11.create_window(size, title, resizable) {
            Ok(window) => window,
            Err(message) => {
                plugin.close_editor();
                return Err(message);
            }
        };
        if let Err(message) = plugin.attach_x11_editor(window) {
            plugin.close_editor();
            x11.destroy(window);
            return Err(message);
        }
        self.open = Some(Open::ClapEmbedded {
            window,
            size,
            resizable,
        });
        Ok(())
    }

    #[cfg(lv2_host)]
    fn open_lv2(&mut self, title: &str) -> Result<(), String> {
        self.x11()?;
        let spec = self.lv2.as_ref().expect("checked by the caller");
        let x11 = self.x11.as_ref().expect("connected above");
        let window = x11.create_window(spec.initial_size(), title, spec.resizable())?;
        match crate::lv2_ui::Lv2Ui::instantiate(spec, window) {
            Ok(mut ui) => {
                // Editors announce their size through ui:resize; others
                // have already sized their own window inside ours.
                if let Some(size) = ui.size().or_else(|| x11.geometry(ui.widget())) {
                    x11.resize(window, size, spec.resizable());
                }
                self.open = Some(Open::Lv2 {
                    window,
                    ui: Box::new(ui),
                });
                Ok(())
            }
            Err(message) => {
                x11.destroy(window);
                Err(message)
            }
        }
    }

    pub(crate) fn close(&mut self, plugin: Option<&mut LoadedClapPlugin>) {
        match self.open.take() {
            Some(Open::ClapEmbedded { window, .. }) => {
                if let Some(plugin) = plugin {
                    plugin.close_editor();
                }
                if let Some(x11) = &self.x11 {
                    x11.destroy(window);
                }
            }
            Some(Open::ClapFloating) => {
                if let Some(plugin) = plugin {
                    plugin.close_editor();
                }
            }
            #[cfg(lv2_host)]
            Some(Open::Lv2 { window, ui }) => {
                drop(ui);
                if let Some(x11) = &self.x11 {
                    x11.destroy(window);
                }
            }
            // `close_vst3` detaches the view first.
            Some(Open::Vst3 { window, .. }) => {
                if let Some(x11) = &self.x11 {
                    x11.destroy(window);
                }
            }
            Some(Open::Vst3Floating) | None => {}
        }
        self.flag.store(false, Ordering::Release);
    }

    /// Window events, editor resize requests and the editor closing itself.
    pub(crate) fn poll(&mut self, mut plugin: Option<&mut LoadedClapPlugin>) {
        if let Some(plugin) = plugin.as_deref_mut() {
            plugin.poll_editor();
        }
        let events = match (&self.open, &self.x11) {
            (Some(Open::ClapEmbedded { window, .. }), Some(x11)) => x11.events(*window),
            #[cfg(lv2_host)]
            (Some(Open::Lv2 { window, .. }), Some(x11)) => x11.events(*window),
            (_, Some(x11)) => {
                // Drain events for windows already gone.
                let _ = x11.events(0);
                Vec::new()
            }
            _ => Vec::new(),
        };
        let mut close = false;
        match &mut self.open {
            Some(Open::ClapEmbedded {
                window,
                size,
                resizable,
            }) => {
                let Some(plugin) = plugin.as_deref_mut() else {
                    return;
                };
                if !plugin.editor_open() {
                    // The plug-in destroyed its editor itself.
                    close = true;
                }
                let x11 = self.x11.as_ref().expect("an embedded editor has a window");
                for event in events {
                    match event {
                        WindowEvent::Close => close = true,
                        WindowEvent::Resized(width, height)
                            if *resizable && (width, height) != *size =>
                        {
                            if let Some(taken) = plugin.resize_x11_editor(width, height) {
                                if taken != (width, height) {
                                    x11.resize(*window, taken, true);
                                }
                                *size = taken;
                            }
                        }
                        WindowEvent::Resized(..) => {}
                    }
                }
                if let Some(wanted) = plugin.take_x11_resize_request() {
                    *size = wanted;
                    x11.resize(*window, wanted, *resizable);
                }
            }
            Some(Open::ClapFloating) => {
                if plugin.as_deref_mut().is_some_and(|p| !p.editor_open()) {
                    close = true;
                }
            }
            #[cfg(lv2_host)]
            Some(Open::Lv2 { window, ui }) => {
                let x11 = self.x11.as_ref().expect("an LV2 editor has a window");
                for event in events {
                    match event {
                        WindowEvent::Close => close = true,
                        WindowEvent::Resized(width, height) => {
                            if ui.resizable() {
                                x11.resize_child(ui.widget(), (width, height));
                            }
                            ui.host_resized(width, height);
                        }
                    }
                }
                if !ui.idle() {
                    close = true;
                }
                if let Some(wanted) = ui.take_resize_request() {
                    x11.resize(*window, wanted, ui.resizable());
                }
            }
            Some(Open::Vst3 { .. } | Open::Vst3Floating) | None => {}
        }
        if close {
            self.close(plugin);
        }
    }

    /// Descriptors the main loop waits on: the X11 connection and the
    /// plug-in's own (`posix-fd-support`), as `(fd, poll events)`.
    pub(crate) fn watched_fds(&self, plugin: Option<&LoadedClapPlugin>) -> Vec<(i32, i16)> {
        use clack_extensions::posix_fd::FdFlags;
        let mut fds = Vec::new();
        if let Some(x11) = &self.x11 {
            fds.push((x11.fd(), libc::POLLIN));
        }
        // A VST3 editor's descriptors (`IRunLoop`); none for other formats.
        for fd in plughost_formats::vst3::run_loop::watched_fds() {
            fds.push((fd, libc::POLLIN));
        }
        if let Some(plugin) = plugin {
            for (fd, flags) in plugin.posix_fds() {
                let mut events = 0;
                if flags.contains(FdFlags::READ) {
                    events |= libc::POLLIN;
                }
                if flags.contains(FdFlags::WRITE) {
                    events |= libc::POLLOUT;
                }
                if flags.contains(FdFlags::ERROR) {
                    events |= libc::POLLERR;
                }
                fds.push((fd, events));
            }
        }
        fds
    }

    /// Hands ready plug-in descriptors to the plug-in.
    pub(crate) fn fds_ready(
        &mut self,
        plugin: Option<&mut LoadedClapPlugin>,
        fired: &[(i32, i16)],
    ) {
        use clack_extensions::posix_fd::FdFlags;
        let Some(plugin) = plugin else {
            return;
        };
        let x11_fd = self.x11.as_ref().map(|x11| x11.fd());
        for &(fd, revents) in fired {
            if Some(fd) == x11_fd {
                continue;
            }
            let mut flags = FdFlags::empty();
            if revents & libc::POLLIN != 0 {
                flags |= FdFlags::READ;
            }
            if revents & libc::POLLOUT != 0 {
                flags |= FdFlags::WRITE;
            }
            if revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                flags |= FdFlags::ERROR;
            }
            plugin.on_posix_fd(fd, flags);
        }
    }
}

/// When the next VST3 editor timer is due.
pub(crate) fn vst3_next_timer() -> Option<std::time::Instant> {
    plughost_formats::vst3::run_loop::next_timer()
}

impl EditorHost {
    /// Opens the VST3 editor, or raises it when it is open.
    pub(crate) fn open_vst3(&mut self, plugin: &mut crate::vst3_host::Vst3Main, title: &str) {
        let result = match &self.open {
            Some(Open::Vst3 { window, .. }) => {
                if let Some(x11) = &self.x11 {
                    x11.raise(*window);
                }
                Ok(())
            }
            Some(Open::Vst3Floating) => Ok(()),
            _ => self.open_new_vst3(plugin, title),
        };
        if let Err(message) = result {
            eprintln!("overdaw-plugin-host: {message}");
            self.flag.store(false, Ordering::Release);
        } else {
            self.flag.store(true, Ordering::Release);
        }
    }

    fn open_new_vst3(
        &mut self,
        plugin: &mut crate::vst3_host::Vst3Main,
        title: &str,
    ) -> Result<(), String> {
        self.x11()?;
        let x11 = Rc::clone(self.x11.as_ref().expect("connected above"));
        let window = x11.create_window((640, 480), title, true)?;
        let size = Rc::new(Cell::new((640, 480)));
        let resizable = Rc::new(Cell::new(true));
        let resize: plughost_formats::ResizeRequest = {
            let (x11, size, resizable) = (Rc::clone(&x11), Rc::clone(&size), Rc::clone(&resizable));
            Box::new(move |width, height| {
                let wanted = clamp_size(width, height);
                x11.resize(window, wanted, resizable.get());
                size.set(wanted);
                true
            })
        };
        match plugin.open_editor(window, resize) {
            Ok(plughost_formats::EditorView::Embedded { width, height }) => {
                let can_resize = plugin.editor_can_resize();
                resizable.set(can_resize);
                let wanted = clamp_size(width, height);
                x11.resize(window, wanted, can_resize);
                size.set(wanted);
                self.open = Some(Open::Vst3 {
                    window,
                    size,
                    resizable: can_resize,
                });
                Ok(())
            }
            Ok(_) => {
                x11.destroy(window);
                self.open = Some(Open::Vst3Floating);
                Ok(())
            }
            Err(message) => {
                x11.destroy(window);
                Err(message)
            }
        }
    }

    pub(crate) fn close_vst3(&mut self, plugin: &mut crate::vst3_host::Vst3Main) {
        if matches!(self.open, Some(Open::Vst3 { .. } | Open::Vst3Floating)) {
            plugin.close_editor();
        }
        self.close(None);
    }

    /// Timers, window events and resizes for an open VST3 editor.
    pub(crate) fn poll_vst3(&mut self, plugin: &mut crate::vst3_host::Vst3Main) {
        plughost_formats::vst3::run_loop::fire_due_timers();
        let events = match (&self.open, &self.x11) {
            (Some(Open::Vst3 { window, .. }), Some(x11)) => x11.events(*window),
            (_, Some(x11)) => {
                let _ = x11.events(0);
                Vec::new()
            }
            _ => Vec::new(),
        };
        let mut close = plugin.editor_closed_itself();
        if let Some(Open::Vst3 {
            window,
            size,
            resizable,
        }) = &self.open
        {
            let x11 = self.x11.as_ref().expect("a VST3 editor has a window");
            for event in events {
                match event {
                    WindowEvent::Close => close = true,
                    WindowEvent::Resized(width, height)
                        if *resizable && (width, height) != size.get() =>
                    {
                        if let Some(taken) = plugin.resize_editor(width, height) {
                            let taken = clamp_size(taken.0, taken.1);
                            if taken != (width, height) {
                                x11.resize(*window, taken, true);
                            }
                            size.set(taken);
                        }
                    }
                    WindowEvent::Resized(..) => {}
                }
            }
        }
        if close && self.open.is_some() {
            self.close_vst3(plugin);
        }
    }

    /// Hands ready descriptors to the VST3 editor that registered them.
    pub(crate) fn vst3_fds_ready(&mut self, fired: &[(i32, i16)]) {
        let x11_fd = self.x11.as_ref().map(|x11| x11.fd());
        for &(fd, _) in fired {
            if Some(fd) != x11_fd {
                plughost_formats::vst3::run_loop::dispatch_fd(fd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_window_opens_resizes_and_closes_when_a_display_exists() {
        if !x11_available() {
            return;
        }
        let Ok(x11) = X11::connect() else {
            return;
        };
        let window = x11
            .create_window((320, 200), "OverDAW test — Lead", false)
            .unwrap();
        x11.resize(window, (400, 300), true);
        x11.raise(window);
        // No close request is pending for a fresh window.
        assert!(
            !x11.events(window)
                .iter()
                .any(|event| matches!(event, WindowEvent::Close))
        );
        x11.destroy(window);
    }

    #[test]
    fn window_sizes_stay_inside_x11_limits() {
        assert_eq!(clamp_size(0, 100_000), (16, 8192));
    }
}
