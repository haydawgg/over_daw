//! Standard MIDI File interchange using the desktop codec.
use super::*;
use daw_core::file_io::{read_limited, write_atomically};

const LIMITS: &str = "960 PPQ, ticks rounded. Notes, CC 0–119, program changes, bend and pressure. No tempo/meter merge, audio, plug-ins, SysEx, channel modes, note-off velocity or notation. Same-key overlaps pair FIFO. Loop playback is flattened. Only active material is exported.";

pub(super) struct Export {
    id: String,
    path: std::path::PathBuf,
    track: u64,
    clip: u64,
    revision: (u64, u64),
    before: Project,
    bytes: Vec<u8>,
}

fn export(
    host: &mut impl LiveHostBackend,
    a: &Map<String, Value>,
    path: &Path,
) -> Result<Value, String> {
    let p = host.project();
    let track = resolve_track_id(p, a, "track")?;
    let clip = a["clip_id"].as_u64().ok_or("clip_id required")?;
    if let Some(id) = a.get("export_id") {
        let revision = host.edit_revision();
        let before = p.clone();
        let pending = host
            .memory()
            .midi_export
            .as_ref()
            .ok_or("Preview the export first")?;
        if pending.id != *id
            || pending.track != track
            || pending.clip != clip
            || pending.path != path
            || pending.revision != revision
            || daw_core::edit::undoable_change(&pending.before, &before)
        {
            return Err("Stale or mismatched MIDI export. Preview again.".into());
        }
        write_atomically(path, &pending.bytes, false).map_err(|e| e.to_string())?;
        let len = pending.bytes.len();
        host.memory().midi_export = None;
        return Ok(json!({"written":path,"bytes":len,"limitations":LIMITS}));
    }
    if path.try_exists().map_err(|e| e.to_string())? {
        return Err("Choose a new MIDI filename".into());
    }
    let parent = path.parent().ok_or("Missing MIDI folder")?;
    if !parent.is_dir() {
        return Err("Select an existing destination directory".into());
    }
    let fallback = daw_core::midi::export_channel(p, track).ok_or("Unknown track")?;
    let mut single = p.clone();
    single.tracks.retain(|t| t.id == track);
    let t = single.track_mut(track).ok_or("Unknown track")?;
    if t.is_frozen() {
        return Err("Unfreeze this track before export".into());
    }
    t.clips.retain(|c| c.id == clip && !c.muted);
    let c = t.clips.first_mut().ok_or("Choose an unmuted MIDI clip")?;
    let start = c.start_tick;
    let length = c.length_ticks;
    c.start_tick = 0;
    // With the other tracks removed the exporter would choose a different
    // default channel. Pin only the events that followed this track.
    for note in &mut c.notes {
        note.channel.get_or_insert(fallback);
    }
    for point in &mut c.control_events {
        point.channel.get_or_insert(fallback);
    }
    // A nondestructive trim preserves source events beyond the right edge.
    // MIDI export flattens only the playable portion (and only the first
    // source period for a loop). Do not issue a receipt for an eventless
    // file that even inspect_midi_file and import_midi_clip cannot use.
    let playable = c.length_ticks.min(c.editable_midi_ticks());
    if !c.notes.iter().any(|n| n.start_tick < playable)
        && !c
            .control_events
            .iter()
            .any(|p| p.tick < playable && p.kind.is_persistable())
    {
        return Err("Empty MIDI clip: no notes or controllers in the playable range. Extend the clip or choose a different clip.".into());
    }
    // Use the settings active at the original clip's first tick. Changes
    // strictly inside become clip-relative; a change at its end is not
    // part of this clip. Comparing offsets avoids overflowing start + length.
    single.transport.bpm = p.tempo_map().bpm_at_tick(start);
    single.transport.time_signature = p.signature_map().at(start);
    let rebase = |tick: &mut u64| match tick.checked_sub(start) {
        Some(offset) if offset > 0 && offset < length => {
            *tick = offset;
            true
        }
        _ => false,
    };
    single.tempo_points.retain_mut(|pt| rebase(&mut pt.tick));
    single
        .signature_points
        .retain_mut(|pt| rebase(&mut pt.tick));
    let conductor = json!({"initial_bpm":single.transport.bpm,"initial_meter":single.transport.time_signature,"tempo_changes":single.tempo_points.len(),"meter_changes":single.signature_points.len()});
    let bytes = daw_core::export_project_to_midi_bytes(&single).map_err(|e| e.to_string())?;
    let id = crate::generate_session_token().map_err(|e| e.to_string())?;
    let response = json!({"export_id":id,"path":path,"clip_id":clip,"track":track,"type":1,"bytes":bytes.len(),"conductor":conductor,"limitations":LIMITS,"next":"Confirm this new file with the user, then repeat export_midi_clip with export_id. Undo applies only to project edits."});
    let pending = Export {
        id,
        track,
        clip,
        path: path.into(),
        revision: host.edit_revision(),
        before: p.clone(),
        bytes,
    };
    host.memory().midi_export = Some(pending);
    Ok(response)
}

