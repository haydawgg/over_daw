//! OverDAW desktop entry point (Milestones 1–5C):
//! - Uses `Project` as the single source of truth for transport, tracks, MIDI/audio clips, mixer, and FX.
//! - Wires UI <-> Engine lock-free `rtrb` command, live MIDI, CLAP node, & garbage queues plus atomic `SharedTelemetry`.
//! - Hosts File/Edit menu bar, `TransportBar`, Synth Rack + CLAP Plugin Hosting (`clack-host`) + track rename,
//!   Mixer, Piano Roll / Audio Clip inspector, Arrangement (`TimelineView` w/ waveform previews), coalesced
//!   `UndoHistory`, project JSON persistence, SMF `.mid`, live `midir` MIDI input, `symphonia` audio clip
//!   import, and offline WAV export.

mod app_settings;
mod audio_clip_editor;
mod audio_settings;
mod audio_to_midi;
mod auto_write;
mod capture;
mod chord_detect;
mod clap_matcher;
mod clap_sync;
mod clap_ui;
mod clip_edit;
mod clip_process;
mod clipboard;
mod command_palette;
mod commands;
mod device_chain;
mod edit;
mod editor_panel;
mod engine_commands;
mod keyboard_input;
mod media;
mod midi_input;
mod midi_learn;
mod mixer;
mod modal_focus;
mod piano_roll;
mod plugin_probe;
mod plugin_worker;
#[cfg(test)]
mod production_session;
mod project_files;
mod recording;
mod recording_journal;
mod reference;
mod reliability;
mod sample_browser;
mod shortcuts;
mod spectrum;
mod status_bar;
mod step_editor;
mod tempo_lane;
mod theme;
mod timeline;
mod top_panel;
mod track_inspector;
mod track_render;
mod track_templates;
mod transport;
mod tuner;
mod workspace_layout;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use daw_core::{
    ClapPluginConfig, Command, Garbage, Project, SharedTelemetry, TelemetrySnapshot, Track,
    UndoHistory, monotonic_ns,
};
use daw_engine::{
    AudioBufferCache, AudioHost, AudioHostInfo, EngineChannels, HostId, OutputDeviceInfo,
    clap_host::{ClapPluginGarbage, ClapPluginRole},
    list_available_hosts, list_input_devices, list_midi_input_ports, list_output_devices,
};
use eframe::egui;
use engine_commands::EngineCommands;
use media::MediaLoader;
use midi_input::MidiInput;
use mixer::MixerView;
use piano_roll::PianoRollView;
use project_files::{FilePicker, FileWorkflow, ProjectAction, Recovery};
use rtrb::Consumer;
use status_bar::StatusBar;
use timeline::TimelineView;
use transport::{TransportBar, TransportRecordUi};

use commands::CommandId;
use modal_focus::{EditorFocus, FocusManager};

/// Unified clip selection across MIDI clips and audio sample clips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SelectedClip {
    Midi(u64),
    Audio(u64),
}

/// What was picked in File > Open Recent.
enum RecentChoice {
    Open(PathBuf),
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BottomTab {
    #[default]
    PianoRoll,
    Devices,
    Mixer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MountedClapRecord {
    instance_id: u64,
    config: ClapPluginConfig,
    /// The plug-in's state right after loading, restored when undo returns to a config
    /// with no saved state (instead of reloading the bundle from disk).
    initial_state: Option<std::sync::Arc<[u8]>>,
}

type ClapSlot = (u64, ClapPluginRole);

/// How long closing or restarting the audio device waits for the engine to hand mounted
/// CLAP plug-ins back for a main-thread stop/deactivate.
const CLAP_TEARDOWN_TIMEOUT: Duration = Duration::from_secs(1);

struct ActiveEngine {
    cmd_tx: EngineCommands,
    armed_track_id: Arc<AtomicU64>,
    telemetry: Arc<SharedTelemetry>,
    garbage_rx: Consumer<Garbage>,
    clap_cmd_tx: engine_commands::ClapCommands,
    clap_garbage_rx: Consumer<ClapPluginGarbage>,
    monitor_garbage_rx: Consumer<Box<daw_engine::MonitorFeed>>,
    delay_grow_rx: Consumer<daw_engine::DelayGrowRequest>,
}

fn main() -> eframe::Result {
    if let Some(result) = plugin_worker::run_requested() {
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let capture = capture::Capture::from_env();
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1340.0, 880.0])
        .with_min_inner_size([960.0, 540.0]);
    if capture.is_some() {
        // Screenshot mode: fullscreen-sized (or `OVERDAW_CAPTURE_SIZE=WxH`), and never steal
        // focus from other windows.
        let size = std::env::var("OVERDAW_CAPTURE_SIZE").ok().and_then(|text| {
            let (w, h) = text.split_once('x')?;
            Some([w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?])
        });
        viewport = match size {
            Some(size) => viewport.with_inner_size(size),
            None => viewport.with_maximized(true),
        }
        .with_active(false);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "OverDAW — Untitled",
        options,
        Box::new(|cc| {
            // Start the shared clock on the UI thread before audio or MIDI threads read it.
            let _ = monotonic_ns();
            theme::install(&cc.egui_ctx);
            let mut app = DawApp::desktop();
            if let Some(capture) = capture {
                app.apply_capture_scenario(capture.scenario);
                app.capture = Some(capture);
            } else {
                app.files.recovery = Recovery::discover();
                app.recover_journaled_takes();
                app.restore_layout(&cc.egui_ctx);
                app.show_audio_settings = !app.audio_setup_complete || app.audio_host.is_none();
                app.refresh_track_templates();
            }
            Ok(Box::new(app))
        }),
    )
}

struct DawApp {
    project: Project,
    audio_cache: AudioBufferCache,
    reference: reference::ReferenceState,
    history: UndoHistory,
    gesture_in_progress: bool,
    /// The last committed edit was rolled back by the budget guard.
    last_edit_rejected: bool,
    /// This frame's pre-edit project for widget edits made while drawing
    /// (`None` on frames that cannot edit). See `edit.rs`.
    frame_before: Option<Project>,
    /// The surface owning the current plug-in parameter gesture, if any.
    param_gesture: Option<edit::ParamGestureKey>,
    /// UI time of the last MIDI Learn CC folded into the open gesture.
    midi_learn_gesture_last: Option<f64>,
    /// Engine resyncs requested by this frame's widget edits (`edit.rs`).
    frame_sync: edit::Sync,
    current_project_path: Option<PathBuf>,
    /// Bumped on every project replacement; exports stamp the generation
    /// they started under so a mid-render switch can't inherit stale state.
    project_generation: u64,
    /// Cached output-device capabilities for the settings window, keyed by
    /// (host, device); querying CPAL every frame is needlessly expensive.
    caps_cache: Option<(
        Option<daw_engine::HostId>,
        Option<String>,
        daw_engine::DeviceCapabilities,
    )>,
    saved_project: Option<Project>,
    is_dirty: bool,
    project_title_draft: Option<String>,
    /// Keyboard Shortcuts window (F1).
    step_editor: step_editor::StepEditor,
    show_shortcuts: bool,
    shortcuts: shortcuts::Editor,
    palette: command_palette::Palette,
    /// Settings as last written to disk; layout changes are saved when they differ.
    persisted_settings: app_settings::AppSettings,
    /// Layout autosave is on (off in screenshot mode so captures never touch settings).
    layout_restored: bool,
    ui_zoom: f32,
    inspector_width: f32,
    recent_projects: Vec<PathBuf>,
    /// The tip strip was closed (persisted in app settings).
    tips_dismissed: bool,
    tip_index: usize,
    /// Arrangement height the user dragged to; `None` fits the tracks.
    arrange_height: Option<f32>,
    last_window_title: String,
    status_bar: StatusBar,
    reliability: reliability::Dashboard,
    engine_track_ids: Vec<u64>,
    /// `Some(reason)` while the project exceeds the playback budgets:
    /// editing and saving work, but nothing is prepared for the engine
    /// and playback requests are refused (safe mode).
    playback_over_budget: Option<String>,

    selected_track_id: Option<u64>,
    selected_clip: Option<SelectedClip>,
    focus: FocusManager,
    bottom_tab: BottomTab,

    audio_host: Option<AudioHost>,
    channels: Option<ActiveEngine>,
    available_hosts: Vec<AudioHostInfo>,
    selected_host_id: Option<HostId>,
    available_devices: Vec<OutputDeviceInfo>,
    audio_setup_complete: bool,
    audio_draft: Option<audio_settings::Draft>,
    requested_output: audio_settings::Output,
    audio_error: Option<String>,
    /// Stream-error counter value last surfaced to the user (live
    /// disconnect polling in `logic` warns when it increments).
    audio_stream_errors_seen: u64,
    /// Why the opened backend differs from the requested one, when it fell back.
    audio_backend_note: Option<String>,

    midi: MidiInput,
    midi_output: Option<daw_engine::MidiOutputHost>,
    available_midi_output_ports: Vec<String>,
    enabled_midi_output_ports: Vec<String>,
    midi_learn_mode: bool,
    midi_learn_target: Option<daw_core::MidiLearnTarget>,

    transport: TransportBar,
    timeline: TimelineView,
    tuner: tuner::Tuner,
    piano_roll: PianoRollView,
    audio_editor: audio_clip_editor::AudioClipEditor,
    /// In-progress Touch/Latch live automation write, if any.
    auto_session: Option<auto_write::AutoWriteSession>,
    /// UI time of the last throttled sequence sync from live writing.
    auto_last_sync: f64,
    /// Live-write request queued by a slider drag (applied by the app shell).
    auto_write_request: Option<(u64, auto_write::AutoLaneKind, f32)>,
    /// Pre-gesture normalized value of a control whose live write is about
    /// to start (plug-in parameters), consumed by the session it matches.
    pending_auto_origin: Option<(u64, auto_write::AutoLaneKind, f32)>,
    mixer: MixerView,
    files: FileWorkflow,
    media_loader: MediaLoader,
    samples: sample_browser::SampleBrowser,
    track_render: Option<track_render::TrackRenderJob>,
    clip_process: Option<clip_process::ClipProcessJob>,
    audio_to_midi: audio_to_midi::AudioToMidiPanel,

    show_audio_settings: bool,
    show_synth_panel: bool,
    show_compact_inspector: bool,
    show_keyboard_panel: bool,
    computer_keyboard_enabled: bool,

