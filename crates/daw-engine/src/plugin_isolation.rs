//! In-process test transport for plug-in isolation. Each fixed-size quantum
//! is captured, processed asynchronously, then played at a fixed sample
//! deadline. The audio client never waits for the host.
//!
//! The two SPSC rings transfer ownership of preallocated blocks: client
//! capture -> request ring -> host -> result ring -> client. The rings
//! publish their cursors with Release and observe the peer with Acquire.
//! Only the current owner can borrow a block's payload. Late results follow
//! the same ownership path and are recycled without being played. A panic
//! drops the host-owned block on the host thread, and the client never
//! claims a block that hasn't been returned. No shared payload references
//! or custom unsafe code are needed for this in-process implementation.

use clack_host::events::event_types::{TransportEvent, TransportFlags};
use clack_host::utils::{BeatTime, SecondsTime};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const MAX_EVENTS: usize = 64;
const RELEASE_RESERVE: usize = 16;
const BLOCKS: usize = 3;
const DELAY_QUANTA: u64 = 2;
pub const STALL_AFTER_MISSES: u32 = 3;

/// An event relative to the start of the supplied audio slice.
///
/// `a`/`b` are unsigned: pitch/velocity/CC numbers, a pitch bend encoded
/// as its `i32` bit pattern, or a full `u32` CLAP parameter ID for
/// `EVENT_PARAM`/`EVENT_PARAM_MOD` (IDs are `u32` in CLAP and must not be
/// clamped to `i32`). `value` is `f64` for the same reason: parameter
/// values/automation amounts keep their host-side precision end to end.
/// `note_id` carries the sequenced note identity for note on/off so the
/// child allocates and later matches the same voices as the parent.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IsolationEvent {
    pub sample_offset: u32,
    pub kind: u32,
    pub a: u32,
    pub b: u32,
    pub value: f64,
    pub note_id: Option<u64>,
    /// Explicit MIDI channel, or the child node's configured channel.
    pub channel: Option<u8>,
}

pub const EVENT_NOTE_ON: u32 = 1;
pub const EVENT_NOTE_OFF: u32 = 2;
/// Parameter value (a = parameter id, b = user edit sequence or zero for automation).
pub const EVENT_PARAM: u32 = 3;
pub const EVENT_PITCH_BEND: u32 = 4;
pub const EVENT_CHOKE: u32 = 5;
/// Release all voices across every supported note port and channel.
pub const EVENT_RESET: u32 = 6;
/// MIDI control change (`a` = CC number, `b` = value).
pub const EVENT_CC: u32 = 7;
/// Non-destructive parameter modulation (`a` = param id, `value` = amount).
pub const EVENT_PARAM_MOD: u32 = 8;
/// Lifecycle sync (`a` = bypassed 0/1): the child mirrors the parent's
/// bypass state so in-flight blocks and the resume after unbypassing
/// cannot resurrect stale notes/events.
pub const EVENT_BYPASS: u32 = 9;
/// MIDI channel pressure (`b` = value `0..=127`).
pub const EVENT_CHANNEL_PRESSURE: u32 = 10;
/// Polyphonic key pressure (`a` = pitch, `b` = value `0..=127`).
pub const EVENT_POLY_PRESSURE: u32 = 11;
/// MIDI Program Change (`a` = program 0..127).
pub const EVENT_PROGRAM_CHANGE: u32 = 12;

pub(crate) struct Events {
    items: [IsolationEvent; MAX_EVENTS],
    len: usize,
    ordinary: usize,
    reset_only: bool,
    synthetic_reset: bool,
}

impl Events {
    pub(crate) fn new() -> Self {
        Self {
            items: [IsolationEvent::default(); MAX_EVENTS],
            len: 0,
            ordinary: 0,
            reset_only: false,
            synthetic_reset: false,
        }
    }

    fn has_ordinary_room(&self) -> bool {
        self.len < MAX_EVENTS && self.ordinary < MAX_EVENTS - RELEASE_RESERVE
    }

    fn manual_edit(event: &IsolationEvent) -> bool {
        event.kind == EVENT_PARAM && event.b != 0
    }

