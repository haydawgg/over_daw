// Exercise the actual editor entry point and Session Reliability's Takes page with a headless
// audio engine. Each loop pass lives in the same WAV, as in a real recording.
use super::*;
use crate::SelectedClip;
use daw_core::{AudioTake, Command, DecodedAudio};
use std::sync::Arc;

const BAR: u64 = 3840;
const FRAMES: usize = 96_000;

fn recording(app: &mut DawApp, track: u64, path: &str) -> u64 {
    let id = app
        .project
        .add_audio_clip(track, "Lead", path, 0, 3 * BAR)
        .unwrap();
    let clip = app.project.audio_clip_mut(track, id).unwrap();
    clip.takes = [0., 6.]
        .into_iter()
        .enumerate()
        .map(|(n, offset_secs)| AudioTake {
            recording_gaps: Vec::new(),
            recording_errors: 0,
            name: format!("Take {}", n + 1),
            file_path: path.into(),
            offset_secs,
        })
        .collect();
    clip.active_take = 1;
    clip.offset_secs = 6.;
    clip.source_window_secs = Some(6.);
    let samples: Vec<_> = [0.1, 0.4, 0.1, -0.1, -0.4, -0.1]
        .into_iter()
        .flat_map(|value| std::iter::repeat_n(value, FRAMES))
        .collect();
    app.audio_cache.insert(
        path,
        Arc::new(DecodedAudio::from_channels(
            48_000,
            samples.clone(),
            samples,
            vec![(-0.4, 0.4); 128],
        )),
    );
    id
}

fn setup() -> (Window, daw_engine::AudioEngine) {
    let mut w = Window::new(1280., 800.);
    w.app = DawApp::new();
    w.app.project.transport.bpm = 120.;
    let track = w.app.project.tracks[0].id;
    let selected = SelectedClip::Audio(recording(&mut w.app, track, "lead.wav"));
    w.app.selected_track_id = Some(track);
    w.app.selected_clip = Some(selected);
    w.app.timeline.selection = vec![(track, selected)];
    w.app.bottom_tab = BottomTab::PianoRoll;
    let engine = crate::edit::tests::attach_engine(&mut w.app);
    for _ in 0..4 {
        w.step(vec![]);
    }
    click(&mut w, "Compare takes");
    (w, engine)
}

fn click(w: &mut Window, label: &str) {
    let rect = w
        .nodes
        .iter()
        .find(|(text, _, _)| text == label)
        .unwrap_or_else(|| panic!("missing {label}"))
        .2;
    assert!(w.screen.contains_rect(rect));
    w.click_at(rect.center());
    for _ in 0..4 {
        w.step(vec![]);
    }
}

fn sample(engine: &mut daw_engine::AudioEngine) -> f32 {
    let mut block = [0.; 256];
    engine.render_interleaved_f32(&mut block, 2);
    block[128]
}

#[test]
fn compare_the_same_bar_then_keep_it_as_one_edit() {
    let (mut w, mut engine) = setup();
    let before = w.app.project.clone();
    click(&mut w, "One bar");
    click(&mut w, "Next");
    click(&mut w, "Listen 1");
    assert!(sample(&mut engine) > 0.1);
    click(&mut w, "Listen 2");
    assert!(sample(&mut engine) < -0.1);
    w.app.drain_engine_queues(0.01);
    w.step(vec![]);
    click(&mut w, "Stop 2");
    assert_eq!(sample(&mut engine), 0.);
    assert_eq!(w.app.project, before);
    assert_eq!(w.app.transport.playhead_tick, 0);
    assert!(!w.app.edits.can_undo());

    click(&mut w, "Listen 1");
    click(&mut w, "Keep bar");
    assert_eq!(sample(&mut engine), 0.);
    let pieces = &w.app.project.tracks[0].audio_clips;
    assert_eq!(
        pieces
            .iter()
            .map(|c| (c.start_tick, c.length_ticks, c.active_take, c.offset_secs))
            .collect::<Vec<_>>(),
        [(0, BAR, 1, 6.), (BAR, BAR, 0, 2.), (2 * BAR, BAR, 1, 10.)]
    );
    assert_eq!(w.app.selected_clip, Some(SelectedClip::Audio(pieces[1].id)));
    let after = w.app.project.clone();
    w.app.perform_undo(0.);
    assert_eq!(w.app.project, before);
    assert!(!w.app.edits.can_undo());
    w.app.perform_redo(0.);
    assert_eq!(w.app.project, after);
}

