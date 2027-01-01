use std::path::PathBuf;
use std::time::{Duration, Instant};

use daw_core::{PPQ, Project};

use super::*;
use crate::CommandId;

const RATE: u32 = 24_000;

/// Plucked chords and a drum that speed up and slow down, with the moments
/// they were played at.
fn uneven_take() -> (DecodedAudio, Vec<f64>) {
    let mut t = 0.62;
    let beats: Vec<f64> = (0..36)
        .map(|i| {
            let at = t;
            t += 60.0 / (96.0 * (1.0 + 0.07 * (f64::from(i) / 6.0).sin()));
            at
        })
        .collect();
    let mut out = vec![0.0_f32; ((t + 0.8) * f64::from(RATE)) as usize];
    let roots = [110.0, 146.8, 164.8, 110.0];
    let mut noise = 0x2545_F491_u32;
    for (i, at) in beats.iter().enumerate() {
        let start = (at * f64::from(RATE)) as usize;
        let loud = if i % 4 == 0 { 0.5 } else { 0.3 };
        let root = roots[i / 4 % 4];
        for (k, s) in out[start..].iter_mut().take(RATE as usize).enumerate() {
            let t = k as f64 / f64::from(RATE);
            let fall = (-t * 5.0).exp();
            let chord: f64 = [1.0, 1.5, 2.0, 2.52]
                .iter()
                .map(|r| (std::f64::consts::TAU * root * r * t).sin())
                .sum();
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let hit = (f64::from(noise) / f64::from(u32::MAX) - 0.5) * (-t * 90.0).exp();
            *s += (loud * (0.2 * fall * chord + 0.5 * hit)) as f32;
        }
    }
    (
        DecodedAudio::from_channels(RATE, out.clone(), out, vec![(-0.5, 0.5); 64]),
        beats,
    )
}

fn app_with_take() -> (DawApp, u64, u64, Vec<f64>) {
    let mut app = DawApp::new();
    let (audio, beats) = uneven_take();
    let path = PathBuf::from("uneven take.wav");
    let secs = audio.duration_secs();
    app.audio_cache.insert(path.clone(), Arc::new(audio));
    app.project.tracks.clear();
    let track = app.project.add_track("Guitar").unwrap();
    let length = app.project.tempo_map().seconds_to_tick(secs);
    let clip = app
        .project
        .add_audio_clip(track, "Take", path.to_string_lossy(), 0, length)
        .unwrap();
    app.selected_track_id = Some(track);
    app.selected_clip = Some(SelectedClip::Audio(clip));
    app.edits.reset(&app.project, false);
    (app, track, clip, beats)
}

/// The window as the app draws it, at a size.
struct Screen {
    ctx: egui::Context,
    size: egui::Vec2,
    now: f64,
    labels: Vec<(String, egui::Rect)>,
}

impl Screen {
    fn new(width: f32, height: f32) -> Self {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        ctx.enable_accesskit();
        Self {
            ctx,
            size: egui::vec2(width, height),
            now: 0.0,
            labels: Vec::new(),
        }
    }

