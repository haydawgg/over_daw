//! Compare the resolved models once, after the whole batch. This includes
//! implicit effects such as clips removed with a track and tempo retiming.
use super::*;
use daw_core::{AudioClip, Clip, ParamLane};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Add,
    Edit,
    Remove,
}

#[derive(Serialize)]
pub struct PreviewChange {
    pub kind: ChangeKind,
    pub track_id: Option<u64>,
    pub clip_id: Option<u64>,
    /// Suggested listening position on the song timeline, before bar rounding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen_tick: Option<u64>,
    pub name: String,
    pub details: Vec<String>,
}

fn differences<'a, T: PartialEq + 'a>(
    old: impl Iterator<Item = &'a T>,
    new: impl Iterator<Item = &'a T>,
    key: impl Fn(&T) -> u64,
) -> impl Iterator<Item = (u64, ChangeKind, Option<&'a T>, Option<&'a T>)> {
    let mut pairs = BTreeMap::<_, (Option<&T>, Option<&T>)>::new();
    for item in old {
        pairs.entry(key(item)).or_default().0 = Some(item);
    }
    for item in new {
        pairs.entry(key(item)).or_default().1 = Some(item);
    }
    pairs.into_iter().filter_map(|(id, (a, b))| {
        let kind = match (a, b) {
            (None, Some(_)) => ChangeKind::Add,
            (Some(_), None) => ChangeKind::Remove,
            (Some(x), Some(y)) if x != y => ChangeKind::Edit,
            _ => return None,
        };
        Some((id, kind, a, b))
    })
}

fn delta<T: PartialEq + std::fmt::Display>(out: &mut Vec<String>, label: &str, a: T, b: T) {
    if a != b {
        out.push(format!("{label} {a} → {b}"));
    }
}

fn plugins(out: &mut Vec<String>, name: &str, a: &[ClapPluginConfig], b: &[ClapPluginConfig]) {
    for i in 0..a.len().max(b.len()) {
        let (old, new) = (a.get(i), b.get(i));
        if old == new {
            continue;
        }
        let slot = if name == "Instrument" {
            name.into()
        } else {
            format!("{name} {}", i + 1)
        };
        let start = out.len();
        delta(
            out,
            &slot,
            old.map_or("Empty", |c| &c.plugin_name),
            new.map_or("Empty", |c| &c.plugin_name),
        );
        if let (Some(x), Some(y)) = (old, new) {
            delta(
                out,
                "Sidechain",
                route(x.sidechain_track_id),
                route(y.sidechain_track_id),
            );
            if x.plugin_id == y.plugin_id && x.state_blob != y.state_blob {
                let old_sample = crate::plugins::builtin_sample_label(&x.plugin_id, &x.state_blob);
                let new_sample = crate::plugins::builtin_sample_label(&y.plugin_id, &y.state_blob);
                if old_sample != new_sample {
                    out.push(format!(
                        "{} · Sample {} → {}",
                        y.plugin_name,
                        old_sample.as_deref().unwrap_or("None"),
                        new_sample.as_deref().unwrap_or("None"),
                    ));
                }
                if let (Some(before), Some(after)) = (
                    inspect_builtin_params(&x.plugin_id, &x.state_blob),
                    inspect_builtin_params(&y.plugin_id, &y.state_blob),
                ) {
                    for (l, r) in before.iter().zip(after) {
                        if l.value != r.value {
                            out.push(format!(
                                "{} · {} {} → {}",
                                y.plugin_name, r.name, l.display, r.display
                            ));
                        }
                    }
                }
            }
        }
        if out.len() == start {
            out.push(format!("{slot} settings changed"));
        }
    }
}

fn route(id: Option<u64>) -> String {
    id.map_or_else(|| "None".into(), |n| format!("track #{n}"))
}

fn lane_changes(
    out: &mut Vec<String>,
    name: &str,
    a: &daw_core::AutomationLane,
    b: &daw_core::AutomationLane,
) {
    if a != b {
        out.push(format!(
            "{name} automation · {} → {} points, {}",
            a.points.len(),
            b.points.len(),
            if b.enabled { "on" } else { "off" }
        ));
    }
}

