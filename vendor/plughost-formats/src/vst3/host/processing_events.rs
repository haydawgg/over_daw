//! Prepared COM queues share bounded point storage instead of allocating per parameter/block.
//! The plugin reaches the storage through its callbacks without an OS lock. A callback waits while
//! another of the plugin's callbacks holds the storage, and fails (`kResultFalse`, a count of 0 or
//! no queue) while the host fills or reads it, which happens outside `process`.
use super::*;
use crate::exclusive::{Claim, Exclusive};
use crate::vst3::errors::Vst3Error;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

#[derive(Clone, Copy)]
struct Point {
    queue: usize,
    offset: i32,
    value: f64,
    /// When the point was added, which decides between points at the same offset.
    order: u32,
}
struct Points {
    /// In queue and offset order once sorted.
    values: Vec<Point>,
    limit: usize,
    /// Each queue keeps only its latest point, as JUCE's output queues do, so a plugin that
    /// reports many points (meters) never exhausts the storage.
    latest_only: bool,
    /// False after the host appended points out of order.
    sorted: bool,
    next_order: u32,
}

impl Points {
    fn push(&mut self, slot: usize, offset: i32, value: f64) {
        if self.values.len() == self.limit {
            return;
        }
        if self
            .values
            .last()
            .is_some_and(|last| (last.queue, last.offset) >= (slot, offset))
        {
            self.sorted = false;
        }
        let point = self.point(slot, offset, value);
        self.values.push(point);
    }
    /// Puts the points in queue and offset order. Of points at the same offset of a queue, the
    /// one added last stays. The unstable sort does not allocate.
    fn sort(&mut self) {
        if self.sorted {
            return;
        }
        let values = &mut self.values;
        values.sort_unstable_by_key(|point| (point.queue, point.offset, point.order));
        let mut kept = 0;
        for index in 0..values.len() {
            let point = values[index];
            if values
                .get(index + 1)
                .is_none_or(|next| (next.queue, next.offset) != (point.queue, point.offset))
            {
                values[kept] = point;
                kept += 1;
            }
        }
        values.truncate(kept);
        self.sorted = true;
    }

    /// Adds a point to queue `slot`, replacing one at the same offset, or the queue's point when
    /// it keeps only its latest, and returns its index in the queue; `None` when the storage is
    /// full.
    fn add(&mut self, slot: usize, offset: i32, value: f64) -> Option<usize> {
        self.sort();
        let start = self.values.partition_point(|point| point.queue < slot);
        let at = self
            .values
            .partition_point(|point| (point.queue, point.offset) < (slot, offset));
        if self.latest_only && at > start {
            self.values[start] = self.point(slot, offset, value);
            return Some(0);
        }
        let latest_only = self.latest_only;
        if let Some(point) = self.values.get_mut(at)
            && point.queue == slot
            && (point.offset == offset || latest_only)
        {
            point.offset = offset;
            point.value = value;
        } else {
            if self.values.len() == self.limit {
                return None;
            }
            let point = self.point(slot, offset, value);
            self.values.insert(at, point);
        }
        Some(at - start)
    }

