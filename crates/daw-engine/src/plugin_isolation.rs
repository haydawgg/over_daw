//! Out-of-process plug-in isolation transport (Plan 7.4, milestone 2).
//!
//! This is the client side of the two-slot pipelined exchange described in
//! `audit/DESIGN-plugin-isolation.md`. The audio thread writes block *N*
//! into one slot and reads the output of block *N-1* from the other; it
//! never waits. A host thread — a fake one in this milestone, the
//! `overdaw-plugin-host` child process later — processes slots and marks
//! them complete.
//!
//! The memory is a plain `Arc`-shared allocation here, but the slot layout
//! (fixed-size audio planes, a fixed event area, atomics for state and
//! sequence) is already the layout that milestone 3 backs with real shared
//! memory. Keeping the client code free of allocation, locks and blocking
//! calls is the point: swapping the backing store must not change it.
//!
//! Costs and semantics:
//! - one block of extra latency per isolated node, reported by
//!   [`IsolatedClient::latency_frames`] so PDC compensates it;
//! - a late, hung or dead host produces silence for that node and bumps
//!   [`IsolatedClient::overruns`]; after [`STALL_AFTER_MISSES`] consecutive
//!   misses the node is marked stalled for the device card;
//! - events live in a fixed per-slot area; overflow drops the excess and
//!   counts it (never allocates).

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Events carried with one block. The design's reserve rule applies once
/// this is wired into the CLAP event queue; for now it bounds the test
/// transport and keeps every block allocation-free.
pub const MAX_EVENTS: usize = 64;

/// Consecutive missed blocks before a node is reported stalled.
pub const STALL_AFTER_MISSES: u32 = 3;

// Slot states. EMPTY is written by the client after it has consumed the
// output; FILLED by the client after writing inputs; DONE by the host after
// writing outputs.
const SLOT_EMPTY: u32 = 0;
const SLOT_FILLED: u32 = 1;
const SLOT_DONE: u32 = 2;

/// A block-relative plug-in event. The encoding mirrors what the existing
/// in-process path already sends (`sample_offset`, kind, two integer
/// payloads, one float payload); the control plane maps it to CLAP events.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IsolationEvent {
    pub sample_offset: u32,
    pub kind: u32,
    pub a: i32,
    pub b: i32,
    pub value: f32,
}

pub const EVENT_NOTE_ON: u32 = 1;
pub const EVENT_NOTE_OFF: u32 = 2;
pub const EVENT_PARAM: u32 = 3;
pub const EVENT_PITCH_BEND: u32 = 4;
pub const EVENT_CHOKE: u32 = 5;

/// Counters shared between the audio thread and the host watcher. All are
/// relaxed/acquire-release atomics; the audio thread only ever increments.
#[derive(Default)]
pub struct IsolationStats {
    /// Blocks whose previous output was not ready (silence was emitted).
    pub overruns: AtomicU64,
    /// Events dropped because the fixed area was full.
    pub dropped_events: AtomicU64,
    /// Blocks the host has processed.
    pub host_blocks: AtomicU64,
    /// The host thread has exited (crash, explicit stop, or panic).
    pub host_alive: AtomicBool,
}

/// The processing side of an isolated node. Runs on the host thread (or in
/// the child process later), never on the audio thread, so it may allocate,
/// lock and sleep.
pub trait HostProcessor: Send + 'static {
    /// Processes one block. `events` are the block-relative events the
    /// audio thread attached to this block.
    fn process(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    );
}

struct Slot {
    state: AtomicU32,
    sequence: AtomicU64,
    frames: AtomicU32,
    event_count: AtomicU32,
    events: Box<[IsolationEvent]>,
    input_l: Box<[f32]>,
    input_r: Box<[f32]>,
    output_l: Box<[f32]>,
    output_r: Box<[f32]>,
}

