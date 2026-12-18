//! Offline render rules shared by every processing path: the output is aligned with the input by
//! removing the reported latency, and the tail after the input is rendered as well.

mod session;
mod stream;
mod timeline;
pub use session::{RenderSession, SessionState};
pub use timeline::{AutomationRamp, RenderSchedule, TransportChange};

use crate::channel_views::ChannelViews;
use crate::errors::RenderError;
use crate::event::{Events, NoteLedger, events_fit};
use crate::sample::Sample;

/// The tail length a processor reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Tail {
    /// Finite tail duration in frames.
    Samples(u32),
    /// Unbounded tail, still limited by `RenderOptions::max_tail_seconds`.
    Infinite,
}

/// Rule for determining how much post-input audio to deliver.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum TailPolicy {
    /// Render the tail length the processor reports when the render starts. An infinite tail
    /// renders up to the maximum. A tail the processor reports later does not change the plan.
    Reported,
    /// Render until the output has stayed at or below `threshold` (linear peak) for
    /// `hold_seconds`, then cut after the last sample above it. Both values must be finite and
    /// non-negative; zero is allowed, and a linear peak threshold may exceed one. Plugins often report a wrong
    /// tail, so this is the default. Only audio output counts, not output events, so a processor
    /// without audio outputs renders its reported tail, as under [`TailPolicy::Reported`].
    UntilSilence {
        /// Maximum absolute sample amplitude considered silent.
        threshold: f64,
        /// Continuous silence required before stopping, in seconds.
        hold_seconds: f64,
    },
}

/// Offline tail policy and duration limit.
///
/// The default detects one second of silence below a linear peak of `1.585e-5`
/// (approximately −96 dBFS), with at most 30 seconds of tail.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct RenderOptions {
    /// How to determine the delivered tail length.
    pub tail: TailPolicy,
    /// Upper bound on the rendered tail, whatever the policy. Must be finite and non-negative.
    pub max_tail_seconds: f64,
    /// Whether [`render`] and [`render_stream`] turn the processor's MPE on
    /// ([`Process::set_mpe`]) or off before processing. Off by default. A [`RenderSession`]
    /// leaves MPE as the processor has it.
    pub mpe: bool,
}

impl Default for RenderOptions {
    fn default() -> RenderOptions {
        RenderOptions {
            tail: TailPolicy::UntilSilence {
                threshold: crate::sample::SILENCE,
                hold_seconds: 1.0,
            },
            max_tail_seconds: 30.0,
            mpe: false,
        }
    }
}

impl RenderOptions {
    /// Constructs explicit tail options, validated when rendering starts.
    #[must_use]
    pub const fn new(tail: TailPolicy, max_tail_seconds: f64) -> RenderOptions {
        RenderOptions {
            tail,
            max_tail_seconds,
            mpe: false,
        }
    }

    /// The same options with MPE on or off ([`RenderOptions::mpe`]).
    #[must_use]
    pub const fn with_mpe(mut self, mpe: bool) -> RenderOptions {
        self.mpe = mpe;
        self
    }

    fn validate(&self) -> Result<(), RenderError> {
        if !self.max_tail_seconds.is_finite() || self.max_tail_seconds < 0.0 {
            return Err(RenderError::TailDuration);
        }
        if let TailPolicy::UntilSilence {
            threshold,
            hold_seconds,
        } = self.tail
        {
            if !threshold.is_finite() || threshold < 0.0 {
                return Err(RenderError::SilenceThreshold);
            }
            if !hold_seconds.is_finite() || hold_seconds < 0.0 {
                return Err(RenderError::SilenceHold);
            }
        }
        Ok(())
    }
}

/// A prepared processor the render rules can drive.
pub trait Process<S: Sample> {
    /// Processor error that can also represent the render scheduler’s input and timing errors.
    type Error: From<RenderError>;