    fn frame(&mut self, app: &mut DawApp, events: Vec<egui::Event>) {
        self.now += 0.05;
        let now = self.now;
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size)),
                time: Some(now),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| app.draw_recording_tempo(&ui.ctx().clone(), now),
        );
        output.textures_delta.clear();
        if let Some(update) = output.platform_output.accesskit_update.take() {
            self.labels = update
                .nodes
                .iter()
                .filter_map(|(_, n)| {
                    let (b, label) = (n.bounds()?, n.label().or_else(|| n.value())?);
                    let rect = egui::Rect::from_min_max(
                        egui::pos2(b.x0 as f32, b.y0 as f32),
                        egui::pos2(b.x1 as f32, b.y1 as f32),
                    );
                    Some((label.trim().to_owned(), rect))
                })
                .collect();
        }
    }

    fn find(&self, label: &str) -> egui::Rect {
        self.labels
            .iter()
            .find(|(l, _)| l == label)
            .unwrap_or_else(|| panic!("no {label:?} in {:?}", self.labels))
            .1
    }

    fn press(&mut self, app: &mut DawApp, at: egui::Pos2, button: egui::PointerButton) {
        self.frame(app, vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            self.frame(
                app,
                vec![egui::Event::PointerButton {
                    pos: at,
                    button,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        self.now += 1.0;
        self.frame(app, Vec::new());
    }

    fn click(&mut self, app: &mut DawApp, label: &str) {
        let at = self.find(label).center();
        self.press(app, at, egui::PointerButton::Primary);
    }

    /// Frames until nothing works in the background.
    fn settle(&mut self, app: &mut DawApp) {
        let deadline = Instant::now() + Duration::from_secs(60);
        self.frame(app, Vec::new());
        while app
            .recording_tempo
            .take
            .as_ref()
            .is_some_and(|take| take.job.is_some())
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
            self.frame(app, Vec::new());
        }
        // Text that wraps takes a second look to place.
        self.frame(app, Vec::new());
        self.frame(app, Vec::new());
    }
}

fn take(app: &DawApp) -> &Take {
    app.recording_tempo.take.as_ref().unwrap()
}

#[test]
fn beats_are_found_shown_and_set_as_one_step_that_undoes() {
    let (mut app, track, clip, beats) = app_with_take();
    let before = app.project.clone();
    let mut screen = Screen::new(1280.0, 720.0);
    let ctx = screen.ctx.clone();
    app.run_command(CommandId::RecordingTempo, &ctx, 0.0);
    screen.settle(&mut app);
    // Looking changes nothing.
    assert_eq!(app.project, before);
    let found = &take(&app).marks;
    assert_eq!(found.verdict(), Verdict::Clear);
    for beat in &beats[1..] {
        let near = found.list[found.nearest(*beat).unwrap()].secs;
        assert!((near - beat).abs() < 0.02, "{beat} {near}");
    }
    screen.click(&mut app, "Set Song Tempo");
    assert!(!app.recording_tempo.open);
    let set = app.project.clone();
    assert!(set.tempo_points.len() > 3);
    // The playing sits on the song's beats, and is the same recording.
    let map = set.tempo_map();
    let c = set.audio_clip(track, clip).unwrap();
    let start = map.tick_to_seconds(c.start_tick) - c.offset_secs;
    for beat in &beats[1..] {
        let tick = map.seconds_to_tick(beat + start) as f64 / f64::from(PPQ);
        assert!(
            (tick - tick.round()).abs() < 0.05,
            "{beat} is at beat {tick}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("song.overdaw.json");
    app.project.save_to_file(&file).unwrap();
    let reopened = Project::load_from_file(&file).unwrap();
    assert_eq!(reopened.tempo_points, set.tempo_points);
    assert_eq!(
        reopened.audio_clip(track, clip).unwrap().start_tick,
        c.start_tick
    );
    assert!(app.perform_undo(1.0));
    assert_eq!(app.project, before);
    assert!(app.perform_redo(2.0));
    assert_eq!(app.project, set);
    // Opening it again keeps the beats, and setting them again is no news.
    app.run_command(CommandId::RecordingTempo, &ctx, 3.0);
    assert!(take(&app).job.is_none());
    screen.settle(&mut app);
    let Some(Ok(plan)) = &take(&app).plan else {
        panic!("{:?}", take(&app).plan.as_ref().unwrap());
    };
    assert!(plan.shift_secs.abs() < 0.004, "{}", plan.shift_secs);
}

#[test]
fn the_set_tempo_button_meets_the_first_downbeat_after_a_partial_bar() {
    let (mut app, track, clip, played) = app_with_take();
    // The take starts at its first pluck; the imported conductor starts 6/8
    // halfway through the last quarter of the first 4/4 bar.
    app.project.audio_clip_mut(track, clip).unwrap().offset_secs = played[0];
    app.project.signature_points = vec![daw_core::SignaturePoint {
        tick: 3360,
        signature: TimeSignature {
            numerator: 6,
            denominator: 8,
        },
    }];
    app.edits.reset(&app.project, false);
    let before = app.project.clone();
    let mut screen = Screen::new(1280.0, 720.0);
    app.run_command(CommandId::RecordingTempo, &screen.ctx, 0.0);
    screen.settle(&mut app);
    // Mark the first eight actual plucks as a player can do in the waveform.
    // This tests fitting the chosen beats, not the detector's interpretation.
    let take = app.recording_tempo.take.as_mut().unwrap();
    take.marks = Marks::default();
    for t in &played[..8] {
        assert!(take.marks.add(t - played[0]).is_some());
    }
    take.marks.start_bar_at(0, 4);
    take.bar = Some(0);
    screen.settle(&mut app);
    screen.click(&mut app, "Set Song Tempo");
    assert!(!app.recording_tempo.open);
    let bar_two = app.project.signature_map().bar_tick(1);
    assert_eq!(bar_two, 3360);
    let map = app.project.tempo_map();
    for (tick, time) in [(bar_two, played[4]), (bar_two + 1440, played[5])] {
        assert!((map.tick_to_seconds(tick) - (time - played[0])).abs() < 0.001);
    }
    assert!(app.perform_undo(2.0));
    assert_eq!(app.project, before);
}

#[test]
fn beats_can_be_fixed_by_hand_before_they_are_set() {
    let (mut app, _, _, _) = app_with_take();
    let before = app.project.clone();
    let mut screen = Screen::new(1280.0, 720.0);
    let ctx = screen.ctx.clone();
    app.run_command(CommandId::RecordingTempo, &ctx, 0.0);
    screen.settle(&mut app);
    let found = take(&app).marks.clone();
    let bpm = found.bpm().unwrap();
    screen.click(&mut app, "Half");
    assert!((take(&app).marks.bpm().unwrap() / bpm - 0.5).abs() < 0.03);
    screen.click(&mut app, "Double");
    assert!((take(&app).marks.bpm().unwrap() / bpm - 1.0).abs() < 0.03);
    screen.click(&mut app, "Start Over");
    assert_eq!(take(&app).marks, found);

    // Drag the fourth beat a little later.
    let area = screen.find("Beats");
    let (from, span) = take(&app).view;
    let at = |secs: f64| {
        egui::pos2(
            area.left() + ((secs - from) / span) as f32 * area.width(),
            area.center().y,
        )
    };
    let secs = found.list[3].secs;
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    screen.frame(&mut app, vec![egui::Event::PointerMoved(at(secs))]);
    screen.frame(&mut app, vec![button(at(secs), true)]);
    for step in 1..=4 {
        let to = at(secs + 0.05 * f64::from(step));
        screen.frame(&mut app, vec![egui::Event::PointerMoved(to)]);
    }
    screen.frame(&mut app, vec![button(at(secs + 0.2), false)]);
    screen.settle(&mut app);
    let moved = take(&app).marks.list[3];
    assert!(
        moved.by_hand && (moved.secs - secs - 0.2).abs() < 0.03,
        "{moved:?}"
    );
    screen.click(&mut app, "Undo Beat Edit");
    assert_eq!(take(&app).marks, found);

    // Right-click a beat to start a bar there.
    screen.now += 1.0;
    screen.press(
        &mut app,
        at(found.list[6].secs),
        egui::PointerButton::Secondary,
    );
    screen.click(&mut app, "Start a Bar Here");
    assert_eq!(take(&app).marks.downbeat % 4, 2);
    assert!(take(&app).marks.downbeat_by_hand);
    assert_eq!(app.project, before, "still only looking");
}

#[test]
fn the_window_fits_a_small_screen() {
    for (width, height) in [(1280.0, 720.0), (1920.0, 1080.0), (900.0, 560.0)] {
        let (mut app, _, _, _) = app_with_take();
        let mut screen = Screen::new(width, height);
        let ctx = screen.ctx.clone();
        let clip = app.project.add_track("Keys").unwrap();
        let clip = (clip, app.project.add_clip(clip, "Part", 0, 3_840).unwrap());
        app.project
            .add_note(clip.0, clip.1, 60, 90, 0, 480)
            .unwrap();
        app.run_command(CommandId::RecordingTempo, &ctx, 0.0);
        screen.settle(&mut app);
        let set = screen.find("Set Song Tempo");
        if height >= 720.0 {
            assert!(set.bottom() <= height - 8.0, "{set:?} at {width}x{height}");
        }
        assert!(set.right() <= width - 8.0, "{set:?} at {width}x{height}");
        screen.find("Stay on Its Bars");
    }
}

#[test]
fn a_typed_speed_looks_again_around_the_beats_kept_by_hand() {
    let (mut app, track, clip, beats) = app_with_take();
    let mut screen = Screen::new(1280.0, 720.0);
    let ctx = screen.ctx.clone();
    app.run_command(CommandId::RecordingTempo, &ctx, 0.0);
    screen.settle(&mut app);
    let bpm = take(&app).marks.bpm().unwrap();
    let open = app.recording_tempo.take.as_mut().unwrap();
    open.marks.move_to(8, beats[8]);
    open.search_again(Some((bpm / 2.0).round()));
    screen.settle(&mut app);
    let marks = &take(&app).marks;
    assert!((marks.bpm().unwrap() / bpm - 0.5).abs() < 0.03);
    assert_eq!(marks.fixed(), [beats[8]]);
    // Another sound under the beats takes them away.
    app.project.audio_clip_mut(track, clip).unwrap().offset_secs = 1.0;
    screen.settle(&mut app);
    assert_eq!(take(&app).stale, Some(CHANGED));
    assert!(screen.labels.iter().all(|(l, _)| l != "Set Song Tempo"));
    screen.click(&mut app, "Find Beats Again");
    screen.settle(&mut app);
    screen.find("Set Song Tempo");
}

#[test]
fn a_take_that_cannot_be_followed_says_why() {
    let (mut app, track, clip, _) = app_with_take();
    let ctx = egui::Context::default();
    app.project
        .audio_clip_mut(track, clip)
        .unwrap()
        .follow_tempo = true;
    app.run_command(CommandId::RecordingTempo, &ctx, 0.0);
    assert!(!app.recording_tempo.open);
    assert!(app.toast_state().0.unwrap().contains("Follow Tempo"));
}

#[test]
fn doubtful_beats_wait_until_they_were_checked() {
    let (mut app, _, _, _) = app_with_take();
    let before = app.project.clone();
    let mut screen = Screen::new(1280.0, 720.0);
    let ctx = screen.ctx.clone();
    app.run_command(CommandId::RecordingTempo, &ctx, 0.0);
    screen.settle(&mut app);
    for mark in &mut app.recording_tempo.take.as_mut().unwrap().marks.list {
        mark.sure = false;
    }
    screen.settle(&mut app);
    screen.click(&mut app, "Set Song Tempo");
    assert_eq!(app.project, before);
    screen.click(&mut app, "I listened with clicks, and the beats are right");
    screen.click(&mut app, "Set Song Tempo");
    assert_ne!(app.project.tempo_points, before.tempo_points);
}