impl Slot {
    fn new(max_frames: usize) -> Self {
        Self {
            state: AtomicU32::new(SLOT_EMPTY),
            sequence: AtomicU64::new(u64::MAX),
            frames: AtomicU32::new(0),
            event_count: AtomicU32::new(0),
            events: vec![IsolationEvent::default(); MAX_EVENTS].into_boxed_slice(),
            input_l: vec![0.0; max_frames].into_boxed_slice(),
            input_r: vec![0.0; max_frames].into_boxed_slice(),
            output_l: vec![0.0; max_frames].into_boxed_slice(),
            output_r: vec![0.0; max_frames].into_boxed_slice(),
        }
    }
}

/// The two slots plus the host wake-up. `wake` is only used by the host for
/// waiting; the audio thread calls `notify_one` without taking its mutex.
struct Shared {
    /// `UnsafeCell` is the shared-memory contract in miniature: the client
    /// writes a slot's input planes only while it is EMPTY/DONE and the
    /// host writes output planes only while it is FILLED, with the state
    /// atomic ordering the publication barrier. Never take `&mut` for a
    /// slot while another thread may be using the opposite planes.
    slots: UnsafeCell<[Slot; 2]>,
    wake: Condvar,
    wake_lock: Mutex<()>,
    stop: AtomicBool,
    stats: IsolationStats,
}

// SAFETY: the only cross-thread mutable data is the two audio slots, whose
// access protocol is the state atomics above (the same protocol shared
// memory will enforce between processes). All other fields are atomics or
// the host-only wait mutex.
unsafe impl Sync for Shared {}
unsafe impl Send for Shared {}

impl Shared {
    fn slot(&self, index: usize) -> &Slot {
        // SAFETY: callers only read immutable planes or atomics that the
        // protocol has published to them.
        unsafe { &(*self.slots.get())[index] }
    }

    /// # Safety
    ///
    /// The caller must own the slot's write side according to the state
    /// protocol (client: EMPTY/DONE before publishing; host: FILLED).
    #[allow(clippy::mut_from_ref)]
    fn slot_mut(&self, index: usize) -> &mut Slot {
        // SAFETY: see the method contract and the `Shared` invariant.
        unsafe { &mut (*self.slots.get())[index] }
    }
}

/// Client handle owned by the node on the audio thread. [`Self::process`]
/// is allocation-, lock- and block-free.
pub struct IsolatedClient {
    shared: Arc<Shared>,
    sample_rate: u32,
    /// Next block's sequence number.
    next_sequence: u64,
    /// Consecutive blocks whose previous output was missing.
    missed: u32,
    /// The host thread, joined only by [`Self::stop_and_join`]; dropping the
    /// client detaches it so a hung plug-in can never freeze the app.
    writer: Option<std::thread::JoinHandle<()>>,
    latency_frames: u32,
}

impl std::fmt::Debug for IsolatedClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IsolatedClient")
            .field("sample_rate", &self.sample_rate)
            .field("latency_frames", &self.latency_frames)
            .field("next_sequence", &self.next_sequence)
            .finish_non_exhaustive()
    }
}

/// Spawns an in-process host thread for `processor`. This is the milestone-2
/// fake host: the child process that later owns the same slots is
/// milestone 3. `max_frames` must cover the engine's block size.
pub fn spawn_in_process_host<P: HostProcessor>(
    processor: P,
    sample_rate: u32,
    max_frames: usize,
) -> std::io::Result<IsolatedClient> {
    let max_frames = max_frames.clamp(1, crate::MAX_BLOCK_FRAMES);
    let shared = Arc::new(Shared {
        slots: UnsafeCell::new([Slot::new(max_frames), Slot::new(max_frames)]),
        wake: Condvar::new(),
        wake_lock: Mutex::new(()),
        stop: AtomicBool::new(false),
        stats: IsolationStats::default(),
    });
    shared.stats.host_alive.store(true, Ordering::Release);
    let host_shared = Arc::clone(&shared);
    let writer = std::thread::Builder::new()
        .name("plugin-isolation-host".to_owned())
        .spawn(move || {
            // Mark the host dead on every exit path, including a panic.
            struct Alive<'a>(&'a AtomicBool);
            impl Drop for Alive<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let _alive = Alive(&host_shared.stats.host_alive);
            run_host(&host_shared, processor);
        })?;
    Ok(IsolatedClient {
        shared,
        sample_rate,
        next_sequence: 0,
        missed: 0,
        writer: Some(writer),
        latency_frames: max_frames as u32,
    })
}

