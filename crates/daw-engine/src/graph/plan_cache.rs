//! The mixer's routing plan (path latencies and render order), cached for
//! one audio callback.
//!
//! Both are pure functions of routing, sidechain wiring and plug-in
//! latencies. Routing only changes when commands are drained at the top of
//! a callback (or when automation adds a send, which invalidates the cache
//! below), so recomputing them for every sub-chunk, control block and
//! telemetry read repeated the same O(tracks²) work several times per
//! callback. A plug-in whose latency changes mid-callback (a crash or a
//! failed start) is picked up at the next callback instead of the next
//! sub-chunk, which is the same block granularity latency changes already
//! have.
//!
//! The cache is only consulted while the engine marks a callback as live.
//! Outside one (tests, offline helpers poking the mixer directly) every
//! query recomputes, so a direct state change is never answered stale.

use super::*;

pub(super) struct PlanCache {
    live: bool,
    /// Path latencies for `paths_stale` frames of stale sidechain tap.
    /// Boxed: the struct is ~26 KB and lives for the engine's lifetime.
    paths: Box<PathLatencies>,
    paths_stale: Option<usize>,
    /// Render order per pass, with its length.
    orders: Box<[([usize; MAX_TRACKS], usize); 2]>,
    orders_valid: [bool; 2],
}

impl PlanCache {
    pub(super) fn new() -> Self {
        Self {
            live: false,
            paths: Box::new(PathLatencies::EMPTY),
            paths_stale: None,
            orders: Box::new([([0; MAX_TRACKS], 0); 2]),
            orders_valid: [false; 2],
        }
    }

    /// Starts a callback: commands have been drained, so the plan is
    /// recomputed on first use and then reused until [`Self::end`].
    pub(super) fn begin(&mut self) {
        self.invalidate();
        self.live = true;
    }

    /// Ends a callback; later queries recompute until the next `begin`.
    pub(super) fn end(&mut self) {
        self.live = false;
        self.invalidate();
    }

    /// Forgets the cached plan (routing changed mid-callback).
    pub(super) fn invalidate(&mut self) {
        self.paths_stale = None;
        self.orders_valid = [false; 2];
    }

    fn paths_for(&self, stale_frames: usize) -> Option<&PathLatencies> {
        (self.live && self.paths_stale == Some(stale_frames)).then_some(&*self.paths)
    }
}

impl TrackMixer {
    /// Path latencies for the next sub-chunk, from the callback cache when
    /// it is current (see the module docs).
    pub(super) fn chunk_path_latencies(&mut self) -> PathLatencies {
        let stale = self.last_render_frames;
        if !self.plan.live {
            return self.path_latencies_with_stale(stale);
        }
        if self.plan.paths_stale != Some(stale) {
            *self.plan.paths = self.path_latencies_with_stale(stale);
            self.plan.paths_stale = Some(stale);
        }
        *self.plan.paths
    }

    /// The cached path latencies for the current stale amount, if any.
    pub(super) fn cached_path_latencies(&self) -> Option<&PathLatencies> {
        self.plan.paths_for(self.last_render_frames)
    }

    /// Makes `pass`'s render order current and returns its length; read the
    /// slots back with [`Self::render_order_at`].
    pub(super) fn refresh_render_order(&mut self, pass: u8) -> usize {
        let pass = usize::from(pass.min(1));
        if !(self.plan.live && self.plan.orders_valid[pass]) {
            self.plan.orders[pass] = self.pass_render_order(pass as u8);
            self.plan.orders_valid[pass] = self.plan.live;
        }
        self.plan.orders[pass].1
    }

    pub(super) fn render_order_at(&self, pass: u8, position: usize) -> usize {
        self.plan.orders[usize::from(pass.min(1))].0[position]
    }
}
