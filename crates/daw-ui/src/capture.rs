//! Developer screenshot mode for checking layouts without driving the desktop.
//!
//! `OVERDAW_CAPTURE=out.ppm` opens a maximized, non-activated window, renders a few frames,
//! writes the window's own framebuffer to `out.ppm`, and exits. It never touches other
//! windows. `OVERDAW_CAPTURE_SCENARIO` picks the starting state (see [`Scenario`]).
//! `OVERDAW_CAPTURE_SCALE` overrides pixels per UI point for display-scale checks, and
//! `OVERDAW_CAPTURE_SIZE=1280x720` sizes the window instead of maximizing it.
//! `OVERDAW_CAPTURE_THEME=ember` picks a color theme and `ember+rose` its accent too.

mod band;
mod sequence;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;

use crate::theme::themes::{Accent, Appearance, Theme};
use crate::{BottomTab, DawApp, EditorFocus, ProjectAction, SelectedClip, clip_process, timeline};

/// Starting state for a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scenario {
    /// A new, empty project.
    Empty,
    /// The start screen over an empty project.
    Start,
    /// The starter demo in Arrange & Edit.
    Demo,
    /// The song starter with named sections.
    Sections,
    /// Same native project as Sound Field and Cue Desk, in normal Arrange.
    LiveBaseline,
    ClipIdeas,
    ArrangementIdeas,
    Transitions,
    Energy,
    SoundField,
    CueDesk,
    Perform,
    /// Four bars of the demo inside a sixteen-bar loop.
    Repeat,
    /// The demo with extra tracks and a multi-clip selection.
    Tracks,
    /// The demo in the Mixer tab.
    Mixer,
    /// Command search over the demo.
    Palette,
    /// Generated shortcut reference over the demo.
    Shortcuts,
    /// View > Appearance over the demo.
    Appearance,
    /// Help ▸ Quick Guide over the demo.
    Guide,
    /// Idea History with two played phrases over the demo.
    Ideas,
    /// The demo with the Range tool selecting bars 2–3 on two tracks, and
    /// the bass row made taller.
    Range,
    Bindings,
    Steps,
    /// The Steps pattern in Pattern Desk's rack, with the velocity lane on
    /// the closed hat.
    PatternDesk,
    Correction,
    Reference,
    Setup,
    Reliability,
    /// The Mixer with a VCA scaling two tracks and mix snapshot A stored.
    Vca,
    /// The demo with the keyboard, Export WAV, and Audio & MIDI panels open.
    Panels,
    /// An audio take recording from the default input (needs an input device).
    Recording,
    /// A vocal take in progress, made from a test signal: no microphone.
    LiveTake,
    /// A two-second take recorded and stopped, so the new audio clip shows.
    Recorded,
    /// The demo with tempo changes and the tempo lane open.
    Tempo,
    /// A generated audio clip that follows a tempo change and is then reversed.
    Stretch,
    /// The demo playing with a built-in EQ (and its spectrum) in Devices.
    Spectrum,
    ExpandedEq,
    /// The demo playing with the inspector tuner on.
    Tuner,
    /// A spoken-style take with quiet room noise between phrases, selected
    /// in the clip editor.
    VocalTake,
    /// The demo's first clip in the piano roll with its track's devices in
    /// the strip below, and the library's instruments (one starred, one
    /// recent) docked beside it; the inspector's Instrument tab links there.
    DevicesUnder,
    /// Audio to MIDI explaining how to teach it beatbox sounds.
    Beatbox,
    /// The browser listing loops with their tempo and key.
    Loops,
    /// Sound Field with the demo playing, its tracks spread out.
    FieldClash,
    /// The piano roll with its Shape row open.
    Shape,
    /// A fourteen-track song in groups, with a grouped synth clip open.
    Band,
    /// The same song with an imported vocal selected while audio loads.
    BandAudio,
    /// The same song with Devices under the clip editor.
    BandDevices,
    /// The same song with only the tracks showing.
    BandTracks,
    BandMixer,
    BandPerform,
}

pub(crate) struct Capture {
    path: PathBuf,
    pub(super) sequence: Option<sequence::Sequence>,
    pub scenario: Scenario,
    frames: u32,
    requested: bool,
    done: Arc<AtomicBool>,
}