#[test]
fn keep_whole_take_is_atomic_across_linked_microphones() {
    let (mut w, _engine) = setup();
    let other = w.app.project.add_track("Room").unwrap();
    let id = recording(&mut w.app, other, "room.wav");
    for t in &mut w.app.project.tracks {
        t.edit_group = 1;
    }
    w.app.project.audio_clip_mut(other, id).unwrap().takes[0].file_path = "missing.wav".into();
    click(&mut w, "Keep take");
    assert!(!w.app.edits.can_undo());
    assert!(
        w.app
            .project
            .tracks
            .iter()
            .all(|t| t.audio_clips[0].active_take == 1)
    );
    w.app.project.audio_clip_mut(other, id).unwrap().takes[0].file_path = "room.wav".into();
    let before = w.app.project.clone();
    click(&mut w, "Keep take");
    assert!(
        w.app
            .project
            .tracks
            .iter()
            .all(|t| t.audio_clips.len() == 1 && t.audio_clips[0].active_take == 0)
    );
    w.app.perform_undo(0.);
    assert_eq!(w.app.project, before);
}

#[test]
fn closing_the_takes_page_stops_its_own_audition_not_another_preview() {
    let (mut w, mut engine) = setup();
    click(&mut w, "Listen 1");
    assert!(sample(&mut engine) > 0.);
    w.app.reliability.open = false;
    w.step(vec![]);
    assert_eq!(sample(&mut engine), 0.);
    w.app.studio.show_takes();
    w.settle();
    click(&mut w, "Listen 1");
    let replacement = Arc::new(DecodedAudio::from_channels(
        48_000,
        vec![-0.3; 512],
        vec![-0.3; 512],
        Vec::new(),
    ));
    w.app.send_command(Command::PreviewAudio(Some(replacement)));
    w.app.samples.previewing = Some("sample.wav".into());
    w.app.reliability.open = false;
    w.step(vec![]);
    assert!(sample(&mut engine) < 0.);
    w.app.drain_engine_queues(0.01);
    assert!(w.app.samples.previewing.is_some());
    w.app.stop_sample_preview();
    assert_eq!(sample(&mut engine), 0.);
}

#[test]
fn audition_respects_meter_changes_and_releases_the_voice_at_the_bar_line() {
    let (mut w, mut engine) = setup();
    w.app
        .project
        .signature_points
        .push(daw_core::SignaturePoint {
            tick: BAR,
            signature: daw_core::TimeSignature {
                numerator: 3,
                denominator: 4,
            },
        });
    w.app.project.tracks[0].audio_clips[0].recording_gaps = vec![(2.1, 2.2)];
    click(&mut w, "One bar");
    assert!(!w.nodes.iter().any(|(text, _, _)| text == "Gap"));
    click(&mut w, "Next");
    let row = w.find("Listen 1").y_range();
    let mut gaps = w
        .nodes
        .iter()
        .filter(|(text, _, _)| text == "Gap")
        .peekable();
    assert!(gaps.peek().is_some());
    assert!(gaps.all(|(_, _, rect)| row.contains(rect.center().y)));
    click(&mut w, "Listen 1");
    // Three beats at 120 BPM = 72,000 stereo frames, not a 4/4 bar.
    let mut block = [0.; 2 * 480];
    for _ in 0..150 {
        engine.render_interleaved_f32(&mut block, 2);
        assert!(block[0] > 0.1);
    }
    assert_eq!(sample(&mut engine), 0.);
    w.app.drain_engine_queues(0.01);
    w.step(vec![]);
    assert!(w.nodes.iter().any(|(text, _, _)| text == "Listen 1"));
    click(&mut w, "Keep bar");
    assert_eq!(w.app.project.tracks[0].audio_clips[1].length_ticks, 2880);
}

#[test]
fn incomplete_pass_is_unavailable_but_its_first_full_bar_can_be_kept() {
    let (mut w, mut engine) = setup();
    let clip = &mut w.app.project.tracks[0].audio_clips[0];
    // A two-second first pass followed by a complete three-bar pass.
    clip.takes[1].offset_secs = 2.;
    clip.offset_secs = 2.;
    w.step(vec![]);
    assert!(!w.nodes.iter().any(|(text, _, _)| text == "Keep take"));
    click(&mut w, "Listen 1");
    assert_eq!(sample(&mut engine), 0.);
    click(&mut w, "One bar");
    click(&mut w, "Listen 1");
    assert!(sample(&mut engine) > 0.);
    click(&mut w, "Keep bar");
    assert_eq!(w.app.project.tracks[0].audio_clips[0].active_take, 0);
}
