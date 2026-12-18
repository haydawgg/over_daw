use super::*;
use std::ptr;

impl SharedAudio {
    /// The start of `frames` samples of one channel in a PCM slot, checked against the mapping.
    fn channel<T: crate::Sample>(&self, slot: usize, channel: usize, frames: usize) -> *mut T {
        let stride = self.descriptor.config.max_frames * size_of::<T>();
        let offset = slot + channel * stride;
        assert!(
            frames <= self.descriptor.config.max_frames && offset + stride <= self.layout.bytes
        );
        // In bounds by the assertion above. Slots start 8-byte aligned in the page-aligned
        // mapping and the stride is a whole number of samples, so the pointer is aligned for T.
        self.memory.as_ptr().wrapping_add(offset).cast()
    }

    fn write_pcm<T: crate::Sample>(&self, slot: usize, channels: &[&[T]]) {
        for (index, source) in channels.iter().enumerate() {
            let destination = self.channel::<T>(slot, index, source.len());
            // SAFETY: `channel` checked the range. The protocol gives one side a slot at a time:
            // the writer owns it until the socket message that hands it over, and the reader only
            // accesses it after receiving that message, so plain copies never race. No Rust
            // references point into the mapping, and every bit pattern is a valid float.
            unsafe { ptr::copy_nonoverlapping(source.as_ptr(), destination, source.len()) };
        }
    }

    fn read_pcm<T: crate::Sample>(
        &self,
        slot: usize,
        count: usize,
        frames: usize,
        scratch: &mut [Vec<T>],
    ) -> io::Result<()> {
        if self.descriptor.config.sample_format != T::FORMAT
            || scratch.len() != count
            || scratch.iter().any(|channel| channel.capacity() < frames)
        {
            return Err(invalid(BLOCK));
        }
        for (index, destination) in scratch.iter_mut().enumerate() {
            let source = self.channel::<T>(slot, index, frames);
            // SAFETY: as in `write_pcm`; the capacity check above covers `frames` elements, all
            // of which are initialized by the copy before the length is set.
            unsafe {
                ptr::copy_nonoverlapping(source.cast_const(), destination.as_mut_ptr(), frames);
                destination.set_len(frames);
            }
        }
        Ok(())
    }

    fn check_source<T: crate::Sample>(
        &self,
        channels: &[&[T]],
        count: usize,
        frames: usize,
    ) -> io::Result<()> {
        if self.descriptor.config.sample_format != T::FORMAT
            || frames > self.descriptor.config.max_frames
            || channels.len() != count
            || channels.iter().any(|channel| channel.len() != frames)
        {
            return Err(invalid(BLOCK));
        }
        Ok(())
    }

    /// Writes one input slot. The connection must finish or reject the previous request
    /// before reusing this slot, and sends the returned submission to the peer.
    pub fn write_input<T: crate::Sample>(
        &mut self,
        sequence: u64,
        frames: usize,
        input: &[&[T]],
        automation: &[AutomationEvent],
        events: &Events,
    ) -> io::Result<Submission> {
        self.check_source(input, self.descriptor.config.input_channels, frames)?;
        if crate::event::validate_event_budget(automation.len(), events).is_err() {
            return Err(invalid(BLOCK));
        }
        self.write_pcm(self.layout.input, input);
        self.write_automation(automation);
        self.write_events(self.layout.input_events, events);
        Ok(Submission {
            generation: self.descriptor.generation,
            sequence,
            frames,
            automation: automation.len(),
            events: events.len(),
        })
    }

    /// Copies a received input into preallocated local storage. Events are decoded, not
    /// validated. Scratch may be modified on error and must not be passed to DSP unless
    /// this succeeds.
    pub fn read_input<T: crate::Sample>(
        &mut self,
        submission: Submission,
        scratch: &mut [Vec<T>],
        automation: &mut Vec<AutomationEvent>,
        events: &mut Events,
    ) -> io::Result<()> {
        self.check_submission(submission)?;
        self.read_pcm(
            self.layout.input,
            self.descriptor.config.input_channels,
            submission.frames,
            scratch,
        )?;
        self.read_automation(submission.automation, automation)?;
        self.read_events(self.layout.input_events, submission.events, events, None)
    }

    /// Writes the complete output and output events for a received submission before
    /// the peer is answered; the answer carries the event count.
    pub fn write_output<T: crate::Sample>(
        &mut self,
        submission: Submission,
        output: &[&[T]],
        events: &Events,
    ) -> io::Result<()> {
        self.check_submission(submission)?;
        self.check_source(
            output,
            self.descriptor.config.output_channels,
            submission.frames,
        )?;
        if crate::event::validate_event_budget(0, events).is_err() {
            return Err(invalid(BLOCK));
        }
        self.write_pcm(self.layout.output, output);
        self.write_events(self.layout.output_events, events);
        Ok(())
    }

    /// Writes the output events of slot output region `index` for a received submission, with
    /// their count, before the peer is answered.
    pub fn write_slot_events(
        &mut self,
        submission: Submission,
        index: usize,
        events: &Events,
    ) -> io::Result<()> {
        self.check_submission(submission)?;
        let (count, region) = self.layout.slot_events(self.descriptor.config, index)?;
        if crate::event::validate_event_budget(0, events).is_err() {
            return Err(invalid(BLOCK));
        }
        self.write_events(region, events);
        self.store(count, events.len() as u64);
        Ok(())
    }

