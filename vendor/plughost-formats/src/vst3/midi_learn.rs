//! Live MIDI controller input for a controller's MIDI learn (`IMidiLearn`). The processing thread
//! queues each controller that the MIDI mapping does not assign in a ring reserved before
//! processing, and the thread that owns the plugin passes them to `onLiveMIDIControllerInput`,
//! which VST3 lets only that thread call. One block's events are queued by one processing thread
//! at a time, under the engine lock; only the owning thread takes them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use vst3::ComPtr;
use vst3::Steinberg::Vst::{IEditController, IMidiLearn, IMidiLearnTrait};

/// Controllers queued between two deliveries. The owning thread delivers every idle call, about
/// every 10 ms in the helper, while a MIDI 1.0 cable carries about one message per millisecond.
pub(crate) const CAPACITY: usize = 256;

/// Controllers the processing thread queued for the owning thread, by event bus, channel and
/// VST3 controller number.
pub(crate) struct LiveControllers {
    slots: Box<[AtomicU32]>,
    /// The next slot the owning thread takes; only it stores.
    head: AtomicUsize,
    /// The next slot the processing thread fills; only it stores.
    tail: AtomicUsize,
    enabled: AtomicBool,
    dropped: AtomicU64,
}

impl LiveControllers {
    fn new() -> LiveControllers {
        LiveControllers {
            slots: (0..CAPACITY).map(|_| AtomicU32::new(0)).collect(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            enabled: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Processing thread: queues a controller while enabled, without allocating; one that does
    /// not fit is counted and dropped.
    pub fn push(&self, bus: u8, channel: u8, controller: u8) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let tail = self.tail.load(Ordering::Relaxed);
        if tail.wrapping_sub(self.head.load(Ordering::Acquire)) >= CAPACITY {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let packed = u32::from(bus) << 16 | u32::from(channel) << 8 | u32::from(controller);
        self.slots[tail % CAPACITY].store(packed, Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
    }

    /// Owning thread: takes every queued controller in order.
    fn drain(&self, mut each: impl FnMut(u32)) {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let mut index = head;
        while index != tail {
            each(self.slots[index % CAPACITY].load(Ordering::Relaxed));
            index = index.wrapping_add(1);
        }
        self.head.store(tail, Ordering::Release);
    }

    /// Controllers dropped since the last call.
    pub fn take_dropped(&self) -> u64 {
        self.dropped.swap(0, Ordering::Relaxed)
    }
}

/// The controller's MIDI learn and the controllers queued for it.
pub(crate) struct MidiLearn {
    controller: ComPtr<IMidiLearn>,
    pub queue: Arc<LiveControllers>,
}

impl MidiLearn {
    /// The controller's MIDI learn, when it implements `IMidiLearn`.
    pub fn new(controller: &ComPtr<IEditController>) -> Option<MidiLearn> {
        Some(MidiLearn {
            controller: controller.cast::<IMidiLearn>()?,
            queue: Arc::new(LiveControllers::new()),
        })
    }

    /// Owning thread: passes each queued controller to the controller once, in the order it first
    /// came.
    pub fn deliver(&self) {
        let mut delivered: Vec<u32> = Vec::new();
        self.queue.drain(|packed| {
            if !delivered.contains(&packed) {
                delivered.push(packed);
            }
        });
        for packed in delivered {
            let (bus, channel, controller) = (packed >> 16, (packed >> 8) & 0xFF, packed & 0xFF);
            // SAFETY: a ComPtr keeps the interface alive, and the call takes plain values.
            unsafe {
                self.controller.onLiveMIDIControllerInput(
                    bus as i32,
                    channel as i16,
                    controller as i16,
                );
            }
        }
    }
}

#[cfg(test)]
#[path = "midi_learn_tests.rs"]
mod tests;
