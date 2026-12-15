use super::*;

/// Record a composed MIDI performance through the UI recorder, then arrange,
/// mix and bounce. Set OVERDAW_SONG_DIR to retain a fresh project and WAV.
#[test]
#[ignore = "full 16-bar production session"]
fn lanterns_production_session() {
    use daw_core::{ClapPluginConfig, Waveform};
    use daw_engine::{ExportConfig, decode_audio_file, export_project_to_wav};
    const BAR: u64 = 3840;
    let mut app = DawApp::new();
    app.project = crate::blank_project();
    let lead = app.project.tracks[0].id;
    let clip = app.project.tracks[0].clips[0].id;
    app.selected_track_id = Some(lead);
    app.selected_clip = Some(SelectedClip::Midi(clip));
    app.project.name = "Lanterns".into();
    app.project.transport.loop_region.enabled = false;
    app.project.transport.bpm = 108.;
    app.project.tempo_points.clear();
    app.project.resize_clip(lead, clip, 4 * BAR);
    let _engine = crate::edit::tests::attach_engine(&mut app);
    app.recording.count_in_bars = 0;
    app.recording.midi_overdub = true;
    app.start_recording(0.);
    let phrases = [
        [76, 0, 79, 81, 0, 79, 76, 72],
        [74, 0, 72, 0, 69, 0, 72, 74],
        [76, 0, 79, 83, 0, 81, 79, 76],
        [74, 0, 0, 71, 0, 67, 69, 0],
    ];
    for (i, &pitch) in phrases.iter().flatten().enumerate() {
        if pitch == 0 {
            continue;
        }
        app.transport.playhead_tick = i as u64 * 480;
        app.record_note_on(pitch, if i % 4 == 0 { 100 } else { 82 }, 0);
        app.transport.playhead_tick += if i % 4 == 0 { 810 } else { 370 };
        app.record_note_off(pitch, 0);
    }
    app.transport.playhead_tick = 4 * BAR;
    assert!(app.finish_recording(9., true));
    let p = &mut app.project;
    let motif = p.clip(lead, clip).unwrap().notes.clone();
    assert_eq!(
        motif.len(),
        phrases.iter().flatten().filter(|&&v| v != 0).count()
    );
    p.move_clip(lead, clip, 4 * BAR);
    let t = p.track_mut(lead).unwrap();
    t.name = "Glass".into();
    t.clips[0].name = "Lanterns".into();
    t.patch.waveform = Waveform::Sine;
    t.patch.adsr.release_secs = 0.35;
    t.volume = 0.78;
    t.pan = 0.12;
    let reprise = p.add_clip(lead, "Answer", 12 * BAR, 4 * BAR).unwrap();
    for n in motif {
        if n.start_tick < 3 * BAR {
            p.add_note(
                lead,
                reprise,
                n.pitch,
                n.velocity,
                n.start_tick,
                n.duration_ticks,
            )
            .unwrap();
        }
    }
    p.add_note(lead, reprise, 69, 96, 3 * BAR, 3000).unwrap();
    let keys = p.add_track("Felt chords").unwrap();
    let bass = p.add_track("Round bass").unwrap();
    let arp = p.add_track("Offbeat lights").unwrap();
    let kit = p.add_track("Kit").unwrap();
    let uid = p.allocate_id();
    let t = p.track_mut(kit).unwrap();
    t.volume = 0.53;
    t.clap_instrument = Some(ClapPluginConfig {
        bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.into(),
        plugin_id: "org.overdaw.drums".into(),
        uid,
        ..Default::default()
    });
    for (id, vol, pan, release) in [
        (keys, 0.39, -0.25, 0.55),
        (bass, 0.82, 0., 0.08),
        (arp, 0.36, 0.37, 0.18),
    ] {
        let t = p.track_mut(id).unwrap();
        t.volume = vol;
        t.pan = pan;
        t.patch.waveform = Waveform::Sine;
        t.patch.adsr.release_secs = release;
        t.patch.adsr.sustain_level = if id == bass { 0.8 } else { 0.22 };
    }
    for id in [lead, keys, arp] {
        p.track_mut(id).unwrap().folder = "Melody".into();
    }
    for id in [kit, bass] {
        p.track_mut(id).unwrap().folder = "Rhythm".into();
    }
    for section in 0..4 {
        let offset = section * 4 * BAR;
        let name = ["Glow", "Theme", "Bridge", "Return"][section as usize];
        let marker = p.add_marker(offset);
        p.rename_marker(marker, name);
        let [k, b, a, d] =
            [keys, bass, arp, kit].map(|id| p.add_clip(id, name, offset, 4 * BAR).unwrap());
        for bar in 0..4 {
            let chord = match (section, bar) {
                (3, 3) => [57, 60, 64, 71],
                (2, 0 | 2) | (_, 1) => [53, 57, 60, 64],
                (_, 0) => [57, 60, 64, 67],
                (_, 2) => [48, 55, 59, 64],
                _ => [55, 59, 62, 69],
            };
            let tick = bar * BAR;
            for (j, &note) in chord.iter().enumerate() {
                p.add_note(keys, k, note, 82, tick + j as u64 * 18, 3100)
                    .unwrap();
            }
            for step in 0..8 {
                let at = tick + 480 * step;
                if step % 2 == 1 && !(section == 3 && bar == 3) {
                    p.add_note(
                        arp,
                        a,
                        chord[((step / 2 + bar) % 4) as usize] + 12,
                        69,
                        at + 24,
                        165,
                    )
                    .unwrap();
                }
                if section == 0 && bar < 2 || section == 3 && bar == 3 && step > 0 {
                    continue;
                }
                if matches!(step, 0 | 3 | 5) {
                    p.add_note(
                        bass,
                        b,
                        chord[0] - 12,
                        98,
                        at,
                        if step == 0 { 1100 } else { 670 },
                    )
                    .unwrap();
                }
                if step == 0 || step == 5 || (section == 2 && step == 3) {
                    p.add_note(kit, d, 36, 108, at, 160).unwrap();
                }
                if step == 2 || step == 6 {
                    p.add_note(kit, d, 38, 91, at + 15, 180).unwrap();
                }
                p.add_note(kit, d, 42, if step % 2 == 1 { 68 } else { 42 }, at, 90)
                    .unwrap();
            }
        }
    }
    let lane = &mut p.track_mut(arp).unwrap().volume_automation;
    lane.enabled = true;
    for (tick, gain) in [(0, 0.1), (4 * BAR, 0.35), (8 * BAR, 0.58), (12 * BAR, 0.33)] {
        lane.insert_point(tick, gain);
    }
    p.master_volume = 0.82;
    p.capture_mix(0);
    // B is a quieter, stripped-back arrangement. Keep A as the default bounce.
    p.track_mut(kit).unwrap().muted = true;
    p.track_mut(bass).unwrap().volume = 0.46;
    p.track_mut(lead).unwrap().pan = 0.;
    p.track_mut(keys).unwrap().pan = -0.45;
    p.capture_mix(1);
    p.recall_mix(0);
    p.transport.playhead_tick = 0;
    p.transport.playing = false;
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::env::var_os("OVERDAW_SONG_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| tmp.path().to_owned());
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Lanterns.overdaw.json");
    let wav = dir.join("Lanterns.wav");
    assert!(!wav.exists());
    p.save_to_file_with_overwrite(&file, false).unwrap();
    let reopened = Project::load_from_file(&file).unwrap();
    assert_eq!(reopened.tracks, p.tracks);
    assert_eq!(reopened.mixes, p.mixes);
    assert_eq!(reopened.markers, p.markers);
    let mut variation = reopened.clone();
    variation.recall_mix(1);
    assert!(variation.track(kit).unwrap().muted);
    variation.recall_mix(0);
    assert_eq!(variation.tracks, reopened.tracks);
    variation.move_section(8 * BAR, 12 * BAR, 4 * BAR).unwrap();
    assert_eq!(variation.markers[1].name, "Bridge");
    assert_eq!(
        variation
            .track(arp)
            .unwrap()
            .volume_automation
            .value_at(4 * BAR),
        Some(0.58)
    );
    let config = ExportConfig {
        dither: false,
        ..Default::default()
    };
    export_project_to_wav(&reopened, &wav, config).unwrap();
    let mix = decode_audio_file(&wav).unwrap();
    assert_eq!(mix.sample_rate, 48000);
    assert_eq!(
        mix.frame_count(),
        p.tempo_map().tick_to_sample(16 * BAR, 48000) as usize + 72000
    );
    for channel in [mix.left_slice(), mix.right_slice()] {
        assert!(channel.iter().all(|v| v.is_finite() && v.abs() < 0.9999));
        let tempo = p.tempo_map();
        for i in 0..16 {
            let frame = |bar| tempo.tick_to_sample(bar * BAR, mix.sample_rate) as usize;
            let bar = &channel[frame(i)..frame(i + 1)];
            assert!(bar.iter().any(|v| v.abs() > 0.01));
        }
    }
}