    fn point(&mut self, queue: usize, offset: i32, value: f64) -> Point {
        let order = self.next_order;
        self.next_order += 1;
        Point {
            queue,
            offset,
            value,
            order,
        }
    }
}
struct ParamValueQueue {
    id: AtomicU32,
    slot: usize,
    points: Arc<Exclusive<Points>>,
}
impl Class for ParamValueQueue {
    type Interfaces = (IParamValueQueue,);
}
impl IParamValueQueueTrait for ParamValueQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        let _audit = plughost_core::audit::callback();
        self.id.load(Ordering::Relaxed)
    }
    unsafe fn getPointCount(&self) -> int32 {
        let _audit = plughost_core::audit::callback();
        let Some(mut points) = self.points.claim_as_callback() else {
            return 0;
        };
        points.sort();
        let start = points
            .values
            .partition_point(|point| point.queue < self.slot);
        let end = points
            .values
            .partition_point(|point| point.queue <= self.slot);
        (end - start) as i32
    }
    unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        let _audit = plughost_core::audit::callback();
        if index < 0 || offset.is_null() || value.is_null() {
            return kInvalidArgument;
        }
        let Some(mut points) = self.points.claim_as_callback() else {
            return kResultFalse;
        };
        points.sort();
        let start = points
            .values
            .partition_point(|point| point.queue < self.slot);
        match points.values.get(start + index as usize) {
            Some(point) if point.queue == self.slot => {
                // SAFETY: `offset` and `value` are not null, checked above, and point to the
                // caller's results.
                unsafe {
                    *offset = point.offset;
                    *value = point.value;
                }
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn addPoint(&self, offset: int32, value: ParamValue, index: *mut int32) -> tresult {
        let _audit = plughost_core::audit::callback();
        let Some(mut points) = self.points.claim_as_callback() else {
            return kResultFalse;
        };
        let Some(at) = points.add(self.slot, offset, value) else {
            return kResultFalse;
        };
        if !index.is_null() {
            // SAFETY: `index` is not null, checked here, and points to the caller's result.
            unsafe {
                *index = at as i32;
            }
        }
        kResultOk
    }
}

pub(crate) struct ParameterChanges {
    queues: Vec<ComWrapper<ParamValueQueue>>,
    used: Exclusive<Used>,
    points: Arc<Exclusive<Points>>,
}

/// The queues in use, by parameter.
struct Used {
    count: usize,
    slots: HashMap<ParamID, usize>,
}
impl Used {
    fn slot(&mut self, queues: &[ComWrapper<ParamValueQueue>], id: ParamID) -> Option<usize> {
        if let Some(&slot) = self.slots.get(&id) {
            return Some(slot);
        }
        if self.count == queues.len() {
            return None;
        }
        let slot = self.count;
        queues[slot].id.store(id, Ordering::Relaxed);
        self.slots.insert(id, slot);
        self.count += 1;
        Some(slot)
    }
}

/// Claims the queues only while the host assembles a block. Drop before calling the plugin, whose
/// callbacks fail meanwhile.
pub(crate) struct ParameterInput<'a> {
    queues: &'a [ComWrapper<ParamValueQueue>],
    used: Claim<'a, Used>,
    points: Claim<'a, Points>,
}
impl ParameterInput<'_> {
    pub fn slot(&mut self, id: ParamID) -> Option<usize> {
        self.used.slot(self.queues, id)
    }
    pub fn push_at(&mut self, slot: usize, offset: i32, value: f64) {
        self.points.push(slot, offset, value);
    }
    pub fn push(&mut self, id: ParamID, offset: i32, value: f64) -> Option<usize> {
        let slot = self.slot(id)?;
        self.push_at(slot, offset, value);
        Some(slot)
    }
}
impl Class for ParameterChanges {
    type Interfaces = (IParameterChanges,);
}
impl ParameterChanges {
    /// Input changes: up to `queue_limit` parameters and `point_limit` points in all.
    pub fn new(queue_limit: usize, point_limit: usize) -> Result<Self, Vst3Error> {
        Self::with_storage(queue_limit, point_limit, false)
    }

    /// Output changes: the latest point of up to `queue_limit` parameters. Parameters beyond the
    /// limit get no queue, which the plugin sees as a failed `addParameterData`.
    pub fn latest(queue_limit: usize) -> Result<Self, Vst3Error> {
        Self::with_storage(queue_limit, queue_limit, true)
    }

