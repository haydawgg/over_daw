//! Parameter delivery between blocks on the thread assigned by CLAP.

use super::*;
use plughost_core::internal::ParameterEventBuffer;

impl Plugin {
    /// Delivers queued host edits and any changes the plugin asked to flush.
    pub(super) fn flush(&mut self) {
        let parameters = self.parameter_cache();
        if lock(&self.engine).processor.is_some() {
            self.flush_active();
        } else if let Some(params) = self.shared().extensions().params {
            let mut input = EventBuffer::new();
            take_edits(self.shared(), |id, value| {
                input.push(&ParamValueEvent::new(0, id, Pckn::match_all(), value));
            });
            let queue = self.shared().parameter_events.clone();
            if let Some(mut handle) = self.instance.inactive_plugin_handle() {
                deliver(
                    &queue,
                    &parameters,
                    &InputEvents::from_buffer(&input),
                    |input, output| params.flush(&mut handle, input, output),
                );
            }
        }
    }

    /// Timing queries use this through a shared borrow. Activation and parameter metadata are
    /// owned by the main thread; its latest cache is also the one used to queue host edits. The
    /// edits go through the prepared input events, which have room for them.
    pub(super) fn flush_active(&self) {
        let shared = self.shared();
        let Some(params) = shared.extensions().params else {
            return;
        };
        let engine = Arc::clone(&self.engine);
        let parameters = Arc::clone(&self.parameters);
        self.audio.run(|| {
            let mut engine = lock(&engine);
            let Engine {
                processor: Some(processor),
                prepared: Some(prepared),
                ..
            } = &mut *engine
            else {
                return;
            };
            let input = &mut prepared.input_events;
            input.clear();
            let mut edits = 0;
            let requested = take_edits(shared, |id, value| {
                edits += 1;
                input.parameter(0, id, value);
            });
            // Edits, or a flush the plugin asked for, wake a sleeping plugin, which may sound
            // different from the next block.
            let wakes = requested || edits > 0;
            deliver(
                &shared.parameter_events,
                &parameters,
                &InputEvents::from_buffer(input),
                |input, output| {
                    let _call = crate::float_mode::PluginCall::enter();
                    in_audio_context(|| {
                        params.flush_active(&mut processor.plugin_handle(), input, output)
                    });
                },
            );
            prepared.asleep &= !wakes;
        });
    }
}

/// Takes the queued host edits for a flush, which delivers each at its start, and returns
/// whether the plugin had asked for a flush.
fn take_edits(shared: &Shared, mut push: impl FnMut(ClapId, f64)) -> bool {
    let requested = shared.flush_requested.swap(false, Ordering::Relaxed);
    shared.take_pending(|id, value| {
        if let Some(id) = ClapId::from_raw(id) {
            push(id, value);
        }
    });
    requested
}

/// Flushes `input`, queueing the parameter events the plugin outputs.
fn deliver(
    queue: &ParameterEventBuffer,
    parameters: &ParameterCache,
    input: &InputEvents,
    flush: impl FnOnce(&InputEvents, &mut OutputEvents),
) {
    let mut output = events::ParameterOutput { parameters, queue };
    flush(input, &mut OutputEvents::from_buffer(&mut output));
}