    // Only scan on overload. Coalesce the same knob first, then prefer a
    // hand edit to pressure or automation. Do not steal notes or releases.
    fn edit_victim(&self, id: u32) -> Option<usize> {
        let items = self.as_slice();
        items
            .iter()
            .rposition(|e| e.kind == EVENT_PARAM && e.a == id)
            .or_else(|| {
                items.iter().rposition(|e| {
                    matches!(
                        e.kind,
                        EVENT_CHANNEL_PRESSURE | EVENT_POLY_PRESSURE | EVENT_PARAM_MOD
                    ) || (e.kind == EVENT_PARAM && e.b == 0)
                })
            })
    }

    /// Check before publishing an edit sequence. No other producer can
    /// modify the mirror between this check and the following push.
    pub(crate) fn accepts_param(&self, id: u32, manual: bool) -> bool {
        !self.reset_only && (self.has_ordinary_room() || manual && self.edit_victim(id).is_some())
    }

    /// Return the number of input events discarded by this insertion.
    pub(crate) fn push(&mut self, event: IsolationEvent) -> u64 {
        if self.reset_only {
            return 1;
        }
        let release = Self::is_release(&event);
        let mut discarded = 0;
        if self.len == MAX_EVENTS || (!release && !self.has_ordinary_room()) {
            let victim = if release {
                let items = self.as_slice();
                items
                    .iter()
                    .rposition(|e| !Self::is_release(e) && !Self::manual_edit(e))
                    .or_else(|| items.iter().position(Self::manual_edit))
            } else if Self::manual_edit(&event) {
                self.edit_victim(event.a)
            } else {
                return 1;
            };
            if let Some(index) = victim {
                self.items.copy_within(index + 1..self.len, index);
                self.len -= 1;
                self.ordinary -= 1;
                discarded = 1;
            } else if release {
                // Replace an unrepresentable release burst with a global reset.
                let discarded = self.user_count() + 1;
                self.set_reset();
                self.reset_only = true;
                return discarded;
            } else {
                return 1;
            }
        }
        let mut index = self.len;
        while index > 0 && self.items[index - 1].sample_offset > event.sample_offset {
            self.items[index] = self.items[index - 1];
            index -= 1;
        }
        self.items[index] = event;
        self.len += 1;
        self.ordinary += usize::from(!release);
        discarded
    }

    fn is_release(event: &IsolationEvent) -> bool {
        // Applied both in the node mirror and when several callbacks
        // share a transport quantum. A note-off cannot release a voice
        // whose earlier pedal-down reached the child but pedal-up did not.
        match event.kind {
            EVENT_NOTE_OFF | EVENT_CHOKE | EVENT_RESET => true,
            EVENT_CC => (event.a == 64 && event.b < 64) || matches!(event.a, 120 | 123),
            EVENT_PITCH_BEND => event.a == 0,
            _ => false,
        }
    }

    fn user_count(&self) -> u64 {
        (self.len - usize::from(self.synthetic_reset)) as u64
    }

    fn set_reset(&mut self) {
        self.clear();
        self.items[0] = IsolationEvent {
            kind: EVENT_RESET,
            ..IsolationEvent::default()
        };
        self.len = 1;
        self.synthetic_reset = true;
    }

    pub(crate) fn as_slice(&self) -> &[IsolationEvent] {
        &self.items[..self.len]
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.ordinary = 0;
        self.reset_only = false;
        self.synthetic_reset = false;
    }
}

type Stereo = [Box<[f32]>; 2];

fn stereo(frames: usize) -> Stereo {
    std::array::from_fn(|_| vec![0.0; frames].into_boxed_slice())
}

struct Block {
    transport: Option<TransportEvent>,
    sequence: u64,
    input: Stereo,
    sidechain: Stereo,
    sidechain_connected: bool,
    output: Stereo,
    events: Events,
}

impl Block {
    fn new(quantum: usize) -> Self {
        Self {
            transport: None,
            sequence: 0,
            input: stereo(quantum),
            sidechain: stereo(quantum),
            sidechain_connected: false,
            output: stereo(quantum),
            events: Events::new(),
        }
    }
}

