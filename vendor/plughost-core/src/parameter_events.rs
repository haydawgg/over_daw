use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Maximum queued parameter notifications. Past it the oldest record is dropped, but not a
/// metadata, latency or tail change.
pub const PARAMETER_EVENT_CAPACITY: usize = 256;

/// Notifications reported by the plugin, in observed order, but for three merges: a value reported
/// for an ID replaces the one queued for it when no gesture of that ID or metadata change came
/// between them, a values change replaces the one queued before it, and a metadata, latency or
/// tail change already queued stands for a later one. Values are normalized to 0..=1.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ParameterEvent {
    /// A parameter’s normalized value changed.
    Value {
        /// Native parameter ID or Audio Unit address.
        id: u64,
        /// Finite normalized value in `0..=1`.
        normalized: f64,
    },
    /// A native parameter edit gesture began.
    BeginEdit {
        /// Native parameter ID or Audio Unit address.
        id: u64,
    },
    /// A native parameter edit gesture ended.
    EndEdit {
        /// Native parameter ID or Audio Unit address.
        id: u64,
    },
    /// Parameter metadata should be queried again.
    MetadataChanged,
    /// Current parameter values should be queried again, as after a version 2 Audio Unit
    /// announced `kAudioUnitProperty_PresentPreset`, which it does when its state was restored.
    ValuesChanged,
    /// The plugin reported its persistent state’s dirty status. A version 2 Audio Unit reports
    /// unsaved changes by announcing `kAudioUnitProperty_ClassInfo`, which is `dirty: true`. A
    /// unit may announce it after a restore the host made too, as a VST3 plugin may call
    /// `setDirty` then.
    Dirty {
        /// Whether the plugin reports unsaved changes.
        dirty: bool,
    },
    /// The plugin announced that its latency changed: VST3 `restartComponent` with
    /// `kLatencyChanged`, CLAP `latency.changed`, or a version 2 Audio Unit announcing
    /// `kAudioUnitProperty_Latency`. The latency itself is in the timing, which tells whether it
    /// waits for the plugin to be prepared again or reset. A CLAP plugin announces its latency
    /// while it activates, as CLAP allows: a plugin hosted in-process records it during
    /// preparation. A chain reports the latency of a successful preparation through its timing,
    /// not through this event; the event recorded during a failed preparation stays queued and
    /// reaches `Chain::take_parameter_events`. AUv3 units announce no property changes, and a
    /// change a version 2 Audio Unit does not announce is seen only by the timing reads, without
    /// this record.
    LatencyChanged,
    /// The plugin announced that its tail changed: CLAP `tail.changed`, or a version 2 Audio Unit
    /// announcing `kAudioUnitProperty_TailTime`. The tail itself is in the timing. VST3 has no
    /// such announcement, and AUv3 units announce no property changes.
    TailChanged,
}

impl ParameterEvent {
    /// Whether the event carries no data and a queue keeps it through a flood: the helper
    /// refreshes metadata only when a metadata change is there, and a latency or tail change
    /// tells the application to read the timing again.
    fn is_kept(&self) -> bool {
        matches!(
            self,
            ParameterEvent::MetadataChanged
                | ParameterEvent::LatencyChanged
                | ParameterEvent::TailChanged
        )
    }
}

/// Overflow loses ordering continuity: cancel open gestures and requery metadata and values.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
#[must_use]
pub struct ParameterEventBatch {
    /// Notifications retained in observed order, merged as [`ParameterEvent`] says.
    pub events: Vec<ParameterEvent>,
    /// Cancel open gestures and requery metadata and values when true.
    pub resync_required: bool,
    /// Number of lost records since the previous drain, including upstream loss.
    pub dropped: u64,
}

impl ParameterEventBatch {
    /// Each field as given.
    #[doc(hidden)]
    pub fn new(
        events: Vec<ParameterEvent>,
        resync_required: bool,
        dropped: u64,
    ) -> ParameterEventBatch {
        ParameterEventBatch {
            events,
            resync_required,
            dropped,
        }
    }
}

struct Pending {
    events: VecDeque<ParameterEvent>,
    dropped: u64,
    resync_required: bool,
}