impl IsolatedClient {
    /// The audio-thread entry point. `output_*` should be the same length
    /// as `input_*`; frames past [`crate::MAX_BLOCK_FRAMES`] are ignored
    /// (the engine never sends more). Returns `true` when the output is the
    /// previous block's processed audio, `false` when silence was emitted
    /// because the host was late or the write slot was still in use.
    pub fn process(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) -> bool {
        let frames = output_l
            .len()
            .min(output_r.len())
            .min(input_l.len())
            .min(input_r.len())
            .min(crate::MAX_BLOCK_FRAMES)
            .min(self.shared.slot(0).input_l.len());
        let index = (self.next_sequence % 2) as usize;
        let previous = (index + 1) % 2;
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.wrapping_add(1);

        // 1. Publish this block's input, if the host has finished with the
        //    slot from two blocks ago. Writing while it is still FILLED
        //    would race the host, so skip publication (and count a miss).
        let mut published = false;
        {
            let slot = self.shared.slot_mut(index);
            if slot.state.load(Ordering::Acquire) == SLOT_FILLED {
                self.shared.stats.overruns.fetch_add(1, Ordering::Relaxed);
                self.missed = self.missed.saturating_add(1);
            } else {
                let count = events.len().min(MAX_EVENTS);
                let copy = count;
                slot.input_l[..frames].copy_from_slice(&input_l[..frames]);
                slot.input_r[..frames].copy_from_slice(&input_r[..frames]);
                slot.events[..copy].copy_from_slice(&events[..copy]);
                for event in &mut slot.events[copy..] {
                    *event = IsolationEvent::default();
                }
                if events.len() > copy {
                    self.shared
                        .stats
                        .dropped_events
                        .fetch_add((events.len() - copy) as u64, Ordering::Relaxed);
                }
                slot.event_count.store(count as u32, Ordering::Relaxed);
                slot.frames.store(frames as u32, Ordering::Relaxed);
                slot.sequence.store(sequence, Ordering::Relaxed);
                slot.state.store(SLOT_FILLED, Ordering::Release);
                published = true;
            }
        }
        if published {
            self.shared.wake.notify_one();
        }

        // 2. Consume the previous block's output. It is exactly one block
        //    old; a missing or out-of-order result becomes silence so the
        //    audio callback always finishes on time.
        let ready = {
            let slot = self.shared.slot(previous);
            slot.state.load(Ordering::Acquire) == SLOT_DONE
                && slot.sequence.load(Ordering::Relaxed) == sequence.wrapping_sub(1)
        };
        if ready {
            let slot = self.shared.slot_mut(previous);
            output_l[..frames].copy_from_slice(&slot.output_l[..frames]);
            output_r[..frames].copy_from_slice(&slot.output_r[..frames]);
            slot.state.store(SLOT_EMPTY, Ordering::Release);
            self.missed = 0;
        } else {
            output_l[..frames].fill(0.0);
            output_r[..frames].fill(0.0);
            // A stale DONE slot from an earlier block can never be consumed
            // now (the sequence has moved on); release it for reuse.
            let slot = self.shared.slot_mut(previous);
            if slot.state.load(Ordering::Acquire) == SLOT_DONE {
                slot.state.store(SLOT_EMPTY, Ordering::Release);
            }
            self.missed = self.missed.saturating_add(1);
        }
        ready
    }

    /// Frames of latency the node adds (one block). PDC must compensate it.
    #[must_use]
    pub fn latency_frames(&self) -> u32 {
        self.latency_frames
    }