    latest_telemetry: Option<TelemetrySnapshot>,
    /// Per-pitch flash intensity (selected-track triggers), decayed per frame.
    pitch_flash: [f32; 128],
    meter_peak_left: f32,
    /// Master output went over 0 dBFS; shown on the transport meter until clicked.
    master_clipped: bool,
    meter_peak_right: f32,
    /// Decaying peak-hold ticks for the transport master meter.
    meter_hold_left: f32,
    meter_hold_right: f32,
    retired_garbage_count: u64,

    clap: clap_ui::ClapHosting,

    recording: recording::RecordingState,
    /// Rolling buffer of recently played (but not recorded) MIDI for
    /// retrospective capture.
    retro: recording::RetrospectiveMidiBuffer,
    device_chain: device_chain::DeviceChainState,
    metronome_enabled: bool,
    metronome_gain: f32,
    /// `ui_time` of the latest frame, for status messages raised outside `ui`.
    last_ui_time: f64,
    /// Developer screenshot mode (`OVERDAW_CAPTURE`).
    capture: Option<capture::Capture>,

    base_octave: i8,
    qwerty_held: HashMap<egui::Key, (u64, u8)>,
    mouse_held_note: Option<(u64, u8)>,
}

impl Drop for DawApp {
    fn drop(&mut self) {
        // Always stop the audio stream and release StartedPluginAudioProcessor handles
        // before dropping UI-owned PluginInstance handles.
        if !self.is_dirty {
            self.clear_recovery();
        }
        // Stop the import worker (and any yt-dlp/ffmpeg child) before the
        // process exits; its temp dir is cleaned by the worker's own guards.
        self.audio_to_midi.abandon();
        self.retire_all_clap_nodes(CLAP_TEARDOWN_TIMEOUT);
        self.audio_host = None;
        self.drain_clap_garbage();
        self.close_live_input();
        self.channels = None;
        self.clap.mounted.clear();
        self.clap.instances.clear();
    }
}

impl DawApp {
    // Unit tests start with clean preferences and no host or MIDI connections.
    #[cfg(test)]
    fn new() -> Self {
        Self::from_settings(Default::default(), Vec::new())
    }

    fn desktop() -> Self {
        let available_hosts = list_available_hosts();
        let default_host_id = available_hosts.iter().find(|h| h.is_default).map(|h| h.id);
        let available_devices = list_output_devices(default_host_id).unwrap_or_default();
        let available_midi_ports = list_midi_input_ports().unwrap_or_default();

        let mut app = Self::from_settings(app_settings::AppSettings::load(), available_midi_ports);
        app.available_hosts = available_hosts;
        app.selected_host_id = default_host_id;
        app.available_devices = available_devices;
        app.available_midi_output_ports = daw_engine::list_midi_output_ports().unwrap_or_default();
        if let Err(err) = app.start_audio_device(app.requested_output.clone()) {
            app.audio_error = Some(err.clone());
            app.set_status(err, true, 0.);
        }
        app
    }

    fn from_settings(
        settings: app_settings::AppSettings,
        available_midi_ports: Vec<String>,
    ) -> Self {
        let mut project = empty_project();
        project.ensure_valid_next_id();
        let selected_track_id = project.tracks.first().map(|t| t.id);
        let selected_clip = first_selected_clip(&project, selected_track_id);
        // An empty project (no clip to edit) starts in Arrangement focus so
        // transport/timeline shortcuts own the keys; Piano Roll focus is
        // taken when a clip is created/opened.
        let has_selected_clip = selected_clip.is_some();
        let engine_track_ids = project.tracks.iter().map(|t| t.id).collect();

        Self {
            saved_project: Some(project.clone()),
            project,
            audio_cache: AudioBufferCache::default(),
            reference: Default::default(),
            history: UndoHistory::default(),
            gesture_in_progress: false,
            last_edit_rejected: false,
            frame_before: None,
            param_gesture: None,
            midi_learn_gesture_last: None,
            frame_sync: edit::Sync::NONE,
            current_project_path: None,
            project_generation: 0,
            caps_cache: None,
            is_dirty: false,
            project_title_draft: None,
            step_editor: Default::default(),
            show_shortcuts: false,
            shortcuts: shortcuts::Editor::new(settings.shortcuts.clone()),
            palette: Default::default(),
            tips_dismissed: settings.tips_dismissed,
            tip_index: 0,
            arrange_height: None,
            layout_restored: false,
            ui_zoom: 1.0,
            inspector_width: settings.inspector_width,
            recent_projects: settings.recent_projects.clone(),
            persisted_settings: settings.clone(),
            last_window_title: "OverDAW — Untitled".to_owned(),
            status_bar: StatusBar::default(),
            reliability: Default::default(),
            engine_track_ids,
            playback_over_budget: None,
            selected_track_id,
            selected_clip,
            focus: FocusManager::new(if has_selected_clip {
                EditorFocus::PianoRoll
            } else {
                EditorFocus::Timeline
            }),
            bottom_tab: BottomTab::PianoRoll,
            audio_host: None,
            channels: None,
            available_hosts: Vec::new(),
            selected_host_id: None,
            available_devices: Vec::new(),
            audio_setup_complete: settings.audio_setup_complete,
            audio_draft: None,
            requested_output: audio_settings::Output::from_settings(&settings),
            audio_error: None,
            audio_stream_errors_seen: 0,
            audio_backend_note: None,

            midi: {
                let mut midi = MidiInput::new(available_midi_ports);
                midi.enabled_ports = settings.midi_input_ports.clone();
                midi
            },
            midi_output: None,
            available_midi_output_ports: Vec::new(),
            enabled_midi_output_ports: settings.midi_output_ports.clone(),
            midi_learn_mode: false,
            midi_learn_target: None,
            transport: TransportBar::default(),
            timeline: TimelineView::default(),
            tuner: tuner::Tuner::default(),
            piano_roll: PianoRollView::default(),
            audio_editor: audio_clip_editor::AudioClipEditor::default(),
            auto_session: None,
            auto_last_sync: 0.0,
            auto_write_request: None,
            pending_auto_origin: None,
            mixer: MixerView::default(),
            files: FileWorkflow::default(),
            media_loader: MediaLoader::new(),
            samples: sample_browser::SampleBrowser::from_settings(
                settings.sample_folders.clone(),
                settings.sample_browser_open,
                settings.favorite_samples.clone(),
            ),
            track_render: None,
            clip_process: None,
            audio_to_midi: audio_to_midi::AudioToMidiPanel::default(),
            show_audio_settings: false,
            show_synth_panel: true,
            show_compact_inspector: false,
            show_keyboard_panel: false,
            computer_keyboard_enabled: false,
            latest_telemetry: None,
            pitch_flash: [0.0; 128],
            meter_peak_left: 0.0,
            master_clipped: false,
            meter_peak_right: 0.0,
            meter_hold_left: 0.0,
            meter_hold_right: 0.0,
            retired_garbage_count: 0,
            clap: clap_ui::ClapHosting::default(),
            recording: recording::RecordingState::new(&settings),
            retro: recording::RetrospectiveMidiBuffer::default(),
            device_chain: device_chain::DeviceChainState::default(),
            metronome_enabled: settings.metronome_enabled,
            metronome_gain: settings.metronome_gain,
            last_ui_time: 0.0,
            capture: None,
            base_octave: 4,
            qwerty_held: HashMap::new(),
            mouse_held_note: None,
        }
    }