struct Shared {
    stop: AtomicBool,
    alive: AtomicBool,
    host_blocks: AtomicU64,
}

struct HostExit<'a> {
    alive: &'a AtomicBool,
    // Disconnects after publishing 'alive = false', including on unwind.
    _finished: mpsc::Sender<()>,
}

impl Drop for HostExit<'_> {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
    }
}

/// The processing side of a prototype node. Runs on the host thread.
pub trait HostProcessor: Send + 'static {
    /// Position at the first sample of the assembled quantum.
    fn set_transport(&mut self, _transport: Option<TransportEvent>) {}

    /// Service control messages even while playback is stopped.
    fn idle(&mut self) {}

    fn process(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    );

    /// Called for quanta with a routed sidechain, including digital silence.
    /// Without a route the host calls `process` instead.
    #[allow(clippy::too_many_arguments)]
    fn process_sc(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        _sidechain_l: &[f32],
        _sidechain_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) {
        self.process(input_l, input_r, output_l, output_r, events);
    }
}

pub struct IsolatedClient {
    shared: Arc<Shared>,
    host: JoinHandle<()>,
    finished: mpsc::Receiver<()>,
    requests: Producer<Block>,
    results: Consumer<Block>,
    available: Vec<Block>,
    capture: Block,
    playback: Option<Block>,
    position: usize,
    sample_rate: u32,
    sequence: u64,
    quantum: usize,
    primed: bool,
    reset_pending: bool,
    consecutive_misses: u32,
    missed_outputs: u64,
    rejected_inputs: u64,
    dropped_events: u64,
    #[cfg(test)]
    progress: mpsc::Receiver<()>,
}

pub fn spawn_in_process_host<P: HostProcessor>(
    processor: P,
    sample_rate: u32,
    quantum: usize,
) -> std::io::Result<IsolatedClient> {
    let quantum = quantum.clamp(1, crate::MAX_BLOCK_FRAMES);
    let (requests, incoming) = RingBuffer::new(BLOCKS);
    let (outgoing, results) = RingBuffer::new(BLOCKS);
    let (finished_tx, finished) = mpsc::channel();
    #[cfg(test)]
    let (progress_tx, progress) = mpsc::sync_channel(1);
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        alive: AtomicBool::new(true),
        host_blocks: AtomicU64::new(0),
    });
    let host_shared = Arc::clone(&shared);
    let host = thread::Builder::new()
        .name("plugin-isolation-host".to_owned())
        .spawn(move || {
            let _exit = HostExit {
                alive: &host_shared.alive,
                _finished: finished_tx,
            };
            run_host(
                &host_shared,
                processor,
                incoming,
                outgoing,
                #[cfg(test)]
                progress_tx,
            );
        })?;
    let mut available = Vec::with_capacity(BLOCKS);
    available.extend((1..BLOCKS).map(|_| Block::new(quantum)));
    Ok(IsolatedClient {
        shared,
        host,
        finished,
        requests,
        results,
        available,
        capture: Block::new(quantum),
        playback: None,
        position: 0,
        sample_rate,
        sequence: 0,
        quantum,
        primed: false,
        reset_pending: false,
        consecutive_misses: 0,
        missed_outputs: 0,
        rejected_inputs: 0,
        dropped_events: 0,
        #[cfg(test)]
        progress,
    })
}

/// A single render slice can span several child blocks. Keep the
/// first sample's timestamp when a block instead spans several slices.
pub(crate) fn advance_transport(mut t: TransportEvent, frames: usize, rate: u32) -> TransportEvent {
    if frames == 0 || !t.flags.contains(TransportFlags::IS_PLAYING) {
        return t;
    }
    let delta = frames as f64 / f64::from(rate.max(1));
    t.song_pos_seconds = SecondsTime::from_float(t.song_pos_seconds.to_float() + delta);
    let beat = t.song_pos_beats.to_float() + delta * t.tempo / 60.;
    t.song_pos_beats = BeatTime::from_float(beat);
    let length =
        4. * f64::from(t.time_signature_numerator) / f64::from(t.time_signature_denominator.max(1));
    if length > 0. {
        let bars = ((beat - t.bar_start.to_float()) / length).floor().max(0.);
        t.bar_start = BeatTime::from_float(t.bar_start.to_float() + bars * length);
        t.bar_number = t.bar_number.saturating_add(bars as i32);
    }
    t
}

