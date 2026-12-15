//! Per-track plug-in slots and the rack command type's debug output.

use super::*;

impl fmt::Debug for ClapTrackCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SetNode {
                track_id,
                role,
                node,
            } => f
                .debug_struct("SetNode")
                .field("track_id", track_id)
                .field("role", role)
                .field("has_node", &node.is_some())
                .finish(),
            Self::SetBypassed {
                track_id,
                role,
                bypassed,
            } => f
                .debug_struct("SetBypassed")
                .field("track_id", track_id)
                .field("role", role)
                .field("bypassed", bypassed)
                .finish(),
            Self::SetParam {
                track_id,
                role,
                param_id,
                value,
            } => f
                .debug_struct("SetParam")
                .field("track_id", track_id)
                .field("role", role)
                .field("param_id", param_id)
                .field("value", value)
                .finish(),
            Self::SetSidechain {
                track_id,
                role,
                source_track_id,
            } => f
                .debug_struct("SetSidechain")
                .field("track_id", track_id)
                .field("role", role)
                .field("source_track_id", source_track_id)
                .finish(),
            Self::SetMonitor { feed } => f
                .debug_struct("SetMonitor")
                .field("has_feed", &feed.is_some())
                .finish(),
            Self::SetMonitorRoute { track_id, map } => f
                .debug_struct("SetMonitorRoute")
                .field("track_id", track_id)
                .field("map", map)
                .finish(),
            Self::SetMonitorTrack { track_id } => f
                .debug_struct("SetMonitorTrack")
                .field("track_id", track_id)
                .finish(),
        }
    }
}

impl ClapTrackSlot {
    pub(super) fn node(&self, role: ClapPluginRole) -> Option<&Option<Box<ClapAudioNode>>> {
        match role {
            ClapPluginRole::Instrument => Some(&self.instrument),
            ClapPluginRole::Effect(index) => self.effects.get(usize::from(index)),
        }
    }

    pub(super) fn node_mut(
        &mut self,
        role: ClapPluginRole,
    ) -> Option<&mut Option<Box<ClapAudioNode>>> {
        match role {
            ClapPluginRole::Instrument => Some(&mut self.instrument),
            ClapPluginRole::Effect(index) => self.effects.get_mut(usize::from(index)),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.instrument.is_none() && self.effects.iter().all(Option::is_none)
    }

    /// First active (non-bypassed) node reporting a processing failure,
    /// as `(role, plugin_id)`. Bypassed nodes are excluded: their
    /// failure cannot affect the audible/rendered result.
    pub(super) fn first_failed_plugin(&self) -> Option<(ClapPluginRole, &str)> {
        if let Some(node) = &self.instrument
            && !node.is_bypassed()
            && node.processing_failed()
        {
            return Some((ClapPluginRole::Instrument, node.plugin_id()));
        }
        for (index, node) in self.effects.iter().enumerate() {
            if let Some(node) = node
                && !node.is_bypassed()
                && node.processing_failed()
            {
                return Some((ClapPluginRole::Effect(index as u8), node.plugin_id()));
            }
        }
        None
    }

    /// Bitmask of nodes whose `start_processing` failed (bit 0 =
    /// instrument, bit n = insert n-1).
    pub(super) fn failed_mask(&self) -> u32 {
        let mut mask = u32::from(
            self.instrument
                .as_ref()
                .is_some_and(|node| node.processing_failed()),
        );
        for (index, node) in self.effects.iter().enumerate() {
            if node.as_ref().is_some_and(|node| node.processing_failed()) {
                mask |= 1 << (index + 1);
            }
        }
        mask
    }

    pub(super) fn effect_latency(&self) -> usize {
        self.effects
            .iter()
            .flatten()
            .map(|node| node.latency())
            .sum()
    }
}