    fn with_storage(
        queue_limit: usize,
        point_limit: usize,
        latest_only: bool,
    ) -> Result<Self, Vst3Error> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(point_limit)
            .map_err(|_| Vst3Error::EventStorage)?;
        let points = Arc::new(Exclusive::new(Points {
            values,
            limit: point_limit,
            latest_only,
            sorted: true,
            next_order: 0,
        }));
        let mut slots = HashMap::new();
        slots
            .try_reserve(queue_limit)
            .map_err(|_| Vst3Error::EventStorage)?;
        let mut queues = Vec::new();
        queues
            .try_reserve_exact(queue_limit)
            .map_err(|_| Vst3Error::EventStorage)?;
        for slot in 0..queue_limit {
            queues.push(ComWrapper::new(ParamValueQueue {
                id: AtomicU32::new(0),
                slot,
                points: Arc::clone(&points),
            }));
        }
        Ok(Self {
            queues,
            used: Exclusive::new(Used { count: 0, slots }),
            points,
        })
    }
    pub fn clear(&self) {
        let mut used = self.used.claim_as_host();
        used.count = 0;
        used.slots.clear();
        let mut points = self.points.claim_as_host();
        points.values.clear();
        points.sorted = true;
        points.next_order = 0;
    }
    pub fn begin_input(&self) -> ParameterInput<'_> {
        let mut used = self.used.claim_as_host();
        used.count = 0;
        used.slots.clear();
        let mut points = self.points.claim_as_host();
        debug_assert!(!points.latest_only);
        points.values.clear();
        points.sorted = true;
        points.next_order = 0;
        ParameterInput {
            queues: &self.queues,
            used,
            points,
        }
    }
    /// Adds the host's point. Points are appended and put in order when first read, so a block's
    /// points cost the same in any order; a point beyond the storage is dropped.
    pub fn push(&self, id: ParamID, offset: i32, value: f64) {
        let Some(slot) = self.slot(id) else {
            return;
        };
        let mut points = self.points.claim_as_host();
        if points.latest_only {
            points.add(slot, offset, value);
            return;
        }
        points.push(slot, offset, value);
    }
    /// The queue of parameter `id`, taken from the unused ones for a new parameter.
    fn slot(&self, id: ParamID) -> Option<usize> {
        self.used.claim_as_host().slot(&self.queues, id)
    }
    /// Calls `each` with every queue's parameter and last value.
    pub fn each_last_value(&self, mut each: impl FnMut(ParamID, ParamValue)) {
        let mut points = self.points.claim_as_host();
        points.sort();
        for (index, point) in points.values.iter().enumerate() {
            if points
                .values
                .get(index + 1)
                .is_none_or(|next| next.queue != point.queue)
            {
                each(
                    self.queues[point.queue].id.load(Ordering::Relaxed),
                    point.value,
                );
            }
        }
    }
    pub fn ptr(changes: &ComWrapper<Self>) -> *mut IParameterChanges {
        changes
            .as_com_ref::<IParameterChanges>()
            .map_or(std::ptr::null_mut(), |c| c.as_ptr())
    }
}
impl IParameterChangesTrait for ParameterChanges {
    unsafe fn getParameterCount(&self) -> int32 {
        let _audit = plughost_core::audit::callback();
        self.used
            .claim_as_callback()
            .map_or(0, |used| used.count as i32)
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        let _audit = plughost_core::audit::callback();
        let Some(used) = self.used.claim_as_callback().map(|used| used.count) else {
            return std::ptr::null_mut();
        };
        if index < 0 || index as usize >= used {
            return std::ptr::null_mut();
        }
        self.queues[index as usize]
            .as_com_ref::<IParamValueQueue>()
            .map_or(std::ptr::null_mut(), |q| q.as_ptr())
    }
    unsafe fn addParameterData(
        &self,
        id: *const ParamID,
        index: *mut int32,
    ) -> *mut IParamValueQueue {
        let _audit = plughost_core::audit::callback();
        if id.is_null() {
            return std::ptr::null_mut();
        }
        let Some(mut used) = self.used.claim_as_callback() else {
            return std::ptr::null_mut();
        };
        // SAFETY: `id` is not null, checked above, and points to the caller's parameter ID.
        let Some(slot) = used.slot(&self.queues, unsafe { *id }) else {
            return std::ptr::null_mut();
        };
        drop(used);
        if !index.is_null() {
            // SAFETY: `index` is not null, checked here, and points to the caller's result.
            unsafe {
                *index = slot as i32;
            }
        }
        self.queues[slot]
            .as_com_ref::<IParamValueQueue>()
            .map_or(std::ptr::null_mut(), |q| q.as_ptr())
    }
}

/// Input events for one block, which the host keeps within the limit.
pub(crate) struct EventList {
    events: Exclusive<Vec<Event>>,
    limit: usize,
}
impl Class for EventList {
    type Interfaces = (IEventList,);
}
impl EventList {
    pub fn new(limit: usize) -> Result<Self, Vst3Error> {
        let mut events = Vec::new();
        events
            .try_reserve_exact(limit)
            .map_err(|_| Vst3Error::EventStorage)?;
        Ok(Self {
            events: Exclusive::new(events),
            limit,
        })
    }
    pub fn clear(&self) {
        self.events.claim_as_host().clear();
    }
    pub fn limit(&self) -> usize {
        self.limit
    }
    /// Adds the host's event; an event beyond the limit is dropped.
    pub fn push(&self, event: Event) {
        let mut events = self.events.claim_as_host();
        if events.len() < self.limit {
            events.push(event);
        }
    }
    pub fn ptr(list: &ComWrapper<Self>) -> *mut IEventList {
        list.as_com_ref::<IEventList>()
            .map_or(std::ptr::null_mut(), |l| l.as_ptr())
    }
}
impl IEventListTrait for EventList {
    unsafe fn getEventCount(&self) -> int32 {
        let _audit = plughost_core::audit::callback();
        self.events
            .claim_as_callback()
            .map_or(0, |events| events.len() as i32)
    }
    unsafe fn getEvent(&self, index: int32, event: *mut Event) -> tresult {
        let _audit = plughost_core::audit::callback();
        let Some(events) = self.events.claim_as_callback() else {
            return kResultFalse;
        };
        match events.get(index as usize) {
            Some(value) if !event.is_null() => {
                // SAFETY: `event` is not null, checked here, and points to the caller's Event.
                unsafe {
                    *event = *value;
                }
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn addEvent(&self, event: *mut Event) -> tresult {
        let _audit = plughost_core::audit::callback();
        if event.is_null() {
            return kInvalidArgument;
        }
        let Some(mut events) = self.events.claim_as_callback() else {
            return kResultFalse;
        };
        if events.len() == self.limit {
            return kResultFalse;
        }
        // SAFETY: `event` is not null, checked above, and points to the caller's Event.
        events.push(unsafe { *event });
        kResultOk
    }
}

#[cfg(test)]
#[path = "processing_events_tests.rs"]
mod tests;
