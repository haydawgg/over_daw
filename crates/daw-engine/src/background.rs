//! Work that must give way to live audio.

/// Lowers the priority of the calling process, and of every thread and
/// process it starts afterwards, so that playback and recording in another
/// process come first. Call it before starting any thread: Linux lowers only
/// the calling thread and what it starts.
///
/// Windows gives a process its priority when it is created, so the parent
/// passes [`WINDOWS_PRIORITY`] there and this does nothing.
pub fn lower_priority() {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            safe fn nice(increment: std::ffi::c_int) -> std::ffi::c_int;
        }
        // Refusal is harmless: the work then runs at normal priority.
        let _ = nice(10);
    }
}

/// `BELOW_NORMAL_PRIORITY_CLASS`. Processes started by such a process get
/// the same class.
pub const WINDOWS_PRIORITY: u32 = 0x0000_4000;