impl IsolatedClient {
    // A previous callback may already have filled the current quantum.
    pub(crate) fn accepts_param(&self, id: u32, manual: bool) -> bool {
        self.capture.events.accepts_param(id, manual)
    }

    pub(crate) fn worker(&self) -> thread::Thread {
        self.host.thread().clone()
    }

    /// Feeds contiguous audio samples, regardless of how the caller divides
    /// them into blocks. Returns true when every frame came from the host.
    /// A result must be ready at the first sample of its playback quantum.
    /// A missed quantum stays silent for its entire duration.
    ///
    /// Supply events in nondecreasing offset order (including ties), all
    /// within the audio slice. The queue keeps equal-offset events in order.
    pub fn process(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) -> bool {
        self.process_sc(input_l, input_r, None, output_l, output_r, events)
    }

    /// Like [`Self::process`], additionally carrying a stereo sidechain
    /// input (silence when `None`).
    pub fn process_sc(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) -> bool {
        self.process_with_transport(
            input_l, input_r, sidechain, output_l, output_r, events, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_with_transport(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
        transport: Option<&TransportEvent>,
    ) -> bool {
        let frames = input_l.len();
        assert_eq!(input_r.len(), frames);
        assert_eq!(output_l.len(), frames);
        assert_eq!(output_r.len(), frames);
        if let Some((sc_l, sc_r)) = sidechain {
            assert_eq!(sc_l.len(), frames);
            assert_eq!(sc_r.len(), frames);
        }

        let mut start = 0;
        let mut next_event = 0;
        let mut ready = true;
        while start < frames {
            if self.position == 0 {
                self.begin_quantum();
                self.capture.sidechain_connected = false;
                self.capture.transport =
                    transport.map(|t| advance_transport(*t, start, self.sample_rate));
            }
            let count = (frames - start).min(self.quantum - self.position);
            let end = start + count;
            let plane = self.position..self.position + count;
            self.capture.input[0][plane.clone()].copy_from_slice(&input_l[start..end]);
            self.capture.input[1][plane.clone()].copy_from_slice(&input_r[start..end]);
            match sidechain {
                Some((sc_l, sc_r)) => {
                    // The CLAP constant mask applies to the entire quantum.
                    // A routed span makes this port variable, even if silent.
                    self.capture.sidechain_connected = true;
                    self.capture.sidechain[0][plane.clone()].copy_from_slice(&sc_l[start..end]);
                    self.capture.sidechain[1][plane.clone()].copy_from_slice(&sc_r[start..end]);
                }
                None => {
                    self.capture.sidechain[0][plane.clone()].fill(0.0);
                    self.capture.sidechain[1][plane.clone()].fill(0.0);
                }
            }
            while let Some(event) = events.get(next_event).copied() {
                let offset = event.sample_offset as usize;
                if offset >= end {
                    break;
                }
                next_event += 1;
                if offset < start {
                    self.dropped_events += 1;
                    self.reset_pending = true;
                    continue;
                }
                self.dropped_events += self.capture.events.push(IsolationEvent {
                    sample_offset: (self.position + offset - start) as u32,
                    ..event
                });
            }
            if let Some(block) = &self.playback {
                output_l[start..end].copy_from_slice(&block.output[0][plane.clone()]);
                output_r[start..end].copy_from_slice(&block.output[1][plane]);
            } else {
                output_l[start..end].fill(0.0);
                output_r[start..end].fill(0.0);
                ready = false;
            }

            start = end;
            self.position += count;
            if self.position == self.quantum {
                self.submit_quantum();
            }
        }
        if next_event < events.len() {
            self.dropped_events += (events.len() - next_event) as u64;
            self.reset_pending = true;
        }
        ready
    }

    fn begin_quantum(&mut self) {
        if self.reset_pending {
            self.capture.events.set_reset();
            self.reset_pending = false;
        }
        if !self.primed {
            return;
        }
        let expected = self.sequence.wrapping_sub(DELAY_QUANTA);
        // FIFO preserves processing order. A result newer than the deadline
        // stays in the ring for its own playback quantum.
        while let Ok(block) = self.results.peek() {
            let distance = block.sequence.wrapping_sub(expected) as i64;
            if distance > 0 {
                break;
            }
            let block = self.results.pop().expect("peeked result");
            if distance == 0 {
                self.playback = Some(block);
                break;
            }
            self.available.push(block);
        }
        if self.playback.is_some() {
            self.consecutive_misses = 0;
        } else {
            self.missed_outputs += 1;
            self.consecutive_misses = self.consecutive_misses.saturating_add(1);
        }
    }

    fn submit_quantum(&mut self) {
        self.capture.sequence = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);
        self.primed |= self.sequence >= DELAY_QUANTA;
        self.position = 0;
        if let Some(block) = self.playback.take() {
            self.available.push(block);
        }
        if self.host_alive()
            && let Some(replacement) = self.available.pop()
        {
            let block = std::mem::replace(&mut self.capture, replacement);
            // There are only BLOCKS blocks in circulation, and capture
            // still owns one, so this ring cannot be full.
            self.requests.push(block).expect("request capacity");
            // The single park token survives a wake before the host parks.
            // The host drains all available requests before parking again.
            self.host.thread().unpark();
        } else {
            self.rejected_inputs += 1;
            self.dropped_events += self.capture.events.user_count();
            self.reset_pending = true;
        }
        self.capture.events.clear();
    }

    /// Additional latency for PDC in samples. Two quanta leave one full
    /// quantum of host scheduling time after capture, including when
    /// variable callback slices span quantum boundaries.
    #[must_use]
    pub fn latency_frames(&self) -> u32 {
        self.quantum as u32 * DELAY_QUANTA as u32
    }

    /// Actual output deadlines missed, excluding the initial priming.
    #[must_use]
    pub fn overruns(&self) -> u64 {
        self.missed_outputs
    }

    /// Input quanta that couldn't be submitted. Their output misses are
    /// counted separately, when they reach the playback deadline.
    #[must_use]
    pub fn rejected_inputs(&self) -> u64 {
        self.rejected_inputs
    }

    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    #[must_use]
    pub fn stalled(&self) -> bool {
        self.consecutive_misses >= STALL_AFTER_MISSES
    }

    #[must_use]
    pub fn host_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn host_blocks(&self) -> u64 {
        self.shared.host_blocks.load(Ordering::Acquire)
    }

    fn request_stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.host.thread().unpark();
    }