impl Default for Pending {
    fn default() -> Self {
        Self {
            events: VecDeque::with_capacity(PARAMETER_EVENT_CAPACITY),
            dropped: 0,
            resync_required: false,
        }
    }
}

impl Pending {
    /// Appends `event`. A full queue drops its oldest record, but not a metadata, latency or tail
    /// change ([`ParameterEvent::is_kept`]), which outlive the values a flood drops.
    /// Such a change already queued stands for another of its kind: none carries data, and a
    /// plugin that announces its latency every block would otherwise fill the queue. A values
    /// change replaces the one queued before it: the values are read again after every record
    /// before it.
    fn push(&mut self, event: ParameterEvent) {
        match event {
            _ if event.is_kept() && self.events.contains(&event) => return,
            ParameterEvent::ValuesChanged => self.events.retain(|queued| *queued != event),
            _ => {}
        }
        if self.events.len() == PARAMETER_EVENT_CAPACITY {
            // At most one change of each kept kind is queued, so the oldest other record is
            // among the first four.
            let oldest = self
                .events
                .iter()
                .take_while(|queued| queued.is_kept())
                .count();
            self.events.remove(oldest);
            self.dropped = self.dropped.saturating_add(1);
        }
        self.events.push_back(event);
    }

    /// Appends a value reported for `id`, replacing the one queued for it when no gesture of
    /// `id` or metadata change came after.
    fn push_value(&mut self, id: u64, normalized: f64) {
        let last = self.events.iter_mut().rev().find(|event| {
            matches!(event,
                ParameterEvent::Value { id: other, .. }
                | ParameterEvent::BeginEdit { id: other }
                | ParameterEvent::EndEdit { id: other } if *other == id)
                || **event == ParameterEvent::MetadataChanged
        });
        if let Some(ParameterEvent::Value {
            normalized: queued, ..
        }) = last
        {
            *queued = normalized;
            return;
        }
        self.push(ParameterEvent::Value { id, normalized });
    }
}

/// The kinds of [`ParameterEvent`] a ring record holds.
const VALUE: u8 = 0;
const BEGIN_EDIT: u8 = 1;
const END_EDIT: u8 = 2;
const METADATA_CHANGED: u8 = 3;
const VALUES_CHANGED: u8 = 4;
const CLEAN: u8 = 5;
const DIRTY: u8 = 6;
const LATENCY_CHANGED: u8 = 7;
const TAIL_CHANGED: u8 = 8;

/// The value of a record that was taken. It is not a finite value's bits, so a producer that
/// finds it knows the record is no longer queued.
const TAKEN: u64 = u64::MAX;

/// One record of the ring. Its sequence is its position plus one while it holds the record
/// written at that position, and that position plus the ring's length once the record was taken,
/// when the next round may write it. The fields are atomics so that a producer may replace a
/// queued value while the consumer takes it.
struct Record {
    sequence: AtomicUsize,
    kind: AtomicU8,
    id: AtomicU64,
    value: AtomicU64,
}

/// The kind, ID and value bits a record holds for `event`.
fn encode(event: &ParameterEvent) -> (u8, u64, u64) {
    match *event {
        ParameterEvent::Value { id, normalized } => (VALUE, id, normalized.to_bits()),
        ParameterEvent::BeginEdit { id } => (BEGIN_EDIT, id, 0),
        ParameterEvent::EndEdit { id } => (END_EDIT, id, 0),
        ParameterEvent::MetadataChanged => (METADATA_CHANGED, 0, 0),
        ParameterEvent::ValuesChanged => (VALUES_CHANGED, 0, 0),
        ParameterEvent::Dirty { dirty: false } => (CLEAN, 0, 0),
        ParameterEvent::Dirty { dirty: true } => (DIRTY, 0, 0),
        ParameterEvent::LatencyChanged => (LATENCY_CHANGED, 0, 0),
        ParameterEvent::TailChanged => (TAIL_CHANGED, 0, 0),
    }
}