    /// Copies the output events of slot output region `index` into `events`, whose capacity
    /// must hold them. They must be valid, ordered, within the block and on one of
    /// `event_ports` collected output ports. `events` is scratch and must be discarded on
    /// error.
    pub fn read_slot_events(
        &mut self,
        submission: Submission,
        index: usize,
        event_ports: usize,
        events: &mut Events,
    ) -> io::Result<()> {
        self.read_slot_event_list(submission, index, event_ports, events, None)
    }

    /// As [`SharedAudio::read_slot_events`], but leaves the events beyond the room `events` has
    /// reserved out instead of allocating for them, and returns how many it left out.
    pub(super) fn read_slot_events_within_capacity(
        &mut self,
        submission: Submission,
        index: usize,
        event_ports: usize,
        events: &mut Events,
    ) -> io::Result<usize> {
        let mut skipped = 0;
        self.read_slot_event_list(submission, index, event_ports, events, Some(&mut skipped))?;
        Ok(skipped)
    }

    fn read_slot_event_list(
        &mut self,
        submission: Submission,
        index: usize,
        event_ports: usize,
        events: &mut Events,
        skipped: Option<&mut usize>,
    ) -> io::Result<()> {
        self.check_submission(submission)?;
        let (count, region) = self.layout.slot_events(self.descriptor.config, index)?;
        let count = usize::try_from(self.load(count)).map_err(|_| invalid(EVENTS))?;
        self.check_events(region, submission, count, event_ports, events, skipped)
    }

    /// Copies a complete output into one buffer of `submission.frames` samples per output
    /// channel, and `event_count` output events into `events`, whose capacity must hold
    /// them. Events must be valid, ordered, within the block and on one of `event_ports`
    /// collected output ports. The audio buffers are unchanged on error; `events` is
    /// scratch and must be discarded on error.
    pub fn read_output<T: crate::Sample>(
        &mut self,
        submission: Submission,
        output: &mut [&mut [T]],
        event_count: usize,
        event_ports: usize,
        events: &mut Events,
    ) -> io::Result<()> {
        self.read_output_events(submission, output, event_count, event_ports, events, None)
    }

    /// As [`SharedAudio::read_output`], but leaves the events beyond the room `events` has
    /// reserved out instead of allocating for them, and returns how many it left out.
    pub(super) fn read_output_within_capacity<T: crate::Sample>(
        &mut self,
        submission: Submission,
        output: &mut [&mut [T]],
        event_count: usize,
        event_ports: usize,
        events: &mut Events,
    ) -> io::Result<usize> {
        let mut skipped = 0;
        self.read_output_events(
            submission,
            output,
            event_count,
            event_ports,
            events,
            Some(&mut skipped),
        )?;
        Ok(skipped)
    }

    /// Reads only the events of an output, leaving out those beyond the room `events` has
    /// reserved, and returns how many it left out.
    pub(super) fn read_output_events_within_capacity(
        &mut self,
        submission: Submission,
        event_count: usize,
        event_ports: usize,
        events: &mut Events,
    ) -> io::Result<usize> {
        let mut skipped = 0;
        self.read_output_event_list(
            submission,
            event_count,
            event_ports,
            events,
            Some(&mut skipped),
        )?;
        Ok(skipped)
    }

    fn read_output_event_list(
        &mut self,
        submission: Submission,
        event_count: usize,
        event_ports: usize,
        events: &mut Events,
        skipped: Option<&mut usize>,
    ) -> io::Result<()> {
        self.check_submission(submission)?;
        self.check_events(
            self.layout.output_events,
            submission,
            event_count,
            event_ports,
            events,
            skipped,
        )
    }

    /// Decodes `count` output events of `region` and checks that they fit the block and name
    /// one of `event_ports`.
    fn check_events(
        &mut self,
        region: EventRegion,
        submission: Submission,
        count: usize,
        event_ports: usize,
        events: &mut Events,
        skipped: Option<&mut usize>,
    ) -> io::Result<()> {
        self.read_events(region, count, events, skipped)?;
        if !crate::event::events_fit(events, submission.frames)
            || events.iter().any(|event| event.port >= event_ports)
        {
            return Err(invalid(EVENTS));
        }
        Ok(())
    }

    fn read_output_events<T: crate::Sample>(
        &mut self,
        submission: Submission,
        output: &mut [&mut [T]],
        event_count: usize,
        event_ports: usize,
        events: &mut Events,
        skipped: Option<&mut usize>,
    ) -> io::Result<()> {
        self.read_output_event_list(submission, event_count, event_ports, events, skipped)?;
        if self.descriptor.config.sample_format != T::FORMAT
            || output.len() != self.descriptor.config.output_channels
            || output
                .iter()
                .any(|channel| channel.len() != submission.frames)
        {
            return Err(invalid(BLOCK));
        }
        for (index, destination) in output.iter_mut().enumerate() {
            let source = self.channel::<T>(self.layout.output, index, destination.len());
            // SAFETY: as in `write_pcm`; `channel` checked the range of `destination.len()` samples.
            unsafe {
                ptr::copy_nonoverlapping(
                    source.cast_const(),
                    destination.as_mut_ptr(),
                    destination.len(),
                )
            };
        }
        Ok(())
    }
}
