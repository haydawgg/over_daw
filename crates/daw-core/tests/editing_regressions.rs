#![allow(clippy::unwrap_used)]

use daw_core::{MAX_VCAS, MidiControlKind as K, Project};

fn song() -> (Project, u64) {
    let mut p = Project::default();
    p.tracks.clear();
    let t = p.add_track("Keys").unwrap();
    (p, t)
}

fn controls(p: &Project) -> Vec<(u64, i16)> {
    p.compile_sequence()
        .control_events
        .iter()
        .map(|v| (v.tick, v.value))
        .collect()
}

#[test]
fn duplicate_vca_preserves_original_mix_on_reopen() {
    let (mut p, t) = song();
    let ids: Vec<_> = (0..MAX_VCAS)
        .map(|i| p.add_vca_track(format!("Fader {i}")).unwrap())
        .collect();
    let last = *ids.last().unwrap();
    assert!(p.set_track_vca(t, Some(last)));
    p.track_mut(last).unwrap().volume = 0.0;
    assert!(p.add_vca_track("No room").is_none());
    assert!(p.duplicate_track(ids[0]).is_none());
    let reopened = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    assert_eq!(reopened.track(t).unwrap().vca, Some(last));
}

#[test]
fn joining_preserves_controller_order_at_a_shared_tick() {
    let (mut p, t) = song();
    let b = p.add_clip(t, "Later", 960, 960).unwrap();
    let a = p.add_clip(t, "Earlier", 0, 1920).unwrap();
    p.add_control_point(t, b, K::ProgramChange, 0, 11).unwrap();
    p.add_control_point(t, a, K::ProgramChange, 960, 42)
        .unwrap();
    p.add_note(t, b, 60, 100, 100, 200).unwrap();
    let before = controls(&p);
    assert_eq!(before, vec![(960, 11), (960, 42)]);
    let midi_programs = |project: &Project| {
        let bytes = daw_core::export_project_to_midi_bytes(project).unwrap();
        daw_core::import_midi_bytes(&bytes).unwrap().tracks[0]
            .control_events
            .iter()
            .map(|p| (p.tick, p.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(midi_programs(&p), before);
    assert_eq!(p.join_clips(t, &[a, b]), Some(a));
    assert_eq!((controls(&p), midi_programs(&p)), (before.clone(), before));
}

#[test]
fn join_does_not_silently_drop_recorded_alternates() {
    let (mut p, t) = song();
    let old = p.add_clip(t, "Old", 0, 3840).unwrap();
    p.add_note(t, old, 60, 100, 0, 960).unwrap();
    let new = p.add_clip(t, "New", 0, 3840).unwrap();
    p.add_note(t, new, 64, 100, 0, 960).unwrap();
    assert_eq!(p.replace_midi_under(t, new, (0, 3840)).stacked_takes, 1);
    let next = p.add_clip(t, "Next", 3840, 3840).unwrap();
    p.add_note(t, next, 67, 100, 0, 960).unwrap();
    let before = p.clone();
    assert_eq!(p.join_clips(t, &[new, next]), None);
    assert_eq!(p, before);
    let reopened = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    assert_eq!(reopened.clip(t, new).unwrap().takes[0].notes[0].pitch, 60);
}

#[test]
fn punch_keeps_the_pitch_of_notes_in_bar_padding() {
    let (mut p, t) = song();
    let old = p.add_clip(t, "Old", 0, 3840).unwrap();
    p.add_control_point(t, old, K::PitchBend, 600, 4096)
        .unwrap();
    p.add_note(t, old, 69, 90, 1920, 960).unwrap();
    let new = p.add_clip(t, "New", 0, 3840).unwrap();
    p.add_note(t, new, 60, 90, 0, 960).unwrap();
    p.add_control_point(t, new, K::PitchBend, 0, 0).unwrap();
    p.replace_midi_under(t, new, (0, 960));
    assert!(
        p.clip(t, new)
            .unwrap()
            .notes
            .iter()
            .any(|n| n.start_tick == 1920 && n.pitch == 69)
    );
    assert_eq!(
        controls(&p)
            .into_iter()
            .rfind(|(tick, _)| *tick <= 1920)
            .unwrap()
            .1,
        4096
    );
}

#[test]
fn importing_a_template_does_not_join_an_unrelated_vca() {
    let (mut src, t) = song();
    let group = src.add_vca_track("Strings").unwrap();
    assert!(src.set_track_vca(t, Some(group)));
    let saved = src.track_template(t).unwrap().to_json_pretty().unwrap();
    let (mut dst, _) = song();
    let other = dst.add_vca_track("Muted drums").unwrap();
    assert_eq!(group, other);
    dst.track_mut(other).unwrap().volume = 0.;
    let imported = dst
        .add_track_from_template(&daw_core::TrackTemplate::from_json(&saved).unwrap(), None)
        .unwrap();
    assert_eq!(dst.track(imported).unwrap().vca, None);
}

#[test]
fn split_then_switch_uses_the_selected_recordings_timeline() {
    let (mut p, t) = song();
    p.transport.bpm = 120.;
    let c = p.add_audio_clip(t, "Two files", "a.wav", 0, 3840).unwrap();
    let a = p.audio_clip_mut(t, c).unwrap();
    a.source_window_secs = Some(2.);
    a.warp_markers = vec![daw_core::WarpMarker {
        offset_ticks: 1920,
        source_secs: 1.5,
    }];
    a.takes = ["a.wav", "b.wav"]
        .into_iter()
        .map(|path| daw_core::AudioTake {
            file_path: path.into(),
            name: path.into(),
            offset_secs: 0.,
            recording_errors: 0,
            recording_gaps: vec![],
        })
        .collect();
    let mut reference = p.clone();
    assert!(reference.set_audio_clip_take(t, c, 1));
    let right = reference.split_audio_clip(t, c, 1920).unwrap()[1];
    let expected = reference.audio_clip(t, right).unwrap().offset_secs;
    assert_eq!(expected, 1.);
    let r = p.split_audio_clip(t, c, 1920).unwrap()[1];
    let mut p = Project::from_json(&p.to_json_pretty().unwrap()).unwrap();
    let mut repeated = p.clone();
    let tail = repeated.split_audio_clip(t, r, 2880).unwrap()[1];
    assert!(repeated.set_audio_clip_take(t, tail, 1));
    let last = repeated.audio_clip(t, tail).unwrap();
    assert_eq!(last.offset_secs, 1.5);
    assert_eq!(last.source_window_secs, Some(0.5));

    assert!(p.set_audio_clip_take(t, r, 1));
    let piece = p.audio_clip(t, r).unwrap();
    assert_eq!(piece.offset_secs, expected);
    assert!(!piece.follow_tempo);
    assert_eq!(piece.source_window_secs, Some(1.0));
}

#[test]
fn incompatible_copy_keeps_the_destination_plugin_automation() {
    let (mut p, src) = song();
    let dst = p.add_track("Other").unwrap();
    for (id, plugin, tick) in [
        (src, "org.example.delay", 0),
        (dst, "org.example.filter", 1440),
    ] {
        let track = p.track_mut(id).unwrap();
        track.clap_effects = vec![daw_core::ClapPluginConfig {
            plugin_id: plugin.into(),
            ..Default::default()
        }];
        let mut lane = daw_core::AutomationLane {
            enabled: true,
            points: vec![],
        };
        lane.insert_point(tick, 0.75);
        track.param_automation.push(daw_core::ParamLane {
            plugin_uid: 0,
            slot: 1,
            param_id: 5,
            name: "Amount".into(),
            min: 0.,
            max: 1.,
            stepped: false,
            lane,
        });
    }
    let expected = p.track(dst).unwrap().param_automation.clone();
    p.duplicate_automation_in_span(src, dst, 0, 960, 960);
    assert_eq!(p.track(dst).unwrap().param_automation, expected);
}

#[test]
fn inserting_a_vca_template_at_the_limit_keeps_existing_vca_assignments() {
    let (mut p, t) = song();
    let ids: Vec<_> = (0..MAX_VCAS)
        .map(|i| p.add_vca_track(format!("Fader {i}")).unwrap())
        .collect();
    let last = *ids.last().unwrap();
    assert!(p.set_track_vca(t, Some(last)));
    let template = p.track_template(ids[0]).unwrap();
    assert!(p.add_track_from_template(&template, Some(t)).is_err());
    assert_eq!(p.track(t).unwrap().vca, Some(last));
    assert!(p.track(last).unwrap().is_vca());
}
