use super::*;
use plughost_core::{Diagnostic, DiagnosticBatch, DiagnosticSeverity, ParameterEventBatch};

impl Plugin {
    /// Takes the controller's notifications, after delivering the values the processing thread
    /// handed back and reading a changed parameter list again.
    pub(crate) fn take_parameter_events(&mut self) -> ParameterEventBatch {
        self.sync_controller();
        self.parameter_cache();
        let batch = self.handler.events.take();
        // The plugin changed its values itself; the processing side takes them again.
        if batch.resync_required || batch.events.contains(&ParameterEvent::ValuesChanged) {
            self.seed_held_values();
        }
        batch
    }

    /// Reports output events the plugin produced that have no MIDI 1.0 form, the MIDI system
    /// messages it was sent, which VST3 has no event for, and the live MIDI controllers its MIDI
    /// learn had no room for; none is delivered.
    pub(crate) fn take_diagnostics(&self) -> DiagnosticBatch {
        let warning = |message| {
            Diagnostic::new(
                DiagnosticSeverity::Warning,
                message,
                Some(self.info.id.clone()),
                None,
                None,
                false,
            )
        };
        let unconvertible = self.handler.take_unconvertible_output_events();
        let undelivered = self.handler.take_undelivered_system_messages();
        let unlearned = self
            .midi_learn
            .as_ref()
            .map_or(0, |learn| learn.queue.take_dropped());
        DiagnosticBatch::new(
            [
                (unconvertible > 0).then(|| {
                    warning(super::super::errors::unconvertible_output_events(
                        unconvertible,
                    ))
                }),
                (undelivered > 0).then(|| {
                    warning(super::super::errors::undelivered_system_messages(
                        undelivered,
                    ))
                }),
                (unlearned > 0)
                    .then(|| warning(super::super::errors::midi_learn_dropped(unlearned))),
            ]
            .into_iter()
            .flatten()
            .collect(),
            0,
        )
    }
}
