use super::MainThread;
use clack_extensions::preset_discovery::{HostPresetLoadImpl, preset_data::Location};
use plughost_core::DiagnosticSeverity;
use std::ffi::CStr;
use std::sync::atomic::Ordering;
impl HostPresetLoadImpl for MainThread<'_> {
    fn on_error(
        &self,
        _location: Location,
        _key: Option<&CStr>,
        os_error: i32,
        message: Option<&CStr>,
    ) {
        self.shared
            .preset_load_failed
            .store(true, Ordering::Relaxed);
        let message = message.map(CStr::to_string_lossy);
        self.shared.diagnostics.record(
            DiagnosticSeverity::Error,
            &super::super::errors::preset_load_failed(message.as_deref(), os_error),
            None,
            None,
        );
    }
    fn loaded(&self, _location: Location, _key: Option<&CStr>) {
        self.shared.diagnostics.record(
            DiagnosticSeverity::Info,
            super::super::errors::PRESET_LOADED,
            None,
            None,
        );
    }
}
