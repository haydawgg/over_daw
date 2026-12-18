//! The checks a block's caller input passes before it reaches a plugin.

use crate::event::{events_fit, validate_event_budget};
use crate::parameter::changes_fit;
use crate::{AutomationEvent, BlockContext, Events, InputError};

/// Checks a block's context and transport, its event budget, that every event's port is open,
/// and that the events lie in order within the block.
///
/// # Errors
///
/// The error of the context or transport, [`InputError::EventCapacity`] over the event
/// budget, [`InputError::EventPort`] for an event on a port that is not open, and
/// [`InputError::Events`] for events out of order or outside the block.
pub fn validate_block(
    context: &BlockContext,
    sample_rate: f64,
    changes: usize,
    events: &Events,
    port_open: impl Fn(usize) -> bool,
) -> Result<(), InputError> {
    context.validate()?;
    if let Some(transport) = context.transport {
        transport.validate_at_rate(sample_rate)?;
    }
    validate_event_budget(changes, events)?;
    if let Some(event) = events.iter().find(|event| !port_open(event.port)) {
        return Err(InputError::EventPort { port: event.port });
    }
    if !events_fit(events, context.frames) {
        return Err(InputError::Events);
    }
    Ok(())
}

/// Whether the buffers hold `channels` (inputs, outputs) of `frames` frames each, and `frames`
/// is within `max_block_size`.
pub fn buffers_fit<S>(
    input: &[&[S]],
    output: &[&mut [S]],
    channels: (usize, usize),
    frames: usize,
    max_block_size: usize,
) -> bool {
    input.len() == channels.0
        && output.len() == channels.1
        && frames <= max_block_size
        && input.iter().all(|channel| channel.len() == frames)
        && output.iter().all(|channel| channel.len() == frames)
}

/// Whether chain automation names existing slots and lies in offset order within the block.
pub fn automation_fits(automation: &[AutomationEvent], slots: usize, frames: usize) -> bool {
    automation
        .iter()
        .all(|event| event.slot < slots && changes_fit(&[event.change], frames))
        && automation
            .windows(2)
            .all(|pair| pair[0].change.offset <= pair[1].change.offset)
}
