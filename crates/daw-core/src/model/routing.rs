//! Output buses, send targets and routing reachability.

use super::*;

mod submix;
pub use submix::{SubmixError, SubmixOutput};

impl Project {
    /// Routes a track's output into a group or return bus (`None` = Master).
    /// Instrument tracks may target groups; groups and returns may nest into
    /// either kind. Cycles are rejected. Selecting a bus or Master clears any
    /// direct hardware output.
    pub fn set_output_bus(&mut self, track_id: u64, group_id: Option<u64>) -> bool {
        let Some(source) = self.track(track_id) else {
            return false;
        };
        // A VCA carries no audio, so it has no output to route.
        if source.is_vca() {
            return false;
        }
        if let Some(target_id) = group_id {
            let Some(target) = self.track(target_id) else {
                return false;
            };
            if target_id == track_id || !(target.is_group() || target.is_return()) {
                return false;
            }
            // Instruments still feed groups (sends handle returns); buses
            // may nest into either bus kind.
            if !source.is_group() && !source.is_return() && !target.is_group() {
                return false;
            }
            // The new edge must not close a loop through the target's
            // output bus or sends.
            if self.routing_reaches(target_id, track_id) {
                return false;
            }
        }
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        if track.output_bus == group_id && track.hardware_output.is_none() {
            return false;
        }
        track.output_bus = group_id;
        track.hardware_output = None;
        true
    }

    /// Routes a track's output directly to stereo hardware pair `pair`
    /// (`0` = channels 1/2, `1` = 3/4, ...), bypassing the Master fader,
    /// inserts, mono check and any output bus. `None` selects Master.
    /// Returns `false` for an unknown track or an out-of-range pair.
    pub fn set_hardware_output(&mut self, track_id: u64, pair: Option<u8>) -> bool {
        if pair.is_some_and(|pair| usize::from(pair) >= MAX_OUTPUT_PAIRS) {
            return false;
        }
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_vca()) else {
            return false;
        };
        // `None` explicitly returns the track to Master, so a previous bus
        // assignment is cleared too; `Some` replaces a bus assignment.
        if track.hardware_output == pair && track.output_bus.is_none() {
            return false;
        }
        track.output_bus = None;
        track.hardware_output = pair;
        true
    }

    /// Bus ids `track_id` may route its output into without creating a
    /// cycle: groups for instruments, groups and returns for buses.
    #[must_use]
    pub fn output_bus_targets(&self, track_id: u64) -> Vec<u64> {
        let Some(source) = self.track(track_id).filter(|t| !t.is_vca()) else {
            return Vec::new();
        };
        self.tracks
            .iter()
            .filter(|target| target.id != track_id)
            .filter(|target| {
                if source.is_group() || source.is_return() {
                    target.is_group() || target.is_return()
                } else {
                    target.is_group()
                }
            })
            .filter(|target| !self.routing_reaches(target.id, track_id))
            .map(|target| target.id)
            .collect()
    }

    /// Whether `from` reaches `target` through output-bus or send edges.
    pub(super) fn routing_reaches(&self, from: u64, target: u64) -> bool {
        let mut stack = vec![from];
        let mut seen: Vec<u64> = Vec::new();
        while let Some(id) = stack.pop() {
            if id == target {
                return true;
            }
            // Shared downstream nodes are only walked once: fan-out is not a
            // cycle, and re-exploring it grows exponentially.
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            if let Some(track) = self.track(id) {
                if let Some(bus) = track.output_bus {
                    stack.push(bus);
                }
                for send in &track.sends {
                    if Self::send_carries_audio(track, send) {
                        stack.push(send.return_id);
                    }
                }
                // Automated sends may have no static entry (the fader sits
                // at zero on a post-fader send).
                for lane in &track.send_automation {
                    if lane.lane.enabled
                        && !track
                            .sends
                            .iter()
                            .any(|send| send.return_id == lane.return_id)
                    {
                        stack.push(lane.return_id);
                    }
                }
            }
        }
        false
    }

    /// Whether a send can contribute signal, either through its static level
    /// or through an enabled automation lane.
    fn send_carries_audio(track: &Track, send: &TrackSend) -> bool {
        send.level > 0.0
            || track
                .send_automation
                .iter()
                .any(|lane| lane.return_id == send.return_id && lane.lane.enabled)
    }

    /// Return ids `track_id` may send to without closing a routing cycle.
    #[must_use]
    pub fn send_targets(&self, track_id: u64) -> Vec<u64> {
        if self.track(track_id).is_some_and(Track::is_vca) {
            return Vec::new();
        }
        self.tracks
            .iter()
            .filter(|target| target.is_return() && target.id != track_id)
            .filter(|target| !self.routing_reaches(target.id, track_id))
            .map(|target| target.id)
            .collect()
    }

    /// Sets whether `track_id`'s send to `return_id` taps pre-fader.
    pub fn set_send_pre_fader(&mut self, track_id: u64, return_id: u64, pre_fader: bool) -> bool {
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        let Some(send) = track
            .sends
            .iter()
            .find(|send| send.return_id == return_id)
            .copied()
        else {
            return false;
        };
        if send.pre_fader == pre_fader {
            return false;
        }
        track.set_send_with_tap(TrackSend { pre_fader, ..send });
        true
    }

    /// Adjusts a send's level without changing its tap. Rejects unknown or
    /// incompatible tracks and audible routes that would close a cycle.
    pub fn set_send_level(&mut self, track_id: u64, return_id: u64, level: f32) -> bool {
        self.set_send_level_and_tap(track_id, return_id, level, None)
    }

    /// Atomically validates and sets the send, including an explicit silent pre-fader tap.
    /// Omitting the tap preserves its existing position.
    pub fn set_send_level_and_tap(
        &mut self,
        track_id: u64,
        return_id: u64,
        level: f32,
        pre_fader: Option<bool>,
    ) -> bool {
        let Some(track) = self.checked_send_track(track_id, return_id, level) else {
            return false;
        };
        if let Some(pre_fader) = pre_fader {
            track.set_send_with_tap(crate::TrackSend {
                return_id,
                level,
                pre_fader,
            });
        } else {
            track.set_send(return_id, level);
        }
        true
    }

    /// Level changes and snapshot recall must respect the same bus graph.
    pub(super) fn checked_send_track(
        &mut self,
        track_id: u64,
        return_id: u64,
        level: f32,
    ) -> Option<&mut Track> {
        if track_id == return_id || !self.track(return_id).is_some_and(Track::is_return) {
            return None;
        }
        // The setter maps non-finite levels to silence. A zero fallback
        // adds no audible edge; any active lane already supplies its own.
        if level.is_finite() && level > 0.0 && self.routing_reaches(return_id, track_id) {
            return None;
        }
        self.track_mut(track_id)
            .filter(|track| !track.is_return() && !track.is_vca())
    }
}