    /// Sets up the starting state for a developer screenshot.
    fn apply_capture_scenario(&mut self, scenario: capture::Scenario) {
        use capture::Scenario;
        // Screenshots never show the tip strip, whatever the saved preference says.
        self.tips_dismissed = true;
        if scenario == Scenario::Empty {
            return;
        }
        self.request_project_action(ProjectAction::Demo, 0.0);
        match scenario {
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
                self.audio_setup_complete = false;
                self.show_audio_settings = true;
            }
            Scenario::Reliability => self.reliability.open = true,
            Scenario::Correction => self.capture_correction(),
            Scenario::Steps => {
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
                                ..Default::default()
                            }),
                        );
                    }
                }
                self.project.update_pattern(t, c, pattern);
                self.show_synth_panel = false;
                self.arrange_height = Some(210.);
            }
            Scenario::Palette => self.palette.open(),
            Scenario::Bindings => {
                self.show_shortcuts = true;
                self.shortcuts.customize = true;
            }
            Scenario::Shortcuts => self.show_shortcuts = true,
            Scenario::Panels => {
                self.show_keyboard_panel = true;
                self.files.export.open = true;
                self.show_audio_settings = true;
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
                    self.current_project_path =
                        Some(std::path::PathBuf::from(dir).join("Capture.json"));
                }
                self.recording.record_audio = true;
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
                self.current_project_path = Some(dir.join("Capture.json"));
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
            Scenario::Empty | Scenario::Demo => {}
        }
    }

    fn active_track_id(&self) -> Option<u64> {
        self.selected_track_id
            .filter(|&id| self.project.track(id).is_some())
            .or_else(|| self.project.tracks.first().map(|t| t.id))
    }

    fn active_track_mut(&mut self) -> Option<&mut Track> {
        if let Some(id) = self.selected_track_id
            && self.project.track(id).is_some()
        {
            return self
                .project
                .track_mut(id)
                .filter(|track| !track.is_frozen());
        }
        self.project
            .tracks
            .first_mut()
            .filter(|track| !track.is_frozen())
            .map(|track| &mut **track)
    }

    /// End-of-frame check for widget edits made in place (timeline pencil,
    /// paste, drag-duplicate, piano-roll draws): re-derive plug-in refs, and
    /// roll the whole frame back (engine resync included) when it would make
    /// the project unsaveable.
    fn guard_frame_edits(&mut self, before: &Project) {
        // Widget edits (device chain, mixer inserts) may have changed a
        // chain or created references this frame.
        self.project.normalize_derived_state();
        self.last_edit_rejected = false;
        if projects_differ_ignoring_runtime(before, &self.project) {
            self.reject_over_budget_edit(before);
        }
    }

    fn sync_selection_bounds(&mut self) {
        // The master bus is a virtual selection (not a project track)
        // that is only valid while the Devices tab shows it; anywhere
        // else it falls back to the first track like any stale id.
        let track_valid = self.selected_track_id.is_some_and(|tid| {
            self.project.track(tid).is_some()
                || (tid == daw_core::MASTER_BUS_ID && self.bottom_tab == BottomTab::Devices)
        });
        if !track_valid {
            self.selected_track_id = self.project.tracks.first().map(|t| t.id);
        }

        if let Some(tid) = self.selected_track_id {
            let clip_valid = self
                .selected_clip
                .is_none_or(|clip| clip.bounds(&self.project, tid).is_some());
            if !clip_valid {
                self.selected_clip = first_selected_clip(&self.project, Some(tid));
            }
        } else {
            self.selected_clip = None;
        }

        self.sync_armed_track();
    }

    fn current_settings(&self) -> app_settings::AppSettings {
        app_settings::AppSettings {
            shortcuts: self.shortcuts.preferences.clone(),
            metronome_enabled: self.metronome_enabled,
            metronome_gain: self.metronome_gain,
            count_in_bars: self.recording.count_in_bars,
            pre_roll_bars: self.recording.pre_roll_bars,
            tips_dismissed: self.tips_dismissed,
            ui_zoom: self.ui_zoom,
            recent_projects: self.recent_projects.clone(),
            inspector_open: self.show_synth_panel,
            inspector_width: self.inspector_width,
            keyboard_open: self.show_keyboard_panel,
            mixer_tab: self.bottom_tab == BottomTab::Mixer,
            record_audio: self.recording.record_audio,
            midi_overdub: self.recording.midi_overdub,
            midi_input_ports: self.midi.enabled_ports.clone(),
            midi_output_ports: self.enabled_midi_output_ports.clone(),
            input_device: self.recording.input_device.clone(),
            input_channels: self.recording.input_channel_map,
            audio_setup_complete: self.audio_setup_complete,
            output_backend: self.requested_output.backend.clone(),
            output_device: self.requested_output.device.clone(),
            audio_safe_mode: self.requested_output.safe_mode,
            output_sample_rate: self.requested_output.rate,
            output_buffer_size: self.requested_output.buffer,
            record_offset_ms: self.recording.offset_ms,
            calibrated_path: self.recording.calibrated_path.clone(),
            sample_folders: self.samples.folders.clone(),
            sample_browser_open: self.samples.open,
            favorite_samples: self.samples.favorites.clone(),
        }
    }

    fn save_settings(&mut self) {
        let settings = self.current_settings();
        let result = settings.save();
        // Remember what was attempted so a failing disk doesn't retry every frame.
        self.persisted_settings = settings;
        if let Err(err) = result {
            self.set_status(
                format!("Could not save settings: {err}"),
                true,
                self.last_ui_time,
            );
        }
    }

    /// Re-applies the saved zoom, panels, and tab, and turns on layout autosave.
    fn restore_layout(&mut self, ctx: &egui::Context) {
        let saved = self.persisted_settings.clone();
        ctx.set_zoom_factor(saved.ui_zoom);
        self.ui_zoom = saved.ui_zoom;
        self.show_synth_panel = saved.inspector_open;
        self.show_keyboard_panel = saved.keyboard_open;
        self.inspector_width = saved.inspector_width;
        if saved.mixer_tab {
            self.bottom_tab = BottomTab::Mixer;
            self.focus.editor = EditorFocus::Mixer;
        }
        self.layout_restored = true;
    }

    /// Puts `path` at the top of File > Open Recent.
    pub(crate) fn remember_recent_project(&mut self, path: &std::path::Path) {
        let path = path.to_path_buf();
        self.recent_projects.retain(|p| *p != path);
        self.recent_projects.insert(0, path);
        self.recent_projects
            .truncate(app_settings::MAX_RECENT_PROJECTS);
    }

    /// Publish the request only after the stream opens. A failed attempt
    /// restores the previous effective stream and leaves its preferences intact.
    fn start_audio_device(&mut self, request: audio_settings::Output) -> Result<(), String> {
        let host_id = request.host(&self.available_hosts)?;
        let device_name = request.device.as_deref();
        // Snapshot plug-in state before any teardown: if a plug-in
        // refuses to save, abort the switch with the working device
        // (and its instances) still intact instead of tearing them
        // down and losing their state.
        let failures = self.snapshot_all_clap_states_into_project();
        if let Some(first) = failures.first() {
            return Err(format!(
                "Could not save {} state. Audio switch cancelled. {}",
                first.plugin_id, first.error
            ));
        }
        // Remember the currently working device so a failed switch can
        // fall back to it instead of leaving the session engineless.
        let previous = self.audio_host.as_ref().map(|host| {
            (
                host.host_id,
                host.device_name.clone(),
                host.sample_rate,
                host.requested_buffer_size,
            )
        });
        self.clear_reference();
        self.end_recording_for_engine_restart();
        let position = self.transport.playhead_tick;
        let was_playing = self.project.transport.playing;
        self.release_all_live_inputs();
        self.project.transport.playing = false;

        self.retire_all_clap_nodes(CLAP_TEARDOWN_TIMEOUT);
        self.audio_host = None;
        self.drain_clap_garbage();
        // The monitor feed belongs to the old engine; the input reopens (and hands its new
        // feed to the new engine) next frame if still needed.
        self.close_live_input();
        self.channels = None;
        self.clap.mounted.clear();
        self.clap.instances.clear();
        self.clap.restarting.clear();
        self.clap.inactive.clear();
        self.clap.sync_pending = false;
        self.clap.mount_backlog = false;
        self.clap.failed_mounts.clear();
        self.clap.error = None;
        self.audio_error = None;
        self.latest_telemetry = None;
        self.status_bar.reset_engine_load();
        let requested_options = daw_engine::AudioOutputOptions {
            sample_rate: request.rate,
            buffer_size: request.buffer,
        };
        match AudioHost::start_with_options(host_id, device_name, requested_options, &self.project)
        {
            Ok(connected) => {
                self.requested_output = request;
                self.finish_audio_device_start(connected, host_id, was_playing, position);
                Ok(())
            }
            Err(err) => {
                // Fall back to the previously working device immediately:
                // a failed switch must not strand the session without
                // audio (or silently lose the just-torn-down engine).
                match previous {
                    Some((prev_host, prev_name, prev_rate, prev_buffer)) => {
                        let fallback_options = daw_engine::AudioOutputOptions {
                            sample_rate: Some(prev_rate),
                            buffer_size: prev_buffer,
                        };
                        match AudioHost::start_with_options(
                            Some(prev_host),
                            Some(&prev_name),
                            fallback_options,
                            &self.project,
                        ) {
                            Ok(connected) => {
                                self.finish_audio_device_start(
                                    connected,
                                    Some(prev_host),
                                    was_playing,
                                    position,
                                );
                                Err(format!(
                                    "Could not switch audio output. Restored {prev_name}. {err}"
                                ))
                            }
                            Err(fallback_err) => {
                                let reason = format!(
                                    "Audio failed to start. {err}. Could not restore {prev_name}. {fallback_err}"
                                );
                                self.audio_error = Some(reason.clone());
                                Err(reason)
                            }
                        }
                    }
                    None => {
                        let reason = format!("Audio failed to start. {err}");
                        self.audio_error = Some(reason.clone());
                        Err(reason)
                    }
                }
            }
        }
    }

    /// Installs a freshly started audio host/engine pair (the success
    /// path of [`Self::start_audio_device`], for both the requested
    /// device and the previous-device fallback).
    fn finish_audio_device_start(
        &mut self,
        connected: (AudioHost, EngineChannels),
        requested_host: Option<HostId>,
        was_playing: bool,
        position: u64,
    ) {
        let (host, ch) = connected;
        let EngineChannels {
            cmd_tx,
            midi_in_txs,
            midi_out_rx,
            armed_track_id,
            telemetry,
            garbage_rx,
            clap_cmd_tx,
            clap_garbage_rx,
            monitor_garbage_rx,
            delay_grow_rx,
        } = ch;

        self.selected_host_id = Some(host.host_id);
        self.available_devices = list_output_devices(Some(host.host_id)).unwrap_or_default();
        // The opened backend is the effective one; say so when it fell back
        // from what was requested.
        self.audio_backend_note = match requested_host {
            Some(requested) if requested != host.host_id => Some(format!(
                "Requested {} is unavailable; using {} instead.",
                requested.name(),
                host.host_id.name()
            )),
            _ => None,
        };
        if let Some(note) = &host.fallback_note {
            match &mut self.audio_backend_note {
                Some(existing) => {
                    existing.push(' ');
                    existing.push_str(note);
                }
                None => self.audio_backend_note = Some(note.clone()),
            }
        }
        // Keep a missing named input selected. Opening it must fail explicitly,
        // never switch recording or monitoring to an unintended microphone.
        self.recording.available_inputs =
            list_input_devices(Some(host.host_id)).unwrap_or_default();
        self.recording.inputs_listed = true;
        self.recording.input_failure = None;
        self.transport.reset_stream_state(host.sample_rate);

        self.engine_track_ids = self.project.tracks.iter().map(|t| t.id).collect();

        armed_track_id.store(0, Ordering::Relaxed);

        self.midi.attach(midi_in_txs);
        // A prior output host belongs to the old engine queue; replace it.
        self.midi_output = Some(daw_engine::MidiOutputHost::new(midi_out_rx));
        for port in self.enabled_midi_output_ports.clone() {
            if let Some(output) = &mut self.midi_output
                && let Err(err) = output.connect_port(&port)
            {
                self.set_status(
                    format!("Could not open MIDI output “{port}”: {err}"),
                    true,
                    self.last_ui_time,
                );
            }
        }
        self.reliability.engine_started();
        self.audio_host = Some(host);
        self.check_calibrated_path(None);
        self.audio_stream_errors_seen = self
            .audio_host
            .as_ref()
            .map_or(0, |host| host.error_count.load(Ordering::Relaxed));
        self.channels = Some(ActiveEngine {
            cmd_tx: EngineCommands::new(cmd_tx),
            armed_track_id,
            telemetry,
            garbage_rx,
            clap_cmd_tx: engine_commands::ClapCommands::new(clap_cmd_tx),
            clap_garbage_rx,
            monitor_garbage_rx,
            delay_grow_rx,
        });
        self.sync_armed_track();
        self.sync_selected_track_telemetry();
        // The fresh engine starts with a zeroed consumed-CC mask; resync so
        // learned-CC suppression survives a device restart.
        self.sync_consumed_midi_ccs();
        self.sync_sequence_to_engine();
        self.sync_audio_clips_to_engine();
        self.sync_clap_plugins_to_engine(None);
        self.send_metronome_params();
        let cmd_tx = self.channels.as_mut().map(|ch| &mut ch.cmd_tx);
        self.transport
            .issue_seek_tick(position, &mut self.project.transport, cmd_tx);
        if was_playing && !self.playback_blocked_over_budget() {
            let cmd_tx = self.channels.as_mut().map(|ch| &mut ch.cmd_tx);
            self.transport
                .toggle_play(&mut self.project.transport, cmd_tx);
        }
    }

    fn send_metronome_params(&mut self) {
        self.send_command(Command::SetMetronome {
            enabled: self.metronome_enabled,
            gain: self.metronome_gain,
        });
    }

    fn send_command(&mut self, cmd: Command) {
        // Track which tracks the engine holds, so a later sync can remove any that undo or
        // loading made disappear, whichever pane added them.
        match cmd {
            Command::UpsertTrack { track_id, .. } if !self.engine_track_ids.contains(&track_id) => {
                self.engine_track_ids.push(track_id);
            }
            Command::RemoveTrack { track_id } => self.engine_track_ids.retain(|&id| id != track_id),
            _ => {}
        }
        // While a take records or finalizes, loop/tempo commands carry the
        // values locked at record start (see `recording::TimingLock`).
        let cmd = match &self.recording.timing_lock {
            Some(lock) if self.recording.session.is_some() || self.recording.is_finalizing() => {
                lock.pin(cmd)
            }
            _ => cmd,
        };
        let mut overflowed = false;
        if let Some(ch) = &mut self.channels {
            ch.cmd_tx.send(cmd);
            overflowed = ch.cmd_tx.take_overflowed();
        }
        if overflowed {
            self.set_status(
                "The audio engine stopped responding; pending changes were dropped. \
                 Restart the audio device to resync.",
                true,
                self.last_ui_time,
            );
        }
    }

    fn sync_tempo_to_engine(&mut self) {
        self.send_command(Command::SwapTempoMap(self.project.tempo_map()));
        self.send_command(Command::SwapSignatureMap(self.project.signature_map()));
    }

    fn sync_sequence_to_engine(&mut self) {
        if self.playback_blocked_over_budget() {
            return;
        }
        let seq = daw_core::PreparedSequence::new(self.project.compile_sequence());
        self.send_command(Command::SwapPreparedSequence(Box::new(seq)));
    }

    /// Re-reads the track-templates folder into the timeline's menu.
    fn refresh_track_templates(&mut self) {
        self.timeline.track_templates = track_templates::templates_dir()
            .map(|dir| track_templates::list_templates(&dir))
            .unwrap_or_default();
    }

    /// Saves `id`'s sound (instrument, effects with current plug-in state,
    /// mix settings) as a track template file.
    fn save_track_template(&mut self, id: u64, ui_time: f64) {
        if !self.capture_track_states(&[id]) {
            return;
        }
        let Some(template) = self.project.track_template(id) else {
            return;
        };
        let result = track_templates::templates_dir()
            .ok_or_else(|| "no user data folder is available".to_owned())
            .and_then(|dir| {
                track_templates::save_template(&dir, &template).map_err(|err| err.to_string())
            });
        match result {
            Ok(path) => {
                self.refresh_track_templates();
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(track_templates::TEMPLATE_SUFFIX))
                    .unwrap_or(&template.track.name)
                    .to_owned();
                self.set_status(
                    format!("Saved track template “{name}” (Arrangement › From Template)"),
                    false,
                    ui_time,
                );
            }
            Err(err) => {
                self.set_status(
                    format!("Couldn't save the track template: {err}"),
                    true,
                    ui_time,
                );
            }
        }
    }

    /// Adds the template at `path` as a new track below the selected one.
    /// Returns whether the project changed.
    fn add_track_from_template(&mut self, path: &std::path::Path, ui_time: f64) -> bool {
        let added = track_templates::load_template(path).and_then(|template| {
            self.project
                .add_track_from_template(&template, self.selected_track_id)
                .map_err(|err| err.to_string())
        });
        match added {
            Ok(id) => {
                self.sync_project_to_engine(false, Some(ui_time));
                self.selected_track_id = Some(id);
                self.selected_clip = None;
                let name = self
                    .project
                    .track(id)
                    .map(|track| track.name.clone())
                    .unwrap_or_default();
                self.set_status(format!("Added “{name}” from a template"), false, ui_time);
                true
            }
            Err(err) => {
                self.set_status(
                    format!("Couldn't add the track template: {err}"),
                    true,
                    ui_time,
                );
                false
            }
        }
    }

    /// Copies a track (clips, notes, plug-ins) below itself and selects the copy.
    fn duplicate_track(&mut self, id: u64, ui_time: f64) {
        if !self.capture_track_states(&[id]) {
            return;
        }
        let name = self
            .project
            .track(id)
            .map(|t| t.name.clone())
            .unwrap_or_default();
        match self.project.duplicate_track(id) {
            Some(copy) => {
                self.sync_project_to_engine(false, None);
                self.selected_track_id = Some(copy);
                self.selected_clip = first_selected_clip(&self.project, Some(copy));
                self.set_status(format!("Duplicated “{name}”"), false, ui_time);
            }
            None => {
                let returns_full = self.project.track(id).is_some_and(Track::is_return)
                    && self.project.return_count() >= daw_core::MAX_RETURNS;
                let reason = if returns_full {
                    format!(
                        "the project already has {} return tracks",
                        daw_core::MAX_RETURNS
                    )
                } else if self.project.tracks.len() < daw_core::MAX_TRACKS {
                    "the copy would make the project too large to save".to_owned()
                } else {
                    format!("the project already has {} tracks", daw_core::MAX_TRACKS)
                };
                self.set_status(format!("Can't duplicate: {reason}"), true, ui_time);
            }
        }
    }

    /// Adds a return track carrying a fully wet built-in reverb (or delay) and selects it.
    /// The caller records undo history.
    fn add_return(&mut self, delay: bool, ui_time: f64) {
        self.snapshot_clap_states_into_project();
        let base = if delay { "Delay" } else { "Reverb" };
        let taken = |name: &str| self.project.tracks.iter().any(|t| t.name == name);
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    base.to_owned()
                } else {
                    format!("{base} {n}")
                }
            })
            .find(|name| !taken(name))
            .unwrap_or_else(|| base.to_owned());
        match self.project.add_return_track(name.clone()) {
            Some(id) => {
                if let Some(track) = self.project.track_mut(id) {
                    track.clap_effects = vec![daw_engine::clap_host::builtin_return_effect(delay)];
                }
                self.sync_project_to_engine(false, Some(ui_time));
                self.selected_track_id = Some(id);
                self.selected_clip = None;
                self.set_status(
                    format!("Added return “{name}”: raise a track's send to feed it"),
                    false,
                    ui_time,
                );
            }
            None => self.set_status(
                format!(
                    "Can't add a return: the limit is {} returns and {} tracks",
                    daw_core::MAX_RETURNS,
                    daw_core::MAX_TRACKS
                ),
                true,
                ui_time,
            ),
        }
    }

    /// Adds a group (submix) bus track and selects it. The caller records undo history.
    fn add_group(&mut self, ui_time: f64) {
        let base = "Group";
        let taken = |name: &str| self.project.tracks.iter().any(|t| t.name == name);
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    base.to_owned()
                } else {
                    format!("{base} {n}")
                }
            })
            .find(|name| !taken(name))
            .unwrap_or_else(|| base.to_owned());
        match self.project.add_group_track(name.clone()) {
            Some(id) => {
                self.sync_project_to_engine(false, Some(ui_time));
                self.selected_track_id = Some(id);
                self.selected_clip = None;
                self.set_status(
                    format!("Added group “{name}”: route tracks into it with their Output menu"),
                    false,
                    ui_time,
                );
            }
            None => self.set_status(
                format!(
                    "Can't add a group: the limit is {} groups and {} tracks",
                    daw_core::MAX_GROUPS,
                    daw_core::MAX_TRACKS
                ),
                true,
                ui_time,
            ),
        }
    }

    fn sync_modulators_to_engine(&mut self) {
        let mod_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| Command::SetTrackModulators {
                track_id: t.id,
                modulators: Box::new(t.fixed_modulators()),
            })
            .collect();
        for cmd in mod_cmds {
            self.send_command(cmd);
        }
    }

    /// Whether playback preparation is blocked by the loop budgets.
    /// Sets/clears the safe-mode flag and announces transitions. Saving,
    /// loading and editing stay available in safe mode; only engine
    /// preparation (sequence/audio/plug-in syncs) is withheld.
    pub(crate) fn playback_blocked_over_budget(&mut self) -> bool {
        match self.project.validate_loop_budgets() {
            Ok(()) => false,
            Err(err) => {
                if self.playback_over_budget.is_none() {
                    self.set_status(
                        format!(
                            "Project too large for playback ({err}). Playback is disabled — \
                             editing and saving still work; delete or shorten material to \
                             re-enable playback."
                        ),
                        true,
                        self.last_ui_time,
                    );
                }
                self.playback_over_budget = Some(err);
                true
            }
        }
    }

    fn sync_project_to_engine(&mut self, stop_and_rewind: bool, ui_time: Option<f64>) {
        if self.playback_blocked_over_budget() {
            // Safe mode: empty the engine so nothing stale plays under a
            // project that must not be prepared, and stop the transport.
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .stop_and_rewind(&mut self.project.transport, cmd_tx);
            for old_id in std::mem::take(&mut self.engine_track_ids) {
                self.send_command(Command::RemoveTrack { track_id: old_id });
            }
            return;
        }
        if self.playback_over_budget.take().is_some() {
            self.set_status(
                "Project is back within playback budgets; playback re-enabled.".to_owned(),
                false,
                ui_time.unwrap_or(self.last_ui_time),
            );
        }
        self.project.ensure_valid_next_id();
        self.sync_selection_bounds();

        let prev_ids = self.engine_track_ids.clone();
        for old_id in prev_ids {
            if self.project.track(old_id).is_none() {
                self.send_command(Command::RemoveTrack { track_id: old_id });
            }
        }

        let track_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| Command::UpsertTrack {
                frozen: t.is_frozen(),
                track_id: t.id,
                patch: t.patch,
                volume: t.volume,
                pan: t.pan,
                muted: t.muted,
                solo: t.solo,
                filter: t.filter,
            })
            .collect();
        for cmd in track_cmds {
            self.send_command(cmd);
        }
        // Routing after every upsert, so sends never name a return the engine lacks.
        let routing_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| {
                let (kind, output_bus, sends) = t.routing();
                Command::SetTrackRouting {
                    track_id: t.id,
                    kind,
                    output_bus,
                    sends: Box::new(sends),
                }
            })
            .collect();
        for cmd in routing_cmds {
            self.send_command(cmd);
        }
        let utility_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| Command::SetTrackUtility {
                track_id: t.id,
                trim_db: t.input_trim_db,
                phase_invert: t.phase_invert,
                stereo_width: t.stereo_width,
            })
            .collect();
        for cmd in utility_cmds {
            self.send_command(cmd);
        }
        self.sync_modulators_to_engine();
        let fx_cmds: Vec<Command> = self
            .project
            .tracks
            .iter()
            .map(|t| Command::SetTrackNoteFx {
                track_id: t.id,
                note_fx: t.fixed_note_fx(),
            })
            .collect();
        for cmd in fx_cmds {
            self.send_command(cmd);
        }

        self.sync_tempo_to_engine();
        self.send_command(Command::SetLoopEnabled(
            self.project.transport.loop_region.enabled,
        ));
        self.send_command(Command::SetLoopRange {
            start_tick: self.project.transport.loop_region.start_tick,
            end_tick: self.project.transport.loop_region.end_tick,
        });
        self.send_command(Command::SetMasterVolume(self.project.master_volume));
        self.send_command(Command::SetMasterMono(self.project.master_mono));
        self.sync_sequence_to_engine();
        self.sync_audio_clips_to_engine();
        self.sync_clap_plugins_to_engine(ui_time);

        if stop_and_rewind {
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .stop_and_rewind(&mut self.project.transport, cmd_tx);
        }

        self.engine_track_ids = self.project.tracks.iter().map(|t| t.id).collect();
        self.sync_consumed_midi_ccs();
        self.sync_armed_track();
    }

    fn update_dirty_state(&mut self) {
        let was_dirty = self.is_dirty;
        self.is_dirty = self
            .saved_project
            .as_ref()
            .is_none_or(|saved| projects_differ_ignoring_runtime(saved, &self.project));
        if was_dirty && !self.is_dirty {
            self.clear_recovery();
        }
    }

    fn perform_undo(&mut self, ui_time: f64) {
        // Replacing the project under a live recording session would lose
        // the take (its clip insert targets the pre-undo tracks). The
        // same applies while the landed take is still finalizing: undo
        // would replace the project under the finalization completion.
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status("Finish the current recording before undoing", true, ui_time);
            return;
        }
        // A MIDI sweep in flight folds into one undo step first, so Undo
        // pops the whole sweep instead of abandoning it mid-gesture.
        self.flush_midi_learn_gesture();
        // A live-write session's `before` snapshot belongs to the pre-undo
        // project; abandon it instead of finishing against the undone one.
        self.auto_session = None;
        self.auto_write_request = None;
        // A param drag in flight belongs to the pre-undo state too: abandon
        // it so the next dragged frame records a fresh snapshot instead of
        // folding into the undone gesture (which would lose its undo step).
        self.param_gesture = None;
        // Capture plugin state changed since the last snapshot, so redo can restore it.
        self.snapshot_clap_states_into_project();
        if let Some(prev) = self.history.undo(&self.project) {
            let label = daw_core::describe_change(&prev, &self.project);
            self.clip_process = None;
            self.track_render = None;
            self.gesture_in_progress = false;
            self.release_all_live_inputs();
            self.project = prev;
            self.update_dirty_state();
            self.sync_project_to_engine(false, Some(ui_time));
            self.set_status(format!("Undid: {label}"), false, ui_time);
        }
    }

    fn perform_redo(&mut self, ui_time: f64) {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status("Finish the current recording before redoing", true, ui_time);
            return;
        }
        self.flush_midi_learn_gesture();
        self.auto_session = None;
        self.auto_write_request = None;
        self.param_gesture = None;
        if let Some(next) = self.history.redo(&self.project) {
            let label = daw_core::describe_change(&self.project, &next);
            self.clip_process = None;
            self.track_render = None;
            self.gesture_in_progress = false;
            self.release_all_live_inputs();
            self.project = next;
            self.update_dirty_state();
            self.sync_project_to_engine(false, Some(ui_time));
            self.set_status(format!("Redid: {label}"), false, ui_time);
        }
    }

    /// Undoes (`steps < 0`) or redoes (`steps > 0`) several edits at once (Edit > History).
    fn jump_history(&mut self, steps: isize, ui_time: f64) {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status(
                "Finish the current recording before jumping through history",
                true,
                ui_time,
            );
            return;
        }
        self.flush_midi_learn_gesture();
        self.auto_session = None;
        self.auto_write_request = None;
        self.param_gesture = None;
        if steps < 0 {
            self.snapshot_clap_states_into_project();
        }
        let mut moved = 0;
        for _ in 0..steps.unsigned_abs() {
            let next = if steps < 0 {
                self.history.undo(&self.project)
            } else {
                self.history.redo(&self.project)
            };
            let Some(next) = next else {
                break;
            };
            if moved == 0 {
                self.gesture_in_progress = false;
                self.release_all_live_inputs();
            }
            self.project = next;
            moved += 1;
        }
        if moved > 0 {
            self.clip_process = None;
            self.track_render = None;
            self.update_dirty_state();
            self.sync_project_to_engine(false, Some(ui_time));
            let verb = if steps < 0 { "Undid" } else { "Redid" };
            let noun = if moved == 1 { "edit" } else { "edits" };
            self.set_status(format!("{verb} {moved} {noun}"), false, ui_time);
        }
    }

    /// File > Open Recent: newest first; missing files are shown but can't be opened.
    fn recent_projects_menu(&self, ui: &mut egui::Ui) -> Option<RecentChoice> {
        ui.set_min_width(260.0);
        let mut choice = None;
        for path in &self.recent_projects {
            let name = path.file_stem().map_or_else(
                || path.display().to_string(),
                |stem| stem.to_string_lossy().into_owned(),
            );
            let exists = path.exists();
            let response = ui
                .add_enabled(exists, egui::Button::new(name))
                .on_hover_text(path.display().to_string())
                .on_disabled_hover_text(format!("Missing: {}", path.display()));
            if response.clicked() {
                choice = Some(RecentChoice::Open(path.clone()));
            }
        }
        ui.separator();
        if ui.button(CommandId::ClearRecent.menu_label()).clicked() {
            choice = Some(RecentChoice::Clear);
        }
        choice
    }

    /// Edit > History: every stored step, newest at the top. Returns how far to move
    /// (negative undoes, positive redoes) when an entry is clicked.
    fn history_menu(&self, ui: &mut egui::Ui) -> Option<isize> {
        const SHOWN: usize = 40;
        ui.set_min_width(260.0);
        let undo = self.history.undo_labels(&self.project);
        let redo = self.history.redo_labels(&self.project);
        if undo.is_empty() && redo.is_empty() {
            ui.label(egui::RichText::new("No edits yet").color(theme::palette::TEXT_FAINT));
            return None;
        }
        let mut jump = None;
        egui::ScrollArea::vertical()
            .max_height(420.0)
            .show(ui, |ui| {
                // Undone steps (redo), furthest first, dimmed.
                for (index, label) in redo.iter().enumerate().take(SHOWN).rev() {
                    let text = egui::RichText::new(label)
                        .color(theme::palette::TEXT_FAINT)
                        .italics();
                    if ui
                        .add(egui::Button::selectable(false, text))
                        .on_hover_text("Redo up to this edit")
                        .clicked()
                    {
                        jump = Some(index as isize + 1);
                    }
                }
                // Done steps, newest first; the newest is the current state.
                for (age, label) in undo.iter().rev().enumerate().take(SHOWN) {
                    let current = age == 0;
                    let response = ui.add(egui::Button::selectable(current, label.as_str()));
                    let response = if current {
                        response.on_hover_text("Current state")
                    } else {
                        response.on_hover_text("Go back to just after this edit")
                    };
                    if response.clicked() && !current {
                        jump = Some(-(age as isize));
                    }
                }
                if undo.len() > SHOWN {
                    ui.label(
                        egui::RichText::new(format!("{} older edits", undo.len() - SHOWN))
                            .size(11.0)
                            .color(theme::palette::TEXT_FAINT),
                    );
                }
                ui.separator();
                if ui
                    .add(egui::Button::selectable(
                        undo.is_empty(),
                        "Start of history",
                    ))
                    .on_hover_text("Undo every stored edit")
                    .clicked()
                    && !undo.is_empty()
                {
                    jump = Some(-(undo.len() as isize));
                }
            });
        jump
    }

    /// A slim, dismissible strip of tips for new users.
    fn draw_tip_strip(&mut self, ui: &mut egui::Ui) {
        if self.tips_dismissed {
            return;
        }
        let (text, binding) = TIPS[self.tip_index % TIPS.len()];
        let tip = match binding {
            Some(id) if id.shortcut(ui.ctx()).is_empty() => TIPS[0].0.to_owned(),
            Some(id) => text.replace("{}", &id.shortcut(ui.ctx())),
            None => text.to_owned(),
        };
        egui::Frame::new()
            .fill(theme::palette::BG2)
            .stroke(egui::Stroke::new(
                1.0,
                theme::role::ACCENT.gamma_multiply(0.35),
            ))
            .corner_radius(6.0)
            .inner_margin(egui::Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Tip")
                            .size(11.0)
                            .strong()
                            .color(theme::role::ACCENT),
                    );
                    ui.label(
                        egui::RichText::new(tip)
                            .size(12.0)
                            .color(theme::palette::TEXT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                theme::Button::icon(theme::Icon::Close)
                                    .small()
                                    .kind(theme::Kind::Ghost)
                                    .tooltip("Hide tips (Help ▸ Tips Strip brings them back)"),
                            )
                            .clicked()
                        {
                            self.tips_dismissed = true;
                            self.save_settings();
                        }
                        if ui
                            .add(
                                theme::Button::new(
                                    CommandId::Shortcuts.hint(ui.ctx(), "All shortcuts"),
                                )
                                .small()
                                .kind(theme::Kind::Ghost),
                            )
                            .clicked()
                        {
                            self.show_shortcuts = true;
                        }
                        if ui
                            .add(
                                theme::Button::new(format!(
                                    "Next tip ({}/{})",
                                    self.tip_index % TIPS.len() + 1,
                                    TIPS.len()
                                ))
                                .small()
                                .kind(theme::Kind::Ghost),
                            )
                            .clicked()
                        {
                            self.tip_index = (self.tip_index + 1) % TIPS.len();
                        }
                    });
                });
            });
        ui.add_space(4.0);
    }

    /// Keeps the engine's selected-track telemetry target in sync (called on
    /// engine init and every frame the queues drain, covering all selection
    /// changes without patching each assignment site).
    fn sync_selected_track_telemetry(&self) {
        if let Some(ch) = &self.channels {
            ch.telemetry
                .set_selected_track_id(self.selected_track_id.unwrap_or(0));
        }
    }

    fn drain_engine_queues(&mut self, dt_secs: f32) {
        self.sync_selected_track_telemetry();
        for flash in &mut self.pitch_flash {
            *flash = (*flash - dt_secs / 0.14).max(0.0);
        }
        self.drain_clap_garbage();
        self.service_clap_instances();

        // Delay-line growth is capped per frame: one latent insert can ask
        // for dozens of large buffers, and allocating them all in one frame
        // stalls the UI. Leftover requests stay in the ring for next frame.
        let mut grow_requests = [None; 32];
        let (snap, retired_now) = {
            let Some(ch) = &mut self.channels else {
                return;
            };
            ch.cmd_tx.flush();
            ch.clap_cmd_tx.flush();

            // Growable live engines start with empty compensation delay lines;
            // allocate what they asked for here (never on the audio thread).
            for slot in &mut grow_requests {
                let Ok(request) = ch.delay_grow_rx.pop() else {
                    break;
                };
                *slot = Some(request);
            }

            let mut retired = 0_u64;
            while let Ok(garbage) = ch.garbage_rx.pop() {
                // A retired preview buffer means that audition ended on the
                // engine side; clear the browser marker unless a newer
                // preview is already pending.
                if matches!(garbage, daw_core::Garbage::PreviewAudio(_))
                    && self.samples.preview_pending.is_none()
                {
                    self.samples.previewing = None;
                }
                drop(garbage);
                retired += 1;
            }

            let snap = ch.telemetry.read_and_reset_peaks();
            (snap, retired)
        };
        for request in grow_requests.into_iter().flatten() {
            self.send_command(daw_engine::grow_delay_line(request));
        }

        self.retired_garbage_count += retired_now;

        let decay = (-dt_secs / 0.12).exp();
        self.meter_peak_left = (self.meter_peak_left * decay).max(snap.peak_left);
        self.meter_peak_right = (self.meter_peak_right * decay).max(snap.peak_right);
        self.meter_hold_left =
            transport::peak_hold_decay(self.meter_hold_left, snap.peak_left, dt_secs);
        self.meter_hold_right =
            transport::peak_hold_decay(self.meter_hold_right, snap.peak_right, dt_secs);
        self.master_clipped |= snap.peak_left.max(snap.peak_right) >= 1.0;

        for pitch in 0..128 {
            let word = snap.triggered_pitches[pitch / 64];
            if word >> (pitch % 64) & 1 == 1 {
                self.pitch_flash[pitch] = 1.0;
            }
        }
        self.mixer.update_track_meters(&snap, dt_secs);
        self.status_bar.update_engine_load(&snap, dt_secs);
        self.transport
            .sync_from_telemetry(&snap, &mut self.project.transport);
        let newly_capped = snap.latency_capped
            && !self
                .latest_telemetry
                .is_some_and(|previous| previous.latency_capped);
        self.latest_telemetry = Some(snap);
        if newly_capped {
            self.set_status(
                "A plug-in chain's latency is too long to compensate fully; that track plays late",
                true,
                self.last_ui_time,
            );
        }
    }

    /// Finishes the active recording (keeping the take) as one undoable edit.
    pub(crate) fn finish_recording_as_edit(&mut self, ui_time: f64) -> bool {
        let before = self.project.clone();
        self.finish_recording(ui_time, true) && self.commit_recorded_edit(&before, edit::Sync::NONE)
    }

    /// Space / Play-Pause: ends an active recording (keeping the take), else toggles play.
    pub(crate) fn toggle_play_or_finish_recording(&mut self, ui_time: f64) {
        if self.recording.session.is_some() {
            self.finish_recording_as_edit(ui_time);
        } else if self.playback_blocked_over_budget() {
            self.set_status(
                "Playback disabled: project too large for playback. Delete or shorten \
                 material to re-enable."
                    .to_owned(),
                true,
                ui_time,
            );
        } else {
            if self.playback_over_budget.is_some() {
                // Back under budget via editing: re-prepare the (emptied)
                // engine before playing.
                self.sync_project_to_engine(false, Some(ui_time));
            }
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .toggle_play(&mut self.project.transport, cmd_tx);
        }
    }
}

