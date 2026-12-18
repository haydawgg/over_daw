//! The host's `clap.note-ports` extension, with the callbacks of [`HostNotePortsImpl`].
//! clack-extensions 0.2.0 hands plugins the address of a reference to its implementation of this
//! extension instead of the implementation, so a plugin that calls it calls whatever that address
//! holds; this one hands over the implementation itself.

use std::ffi::CStr;

use clack_extensions::note_ports::{HostNotePortsImpl, NotePortRescanFlags};
use clack_host::extensions::wrapper::HostWrapper;
use clack_host::extensions::{
    Extension, ExtensionImplementation, HostExtensionSide, RawExtension, RawExtensionImplementation,
};
use clap_sys::ext::note_ports::{CLAP_EXT_NOTE_PORTS, clap_host_note_ports};
use clap_sys::host::clap_host;

use super::host::Host;

/// Registers the host's note ports extension; never made from a plugin's.
#[derive(Clone, Copy)]
pub struct HostNotePorts;

// SAFETY: the identifier names the extension `IMPLEMENTATION` implements, on the host's side.
unsafe impl Extension for HostNotePorts {
    const IDENTIFIERS: &'static [&'static CStr] = &[CLAP_EXT_NOTE_PORTS];
    type ExtensionSide = HostExtensionSide;

    unsafe fn from_raw(_raw: RawExtension<Self::ExtensionSide>) -> Self {
        Self
    }
}

// SAFETY: the implementation is the `clap_host_note_ports` the identifier names, whose callbacks
// take the `clap_host` of a `Host`.
unsafe impl ExtensionImplementation<Host> for HostNotePorts {
    const IMPLEMENTATION: RawExtensionImplementation =
        RawExtensionImplementation::new(&clap_host_note_ports {
            supported_dialects: Some(supported_dialects),
            rescan: Some(rescan),
        });
}

/// # Safety
///
/// `host` is the `clap_host` of a [`Host`], which CLAP lets a plugin call on its main thread.
unsafe extern "C" fn supported_dialects(host: *const clap_host) -> u32 {
    // SAFETY: the caller's promise for `host`.
    unsafe {
        HostWrapper::<Host>::handle_main_thread(host, |main| Ok(main.supported_dialects().bits()))
    }
    .unwrap_or(0)
}

/// # Safety
///
/// As [`supported_dialects`].
unsafe extern "C" fn rescan(host: *const clap_host, flags: u32) {
    // SAFETY: the caller's promise for `host`.
    unsafe {
        HostWrapper::<Host>::handle_main_thread(host, |main| {
            main.rescan(NotePortRescanFlags::from_bits_truncate(flags));
            Ok(())
        });
    }
}
