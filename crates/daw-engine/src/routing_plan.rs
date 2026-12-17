//! Compiled routing plan (Plan 5.1, phase 1): the latency maths and
//! topological order the live mixer will eventually walk as a flat
//! `[PlanStep]` array, compiled and tested off the audio thread.
//!
//! The live engine does **not** execute this plan yet. It ships behind
//! tests so the golden corpus can null-diff against the current walk
//! before any flip (see `audit/DESIGN-routing-plan.md`). Steps are keyed
//! by track ID; engine slot indices are caller-supplied inputs because
//! slots are first-free and cannot be re-derived from the project alone
//! after delete/add churn.

use daw_core::{MAX_RETURNS, MAX_TRACKS, TrackKind};

/// Per-edge compensation cap, matching the live mixer's chain budget.
/// Matches `graph::MAX_PATH_LATENCY` (`2 * MAX_CHAIN_LATENCY` = 65 536) so
/// the live mixer and the off-thread routing-plan compiler clamp at the
/// same point instead of disagreeing on deeply nested paths.
pub const MAX_COMPENSATION_DELAY: u32 = 65_536;
pub const NO_DELAY_POOL_SLOT: u16 = u16::MAX;

/// Sidechain sources tracked per node (instrument plus insert slots).
pub const MAX_SIDECHAIN_SOURCES: usize = 1 + daw_core::MAX_TRACK_EFFECTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanTarget {
    Master,
    /// Direct stereo hardware output pair, aligned with the pre-master timeline.
    Hardware(u8),
    TrackSlot(u16),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanSend {
    pub return_id: u64,
    pub target_slot: u16,
    pub base_level: f32,
    pub pre_fader: bool,
    pub delay_frames: u32,
    pub delay_pool_slot: u16,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanStep {
    pub track_id: u64,
    pub track_slot: u16,
    pub kind: TrackKind,
    pub own_latency_frames: u32,
    pub arrival_latency_frames: u32,
    pub out_latency_frames: u32,
    pub output_target: PlanTarget,
    pub output_delay_frames: u32,
    pub sends: [Option<PlanSend>; MAX_RETURNS],
    pub send_count: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SendDelayKey {
    pub source_track_id: u64,
    pub return_id: u64,
    pub required_frames: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoutingPlan {
    pub steps: Box<[PlanStep]>,
    pub send_delays: Box<[SendDelayKey]>,
    pub master_arrival_frames: u32,
    pub latency_capped: bool,
}

impl Default for RoutingPlan {
    fn default() -> Self {
        Self {
            steps: Box::new([]),
            send_delays: Box::new([]),
            master_arrival_frames: 0,
            latency_capped: false,
        }
    }
}

/// One node's compile-time inputs. `track_slot` is the engine channel
/// slot resolved by the caller; `own_latency_frames` comes from the
/// engine's per-track latency readback (the only place it exists).
#[derive(Debug, Clone, Copy)]
pub struct TrackRoutingInput {
    pub track_id: u64,
    pub track_slot: u16,
    pub kind: TrackKind,
    pub output_bus: Option<u64>,
    pub hardware_output: Option<u8>,
    pub sends: [(u64, f32, bool); MAX_RETURNS],
    pub own_latency_frames: u32,
    pub sidechain_sources: [Option<u64>; MAX_SIDECHAIN_SOURCES],
}

impl TrackRoutingInput {
    #[must_use]
    pub fn new(
        track_id: u64,
        track_slot: u16,
        kind: TrackKind,
        output_bus: Option<u64>,
        own_latency_frames: u32,
    ) -> Self {
        Self {
            track_id,
            track_slot,
            kind,
            output_bus,
            hardware_output: None,
            sends: [(0, 0.0, false); MAX_RETURNS],
            own_latency_frames,
            sidechain_sources: [None; MAX_SIDECHAIN_SOURCES],
        }
    }
}

/// Builds compiler inputs from a project. `slots` maps track ID to engine
/// slot; `latencies` maps track ID to own (instrument + inserts) latency.
/// Tracks missing from `slots` are skipped; missing latency reads as 0.
#[must_use]
pub fn routing_inputs_from_project(
    project: &daw_core::Project,
    slots: &[(u64, u16)],
    latencies: &[(u64, u32)],
) -> Vec<TrackRoutingInput> {
    let slot_of = |id: u64| {
        slots
            .iter()
            .find(|(track, _)| *track == id)
            .map(|(_, slot)| *slot)
    };
    let latency_of = |id: u64| {
        latencies
            .iter()
            .find(|(track, _)| *track == id)
            .map_or(0, |(_, frames)| *frames)
    };
    let mut inputs = Vec::new();
    for track in &project.tracks {
        let track = &**track;
        let Some(track_slot) = slot_of(track.id) else {
            continue;
        };
        let (kind, output_bus, hardware_output, sends) = track.routing();
        let mut input =
            TrackRoutingInput::new(track.id, track_slot, kind, output_bus, latency_of(track.id));
        input.hardware_output = hardware_output;
        input.sends = sends;
        let mut sources = [None; MAX_SIDECHAIN_SOURCES];
        let mut count = 0_usize;
        let mut push_source = |id: Option<u64>| {
            if count < sources.len() {
                sources[count] = id;
                count += 1;
            }
        };
        if let Some(cfg) = &track.clap_instrument {
            push_source(cfg.sidechain_track_id);
        }
        for cfg in &track.clap_effects {
            push_source(cfg.sidechain_track_id);
        }
        input.sidechain_sources = sources;
        inputs.push(input);
    }
    inputs
}

/// Compiles `nodes` into a routing plan. Hard edges (output bus + sends)
/// define both the topological order and the latency walk; sidechain taps
/// add order-only edges (source renders before consumer, no latency).
///
/// A hard cycle (only reachable from a corrupt/hand-edited project: the
/// model setters reject cycles) breaks deterministically instead of
/// failing: remaining nodes append in track-ID order and back-edges
/// contribute no arrival latency, so a plan always exists and the engine
/// never falls silent on first load.
#[must_use]
pub fn compile_routing_plan(nodes: &[TrackRoutingInput]) -> RoutingPlan {
    let n = nodes.len().min(MAX_TRACKS);
    if n == 0 {
        return RoutingPlan::default();
    }
    let find_idx = |id: u64| nodes[..n].iter().position(|node| node.track_id == id);
    let mut hard_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut hard_in: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (u, node) in nodes[..n].iter().enumerate() {
        if node.hardware_output.is_none()
            && let Some(bus_id) = node.output_bus
            && let Some(v) = find_idx(bus_id)
            && v != u
        {
            hard_adj[u].push(v);
            hard_in[v].push(u);
        }
        for &(return_id, _level, _pre) in &node.sends {
            if return_id != 0
                && let Some(v) = find_idx(return_id)
                && v != u
                && !hard_adj[u].contains(&v)
            {
                hard_adj[u].push(v);
                hard_in[v].push(u);
            }
        }
    }
    let mut topo_adj = hard_adj.clone();
    fn reaches(adj: &[Vec<usize>], from: usize, goal: usize) -> bool {
        let mut stack = vec![from];
        let mut visited = [false; MAX_TRACKS];
        while let Some(cur) = stack.pop() {
            if cur == goal {
                return true;
            }
            if visited[cur] {
                continue;
            }
            visited[cur] = true;
            for &next in &adj[cur] {
                stack.push(next);
            }
        }
        false
    }
    for (consumer, node) in nodes[..n].iter().enumerate() {
        for sc_id in node.sidechain_sources.into_iter().flatten() {
            if let Some(src) = find_idx(sc_id)
                && src != consumer
                && !topo_adj[src].contains(&consumer)
                && !reaches(&topo_adj, consumer, src)
            {
                topo_adj[src].push(consumer);
            }
        }
    }
    let mut in_degree = [0_usize; MAX_TRACKS];
    for edges in &topo_adj {
        for &v in edges {
            in_degree[v] += 1;
        }
    }
    let mut order = Vec::with_capacity(n);
    let mut ready: Vec<usize> = (0..n).filter(|&i| in_degree[i] == 0).collect();
    while !ready.is_empty() {
        ready.sort_unstable();
        let u = ready.remove(0);
        order.push(u);
        for &v in &topo_adj[u] {
            in_degree[v] -= 1;
            if in_degree[v] == 0 {
                ready.push(v);
            }
        }
    }
    if order.len() != n {
        // Cycle-break fallback: append the rest in track-ID order. Back
        // edges are ignored below because arrival only reads preds that
        // precede a node in this order.
        let mut rest: Vec<usize> = (0..n).filter(|i| !order.contains(i)).collect();
        rest.sort_by_key(|&i| nodes[i].track_id);
        order.extend(rest);
    }
    let position: Vec<usize> = {
        let mut pos = vec![usize::MAX; n];
        for (index, &node_index) in order.iter().enumerate() {
            pos[node_index] = index;
        }
        pos
    };
    let mut arrival = [0_u32; MAX_TRACKS];
    let mut out_lat = [0_u32; MAX_TRACKS];
    let mut latency_capped = false;
    // Match the live mixer's per-chain cap: a single node/chain longer than
    // MAX_CHAIN_LATENCY clamps to that budget and reports capped.
    let max_chain_latency = MAX_COMPENSATION_DELAY / 2;
    for &u in &order {
        let mut max_in = 0_u32;
        for &pred in &hard_in[u] {
            if position[pred] < position[u] {
                max_in = max_in.max(out_lat[pred]);
            }
        }
        arrival[u] = max_in;
        let mut own = nodes[u].own_latency_frames;
        if own > max_chain_latency {
            own = max_chain_latency;
            latency_capped = true;
        }
        out_lat[u] = max_in.saturating_add(own);
    }
    let mut master_arrival = 0_u32;
    for &u in &order {
        if nodes[u].hardware_output.is_some() || nodes[u].output_bus.and_then(find_idx).is_none() {
            master_arrival = master_arrival.max(out_lat[u]);
        }
    }
    if master_arrival > MAX_COMPENSATION_DELAY {
        master_arrival = MAX_COMPENSATION_DELAY;
        latency_capped = true;
    }
    let mut clamp_delay = |raw: u32| -> u32 {
        if raw > MAX_COMPENSATION_DELAY {
            latency_capped = true;
            MAX_COMPENSATION_DELAY
        } else {
            raw
        }
    };
    let mut steps = Vec::with_capacity(n);
    let mut send_delays: Vec<SendDelayKey> = Vec::new();
    for &u in &order {
        let node = &nodes[u];
        let (output_target, raw_out_delay) =
            match (node.hardware_output, node.output_bus.and_then(find_idx)) {
                (Some(pair), _) => (
                    PlanTarget::Hardware(pair),
                    master_arrival.saturating_sub(out_lat[u]),
                ),
                (None, Some(v)) => (
                    PlanTarget::TrackSlot(nodes[v].track_slot),
                    arrival[v].saturating_sub(out_lat[u]),
                ),
                (None, None) => (
                    PlanTarget::Master,
                    master_arrival.saturating_sub(out_lat[u]),
                ),
            };
        let output_delay_frames = clamp_delay(raw_out_delay);
        let mut sends = [None; MAX_RETURNS];
        let mut send_count = 0_u8;
        for &(return_id, base_level, pre_fader) in &node.sends {
            if return_id == 0 {
                continue;
            }
            let Some(v) = find_idx(return_id) else {
                continue;
            };
            if v == u || usize::from(send_count) >= MAX_RETURNS {
                continue;
            }
            let delay_frames = clamp_delay(arrival[v].saturating_sub(out_lat[u]));
            let delay_pool_slot = if delay_frames > 0 {
                let slot = u16::try_from(send_delays.len()).unwrap_or(NO_DELAY_POOL_SLOT);
                if slot != NO_DELAY_POOL_SLOT {
                    send_delays.push(SendDelayKey {
                        source_track_id: node.track_id,
                        return_id,
                        required_frames: delay_frames,
                    });
                }
                slot
            } else {
                NO_DELAY_POOL_SLOT
            };
            sends[usize::from(send_count)] = Some(PlanSend {
                return_id,
                target_slot: nodes[v].track_slot,
                base_level,
                pre_fader,
                delay_frames,
                delay_pool_slot,
            });
            send_count += 1;
        }
        steps.push(PlanStep {
            track_id: node.track_id,
            track_slot: node.track_slot,
            kind: node.kind,
            own_latency_frames: node.own_latency_frames,
            arrival_latency_frames: arrival[u],
            out_latency_frames: out_lat[u],
            output_target,
            output_delay_frames,
            sends,
            send_count,
        });
    }
    RoutingPlan {
        steps: steps.into_boxed_slice(),
        send_delays: send_delays.into_boxed_slice(),
        master_arrival_frames: master_arrival,
        latency_capped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(
        id: u64,
        slot: u16,
        kind: TrackKind,
        bus: Option<u64>,
        latency: u32,
    ) -> TrackRoutingInput {
        TrackRoutingInput::new(id, slot, kind, bus, latency)
    }

    fn step(plan: &RoutingPlan, id: u64) -> &PlanStep {
        plan.steps.iter().find(|s| s.track_id == id).unwrap()
    }

    #[test]
    fn latent_group_delays_dry_path_to_match_return_path() {
        // Track -> send -> Return -> Group(latent 1000) -> Master, plus
        // Track -> Master dry. Master arrival is 1000 and the dry path
        // is delayed to meet it; the send needs no delay.
        let mut t1 = node(1, 0, TrackKind::Instrument, None, 0);
        t1.sends[0] = (2, 1.0, false);
        let r2 = node(2, 1, TrackKind::Return, Some(3), 0);
        let g3 = node(3, 2, TrackKind::Group, None, 1000);
        let plan = compile_routing_plan(&[t1, r2, g3]);
        assert_eq!(plan.master_arrival_frames, 1000);
        assert_eq!(step(&plan, 1).output_delay_frames, 1000);
        assert_eq!(step(&plan, 1).sends[0].unwrap().delay_frames, 0);
        assert!(!plan.latency_capped);
    }

    #[test]
    fn nested_groups_accumulate_latency() {
        let t1 = node(1, 0, TrackKind::Instrument, Some(3), 0);
        let t2 = node(2, 1, TrackKind::Instrument, None, 0);
        let ga = node(3, 2, TrackKind::Group, Some(4), 1000);
        let gb = node(4, 3, TrackKind::Group, None, 1000);
        let plan = compile_routing_plan(&[t1, t2, ga, gb]);
        assert_eq!(plan.master_arrival_frames, 2000);
        assert_eq!(step(&plan, 2).output_delay_frames, 2000);
        assert_eq!(step(&plan, 3).output_delay_frames, 0);
    }

    #[test]
    fn cycles_break_deterministically_instead_of_failing() {
        let a = node(1, 0, TrackKind::Group, Some(2), 0);
        let b = node(2, 1, TrackKind::Group, Some(1), 0);
        let plan = compile_routing_plan(&[a, b]);
        assert_eq!(plan.steps.len(), 2, "a plan always exists");
        // Deterministic: track-ID order for the broken remainder.
        assert_eq!(plan.steps[0].track_id, 1);
        let again = compile_routing_plan(&[a, b]);
        assert_eq!(plan, again);
    }

    #[test]
    fn sidechain_source_renders_first_without_adding_latency() {
        let mut consumer = node(1, 0, TrackKind::Instrument, None, 0);
        consumer.sidechain_sources[0] = Some(2);
        let source = node(2, 1, TrackKind::Instrument, None, 500);
        let plan = compile_routing_plan(&[consumer, source]);
        let source_pos = plan.steps.iter().position(|s| s.track_id == 2).unwrap();
        let consumer_pos = plan.steps.iter().position(|s| s.track_id == 1).unwrap();
        assert!(source_pos < consumer_pos);
        assert_eq!(step(&plan, 1).arrival_latency_frames, 0);
        assert_eq!(plan.master_arrival_frames, 500);
    }

    #[test]
    fn hardware_direct_node_is_a_root_target_aligned_with_master_arrival() {
        let mut direct = node(1, 0, TrackKind::Instrument, None, 0);
        direct.hardware_output = Some(3);
        let latent = node(2, 1, TrackKind::Instrument, None, 1000);
        let plan = compile_routing_plan(&[direct, latent]);
        assert_eq!(plan.master_arrival_frames, 1000);
        assert_eq!(step(&plan, 1).output_target, PlanTarget::Hardware(3));
        assert_eq!(step(&plan, 1).output_delay_frames, 1000);
    }

    #[test]
    fn missing_bus_and_self_send_are_tolerated() {
        let t = node(1, 0, TrackKind::Instrument, Some(99), 0);
        let plan = compile_routing_plan(&[t]);
        assert_eq!(step(&plan, 1).output_target, PlanTarget::Master);

        let mut t = node(1, 0, TrackKind::Instrument, None, 0);
        t.sends[0] = (1, 1.0, false);
        let plan = compile_routing_plan(&[t]);
        assert_eq!(step(&plan, 1).send_count, 0);
    }

    const _: () = assert!(MAX_COMPENSATION_DELAY as usize == crate::graph::MAX_PATH_LATENCY);

    #[test]
    fn oversized_parallel_path_clamps_and_flags() {
        let t1 = node(1, 0, TrackKind::Instrument, Some(3), 0);
        let t2 = node(2, 1, TrackKind::Instrument, None, 0);
        let g = node(3, 2, TrackKind::Group, None, 70_000);
        let plan = compile_routing_plan(&[t1, t2, g]);
        // The live mixer clamps a single over-long chain to MAX_CHAIN_LATENCY
        // (half of MAX_PATH_LATENCY); the compiler must report the same.
        assert_eq!(plan.master_arrival_frames, MAX_COMPENSATION_DELAY / 2);
        assert_eq!(
            step(&plan, 2).output_delay_frames,
            MAX_COMPENSATION_DELAY / 2
        );
        assert!(plan.latency_capped);

        // Fully serial latent chain needs no compensation, but an over-cap
        // chain still flags `latency_capped` just like the live mixer.
        let t1 = node(1, 0, TrackKind::Instrument, Some(2), 0);
        let g = node(2, 1, TrackKind::Group, None, 40_000);
        let plan = compile_routing_plan(&[t1, g]);
        assert!(plan.latency_capped);
        assert_eq!(step(&plan, 2).output_delay_frames, 0);
        let ok = node(1, 0, TrackKind::Instrument, Some(2), 0);
        let g = node(2, 1, TrackKind::Group, None, 1_000);
        let plan = compile_routing_plan(&[ok, g]);
        assert!(!plan.latency_capped);
        assert_eq!(step(&plan, 2).output_delay_frames, 0);
    }
}