impl DawApp {
    /// Surfaces live CPAL stream errors (device unplug/disconnect) the
    /// moment the host's error counter increments, instead of leaving
    /// the user listening to silence with no explanation.
    fn poll_audio_stream_errors(&mut self, ui_time: f64) {
        let (errors, detail) = match &self.audio_host {
            Some(host) => (
                host.error_count.load(Ordering::Relaxed),
                host.last_stream_error(),
            ),
            None => (0, None),
        };
        if errors > self.audio_stream_errors_seen {
            self.audio_stream_errors_seen = errors;
            let detail = detail.unwrap_or_else(|| "unknown stream error".to_owned());
            self.set_status(
                format!(
                    "Audio output error ({errors} total) — {detail}. Check Session reliability or Audio settings."
                ),
                true,
                ui_time,
            );
        }
    }
}

/// Merge the panels' edits into one undo decision at the end of the pass.
#[derive(Default)]
struct FrameEdits {
    gesture: bool,
    discrete: bool,
}

impl eframe::App for DawApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let dt = ctx.input(|i| i.unstable_dt).clamp(0.0, 0.1);
        let ui_time = ctx.input(|i| i.time);
        self.last_ui_time = ui_time;
        self.drain_engine_queues(dt);
        self.poll_recording_finalization(ui_time);
        if self.recording.is_finalizing() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        if self.clap.sync_pending {
            self.sync_clap_plugins_to_engine(None);
        } else if self.clap.mount_backlog {
            self.continue_clap_mount_backlog();
            ctx.request_repaint();
        }
        if self.clap.probes.any_running() {
            self.poll_plugin_probes(ui_time);
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.poll_file_jobs(ctx, ui_time);
        self.poll_media(ui_time);
        self.poll_track_render(ui_time);
        self.poll_clip_process(ui_time);
        self.poll_audio_to_midi(ui_time);
        if self.track_render.is_some()
            || self.clip_process.is_some()
            || self.audio_to_midi.is_running()
            || self.audio_to_midi.sf_download_active()
        {
            // Worker threads don't wake the UI, so check back for their results.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.poll_clap_scan(ctx, ui_time);
        self.poll_audio_stream_errors(ui_time);
        self.poll_recording(ctx, ui_time);
        let pointer_down = ctx.input(|i| i.pointer.any_down());
        let control_held = self.auto_write_control_held(pointer_down);
        self.poll_auto_write(ui_time, control_held);

        if self.midi.poll_activity(ui_time) {
            self.set_status("MIDI input overflowed; some notes were lost", true, ui_time);
        }
        self.status_bar.expire_info(ui_time);
        self.ui_zoom = ctx.zoom_factor();
        if self.layout_restored
            && !ctx.input(|i| i.pointer.any_down())
            && self.current_settings() != self.persisted_settings
        {
            self.save_settings();
        }

        let file_label = self
            .current_project_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("Untitled");
        let dirty_suffix = if self.is_dirty { " *" } else { "" };
        let desired_title = format!("OverDAW — {file_label}{dirty_suffix}");
        if desired_title != self.last_window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(desired_title.clone()));
            self.last_window_title = desired_title;
        }

        let active_voices = self.latest_telemetry.map_or(0, |t| t.active_voices);
        if let Some(deadline) = self
            .clap
            .instances
            .values()
            .filter_map(|p| p.next_timer())
            .min()
        {
            ctx.request_repaint_after(
                deadline.saturating_duration_since(std::time::Instant::now()),
            );
        }
        let export_running = self.files.export.is_running() || self.media_loader.is_loading();
        let midi_recent = self
            .midi
            .last_activity_time
            .is_some_and(|t| (ui_time - t) < 0.25);
        if self.project.transport.playing
            || active_voices > 0
            || self.meter_peak_left > 1e-4
            || self.meter_peak_right > 1e-4
            || export_running
            || midi_recent
            || self
                .clap
                .instances
                .values()
                .any(|plugin| plugin.editor_open())
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            // Truly idle: input events wake egui immediately anyway; this
            // only bounds how stale polled state (jobs, devices) can get.
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ui_time = ctx.input(|i| i.time);
        let compact = modal_focus::compact(&ctx);
        self.sync_selection_bounds();
        // The tab can change in the command palette or the menu bar before the editors draw.
        let previous_tab = self.bottom_tab;
        self.handle_keyboard_input(&ctx, ui_time);
        let content_height = ctx.input(|i| i.content_rect().height());
        self.handle_workspace_hotkeys(&ctx, content_height, ui_time);

        // Undo needs the pre-edit project, but cloning it every frame is costly for big
        // sessions. Edits only come from input, so skip the copy on hover-only frames
        // (idle, playback) and while an already-started drag is just moving.
        let may_edit = self.palette.edit.is_some()
            || frame_may_edit(&ctx, self.gesture_in_progress)
            || self.timeline.is_renaming()
            || self.mixer.is_renaming()
            || self.project_title_draft.is_some();
        if may_edit {
            // Fold any drained plug-in parameter state into the project
            // BEFORE capturing the pre-edit snapshot, so an unrelated
            // edit's Undo can never revert a parameter edit (P1-9).
            self.snapshot_clap_states_into_project();
        }
        self.frame_before = may_edit.then(|| self.project.clone());

        let mut edits = FrameEdits::default();
        let total_display_bars = project_total_bars(&self.project);
        self.draw_top_panel(ui, ui_time, compact, total_display_bars, &mut edits);
        self.draw_status_bar(ui, ui_time);
        self.show_track_inspector(
            ui,
            ui_time,
            compact,
            &mut edits.gesture,
            &mut edits.discrete,
        );
        if let Some((tid, kind, value)) = self.auto_write_request.take() {
            self.note_auto_write_with_snapshot(
                tid,
                kind,
                value,
                ui_time,
                self.frame_before.clone(),
            );
        }
        self.capture_new_dialogs(&ctx);
        self.draw_sample_browser(ui, ui_time);

        self.draw_keyboard_panel(ui, compact);
        self.draw_editor_panel(
            ui,
            ui_time,
            compact,
            total_display_bars,
            previous_tab,
            &mut edits,
        );
        self.sync_selection_bounds();

        let frame_before = self.frame_before.take();
        if let Some(before) = &frame_before {
            self.guard_frame_edits(before);
        }
        let ended_gesture = commit_frame_undo(
            &mut self.history,
            &mut self.gesture_in_progress,
            &self.project,
            frame_before.as_ref(),
            edits.gesture,
            edits.discrete,
        );
        if ended_gesture {
            self.update_dirty_state();
        }
        self.flush_queued_sync();

        self.draw_audio_to_midi_panel(&ctx, ui_time);
        self.draw_reliability(&ctx);
        self.draw_audio_settings(&ctx, ui_time);
        if !self.show_audio_settings {
            // Every close path (window X, Escape, top-bar toggle) lands here;
            // monitoring/recording reopen the input on their own if needed.
            self.recording.input_testing = false;
        }
        self.draw_clap_editor_window(&ctx, ui_time);
        // The floating plug-in window runs after the inspector drain above;
        // drain again so Touch/Latch writes from its sliders land same-frame.
        if let Some((tid, kind, value)) = self.auto_write_request.take() {
            self.note_auto_write_with_snapshot(tid, kind, value, ui_time, frame_before.clone());
        }
        self.draw_shortcuts_window(&ctx);
        if self
            .capture
            .as_ref()
            .is_some_and(capture::Capture::stop_recording_now)
        {
            self.finish_recording_as_edit(ui_time);
        }
        if let Some(capture) = &mut self.capture {
            capture.tick(&ctx);
        }
        self.handle_dropped_files(&ctx, ui_time);
        self.show_file_workflows(&ctx, frame, ui_time);
        self.focus.end_pass(&ctx);
    }
}

