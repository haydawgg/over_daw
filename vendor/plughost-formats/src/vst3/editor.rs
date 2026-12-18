//! A plugin editor view attached to a native parent view that the host owns (an `NSView` on
//! macOS, an `HWND` on Windows, an X11 window on Linux).

use std::cell::Cell;
use std::ffi::c_void;

use vst3::Steinberg::Vst::{IEditController, IEditControllerTrait, ViewType};
use vst3::Steinberg::{
    IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewTrait, ViewRect, kInvalidArgument,
    kResultFalse, kResultOk, tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use super::errors::Vst3Error;
use crate::hosted::ResizeRequest;

#[cfg(target_os = "macos")]
const PLATFORM: vst3::Steinberg::FIDString = vst3::Steinberg::kPlatformTypeNSView;
#[cfg(target_os = "windows")]
const PLATFORM: vst3::Steinberg::FIDString = vst3::Steinberg::kPlatformTypeHWND;
// OverDAW: an X11 window ID on Linux, with the host run loop below.
#[cfg(target_os = "linux")]
const PLATFORM: vst3::Steinberg::FIDString = vst3::Steinberg::kPlatformTypeX11EmbedWindowID;

pub(crate) struct Editor {
    view: ComPtr<IPlugView>,
    _frame: ComWrapper<PlugFrame>,
}

impl Editor {
    /// OverDAW: whether the controller has an editor view for this platform, by creating one and
    /// releasing it unattached, as hosts do before offering an editor. Not in upstream plughost.
    pub fn probe(controller: &ComPtr<IEditController>) -> bool {
        // SAFETY: a ComPtr keeps the controller alive, and createView returns an owned reference or
        // null.
        let Some(view) = (unsafe { ComPtr::from_raw(controller.createView(ViewType::kEditor)) })
        else {
            return false;
        };
        // SAFETY: a ComPtr keeps the view alive, and the call takes a static string.
        unsafe { view.isPlatformTypeSupported(PLATFORM) == kResultOk }
    }

    /// # Safety
    ///
    /// `parent` must be a valid native view of the platform type that outlives the editor.
    pub unsafe fn attach(
        controller: &ComPtr<IEditController>,
        parent: *mut c_void,
        resize: ResizeRequest,
    ) -> Result<(Editor, (u32, u32)), Vst3Error> {
        // SAFETY: a ComPtr keeps the controller alive, and createView returns an owned reference or
        // null.
        let view = unsafe { ComPtr::from_raw(controller.createView(ViewType::kEditor)) }
            .ok_or(Vst3Error::NoEditor)?;
        // SAFETY: the caller guarantees `parent` as this function requires.
        unsafe { Editor::attach_view(view, parent, resize) }
    }

    /// Attaches `view` to `parent` once the window has the view's size.
    ///
    /// # Safety
    ///
    /// As [`Editor::attach`].
    unsafe fn attach_view(
        view: ComPtr<IPlugView>,
        parent: *mut c_void,
        resize: ResizeRequest,
    ) -> Result<(Editor, (u32, u32)), Vst3Error> {
        // SAFETY: a ComPtr keeps the interface alive, and the call takes plain values.
        if unsafe { view.isPlatformTypeSupported(PLATFORM) } != kResultOk {
            return Err(Vst3Error::NoEditor);
        }
        // A view lays itself out in its parent as it attaches. One placed at the top of a parent
        // smaller than its size stays that far below the top once the window grows, as an
        // AppKit view's frame is measured up from the bottom (iZotope's views do).
        let (width, height) = view_size(&view.as_com_ref());
        if width > 0 && height > 0 {
            resize(width, height);
        }
        let frame = ComWrapper::new(PlugFrame {
            resize,
            resizing: Cell::new(false),
            window: Cell::new(None),
        });
        let frame_ptr = frame
            .as_com_ref::<IPlugFrame>()
            .map_or(std::ptr::null_mut(), |f| f.as_ptr());
        // SAFETY: a ComPtr keeps the view alive, and the frame is null or this editor's own, which
        // it keeps until the drop clears it.
        unsafe { view.setFrame(frame_ptr) };
        // SAFETY: a ComPtr keeps the view alive, and the caller guarantees `parent` is a live
        // native view of the platform type.
        let result = unsafe { view.attached(parent, PLATFORM) };
        if result != kResultOk {
            // SAFETY: a ComPtr keeps the interface alive, and the call takes plain values.
            unsafe { view.setFrame(std::ptr::null_mut()) };
            return Err(Vst3Error::EditorAttach(result));
        }
        let editor = Editor {
            view,
            _frame: frame,
        };
        let size = editor.size();
        editor._frame.window.set(Some(size));
        Ok((editor, size))
    }

    pub fn size(&self) -> (u32, u32) {
        view_size(&self.view.as_com_ref())
    }

    pub fn can_resize(&self) -> bool {
        // SAFETY: a ComPtr keeps the interface alive, and the call takes plain values.
        unsafe { self.view.canResize() == kResultOk }
    }

    #[cfg(target_os = "windows")]
    pub fn set_scale(&self, scale: f64) -> Option<(u32, u32)> {
        use vst3::Steinberg::{IPlugViewContentScaleSupport, IPlugViewContentScaleSupportTrait};
        let scaling = self.view.cast::<IPlugViewContentScaleSupport>()?;
        // SAFETY: a ComPtr keeps the interface alive, and the call takes plain values.
        (unsafe { scaling.setContentScaleFactor(scale as f32) } == kResultOk).then(|| self.sized())
    }

    /// Offers the size the user dragged the window to. The view may adjust it, and may ask for
    /// another size while it resizes; the returned size is the one it took, which the window
    /// should have: the size it asked for, or else the adjusted size it accepted, or its own
    /// when it refused. What the view reports afterwards is [`Editor::size`].
    pub fn resize(&self, width: u32, height: u32) -> (u32, u32) {
        let mut rect = ViewRect {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        // SAFETY: a ComPtr keeps the view alive, and `rect` is a local.
        unsafe { self.view.checkSizeConstraint(&mut rect) };
        let adjusted = dimensions(&rect);
        let window = self._frame.window.get();
        // SAFETY: a ComPtr keeps the view alive, and `rect` is a local.
        if adjusted != self.size() && unsafe { self.view.onSize(&mut rect) } != kResultOk {
            return self.sized();
        }
        let taken = match self._frame.window.get() {
            Some(asked) if Some(asked) != window => asked,
            _ => adjusted,
        };
        self._frame.window.set(Some(taken));
        taken
    }

    /// The view's size, which the host gives the window on returning it.
    fn sized(&self) -> (u32, u32) {
        let size = self.size();
        self._frame.window.set(Some(size));
        size
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        // SAFETY: a ComPtr keeps the view alive; it is detached once, and its frame cleared, before
        // it is released.
        unsafe {
            self.view.removed();
            self.view.setFrame(std::ptr::null_mut());
        }
    }
}

fn view_size(view: &ComRef<'_, IPlugView>) -> (u32, u32) {
    // SAFETY: ViewRect is plain C data the view fills in.
    let mut rect: ViewRect = unsafe { std::mem::zeroed() };
    // SAFETY: the view reference is live for the call, and `rect` is a local.
    unsafe { view.getSize(&mut rect) };
    dimensions(&rect)
}

/// The width and height of a rectangle the plugin filled in. Its coordinates can be any `i32`s,
/// whose difference only fits a wider type.
fn dimensions(rect: &ViewRect) -> (u32, u32) {
    let length = |start: i32, end: i32| (i64::from(end) - i64::from(start)).max(0) as u32;
    (length(rect.left, rect.right), length(rect.top, rect.bottom))
}

#[cfg(test)]
#[path = "editor_tests.rs"]
mod tests;

struct PlugFrame {
    resize: ResizeRequest,
    /// The host window is being resized for the view. A view that asks again from the resize
    /// it sees is refused, as the SDK's host does, instead of resizing the window inside itself.
    resizing: Cell<bool>,
    /// The size the window has for the view: the view's size when it was attached, then each size
    /// the window was given. A view may already report the size it asks for, so only the window's
    /// own size tells whether the window has it.
    window: Cell<Option<(u32, u32)>>,
}

#[cfg(not(target_os = "linux"))]
impl Class for PlugFrame {
    type Interfaces = (IPlugFrame,);
}

// OverDAW: Linux editors find the host's run loop on their frame.
#[cfg(target_os = "linux")]
impl Class for PlugFrame {
    type Interfaces = (IPlugFrame, vst3::Steinberg::Linux::IRunLoop);
}

#[cfg(target_os = "linux")]
impl vst3::Steinberg::Linux::IRunLoopTrait for PlugFrame {
    unsafe fn registerEventHandler(
        &self,
        handler: *mut vst3::Steinberg::Linux::IEventHandler,
        fd: vst3::Steinberg::Linux::FileDescriptor,
    ) -> tresult {
        // SAFETY: forwarded unchanged from the editor.
        unsafe { super::run_loop::RunLoop.registerEventHandler(handler, fd) }
    }

    unsafe fn unregisterEventHandler(
        &self,
        handler: *mut vst3::Steinberg::Linux::IEventHandler,
    ) -> tresult {
        // SAFETY: forwarded unchanged from the editor.
        unsafe { super::run_loop::RunLoop.unregisterEventHandler(handler) }
    }

    unsafe fn registerTimer(
        &self,
        handler: *mut vst3::Steinberg::Linux::ITimerHandler,
        milliseconds: vst3::Steinberg::Linux::TimerInterval,
    ) -> tresult {
        // SAFETY: forwarded unchanged from the editor.
        unsafe { super::run_loop::RunLoop.registerTimer(handler, milliseconds) }
    }

    unsafe fn unregisterTimer(&self, handler: *mut vst3::Steinberg::Linux::ITimerHandler) -> tresult {
        // SAFETY: forwarded unchanged from the editor.
        unsafe { super::run_loop::RunLoop.unregisterTimer(handler) }
    }
}

impl IPlugFrameTrait for PlugFrame {
    /// Resizes the window unless it has the size, then the view if it does not have the size
    /// yet. The view is told only a size the window got.
    unsafe fn resizeView(&self, view: *mut IPlugView, new_size: *mut ViewRect) -> tresult {
        // SAFETY: the view calls with a pointer to itself, valid for the call, or null, which is
        // refused.
        let Some(view) = (unsafe { ComRef::from_raw(view) }) else {
            return kInvalidArgument;
        };
        if new_size.is_null() {
            return kInvalidArgument;
        }
        if self.resizing.get() {
            return kResultFalse;
        }
        // SAFETY: `new_size` is not null, checked above, and points to the ViewRect the view
        // passes.
        let mut rect = unsafe { *new_size };
        let size = dimensions(&rect);
        if self.window.get() != Some(size) {
            self.resizing.set(true);
            let resized = (self.resize)(size.0, size.1);
            self.resizing.set(false);
            if !resized {
                return kResultFalse;
            }
            self.window.set(Some(size));
        }
        if view_size(&view) != size {
            // SAFETY: the view is live for the call, and `rect` is a local.
            unsafe { view.onSize(&mut rect) };
        }
        kResultOk
    }
}