impl Capture {
    pub(crate) fn from_env() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("OVERDAW_CAPTURE")?);
        let scenario = match std::env::var("OVERDAW_CAPTURE_SCENARIO").as_deref() {
            Ok("repeat") => Scenario::Repeat,
            Ok("empty") => Scenario::Empty,
            Ok("start") => Scenario::Start,
            Ok("sections") => Scenario::Sections,
            Ok("energy") => Scenario::Energy,
            Ok("transitions") => Scenario::Transitions,
            Ok("arrangement-ideas") => Scenario::ArrangementIdeas,
            Ok("clip-ideas") => Scenario::ClipIdeas,
            Ok("live-baseline") => Scenario::LiveBaseline,
            Ok("sound-field") => Scenario::SoundField,
            Ok("cue-desk") => Scenario::CueDesk,
            Ok("perform") => Scenario::Perform,
            Ok("tracks") => Scenario::Tracks,
            Ok("mixer") => Scenario::Mixer,
            Ok("palette") => Scenario::Palette,
            Ok("reference") => Scenario::Reference,
            Ok("setup") => Scenario::Setup,
            Ok("vca") => Scenario::Vca,
            Ok("reliability") => Scenario::Reliability,
            Ok("correction") => Scenario::Correction,
            Ok("steps") => Scenario::Steps,
            Ok("pattern-desk") => Scenario::PatternDesk,
            Ok("bindings") => Scenario::Bindings,
            Ok("shortcuts") => Scenario::Shortcuts,
            Ok("appearance") => Scenario::Appearance,
            Ok("guide") => Scenario::Guide,
            Ok("ideas") => Scenario::Ideas,
            Ok("range") => Scenario::Range,
            Ok("panels") => Scenario::Panels,
            Ok("recording") => Scenario::Recording,
            Ok("live-take") => Scenario::LiveTake,
            Ok("recorded") => Scenario::Recorded,
            Ok("tempo") => Scenario::Tempo,
            Ok("stretch") => Scenario::Stretch,
            Ok("expanded-eq") => Scenario::ExpandedEq,
            Ok("spectrum") => Scenario::Spectrum,
            Ok("tuner") => Scenario::Tuner,
            Ok("vocal-take") => Scenario::VocalTake,
            Ok("devices-under") => Scenario::DevicesUnder,
            Ok("beatbox") => Scenario::Beatbox,
            Ok("loops") => Scenario::Loops,
            Ok("field-clash") => Scenario::FieldClash,
            Ok("shape") => Scenario::Shape,
            Ok("band") => Scenario::Band,
            Ok("band-audio") => Scenario::BandAudio,
            Ok("band-devices") => Scenario::BandDevices,
            Ok("band-tracks") => Scenario::BandTracks,
            Ok("band-mixer") => Scenario::BandMixer,
            Ok("band-perform") => Scenario::BandPerform,
            _ => Scenario::Demo,
        };
        Some(Self {
            sequence: if path == std::path::Path::new("-") {
                sequence::Sequence::from_env()
            } else {
                None
            },
            path,
            scenario,
            frames: 0,
            requested: false,
            done: Arc::new(AtomicBool::new(false)),
        })
    }

    /// A scripted capture from inline frames, for tests.
    #[cfg(test)]
    pub(crate) fn scripted(frames: &str) -> Self {
        Self {
            path: PathBuf::from("-"),
            sequence: Some(sequence::Sequence::from_json(frames)),
            scenario: Scenario::Empty,
            frames: 0,
            requested: false,
            done: Arc::new(AtomicBool::new(false)),
        }
    }

    /// `true` on the one frame where the Recorded scenario stops its take.
    pub(crate) fn stop_recording_now(&self) -> bool {
        self.scenario == Scenario::Recorded && self.frames == 150
    }

    /// Applies `OVERDAW_CAPTURE_SCALE`. Called when the app is created, so the
    /// very first frame is laid out at that scale, as on a scaled display.
    pub(crate) fn apply_scale(ctx: &egui::Context) {
        if let Some(scale) = std::env::var("OVERDAW_CAPTURE_SCALE")
            .ok()
            .and_then(|value| value.parse::<f32>().ok())
            .filter(|scale| (0.75..=3.0).contains(scale))
        {
            ctx.set_pixels_per_point(scale);
        }
    }

    /// `OVERDAW_CAPTURE_THEME=ember`, or `ember+rose` to name the accent too.
    pub(crate) fn appearance() -> Appearance {
        let name = std::env::var("OVERDAW_CAPTURE_THEME").unwrap_or_default();
        let (theme, accent) = name.split_once('+').unwrap_or((&name, ""));
        Appearance {
            theme: Theme::ALL
                .into_iter()
                .find(|t| t.name().eq_ignore_ascii_case(theme))
                .unwrap_or_default(),
            accent: Accent::ALL
                .into_iter()
                .find(|a| a.name().eq_ignore_ascii_case(accent)),
        }
    }

    /// Call once per frame. Requests the screenshot after the layout has settled and exits
    /// the process once the image is written.
    pub(crate) fn tick(&mut self, ctx: &egui::Context) {
        ctx.request_repaint();
        if self.frames == 0 {
            Self::apply_scale(ctx);
        }
        self.frames += 1;
        if let Some(sequence) = &self.sequence {
            sequence.tick(ctx);
            return;
        }
        if self.done.load(Ordering::Acquire) {
            std::process::exit(0);
        }
        // A recording needs a couple of seconds of input to show.
        let settle = match self.scenario {
            Scenario::Recording => 150,
            Scenario::Recorded => 190,
            Scenario::Stretch | Scenario::VocalTake => 90,
            Scenario::Loops => 200,
            Scenario::Spectrum | Scenario::ExpandedEq | Scenario::Tuner | Scenario::SoundField => {
                120
            }
            Scenario::FieldClash => 200,
            _ => 30,
        };
        if !self.requested && self.frames >= settle {
            self.requested = true;
            let path = self.path.clone();
            let done = Arc::clone(&self.done);
            ctx.request_screenshot(move |image| {
                if let Err(err) = write_ppm(&path, &image) {
                    eprintln!("capture failed: {err}");
                }
                done.store(true, Ordering::Release);
            });
        }
    }
}