/// Track identity color from the track's stored palette slot. The hues stay clear of the
/// role colors that sit beside them on track headers (record red, solo amber, loop gold,
/// monitor teal, mute magenta), so a track color never reads as a button state.
const TRACK_PALETTE: [(egui::Color32, &str); daw_core::TRACK_COLOR_COUNT as usize] = [
    (egui::Color32::from_rgb(76, 178, 232), "Sky"),
    (egui::Color32::from_rgb(232, 128, 156), "Rose"),
    (egui::Color32::from_rgb(92, 198, 124), "Emerald"),
    (egui::Color32::from_rgb(164, 134, 240), "Violet"),
    (egui::Color32::from_rgb(174, 206, 92), "Lime"),
    (egui::Color32::from_rgb(118, 144, 244), "Periwinkle"),
    (egui::Color32::from_rgb(148, 186, 140), "Sage"),
    (egui::Color32::from_rgb(150, 166, 192), "Steel"),
];

pub(crate) fn track_accent_color(track: &daw_core::Track) -> egui::Color32 {
    TRACK_PALETTE[usize::from(track.color.unwrap_or(0)) % TRACK_PALETTE.len()].0
}

/// Per-clip accent: the clip's own color override, else its track's.
pub(crate) fn clip_accent_color(track: &daw_core::Track, clip_color: Option<u8>) -> egui::Color32 {
    clip_color.map_or_else(
        || track_accent_color(track),
        |slot| TRACK_PALETTE[usize::from(slot) % TRACK_PALETTE.len()].0,
    )
}

