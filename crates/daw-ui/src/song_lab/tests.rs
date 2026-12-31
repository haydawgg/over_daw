use super::*;
use daw_core::{AudioTake, DecodedAudio, PPQ, TempoPoint, steps::Hit};

fn reopen(p: &Project) -> Project {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lab.overdaw.json");
    p.save_to_file(&file).unwrap();
    Project::load_from_file(&file).unwrap()
}

#[test]
fn linked_notes_reopen_follow_widget_edits_and_detach() {
    let mut a = DawApp::new();
    let t = a.project.add_track("Phrase").unwrap();
    let id = a.project.add_clip(t, "Idea", 0, 3840).unwrap();
    a.project.add_note(t, id, 60, 90, 0, 480).unwrap();
    let before = a.project.clone();
    assert!(!serde_json::to_string(&before).unwrap().contains("song_lab"));
    assert!(a.lab_action(Action::Place((t, id), 0)).is_err());
    assert_eq!(a.project, before);
    a.lab_action(Action::Place((t, id), 1)).unwrap();
    a.project = reopen(&a.project);
    let other = a.project.linked_copies(id)[1];
    let local = a.project.clip(t, id).unwrap().notes[0].id;
    assert_ne!(a.project.clip(t, other).unwrap().notes[0].id, local);
    a.edits.begin_frame(Some(a.project.clone()));
    a.project.clip_mut(t, other).unwrap().notes[0].pitch = 64;
    a.edits.commit_frame(&mut a.project, false, true);
    let n = a.project.clip(t, id).unwrap().notes[0];
    assert_eq!((n.id, n.pitch), (local, 64));
    a.lab_action(Action::Unique((t, other))).unwrap();
    a.edit(Sync::SEQUENCE, |a| {
        a.project.clip_mut(t, id).unwrap().notes[0].pitch = 62
    });
    assert_eq!(a.project.clip(t, other).unwrap().notes[0].pitch, 64);
    a.perform_undo(1.);
    a.perform_undo(2.);
    assert_eq!(a.project.linked_copies(id), [id, other]);
}

#[test]
fn step_edits_propagate_and_a_split_breaks_the_link() {
    let mut a = DawApp::new();
    let t = a.project.add_track("Beat").unwrap();
    let id = a.project.add_pattern(t, 0).unwrap();
    a.lab_action(Action::Place((t, id), 2)).unwrap();
    let other = a.project.linked_copies(id)[1];
    let mut pattern = *a.project.clip(t, id).unwrap().pattern.clone().unwrap();
    pattern.set(0, 0, 2, Some(Hit::default()));
    a.edit(Sync::SEQUENCE, |a| {
        assert!(a.project.update_pattern(t, id, pattern))
    });
    let b = a.project.clip(t, other).unwrap();
    assert!(b.pattern_in_sync());
    assert_eq!(b.notes.len(), 1);
    assert_ne!(b.notes[0].id, a.project.clip(t, id).unwrap().notes[0].id);
    a.edit(Sync::SEQUENCE, |a| {
        a.project.split_midi_clip(t, id, 960).unwrap()
    });
    assert!(a.project.linked_copies(other).is_empty());
}

/// The first prototype kept links inside `song_lab`.
#[test]
fn links_saved_by_the_first_prototype_still_follow() {
    let mut a = DawApp::new();
    let t = a.project.add_track("Phrase").unwrap();
    let id = a.project.add_clip(t, "Idea", 0, 3840).unwrap();
    let note = a.project.add_note(t, id, 60, 90, 0, 480).unwrap();
    a.lab_action(Action::Place((t, id), 1)).unwrap();
    let other = a.project.linked_copies(id)[1];
    let mut json = serde_json::to_value(&a.project).unwrap();
    let song = json.as_object_mut().unwrap();
    song.remove("phrase_links");
    song.insert(
        "song_lab".into(),
        serde_json::json!({ "links": [{ "track": t, "clips": [id, other] }] }),
    );
    let (opened, notes) = Project::from_json_with_report(&json.to_string()).unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    a.project = opened;
    assert_eq!(a.project.linked_copies(id), [id, other]);
    assert!(
        !serde_json::to_string(&a.project)
            .unwrap()
            .contains("song_lab")
    );
    a.edit(Sync::SEQUENCE, |a| {
        a.project.clip_mut(t, id).unwrap().notes[0].pitch = 64
    });
    let copy = a.project.clip(t, other).unwrap().notes[0];
    assert_eq!(copy.pitch, 64);
    assert_ne!(copy.id, note);
}

#[test]
fn chord_changes_are_atomic_and_preserve_custom_bars() {
    let mut a = DawApp::new();
    a.lab_action(Action::Print(blank())).unwrap();
    a.project = reopen(&a.project);
    let mut h = a.project.song_lab.harmony.unwrap();
    let (bass, bars) = h.parts[0];
    let (keys, k) = h.parts[1];
    a.project.clip_mut(keys, k[2]).unwrap().notes[0].velocity = 34;
    let before = a.project.clone();
    h.chords[0] = (2, true);
    h.chords[2] = (5, true);
    assert!(a.lab_action(Action::Print(h)).is_err());
    assert_eq!(a.project, before);
    h.locked[2] = true;
    h.chords[2] = (0, false);
    a.lab_action(Action::Print(h)).unwrap();
    assert_eq!(a.project.clip(keys, k[2]), before.clip(keys, k[2]));
    assert_eq!(a.project.clip(bass, bars[0]).unwrap().notes[0].pitch, 38);
    assert_eq!(a.project.clip(keys, k[0]).unwrap().notes[1].pitch, 65);
    assert_eq!(a.project.tracks.len(), before.tracks.len());
    a.perform_undo(1.);
    assert_eq!(a.project.song_lab, before.song_lab);
}