    /// Prepared sample rate in samples per second.
    fn sample_rate(&self) -> f64;
    /// Prepared maximum frames per processing call.
    fn max_block_size(&self) -> usize;
    /// Number of input channels required in planar buffer order.
    fn input_channels(&self) -> usize;
    /// Number of output channels produced in planar buffer order.
    fn output_channels(&self) -> usize;
    /// The latency the processor's output has. It must not change while a render runs, so that
    /// one alignment holds; plughost's processors keep the latency they were prepared or last
    /// reset with.
    ///
    /// # Errors
    ///
    /// The processor's error when it cannot tell.
    fn latency(&self) -> Result<u32, Self::Error>;
    /// Current native tail duration at render start.
    ///
    /// # Errors
    ///
    /// The processor's error when it cannot tell.
    fn tail(&self) -> Result<Tail, Self::Error>;
    /// Called once as a render starts, before validating input or reading the latency and tail.
    /// Refuse here if the processor is not prepared. A processor whose
    /// latency changed without the change being applied yet refuses here with
    /// [`RenderError::LatencyNotApplied`], since the whole render would keep the old alignment.
    ///
    /// # Errors
    ///
    /// The processor's error when it cannot render now, as when it is not prepared, and
    /// [`RenderError::LatencyNotApplied`] for a latency change not applied yet.
    fn begin_render(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    /// Turns MPE on or off for the blocks after it. With it on, the processor takes the MIDI 1.0
    /// MPE its input events carry as per-note expression where its plugins have it: for a VST3
    /// plugin with note expressions, the notes on an MPE zone's member channels as notes with IDs
    /// and their channels' pitch bend, CC74 and channel pressure as the note expressions the
    /// plugin maps them to, for a CLAP port that takes MIDI with MPE, the notes that came as
    /// MIDI as MIDI with the rest, and for a CLAP port that takes CLAP notes without MIDI with
    /// MPE, those notes with IDs and their bend, CC74 and pressure as tuning, brightness and
    /// pressure expressions. Turning it on or off starts from the state before any MPE
    /// message: the lower zone of channels 2 to 16, until an MPE configuration message sets the
    /// zones, which a plugin prepared again keeps. Setting it as it is changes nothing. The
    /// default ignores it.
    ///
    /// # Errors
    ///
    /// The processor's error when it cannot pass the setting on.
    fn set_mpe(&mut self, enabled: bool) -> Result<(), Self::Error> {
        let _ = enabled;
        Ok(())
    }
    /// Validate all scheduled targets before the render advances DSP state. Implementors with
    /// automation must check slot/parameter identity, write access and automatable metadata.
    ///
    /// # Errors
    ///
    /// Fails with [`RenderError::Input`] for automation the processor does not take; the default
    /// rejects any.
    fn validate_automation(
        &mut self,
        automation: &[crate::AutomationEvent],
    ) -> Result<(), Self::Error> {
        if automation.is_empty() {
            Ok(())
        } else {
            Err(RenderError::Input(crate::InputError::Automation).into())
        }
    }
    /// Validate the event destinations for the entire render before DSP state advances.
    /// Processors with configured input ports must override this to reject unavailable ports.
    /// Offsets, ordering and event values are already checked by the renderer. The default
    /// imposes no port restrictions, preserving processors that do not expose port metadata.
    ///
    /// # Errors
    ///
    /// The processor's error for an event on a port it does not have; the default rejects none.
    fn validate_events(&mut self, _events: &Events) -> Result<(), Self::Error> {
        Ok(())
    }
    /// Processes one block. Every input and output slice has the same length, at most
    /// `max_block_size`; automation and MIDI are in offset order, inside the block. Points hold
    /// their values from their offsets, including equal-offset input order. Native adapters own
    /// any subdivision needed to avoid implicit interpolation between point edits. `produced`
    /// holds one block's events ([`Events::for_block`]) and is replaced with the block's output
    /// events in offset order, with block offsets, beside the output audio of the block: a
    /// render takes the latency off them as off the audio.
    ///
    /// # Errors
    ///
    /// The processor's error when it cannot process the block.
    fn process(
        &mut self,
        context: &crate::BlockContext,
        input: &[&[S]],
        output: &mut [&mut [S]],
        automation: &[crate::AutomationEvent],
        events: &Events,
        produced: &mut Events,
    ) -> Result<(), Self::Error>;
    /// The output events of the processor's chosen slots in the block [`Process::process`] last
    /// processed, one [`Events`] per slot in a number fixed while the processor stays prepared,
    /// with block offsets like `produced`: for a chain, the slots in
    /// [`RoutedChainConfig::event_output_slots`](crate::RoutedChainConfig::event_output_slots).
    /// The default has none.
    fn slot_events(&self) -> &[Events] {
        &[]
    }
}

/// What a stream delivers at once: aligned output audio, and the output events processed since
/// the previous delivery. Event offsets are aligned as the audio is: they count from the frame of
/// the output where the call's input starts, the latency taken off, and from the start of the
/// output while the latency is being trimmed; an event the latency would put before the start of
/// the output is at its first frame, counted in [`RenderProgress::early_events`].
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Delivery<'a, S> {
    /// One slice per output channel, all of one length, which may be zero.
    pub audio: &'a [&'a [S]],
    /// Output events, aligned with the audio.
    pub events: &'a Events,
    /// Each of the processor's chosen slots' output events ([`Process::slot_events`]) processed
    /// since the previous delivery, timed like `events`.
    pub slot_events: &'a [Events],
}