/// A row of track-colour swatches; returns the palette index that was clicked.
pub(crate) fn color_swatches(ui: &mut egui::Ui, current: Option<u8>) -> Option<u8> {
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for (index, (color, name)) in TRACK_PALETTE.iter().enumerate() {
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
            let resp = resp.on_hover_text(*name);
            let chosen = usize::from(current.unwrap_or(u8::MAX)) == index;
            resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::RadioButton, true, chosen, *name)
            });
            let painter = ui.painter();
            painter.rect_filled(
                rect.shrink(if resp.hovered() { 0.0 } else { 1.5 }),
                4.0,
                *color,
            );
            if current == Some(index as u8) {
                painter.rect_stroke(
                    rect.expand(1.5),
                    5.0,
                    egui::Stroke::new(2.0, theme::palette::TEXT),
                    egui::StrokeKind::Outside,
                );
            }
            if resp.clicked() {
                picked = Some(index as u8);
            }
        }
    });
    picked
}

/// Mute button: toggles `track_id`; with Alt, unmutes every track.
pub(crate) fn click_mute(project: &mut Project, track_id: u64, alt: bool) -> Vec<Command> {
    let mut cmds = Vec::new();
    for t in &mut project.tracks {
        let muted = if alt {
            false
        } else if t.id == track_id {
            !t.muted
        } else {
            continue;
        };
        if t.muted != muted {
            t.muted = muted;
            cmds.push(Command::SetTrackMute {
                track_id: t.id,
                muted,
            });
        }
    }
    cmds
}