/// Writes an image as binary PPM (P6), which needs no image-encoding dependency.
fn write_ppm(path: &std::path::Path, image: &egui::ColorImage) -> std::io::Result<()> {
    std::fs::write(path, ppm(image))
}

fn ppm(image: &egui::ColorImage) -> Vec<u8> {
    let [width, height] = image.resolution();
    let mut bytes = format!("P6\n{width} {height}\n255\n").into_bytes();
    bytes.reserve(width * height * 3);
    for pixel in image.pixels() {
        bytes.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
    }
    bytes
}

impl DawApp {
    /// Sets up the starting state for a developer screenshot.
    pub(crate) fn apply_capture_scenario(&mut self, scenario: Scenario) {
        // Screenshots never show the tip strip, whatever the saved preference says.
        self.layout.tips_dismissed = true;
        if scenario == Scenario::Empty {
            return;
        }
        if scenario == Scenario::Start {
            self.layout.show_start = true;
            return;
        }
        if matches!(
            scenario,
            Scenario::Sections
                | Scenario::LiveBaseline
                | Scenario::ClipIdeas
                | Scenario::ArrangementIdeas
                | Scenario::Energy
                | Scenario::Transitions
                | Scenario::SoundField
                | Scenario::CueDesk
                | Scenario::Perform
        ) {
            let review_path = (scenario != Scenario::Sections)
                .then(|| std::env::var_os("OVERDAW_CAPTURE_PROJECT"))
                .flatten();
            if let Some(path) = review_path {
                // Use exactly the same loader as File → Open Project. The review
                // project is optional, never substituted on an ordinary launch.
                let path = PathBuf::from(path);
                self.request_project_action(ProjectAction::Open(path.clone()), 0.0);
                assert_eq!(
                    self.doc.path.as_ref(),
                    Some(&path),
                    "review project must load"
                );
                self.timeline.pixels_per_beat = 29.0;
            } else {
                self.request_project_action(
                    ProjectAction::Starter(crate::demo::Starter::Song),
                    0.0,
                );
                self.timeline.pixels_per_beat = 10.0;
            }
            match scenario {
                Scenario::ArrangementIdeas | Scenario::Energy | Scenario::Transitions => {
                    self.coproducer.capture_arrangement(scenario);
                    self.coproducer.ideas_open = true;
                    self.coproducer.arrangement_open = true;
                }
                Scenario::ClipIdeas => self.coproducer.ideas_open = true,
                Scenario::SoundField => {
                    self.open_live_view(crate::live_views::View::Field);
                    // Clashes only show in what is playing.
                    self.toggle_play_or_finish_recording(0.0);
                }
                Scenario::CueDesk | Scenario::Perform => {
                    self.open_live_view(crate::live_views::View::Desk);
                    if scenario == Scenario::Perform {
                        self.enter_perform();
                    }
                    self.focus.editor = EditorFocus::Timeline;
                }
                _ => {}
            }
            return;
        }
        self.request_project_action(ProjectAction::Demo, 0.0);
        match scenario {
            Scenario::Sections
            | Scenario::LiveBaseline
            | Scenario::ClipIdeas
            | Scenario::ArrangementIdeas
            | Scenario::Energy
            | Scenario::Transitions
            | Scenario::SoundField
            | Scenario::CueDesk
            | Scenario::Perform => unreachable!(),
            Scenario::Repeat => {
                self.project.transport.loop_region.end_tick *= 4;
                self.timeline.pixels_per_beat = 11.0;
                self.sync_project_to_engine(false, None);
            }
            Scenario::Mixer => {
                self.bottom_tab = BottomTab::Mixer;
                self.add_return(false, 0.0);
                let first = self.project.tracks.first().map(|t| t.id);
                let reverb = self
                    .project
                    .tracks
                    .iter()
                    .find(|t| t.is_return())
                    .map(|t| t.id);
                if let (Some(first), Some(reverb)) = (first, reverb) {
                    self.project.set_send_level(first, reverb, 0.35);
                    self.selected_track_id = Some(first);
                    self.sync_project_to_engine(false, None);
                }
            }
            Scenario::Reference => self.capture_reference(),
            Scenario::Setup => {
                self.audio.setup_complete = false;
                self.layout.show_audio_settings = true;
            }
            Scenario::Vca => {
                self.bottom_tab = BottomTab::Mixer;
                let members: Vec<u64> = self
                    .project
                    .tracks
                    .iter()
                    .filter(|t| t.accepts_clips())
                    .take(2)
                    .map(|t| t.id)
                    .collect();
                if let Some(vca) = self.project.add_vca_track("Band VCA") {
                    for &id in &members {
                        self.project.set_track_vca(id, Some(vca));
                    }
                    if let Some(track) = self.project.track_mut(vca) {
                        track.volume = crate::mixer::db_to_gain(-6.0);
                    }
                    self.project.capture_mix(0);
                    self.selected_track_id = Some(vca);
                }
                self.sync_project_to_engine(false, None);
            }
            Scenario::Reliability => self.reliability.open = true,
            Scenario::Correction => self.capture_correction(),
            Scenario::Steps | Scenario::PatternDesk => {
                self.new_pattern();
                let (t, c) = self.pattern_target().unwrap();
                let mut pattern = daw_core::steps::Pattern::default();
                for (lane, steps) in [
                    (0, &[0, 4, 8, 10, 12][..]),
                    (1, &[4, 12]),
                    (2, &[0, 2, 4, 6, 8, 10, 12, 14]),
                    (3, &[7, 15]),
                    (4, &[4, 12]),
                    (5, &[3, 11, 13]),
                    (6, &[14]),
                ] {
                    for &step in steps {
                        pattern.set(
                            0,
                            lane,
                            step,
                            Some(daw_core::steps::Hit {
                                accent: lane == 0 && step == 0,
                                repeats: if lane == 2 && step == 14 { 3 } else { 1 },
                                velocity: if step % 4 == 0 { 112 } else { 80 },
                                // A laid-back hat and an early snare show the
                                // timing marks.
                                nudge: match (lane, step) {
                                    (2, 6) => 60,
                                    (1, 12) => -36,
                                    _ => 0,
                                },
                                ..Default::default()
                            }),
                        );
                    }
                }
                // A six-step lane against the bar.
                pattern.set_lane_loop(5, 6);
                self.project.update_pattern(t, c, pattern);
                self.step_editor.select((t, c), 2, 6);
                self.layout.show_synth_panel = false;
                self.layout.arrange_height = Some(210.);
                if scenario == Scenario::PatternDesk {
                    self.set_desk_open(true);
                    self.desk_show_velocity(2);
                }
            }
            Scenario::Palette => self.palette.open(),
            Scenario::Bindings => {
                self.layout.show_shortcuts = true;
                self.shortcuts.customize = true;
            }
            Scenario::Shortcuts => self.layout.show_shortcuts = true,
            Scenario::Appearance => self.layout.show_appearance = true,
            Scenario::Guide => self.layout.show_guide = true,
            Scenario::Ideas => {
                self.layout.show_keyboard_panel = true;
                self.play_example_ideas();
            }
            Scenario::Range => {
                let bar = self.project.transport.time_signature.ticks_per_bar();
                let ids: Vec<u64> = self.project.tracks.iter().map(|t| t.id).collect();
                if let Some(track) = ids.get(2).and_then(|&id| self.project.track_mut(id)) {
                    track.lane_height = Some(96.0);
                }
                self.timeline
                    .set_edit_mode(crate::timeline::EditMode::Range);
                self.timeline.range = Some(crate::timeline::TimeRange {
                    start: bar,
                    end: bar * 3,
                    tracks: ids.iter().take(2).copied().collect(),
                });
            }
            Scenario::Panels => {
                self.layout.show_keyboard_panel = true;
                self.files.export.open = true;
                self.layout.show_audio_settings = true;
            }
            Scenario::Tracks => {
                let bar = self.project.transport.time_signature.ticks_per_bar();
                let mut picked = Vec::new();
                for (index, (name, start, pitch)) in
                    [("Bass", 0, 36_u8), ("Keys", 2, 60), ("Drums", 1, 38)]
                        .into_iter()
                        .enumerate()
                {
                    let Some(track) = self.project.add_track(name) else {
                        break;
                    };
                    if let Some(clip) =
                        self.project
                            .add_clip(track, format!("{name} A"), start * bar, 2 * bar)
                    {
                        for step in 0..8_u64 {
                            let _ = self.project.add_note(
                                track,
                                clip,
                                pitch + (step % 3) as u8 * 2,
                                100,
                                step * bar / 4,
                                bar / 8,
                            );
                        }
                        if index < 2 {
                            picked.push((track, SelectedClip::Midi(clip)));
                        }
                    }
                }
                // The first track sweeps a built-in compressor's makeup gain.
                if let Some(track) = self.project.tracks.first_mut() {
                    track.clap_effects = vec![daw_core::ClapPluginConfig {
                        bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                        plugin_id: "org.overdaw.compressor".to_owned(),
                        plugin_name: "OverDAW Compressor".to_owned(),
                        ..Default::default()
                    }];
                    let mut lane = daw_core::AutomationLane {
                        enabled: true,
                        points: Vec::new(),
                    };
                    lane.insert_point(0, 0.1);
                    lane.insert_point(2 * bar, 0.8);
                    lane.insert_point(4 * bar, 0.3);
                    track.param_automation.push(daw_core::ParamLane {
                        plugin_uid: 0,
                        slot: 1,
                        param_id: 5,
                        name: "Makeup".to_owned(),
                        min: 0.0,
                        max: 24.0,
                        stepped: false,
                        lane,
                    });
                    self.timeline.automation_lanes.insert(
                        track.id,
                        vec![timeline::AutoParam::Plugin {
                            slot: 1,
                            param_id: 5,
                        }],
                    );
                }
                self.sync_project_to_engine(false, None);
                if let Some(&(track, clip)) = picked.first() {
                    self.selected_track_id = Some(track);
                    self.selected_clip = Some(clip);
                }
                self.timeline.selection = picked;
            }
            Scenario::Recording | Scenario::Recorded => {
                if scenario == Scenario::Recorded
                    && let Some(dir) = std::env::var_os("OVERDAW_CAPTURE_PROJECT_DIR")
                {
                    // Takes land beside the (unsaved) project path, not in the data directory.
                    self.doc.path = Some(std::path::PathBuf::from(dir).join("Capture.json"));
                }
                if let Ok(id) =
                    crate::recording::recording_target(&self.project, self.active_track_id())
                {
                    self.project.track_mut(id).unwrap().input_source =
                        crate::recording::audio_source(self.recording.input_channel_map);
                }
                // The live take also exercises monitoring (this scenario's input is usually silent).
                self.recording.monitor_audio = scenario == Scenario::Recording;
                self.recording.count_in_bars = 0;
                self.start_recording(0.0);
            }
            Scenario::Spectrum | Scenario::ExpandedEq => {
                // A return carries only its inserts, so the EQ card (and
                // its spectrum) sits at the start of the Devices row.
                self.add_return(false, 0.0);
                let first = self.project.tracks.first().map(|t| t.id);
                let ret = self
                    .project
                    .tracks
                    .iter()
                    .find(|t| t.is_return())
                    .map(|t| t.id);
                if let (Some(first), Some(ret)) = (first, ret) {
                    self.project.set_send_level(first, ret, 0.9);
                    let uid = self.project.allocate_id();
                    if scenario == Scenario::ExpandedEq {
                        self.device_chain.expanded_eq = Some((ret, uid));
                    }
                    if let Some(track) = self.project.track_mut(ret) {
                        track.clap_effects = vec![daw_core::ClapPluginConfig {
                            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
                            uid,
                            plugin_id: "org.overdaw.eq".to_owned(),
                            plugin_name: "OverDAW EQ".to_owned(),
                            ..Default::default()
                        }];
                    }
                    self.selected_track_id = Some(ret);
                }
                self.bottom_tab = BottomTab::Devices;
                self.sync_project_to_engine(false, None);
                self.toggle_play_or_finish_recording(0.0);
            }
            Scenario::Tuner => {
                self.selected_track_id = self.project.tracks.first().map(|t| t.id);
                self.tuner.enabled = true;
                self.toggle_play_or_finish_recording(0.0);
            }
            Scenario::Tempo => {
                let bar = self.project.transport.time_signature.ticks_per_bar();
                self.project.signature_points = vec![
                    daw_core::SignaturePoint {
                        tick: 2 * bar,
                        signature: daw_core::TimeSignature {
                            numerator: 3,
                            denominator: 4,
                        },
                    },
                    daw_core::SignaturePoint {
                        tick: 2 * bar + 2 * 2880,
                        signature: daw_core::TimeSignature {
                            numerator: 6,
                            denominator: 8,
                        },
                    },
                ];
                self.project.tempo_points = vec![
                    daw_core::TempoPoint {
                        tick: 2 * bar,
                        bpm: 90.0,
                    },
                    daw_core::TempoPoint {
                        tick: 4 * bar,
                        bpm: 140.0,
                    },
                ];
                self.timeline.tempo_lane.visible = true;
                self.sync_project_to_engine(false, None);
            }
            Scenario::Stretch => {
                let dir = std::env::var_os("OVERDAW_CAPTURE_PROJECT_DIR")
                    .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
                self.doc.path = Some(dir.join("Capture.json"));
                // Two seconds of a decaying tone, loudest at the start, so reversal shows.
                let rate = 48_000_u32;
                let take: Vec<f32> = (0..2 * rate as usize)
                    .flat_map(|i| {
                        let t = i as f32 / rate as f32;
                        let s = (t * 220.0 * std::f32::consts::TAU).sin() * (-1.5 * t).exp() * 0.5;
                        [s, s]
                    })
                    .collect();
                let path = dir.join("Capture Tone.wav");
                if daw_engine::write_recording_wav(&path, rate, &take).is_err() {
                    return;
                }
                let bar = self.project.transport.time_signature.ticks_per_bar();
                let Some(track) = self.project.add_track("Tone") else {
                    return;
                };
                let reference = path.to_string_lossy().into_owned();
                let Some(clip) = self
                    .project
                    .add_audio_clip(track, "Tone", reference, 0, bar)
                else {
                    return;
                };
                let tempo = self.project.tempo_map();
                if let Some(audio) = self.project.audio_clip_mut(track, clip) {
                    audio.set_follow_tempo(true, &tempo);
                }
                self.project.tempo_points = vec![daw_core::TempoPoint {
                    tick: bar / 2,
                    bpm: 60.0,
                }];
                self.timeline.tempo_lane.visible = true;
                if let Ok(decoded) = daw_engine::decode_audio_file(&path) {
                    self.audio_cache.insert(path, decoded);
                }
                self.sync_project_to_engine(false, None);
                self.selected_track_id = Some(track);
                self.selected_clip = Some(SelectedClip::Audio(clip));
                self.request_clip_process(
                    clip_process::ClipProcess::Reverse,
                    &[(track, clip)],
                    0.0,
                );
            }
            Scenario::VocalTake => {
                self.capture_vocal_take();
            }
            Scenario::LiveTake => {
                let Some(id) = self.project.add_track("Vocal") else {
                    return;
                };
                for track in &mut self.project.tracks {
                    track.armed = track.id == id;
                }
                self.project.track_mut(id).unwrap().input_source =
                    crate::recording::audio_source(self.recording.input_channel_map);
                self.selected_track_id = Some(id);
                self.selected_clip = None;
                self.sync_project_to_engine(false, None);
                let take = vocal_take(48_000);
                let bar = self.project.transport.time_signature.ticks_per_bar();
                let tempo = self.project.tempo_map();
                let end = tempo.seconds_to_tick(tempo.tick_to_seconds(bar) + 7.0);
                self.transport.issue_seek_tick(
                    end,
                    &mut self.project.transport,
                    self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx),
                );
                self.stage_live_take(id, bar, &take[..7 * 48_000 * 2]);
            }
            Scenario::DevicesUnder => {
                let first = self.project.tracks.first().map(|t| t.id);
                self.selected_track_id = first;
                self.selected_clip = first
                    .and_then(|id| self.project.track(id))
                    .and_then(|t| t.clips.first())
                    .map(|c| SelectedClip::Midi(c.id));
                self.bottom_tab = BottomTab::PianoRoll;
                self.focus.editor = crate::EditorFocus::PianoRoll;
                self.layout.devices_under = true;
                self.layout.inspector_tab = crate::track_inspector::InspectorTab::Instrument;
                self.samples.open = true;
                self.samples.tab = crate::sample_browser::BrowserTab::Instruments;
                self.samples.favorite_plugins = vec![daw_plugins::DRUMS_ID.to_owned()];
                self.samples.recent_plugins = vec!["org.overdaw.fm-keys".to_owned()];
            }
            Scenario::Beatbox => self.audio_to_midi.capture_beatbox(),
            Scenario::Loops => {
                let folder = std::env::temp_dir().join("overdaw-capture-loops");
                let _ = std::fs::create_dir_all(&folder);
                let rate = 22_050_u32;
                for (name, bpm) in [
                    ("Dusty Break 87bpm", 87.0),
                    ("Warm Keys 124 BPM Am", 124.0),
                    ("House Top Loop With A Very Long Name 128bpm F#min", 128.0),
                    ("Kick 808", 480.0),
                    ("Unlabelled Beat", 110.0),
                ] {
                    let beats = if name.starts_with("Kick") { 1.0 } else { 8.0 };
                    let samples: Vec<f32> = (0..(beats * 60.0 / bpm * f64::from(rate)) as usize)
                        .flat_map(|i| {
                            let beat = f64::from(i as u32) / f64::from(rate) * bpm / 60.0;
                            let since = beat.fract() * 60.0 / bpm;
                            let hit = (since * 350.0).sin() * (-since * 18.0).exp();
                            [0.7 * hit as f32; 2]
                        })
                        .collect();
                    let path = folder.join(format!("{name}.wav"));
                    let _ = daw_engine::write_recording_wav(&path, rate, &samples);
                }
                self.samples.folders = vec![folder.clone()];
                self.samples.selected = Some(folder.join("Dusty Break 87bpm.wav"));
                self.set_sample_browser_open(true);
            }
            Scenario::FieldClash => {
                let places = [(-0.5, 0.6), (0.0, 0.9), (0.25, 1.1)];
                for (track, (pan, volume)) in self.project.tracks.iter_mut().zip(places) {
                    track.pan = pan;
                    track.volume = volume;
                }
                self.sync_project_to_engine(false, None);
                self.open_live_view(crate::live_views::View::Field);
                self.toggle_play_or_finish_recording(0.0);
            }
            Scenario::Shape => {
                self.bottom_tab = BottomTab::PianoRoll;
                self.piano_roll.show_shape = true;
                self.piano_roll.scale = Some((0, crate::piano_roll::ScaleKind::Major));
            }
            Scenario::Band
            | Scenario::BandAudio
            | Scenario::BandDevices
            | Scenario::BandTracks
            | Scenario::BandMixer
            | Scenario::BandPerform => {
                self.capture_band(scenario);
            }
            Scenario::Empty | Scenario::Start | Scenario::Demo => {}
        }
    }

    /// Eight seconds of three sung phrases with breaths, short pauses and
    /// room noise between them, on a new track starting at bar 2.
    fn capture_vocal_take(&mut self) -> Option<(u64, u64)> {
        let dir = std::env::var_os("OVERDAW_CAPTURE_PROJECT_DIR")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        self.doc.path = Some(dir.join("Capture.json"));
        let rate = 48_000_u32;
        let take = vocal_take(rate);
        let path = dir.join("Capture Vocal.wav");
        daw_engine::write_recording_wav(&path, rate, &take).ok()?;
        let bar = self.project.transport.time_signature.ticks_per_bar();
        let track = self.project.add_track("Vocal")?;
        let reference = path.to_string_lossy().into_owned();
        let seconds = take.len() as f64 / 2.0 / f64::from(rate);
        let tempo = self.project.tempo_map();
        let length = tempo.seconds_to_tick(tempo.tick_to_seconds(bar) + seconds) - bar;
        let clip = self
            .project
            .add_audio_clip(track, "Vocal", reference, bar, length)?;
        if let Ok(decoded) = daw_engine::decode_audio_file(&path) {
            self.audio_cache.insert(path, decoded);
        }
        self.sync_project_to_engine(false, None);
        self.selected_track_id = Some(track);
        self.selected_clip = Some(SelectedClip::Audio(clip));
        self.timeline.selection = vec![(track, SelectedClip::Audio(clip))];
        self.bottom_tab = BottomTab::PianoRoll;
        self.timeline.pixels_per_beat = 28.0;
        Some((track, clip))
    }
}

