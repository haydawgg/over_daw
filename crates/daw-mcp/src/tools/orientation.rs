//! Cheap orientation to the bound window; never enumerate the installed catalog,
//! touch session memory, clone the project or initiate probes on the UI thread.
use super::*;

/// Display labels are untrusted data. Omit path-like labels and bound their size;
/// never fall back to a plug-in ID, bundle path, sample path or device state.
fn label(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains(['/', '\\']) {
        return None;
    }
    Some(raw.chars().filter(|c| !c.is_control()).take(64).collect())
}

const SLOT_LIMIT: usize = 8;

fn slot(track: Option<u64>, role: &str, index: Option<usize>, cfg: &ClapPluginConfig) -> Value {
    json!({"track_id":track,"role":role,"effect_index":index,
        "name":label(&cfg.plugin_name),"bypassed":cfg.bypassed})
}

fn append_track(slots: &mut Vec<Value>, t: &Track) {
    let remaining = SLOT_LIMIT - slots.len();
    slots.extend(
        t.clap_instrument
            .iter()
            .map(|cfg| slot(Some(t.id), "instrument", None, cfg))
            .chain(
                t.clap_effects
                    .iter()
                    .enumerate()
                    .map(|(i, cfg)| slot(Some(t.id), "effect", Some(i), cfg)),
            )
            .take(remaining),
    );
}

pub(super) fn read(host: &impl LiveHostBackend) -> Value {
    let p = host.project();
    let (track_id, clip_id) = host.selection();
    let focus = track_id.and_then(|id| p.track(id));
    let mut slots = Vec::new();
    let total = p.master_effects.len()
        + p.tracks
            .iter()
            .map(|t| usize::from(t.clap_instrument.is_some()) + t.clap_effects.len())
            .sum::<usize>();
    // Give the selection priority, then show master effects and other tracks.
    if let Some(t) = focus {
        append_track(&mut slots, t);
    }
    let remaining = SLOT_LIMIT - slots.len();
    slots.extend(
        p.master_effects
            .iter()
            .enumerate()
            .take(remaining)
            .map(|(i, cfg)| slot(None, "master_effect", Some(i), cfg)),
    );
    for t in p.tracks.iter().filter(|t| Some(t.id) != track_id) {
        if slots.len() == SLOT_LIMIT {
            break;
        }
        append_track(&mut slots, t);
    }
    let access = host.session_access();
    let mode = access["mode"]
        .as_str()
        .unwrap_or(if access["read_only"] == true {
            "read_only"
        } else {
            "edit"
        });
    let blocker = host.edit_blocker();
    let available = blocker.is_none();
    let workflow = match mode {
        "propose_only" => {
            "Stage batch dry_run:true with keep_previous:true. Audition, then let the user apply or discard in OverDAW."
        }
        "read_only" => "Inspect only. Ask the user before switching access in OverDAW.",
        _ => "Preview with batch dry_run:true; apply_preview only after approval.",
    };
    json!({
        "app": {"name":"OverDAW","version":crate::SERVER_VERSION,
            "capabilities":["audio and MIDI editing","arrangement","instruments and effects","mixing and offline bounce"]},
        "project": {"name":label(&p.name),"document_generation":host.edit_revision().0,"track_count":p.tracks.len()},
        "selection": {"track_id":track_id,"track_name":focus.and_then(|t| label(&t.name)),"clip_id":clip_id},
        "access": {"mode":mode,"audio_sharing":access["audio_sharing"]==true,"image_sharing":access["image_sharing"]==true,"can_stage":available && mode!="read_only",
            "can_apply":available && mode=="edit","can_edit_directly":available && mode=="edit",
            "read_only":access["read_only"].as_bool(),"recording":access["recording"].as_bool(),
            "finalizing":access["finalizing"].as_bool(),"write_blocker":blocker},
        "song_plugin_slots":{"count":total,"truncated":total>slots.len(),"items":slots},
        "installed_catalog":{"scan":host.plugin_scan_status().label(),"lookup":"list_plugins"},
        "guide_uri": crate::protocol::GUIDE_URI,
        "beat_guide_uri": crate::protocol::BEATS_URI,
        "next":{"near_selection":"get_musical_context","all_tracks_and_routing":"get_session_overview","plugin_parameters":"list_plugin_params",
            "midi_expression":"list_midi_expression","beat_quality":"beat_report","section_development":"list_sections with marker_id and compare_to","arrangement_placement":"get_clip_edit_scope","edit_workflow":workflow}
    })
}