/// Solo button: toggles `track_id`; with Alt, solos only this track (or clears every
/// solo when it already was the only one).
pub(crate) fn click_solo(project: &mut Project, track_id: u64, alt: bool) -> Vec<Command> {
    // Return tracks are never soloed (the engine ignores it there).
    let only_this = project
        .tracks
        .iter()
        .filter(|t| !t.is_return())
        .all(|t| t.solo == (t.id == track_id));
    let mut cmds = Vec::new();
    for t in project.tracks.iter_mut().filter(|t| !t.is_return()) {
        let solo = if alt {
            t.id == track_id && !only_this
        } else if t.id == track_id {
            !t.solo
        } else {
            continue;
        };
        if t.solo != solo {
            t.solo = solo;
            cmds.push(Command::SetTrackSolo {
                track_id: t.id,
                solo,
            });
        }
    }
    cmds
}

/// Whether this frame's input could change the project (and so needs an undo snapshot).
///
/// Pure pointer movement can't edit anything unless a button is held for a drag that
/// hasn't been captured as an undo gesture yet.
fn frame_may_edit(ctx: &egui::Context, gesture_in_progress: bool) -> bool {
    ctx.input(|input| {
        let hover_only = input.events.iter().all(|event| {
            matches!(
                event,
                egui::Event::PointerMoved(_)
                    | egui::Event::MouseMoved(_)
                    | egui::Event::PointerGone
                    // Scrolling and zooming move the view, never the project.
                    | egui::Event::MouseWheel { .. }
                    | egui::Event::Zoom(_)
            )
        });
        !hover_only
            || input.pointer.any_released()
            || (input.pointer.any_down() && !gesture_in_progress)
    })
}

fn key_pressed_once(ui: &egui::Ui, target: egui::Key) -> bool {
    ui.input(|input| {
        input.events.iter().any(|event| {
            matches!(event,
        egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
            if *key == target && !modifiers.command && !modifiers.ctrl)
        })
    })
}

fn empty_project() -> Project {
    let mut project = blank_project();
    project.tracks[0].clips.clear();
    project.transport.loop_region.enabled = false;
    project
}

fn blank_project() -> Project {
    let mut p = Project::demo_4bar();
    p.name = "Untitled".to_owned();
    p.tracks.truncate(1);
    if let Some(t) = p.tracks.first_mut() {
        t.name = "Track 1".to_owned();
        t.clips.truncate(1);
        if let Some(c) = t.clips.first_mut() {
            c.name = "Clip 1".to_owned();
            c.notes.clear();
        }
    }
    p.transport.playing = false;
    p.transport.playhead_tick = 0;
    p.ensure_valid_next_id();
    p
}

/// Appends a track named after its position and returns its id with the engine command
/// that registers it.
pub(crate) fn append_track(project: &mut Project) -> (u64, Command) {
    let idx = project.tracks.len() + 1;
    let id = project.add_track(format!("Track {idx}")).unwrap();
    let t = project.track(id).expect("track was just added");
    let cmd = Command::UpsertTrack {
        frozen: false,
        track_id: t.id,
        patch: t.patch,
        volume: t.volume,
        pan: t.pan,
        muted: t.muted,
        solo: t.solo,
        filter: t.filter,
    };
    (id, cmd)
}

fn track_slider_undo(resp: &egui::Response, gesture_active: &mut bool, discrete_edited: &mut bool) {
    // Typing into a value box is one gesture, committed when it loses focus, not one undo
    // step per keystroke.
    if resp.drag_started()
        || resp.dragged()
        || resp.is_pointer_button_down_on()
        || (resp.has_focus() && resp.ctx.text_edit_focused())
    {
        *gesture_active = true;
    } else if resp.double_clicked() || resp.changed() {
        *discrete_edited = true;
    }
}

/// Applies one frame's continuous/discrete undo signals and returns whether dirty state may
/// have changed. A release frame that ends an active gesture must not also record a fallback
/// `discrete_edited` snapshot on top of `end_gesture`.
fn commit_frame_undo(
    history: &mut UndoHistory,
    gesture_in_progress: &mut bool,
    project: &Project,
    frame_before: Option<&Project>,
    frame_gesture_active: bool,
    frame_discrete_edited: bool,
) -> bool {
    let mut dirty_changed = false;
    let ended_gesture = *gesture_in_progress && !frame_gesture_active;
    if ended_gesture {
        dirty_changed |= history.end_gesture(project);
        *gesture_in_progress = false;
    }
    if frame_gesture_active {
        if let Some(before) = frame_before {
            history.begin_gesture(before);
        }
        *gesture_in_progress = true;
    } else if frame_discrete_edited && !ended_gesture {
        match frame_before {
            Some(before) if projects_differ_ignoring_runtime(before, project) => {
                history.record_snapshot(before);
                dirty_changed = true;
            }
            Some(_) => {}
            None => {
                debug_assert!(false, "an edit happened in a frame with no input");
                dirty_changed = true;
            }
        }
    }
    dirty_changed
}