    /// Off the audio thread, request shutdown and wait up to the deadline.
    /// A stuck Rust thread cannot be killed safely and remains detached.
    #[must_use]
    pub fn stop_and_wait(self, timeout: Duration) -> bool {
        self.request_stop();
        self.wait_for_host_exit(timeout)
    }

    fn wait_for_host_exit(&self, timeout: Duration) -> bool {
        matches!(
            self.finished.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        )
    }
}

impl Drop for IsolatedClient {
    fn drop(&mut self) {
        self.request_stop();
    }
}

fn run_host<P: HostProcessor>(
    shared: &Shared,
    mut processor: P,
    mut requests: Consumer<Block>,
    mut results: Producer<Block>,
    #[cfg(test)] progress: mpsc::SyncSender<()>,
) {
    while !shared.stop.load(Ordering::Acquire) {
        let Ok(mut block) = requests.pop() else {
            processor.idle();
            thread::park();
            continue;
        };
        let [left, right] = &mut block.output;
        left.fill(0.0);
        right.fill(0.0);
        processor.set_transport(block.transport);
        if block.sidechain_connected {
            processor.process_sc(
                &block.input[0],
                &block.input[1],
                &block.sidechain[0],
                &block.sidechain[1],
                left,
                right,
                block.events.as_slice(),
            );
        } else {
            processor.process(
                &block.input[0],
                &block.input[1],
                left,
                right,
                block.events.as_slice(),
            );
        }
        results.push(block).expect("result capacity");
        shared.host_blocks.fetch_add(1, Ordering::Release);
        #[cfg(test)]
        let _ = progress.try_send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_plugins::{Chorus, Kernel};
    use std::time::Instant;

    const RATE: u32 = 48_000;
    const QUANTUM: usize = 256;
    const DEADLINE: Duration = Duration::from_secs(10);

    struct PassThrough;

    impl HostProcessor for PassThrough {
        fn process(
            &mut self,
            input_l: &[f32],
            input_r: &[f32],
            output_l: &mut [f32],
            output_r: &mut [f32],
            _: &[IsolationEvent],
        ) {
            output_l.copy_from_slice(input_l);
            output_r.copy_from_slice(input_r);
        }
    }

    struct ChorusHost {
        kernel: Chorus,
        params: Vec<f32>,
    }

    impl ChorusHost {
        fn new() -> Self {
            Self {
                kernel: Chorus::new(RATE as f32, QUANTUM),
                params: Chorus::INFO
                    .params
                    .iter()
                    .map(|param| param.default as f32)
                    .collect(),
            }
        }
    }

    impl HostProcessor for ChorusHost {
        fn process(
            &mut self,
            input_l: &[f32],
            input_r: &[f32],
            output_l: &mut [f32],
            output_r: &mut [f32],
            events: &[IsolationEvent],
        ) {
            PassThrough.process(input_l, input_r, output_l, output_r, events);
            self.kernel.render(&self.params, output_l, output_r);
        }
    }

    fn wait_for_host(client: &IsolatedClient, blocks: u64) {
        let end = Instant::now() + DEADLINE;
        while client.host_blocks() < blocks {
            client
                .progress
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .expect("host did not publish the expected output");
        }
    }

    fn process_quantum(client: &mut IsolatedClient, events: &[IsolationEvent]) -> [f32; QUANTUM] {
        let mut left = [1.0; QUANTUM];
        let mut right = [1.0; QUANTUM];
        assert_no_alloc::assert_no_alloc(|| {
            client.process(
                &[0.25; QUANTUM],
                &[0.5; QUANTUM],
                &mut left,
                &mut right,
                events,
            )
        });
        left
    }

    #[test]
    fn pipelined_transport_is_bit_identical_at_fixed_latency_with_variable_blocks() {
        let mut client = spawn_in_process_host(ChorusHost::new(), RATE, QUANTUM).unwrap();
        let latency = client.latency_frames() as usize;
        assert_eq!(latency, 2 * QUANTUM);
        let mut seed = 0x1234_5678_u32;
        let input: Vec<f32> = (0..QUANTUM * 32)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 * 0.5 - 0.25
            })
            .collect();
        let right_input: Vec<_> = input.iter().map(|s| -*s).collect();
        let mut direct = ChorusHost::new();
        let mut expected_l = vec![0.0; latency + input.len()];
        let mut expected_r = expected_l.clone();
        for start in (0..input.len()).step_by(QUANTUM) {
            let end = start + QUANTUM;
            direct.process(
                &input[start..end],
                &right_input[start..end],
                &mut expected_l[latency + start..latency + end],
                &mut expected_r[latency + start..latency + end],
                &[],
            );
        }

        let mut left = [0.0; QUANTUM];
        let mut right = [0.0; QUANTUM];
        let mut start = 0;
        for size in [32, 64, 128, 256, 19, 117, 3, 201].into_iter().cycle() {
            let end = (start + size).min(input.len());
            let frames = end - start;
            assert_no_alloc::assert_no_alloc(|| {
                client.process(
                    &input[start..end],
                    &right_input[start..end],
                    &mut left[..frames],
                    &mut right[..frames],
                    &[],
                );
            });
            assert_eq!(left[..frames], expected_l[start..end]);
            assert_eq!(right[..frames], expected_r[start..end]);
            wait_for_host(&client, (end / QUANTUM) as u64);
            assert_eq!(client.overruns(), 0);
            assert_eq!(client.rejected_inputs(), 0);
            assert!(!client.stalled());
            start = end;
            if end == input.len() {
                break;
            }
        }
        assert!(client.stop_and_wait(DEADLINE));
    }

    struct EventRecorder(mpsc::Sender<Vec<IsolationEvent>>);

    impl HostProcessor for EventRecorder {
        fn process(
            &mut self,
            _: &[f32],
            _: &[f32],
            _: &mut [f32],
            _: &mut [f32],
            events: &[IsolationEvent],
        ) {
            self.0.send(events.to_vec()).unwrap();
        }
    }

    fn event(sample_offset: u32, kind: u32) -> IsolationEvent {
        IsolationEvent {
            sample_offset,
            kind,
            ..IsolationEvent::default()
        }
    }

    #[test]
    fn events_keep_order_and_sample_offsets_across_subdivisions() {
        let (tx, rx) = mpsc::channel();
        let mut client = spawn_in_process_host(EventRecorder(tx), RATE, QUANTUM).unwrap();
        client.process(
            &[0.0; 224],
            &[0.0; 224],
            &mut [0.0; 224],
            &mut [0.0; 224],
            &[event(223, EVENT_NOTE_ON)],
        );
        client.process(
            &[0.0; 64],
            &[0.0; 64],
            &mut [0.0; 64],
            &mut [0.0; 64],
            &[
                event(31, EVENT_PARAM),
                event(31, EVENT_NOTE_OFF),
                event(32, EVENT_NOTE_ON),
                event(63, EVENT_CHOKE),
            ],
        );
        client.process(
            &[0.0; 224],
            &[0.0; 224],
            &mut [0.0; 224],
            &mut [0.0; 224],
            &[],
        );
        assert_eq!(
            rx.recv_timeout(DEADLINE).unwrap(),
            [
                event(223, EVENT_NOTE_ON),
                event(255, EVENT_PARAM),
                event(255, EVENT_NOTE_OFF),
            ]
        );
        assert_eq!(
            rx.recv_timeout(DEADLINE).unwrap(),
            [event(0, EVENT_NOTE_ON), event(31, EVENT_CHOKE)]
        );
        assert_eq!(client.dropped_events(), 0);
        assert!(client.stop_and_wait(DEADLINE));
    }

    #[test]
    fn event_overload_reserves_releases_then_evicts_ordinary_events() {
        let (tx, rx) = mpsc::channel();
        let mut client = spawn_in_process_host(EventRecorder(tx), RATE, QUANTUM).unwrap();
        let mut events = vec![event(0, EVENT_PARAM); MAX_EVENTS + 8];
        events.extend([event(9, EVENT_NOTE_OFF); RELEASE_RESERVE]);
        events.push(event(10, EVENT_CHOKE));
        events.push(event(11, EVENT_RESET));
        process_quantum(&mut client, &events);
        let delivered = rx.recv_timeout(DEADLINE).unwrap();
        assert_eq!(delivered.len(), MAX_EVENTS);
        assert_eq!(
            &delivered[MAX_EVENTS - RELEASE_RESERVE - 2..],
            &events[72..]
        );
        assert_eq!(client.dropped_events(), (8 + RELEASE_RESERVE + 2) as u64);

        let mut critical = vec![event(3, EVENT_NOTE_OFF); MAX_EVENTS + 1];
        critical.push(event(4, EVENT_NOTE_ON));
        process_quantum(&mut client, &critical);
        assert_eq!(rx.recv_timeout(DEADLINE).unwrap(), [event(0, EVENT_RESET)]);
        assert_eq!(
            client.dropped_events(),
            (events.len() - MAX_EVENTS + critical.len()) as u64
        );
        assert!(client.stop_and_wait(DEADLINE));
    }

    // Gates the first request until the test releases it. Unlike a sleep,
    // this proves both the missed-deadline and bounded-shutdown cases.
    struct StalledHost {
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        resumed_events: mpsc::Sender<Vec<IsolationEvent>>,
        first: bool,
    }

    impl HostProcessor for StalledHost {
        fn process(
            &mut self,
            input_l: &[f32],
            input_r: &[f32],
            output_l: &mut [f32],
            output_r: &mut [f32],
            events: &[IsolationEvent],
        ) {
            if std::mem::take(&mut self.first) {
                self.entered.send(()).unwrap();
                let _ = self.release.recv_timeout(DEADLINE);
            } else {
                let _ = self.resumed_events.send(events.to_vec());
            }
            PassThrough.process(input_l, input_r, output_l, output_r, events);
        }
    }

    #[test]
    fn a_slow_host_never_blocks_and_stalls_after_three_actual_misses() {
        let (entered, entered_rx) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let (resumed_events, resumed_rx) = mpsc::channel();
        let mut client = spawn_in_process_host(
            StalledHost {
                entered,
                release,
                resumed_events,
                first: true,
            },
            RATE,
            QUANTUM,
        )
        .unwrap();

        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        entered_rx.recv_timeout(DEADLINE).unwrap();
        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        assert_eq!(client.overruns(), 0, "priming is not a missed deadline");

        for missed in 1..=STALL_AFTER_MISSES {
            assert_eq!(
                process_quantum(&mut client, &[event(4, EVENT_NOTE_OFF)]),
                [0.0; QUANTUM]
            );
            assert_eq!(client.overruns(), u64::from(missed));
            assert_eq!(client.stalled(), missed == STALL_AFTER_MISSES);
        }
        assert_eq!(client.rejected_inputs(), 3);
        assert_eq!(client.dropped_events(), 3);
        release_tx.send(()).unwrap();
        wait_for_host(&client, 2);
        assert!(resumed_rx.recv_timeout(DEADLINE).unwrap().is_empty());
        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        assert_eq!(
            resumed_rx.recv_timeout(DEADLINE).unwrap(),
            [event(0, EVENT_RESET)]
        );
        wait_for_host(&client, 3);
        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        assert_eq!(process_quantum(&mut client, &[]), [0.25; QUANTUM]);
        assert!(!client.stalled());
        assert!(client.stop_and_wait(DEADLINE));
    }

    #[test]
    fn shutdown_returns_at_deadline_while_the_host_is_still_blocked() {
        let (entered, entered_rx) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let (resumed_events, _) = mpsc::channel();
        let mut client = spawn_in_process_host(
            StalledHost {
                entered,
                release,
                resumed_events,
                first: true,
            },
            RATE,
            QUANTUM,
        )
        .unwrap();
        process_quantum(&mut client, &[]);
        entered_rx.recv_timeout(DEADLINE).unwrap();
        assert!(!client.stop_and_wait(Duration::ZERO));
        release_tx.send(()).unwrap();
    }

    struct CrashingHost;

    impl HostProcessor for CrashingHost {
        fn process(
            &mut self,
            _: &[f32],
            _: &[f32],
            _: &mut [f32],
            _: &mut [f32],
            _: &[IsolationEvent],
        ) {
            panic!("simulated plug-in crash");
        }
    }

    #[test]
    fn a_crashed_host_turns_into_silence_without_taking_the_caller_down() {
        let mut client = spawn_in_process_host(CrashingHost, RATE, QUANTUM).unwrap();
        assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        // No stop was requested. This notification can only come from the
        // host unwinding after it got the submitted request.
        assert!(client.wait_for_host_exit(DEADLINE), "host did not exit");
        assert!(!client.host_alive(), "the crash is detected");
        assert_eq!(
            client.host_blocks(),
            0,
            "the crashing request did not complete"
        );

        for _ in 0..=STALL_AFTER_MISSES {
            assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
        }
        assert_eq!(client.overruns(), u64::from(STALL_AFTER_MISSES));
        assert!(client.stalled());
    }

    #[test]
    fn repeated_start_stop_does_not_lose_work_or_shutdown_wakes() {
        for _ in 0..32 {
            let mut client = spawn_in_process_host(PassThrough, RATE, QUANTUM).unwrap();
            assert_eq!(process_quantum(&mut client, &[]), [0.0; QUANTUM]);
            wait_for_host(&client, 1);
            assert!(client.stop_and_wait(DEADLINE));
        }
    }
}