fn automation(out: &mut Vec<String>, a: &[ParamLane], b: &[ParamLane]) {
    for l in b {
        let old = a
            .iter()
            .find(|x| x.plugin_uid == l.plugin_uid && x.param_id == l.param_id);
        lane_changes(
            out,
            &l.name,
            old.map(|x| &x.lane).unwrap_or(&Default::default()),
            &l.lane,
        );
    }
    for lane in a.iter().filter(|l| l.lane.is_active()) {
        let matching = b
            .iter()
            .find(|l| l.plugin_uid == lane.plugin_uid && l.param_id == lane.param_id);
        let change = match matching {
            Some(l) if l.lane.is_active() => continue,
            Some(_) => "disabled",
            None => "removed",
        };
        out.push(format!(
            "{} automation {change} (slot {})",
            lane.name, lane.slot
        ));
    }
}

fn track_details(old: Option<&Track>, new: Option<&Track>) -> Vec<String> {
    let mut out = Vec::new();
    if let (Some(a), Some(b)) = (old, new) {
        delta(&mut out, "Name", &a.name, &b.name);
        delta(&mut out, "Volume", a.volume, b.volume);
        delta(&mut out, "Pan", a.pan, b.pan);
        delta(&mut out, "Mute", a.muted, b.muted);
        delta(&mut out, "Solo", a.solo, b.solo);
        let polarity = |v| if v { "inverted" } else { "normal" };
        delta(
            &mut out,
            "Polarity",
            polarity(a.phase_invert),
            polarity(b.phase_invert),
        );
        delta(&mut out, "Width", a.stereo_width, b.stereo_width);
        delta(&mut out, "Trim (dB)", a.input_trim_db, b.input_trim_db);
        delta(
            &mut out,
            "Output",
            crate::tools::output_destination(a),
            crate::tools::output_destination(b),
        );
        delta(&mut out, "Folder", &a.folder, &b.folder);
        if a.sends != b.sends {
            out.push("Send routing or levels changed".into());
        }
        for send in &b.send_automation {
            if let Some(old) = a
                .send_automation
                .iter()
                .find(|s| s.return_id == send.return_id)
            {
                lane_changes(
                    &mut out,
                    &format!("Send to return #{}", send.return_id),
                    &old.lane,
                    &send.lane,
                );
            }
        }
        if a.patch != b.patch || a.filter != b.filter {
            out.push("Synth patch changed".into());
        }
        lane_changes(
            &mut out,
            "Volume",
            &a.volume_automation,
            &b.volume_automation,
        );
        lane_changes(&mut out, "Pan", &a.pan_automation, &b.pan_automation);
        automation(&mut out, &a.param_automation, &b.param_automation);
    } else if let Some(b) = new {
        if !matches!(b.kind, daw_core::TrackKind::Instrument) {
            out.push(format!("Kind {}", b.kind.label()));
        }
        out.push(format!("Volume {}", b.volume));
        out.push(format!("Pan {}", b.pan));
        if b.phase_invert {
            out.push("Polarity inverted".into());
        }
        if b.muted {
            out.push("Muted".into());
        }
        if b.solo {
            out.push("Solo".into());
        }
        if (b.stereo_width - 1.0).abs() > f32::EPSILON {
            out.push(format!("Width {}", b.stereo_width));
        }
        if b.input_trim_db.abs() > f32::EPSILON {
            out.push(format!("Trim (dB) {}", b.input_trim_db));
        }
        if b.output_bus.is_some() || b.hardware_output.is_some() {
            out.push(format!("Output {}", crate::tools::output_destination(b)));
        }
        if !b.folder.is_empty() {
            out.push(format!("Folder {}", b.folder));
        }
        if !b.sends.is_empty() {
            out.push(format!("Sends {}", b.sends.len()));
        }
        if b.volume_automation.is_active() {
            out.push(format!(
                "Volume automation · {} points",
                b.volume_automation.points.len()
            ));
        }
        if b.pan_automation.is_active() {
            out.push(format!(
                "Pan automation · {} points",
                b.pan_automation.points.len()
            ));
        }
    }
    plugins(
        &mut out,
        "Instrument",
        old.map_or(&[], |t| t.clap_instrument.as_slice()),
        new.map_or(&[], |t| t.clap_instrument.as_slice()),
    );
    plugins(
        &mut out,
        "Insert",
        old.map_or(&[], |t| &t.clap_effects),
        new.map_or(&[], |t| &t.clap_effects),
    );
    out
}