pub(crate) fn projects_differ_ignoring_runtime(a: &Project, b: &Project) -> bool {
    // Destructured so a new persistent field fails to compile until it is listed here.
    let Project {
        name,
        format_version: _,
        transport,
        tempo_points,
        signature_points,
        tracks,
        next_id,
        master_volume,
        // Legacy switches: always migrated off on load, never edited.
        master_delay: _,
        master_reverb: _,
        master_effects,
        markers,
        master_mono,
        master_volume_automation,
        master_param_automation,
        midi_mappings,
        device_comparisons: _, // Session-only A/B scratch slots.
    } = a;
    let daw_core::TransportState {
        playing: _,
        bpm,
        loop_region,
        punch_region,
        time_signature,
        playhead_tick: _,
    } = transport;
    *name != b.name
        || *tracks != b.tracks
        || *next_id != b.next_id
        || *master_volume != b.master_volume
        || *master_effects != b.master_effects
        || *master_mono != b.master_mono
        || *master_volume_automation != b.master_volume_automation
        || *master_param_automation != b.master_param_automation
        || *midi_mappings != b.midi_mappings
        || *markers != b.markers
        || *bpm != b.transport.bpm
        || *tempo_points != b.tempo_points
        || *signature_points != b.signature_points
        || *loop_region != b.transport.loop_region
        || *punch_region != b.transport.punch_region
        || *time_signature != b.transport.time_signature
}

fn first_selected_clip(project: &Project, track_id: Option<u64>) -> Option<SelectedClip> {
    let tid = track_id?;
    let track = project.track(tid).filter(|t| !t.is_frozen())?;
    track
        .clips
        .first()
        .map(|c| SelectedClip::Midi(c.id))
        .or_else(|| track.audio_clips.first().map(|c| SelectedClip::Audio(c.id)))
}

fn project_total_bars(project: &Project) -> u32 {
    let meter = project.signature_map();
    let max_midi_end = project
        .tracks
        .iter()
        .flat_map(|t| t.clips.iter())
        .map(|c| c.start_tick.saturating_add(c.length_ticks))
        .max()
        .unwrap_or(0);
    let max_audio_end = project
        .tracks
        .iter()
        .flat_map(|t| t.playback_audio_clips())
        .map(|c| c.start_tick.saturating_add(c.length_ticks))
        .max()
        .unwrap_or(0);
    let max_tick = max_midi_end
        .max(max_audio_end)
        .max(project.transport.loop_region.end_tick)
        .max(
            project
                .signature_points
                .last()
                .map_or(0, |point| point.tick.saturating_add(1)),
        )
        .max(project.tempo_points.last().map_or(0, |point| point.tick));
    meter.position(max_tick.saturating_sub(1)).bar.max(4)
}

/// First-run tips, shown one at a time above the editors.
const TIPS: &[(&str, Option<CommandId>)] = &[
    (
        "Double-click an empty lane to add a MIDI clip, or drop audio files onto a track.",
        None,
    ),
    (
        "Press {} to play or stop. Shift+drag on either ruler draws a loop.",
        Some(CommandId::Play),
    ),
    (
        "Double-click a clip's name strip, or press {}, to rename it.",
        Some(CommandId::Rename),
    ),
    (
        "Alt-click S to solo just one track. Alt-click M unmutes everything.",
        None,
    ),
    (
        "Right-click a track for color, duplicate, and move. Drag a header to reorder.",
        None,
    ),
    (
        "Type into any value: 8 ms, 2.5 kHz, -6 dB, or L30 all work.",
        None,
    ),
    (
        "Turn on Computer Keys to play notes with A W S E D… and use the octave controls to change range.",
        None,
    ),
    (
        "Click the position readout to switch between bars and minutes:seconds.",
        None,
    ),
    (
        "Press {} to search every command by name.",
        Some(CommandId::FindCommand),
    ),
];

/// Draggable divider between the arrangement and the clip editor. Returns `Some(Some(h))`
/// after a drag and `Some(None)` after a double-click (back to fit-to-tracks).
fn arrange_divider(ui: &mut egui::Ui, current: f32, min: f32, max: f32) -> Option<Option<f32>> {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 9.0),
        egui::Sense::click_and_drag(),
    );
    let response = response.on_hover_text("Drag to resize · double-click to fit the tracks");
    let active = response.hovered() || response.dragged();
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let color = if active {
        theme::role::ACCENT
    } else {
        theme::palette::BORDER
    };
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        egui::Stroke::new(if active { 2.0 } else { 1.0 }, color),
    );
    let grip = egui::Rect::from_center_size(rect.center(), egui::vec2(28.0, 3.0));
    ui.painter().rect_filled(
        grip,
        1.5,
        if active {
            theme::role::ACCENT
        } else {
            theme::palette::BORDER_STRONG
        },
    );
    if response.double_clicked() {
        Some(None)
    } else if response.dragged() {
        Some(Some((current + response.drag_delta().y).clamp(min, max)))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_click_solo_isolates_and_alt_click_mute_clears() {
        let mut project = empty_project();
        let a = project.tracks[0].id;
        let b = project.add_track("B").unwrap();
        let c = project.add_track("C").unwrap();
        let solos = |p: &Project| p.tracks.iter().map(|t| t.solo).collect::<Vec<_>>();
        click_solo(&mut project, a, false);
        click_solo(&mut project, c, false);
        assert_eq!(solos(&project), vec![true, false, true]);
        // Alt: only B is soloed, one command per changed track.
        assert_eq!(click_solo(&mut project, b, true).len(), 3);
        assert_eq!(solos(&project), vec![false, true, false]);
        // Alt again on the only soloed track clears solo.
        click_solo(&mut project, b, true);
        assert_eq!(solos(&project), vec![false, false, false]);

        click_mute(&mut project, a, false);
        click_mute(&mut project, b, false);
        assert!(project.tracks[0].muted && project.tracks[1].muted);
        let cmds = click_mute(&mut project, c, true);
        assert_eq!(cmds.len(), 2);
        assert!(project.tracks.iter().all(|t| !t.muted));
    }

    #[test]
    fn master_selection_survives_selection_sync_only_in_devices_tab() {
        // "Open Master in Device Chain" selects the virtual master bus;
        // the periodic selection sync must not immediately reset it to
        // the first track while the Devices tab is showing it, and must
        // fall back to a real track once the tab is left.
        let mut app = DawApp::new();
        let first = app.project.tracks[0].id;
        app.bottom_tab = BottomTab::Devices;
        app.selected_track_id = Some(daw_core::MASTER_BUS_ID);
        app.sync_selection_bounds();
        assert_eq!(
            app.selected_track_id,
            Some(daw_core::MASTER_BUS_ID),
            "master selection persists across syncs in the Devices tab"
        );
        app.bottom_tab = BottomTab::PianoRoll;
        app.sync_selection_bounds();
        assert_eq!(
            app.selected_track_id,
            Some(first),
            "leaving the Devices tab falls back to the first track"
        );
    }

    #[test]
    fn hover_only_frames_skip_the_undo_snapshot() {
        let ctx = egui::Context::default();
        let run = |events: Vec<egui::Event>, gesture: bool| {
            let mut may_edit = false;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| may_edit = frame_may_edit(ui.ctx(), gesture),
            );
            output.textures_delta.clear();
            may_edit
        };
        let pos = egui::pos2(10.0, 10.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(!run(vec![], false), "idle repaint (e.g. playback)");
        assert!(!run(vec![egui::Event::PointerMoved(pos)], false), "hover");
        assert!(
            !run(
                vec![egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, 1.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                }],
                false
            ),
            "scroll"
        );
        assert!(run(vec![button(true)], false), "press");
        // Held but not yet a gesture: a drag may start this frame.
        assert!(run(
            vec![egui::Event::PointerMoved(egui::pos2(20.0, 10.0))],
            false
        ));
        // Held inside an existing gesture: the gesture already has its snapshot.
        assert!(!run(
            vec![egui::Event::PointerMoved(egui::pos2(30.0, 10.0))],
            true
        ));
        assert!(run(vec![button(false)], true), "release ends the gesture");
        assert!(
            run(vec![egui::Event::Text("a".to_owned())], false),
            "typing"
        );
    }

    #[test]
    fn midi_mapping_edits_count_as_project_changes() {
        let a = Project::demo_4bar();
        let mut b = a.clone();
        assert!(!projects_differ_ignoring_runtime(&a, &b));
        b.midi_mappings.push(daw_core::MidiMapping {
            source: daw_core::MidiControlSource {
                channel: 0,
                kind: daw_core::MidiLearnSourceKind::Cc(7),
            },
            target: daw_core::MidiLearnTarget::MasterVolume,
            min: 0.0,
            max: 1.0,
            invert: false,
        });
        assert!(
            projects_differ_ignoring_runtime(&a, &b),
            "a learned MIDI mapping is project state, not runtime state"
        );
    }

    #[test]
    fn end_gesture_with_release_frame_edit_records_single_undo_step() {
        let mut history = UndoHistory::default();
        let mut project = Project::demo_4bar();
        let mut gesture_in_progress = false;

        // Drag start/move frames hold gesture active.
        let start = project.clone();
        project.tracks[0].volume = 0.5;
        commit_frame_undo(
            &mut history,
            &mut gesture_in_progress,
            &project,
            Some(&start),
            true,
            false,
        );
        assert!(gesture_in_progress);
        assert_eq!(history.undo_len(), 0);

        // Release frame mutates final value AND emits discrete_edited=true fallback.
        let before_release = project.clone();
        project.tracks[0].volume = 0.25;
        let dirty = commit_frame_undo(
            &mut history,
            &mut gesture_in_progress,
            &project,
            Some(&before_release),
            false,
            true,
        );
        assert!(dirty);
        assert!(!gesture_in_progress);
        assert_eq!(history.undo_len(), 1);
        let undone = history.undo(&project).unwrap();
        assert_eq!(undone.tracks[0].volume, 0.8);
    }
}