/// Owned output of a completed render, with audio aligned by removing native latency.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Rendered<S> {
    /// Output channels aligned with the input: `frames + tail` samples each.
    pub channels: Vec<Vec<S>>,
    /// Output events in offset order, aligned with `channels` as the audio is: the latency is
    /// taken off their offsets, and an event it would put before the start is at offset 0
    /// (counted in `early_events`). They include events processed during the tail.
    pub events: Events,
    /// Each of the processor's chosen slots' output events ([`Process::slot_events`]), timed
    /// like `events`.
    pub slot_events: Vec<Events>,
    /// The latency that was removed, in samples.
    pub latency: u32,
    /// Samples rendered after the end of the input.
    pub tail: usize,
    /// Why the render ended: [`RenderStatus::Complete`], or [`RenderStatus::TailLimit`] when a
    /// [`TailPolicy::UntilSilence`] tail reached the maximum before the output fell silent.
    pub status: RenderStatus,
    /// Output events, and events of the chosen slots ([`Process::slot_events`]), that the
    /// latency put before the start of the output, which are at its first frame instead.
    pub early_events: usize,
}

/// Renders `frames` samples of `input` (one slice per input channel, none for an instrument)
/// through the processor, with `events` placed by offset from the start of the input, in offset
/// order and before `frames`.
///
/// [`Process::begin_render`] runs first. The latency is read before rendering and after every
/// block; a change is an error because the alignment would no longer hold. [`TailPolicy::Reported`] plans the tail length from the tail
/// reported when the render starts; [`TailPolicy::UntilSilence`] ignores the reported tail,
/// unless the processor has no audio outputs. At the end, a release goes out for each note and
/// sustain or sostenuto pedal the output events, or a chosen slot's, still hold: a note off for
/// each time a key was pressed, without a note ID. The releases fall on the last frame of the
/// delivered output, or at the first frame of a call that delivers none, and not before the
/// output events already delivered.
/// Options, processor timing, sample conversion and buffer lengths are validated before calling
/// `process`. Durations round to the nearest sample. Invalid or unrepresentable values are errors,
/// not clamped limits. Representable lengths do not guarantee enough memory is available. A NaN
/// or infinite output sample fails the render ([`RenderError::NonFiniteOutput`]).
///
/// # Errors
///
/// Fails with [`RenderError::Input`] for input, events or automation the render rules or the
/// processor reject, [`RenderError::TailDuration`], [`RenderError::SilenceThreshold`],
/// [`RenderError::SilenceHold`] or [`RenderError::LengthOverflow`] for options that are not
/// valid, [`RenderError::LatencyChanged`] when the latency changes,
/// [`RenderError::NonFiniteOutput`] for a NaN or infinite output sample, and the processor's
/// own errors.
pub fn render<S: Sample, P: Process<S>>(
    processor: &mut P,
    input: &[&[S]],
    frames: usize,
    events: &Events,
    options: &RenderOptions,
) -> Result<Rendered<S>, P::Error> {
    render_with_schedule(
        processor,
        input,
        frames,
        events,
        options,
        &RenderSchedule::default(),
    )
}

