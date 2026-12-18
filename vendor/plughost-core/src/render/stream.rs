use std::ops::Range;

use super::Delivery;
use crate::channel_views::ChannelViews;
use crate::{Events, Sample};

/// A bounded output stage. Only the unconfirmed silence hold is retained between blocks.
#[derive(Default)]
pub(super) struct Output<S> {
    quiet: Vec<Vec<S>>,
    ready: Vec<Vec<S>>,
    silence: Option<(f64, usize)>,
    quiet_frames: usize,
    pub emitted: usize,
    /// The ready channels as a delivery lends them.
    views: ChannelViews<S>,
}

impl<S: Sample> Output<S> {
    /// Starts a render with `channels` empty channels, keeping their storage.
    pub fn start(&mut self, channels: usize, silence: Option<(f64, usize)>) {
        for buffers in [&mut self.quiet, &mut self.ready] {
            buffers.resize_with(channels, Vec::new);
            buffers.iter_mut().for_each(Vec::clear);
        }
        self.views.reserve(channels);
        self.silence = silence;
        self.quiet_frames = 0;
        self.emitted = 0;
    }

    /// Returns the frame of `block` at which the silence hold elapsed, after which the render
    /// ends. `start` is the raw processing offset; frames before `skip` are dropped.
    pub fn accept(
        &mut self,
        block: &[Vec<S>],
        count: usize,
        start: usize,
        skip: usize,
        body: usize,
    ) -> Option<usize> {
        let first = skip.saturating_sub(start).min(count);
        let Some((threshold, hold)) = self.silence else {
            self.emit(block, first..count);
            return None;
        };
        // Output before the end of the body is never trimmed, so nothing is held yet.
        let tail = body.saturating_sub(start).clamp(first, count);
        self.emit(block, first..tail);
        // At least one quiet frame is held before the hold can elapse.
        let hold = hold.max(1);
        let quiet = |index: usize| {
            block
                .iter()
                .all(|channel| channel[index].to_f64().abs() <= threshold)
        };
        let mut index = tail;
        while index < count {
            let silent = quiet(index);
            let run = index
                + 1
                + (index + 1..count)
                    .take_while(|&i| quiet(i) == silent)
                    .count();
            if silent {
                let end = run.min(index.saturating_add(hold - self.quiet_frames));
                for (held, channel) in self.quiet.iter_mut().zip(block) {
                    held.extend_from_slice(&channel[index..end]);
                }
                self.quiet_frames += end - index;
                if self.quiet_frames >= hold {
                    return Some(end);
                }
            } else {
                self.emit(block, index..run);
            }
            index = run;
        }
        None
    }

    /// Emits held quiet frames followed by the non-empty `range` of loud frames.
    fn emit(&mut self, block: &[Vec<S>], range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        for ((ready, held), channel) in self.ready.iter_mut().zip(&mut self.quiet).zip(block) {
            ready.append(held);
            ready.extend_from_slice(&channel[range.clone()]);
        }
        self.emitted += self.quiet_frames + range.len();
        self.quiet_frames = 0;
    }

    /// Delivers the ready audio with `events` and `slot_events`, when any has something, and
    /// clears them.
    pub fn deliver(
        &mut self,
        events: &mut Events,
        slot_events: &mut [Events],
        consume: &mut impl FnMut(Delivery<'_, S>),
    ) {
        if self.ready.iter().any(|channel| !channel.is_empty())
            || !events.is_empty()
            || slot_events.iter().any(|events| !events.is_empty())
        {
            self.views
                .with_inputs(self.ready.iter().map(Vec::as_slice), |audio| {
                    consume(Delivery {
                        audio,
                        events,
                        slot_events,
                    });
                });
            for channel in &mut self.ready {
                channel.clear();
            }
            events.clear();
            slot_events.iter_mut().for_each(Events::clear);
        }
    }
}