/// The event a record of `kind`, `id` and `value` bits holds.
fn decode(kind: u8, id: u64, value: u64) -> ParameterEvent {
    match kind {
        VALUE => ParameterEvent::Value {
            id,
            normalized: f64::from_bits(value),
        },
        BEGIN_EDIT => ParameterEvent::BeginEdit { id },
        END_EDIT => ParameterEvent::EndEdit { id },
        METADATA_CHANGED => ParameterEvent::MetadataChanged,
        VALUES_CHANGED => ParameterEvent::ValuesChanged,
        CLEAN => ParameterEvent::Dirty { dirty: false },
        DIRTY => ParameterEvent::Dirty { dirty: true },
        LATENCY_CHANGED => ParameterEvent::LatencyChanged,
        _ => ParameterEvent::TailChanged,
    }
}

/// Records the processing thread writes without a lock or an allocation, for the consumer to
/// move into the pending queue: a bounded ring with one producer at a time, which also takes
/// the oldest record to make room, and one consumer, the holder of the pending queue's lock.
struct Ring {
    records: Box<[Record]>,
    /// The positions of the next record to take and to write, counted since the ring was made.
    taken: AtomicUsize,
    written: AtomicUsize,
    /// A producer writes; another at the same time records under the lock instead.
    writing: AtomicBool,
    /// Records a full ring dropped.
    dropped: AtomicU64,
    /// A metadata, latency and tail change the ring did not keep, as the position it held or
    /// would have held plus one, or 0 for none. The consumer queues each where that position
    /// falls among the records: none may be lost.
    metadata_lost: AtomicUsize,
    latency_lost: AtomicUsize,
    tail_lost: AtomicUsize,
}

impl Default for Ring {
    fn default() -> Self {
        Self {
            records: (0..PARAMETER_EVENT_CAPACITY)
                .map(|position| Record {
                    sequence: AtomicUsize::new(position),
                    kind: AtomicU8::new(0),
                    id: AtomicU64::new(0),
                    value: AtomicU64::new(0),
                })
                .collect(),
            taken: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
            writing: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            metadata_lost: AtomicUsize::new(0),
            latency_lost: AtomicUsize::new(0),
            tail_lost: AtomicUsize::new(0),
        }
    }
}

impl Ring {
    fn record(&self, position: usize) -> &Record {
        &self.records[position % self.records.len()]
    }

    /// Where the ring notes a record of `kind` it did not keep, for the kinds it keeps.
    fn lost(&self, kind: u8) -> Option<&AtomicUsize> {
        match kind {
            METADATA_CHANGED => Some(&self.metadata_lost),
            LATENCY_CHANGED => Some(&self.latency_lost),
            TAIL_CHANGED => Some(&self.tail_lost),
            _ => None,
        }
    }

    /// Appends `event`, as the one producer writing. A metadata, latency or tail change already
    /// queued stands for it, as does a values change written last. A full ring replaces the
    /// value queued last for a value's ID when no gesture of that ID or metadata change came
    /// after it; otherwise it takes its oldest record out, which is counted as dropped, but a
    /// metadata, latency or tail change keeps its place.
    fn write(&self, event: &ParameterEvent) {
        let (kind, id, value) = encode(event);
        let lost = self.lost(kind);
        if lost.is_some_and(|lost| lost.load(Ordering::Acquire) != 0)
            || (lost.is_some() && self.queued().any(|(record, ..)| record == kind))
            || (kind == VALUES_CHANGED
                && self
                    .queued()
                    .next()
                    .is_some_and(|(record, ..)| record == kind))
        {
            return;
        }
        if self.push(kind, id, value) || (kind == VALUE && self.replace(id, value)) {
            return;
        }
        let written = self.written.load(Ordering::Relaxed);
        // A ring with room whose next record the consumer is still taking is not full: taking
        // another record would drop it for nothing. Only the record at the slot this write
        // needs is taken, so a consumer that takes it meanwhile leaves the next one queued, and
        // the write takes the slot once the consumer has freed it.
        if written.saturating_sub(self.taken.load(Ordering::Acquire)) >= self.records.len() {
            if let Some((position, oldest, ..)) = self.take(written + 1 - self.records.len()) {
                match self.lost(oldest) {
                    Some(lost) => lost.store(position + 1, Ordering::Release),
                    None => {
                        self.dropped.fetch_add(1, Ordering::Release);
                    }
                }
            }
            if self.push(kind, id, value) {
                return;
            }
        }
        match lost {
            Some(lost) => lost.store(written + 1, Ordering::Release),
            None => {
                self.dropped.fetch_add(1, Ordering::Release);
            }
        }
    }

