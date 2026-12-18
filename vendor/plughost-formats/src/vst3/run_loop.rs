//! OverDAW: the host run loop Linux VST3 editors require (`Steinberg::Linux::IRunLoop`).
//!
//! A Linux editor has no event loop of its own. It asks the host, through its `IPlugFrame`, to
//! watch file descriptors (its X11 connection) and to call timers. The registrations live here,
//! per thread, and the host's main loop drives them: [`watched_fds`] to poll, [`dispatch_fd`]
//! when one is ready, and [`fire_due_timers`] by [`next_timer`]. Not in upstream plughost 0.4.2.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use vst3::Steinberg::Linux::{
    FileDescriptor, IEventHandler, IEventHandlerTrait, IRunLoopTrait, ITimerHandler,
    ITimerHandlerTrait, TimerInterval,
};
use vst3::Steinberg::{kInvalidArgument, kResultOk, tresult};
use vst3::{ComPtr, ComRef};

struct Timer {
    handler: ComPtr<ITimerHandler>,
    period: Duration,
    due: Instant,
}

#[derive(Default)]
struct Registry {
    handlers: Vec<(ComPtr<IEventHandler>, FileDescriptor)>,
    timers: Vec<Timer>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::default();
}

/// Descriptors editors on this thread asked to be told about.
#[must_use]
pub fn watched_fds() -> Vec<i32> {
    REGISTRY.with(|registry| registry.borrow().handlers.iter().map(|(_, fd)| *fd).collect())
}

/// Tells the editors watching `fd` that it is ready.
pub fn dispatch_fd(fd: i32) {
    // Clone the handlers out first: a handler may register or unregister.
    let handlers: Vec<ComPtr<IEventHandler>> = REGISTRY.with(|registry| {
        registry
            .borrow()
            .handlers
            .iter()
            .filter(|(_, known)| *known == fd)
            .map(|(handler, _)| handler.clone())
            .collect()
    });
    for handler in handlers {
        // SAFETY: the ComPtr keeps the handler alive for the call.
        unsafe { handler.onFDIsSet(fd) };
    }
}

/// When the next timer is due.
#[must_use]
pub fn next_timer() -> Option<Instant> {
    REGISTRY.with(|registry| registry.borrow().timers.iter().map(|t| t.due).min())
}

/// Calls every timer that is due.
pub fn fire_due_timers() {
    let now = Instant::now();
    let due: Vec<ComPtr<ITimerHandler>> = REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        registry
            .timers
            .iter_mut()
            .filter(|timer| timer.due <= now)
            .map(|timer| {
                timer.due = now + timer.period;
                timer.handler.clone()
            })
            .collect()
    });
    for handler in due {
        // SAFETY: the ComPtr keeps the handler alive for the call.
        unsafe { handler.onTimer() };
    }
}

/// The host side of `IRunLoop`, which an editor's `IPlugFrame` answers for.
pub(crate) struct RunLoop;

impl IRunLoopTrait for RunLoop {
    unsafe fn registerEventHandler(
        &self,
        handler: *mut IEventHandler,
        fd: FileDescriptor,
    ) -> tresult {
        // SAFETY: the editor passes a live handler or null, which is refused.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else {
            return kInvalidArgument;
        };
        let handler = handler.to_com_ptr();
        REGISTRY.with(|registry| registry.borrow_mut().handlers.push((handler, fd)));
        kResultOk
    }

    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        REGISTRY.with(|registry| {
            registry
                .borrow_mut()
                .handlers
                .retain(|(known, _)| known.as_ptr() != handler);
        });
        kResultOk
    }

    unsafe fn registerTimer(
        &self,
        handler: *mut ITimerHandler,
        milliseconds: TimerInterval,
    ) -> tresult {
        // SAFETY: as in `registerEventHandler`.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else {
            return kInvalidArgument;
        };
        let period = Duration::from_millis(milliseconds.max(1));
        REGISTRY.with(|registry| {
            registry.borrow_mut().timers.push(Timer {
                handler: handler.to_com_ptr(),
                period,
                due: Instant::now() + period,
            });
        });
        kResultOk
    }

    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        REGISTRY.with(|registry| {
            registry
                .borrow_mut()
                .timers
                .retain(|timer| timer.handler.as_ptr() != handler);
        });
        kResultOk
    }
}