fn midi_details(a: Option<&Clip>, b: Option<&Clip>) -> (Vec<String>, Option<u64>) {
    // Reuse the note/controller diff. A late edit in a long clip can be many
    // bars away from its start. For moved events include the old time too.
    let mut first = u64::MAX;
    let mut out = Vec::new();
    if let (Some(x), Some(y)) = (a, b) {
        delta(&mut out, "Start (ticks)", x.start_tick, y.start_tick);
        delta(&mut out, "Length (ticks)", x.length_ticks, y.length_ticks);
        delta(&mut out, "Mute", x.muted, y.muted);
        delta(
            &mut out,
            "Controllers",
            x.control_events.len(),
            y.control_events.len(),
        );
        if x.control_events != y.control_events {
            let mut counts = [0; 3];
            for (_, kind, old, new) in
                differences(x.control_events.iter(), y.control_events.iter(), |p| p.id)
            {
                for point in old.into_iter().chain(new) {
                    first = first.min(point.tick);
                }
                counts[match kind {
                    ChangeKind::Add => 0,
                    ChangeKind::Edit => 1,
                    ChangeKind::Remove => 2,
                }] += 1;
            }
            out.push(format!(
                "MIDI expression: {} added, {} edited, {} removed",
                counts[0], counts[1], counts[2]
            ));
        }
        delta(&mut out, "Takes", x.takes.len(), y.takes.len());
        delta(
            &mut out,
            "Active take",
            x.active_take + 1,
            y.active_take + 1,
        );
        delta(
            &mut out,
            "Trimmed takes",
            x.trimmed_takes.len(),
            y.trimmed_takes.len(),
        );
        delta(
            &mut out,
            "Trimmed notes",
            x.trimmed_notes.len(),
            y.trimmed_notes.len(),
        );
        delta(
            &mut out,
            "Trimmed controllers",
            x.trimmed_control_events.len(),
            y.trimmed_control_events.len(),
        );
        delta(&mut out, "Loop", x.looped, y.looped);
        if x.notes != y.notes {
            let mut counts = [0; 3];
            for (_, kind, old, new) in differences(x.notes.iter(), y.notes.iter(), |n| n.id) {
                // A pure length edit changes the sound at the first of the
                // two releases, not at an unmodified attack many bars earlier.
                let at = match (old, new) {
                    (Some(a), Some(b))
                        if *a
                            == (daw_core::MidiNote {
                                duration_ticks: a.duration_ticks,
                                ..*b
                            }) =>
                    {
                        a.end_tick().min(b.end_tick())
                    }
                    _ => old
                        .into_iter()
                        .chain(new)
                        .map(|n| n.start_tick)
                        .min()
                        .unwrap_or(0),
                };
                first = first.min(at);
                counts[match kind {
                    ChangeKind::Add => 0,
                    ChangeKind::Edit => 1,
                    ChangeKind::Remove => 2,
                }] += 1;
            }
            out.push(format!(
                "Notes {} → {} ({} added, {} edited, {} removed)",
                x.notes.len(),
                y.notes.len(),
                counts[0],
                counts[1],
                counts[2]
            ));
        }
        if (x.looped || y.looped)
            && (x.notes != y.notes
                || x.looped != y.looped
                || x.loop_length_ticks != y.loop_length_ticks
                || x.length_ticks != y.length_ticks)
        {
            let cycle = y.loop_cycle_ticks().max(1);
            let repeats = y.length_ticks / cycle;
            let tail = y.length_ticks % cycle;
            if y.looped && (repeats > 1 || (repeats >= 1 && tail > 0)) {
                if tail > 0 {
                    out.push(format!(
                        "Shared loop source: applies to {repeats} full repeat(s) plus a {tail}-tick partial ending"
                    ));
                } else {
                    out.push(format!(
                        "Shared loop source: applies to all {repeats} repeats"
                    ));
                }
            }
            if tail > 0 && y.looped {
                let tail_local_start = repeats.saturating_mul(cycle);
                let before_occ: std::collections::BTreeSet<(u8, u64)> = x
                    .note_occurrences_in(tail_local_start, y.length_ticks)
                    .map(|(n, s, _)| (n.pitch, s))
                    .collect();
                let after_occ: std::collections::BTreeSet<(u8, u64)> = y
                    .note_occurrences_in(tail_local_start, y.length_ticks)
                    .map(|(n, s, _)| (n.pitch, s))
                    .collect();
                if before_occ != after_occ {
                    let added = after_occ.difference(&before_occ).count();
                    let removed = before_occ.difference(&after_occ).count();
                    out.push(format!(
                        "Partial last repeat occurrences changed ({added} added, {removed} removed)"
                    ));
                }
            }
        }
        if x.pattern != y.pattern {
            out.push("Step pattern changed".into());
        }
        if x.start_tick != y.start_tick
            || x.looped != y.looped
            || x.loop_length_ticks != y.loop_length_ticks
            || x.muted != y.muted
        {
            first = 0;
        } else if x.length_ticks != y.length_ticks {
            first = first.min(x.length_ticks.min(y.length_ticks));
        }
    } else if let Some(clip) = a.or(b) {
        first = clip
            .notes
            .iter()
            .map(|n| n.start_tick)
            .chain(clip.control_events.iter().map(|p| p.tick))
            .min()
            .unwrap_or(0);
        out.push(format!("{} notes", clip.notes.len()));
        if !clip.takes.is_empty() {
            out.push(format!(
                "Take {} · ticks {}..{}",
                clip.active_take + 1,
                clip.start_tick,
                clip.start_tick.saturating_add(clip.length_ticks)
            ));
        }
    }
    let start = a.into_iter().chain(b).map(|c| c.start_tick).min();
    let tick = start.map(|t| {
        if first == u64::MAX {
            t
        } else {
            t.saturating_add(first)
        }
    });
    (out, tick)
}