    /// Writes a record at the producer's position, unless the record there was not taken yet.
    fn push(&self, kind: u8, id: u64, value: u64) -> bool {
        let position = self.written.load(Ordering::Relaxed);
        let record = self.record(position);
        if record.sequence.load(Ordering::Acquire) != position {
            return false;
        }
        record.kind.store(kind, Ordering::Relaxed);
        record.id.store(id, Ordering::Relaxed);
        record.value.store(value, Ordering::Relaxed);
        record.sequence.store(position + 1, Ordering::Release);
        self.written.store(position + 1, Ordering::Relaxed);
        true
    }

    /// The kinds, positions and records queued, newest first, as the producer sees them.
    fn queued(&self) -> impl Iterator<Item = (u8, usize, &Record)> {
        let written = self.written.load(Ordering::Relaxed);
        let taken = self.taken.load(Ordering::Acquire).min(written);
        (taken..written).rev().map_while(move |position| {
            let record = self.record(position);
            (record.sequence.load(Ordering::Acquire) == position + 1)
                .then(|| (record.kind.load(Ordering::Relaxed), position, record))
        })
    }

    /// Replaces the value queued last for `id` with `value`, unless a gesture of `id` or a
    /// metadata change came after it or it was taken.
    fn replace(&self, id: u64, value: u64) -> bool {
        // A metadata change the ring did not keep still comes after the records before it.
        let metadata = self.metadata_lost.load(Ordering::Acquire);
        for (kind, position, record) in self.queued() {
            if position + 1 < metadata {
                return false;
            }
            let same = record.id.load(Ordering::Relaxed) == id;
            match kind {
                METADATA_CHANGED => return false,
                BEGIN_EDIT | END_EDIT if same => return false,
                VALUE if same => {
                    let current = record.value.load(Ordering::Acquire);
                    return current != TAKEN
                        && record
                            .value
                            .compare_exchange(current, value, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok();
                }
                _ => {}
            }
        }
        false
    }

    /// Takes the oldest record, with its position, if one is there before position `end`.
    fn take(&self, end: usize) -> Option<(usize, u8, u64, u64)> {
        loop {
            let position = self.taken.load(Ordering::Relaxed);
            if position >= end {
                return None;
            }
            let record = self.record(position);
            let sequence = record.sequence.load(Ordering::Acquire);
            if sequence != position + 1 {
                // Empty, unless another taker moved on meanwhile.
                if sequence.wrapping_sub(position + 1) as isize > 0 {
                    continue;
                }
                return None;
            }
            if self
                .taken
                .compare_exchange_weak(position, position + 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                let kind = record.kind.load(Ordering::Relaxed);
                let id = record.id.load(Ordering::Relaxed);
                let value = record.value.swap(TAKEN, Ordering::AcqRel);
                record
                    .sequence
                    .store(position + self.records.len(), Ordering::Release);
                return Some((position, kind, id, value));
            }
        }
    }

    /// Moves the records written before the drain began, and the metadata, latency and tail
    /// changes the ring did not keep among them, into `pending`, as the one consumer. Records the
    /// producer writes meanwhile wait for the next drain, so that a drain under the lock ends.
    fn drain(&self, pending: &mut Pending) {
        let end = self.written.load(Ordering::Acquire);
        while let Some((position, kind, id, value)) = self.take(end) {
            self.queue_lost(pending, position);
            match decode(kind, id, value) {
                ParameterEvent::Value { id, normalized } => pending.push_value(id, normalized),
                event => pending.push(event),
            }
        }
        self.queue_lost(pending, end);
        let dropped = self.dropped.swap(0, Ordering::Acquire);
        pending.dropped = pending.dropped.saturating_add(dropped);
    }

    /// Queues the metadata, latency and tail changes the ring did not keep that came before the
    /// record at `position`, in their order.
    fn queue_lost(&self, pending: &mut Pending, position: usize) {
        let mut lost = [
            (&self.metadata_lost, ParameterEvent::MetadataChanged),
            (&self.latency_lost, ParameterEvent::LatencyChanged),
            (&self.tail_lost, ParameterEvent::TailChanged),
        ]
        .map(|(lost, event)| (lost.load(Ordering::Acquire), lost, event));
        lost.sort_by_key(|(at, ..)| *at);
        for (at, lost, event) in lost {
            if at != 0
                && at - 1 <= position
                && lost
                    .compare_exchange(at, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                pending.push(event);
            }
        }
    }
}

#[derive(Default)]
struct Shared {
    pending: Mutex<Pending>,
    ring: Ring,
}

/// A bounded producer queue shared by native callbacks and the owning main thread. The
/// processing thread records into a ring of its own, which the owning thread drains.
#[derive(Clone, Default)]
pub struct ParameterEventBuffer(Arc<Shared>);

impl std::fmt::Debug for ParameterEventBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParameterEventBuffer")
            .finish_non_exhaustive()
    }
}

