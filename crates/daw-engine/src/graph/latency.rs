//! Path latency and delay-compensation bookkeeping for the track mixer.

use super::*;

impl PathLatencies {
    /// No latency anywhere: the starting point of every computation.
    pub(super) const EMPTY: Self = Self {
        arrival: [0; MAX_TRACKS],
        out_time: [0; MAX_TRACKS],
        out_delay: [0; MAX_TRACKS],
        send_delay: [[0; MAX_RETURNS]; MAX_TRACKS],
        sc_delay: [[0; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
        sc_main_delay: [[0; daw_core::MAX_TRACK_EFFECTS]; MAX_TRACKS],
        master: 0,
        capped: false,
    };
}

impl TrackMixer {
    /// Signal-path timing of every node this block (Plan 5.1 path model).
    ///
    /// `own` = instrument + insert latency (inserts only for buses; frozen
    /// renders already contain theirs). Nodes are visited in routing order
    /// (feeders before the bus they feed, senders before their returns):
    /// `out_time = arrival + own`, and a target's `arrival` is the latest
    /// `out_time` of anything feeding or sending into it. Every edge is
    /// then delayed by `arrival(target) - out_time(source)`, so all paths
    /// — nested groups, returns into groups, parallel tracks — line up
    /// sample-exactly, and the master sees them at `master`. Fixed-size,
    /// allocation-free; cycles (rejected upstream) are broken arbitrarily
    /// and only lose alignment, never safety.
    pub(super) fn path_latencies(&self) -> PathLatencies {
        if let Some(paths) = self.cached_path_latencies() {
            return *paths;
        }
        self.path_latencies_with_stale(self.last_render_frames)
    }

    /// [`Self::path_latencies`] with an explicit stale-tap amount instead
    /// of the last rendered sub-slice length. Offline export uses the
    /// zero-stale variant as its stable plug-in-latency measure: the
    /// stale term depends on render partitioning (which varies with
    /// event splits), so the *reported* path latency can flap between
    /// sub-slices without any plug-in changing its latency.
    pub(super) fn path_latencies_with_stale(&self, stale_frames: usize) -> PathLatencies {
        let count = self.channels.len().min(MAX_TRACKS);
        let mut paths = PathLatencies::EMPTY;
        let mut own_base = [0_u32; MAX_TRACKS];
        let mut target = [usize::MAX; MAX_TRACKS];
        let mut sends = [[usize::MAX; MAX_RETURNS]; MAX_TRACKS];
        let mut deps = [SlotMask::EMPTY; MAX_TRACKS];
        // Only buses can be edge targets: index them once (at most
        // MAX_RETURNS + MAX_GROUPS, plus slack) instead of scanning every
        // slot per edge.
        let mut buses = [(0_u64, 0_usize, false); 2 * (MAX_RETURNS + daw_core::MAX_GROUPS)];
        let mut bus_count = 0;
        for (idx, slot) in self.channels.iter().enumerate().take(count) {
            if slot.in_use && (slot.is_return || slot.is_group) && bus_count < buses.len() {
                buses[bus_count] = (slot.track_id, idx, slot.is_return);
                bus_count += 1;
            }
        }
        let bus_slot = |id: u64, want_return: bool| {
            if id == 0 {
                return None;
            }
            buses[..bus_count]
                .iter()
                .find(|&&(bus_id, _, is_return)| bus_id == id && (is_return || !want_return))
                .map(|&(_, idx, _)| idx)
        };
        for (idx, slot) in self.channels.iter().enumerate().take(count) {
            if !slot.in_use {
                continue;
            }
            if !slot.frozen {
                let (instrument, effects) =
                    self.clap_rack.track_latencies_hinted(slot.track_id, idx);
                let chain = if slot.is_return || slot.is_group {
                    effects
                } else {
                    instrument + effects
                };
                paths.capped |= chain > MAX_CHAIN_LATENCY;
                own_base[idx] = chain.min(MAX_CHAIN_LATENCY) as u32;
            }
            if slot.hardware_output.is_none()
                && let Some(bus) = bus_slot(slot.output_bus, false).filter(|&bus| bus != idx)
            {
                target[idx] = bus;
                deps[bus].insert(idx);
            }
            if !slot.is_return {
                for (send, &(id, _, _)) in slot.sends.iter().enumerate() {
                    if let Some(ret) = bus_slot(id, true).filter(|&ret| ret != idx) {
                        sends[idx][send] = ret;
                        deps[ret].insert(idx);
                    }
                }
            }
        }
        // Sidechain main-path extras feed back into `own` (a consumer
        // that must delay its main path for an early sidechain is a
        // later node for everyone downstream), so iterate the timing
        // computation to a fixed point (bounded; mutually dependent
        // sidechains settle within a few passes or keep the last pass).
        let mut own_extra = [0_u32; MAX_TRACKS];
        let in_use = |idx: usize| self.channels[idx].in_use;
        let total = (0..count).filter(|&idx| in_use(idx)).count();
        let any_sidechain = self.clap_rack.has_track_sidechain_sources();
        for _iteration in 0..6 {
            let mut own = [0_u32; MAX_TRACKS];
            for idx in 0..count {
                own[idx] = own_base[idx].saturating_add(own_extra[idx]);
            }
            paths.arrival = [0; MAX_TRACKS];
            paths.out_time = [0; MAX_TRACKS];
            paths.master = 0;
            // Kahn's order over slot masks (cycle: take the first remaining node).
            // Visits ready nodes in sweeps over the slots instead of
            // restarting the search after every node: the set of nodes
            // reachable before a cycle forces a choice does not depend on
            // visiting order, so the timings are the same, in O(n * depth).
            let mut visited = SlotMask::EMPTY;
            let mut visited_count = 0;
            let mut cursor = 0;
            let mut swept_without_progress = 0;
            while visited_count < total {
                let ready = cursor < count
                    && in_use(cursor)
                    && !visited.contains(cursor)
                    && deps[cursor].and_not(visited).is_empty();
                let idx = if ready {
                    swept_without_progress = 0;
                    cursor
                } else {
                    cursor += 1;
                    if cursor < count {
                        continue;
                    }
                    cursor = 0;
                    swept_without_progress += 1;
                    if swept_without_progress < 2 {
                        continue;
                    }
                    // A full sweep found nothing ready: a cycle. Take the
                    // first remaining node, as before.
                    swept_without_progress = 0;
                    let Some(first) = (0..count).find(|&i| in_use(i) && !visited.contains(i))
                    else {
                        break;
                    };
                    first
                };
                visited.insert(idx);
                visited_count += 1;
                let out = paths.arrival[idx].saturating_add(own[idx]);
                paths.out_time[idx] = out;
                if target[idx] != usize::MAX {
                    let bus = target[idx];
                    paths.arrival[bus] = paths.arrival[bus].max(out);
                } else {
                    paths.master = paths.master.max(out);
                }
                for &ret in &sends[idx] {
                    if ret != usize::MAX {
                        paths.arrival[ret] = paths.arrival[ret].max(out);
                    }
                }
            }
            if !any_sidechain {
                break;
            }
            // Per-insert sidechain alignment. Insert `fx` on slot `idx`
            // processes its main audio at
            // `arrival[idx] + prefix(fx) + main_extra`, while the source
            // tap sits at `out_time[src]` (plus the previous sub-slice
            // when the tap is stale: pass-0 consumer of a group/return
            // source, or a track sidechaining from itself — both read
            // last sub-slice's tap because the snapshot lands after the
            // inserts). The stale tap is *late*: its content emerges one
            // sub-slice after its timeline position, so re-timing is by
            // emergence time (`out_time + stale`), verified against the
            // same-pass reference by
            // `cross_pass_sidechain_impulse_alignment`. A positive
            // remainder delays the tap; a negative one grows the
            // main-path delay instead.
            let mut changed = false;
            for idx in 0..count {
                paths.sc_delay[idx] = [0; daw_core::MAX_TRACK_EFFECTS];
                paths.sc_main_delay[idx] = [0; daw_core::MAX_TRACK_EFFECTS];
                if !in_use(idx) || self.channels[idx].frozen {
                    continue;
                }
                let slot = &self.channels[idx];
                let cons_pass = u8::from(slot.is_return || slot.is_group);
                let mut main_extra: i64 = 0;
                let rack_slot = self.clap_rack.resolve_slot(slot.track_id, idx);
                for fx in 0..daw_core::MAX_TRACK_EFFECTS {
                    paths.sc_main_delay[idx][fx] = main_extra.max(0) as u32;
                    let source_id =
                        rack_slot.map_or(0, |rack| self.clap_rack.sidechain_source_in(rack, fx));
                    if source_id == 0 {
                        continue;
                    }
                    let Some(src_idx) = self
                        .channels
                        .iter()
                        .position(|c| c.in_use && c.track_id == source_id)
                    else {
                        continue;
                    };
                    let src_pass = u8::from(
                        self.channels[src_idx].is_return || self.channels[src_idx].is_group,
                    );
                    let stale = if src_idx == idx || (src_pass == 1 && cons_pass == 0) {
                        stale_frames as i64
                    } else {
                        0
                    };
                    let src_out = paths.out_time[src_idx] as i64 + stale;
                    let prefix = self.clap_rack.effect_input_latency(slot.track_id, fx) as i64;
                    let mut needed = paths.arrival[idx] as i64 + prefix + main_extra - src_out;
                    if needed < 0 {
                        main_extra += -needed;
                        paths.sc_main_delay[idx][fx] = main_extra.max(0) as u32;
                        needed = 0;
                    }
                    if needed > MAX_PATH_LATENCY as i64 {
                        paths.capped = true;
                        needed = MAX_PATH_LATENCY as i64;
                    }
                    paths.sc_delay[idx][fx] = needed as i32;
                }
                let total_extra = main_extra.max(0) as u32;
                if own_extra[idx] != total_extra {
                    own_extra[idx] = total_extra;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        if paths.master as usize > MAX_PATH_LATENCY {
            paths.capped = true;
        }
        // Hardware-direct outputs bypass the Master chain, so delay them by
        // the Master inserts' latency to keep every hardware pair aligned
        // with the final main output.
        let raw_master_latency = self.clap_rack.master_latency();
        if raw_master_latency > MAX_CHAIN_LATENCY {
            paths.capped = true;
        }
        let master_tail = raw_master_latency.min(MAX_CHAIN_LATENCY) as u32;
        let clamp = |frames: u32, capped: &mut bool| {
            if frames as usize > MAX_OUTPUT_DELAY {
                *capped = true;
                MAX_OUTPUT_DELAY as u32
            } else {
                frames
            }
        };
        for idx in 0..count {
            if !in_use(idx) {
                continue;
            }
            let direct = self.channels[idx].hardware_output.is_some();
            let reach = if target[idx] == usize::MAX {
                paths
                    .master
                    .saturating_add(if direct { master_tail } else { 0 })
            } else {
                paths.arrival[target[idx]]
            };
            let out = paths.out_time[idx];
            paths.out_delay[idx] = clamp(reach.saturating_sub(out), &mut paths.capped);
            for (send, &ret) in sends[idx].iter().enumerate() {
                if ret != usize::MAX {
                    paths.send_delay[idx][send] =
                        clamp(paths.arrival[ret].saturating_sub(out), &mut paths.capped);
                }
            }
        }
        paths.master = paths.master.min(MAX_PATH_LATENCY as u32);
        paths
    }

    /// Whether some plug-in chain or path is longer than the mixer can
    /// compensate for.
    pub(super) fn latency_capped(&self) -> bool {
        self.cached_path_latencies()
            .map_or_else(|| self.path_latencies().capped, |paths| paths.capped)
    }

    /// Plug-in latency of the mix up to the master bus (every path arrives
    /// there at this offset).
    pub(super) fn total_latency(&self) -> usize {
        self.cached_path_latencies()
            .map_or_else(|| self.path_latencies().master, |paths| paths.master) as usize
    }

    /// Master-bus insert latency, clamped to the compensation limit.
    pub(super) fn master_latency(&self) -> usize {
        self.clap_rack.master_latency().min(MAX_CHAIN_LATENCY)
    }

    pub(super) fn master_latency_capped(&self) -> bool {
        self.clap_rack.master_latency() > MAX_CHAIN_LATENCY
    }
}