pub(crate) fn changes(before: &Project, after: &Project) -> Vec<PreviewChange> {
    let mut rows = Vec::new();
    let mut details = Vec::new();
    if before.markers != after.markers {
        details.push(format!(
            "Sections changed · {} → {} markers",
            before.markers.len(),
            after.markers.len()
        ));
    }
    if before.tempo_points != after.tempo_points
        || before.signature_points != after.signature_points
    {
        details.push("Tempo or meter map changed".into())
    }
    for (i, (a, b)) in before.mixes.iter().zip(&after.mixes).enumerate() {
        if a != b {
            details.push(format!("Mix {} captured", ["A", "B"][i]));
        }
    }
    lane_changes(
        &mut details,
        "Master volume",
        &before.master_volume_automation,
        &after.master_volume_automation,
    );
    let (a, b) = (&before.transport, &after.transport);
    delta(&mut details, "Tempo (BPM)", a.bpm, b.bpm);
    let meter = |s: TimeSignature| format!("{}/{}", s.numerator, s.denominator);
    delta(
        &mut details,
        "Meter",
        meter(a.time_signature),
        meter(b.time_signature),
    );
    let region = |r: daw_core::LoopRegion| {
        format!(
            "{} ({}–{} ticks)",
            if r.enabled { "on" } else { "off" },
            r.start_tick,
            r.end_tick
        )
    };
    delta(
        &mut details,
        "Loop",
        region(a.loop_region),
        region(b.loop_region),
    );
    delta(
        &mut details,
        "Master volume",
        before.master_volume,
        after.master_volume,
    );
    delta(
        &mut details,
        "Master mono",
        before.master_mono,
        after.master_mono,
    );
    plugins(
        &mut details,
        "Master insert",
        &before.master_effects,
        &after.master_effects,
    );
    automation(
        &mut details,
        &before.master_param_automation,
        &after.master_param_automation,
    );
    if !details.is_empty() {
        rows.push(PreviewChange {
            kind: ChangeKind::Edit,
            track_id: None,
            clip_id: None,
            listen_tick: None,
            name: "Song & master".into(),
            details,
        });
    }
    for (id, kind, old, new) in differences(before.tracks.iter(), after.tracks.iter(), |t| t.id) {
        let (old, new) = (old.map(|t| &**t), new.map(|t| &**t));
        let track = new.or(old).unwrap();
        let track_id = Some(id);
        let track_row = rows.len();
        rows.push(PreviewChange {
            kind,
            track_id,
            clip_id: None,
            listen_tick: None,
            name: track.name.clone(),
            details: track_details(old, new),
        });
        for (cid, kind, x, y) in differences(
            old.into_iter().flat_map(|t| &t.clips),
            new.into_iter().flat_map(|t| &t.clips),
            |c| c.id,
        ) {
            let clip = y.or(x).unwrap();
            let (details, listen_tick) = midi_details(x, y);
            rows.push(PreviewChange {
                kind,
                track_id,
                clip_id: Some(cid),
                name: format!("MIDI · {}", clip.name),
                details,
                listen_tick,
            });
        }
        for (cid, kind, x, y) in differences(
            old.into_iter().flat_map(Track::media_clips),
            new.into_iter().flat_map(Track::media_clips),
            |c| c.id,
        ) {
            let clip: &AudioClip = y.or(x).unwrap();
            let mut details = Vec::new();
            if x.is_none() {
                details.push(format!("Source: {}", clip.file_path));
                details.push(format!(
                    "Track {id} · ticks {}–{}",
                    clip.start_tick,
                    clip.end_tick()
                ));
            }
            if let (Some(l), Some(r)) = (x, y) {
                delta(&mut details, "Start (ticks)", l.start_tick, r.start_tick);
                delta(
                    &mut details,
                    "Active take",
                    l.active_take + 1,
                    r.active_take + 1,
                );
                delta(&mut details, "Mute", l.muted, r.muted);
                delta(&mut details, "Gain", l.gain, r.gain);
                delta(&mut details, "Fade in", l.fade_in_ticks, r.fade_in_ticks);
                delta(&mut details, "Fade out", l.fade_out_ticks, r.fade_out_ticks);
                delta(&mut details, "Follow tempo", l.follow_tempo, r.follow_tempo);
                delta(
                    &mut details,
                    "Length (ticks)",
                    l.length_ticks,
                    r.length_ticks,
                );
            } else if !clip.takes.is_empty() {
                details.push(format!(
                    "Take {} · ticks {}..{}",
                    clip.active_take + 1,
                    clip.start_tick,
                    clip.end_tick()
                ));
            }
            let audio_listen_tick = match (x, y) {
                (Some(l), Some(r))
                    if l.start_tick == r.start_tick
                        && l.length_ticks == r.length_ticks
                        && l.gain == r.gain
                        && l.fade_in_ticks == r.fade_in_ticks
                        && l.fade_out_ticks != r.fade_out_ticks =>
                {
                    let tail = l.fade_out_ticks.max(r.fade_out_ticks);
                    Some(r.end_tick().saturating_sub(tail))
                }
                _ => x.into_iter().chain(y).map(|c| c.start_tick).min(),
            };
            rows.push(PreviewChange {
                kind,
                track_id,
                clip_id: Some(cid),
                name: format!("Audio · {}", clip.name),
                listen_tick: audio_listen_tick,
                details,
            });
        }
        let clips = rows.len() - track_row - 1;
        if clips > 0 && rows[track_row].details.is_empty() {
            rows[track_row]
                .details
                .push(format!("Changed clips on this track: {clips}"));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::tests::TestHost;

    #[test]
    fn duration_only_edit_cues_the_first_changed_release() {
        let mut host = TestHost::default();
        let track = host.project.add_track("Held glass").unwrap();
        let clip = host
            .project
            .add_clip(track, "Long phrase", 960, 23_040)
            .unwrap();
        let note = host
            .project
            .add_note(track, clip, 70, 93, 3600, 8800)
            .unwrap();
        for (duration, expected) in [(10_000_u64, 8800), (6000, 6000)] {
            let result = call_tool(&mut host, "batch", &json!({"dry_run":true,"actions":[
                {"tool":"edit_midi_notes","args":{"track":track,"clip":clip,"note_ids":[note],"duration_ticks":duration}}
            ]})).unwrap();
            assert_eq!(result["listen_tick"], 960 + 3600 + expected);
        }
        // A velocity edit changes the attack; do not move the cue in that case.
        let result = call_tool(&mut host, "batch", &json!({"dry_run":true,"actions":[
            {"tool":"edit_midi_notes","args":{"track":track,"clip":clip,"note_ids":[note],"duration_ticks":6000,"velocity":106}}
        ]})).unwrap();
        assert_eq!(result["listen_tick"], 960 + 3600);
    }

    #[test]
    fn audition_cue_follows_a_late_edit_in_a_long_clip() {
        let mut host = TestHost::default();
        let t = host.project.add_track("Lead").unwrap();
        let c = host.project.add_clip(t, "Phrase", 3840, 16 * 3840).unwrap();
        host.project.add_note(t, c, 60, 100, 0, 480).unwrap();
        let n = host
            .project
            .add_note(t, c, 64, 100, 8 * 3840 + 120, 480)
            .unwrap();
        let r=call_tool(&mut host,"batch",&json!({"dry_run":true,"actions":[
            {"tool":"edit_midi_notes","args":{"track":t,"clip_id":c,"note_ids":[n],"velocity":80}}
        ]})).unwrap();
        assert_eq!(r["listen_tick"], 9 * 3840 + 120);
        assert_eq!(
            r["changes"][0]["details"][0],
            "Changed clips on this track: 1"
        );
        let status = call_tool(
            &mut host,
            "get_preview_status",
            &json!({"preview_id":r["preview_id"]}),
        )
        .unwrap();
        assert_eq!(status["listen_tick"], r["listen_tick"]);
        assert_eq!(status["direction"], "A");
        assert_eq!(status["selected"], true);
    }

    #[test]
    fn preview_shows_indirect_clip_deletions_and_unchanged_actions() {
        let mut host = TestHost::default();
        let tid = host.project.add_track("Unused").unwrap();
        let cid = host.project.add_clip(tid, "Verse", 0, 960).unwrap();
        let before = host.project.clone();
        let response = call_tool(&mut host, "batch", &json!({"dry_run":true,"actions":[
            {"tool":"edit_midi_notes","args":{"track":tid,"clip_id":cid,"all":true,"velocity":112}},
            {"tool":"delete_track","args":{"track":tid}}
        ]})).unwrap();
        assert_eq!(
            response["results"][0]["skipped"],
            "No notes matched the selection"
        );
        assert_eq!(response["change_count"], 2);
        assert_eq!(response["changes"][0]["track_id"], tid);
        assert_eq!(response["changes"][1]["clip_id"], cid);
        assert_eq!(response["changes"][1]["kind"], "remove");
        assert_eq!(host.project, before);
        assert_eq!(host.edits.undo_len(), 0);
    }

    #[test]
    fn new_track_summaries_include_volume_and_pan() {
        let mut host = TestHost::default();
        let a = call_tool(
            &mut host,
            "batch",
            &json!({"dry_run":true,"actions":[
                {"tool":"create_track","args":{"name":"FM Keys","volume":0.05,"pan":-0.95}}
            ]}),
        )
        .unwrap();
        let b = call_tool(
            &mut host,
            "batch",
            &json!({"dry_run":true,"actions":[
                {"tool":"create_track","args":{"name":"FM Keys","volume":1.4,"pan":0.95}}
            ]}),
        )
        .unwrap();
        let da = a["changes"][0]["details"].to_string();
        let db = b["changes"][0]["details"].to_string();
        assert_ne!(da, db);
        assert!(da.contains("0.05") && da.contains("-0.95"), "{da}");
        assert!(db.contains("1.4") && db.contains("0.95"), "{db}");
    }

    #[test]
    fn noop_batch_with_keep_previous_false_preserves_existing_choices() {
        let mut host = TestHost::default();
        let tid = host.project.tracks[0].id;
        let cid = host.project.tracks[0].clips[0].id;
        let a = call_tool(
            &mut host,
            "batch",
            &json!({"dry_run":true,"keep_previous":true,"actions":[
                {"tool":"set_track_mix","args":{"track":tid,"volume":0.4}}
            ]}),
        )
        .unwrap();
        let b = call_tool(
            &mut host,
            "batch",
            &json!({"dry_run":true,"keep_previous":true,"actions":[
                {"tool":"set_track_mix","args":{"track":tid,"volume":0.5}}
            ]}),
        )
        .unwrap();
        let noop = call_tool(
            &mut host,
            "batch",
            &json!({"dry_run":true,"keep_previous":false,"actions":[
                {"tool":"edit_midi_notes","args":{"track":tid,"clip_id":cid,"pitch_filter":"C8","velocity":100}}
            ]}),
        )
        .unwrap();
        assert_eq!(noop["change_count"], 0, "{noop:#}");
        assert_eq!(noop["staged"], false);
        assert!(noop["preview_id"].is_null());
        let status = call_tool(&mut host, "get_preview_status", &json!({})).unwrap();
        let pending_ids: Vec<&str> = status["previews"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["preview_id"].as_str())
            .collect();
        assert!(pending_ids.contains(&a["preview_id"].as_str().unwrap()));
        assert!(pending_ids.contains(&b["preview_id"].as_str().unwrap()));
    }

    #[test]
    fn transport_play_honors_position_and_stop_rejects_position() {
        let mut host = TestHost::default();
        let r = call_tool(
            &mut host,
            "transport",
            &json!({"action":"play","position":"2.1.1"}),
        )
        .unwrap();
        assert_eq!(r["playhead_tick"], 3_840);
        assert_eq!(r["playing"], true);
        assert!(
            call_tool(
                &mut host,
                "transport",
                &json!({"action":"stop","position":"2.1.1"}),
            )
            .is_err()
        );
    }

    #[test]
    fn preview_summarizes_net_mix_and_note_changes_and_exposes_all_targets() {
        let mut host = TestHost::default();
        let t = &host.project.tracks[0];
        let (id, cid, nid) = (t.id, t.clips[0].id, t.clips[0].notes[0].id);
        let velocity = if t.clips[0].notes[0].velocity == 100 {
            90
        } else {
            100
        };
        let r = call_tool(&mut host, "batch", &json!({"dry_run":true,"actions":[
            {"tool":"set_track_mix","args":{"track":id,"volume":0.4}},
            {"tool":"set_track_mix","args":{"track":id,"volume":0.3}},
            {"tool":"edit_midi_notes","args":{"track":id,"clip_id":cid,"note_ids":[nid],"velocity":velocity}}
        ]})).unwrap();
        assert_eq!(r["change_count"], 2);
        assert!(
            r["changes"][0]["details"][0]
                .as_str()
                .unwrap()
                .ends_with("→ 0.3")
        );
        assert!(
            r["changes"][1]["details"][0]
                .as_str()
                .unwrap()
                .contains("1 edited")
        );
        let big = host.project.add_track("Many clips").unwrap();
        for i in 0..130 {
            host.project.add_clip(big, "Beat", i * 960, 960).unwrap();
        }
        let r = call_tool(
            &mut host,
            "batch",
            &json!({"dry_run":true,"actions":[
                {"tool":"delete_track","args":{"track":big}}
            ]}),
        )
        .unwrap();
        assert_eq!(r["change_count"], 131);
        assert_eq!(r["changes"].as_array().unwrap().len(), 128);
        assert_eq!(host.preview.as_ref().unwrap().changes().len(), 131);
    }

    #[test]
    fn loop_tail_disclosure_reports_shared_repeats_and_partial_ending() {
        let mut before = Project::default();
        let tid = before.add_track("Lead").unwrap();
        let cid = before.add_clip(tid, "Loop", 0, 2_400).unwrap();
        before.add_note(tid, cid, 60, 100, 0, 240).unwrap();
        before.add_note(tid, cid, 64, 100, 600, 240).unwrap();
        {
            let c = before.clip_mut(tid, cid).unwrap();
            c.looped = true;
            c.loop_length_ticks = Some(960); // 2 full repeats + 480-tick partial ending
        }
        let mut after = before.clone();
        let c = after.clip_mut(tid, cid).unwrap();
        c.notes[0].pitch = 64;
        c.notes[1].pitch = 60;
        let ch = changes(&before, &after);
        let text = ch
            .iter()
            .flat_map(|item| item.details.iter())
            .cloned()
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(text.contains("2 full repeat(s)"), "{text}");
        assert!(text.contains("480-tick partial ending"), "{text}");
        assert!(
            text.contains("Partial last repeat occurrences changed"),
            "{text}"
        );
    }
}