/// Renders a caller-defined timeline in bounded blocks, splitting at transport changes and the
/// combined event budget. Ramps expand into exact sample points within each block. Native
/// adapters preserve point semantics, subdividing internally when required by their format.
/// Seeks change the transport only; call reset explicitly to discard DSP history.
///
/// # Errors
///
/// As [`render`], and [`RenderError::Input`] for a schedule that is not valid.
pub fn render_with_schedule<S: Sample, P: Process<S>>(
    processor: &mut P,
    input: &[&[S]],
    frames: usize,
    events: &Events,
    options: &RenderOptions,
    schedule: &RenderSchedule<'_>,
) -> Result<Rendered<S>, P::Error> {
    let mut channels = vec![Vec::new(); processor.output_channels()];
    let mut produced = Events::new();
    let mut slot_produced: Vec<Events> = processor
        .slot_events()
        .iter()
        .map(|_| Events::new())
        .collect();
    let result = render_stream(
        processor,
        RenderInput {
            audio: input,
            frames,
            events,
            schedule: *schedule,
        },
        options,
        |delivery| {
            for (channel, samples) in channels.iter_mut().zip(delivery.audio) {
                channel.extend_from_slice(samples);
            }
            produced.extend_from(delivery.events);
            slot_produced.resize_with(delivery.slot_events.len(), Events::new);
            for (all, events) in slot_produced.iter_mut().zip(delivery.slot_events) {
                all.extend_from(events);
            }
        },
        || false,
    )?;
    Ok(Rendered {
        channels,
        events: produced,
        slot_events: slot_produced,
        latency: result.latency,
        tail: result.tail,
        status: result.status,
        early_events: result.early_events,
    })
}

/// Borrowed planar audio, events, and automation for a render or session segment.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct RenderInput<'a, S> {
    /// Planar input channels, each containing exactly `frames` samples.
    pub audio: &'a [&'a [S]],
    /// Input duration in frames; explicit even when the processor has no input channels.
    pub frames: usize,
    /// Input events in nondecreasing offset order, strictly before `frames`.
    pub events: &'a Events,
    /// Transport and automation offsets relative to this input segment.
    pub schedule: RenderSchedule<'a>,
}

impl<'a, S> RenderInput<'a, S> {
    /// `frames` of `audio` with `events`, without a schedule; see [`Self::with_schedule`].
    #[must_use]
    pub fn new(audio: &'a [&'a [S]], frames: usize, events: &'a Events) -> RenderInput<'a, S> {
        RenderInput {
            audio,
            frames,
            events,
            schedule: RenderSchedule::default(),
        }
    }

    /// Adds transport changes and automation.
    #[must_use]
    pub fn with_schedule(mut self, schedule: RenderSchedule<'a>) -> RenderInput<'a, S> {
        self.schedule = schedule;
        self
    }
}

/// Whether rendering completed, stopped at a caller cancellation boundary, or ended a tail at its
/// maximum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RenderStatus {
    /// All planned audio and tail have been processed.
    Complete,
    /// The caller cancelled before the next processing block.
    Cancelled,
    /// All planned audio has been processed, but a [`TailPolicy::UntilSilence`] tail reached
    /// [`RenderOptions::max_tail_seconds`] before the output stayed silent for the hold: also
    /// when the maximum is shorter than the hold, however quiet the output was.
    TailLimit,
}

/// Output-only report of work completed and audio delivered by a streaming render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RenderProgress {
    /// Completion, cancellation, or a tail ended at its maximum.
    pub status: RenderStatus,
    /// Native frames processed, including latency and tail. Cancellation never interrupts a call.
    pub processed_frames: usize,
    /// Aligned audio frames delivered to the consumer.
    pub output_frames: usize,
    /// Native latency removed from audio, in frames.
    pub latency: u32,
    /// Delivered frames after the input, excluding trimmed silence.
    pub tail: usize,
    /// Output events, and events of the chosen slots ([`Process::slot_events`]), that the
    /// latency put before the start of the output, which were delivered at its first frame
    /// instead.
    pub early_events: usize,
}

