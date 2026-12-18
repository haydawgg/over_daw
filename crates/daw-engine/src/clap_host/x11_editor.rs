//! A CLAP plug-in's own editor inside `overdaw-plugin-host` on Linux.
//!
//! The DAW keeps isolated plug-ins on generic controls; the child shows the
//! real editor. It prefers embedding in a window the child owns (X11
//! `set_parent`), which most Linux CLAPs support, and falls back to the
//! plug-in's own floating window. `child_editor.rs` owns the window.

use super::*;

fn local_gui(
    instance: &mut MainInstance,
) -> Option<(&mut PluginInstance<OverDawClapHost>, PluginGui)> {
    let MainInstance::Local(local) = instance else {
        return None;
    };
    let gui = local.access_shared_handler(|h| h.gui.get().copied().flatten())?;
    Some((local, gui))
}

impl LoadedClapPlugin {
    fn local_gui(&mut self) -> Option<(&mut PluginInstance<OverDawClapHost>, PluginGui)> {
        local_gui(&mut self.instance)
    }

    /// Which X11 editor the plug-in offers: `Some(true)` embedded,
    /// `Some(false)` only floating, `None` none.
    pub(crate) fn x11_editor(&mut self) -> Option<bool> {
        let (local, gui) = self.local_gui()?;
        let handle = local.plugin_handle();
        let supports = |is_floating| {
            gui.is_api_supported(
                &handle,
                GuiConfiguration {
                    api_type: GuiApiType::X11,
                    is_floating,
                },
            )
        };
        if supports(false) {
            Some(true)
        } else if supports(true) {
            Some(false)
        } else {
            None
        }
    }

    /// Creates the editor. An embedded one returns its size, for the host
    /// window; call [`Self::attach_x11_editor`] once that window exists.
    pub(crate) fn create_x11_editor(
        &mut self,
        embedded: bool,
        title: &str,
    ) -> Result<Option<(u32, u32)>, String> {
        let (local, gui) =
            local_gui(&mut self.instance).ok_or_else(|| "this plug-in has no editor".to_owned())?;
        local.access_shared_handler(|h| {
            h.clear_gui_requests();
            h.gui_resize_request.store(0, Ordering::Release);
        });
        let handle = local.plugin_handle();
        gui.create(
            &handle,
            GuiConfiguration {
                api_type: GuiApiType::X11,
                is_floating: !embedded,
            },
        )
        .map_err(|err| format!("could not create the editor: {err}"))?;
        self.gui_open = true;
        let size = if embedded {
            // The child's window uses physical pixels, like the plug-in.
            let _ = gui.set_scale(&handle, 1.0);
            let size = gui
                .get_size(&handle)
                .filter(|size| size.width > 0 && size.height > 0)
                .map_or((640, 480), |size| (size.width, size.height));
            Some(size)
        } else {
            if let Ok(title) = std::ffi::CString::new(title.replace('\0', "")) {
                gui.suggest_title(&handle, &title);
            }
            gui.show(&handle)
                .map_err(|err| format!("could not show the editor: {err}"))?;
            None
        };
        Ok(size)
    }

    /// Embeds the editor created by [`Self::create_x11_editor`] in `window`
    /// and shows it.
    pub(crate) fn attach_x11_editor(&mut self, window: u32) -> Result<(), String> {
        let (local, gui) = self
            .local_gui()
            .ok_or_else(|| "this plug-in has no editor".to_owned())?;
        let handle = local.plugin_handle();
        let parent = clack_extensions::gui::Window::from_x11_handle(window.into());
        // SAFETY: `window` is a live X11 window the caller keeps until it
        // destroys the editor.
        unsafe { gui.set_parent(&handle, parent) }
            .map_err(|err| format!("could not embed the editor: {err}"))?;
        gui.show(&handle)
            .map_err(|err| format!("could not show the editor: {err}"))
    }

    /// Whether the embedded editor can take a size the user drags to.
    pub(crate) fn x11_editor_can_resize(&mut self) -> bool {
        self.local_gui()
            .is_some_and(|(local, gui)| gui.can_resize(&local.plugin_handle()))
    }

    /// Offers the editor `width` × `height`; returns the size it took.
    pub(crate) fn resize_x11_editor(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        let (local, gui) = self.local_gui()?;
        let handle = local.plugin_handle();
        let wanted = GuiSize { width, height };
        let size = gui.adjust_size(&handle, wanted).unwrap_or(wanted);
        gui.set_size(&handle, size).ok()?;
        Some((size.width, size.height))
    }

    /// A size the embedded editor asked its host window for.
    pub(crate) fn take_x11_resize_request(&mut self) -> Option<(u32, u32)> {
        let (local, _) = self.local_gui()?;
        let packed =
            local.access_shared_handler(|h| h.gui_resize_request.swap(0, Ordering::AcqRel));
        (packed != 0).then_some(((packed >> 32) as u32, packed as u32))
    }

    /// Descriptors the plug-in registered through `posix-fd-support`.
    pub(crate) fn posix_fds(&self) -> Vec<(i32, clack_extensions::posix_fd::FdFlags)> {
        match &self.instance {
            MainInstance::Local(local) => local.access_handler(|h| h.fds.borrow().clone()),
            _ => Vec::new(),
        }
    }

    /// Tells the plug-in its descriptor `fd` is ready.
    pub(crate) fn on_posix_fd(&mut self, fd: i32, flags: clack_extensions::posix_fd::FdFlags) {
        let MainInstance::Local(local) = &mut self.instance else {
            return;
        };
        let Some(ext) = local.access_shared_handler(|h| h.posix_fd.get().copied().flatten()) else {
            return;
        };
        // A callback may have unregistered it since the poll.
        if !local.access_handler(|h| h.fds.borrow().iter().any(|&(known, _)| known == fd)) {
            return;
        }
        ext.on_fd(&local.plugin_handle(), fd, flags);
    }
}