#[test]
fn swap_keeps_the_existing_mix_and_rejects_plugin_replacement() {
    let mut p = Project::default();
    let t = arrange::new_sound(&mut p, Role::WarmElectricBass).unwrap();
    let old = p.track(t).unwrap().clone();
    arrange::replace_sound(&mut p, t, Role::StringsPad).unwrap();
    let changed = p.track(t).unwrap();
    assert_eq!(changed.clap_effects, old.clap_effects);
    assert_eq!(changed.volume, old.volume);
    assert_ne!(changed.patch, old.patch);
    let kit = arrange::new_sound(&mut p, Role::AcousticKit).unwrap();
    assert!(arrange::replace_sound(&mut p, kit, Role::SynthBass).is_err());
}

#[test]
fn guide_strength_preserves_pickups_and_lengths() {
    let mut a = DawApp::new();
    let p = &mut a.project;
    let t = p.add_track("Follower").unwrap();
    let c = p.add_clip(t, "Bass", 0, 3840).unwrap();
    let g = p.add_clip(t, "Guide", 3840, 1920).unwrap();
    p.add_note(t, g, 36, 100, 480, 120).unwrap();
    for start in [10, 400, 2320] {
        p.add_note(t, c, 40, 90, start, 80).unwrap();
    }
    a.lab_action(Action::Follow(arrange::Groove {
        guide: (t, g),
        target: (t, c),
        strength: 50,
        kick: true,
    }))
    .unwrap();
    let moved = &a.project.clip(t, c).unwrap().notes;
    assert_eq!(
        moved.iter().map(|n| n.start_tick).collect::<Vec<_>>(),
        [10, 440, 2360]
    );
    assert!(moved.iter().all(|n| n.duration_ticks == 80));
}

fn recording(seconds: u64) -> (Project, Pair) {
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.bpm = 120.;
    let t = p.add_track("Voice").unwrap();
    let c = p
        .add_audio_clip(t, "Take", "a.wav", 0, seconds * 2 * u64::from(PPQ))
        .unwrap();
    (p, (t, c))
}
fn input(p: &Project, (track, c): Pair, samples: Vec<f32>) -> Input {
    Input {
        track,
        clip: p.audio_clip(track, c).unwrap().clone(),
        map: p.tempo_map(),
        meter: p.transport.time_signature,
        source: Arc::new(DecodedAudio::from_channels(
            12_000,
            samples.clone(),
            samples,
            Vec::new(),
        )),
    }
}

#[test]
fn named_comp_recalls_the_original_across_a_later_swipe() {
    let (mut p, (t, c)) = recording(2);
    p.audio_clip_mut(t, c).unwrap().takes = ["a.wav", "b.wav"]
        .into_iter()
        .map(|path| AudioTake {
            recording_gaps: vec![],
            recording_errors: 0,
            name: path.to_string(),
            file_path: path.to_string(),
            offset_secs: 0.,
        })
        .collect();
    record::save_comp(&mut p, t, "First").unwrap();
    assert!(p.comp_audio_take_range(t, c, 1, 960, 1920));
    record::save_comp(&mut p, t, "Second").unwrap();
    let mut p = reopen(&p);
    record::recall(&mut p, 0, t).unwrap();
    assert!(
        p.track(t)
            .unwrap()
            .audio_clips
            .iter()
            .all(|c| c.active_take == 0)
    );
    record::recall(&mut p, 1, t).unwrap();
    assert!(
        p.track(t)
            .unwrap()
            .audio_clips
            .iter()
            .any(|c| c.active_take == 1)
    );
}

#[test]
fn tempo_scan_and_map_preserve_the_recording_and_refuse_existing_parts() {
    let (mut p, pair) = recording(20);
    let clicks = (0..240_000)
        .map(|i| if i % 6000 < 240 { 1. } else { 0. })
        .collect();
    let scan = input(&p, pair, clicks).scan(false).unwrap();
    let Analysis::Tempo { bpm, .. } = scan.result else {
        panic!()
    };
    assert!((bpm - 120.).abs() < 2., "{bpm}");
    let mut other = p.clone();
    other.add_clip(pair.0, "Existing", 0, 100).unwrap();
    assert!(record::adopt(&mut other, &scan.input, 100., vec![]).is_err());
    record::adopt(
        &mut p,
        &scan.input,
        100.,
        vec![TempoPoint {
            tick: 3840,
            bpm: 98.,
        }],
    )
    .unwrap();
    let clip = p.audio_clip(pair.0, pair.1).unwrap();
    assert!((p.tempo_map().tick_to_seconds(clip.end_tick()) - 20.).abs() < 0.002);
    assert!(!scan.input.matches(&p));
}

#[test]
fn pitch_scan_corrects_a_sustained_tone_and_leaves_edges_alone() {
    let (mut p, pair) = recording(1);
    let samples = (0..12_000)
        .map(|i| (i as f32 * std::f32::consts::TAU * 445. / 12_000.).sin())
        .collect();
    let scan = input(&p, pair, samples).scan(true).unwrap();
    let Analysis::Pitch(notes) = scan.result else {
        panic!()
    };
    assert_eq!(notes[0].reading.midi_note, 69);
    record::tune(&mut p, &scan.input, notes[0], 0, 1.).unwrap();
    let clips = &p.track(pair.0).unwrap().audio_clips;
    assert_eq!(clips.len(), 3);
    assert_eq!(clips.iter().filter(|c| c.has_pitch_shift()).count(), 1);
    assert!(
        clips
            .iter()
            .any(|c| (-22.0..-17.0).contains(&c.detune_cents))
    );
    assert!(clips.iter().all(|c| c.file_path == "a.wav"));
    assert!(record::tune(&mut p, &scan.input, notes[0], 1, 1.).is_err());
}