/// Interleaved stereo: three phrases of a vibrato voice with syllables,
/// a breath before the second phrase, and room noise at about -54 dBFS.
pub(crate) fn vocal_take(rate: u32) -> Vec<f32> {
    const PHRASES: [(f32, f32); 3] = [(0.30, 2.10), (2.95, 4.60), (5.80, 7.40)];
    let frames = 8 * rate as usize;
    let mut noise_state = 0x2545_f491_u32;
    let mut noise = move || {
        noise_state ^= noise_state << 13;
        noise_state ^= noise_state >> 17;
        noise_state ^= noise_state << 5;
        noise_state as f32 / u32::MAX as f32 * 2.0 - 1.0
    };
    let mut breath_lp = 0.0_f32;
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / rate as f32;
        let mut s = 0.002 * noise();
        if let Some(&(a, b)) = PHRASES.iter().find(|(a, b)| (*a..*b).contains(&t)) {
            let edge = ((t - a).min(b - t) / 0.03).min(1.0);
            // Syllables every 0.28 s, with short dips between them.
            let syllable = 0.55 + 0.45 * (std::f32::consts::PI * (t - a) / 0.28).sin().abs();
            let f0 = 196.0 * (1.0 + 0.012 * (t * 5.5 * std::f32::consts::TAU).sin());
            let phase = t * f0 * std::f32::consts::TAU;
            let voice = phase.sin() + 0.5 * (2.0 * phase).sin() + 0.25 * (3.0 * phase).sin();
            s += 0.22 * edge * syllable * voice;
        }
        // A soft breath just before the second phrase.
        let breath_at = PHRASES[1].0 - 0.22;
        if (breath_at..breath_at + 0.18).contains(&t) {
            breath_lp += 0.25 * (noise() - breath_lp);
            let env = (std::f32::consts::PI * (t - breath_at) / 0.18).sin();
            s += 0.05 * env * breath_lp;
        }
        out.extend_from_slice(&[s, s]);
    }
    out
}
