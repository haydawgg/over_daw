use super::*;
use daw_core::{DecodedAudio, PPQ, steps::Hit};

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
fn chord_updates_keep_player_cues_and_refresh_only_generated_names() {
    let mut a = DawApp::new();
    a.lab_action(Action::Print(blank())).unwrap();
    let mut h = a.project.song_lab.harmony.unwrap();
    let (bass, b) = h.parts[0];
    let (keys, k) = h.parts[1];
    a.project.clip_mut(bass, b[0]).unwrap().name = "shuttle".into();
    a.project.clip_mut(keys, k[1]).unwrap().name = "loom".into();
    a.project.clip_mut(keys, k[2]).unwrap().notes[0].velocity = 37;
    let original = a.project.clone();
    h.chords[0] = (2, true);
    h.chords[1] = (9, false);
    h.locked[2] = true;
    a.lab_action(Action::Print(h)).unwrap();
    let reopened = reopen(&a.project);
    assert_eq!(reopened.clip(bass, b[0]).unwrap().name, "shuttle");
    assert_eq!(reopened.clip(keys, k[1]).unwrap().name, "loom");
    assert_eq!(reopened.clip(keys, k[0]).unwrap().name, "Dm");
    assert_eq!(reopened.clip(bass, b[1]).unwrap().name, "A");
    assert_eq!(reopened.clip(keys, k[2]), original.clip(keys, k[2]));
    assert_eq!(reopened.clip(keys, k[1]).unwrap().notes[0].pitch, 69);
    assert_eq!(reopened.clip(bass, b[0]).unwrap().notes[0].pitch, 38);
    a.perform_undo(1.);
    assert_eq!(a.project, original);
}

#[test]
fn chord_players_follow_a_copied_intro_in_mixed_meter_without_unlocking_custom_bars() {
    let mut a = DawApp::new();
    let initial_bar = a.project.signature_map().bar_tick(1);
    a.project.signature_points.push(daw_core::SignaturePoint {
        tick: initial_bar,
        signature: daw_core::TimeSignature {
            numerator: 7,
            denominator: 8,
        },
    });
    let intro = a.project.add_section(0, "Pickup");
    a.project.add_section(initial_bar, "Lanterns");
    let mut h = blank();
    h.first_bar = 1;
    h.chords = [(5, true), (3, true), (8, false), (2, true)];
    a.lab_action(Action::Print(h)).unwrap();
    let original = a.project.song_lab.harmony.unwrap();
    let (keys, bars) = original.parts[1];
    let p = &mut a.project;
    p.clip_mut(keys, bars[3]).unwrap().notes[0].velocity = 33;
    let copy = p.copy_section_to(intro, initial_bar).unwrap();
    let moved = p.song_lab.harmony.unwrap();
    assert_eq!(moved.first_bar, 2);
    assert_eq!(moved.parts, original.parts);
    assert_eq!(p.clip(keys, bars[0]).unwrap().start_tick, initial_bar * 2);
    let mut stale = p.clone();
    stale.song_lab.harmony = Some(original);
    assert_eq!(reopen(&stale).song_lab.harmony, Some(moved));
    // Deleting that arrangement copy restores the original position and
    // the captured expressive edit, without moving or renumbering the parts.
    let mut deleted = p.clone();
    assert!(deleted.delete_section(copy));
    assert_eq!(deleted.song_lab.harmony, Some(original));
    assert_eq!(deleted.clip(keys, bars[3]).unwrap().notes[0].velocity, 33);

    a.project = reopen(p);
    let before = a.project.clone();
    let mut revised = moved;
    revised.chords[1].1 = false;
    revised.chords[3].1 = false;
    assert!(a.lab_action(Action::Print(revised)).is_err());
    assert_eq!(a.project, before);
    revised.locked[3] = true;
    revised.chords[3] = moved.chords[3];
    a.lab_action(Action::Print(revised)).unwrap();
    assert_eq!(a.project.clip(keys, bars[1]).unwrap().notes[1].pitch, 67);
    assert_eq!(a.project.clip(keys, bars[3]), before.clip(keys, bars[3]));
    a.perform_undo(1.);
    assert_eq!(a.project.song_lab.harmony, Some(moved));
    assert_eq!(a.project.clip(keys, bars[1]), before.clip(keys, bars[1]));
}