    /// Blocks emitted as silence because the host was late.
    #[must_use]
    pub fn overruns(&self) -> u64 {
        self.shared.stats.overruns.load(Ordering::Relaxed)
    }

    /// Events dropped by the fixed event area.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.shared.stats.dropped_events.load(Ordering::Relaxed)
    }

    /// Three or more consecutive late blocks: the node should show as
    /// stalled in the device card and (with a real child) be restarted.
    #[must_use]
    pub fn stalled(&self) -> bool {
        self.missed >= STALL_AFTER_MISSES
    }

    /// The host thread has exited (crash or shutdown).
    #[must_use]
    pub fn host_alive(&self) -> bool {
        self.shared.stats.host_alive.load(Ordering::Acquire)
    }

    /// Blocks the host has processed.
    #[must_use]
    pub fn host_blocks(&self) -> u64 {
        self.shared.stats.host_blocks.load(Ordering::Relaxed)
    }

    /// Asks the host to stop and waits for it. Only for shutdown paths where
    /// a bounded wait is acceptable; the audio thread must never call it.
    pub fn stop_and_join(mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake.notify_one();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

impl Drop for IsolatedClient {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        // Wake a waiting host so it notices the stop; do not join here.
        self.shared.wake.notify_one();
    }
}

/// Host thread body: wait for a filled slot, process it, publish the output.
fn run_host<P: HostProcessor>(shared: &Arc<Shared>, mut processor: P) {
    loop {
        let index = {
            let mut guard = shared
                .wake_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if shared.stop.load(Ordering::Acquire) {
                    return;
                }
                if let Some(index) = next_filled(shared) {
                    break index;
                }
                let (next, _) = shared
                    .wake
                    .wait_timeout(guard, Duration::from_millis(50))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard = next;
            }
        };
        let slot = shared.slot_mut(index);
        let frames = (slot.frames.load(Ordering::Relaxed) as usize)
            .min(slot.input_l.len())
            .min(slot.output_l.len());
        let count = (slot.event_count.load(Ordering::Relaxed) as usize).min(MAX_EVENTS);
        processor.process(
            &slot.input_l[..frames],
            &slot.input_r[..frames],
            &mut slot.output_l[..frames],
            &mut slot.output_r[..frames],
            &slot.events[..count],
        );
        slot.state.store(SLOT_DONE, Ordering::Release);
        shared.stats.host_blocks.fetch_add(1, Ordering::Relaxed);
    }
}

