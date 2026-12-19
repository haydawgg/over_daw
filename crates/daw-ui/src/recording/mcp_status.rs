//! Pure observation of the desktop's next record destination or already-running pass.
//! Never enumerates devices, opens an input, starts transport, or reads media.
use super::*;
use serde_json::{Value, json};

impl DawApp {
    pub(crate) fn mcp_recording_status(&self, offset: usize, limit: usize) -> Value {
        let r = &self.recording;
        let state = if let Some(s) = &r.session {
            match s.phase {
                RecordPhase::PreRoll { .. } => "pre_roll",
                RecordPhase::CountIn { .. } => "count_in",
                RecordPhase::Recording { .. } => "recording",
            }
        } else if r.is_finalizing() {
            "finalizing"
        } else {
            "idle"
        };
        let (primary, reason, ids) = if r.timing_locked() {
            (
                r.session.as_ref().map(|s| s.track_id),
                None,
                self.project
                    .tracks
                    .iter()
                    .filter(|t| r.protects_track(t.id))
                    .map(|t| t.id)
                    .collect::<Vec<_>>(),
            )
        } else {
            match recording_target(&self.project, self.active_track_id()) {
                Ok(target) => {
                    // Same target resolution as the Record button (including multiple armed tracks).
                    let (midi, audio) = start_stop::armed_inputs(&self.project, target);
                    (
                        Some(target),
                        None,
                        midi.into_iter()
                            .map(|m| m.track_id)
                            .chain(audio.into_iter().map(|(id, _)| id))
                            .collect(),
                    )
                }
                Err(e) => (None, Some(e), Vec::new()),
            }
        };
        let target_count = ids.len();
        let next = offset.saturating_add(limit);
        let targets=ids.iter().skip(offset).take(limit).filter_map(|id| self.project.track(*id)).map(|t|json!({
            "track_id":t.id,"name":t.name,"armed":t.armed,
            "configured_input":audio_map(t.input_source).map_or_else(||"MIDI".to_owned(),|m|m.label())
        })).collect::<Vec<_>>();
        let p = self.project.transport.punch_region;
        json!({"state":state,"target_basis":if r.timing_locked(){"current_pass"}else{"next_desktop_record"},
            "primary_track_id":primary,"target_error":reason,"target_count":target_count,"targets":targets,
            "next_offset":(next<target_count).then_some(next),"parked_take_count":r.unsaved_takes.len(),
            "count_in_bars":r.count_in_bars,"pre_roll_bars":r.pre_roll_bars,"midi_overdub":r.midi_overdub,
            "punch":{"in":p.punch_in,"out":p.punch_out,"start_tick":p.start_tick,"end_tick":p.end_tick},
            "device_readiness":"not_probed","capture_control":"desktop_only"})
    }
}