#[test]
fn moving_an_intro_reanchors_players_but_still_protects_linked_chords() {
    let mut a = DawApp::new();
    let bar = a.project.signature_map().bar_tick(1);
    let mut h = blank();
    h.first_bar = 1;
    a.lab_action(Action::Print(h)).unwrap();
    let (track, ids) = a.project.song_lab.harmony.unwrap().parts[1];
    a.lab_action(Action::Place((track, ids[1]), 7)).unwrap();
    a.project.move_section(0, bar, 5 * bar).unwrap();
    let mut moved = a.project.song_lab.harmony.unwrap();
    assert_eq!(moved.first_bar, 0);
    let before = a.project.clone();
    moved.chords[1] = (4, true);
    assert!(a.lab_action(Action::Print(moved)).is_err());
    assert_eq!(a.project, before);
    assert_eq!(a.project.linked_copies(ids[1]).len(), 2);
}

#[test]
fn a_displaced_player_in_one_part_is_not_an_intact_chord_lane() {
    let mut a = DawApp::new();
    a.lab_action(Action::Print(blank())).unwrap();
    let h = a.project.song_lab.harmony.unwrap();
    let (bass, clips) = h.parts[0];
    a.project.clip_mut(bass, clips[1]).unwrap().start_tick += 120;
    let bar = a.project.signature_map().bar_tick(1);
    assert!(a.project.insert_time(0, bar));
    assert_eq!(a.project.song_lab.harmony, Some(h));
    let mut revised = h;
    revised.chords[1] = (5, true);
    let before = a.project.clone();
    assert!(a.lab_action(Action::Print(revised)).is_err());
    assert_eq!(a.project, before);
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

#[test]
fn follow_matches_the_nearest_real_attack_across_guide_wraps() {
    let mut a = DawApp::new();
    let p = &mut a.project;
    let t = p.add_track("Follower").unwrap();
    let c = p.add_clip(t, "Eight pulses", 0, 4 * 960).unwrap();
    let g = p.add_clip(t, "Guide", 4000, 960).unwrap();
    // After a cycle wraps the next attack may be closer than the last one.
    p.add_note(t, g, 36, 100, 0, 30).unwrap();
    for start in [0, 100, 500, 930, 1890, 3820] {
        p.add_note(t, c, 42, 87, start, 15).unwrap();
    }
    let groove = arrange::Groove {
        guide: (t, g),
        target: (t, c),
        strength: 50,
        kick: true,
    };
    let starts = |p: &Project| {
        p.clip(t, c)
            .unwrap()
            .notes
            .iter()
            .map(|n| n.start_tick)
            .collect::<Vec<_>>()
    };
    let original = starts(&a.project);
    a.lab_action(Action::Follow(groove)).unwrap();
    assert_eq!(starts(&a.project), [0, 50, 500, 945, 1905, 3820]);
    a.perform_undo(1.);
    assert_eq!(starts(&a.project), original);

    // A partial final repeat ends inside the proposed move: do not truncate
    // or lose the extra occurrence of the pickup heard at tick 3840 + 930.
    {
        let clip = a.project.clip_mut(t, c).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(3840);
        clip.length_ticks = 3840 + 948;
    }
    let edits = arrange::rhythm(&a.project, groove).unwrap();
    assert!(
        edits
            .iter()
            .all(|n| n.id != a.project.clip(t, c).unwrap().notes[3].id)
    );
    {
        let clip = a.project.clip_mut(t, c).unwrap();
        clip.looped = false;
        clip.loop_length_ticks = None;
        clip.length_ticks = 3840;
    }

    // Conversely, just after a wrap the nearest kick can be in the PREVIOUS cycle.
    // Do not invent a negative-time kick before the follower has started.
    a.project.clip_mut(t, g).unwrap().notes[0].start_tick = 936;
    a.project.clip_mut(t, c).unwrap().notes[3].start_tick = 980;
    a.lab_action(Action::Follow(arrange::Groove {
        strength: 100,
        ..groove
    }))
    .unwrap();
    assert_eq!(starts(&a.project), [0, 100, 500, 936, 1896, 3816]);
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
fn the_tempo_tab_opens_the_beats_of_the_selected_take() {
    let mut a = DawApp::new();
    let (p, (t, c)) = recording(8);
    a.project = p;
    let samples = vec![0.1; 96_000];
    a.audio_cache.insert(
        std::path::PathBuf::from("a.wav"),
        Arc::new(DecodedAudio::from_channels(
            12_000,
            samples.clone(),
            samples,
            Vec::new(),
        )),
    );
    a.selected_track_id = Some(t);
    a.selected_clip = Some(crate::SelectedClip::Audio(c));
    let before = a.project.clone();
    a.lab_action(Action::Tempo).unwrap();
    assert!(a.recording_tempo.open);
    assert_eq!(a.project, before);
}

#[test]
fn a_new_tempo_keeps_saved_takes_linked_phrases_and_chord_parts() {
    let mut a = DawApp::new();
    a.project.tracks.clear();
    a.lab_action(Action::Print(blank())).unwrap();
    let p = &mut a.project;
    let t = p.add_track("Voice").unwrap();
    let c = p.add_audio_clip(t, "Take", "a.wav", 0, 48_000).unwrap();
    p.audio_clip_mut(t, c).unwrap().takes = ["a.wav", "b.wav"]
        .map(|path| daw_core::AudioTake {
            recording_gaps: vec![],
            recording_errors: 0,
            name: path.to_owned(),
            file_path: path.to_owned(),
            offset_secs: 0.,
        })
        .to_vec();
    let saved = p.save_take_version(t, "First").unwrap();
    let phrase = p.add_track("Phrase").unwrap();
    let first = p.add_clip(phrase, "Idea", 0, 3840).unwrap();
    p.add_note(phrase, first, 60, 90, 7, 480).unwrap();
    a.lab_action(Action::Place((phrase, first), 1)).unwrap();
    let played = a.project.add_track("Played").unwrap();
    let loose = a.project.add_clip(played, "Loose", 0, 3840).unwrap();
    a.project.add_note(played, loose, 60, 90, 77, 300).unwrap();

    let before = a.project.clone();
    let plan = before
        .plan_tempo(
            &daw_core::Performance {
                beats: (0..24).map(|i| 0.5 + f64::from(i) * 0.7).collect(),
                downbeat: 0,
                bar: None,
                slack: 0.0,
                exact: Vec::new(),
                others: daw_core::OtherParts::WithRecording,
            },
            0.0,
        )
        .unwrap();
    a.edit(Sync::TRACKS, |a| a.project.apply_tempo_plan(&plan))
        .unwrap();
    let p = &a.project;
    assert_ne!(p.audio_clip(t, c), before.audio_clip(t, c));
    assert_ne!(p.clip(played, loose), before.clip(played, loose));
    // Phrases that repeat and chords are written on bars.
    for track in before.tracks.iter().filter(|t| t.id != played) {
        assert_eq!(p.track(track.id).unwrap().clips, track.clips);
    }
    assert_eq!(p.song_lab.harmony, before.song_lab.harmony);
    a.edit(Sync::SEQUENCE, |a| {
        a.project.clip_mut(phrase, first).unwrap().notes[0].pitch = 67;
    });
    let copies = &a.project.track(phrase).unwrap().clips;
    assert_eq!(copies.len(), 2);
    assert!(copies.iter().all(|c| c.notes[0].pitch == 67));
    let mut p = a.project.clone();
    p.set_audio_clip_take(t, c, 1);
    p.switch_take_version(t, saved, |_| false).unwrap();
    assert_eq!(p.audio_clip(t, c).unwrap().active_take, 0);
}

#[test]
fn pitch_scan_corrects_a_sustained_tone_and_leaves_edges_alone() {
    let (mut p, pair) = recording(1);
    let samples = (0..12_000)
        .map(|i| (i as f32 * std::f32::consts::TAU * 445. / 12_000.).sin())
        .collect();
    let scan = input(&p, pair, samples).scan().unwrap();
    let notes = &scan.notes;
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