/// The filled slot with the lowest sequence, if any. Two slots mean at most
/// one block can be in flight from the client's perspective.
fn next_filled(shared: &Shared) -> Option<usize> {
    let mut best: Option<(u64, usize)> = None;
    for index in 0..2 {
        let slot = shared.slot(index);
        if slot.state.load(Ordering::Acquire) == SLOT_FILLED {
            let sequence = slot.sequence.load(Ordering::Relaxed);
            if best.is_none_or(|(best_sequence, _)| sequence < best_sequence) {
                best = Some((sequence, index));
            }
        }
    }
    best.map(|(_, index)| index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_plugins::{Chorus, Kernel};

    const SR: u32 = 48_000;
    const BLOCK: usize = 128;

    struct PassThrough;

    impl HostProcessor for PassThrough {
        fn process(
            &mut self,
            input_l: &[f32],
            input_r: &[f32],
            output_l: &mut [f32],
            output_r: &mut [f32],
            _events: &[IsolationEvent],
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
                kernel: Chorus::new(SR as f32, BLOCK),
                params: Chorus::INFO
                    .params
                    .iter()
                    .map(|p| p.default as f32)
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
            _events: &[IsolationEvent],
        ) {
            output_l.copy_from_slice(input_l);
            output_r.copy_from_slice(input_r);
            self.kernel.render(&self.params, output_l, output_r);
        }
    }

    struct EventRecorder {
        seen: Arc<Mutex<Vec<IsolationEvent>>>,
    }

    impl HostProcessor for EventRecorder {
        fn process(
            &mut self,
            input_l: &[f32],
            input_r: &[f32],
            output_l: &mut [f32],
            output_r: &mut [f32],
            events: &[IsolationEvent],
        ) {
            self.seen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend_from_slice(events);
            output_l.copy_from_slice(input_l);
            output_r.copy_from_slice(input_r);
        }
    }

    struct SlowHost {
        delay: Duration,
    }

    impl HostProcessor for SlowHost {
        fn process(
            &mut self,
            input_l: &[f32],
            input_r: &[f32],
            output_l: &mut [f32],
            output_r: &mut [f32],
            _events: &[IsolationEvent],
        ) {
            std::thread::sleep(self.delay);
            output_l.copy_from_slice(input_l);
            output_r.copy_from_slice(input_r);
        }
    }

    struct CrashingHost;

    impl HostProcessor for CrashingHost {
        fn process(
            &mut self,
            _input_l: &[f32],
            _input_r: &[f32],
            _output_l: &mut [f32],
            _output_r: &mut [f32],
            _events: &[IsolationEvent],
        ) {
            panic!("simulated plug-in crash");
        }
    }

    fn wait_for_host(client: &IsolatedClient, blocks: u64) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while client.host_blocks() < blocks {
            assert!(
                std::time::Instant::now() < deadline,
                "host never processed {blocks} blocks"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn pass_through_is_delayed_by_exactly_one_block() {
        let mut client = spawn_in_process_host(PassThrough, SR, BLOCK).unwrap();
        let mut out_l = vec![0.0_f32; BLOCK];
        let mut out_r = vec![0.0_f32; BLOCK];
        let first: Vec<f32> = (0..BLOCK).map(|i| i as f32).collect();
        let second: Vec<f32> = (0..BLOCK).map(|i| -(i as f32)).collect();
        assert!(!client.process(&first, &first, &mut out_l, &mut out_r, &[]));
        assert!(out_l.iter().all(|s| *s == 0.0));
        wait_for_host(&client, 1);
        assert!(client.process(&second, &second, &mut out_l, &mut out_r, &[]));
        assert_eq!(out_l, first);
        wait_for_host(&client, 2);
        client.process(&second, &second, &mut out_l, &mut out_r, &[]);
        assert_eq!(out_l, second);
        client.stop_and_join();
    }

    #[test]
    fn pipelined_transport_is_bit_identical_with_one_block_latency() {
        let direct = {
            let mut kernel = Chorus::new(SR as f32, BLOCK);
            let params: Vec<f32> = Chorus::INFO
                .params
                .iter()
                .map(|p| p.default as f32)
                .collect();
            let mut l = vec![0.0_f32; BLOCK];
            let mut r = vec![0.0_f32; BLOCK];
            let mut collected = Vec::new();
            let mut state = 0x1234_5678_u32;
            for _ in 0..32 {
                for i in 0..BLOCK {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let s = (state >> 8) as f32 / (1 << 24) as f32 * 0.5 - 0.25;
                    l[i] = s;
                    r[i] = -s;
                }
                kernel.render(&params, &mut l, &mut r);
                collected.extend_from_slice(&l);
            }
            collected
        };

        let mut client = spawn_in_process_host(ChorusHost::new(), SR, BLOCK).unwrap();
        assert_eq!(client.latency_frames(), BLOCK as u32);
        let mut seen = Vec::new();
        let mut state = 0x1234_5678_u32;
        for block in 0..32_u64 {
            let mut l = vec![0.0_f32; BLOCK];
            let mut r = vec![0.0_f32; BLOCK];
            for i in 0..BLOCK {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let s = (state >> 8) as f32 / (1 << 24) as f32 * 0.5 - 0.25;
                l[i] = s;
                r[i] = -s;
            }
            let mut out_l = vec![0.0_f32; BLOCK];
            let mut out_r = vec![0.0_f32; BLOCK];
            client.process(&l, &r, &mut out_l, &mut out_r, &[]);
            // Keep the host exactly one block behind: this makes the
            // comparison deterministic without changing what the audio
            // thread does (it never waits in production).
            wait_for_host(&client, block + 1);
            if block > 0 {
                seen.extend_from_slice(&out_l);
            }
        }
        assert_eq!(client.host_blocks(), 32);
        assert_eq!(client.overruns(), 0);
        assert_eq!(seen, direct[..seen.len()], "transport is sample-exact");
        client.stop_and_join();
    }

    #[test]
    fn events_round_trip_in_order_with_the_block() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut client = spawn_in_process_host(
            EventRecorder {
                seen: Arc::clone(&seen),
            },
            SR,
            BLOCK,
        )
        .unwrap();
        let events = [
            IsolationEvent {
                sample_offset: 7,
                kind: EVENT_NOTE_ON,
                a: 60,
                b: 100,
                value: 0.75,
            },
            IsolationEvent {
                sample_offset: 64,
                kind: EVENT_NOTE_OFF,
                a: 60,
                b: 0,
                value: 0.0,
            },
        ];
        let mut out_l = vec![0.0_f32; BLOCK];
        let mut out_r = vec![0.0_f32; BLOCK];
        client.process(
            &[0.0; BLOCK],
            &[0.0; BLOCK],
            &mut out_l,
            &mut out_r,
            &events,
        );
        wait_for_host(&client, 1);
        assert_eq!(
            *seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            events
        );
        assert_eq!(client.dropped_events(), 0);
        client.stop_and_join();
    }

    #[test]
    fn a_slow_host_never_blocks_the_audio_thread_and_stalls_after_three_misses() {
        let mut client = spawn_in_process_host(
            SlowHost {
                delay: Duration::from_millis(20),
            },
            SR,
            BLOCK,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let mut out_l = vec![0.0_f32; BLOCK];
        let mut out_r = vec![0.0_f32; BLOCK];
        for _ in 0..20 {
            client.process(&[0.25; BLOCK], &[0.5; BLOCK], &mut out_l, &mut out_r, &[]);
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(200),
            "20 slow blocks were not waited for: {elapsed:?}"
        );
        assert!(client.stalled());
        assert!(client.overruns() >= STALL_AFTER_MISSES as u64);
        assert!(out_l.iter().all(|s| *s == 0.0), "late output is silence");
        client.stop_and_join();
    }

    #[test]
    fn a_crashed_host_turns_into_silence_without_taking_the_caller_down() {
        let mut client = spawn_in_process_host(CrashingHost, SR, BLOCK).unwrap();
        let mut out_l = vec![1.0_f32; BLOCK];
        let mut out_r = vec![1.0_f32; BLOCK];
        for _ in 0..4 {
            client.process(&[0.25; BLOCK], &[0.25; BLOCK], &mut out_l, &mut out_r, &[]);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!client.host_alive(), "the crash is detected");
        assert!(client.stalled());
        assert!(out_l.iter().all(|s| *s == 0.0));
        client.stop_and_join();
    }

    #[test]
    fn event_overflow_is_counted_not_allocated() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut client = spawn_in_process_host(
            EventRecorder {
                seen: Arc::clone(&seen),
            },
            SR,
            BLOCK,
        )
        .unwrap();
        let events = vec![
            IsolationEvent {
                sample_offset: 0,
                kind: EVENT_PARAM,
                a: 1,
                b: 2,
                value: 3.0,
            };
            MAX_EVENTS + 8
        ];
        let mut out_l = vec![0.0_f32; BLOCK];
        let mut out_r = vec![0.0_f32; BLOCK];
        client.process(
            &[0.0; BLOCK],
            &[0.0; BLOCK],
            &mut out_l,
            &mut out_r,
            &events,
        );
        wait_for_host(&client, 1);
        assert_eq!(client.dropped_events(), 8);
        assert_eq!(
            seen.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len(),
            MAX_EVENTS
        );
        client.stop_and_join();
    }
}