/// Delivers aligned output without retaining the whole result. Memory is bounded by the prepared
/// block size plus the configured silence hold. Cancellation is checked before each submitted block;
/// delivered samples remain valid. The last delivery ends the notes and pedals the output events
/// still hold, as [`render`] does, after a cancellation too. DSP state has advanced by
/// `processed_frames`. Reset before a new independent render. This function does not reset the
/// caller's processor implicitly.
///
/// The prepared `max_block_size` is also the submission limit. Larger offline blocks can reduce
/// helper round trips, but increase scratch storage and the amount of processing before the next
/// cancellation check. Transport changes and the event budget may shorten a block. No subsequent
/// block is submitted ahead of that check. Silence detection trims delivered output sample by
/// sample; DSP may already have advanced through the rest of the submitted block.
///
/// # Errors
///
/// Fails with [`RenderError::Input`] for input, events or automation the render rules or the
/// processor reject, [`RenderError::TailDuration`], [`RenderError::SilenceThreshold`],
/// [`RenderError::SilenceHold`] or [`RenderError::LengthOverflow`] for options that are not
/// valid, [`RenderError::LatencyChanged`] when the latency changes,
/// [`RenderError::NonFiniteOutput`] for a NaN or infinite output sample, and the processor's
/// own errors.
pub fn render_stream<S: Sample, P: Process<S>>(
    processor: &mut P,
    request: RenderInput<'_, S>,
    options: &RenderOptions,
    consume: impl FnMut(Delivery<'_, S>),
    cancelled: impl FnMut() -> bool,
) -> Result<RenderProgress, P::Error> {
    render_reusing(
        processor,
        request,
        options,
        Part::Whole,
        &mut Scratch::default(),
        consume,
        cancelled,
    )
}

/// Buffers a render reuses from block to block, and a session from segment to segment.
struct Scratch<S> {
    input: Vec<Vec<S>>,
    output: Vec<Vec<S>>,
    stage: stream::Output<S>,
    events: Events,
    automation: Vec<crate::AutomationEvent>,
    produced: Events,
    produced_since: Events,
    /// Each chosen slot's output events since the previous delivery.
    slot_since: Vec<Events>,
    targets: Vec<crate::AutomationEvent>,
    timeline: timeline::Storage,
    /// The block's input and output channels as the processor takes them.
    input_views: ChannelViews<S>,
    output_views: ChannelViews<S>,
    /// The notes and pedals the output events hold, and each chosen slot's, which the render's
    /// end releases.
    notes: NoteLedger,
    slot_notes: Vec<NoteLedger>,
}

impl<S: Sample> Default for Scratch<S> {
    fn default() -> Scratch<S> {
        Scratch {
            input: Vec::new(),
            output: Vec::new(),
            stage: stream::Output::default(),
            events: Events::for_block(),
            automation: Vec::new(),
            produced: Events::for_block(),
            produced_since: Events::new(),
            slot_since: Vec::new(),
            targets: Vec::new(),
            timeline: timeline::Storage::default(),
            input_views: ChannelViews::default(),
            output_views: ChannelViews::default(),
            notes: NoteLedger::new(),
            slot_notes: Vec::new(),
        }
    }
}

/// Sizes `buffers` to `channels` channels of `frames` samples, keeping their storage. The
/// render loop overwrites every frame it passes on, so earlier contents are not cleared.
fn size<S: Sample>(buffers: &mut Vec<Vec<S>>, channels: usize, frames: usize) {
    buffers.resize_with(channels, Vec::new);
    for buffer in buffers {
        buffer.resize(frames, S::default());
    }
}

/// What part of a render a call to [`render_reusing`] is.
#[derive(Clone, Copy)]
enum Part {
    /// All of it: the latency is dropped from its output.
    Whole,
    /// A segment of a session, which drops the first `skip` processed frames of output. The
    /// notes and pedals the output events hold at the end are released there in the `last`
    /// segment only.
    Segment { skip: usize, last: bool },
}

/// [`render_stream`] in `scratch`, of the `part` of a render, which releases the notes and
/// pedals the output events still hold at the end of the render.
fn render_reusing<S: Sample, P: Process<S>>(
    processor: &mut P,
    request: RenderInput<'_, S>,
    options: &RenderOptions,
    part: Part,
    scratch: &mut Scratch<S>,
    mut consume: impl FnMut(Delivery<'_, S>),
    mut cancelled: impl FnMut() -> bool,
) -> Result<RenderProgress, P::Error> {
    let RenderInput {
        audio: input,
        frames,
        events,
        schedule,
    } = request;
    let Scratch {
        input: input_block,
        output: output_block,
        stage: output,
        events: block_events,
        automation,
        produced,
        produced_since,
        slot_since,
        targets,
        timeline: storage,
        input_views,
        output_views,
        notes,
        slot_notes,
    } = scratch;
    processor.begin_render()?;
    let expected = processor.input_channels();
    if input.len() != expected || input.iter().any(|channel| channel.len() != frames) {
        return Err(RenderError::Input(crate::InputError::AudioBuffers).into());
    }
    if !events_fit(events, frames) {
        return Err(RenderError::Input(crate::InputError::Events).into());
    }

    processor.validate_events(events)?;
    let latency = processor.latency()?;
    let sample_rate = processor.sample_rate();
    let block = processor.max_block_size();
    crate::config::validate_processing(sample_rate, block).map_err(RenderError::Input)?;
    options.validate()?;
    let max_tail = seconds_to_samples(options.max_tail_seconds, sample_rate)?;
    if matches!(part, Part::Whole) {
        processor.set_mpe(options.mpe)?;
    }
    let body = frames
        .checked_add(latency as usize)
        .ok_or(RenderError::LengthOverflow)?;
    // Silence is only heard in audio: a processor without audio outputs renders its reported
    // tail.
    let audio = processor.output_channels() > 0;
    let reported = matches!(options.tail, TailPolicy::Reported) || !audio;
    let reported_tail = |tail: Tail| match tail {
        Tail::Samples(samples) => (samples as usize).min(max_tail),
        Tail::Infinite => max_tail,
    };
    let tail = if reported {
        reported_tail(processor.tail()?)
    } else {
        max_tail
    };
    let end = body.checked_add(tail).ok_or(RenderError::LengthOverflow)?;
    std::alloc::Layout::array::<S>(end).map_err(|_| RenderError::LengthOverflow)?;
    schedule
        .validate(frames, end, sample_rate)
        .map_err(RenderError::Input)?;
    let mut timeline = timeline::Timeline::new(schedule, storage);
    timeline
        .validate_capacity(events)
        .map_err(RenderError::Input)?;
    targets.clear();
    targets.extend(
        schedule
            .automation
            .iter()
            .copied()
            .chain(schedule.ramps.iter().map(|ramp| crate::AutomationEvent {
                slot: ramp.slot,
                change: crate::ParameterChange {
                    id: ramp.id,
                    offset: ramp.start,
                    value: ramp.from,
                },
            })),
    );
    processor.validate_automation(targets)?;
    let silence = match options.tail {
        TailPolicy::UntilSilence {
            threshold,
            hold_seconds,
        } if audio => Some((threshold, seconds_to_samples(hold_seconds, sample_rate)?)),
        _ => None,
    };

    let (skip, last) = match part {
        Part::Whole => (latency as usize, true),
        Part::Segment { skip, last } => (skip, last),
    };
    size(input_block, input.len(), block);
    size(output_block, processor.output_channels(), block);
    input_views.reserve(input_block.len());
    output_views.reserve(output_block.len());
    output.start(output_block.len(), silence);
    let mut status = RenderStatus::Complete;
    // Whether the silence hold ended the tail.
    let mut silent = false;
    let mut position = 0;
    // The first input event not yet submitted.
    let mut pending = 0;
    block_events.clear();
    automation.clear();
    produced.clear();
    produced_since.clear();
    slot_since.resize_with(processor.slot_events().len(), Events::new);
    slot_notes.resize_with(slot_since.len(), NoteLedger::new);
    // The latest offset delivered, which releases at the end do not go before.
    let mut latest = 0;
    let mut early = 0;
    slot_since.iter_mut().for_each(Events::clear);
    automation.reserve(crate::MAX_BLOCK_EVENTS);

    while position < end {
        if cancelled() {
            status = RenderStatus::Cancelled;
            break;
        }
        let boundary = schedule.next_transport(position).unwrap_or(end).min(end);
        let limit = position + block.min(boundary - position);
        let block_end = timeline.fill_block(position, limit, events, pending, automation);
        let count = block_end - position;
        let start = position.min(frames);
        let available = count.min(frames - start);
        for (buffer, source) in input_block.iter_mut().zip(input) {
            buffer[..available].copy_from_slice(&source[start..start + available]);
            buffer[available..count].fill(S::default());
        }
        for buffer in output_block.iter_mut() {
            buffer[..count].fill(S::default());
        }
        let due = events.partition_point(|offset| offset < position + count);
        block_events.clear();
        for event in events.iter().skip(pending).take(due - pending) {
            // The timeline fitted the block's events to one block's budget.
            block_events
                .push(event.at(event.offset - position))
                .map_err(RenderError::Input)?;
        }
        pending = due;
        let context = crate::BlockContext {
            frames: count,
            transport: schedule
                .transport_at(position, sample_rate)
                .map_err(RenderError::Input)?,
        };
        input_views.with_inputs(input_block.iter().map(|b| &b[..count]), |inputs| {
            output_views.with_outputs(
                output_block.iter_mut().map(|b| &mut b[..count]),
                |outputs| {
                    processor.process(
                        &context,
                        inputs,
                        outputs,
                        automation,
                        block_events,
                        produced,
                    )
                },
            )
        })?;
        // Output events stand where the output audio does: the latency still to be trimmed
        // comes off their offsets, and those it would put before the output's start go there.
        let mut align = |offset: usize| {
            let offset = offset + position;
            if offset < skip {
                early += 1;
            }
            let offset = offset.saturating_sub(skip);
            latest = latest.max(offset);
            offset
        };
        for event in produced.iter() {
            let event = event.at(align(event.offset));
            produced_since.push(event).map_err(RenderError::Input)?;
            notes.record(&event);
        }
        for ((since, events), notes) in slot_since
            .iter_mut()
            .zip(processor.slot_events())
            .zip(slot_notes.iter_mut())
        {
            for event in events {
                let event = event.at(align(event.offset));
                since.push(event).map_err(RenderError::Input)?;
                notes.record(&event);
            }
        }
        let now = processor.latency()?;
        if now != latency {
            return Err(RenderError::LatencyChanged {
                before: latency,
                after: now,
            }
            .into());
        }
        let silenced = output.accept(output_block, count, position, skip, body);
        // Frames before `skip` are latency, and those after the silence hold are never output.
        let first = skip.saturating_sub(position).min(count);
        let last = silenced.unwrap_or(count);
        if let Some(frame) = crate::sample::level(output_block, first..last).non_finite {
            return Err(RenderError::NonFiniteOutput {
                frame: position + frame - skip,
            }
            .into());
        }
        position += count;
        output.deliver(produced_since, slot_since, &mut consume);
        if silenced.is_some() {
            silent = true;
            break;
        }
    }
    if last {
        // The last frame of the delivered audio, which the trimmed silence hold does not reach,
        // and never before the events delivered.
        let end = output.emitted.saturating_sub(1).max(latest);
        release(notes, end, produced_since)?;
        for (notes, since) in slot_notes.iter_mut().zip(slot_since.iter_mut()) {
            release(notes, end, since)?;
        }
    }
    output.deliver(produced_since, slot_since, &mut consume);
    if status == RenderStatus::Complete && silence.is_some() && !silent {
        status = RenderStatus::TailLimit;
    }
    Ok(RenderProgress {
        status,
        processed_frames: position,
        output_frames: output.emitted,
        latency,
        // The input ends `body - skip` frames into the delivered output.
        tail: output.emitted.saturating_sub(body.saturating_sub(skip)),
        early_events: early,
    })
}

/// Appends to `events`, at `offset`, a release of each note and pedal `notes` holds, and forgets
/// them.
fn release(notes: &mut NoteLedger, offset: usize, events: &mut Events) -> Result<(), RenderError> {
    if notes.is_empty() {
        return Ok(());
    }
    let mut releases = Events::with_room(notes.owed(), 0);
    notes.releases(offset, &mut releases);
    notes.clear();
    for event in &releases {
        events.push(event).map_err(RenderError::Input)?;
    }
    Ok(())
}

fn seconds_to_samples(seconds: f64, sample_rate: f64) -> Result<usize, RenderError> {
    let samples = (seconds * sample_rate).round();
    // The exclusive upper bound is exactly representable as f64, unlike usize::MAX on 64-bit.
    let upper_bound = (usize::MAX as u128 + 1) as f64;
    if !samples.is_finite() || samples >= upper_bound {
        return Err(RenderError::LengthOverflow);
    }
    Ok(samples as usize)
}

#[cfg(test)]
mod tests;