pub(super) fn run(
    host: &mut impl LiveHostBackend,
    name: &str,
    a: &Map<String, Value>,
) -> Result<Value, String> {
    let path = Path::new(a["path"].as_str().ok_or("Missing path")?);
    if !path.is_absolute()
        || !path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("mid") || s.eq_ignore_ascii_case("midi"))
    {
        return Err("Choose an absolute .mid or .midi path".into());
    }
    if name != "inspect_midi_file" {
        host.prepare_preview()?;
        if let Some(e) = host.edit_blocker() {
            return Err(e);
        }
    }
    if name == "export_midi_clip" {
        return export(host, a, path);
    }
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("Choose a regular MIDI file".into());
    }
    let bytes = read_limited(path, 4 * 1024 * 1024, "MIDI").map_err(|e| e.to_string())?;
    let sources = daw_core::midi::clip_sources(&bytes).map_err(|e| e.to_string())?;
    let info = json!({"format":sources.format,"source_ppq":sources.ppq,"limitations":LIMITS,"tracks":sources.parts.iter().map(|(i,t)|json!({"source_track":i,"name":t.name.chars().take(120).collect::<String>(),"notes":t.notes.len(),"controls":t.control_events.len(),"length_ticks":t.length_ticks})).collect::<Vec<_>>()});
    if name == "inspect_midi_file" {
        return Ok(info);
    }
    let index = match a.get("source_track").and_then(Value::as_u64) {
        Some(i) => i,
        None if sources.format == 0 => 0,
        _ => return Err("Select source_track from inspect_midi_file".into()),
    };
    let (_, mut part) = sources
        .parts
        .into_iter()
        .find(|(i, _)| *i as u64 == index)
        .ok_or("No musical events on this source track")?;
    let p = host.project();
    let track = resolve_track_id(p, a, "track")?;
    let start = parse_position(&a["start"], &p.signature_map())?;
    let end = start
        .checked_add(part.length_ticks)
        .ok_or("MIDI span overflow")?;
    let t = p.track(track).ok_or("Unknown track")?;
    if !t.accepts_clips()
        || t.is_frozen()
        || t.clips
            .iter()
            .any(|c| c.start_tick < end && c.start_tick.saturating_add(c.length_ticks) > start)
        || t.audio_clips
            .iter()
            .any(|c| c.start_tick < end && c.end_tick() > start)
    {
        return Err("Choose a free span on an editable instrument track".into());
    }
    if part.notes.len() + part.control_events.len() > 50_000 {
        return Err("Choose a smaller part (50,000 events maximum)".into());
    }
    let collapsed = daw_core::midi::prepare_imported_controls(&mut part.control_events);
    let label = format!(
        "MIDI track {index} · {} notes · {} expression points · {collapsed} coincident points collapsed",
        part.notes.len(),
        part.control_events.len()
    );
    preview::stage(
        host,
        &[],
        EditSync::SEQUENCE,
        format!("{EDIT_LABEL_PREFIX}Import MIDI"),
        false,
        preview::Brief {
            description: format!("{label}. {LIMITS}"),
            ..Default::default()
        },
        move |p, focus, _| {
            let id = p
                .add_clip(track, "MIDI Import", start, part.length_ticks)
                .ok_or("Could not create MIDI clip")?;
            for n in &mut part.notes {
                n.id = p.allocate_id();
            }
            for c in &mut part.control_events {
                c.id = p.allocate_id();
            }
            let clip = p.clip_mut(track, id).ok_or("Missing new clip")?;
            clip.notes = part.notes;
            clip.control_events = part.control_events;
            *focus = Some((track, Some(id)));
            Ok(
                json!({"coincident_controls_collapsed":collapsed,"source":info,"source_track":index,"clip_id":id,"track":track,"range_ticks":[start,end]}),
            )
        },
    )
}