impl ParameterEventBuffer {
    /// The pending queue, with what the processing thread recorded so far moved in.
    fn pending(&self) -> MutexGuard<'_, Pending> {
        let mut pending = self
            .0
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.0.ring.drain(&mut pending);
        pending
    }

    /// Merges a producer batch without hiding loss already reported by that producer.
    pub fn append(&self, batch: ParameterEventBatch) {
        let mut pending = self.pending();
        pending.dropped = pending.dropped.saturating_add(batch.dropped);
        pending.resync_required |= batch.resync_required;
        for event in batch.events {
            pending.push(event);
        }
    }

    /// Appends one notification, dropping the oldest on capacity overflow.
    pub fn record(&self, event: ParameterEvent) {
        self.pending().push(event);
    }

    /// Records a value the plugin reported for `id`, replacing the one queued for it when no
    /// gesture of `id` or metadata change came after: a meter that reports every block takes one
    /// record until the queue is drained, not one per block.
    pub fn record_value(&self, id: u64, normalized: f64) {
        self.pending().push_value(id, normalized);
    }

    /// Records `event` from the processing thread, without a lock or an allocation: a value as
    /// [`ParameterEventBuffer::record_value`] does, anything else as
    /// [`ParameterEventBuffer::record`] does, once the owning thread drains them. Until then the
    /// records wait in a ring of [`PARAMETER_EVENT_CAPACITY`]. A full ring replaces the value
    /// queued last for a value's ID when no gesture of that ID or metadata change came after it;
    /// otherwise it drops its oldest record, which the batch counts as lost and answers with a
    /// resync, but a metadata, latency or tail change in the way keeps its place. A record made
    /// while another thread records this way goes through the lock instead.
    pub fn record_from_processing(&self, event: ParameterEvent) {
        let ring = &self.0.ring;
        if ring.writing.swap(true, Ordering::Acquire) {
            match event {
                ParameterEvent::Value { id, normalized } => self.record_value(id, normalized),
                event => self.record(event),
            }
            return;
        }
        ring.write(&event);
        ring.writing.store(false, Ordering::Release);
    }

    /// Drains notifications and loss counters into an owned batch.
    pub fn take(&self) -> ParameterEventBatch {
        let mut pending = self.pending();
        let dropped = std::mem::take(&mut pending.dropped);
        ParameterEventBatch {
            events: pending.events.drain(..).collect(),
            resync_required: std::mem::take(&mut pending.resync_required) || dropped != 0,
            dropped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_queue_preserves_gestures_and_reports_lost_continuity() {
        let consumer = ParameterEventBuffer::default();
        let producer = consumer.clone();
        producer.record(ParameterEvent::BeginEdit { id: 3 });
        for id in 0..PARAMETER_EVENT_CAPACITY as u64 {
            producer.record(ParameterEvent::Value {
                id,
                normalized: 0.5,
            });
        }
        producer.record(ParameterEvent::EndEdit { id: 3 });
        let batch = consumer.take();
        assert_eq!(batch.events.len(), PARAMETER_EVENT_CAPACITY);
        assert_eq!(batch.dropped, 2);
        assert!(batch.resync_required);
        assert_eq!(
            batch.events.first(),
            Some(&ParameterEvent::Value {
                id: 1,
                normalized: 0.5
            })
        );
        assert_eq!(
            batch.events.last(),
            Some(&ParameterEvent::EndEdit { id: 3 })
        );
        assert_eq!(consumer.take(), ParameterEventBatch::default());
    }

    #[test]
    fn appending_preserves_upstream_loss_and_requery_requests() {
        let buffer = ParameterEventBuffer::default();
        buffer.append(ParameterEventBatch {
            events: vec![ParameterEvent::MetadataChanged],
            dropped: 4,
            resync_required: true,
        });
        buffer.append(ParameterEventBatch {
            events: vec![ParameterEvent::ValuesChanged],
            dropped: 0,
            resync_required: false,
        });
        let batch = buffer.take();
        assert_eq!(
            batch.events,
            vec![
                ParameterEvent::MetadataChanged,
                ParameterEvent::ValuesChanged
            ]
        );
        assert_eq!(batch.dropped, 4);
        assert!(batch.resync_required);
        buffer.append(ParameterEventBatch {
            events: Vec::new(),
            dropped: 0,
            resync_required: true,
        });
        assert!(buffer.take().resync_required);
    }

    #[test]
    fn a_metadata_change_outlives_a_flood_of_values() {
        let buffer = ParameterEventBuffer::default();
        buffer.record(ParameterEvent::MetadataChanged);
        for id in 0..2 * PARAMETER_EVENT_CAPACITY as u64 {
            buffer.record(ParameterEvent::Value {
                id,
                normalized: 0.5,
            });
        }
        buffer.record(ParameterEvent::MetadataChanged);
        let batch = buffer.take();
        assert_eq!(batch.events.len(), PARAMETER_EVENT_CAPACITY);
        assert_eq!(batch.events[0], ParameterEvent::MetadataChanged);
        assert_eq!(
            batch
                .events
                .iter()
                .filter(|event| **event == ParameterEvent::MetadataChanged)
                .count(),
            1
        );
        assert!(batch.resync_required);
    }

    #[test]
    fn latency_and_tail_changes_outlive_a_flood_of_values() {
        let buffer = ParameterEventBuffer::default();
        buffer.record(ParameterEvent::LatencyChanged);
        buffer.record(ParameterEvent::TailChanged);
        buffer.record(ParameterEvent::MetadataChanged);
        for id in 0..2 * PARAMETER_EVENT_CAPACITY as u64 {
            buffer.record(ParameterEvent::Value {
                id,
                normalized: 0.5,
            });
        }
        let batch = buffer.take();
        assert_eq!(batch.events.len(), PARAMETER_EVENT_CAPACITY);
        assert_eq!(
            batch.events[..3],
            [
                ParameterEvent::LatencyChanged,
                ParameterEvent::TailChanged,
                ParameterEvent::MetadataChanged
            ]
        );
        assert_eq!(
            batch.events[3],
            ParameterEvent::Value {
                id: PARAMETER_EVENT_CAPACITY as u64 + 3,
                normalized: 0.5
            }
        );
        assert!(batch.resync_required);
    }

    #[test]
    fn reported_values_replace_the_queued_one_up_to_a_gesture() {
        let buffer = ParameterEventBuffer::default();
        for normalized in [0.1, 0.2, 0.3] {
            buffer.record_value(7, normalized);
            buffer.record_value(8, normalized);
        }
        buffer.record(ParameterEvent::BeginEdit { id: 7 });
        buffer.record_value(7, 0.4);
        buffer.record_value(7, 0.5);
        let value = |id, normalized| ParameterEvent::Value { id, normalized };
        assert_eq!(
            buffer.take().events,
            [
                value(7, 0.3),
                value(8, 0.3),
                ParameterEvent::BeginEdit { id: 7 },
                value(7, 0.5)
            ]
        );
    }

    #[test]
    fn a_value_is_not_merged_across_a_metadata_change() {
        let buffer = ParameterEventBuffer::default();
        let value = |id, normalized| ParameterEvent::Value { id, normalized };
        buffer.record_value(7, 0.1);
        buffer.record(ParameterEvent::MetadataChanged);
        buffer.record_value(7, 0.2);
        assert_eq!(
            buffer.take().events,
            [
                value(7, 0.1),
                ParameterEvent::MetadataChanged,
                value(7, 0.2)
            ]
        );
    }

    #[test]
    fn a_latency_or_tail_change_already_queued_stands_for_later_ones() {
        let buffer = ParameterEventBuffer::default();
        buffer.record(ParameterEvent::LatencyChanged);
        buffer.record(ParameterEvent::TailChanged);
        for _ in 0..2 * PARAMETER_EVENT_CAPACITY {
            buffer.record_value(7, 0.5);
            buffer.record(ParameterEvent::LatencyChanged);
            buffer.record(ParameterEvent::TailChanged);
        }
        let batch = buffer.take();
        assert_eq!(
            batch.events,
            [
                ParameterEvent::LatencyChanged,
                ParameterEvent::TailChanged,
                ParameterEvent::Value {
                    id: 7,
                    normalized: 0.5
                }
            ]
        );
        assert_eq!(batch.dropped, 0);
        assert!(!batch.resync_required);
    }

    fn value(id: u64, normalized: f64) -> ParameterEvent {
        ParameterEvent::Value { id, normalized }
    }

    #[test]
    fn the_processing_thread_records_while_the_owning_thread_holds_the_lock() {
        let buffer = ParameterEventBuffer::default();
        let producer = buffer.clone();
        let held = buffer.0.pending.lock().unwrap();
        let (recorded, finished) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            producer.record_from_processing(ParameterEvent::BeginEdit { id: 7 });
            producer.record_from_processing(value(7, 0.5));
            recorded.send(()).unwrap();
        });
        finished
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the processing thread waited for the lock");
        drop(held);
        thread.join().unwrap();
        assert_eq!(
            buffer.take().events,
            [ParameterEvent::BeginEdit { id: 7 }, value(7, 0.5)]
        );
    }

    #[test]
    fn records_from_processing_keep_their_order_and_merges() {
        let buffer = ParameterEventBuffer::default();
        buffer.record_from_processing(value(7, 0.1));
        buffer.record(ParameterEvent::MetadataChanged);
        buffer.record_from_processing(value(7, 0.2));
        buffer.record_from_processing(value(7, 0.3));
        for _ in 0..3 {
            buffer.record_from_processing(ParameterEvent::LatencyChanged);
            buffer.record_from_processing(ParameterEvent::TailChanged);
            buffer.record_from_processing(ParameterEvent::ValuesChanged);
        }
        let batch = buffer.take();
        assert_eq!(
            batch.events,
            [
                value(7, 0.1),
                ParameterEvent::MetadataChanged,
                value(7, 0.3),
                ParameterEvent::LatencyChanged,
                ParameterEvent::TailChanged,
                ParameterEvent::ValuesChanged
            ]
        );
        assert!(!batch.resync_required);
        assert_eq!(buffer.take(), ParameterEventBatch::default());
    }

    #[test]
    fn records_taken_while_the_processing_thread_records_arrive_in_order_or_are_counted() {
        const RECORDS: u64 = 100_000;
        let buffer = ParameterEventBuffer::default();
        let producer = buffer.clone();
        let thread = std::thread::spawn(move || {
            for id in 0..RECORDS {
                producer.record_from_processing(ParameterEvent::BeginEdit { id });
            }
        });
        let mut ids = Vec::new();
        let mut dropped = 0;
        let mut take = |batch: ParameterEventBatch| {
            dropped += batch.dropped;
            ids.extend(batch.events.into_iter().map(|event| match event {
                ParameterEvent::BeginEdit { id } => id,
                other => panic!("unexpected {other:?}"),
            }));
        };
        while !thread.is_finished() {
            take(buffer.take());
        }
        thread.join().unwrap();
        take(buffer.take());
        assert!(ids.is_sorted_by(|a, b| a < b));
        assert_eq!(ids.len() as u64 + dropped, RECORDS);
    }

    #[test]
    fn a_full_ring_replaces_queued_values_and_drops_the_oldest_records() {
        let buffer = ParameterEventBuffer::default();
        buffer.record_from_processing(ParameterEvent::LatencyChanged);
        buffer.record_from_processing(ParameterEvent::TailChanged);
        for index in 2..PARAMETER_EVENT_CAPACITY as u64 {
            buffer.record_from_processing(value((index + 1) % 2, 0.25));
        }
        buffer.record_from_processing(value(1, 0.75));
        // Makes room by taking the latency change, then the tail change, which keep their places.
        buffer.record_from_processing(ParameterEvent::BeginEdit { id: 0 });
        buffer.record_from_processing(ParameterEvent::EndEdit { id: 0 });
        // Makes room by dropping the oldest value.
        buffer.record_from_processing(ParameterEvent::MetadataChanged);
        let batch = buffer.take();
        assert_eq!(
            batch.events,
            [
                ParameterEvent::LatencyChanged,
                ParameterEvent::TailChanged,
                value(0, 0.25),
                value(1, 0.75),
                ParameterEvent::BeginEdit { id: 0 },
                ParameterEvent::EndEdit { id: 0 },
                ParameterEvent::MetadataChanged,
            ]
        );
        assert_eq!(batch.dropped, 1);
        assert!(batch.resync_required);
        // Drained, the ring takes records again.
        buffer.record_from_processing(ParameterEvent::EndEdit { id: 0 });
        assert_eq!(buffer.take().events, [ParameterEvent::EndEdit { id: 0 }]);
    }

    #[test]
    fn a_ring_whose_oldest_record_is_still_being_taken_keeps_a_metadata_change_in_its_place() {
        let ring = Ring::default();
        for id in 0..PARAMETER_EVENT_CAPACITY as u64 - 1 {
            ring.write(&ParameterEvent::BeginEdit { id });
        }
        ring.write(&value(1, 0.25));
        // The consumer claimed the oldest record and has not freed its slot yet.
        ring.taken.store(1, Ordering::Release);
        ring.write(&ParameterEvent::MetadataChanged);
        // The value queued for ID 1 before the metadata change does not take this one, which
        // finds no room.
        ring.write(&value(1, 0.5));
        ring.record(0)
            .sequence
            .store(PARAMETER_EVENT_CAPACITY, Ordering::Release);
        let mut pending = Pending::default();
        ring.drain(&mut pending);
        let mut expected: Vec<_> = (1..PARAMETER_EVENT_CAPACITY as u64 - 1)
            .map(|id| ParameterEvent::BeginEdit { id })
            .collect();
        expected.extend([value(1, 0.25), ParameterEvent::MetadataChanged]);
        assert_eq!(Vec::from(pending.events), expected);
        assert_eq!(pending.dropped, 1);
    }

    #[test]
    fn a_take_stops_at_the_end_it_is_given() {
        let ring = Ring::default();
        ring.write(&ParameterEvent::BeginEdit { id: 1 });
        ring.write(&ParameterEvent::EndEdit { id: 1 });
        let taken = |end| ring.take(end).map(|(position, kind, ..)| (position, kind));
        assert_eq!(taken(1), Some((0, BEGIN_EDIT)));
        assert_eq!(taken(1), None);
        assert_eq!(taken(2), Some((1, END_EDIT)));
    }

    #[test]
    fn a_values_change_replaces_the_one_queued_before_it() {
        let buffer = ParameterEventBuffer::default();
        buffer.record(ParameterEvent::BeginEdit { id: 7 });
        for _ in 0..2 * PARAMETER_EVENT_CAPACITY {
            buffer.record_value(7, 0.5);
            buffer.record_value(8, 0.5);
            buffer.record(ParameterEvent::ValuesChanged);
        }
        buffer.record_value(7, 0.6);
        let batch = buffer.take();
        let value = |id, normalized| ParameterEvent::Value { id, normalized };
        assert_eq!(
            batch.events,
            [
                ParameterEvent::BeginEdit { id: 7 },
                value(7, 0.6),
                value(8, 0.5),
                ParameterEvent::ValuesChanged
            ]
        );
        assert_eq!(batch.dropped, 0);
    }
}
