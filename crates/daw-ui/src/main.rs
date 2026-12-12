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
mod device_chain;
mod edit;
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
mod project_files;
mod recording;
mod recording_journal;
mod sample_browser;
mod spectrum;
mod status_bar;
mod tempo_lane;
mod theme;
mod timeline;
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

/// Single exclusive editor focus so `Delete`/`Backspace` never deletes in two panes at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorFocus {
    Timeline,
    Mixer,
    #[default]
    PianoRoll,
}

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
            let mut app = DawApp::new();
            if let Some(capture) = capture {
                app.apply_capture_scenario(capture.scenario);
                app.capture = Some(capture);
            } else {
                app.files.recovery = Recovery::discover();
                app.recover_journaled_takes();
                app.restore_layout(&cc.egui_ctx);
                app.refresh_track_templates();
            }
            Ok(Box::new(app))
        }),
    )
}

struct DawApp {
    project: Project,
    audio_cache: AudioBufferCache,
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
    /// Keyboard Shortcuts window (F1).
    project_title_draft: Option<String>,
    show_shortcuts: bool,
    /// An egui popup/context menu was open at the end of last frame. The
    /// keyboard handler runs before editors draw, so it cannot ask egui
    /// directly; Escape ownership uses this tracked state.
    popup_open_last_frame: bool,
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
    engine_track_ids: Vec<u64>,
    /// `Some(reason)` while the project exceeds the playback budgets:
    /// editing and saving work, but nothing is prepared for the engine
    /// and playback requests are refused (safe mode).
    playback_over_budget: Option<String>,

    selected_track_id: Option<u64>,
    selected_clip: Option<SelectedClip>,
    editor_focus: EditorFocus,
    bottom_tab: BottomTab,

    audio_host: Option<AudioHost>,
    channels: Option<ActiveEngine>,
    available_hosts: Vec<AudioHostInfo>,
    selected_host_id: Option<HostId>,
    available_devices: Vec<OutputDeviceInfo>,
    selected_device: Option<String>,
    audio_error: Option<String>,
    /// Stream-error counter value last surfaced to the user (live
    /// disconnect polling in `logic` warns when it increments).
    audio_stream_errors_seen: u64,
    /// Why the opened backend differs from the requested one, when it fell back.
    audio_backend_note: Option<String>,
    /// Requested output sample rate / buffer size (persisted in app settings).
    output_sample_rate: Option<u32>,
    output_buffer_size: Option<u32>,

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
    fn new() -> Self {
        let mut project = empty_project();
        project.ensure_valid_next_id();
        let selected_track_id = project.tracks.first().map(|t| t.id);
        let selected_clip = first_selected_clip(&project, selected_track_id);
        // An empty project (no clip to edit) starts in Arrangement focus so
        // transport/timeline shortcuts own the keys; Piano Roll focus is
        // taken when a clip is created/opened.
        let has_selected_clip = selected_clip.is_some();
        let engine_track_ids = project.tracks.iter().map(|t| t.id).collect();

        let available_hosts = list_available_hosts();
        let default_host_id = available_hosts.iter().find(|h| h.is_default).map(|h| h.id);
        let available_devices = list_output_devices(default_host_id).unwrap_or_default();
        let available_midi_ports = list_midi_input_ports().unwrap_or_default();

        let settings = app_settings::AppSettings::load();
        let mut app = Self {
            saved_project: Some(project.clone()),
            project,
            audio_cache: AudioBufferCache::default(),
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
            show_shortcuts: false,
            popup_open_last_frame: false,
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
            engine_track_ids,
            playback_over_budget: None,
            selected_track_id,
            selected_clip,
            editor_focus: if has_selected_clip {
                EditorFocus::PianoRoll
            } else {
                EditorFocus::Timeline
            },
            bottom_tab: BottomTab::PianoRoll,
            audio_host: None,
            channels: None,
            available_hosts,
            selected_host_id: default_host_id,
            available_devices,
            selected_device: None,
            audio_error: None,
            audio_stream_errors_seen: 0,
            audio_backend_note: None,
            output_sample_rate: settings.output_sample_rate,
            output_buffer_size: settings.output_buffer_size,
            midi: {
                let mut midi = MidiInput::new(available_midi_ports);
                midi.enabled_ports = settings.midi_input_ports.clone();
                midi
            },
            midi_output: None,
            available_midi_output_ports: daw_engine::list_midi_output_ports().unwrap_or_default(),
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
        };

        app.start_audio_device(default_host_id, None);
        app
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
            Scenario::Spectrum => {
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
                    if let Some(track) = self.project.track_mut(ret) {
                        track.clap_effects = vec![daw_core::ClapPluginConfig {
                            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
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
            output_sample_rate: self.output_sample_rate,
            output_buffer_size: self.output_buffer_size,
            record_offset_ms: self.recording.offset_ms,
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
            self.editor_focus = EditorFocus::Mixer;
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

    fn start_audio_device(&mut self, host_id: Option<HostId>, device_name: Option<&str>) {
        // Snapshot plug-in state before any teardown: if a plug-in
        // refuses to save, abort the switch with the working device
        // (and its instances) still intact instead of tearing them
        // down and losing their state.
        let failures = self.snapshot_all_clap_states_into_project();
        if let Some(first) = failures.first() {
            self.set_status(
                format!(
                    "Couldn't save plug-in state for {}: {} — audio device \
                     switch cancelled; fix or reload the plug-in, then retry",
                    first.plugin_id, first.error
                ),
                true,
                self.last_ui_time,
            );
            return;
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
            sample_rate: self.output_sample_rate,
            buffer_size: self.output_buffer_size,
        };
        match AudioHost::start_with_options(host_id, device_name, requested_options, &self.project)
        {
            Ok(connected) => {
                self.finish_audio_device_start(connected, host_id, was_playing, position)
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
                                self.set_status(
                                    format!(
                                        "Could not switch audio device ({err}); \
                                         restored the previous device {prev_name}"
                                    ),
                                    true,
                                    self.last_ui_time,
                                );
                            }
                            Err(fallback_err) => {
                                self.audio_error = Some(format!(
                                    "{err} (restoring the previous device also failed: \
                                     {fallback_err})"
                                ));
                                self.set_status(
                                    format!(
                                        "Audio device failed to start ({err}) and the \
                                         previous device could not be restored \
                                         ({fallback_err}); open Audio Settings to \
                                         pick a working device"
                                    ),
                                    true,
                                    self.last_ui_time,
                                );
                            }
                        }
                    }
                    None => {
                        self.audio_error = Some(err.to_string());
                        self.set_status(
                            format!("Audio device failed to start: {err}"),
                            true,
                            self.last_ui_time,
                        );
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
        self.selected_device = Some(host.device_name.clone());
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
        // Inputs belong to the backend that actually opened: refresh the list
        // for it and drop a remembered device it does not offer.
        self.recording.available_inputs =
            list_input_devices(Some(host.host_id)).unwrap_or_default();
        self.recording.inputs_listed = true;
        if let Some(want) = self.recording.input_device.clone()
            && !self.recording.available_inputs.is_empty()
            && !self
                .recording
                .available_inputs
                .iter()
                .any(|device| device.name == want)
        {
            self.recording.input_device = None;
            self.recording.input_failure = None;
            self.set_status(
                format!(
                    "Input “{want}” isn't offered by {}; using the system default",
                    host.host_id.name()
                ),
                false,
                self.last_ui_time,
            );
        }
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
        self.audio_host = Some(host);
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
        self.snapshot_all_clap_states_into_project();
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
        self.snapshot_all_clap_states_into_project();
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
        self.send_command(Command::SetTimeSignature(
            self.project.transport.time_signature,
        ));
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
        if ui.button("Clear Recent Projects").clicked() {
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
        let tip = TIPS[self.tip_index % TIPS.len()];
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
                                    .tooltip("Hide tips (Help ▸ Show Tips brings them back)"),
                            )
                            .clicked()
                        {
                            self.tips_dismissed = true;
                            self.save_settings();
                        }
                        if ui
                            .add(
                                theme::Button::new("All shortcuts (F1)")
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

    /// Every shortcut, grouped by where it applies (Help ▸ Keyboard Shortcuts, F1).
    fn draw_shortcuts_window(&mut self, ctx: &egui::Context) {
        if !self.show_shortcuts {
            return;
        }
        crate::modal_focus::claim_modal_keyboard(ctx);
        let key = |k| clipboard::shortcut_text(ctx, k);
        let combo = |mods, k| ctx.format_shortcut(&egui::KeyboardShortcut::new(mods, k));
        let groups: [(&str, Vec<(String, &str)>); 5] = [
            (
                "General",
                vec![
                    ("Space".into(), "Play / stop"),
                    (key(egui::Key::Z), "Undo"),
                    (
                        combo(
                            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                            egui::Key::Z,
                        ),
                        "Redo",
                    ),
                    (key(egui::Key::Y), "Redo"),
                    (key(egui::Key::S), "Save"),
                    ("Esc".into(), "Release all notes"),
                    (
                        ctx.format_shortcut(&egui::gui_zoom::kb_shortcuts::ZOOM_IN_SECONDARY),
                        "Interface bigger",
                    ),
                    (
                        ctx.format_shortcut(&egui::gui_zoom::kb_shortcuts::ZOOM_OUT),
                        "Interface smaller",
                    ),
                    ("F1".into(), "This list"),
                    ("F2".into(), "Workspace: Arrange (outside Timeline)"),
                    ("F3".into(), "Workspace: Edit"),
                    ("F4".into(), "Workspace: Mix"),
                    ("F5".into(), "Workspace: Focus"),
                    (key(egui::Key::M), "Toggle MIDI Learn mode"),
                ],
            ),
            (
                "Arrangement",
                vec![
                    (key(egui::Key::T), "Add track"),
                    (duplicate_track_shortcut(ctx), "Duplicate track"),
                    ("F2".into(), "Rename clip or track (Timeline focus)"),
                    (key(egui::Key::D), "Duplicate clips"),
                    (key(egui::Key::L), "Loop the selection"),
                    (key(egui::Key::E), "Split at the playhead"),
                    (key(egui::Key::J), "Join selected MIDI clips"),
                    ("← / →".into(), "Previous / next clip"),
                    ("↑ / ↓".into(), "Previous / next track"),
                    ("Alt+← / →".into(), "Nudge clips"),
                    ("M".into(), "Add marker at playhead"),
                    (
                        format!(
                            "{} / {}",
                            key(egui::Key::ArrowLeft),
                            key(egui::Key::ArrowRight)
                        ),
                        "Previous / next marker",
                    ),
                    ("Enter".into(), "Open the clip editor"),
                ],
            ),
            (
                "Editing (both editors)",
                vec![
                    (key(egui::Key::A), "Select all"),
                    (key(egui::Key::C), "Copy"),
                    (key(egui::Key::X), "Cut"),
                    (key(egui::Key::V), "Paste at the playhead"),
                    ("Delete".into(), "Delete the selection"),
                    ("Q".into(), "Quantize notes"),
                    ("1 / 2 / 3".into(), "Edit / Draw / Erase tool (piano roll)"),
                ],
            ),
            (
                "Mouse",
                vec![
                    ("Double-click lane".into(), "New MIDI clip"),
                    ("Shift+drag ruler".into(), "Draw a loop"),
                    ("Alt+drag grid".into(), "Draw a note with its length"),
                    ("Shift+drag velocity".into(), "Draw a velocity ramp"),
                    ("Alt+drag automation".into(), "Bend an automation segment"),
                    ("Alt-click S".into(), "Solo only this track"),
                    ("Alt-click M".into(), "Unmute every track"),
                    ("Double-click fader".into(), "Reset to 0 dB / center"),
                    ("Ctrl+wheel".into(), "Zoom time"),
                    ("Ctrl+Shift+wheel".into(), "Zoom pitch (piano roll)"),
                ],
            ),
            (
                "Computer keyboard",
                vec![
                    ("A W S E D…".into(), "Play notes (Computer Keys on)"),
                    ("Z / X".into(), "Octave down / up"),
                ],
            ),
        ];
        let mut open = true;
        // Fixed-width window (clamped to the screen) with capped grid columns
        // and wrapping labels: the long zoom shortcut used to overflow the
        // 1/3-width General column and collide with the Arrangement column,
        // and the Computer-keyboard group could clip off the bottom.
        let window_width = (ctx.content_rect().width() - 48.0).clamp(360.0, 920.0);
        let window_height = (ctx.content_rect().height() - 80.0).max(300.0);
        egui::Window::new("Keyboard Shortcuts")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(window_width)
            .max_width(window_width)
            .max_height(window_height)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height((window_height - 60.0).max(180.0))
                    .show(ui, |ui| {
                        ui.columns(3, |cols| {
                            for (index, (title, rows)) in groups.iter().enumerate() {
                                let ui = &mut cols[[0, 1, 1, 2, 2][index]];
                                ui.label(theme::heading(*title));
                                egui::Grid::new(("shortcuts", index))
                                    .num_columns(2)
                                    .spacing(egui::vec2(12.0, 5.0))
                                    .min_col_width(60.0)
                                    .max_col_width(135.0)
                                    .show(ui, |ui| {
                                        for (keys, action) in rows {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(keys)
                                                        .monospace()
                                                        .size(12.0)
                                                        .color(theme::palette::TEXT),
                                                )
                                                .wrap(),
                                            );
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(*action)
                                                        .size(12.0)
                                                        .color(theme::palette::TEXT_MUTED),
                                                )
                                                .wrap(),
                                            );
                                            ui.end_row();
                                        }
                                    });
                                ui.add_space(10.0);
                            }
                        });
                    });
            });
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_shortcuts = false;
        }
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
        self.finish_recording(ui_time, true) && self.commit_edit(&before, edit::Sync::NONE)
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
                    "Audio output stopped ({errors} stream error(s), latest: \
                     {detail}); open Audio Settings to reconnect the device"
                ),
                true,
                ui_time,
            );
        }
    }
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
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.clap.instances.values().any(|p| p.editor_open()) {
            // Floating plug-in editors may request main-thread callbacks.
            ctx.request_repaint_after(Duration::from_millis(100));
        } else {
            // Truly idle: input events wake egui immediately anyway; this
            // only bounds how stale polled state (jobs, devices) can get.
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ui_time = ctx.input(|i| i.time);
        let compact =
            ctx.input(|i| i.content_rect().width() < 1000.0 || i.content_rect().height() < 620.0);
        ctx.data_mut(|data| {
            data.insert_temp(
                dialog_keyboard_id(),
                self.files.blocks_editor_keys()
                    || self.show_audio_settings
                    || self.audio_to_midi.open
                    || (compact && self.show_compact_inspector),
            )
        });
        self.sync_selection_bounds();
        // The tab can change in the command palette or the menu bar before the editors draw.
        let previous_tab = self.bottom_tab;
        self.draw_command_palette(&ctx, ui_time);
        self.handle_keyboard_input(&ctx, ui_time);
        let content_height = ctx.input(|i| i.content_rect().height());
        self.handle_workspace_hotkeys(&ctx, content_height, ui_time);

        // Undo needs the pre-edit project, but cloning it every frame is costly for big
        // sessions. Edits only come from input, so skip the copy on hover-only frames
        // (idle, playback) and while an already-started drag is just moving.
        let may_edit = frame_may_edit(&ctx, self.gesture_in_progress)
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
        let mut frame_gesture_active = false;
        let mut frame_discrete_edited = false;

        let total_display_bars = project_total_bars(&self.project);

        // 1. Top Panel: MenuBar, Audio/MIDI Device Selector, Undo/Redo, and TransportBar.
        egui::Panel::top("transport_panel")
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    let shortcut = |ctx: &egui::Context, key| {
                        ctx.format_shortcut(&egui::KeyboardShortcut::new(
                            egui::Modifiers::COMMAND,
                            key,
                        ))
                    };
                    let shift_shortcut = |ctx: &egui::Context, key| {
                        ctx.format_shortcut(&egui::KeyboardShortcut::new(
                            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                            key,
                        ))
                    };
                    let item = |ui: &mut egui::Ui, label: &str, keys: Option<String>| {
                        let button = egui::Button::new(label);
                        let button = match keys {
                            Some(keys) => button.shortcut_text(keys),
                            None => button,
                        };
                        ui.add(button).clicked()
                    };
                    ui.menu_button("File", |ui| {
                        ui.set_min_width(220.0);
                        let ctx = ui.ctx().clone();
                        if item(ui, "New Project", None) {
                            ui.close();
                            self.request_project_action(ProjectAction::New, ui_time);
                            self.rebase_frame_undo();
                        }
                        if item(ui, "Open Project…", None) {
                            ui.close();
                            self.files.picker = Some(FilePicker::OpenProject);
                        }
                        let recent = ui.add_enabled_ui(!self.recent_projects.is_empty(), |ui| {
                            ui.menu_button("Open Recent", |ui| self.recent_projects_menu(ui))
                                .inner
                                .flatten()
                        });
                        match recent.inner {
                            Some(RecentChoice::Open(path)) => {
                                ui.close();
                                self.request_project_action(ProjectAction::Open(path), ui_time);
                                self.rebase_frame_undo();
                            }
                            Some(RecentChoice::Clear) => {
                                ui.close();
                                self.recent_projects.clear();
                            }
                            None => {}
                        }
                        if item(ui, "Open Demo", None) {
                            ui.close();
                            self.request_project_action(ProjectAction::Demo, ui_time);
                            self.rebase_frame_undo();
                        }
                        ui.separator();
                        if item(ui, "Save", Some(shortcut(&ctx, egui::Key::S))) {
                            ui.close();
                            self.save_project_or_pick(false, ui_time);
                        }
                        if item(ui, "Save As…", None) {
                            ui.close();
                            self.files.picker = Some(FilePicker::SaveProject {
                                before_action: false,
                            });
                        }
                        if item(ui, "Collect All Media & Save…", None) {
                            ui.close();
                            self.collect_all_media(ui_time);
                        }
                        ui.separator();
                        if item(ui, "Import MIDI…", None) {
                            ui.close();
                            self.files.picker = Some(FilePicker::ImportMidi);
                        }
                        if item(ui, "Import Audio…", None) {
                            ui.close();
                            self.files.picker = Some(FilePicker::ImportAudio);
                        }
                        if item(ui, "Import Audio / YouTube to MIDI…", None) {
                            ui.close();
                            self.audio_to_midi.open = true;
                        }
                        if item(ui, "Export MIDI…", None) {
                            ui.close();
                            self.files.picker = Some(FilePicker::ExportMidi);
                        }
                        if item(ui, "Export Audio…", None) {
                            ui.close();
                            self.files.export.open = true;
                        }
                        ui.separator();
                        if item(ui, "Missing Media…", None) {
                            ui.close();
                            self.files.show_missing_media = true;
                        }
                    });
                    ui.menu_button("Edit", |ui| {
                        let palette_keys = shortcut(ui.ctx(), egui::Key::K);
                        if item(ui, "Find a Command…", Some(palette_keys)) {
                            ui.close();
                            self.palette.open();
                        }
                        ui.set_min_width(220.0);
                        let ctx = ui.ctx().clone();
                        if ui
                            .add_enabled(
                                self.history.can_undo(),
                                egui::Button::new("Undo")
                                    .shortcut_text(shortcut(&ctx, egui::Key::Z)),
                            )
                            .clicked()
                        {
                            ui.close();
                            self.perform_undo(ui_time);
                            self.rebase_frame_undo();
                        }
                        if ui
                            .add_enabled(
                                self.history.can_redo(),
                                egui::Button::new("Redo")
                                    .shortcut_text(shift_shortcut(&ctx, egui::Key::Z)),
                            )
                            .clicked()
                        {
                            ui.close();
                            self.perform_redo(ui_time);
                            self.rebase_frame_undo();
                        }
                        let history_jump = ui
                            .menu_button("History", |ui| self.history_menu(ui))
                            .inner
                            .flatten();
                        if let Some(steps) = history_jump {
                            ui.close();
                            self.jump_history(steps, ui_time);
                            self.rebase_frame_undo();
                        }
                        ui.separator();
                        if item(ui, "Release All Notes", Some("Esc".to_owned())) {
                            ui.close();
                            self.panic_all_notes();
                        }
                    });
                    ui.menu_button("View", |ui| {
                        ui.set_min_width(240.0);
                        let ctx = ui.ctx().clone();
                        let zoom = ctx.zoom_factor();
                        ui.label(
                            egui::RichText::new(format!("Interface size: {:.0}%", zoom * 100.0))
                                .size(11.0)
                                .color(theme::palette::TEXT_FAINT),
                        );
                        if item(
                            ui,
                            "Zoom In",
                            Some(
                                ctx.format_shortcut(
                                    &egui::gui_zoom::kb_shortcuts::ZOOM_IN_SECONDARY,
                                ),
                            ),
                        ) {
                            egui::gui_zoom::zoom_in(&ctx);
                        }
                        if item(
                            ui,
                            "Zoom Out",
                            Some(ctx.format_shortcut(&egui::gui_zoom::kb_shortcuts::ZOOM_OUT)),
                        ) {
                            egui::gui_zoom::zoom_out(&ctx);
                        }
                        if ui
                            .add_enabled(
                                (zoom - 1.0).abs() > 0.001,
                                egui::Button::new("Actual Size").shortcut_text(
                                    ctx.format_shortcut(&egui::gui_zoom::kb_shortcuts::ZOOM_RESET),
                                ),
                            )
                            .clicked()
                        {
                            ctx.set_zoom_factor(1.0);
                        }
                        ui.separator();
                        ui.checkbox(&mut self.show_synth_panel, "Track Inspector");
                        ui.checkbox(&mut self.transport.show_overview, "Song overview");
                        ui.checkbox(&mut self.show_keyboard_panel, "Keyboard Panel");
                        let mut tips = !self.tips_dismissed;
                        if ui.checkbox(&mut tips, "Tips Strip").changed() {
                            self.tips_dismissed = !tips;
                            self.save_settings();
                        }
                    });
                    ui.menu_button("Help", |ui| {
                        ui.set_min_width(220.0);
                        if item(ui, "Keyboard Shortcuts", Some("F1".to_owned())) {
                            ui.close();
                            self.show_shortcuts = true;
                        }
                        let palette_keys = shortcut(ui.ctx(), egui::Key::K);
                        if item(ui, "Find a Command…", Some(palette_keys)) {
                            ui.close();
                            self.palette.open();
                        }
                        if self.tips_dismissed && item(ui, "Show Tips", None) {
                            ui.close();
                            self.tips_dismissed = false;
                            self.save_settings();
                        }
                    });
                    if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F1)) {
                        self.show_shortcuts = !self.show_shortcuts;
                    }

                    ui.add_space(8.0);
                    theme::divider_v(ui, 16.0);
                    ui.add_space(4.0);

                    // Quick undo/redo with live step names, matching the editor shortcuts.
                    let undo_tip = self
                        .history
                        .undo_labels(&self.project)
                        .last()
                        .map(|label| format!("Undo: {label} ({})", shortcut(&ctx, egui::Key::Z)))
                        .unwrap_or_else(|| {
                            format!("Nothing to undo ({})", shortcut(&ctx, egui::Key::Z))
                        });
                    if ui
                        .add_enabled(
                            self.history.can_undo(),
                            theme::Button::icon(theme::Icon::Undo)
                                .kind(theme::Kind::Ghost)
                                .tooltip(undo_tip),
                        )
                        .clicked()
                    {
                        self.perform_undo(ui_time);
                        self.rebase_frame_undo();
                    }
                    let redo_tip = self
                        .history
                        .redo_labels(&self.project)
                        .first()
                        .map(|label| {
                            format!("Redo: {label} ({})", shift_shortcut(&ctx, egui::Key::Z))
                        })
                        .unwrap_or_else(|| {
                            format!("Nothing to redo ({})", shift_shortcut(&ctx, egui::Key::Z))
                        });
                    if ui
                        .add_enabled(
                            self.history.can_redo(),
                            theme::Button::icon(theme::Icon::Redo)
                                .kind(theme::Kind::Ghost)
                                .tooltip(redo_tip),
                        )
                        .clicked()
                    {
                        self.perform_redo(ui_time);
                        self.rebase_frame_undo();
                    }

                    ui.add_space(6.0);

                    if let Some(draft) = &mut self.project_title_draft {
                        let edit = ui.add(
                            egui::TextEdit::singleline(draft)
                                .desired_width(140.0)
                                .font(theme::typography::body_medium()),
                        );
                        if !edit.has_focus() && !edit.lost_focus() {
                            edit.request_focus();
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            self.project_title_draft = None;
                        } else if edit.lost_focus() || ui.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            let name = draft.trim();
                            if !name.is_empty() && self.project.name != name {
                                self.project.name = name.to_owned();
                                frame_discrete_edited = true;
                            }
                            self.project_title_draft = None;
                        }
                    } else {
                        let max_chars = if compact { 14 } else { 24 };
                        let title: String = if self.project.name.chars().count() > max_chars {
                            let short: String =
                                self.project.name.chars().take(max_chars - 2).collect();
                            format!("{short}…")
                        } else {
                            self.project.name.clone()
                        };
                        let save_state = if self.is_dirty {
                            "Unsaved changes"
                        } else if self.current_project_path.is_some() {
                            "All changes saved"
                        } else {
                            "Not saved yet"
                        };
                        if ui
                            .add(
                                theme::Button::new(title)
                                    .kind(theme::Kind::Ghost)
                                    .pill()
                                    .tooltip(format!(
                                        "{} · {save_state} · click to rename",
                                        self.project.name
                                    )),
                            )
                            .clicked()
                        {
                            self.project_title_draft = Some(self.project.name.clone());
                        }
                    }
                    if self.is_dirty {
                        let save_key = shortcut(&ctx, egui::Key::S);
                        let (dot_rect, dot) =
                            ui.allocate_exact_size(egui::vec2(10.0, 20.0), egui::Sense::click());
                        dot.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, "Unsaved changes")
                        });
                        let radius = if dot.hovered() { 4.0 } else { 3.0 };
                        ui.painter()
                            .circle_filled(dot_rect.center(), radius, theme::role::SOLO);
                        if dot
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(format!("Unsaved changes — click to save ({save_key})"))
                            .clicked()
                        {
                            self.save_project_or_pick(false, ui_time);
                        }
                    }

                    // Center: command/search bar. Collapses to a compact icon at narrow widths.
                    let narrow = ui.max_rect().width() < 1180.0;
                    let right_reserve = if compact {
                        280.0
                    } else if narrow {
                        336.0
                    } else {
                        360.0
                    };
                    let search_avail =
                        (ui.max_rect().right() - ui.cursor().left() - right_reserve - 16.0)
                            .max(0.0);
                    let search_w = if search_avail >= 180.0 {
                        search_avail.min(220.0)
                    } else {
                        24.0
                    };
                    let center_gap = ((search_avail - search_w) * 0.5).max(6.0);
                    ui.add_space(center_gap);
                    if theme::search_trigger(
                        ui,
                        "Search commands…",
                        &shortcut(&ctx, egui::Key::K),
                        search_w,
                    )
                    .on_hover_text("Search commands, tracks, and plug-ins (Ctrl+K)")
                    .clicked()
                    {
                        self.palette.open();
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        use theme::{Button, Icon, Kind, OnStyle, role};
                        let online = self.audio_host.is_some();
                        let audio_label = match (online, narrow) {
                            (true, false) => "Audio & MIDI",
                            (true, true) => "Audio",
                            (false, false) => "Audio Offline",
                            (false, true) => "Offline",
                        };
                        if ui
                            .add(
                                Button::new(audio_label)
                                    .pill()
                                    .leading_dot(if online { role::ONLINE } else { role::DANGER })
                                    .toggled(self.show_audio_settings, role::ACCENT, OnStyle::Tint)
                                    .tooltip("Audio output and MIDI input settings"),
                            )
                            .clicked()
                        {
                            self.show_audio_settings = !self.show_audio_settings;
                        }
                        if ui
                            .add(
                                Button::new("MIDI")
                                    .pill()
                                    .toggled(self.midi_learn_mode, role::AUTO_PARAM, OnStyle::Tint)
                                    .tooltip("MIDI Learn: arm a control in Audio & MIDI, then move a hardware knob"),
                            )
                            .clicked()
                        {
                            self.midi_learn_mode = !self.midi_learn_mode;
                            if !self.midi_learn_mode {
                                self.midi_learn_target = None;
                            }
                        }
                        if ui
                            .add(
                                Button::new("Export")
                                    .pill()
                                    .tooltip("Render the song to an audio file"),
                            )
                            .clicked()
                        {
                            self.files.export.open = !self.files.export.open;
                        }
                        ui.add_space(2.0);
                        theme::divider_v(ui, 16.0);
                        ui.add_space(2.0);
                        if ui
                            .add(
                                Button::icon(Icon::Piano)
                                    .kind(Kind::Ghost)
                                    .toggled(self.show_keyboard_panel, role::ACCENT, OnStyle::Tint)
                                    .accessible_label("Keyboard Panel")
                                    .tooltip("Show or hide the on-screen keyboard"),
                            )
                            .clicked()
                        {
                            self.show_keyboard_panel = !self.show_keyboard_panel;
                        }
                        if ui
                            .add(
                                Button::icon(Icon::Music)
                                    .kind(Kind::Ghost)
                                    .toggled(self.samples.open, role::ACCENT, OnStyle::Tint)
                                    .accessible_label("Sample Browser")
                                    .tooltip("Show or hide the sample browser (audition, insert, drag to timeline)"),
                            )
                            .clicked()
                        {
                            let open = !self.samples.open;
                            self.set_sample_browser_open(open);
                        }
                        let inspector = if compact {
                            &mut self.show_compact_inspector
                        } else {
                            &mut self.show_synth_panel
                        };
                        if ui
                            .add(
                                Button::icon(Icon::Sliders)
                                    .kind(Kind::Ghost)
                                    .toggled(*inspector, role::ACCENT, OnStyle::Tint)
                                    .accessible_label("Track Inspector")
                                    .tooltip("Show or hide the Track Inspector"),
                            )
                            .clicked()
                        {
                            *inspector = !*inspector;
                        }
                        ui.add_space(2.0);
                        theme::divider_v(ui, 16.0);
                        ui.add_space(2.0);
                        let options = [
                            (BottomTab::PianoRoll, "Clip"),
                            (BottomTab::Devices, "Devices"),
                            (BottomTab::Mixer, "Mixer"),
                        ];
                        let mut tab = self.bottom_tab;
                        if theme::segmented_with_tips(
                            ui,
                            "workspace_view",
                            &mut tab,
                            &options,
                            &[
                                "Arrangement and clip editors",
                                "Device chain (Shift+Tab)",
                                "Mixing console",
                            ],
                            theme::Size::Medium,
                        ) {
                            self.bottom_tab = tab;
                        }
                        if !compact {
                            ui.add_space(6.0);
                            theme::divider_v(ui, 16.0);
                            ui.add_space(6.0);
                            let content_h = ui.ctx().input(|i| i.content_rect().height());
                            self.draw_workspace_switcher(ui, content_h, ui_time);
                        }
                    });
                });

                ui.add_space(5.0);
                let recording = self.is_recording();
                let count_in_beats_left = self.count_in_beats_left(ui_time);
                let count_in_before = self.recording.count_in_bars;
                let count_in_flash = self.count_in_flash(ui_time);
                let (toast_message, toast_allow_undo) = self.toast_state();
                let toast_idle_context = {
                    let selected_name = self
                        .selected_track_id
                        .and_then(|tid| self.project.track(tid))
                        .map(|track| track.name.clone());
                    match selected_name {
                        Some(name) => {
                            format!("{name} · {} tracks", self.project.tracks.len())
                        }
                        None => format!("{} tracks", self.project.tracks.len()),
                    }
                };
                let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                // The song overview never renders in the Mixer view.
                self.transport.suppress_overview = self.bottom_tab == BottomTab::Mixer;
                self.transport.marker_ticks.clear();
                self.transport
                    .marker_ticks
                    .extend(self.project.markers.iter().map(|m| m.tick));
                let previous_tempo = self.project.tempo_map();
                let mut punch_region = self.project.transport.punch_region;
                let loop_region = self.project.transport.loop_region;
                let learn_badges = [
                    daw_core::MidiLearnTarget::TransportPlay,
                    daw_core::MidiLearnTarget::TransportStop,
                    daw_core::MidiLearnTarget::TransportRecord,
                ]
                .map(|t| crate::midi_learn::mapping_badge_for(&self.project, &t));
                let transport_out = self.transport.ui(
                    ui,
                    &mut self.project.transport,
                    &previous_tempo,
                    &self.project.tracks,
                    total_display_bars,
                    self.timeline.viewport_ticks,
                    TransportRecordUi {
                        recording,
                        count_in_beats_left,
                        count_in_bars: &mut self.recording.count_in_bars,
                        pre_roll_bars: &mut self.recording.pre_roll_bars,
                        punch_region: &mut punch_region,
                        loop_region,
                        record_audio: &mut self.recording.record_audio,
                        midi_overdub: &mut self.recording.midi_overdub,
                        monitor_audio: &mut self.recording.monitor_audio,
                        metronome_enabled: &mut self.metronome_enabled,
                        metronome_gain: &mut self.metronome_gain,
                        count_in_flash,
                        armed_track_name: self
                            .project
                            .tracks
                            .iter()
                            .find(|t| t.armed && t.accepts_clips())
                            .map(|t| t.name.clone()),
                        audio_input_name: Some(
                            self.recording
                                .live_input
                                .as_ref()
                                .map(|input| input.device_name.clone())
                                .or_else(|| self.recording.input_device.clone())
                                .unwrap_or_else(|| "System default".to_owned()),
                        ),
                        audio_channel_label: Some(self.recording.input_channel_map.label()),
                        capture_ready: self.retro.has_notes(),
                        midi_learn_mode: self.midi_learn_mode,
                        midi_learn_target: self.midi_learn_target.clone(),
                        learn_badges,
                    },
                    transport::TransportMasterUi {
                        volume: &mut self.project.master_volume,
                        peak_left: self.meter_peak_left,
                        peak_right: self.meter_peak_right,
                        hold_left: self.meter_hold_left,
                        hold_right: self.meter_hold_right,
                        clipped: &mut self.master_clipped,
                    },
                    transport::TransportToastUi {
                        message: toast_message,
                        idle_context: toast_idle_context,
                        allow_undo: toast_allow_undo,
                        can_undo: self.history.can_undo(),
                    },
                    cmd_tx,
                );
                if transport_out.undo_clicked {
                    self.clear_toast();
                    self.perform_undo(ui_time);
                }
                if punch_region != self.project.transport.punch_region {
                    self.project.transport.punch_region = punch_region;
                    frame_discrete_edited = true;
                }
                if previous_tempo.base_bpm() != self.project.transport.bpm {
                    self.project.retime_audio_for_tempo(&previous_tempo);
                    self.queue_sync(edit::Sync::TEMPO | edit::Sync::AUDIO);
                }
                if transport_out.open_audio_settings {
                    self.show_audio_settings = true;
                }
                if transport_out.monitor_toggled {
                    // An explicit monitor toggle retries a cached input failure.
                    self.recording.input_failure = None;
                }
                if transport_out.metronome_changed {
                    self.send_metronome_params();
                }
                if transport_out.metronome_changed
                    || count_in_before != self.recording.count_in_bars
                {
                    self.save_settings();
                }
                if transport_out.capture_clicked {
                    self.capture_retrospective_midi(ui_time);
                }
                if transport_out.record_toggled {
                    if self.recording.session.is_some() {
                        if self.finish_recording(ui_time, true) {
                            frame_discrete_edited = true;
                        }
                    } else {
                        self.start_recording(ui_time);
                    }
                }
                if let Some(learn) = transport_out.learn_transport {
                    let target = match learn {
                        transport::TransportLearnTarget::Play => {
                            daw_core::MidiLearnTarget::TransportPlay
                        }
                        transport::TransportLearnTarget::Stop => {
                            daw_core::MidiLearnTarget::TransportStop
                        }
                        transport::TransportLearnTarget::Record => {
                            daw_core::MidiLearnTarget::TransportRecord
                        }
                    };
                    self.arm_midi_learn(target, ui_time);
                }
                if transport_out.stopped {
                    if self.recording.session.is_some() && self.finish_recording(ui_time, true) {
                        frame_discrete_edited = true;
                    }
                    self.transport.stop_and_rewind(
                        &mut self.project.transport,
                        self.channels.as_mut().map(|channels| &mut channels.cmd_tx),
                    );
                }
                if let Some(tick) = transport_out.overview_tick {
                    self.timeline.scroll_to(tick);
                }
                if let Some(volume) = transport_out.master_volume_written {
                    self.auto_write_request = Some((
                        daw_core::MASTER_BUS_ID,
                        auto_write::AutoLaneKind::Volume,
                        volume,
                    ));
                }
                frame_gesture_active |= transport_out.gesture_active;
                frame_discrete_edited |= transport_out.discrete_edited;
            });

        self.draw_status_bar(ui, ui_time);
        self.show_track_inspector(
            ui,
            ui_time,
            compact,
            &mut frame_gesture_active,
            &mut frame_discrete_edited,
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
        self.draw_sample_browser(ui, ui_time);

        // 3. Bottom Panel (collapsible, collapsed by default): Live Interactive Piano Keyboard.
        let mut show_keyboard_panel = self.show_keyboard_panel;
        egui::Panel::bottom("keyboard_panel")
            .resizable(true)
            .default_size(if compact { 74.0 } else { 102.0 })
            .min_size(68.0)
            .max_size(184.0)
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show_collapsible(ui, &mut show_keyboard_panel, |ui| {
                ui.horizontal_wrapped(|ui| {
                    use theme::{Button, Icon, OnStyle, role};
                    ui.label(theme::heading("Keyboard"));
                    ui.add_space(8.0);
                    if ui
                        .add(
                            Button::new("Computer Keys")
                                .small()
                                .toggled(
                                    self.computer_keyboard_enabled,
                                    role::ACCENT,
                                    OnStyle::Solid,
                                )
                                .tooltip(
                                    "Play notes with A–; on your keyboard (Z / X change octave)",
                                ),
                        )
                        .clicked()
                    {
                        self.computer_keyboard_enabled = !self.computer_keyboard_enabled;
                        if !self.computer_keyboard_enabled {
                            self.release_all_live_inputs();
                        }
                    }
                    ui.add_space(8.0);
                    theme::caption(ui, "Octave");
                    if ui
                        .add_enabled(
                            self.base_octave > 1,
                            Button::icon(Icon::ChevronDown)
                                .small()
                                .tooltip("Octave down (Z)"),
                        )
                        .clicked()
                    {
                        self.base_octave = (self.base_octave - 1).clamp(1, 7);
                    }
                    theme::readout(ui, &format!("C{}", self.base_octave), 40.0);
                    if ui
                        .add_enabled(
                            self.base_octave < 7,
                            Button::icon(Icon::ChevronUp)
                                .small()
                                .tooltip("Octave up (X)"),
                        )
                        .clicked()
                    {
                        self.base_octave = (self.base_octave + 1).clamp(1, 7);
                    }
                });
                ui.add_space(4.0);
                self.draw_piano_keyboard(ui);
            });
        self.show_keyboard_panel = show_keyboard_panel;
        if !show_keyboard_panel && self.computer_keyboard_enabled {
            self.computer_keyboard_enabled = false;
            self.release_all_live_inputs();
        }

        // 4. Central Panel: Top ~32% Arrangement + Bottom ~68% tabbed Piano Roll | Mixer.
        egui::CentralPanel::default().show(ui, |ui| {
            // A parked failed take outranks tips: it is data at risk.
            self.draw_unsaved_take_banner(ui, ui_time);
            self.draw_midi_learn_banner(ui, ui_time);
            // Tips are about arranging and editing; the mixer gets the full height.
            if self.bottom_tab != BottomTab::Mixer {
                self.draw_tip_strip(ui);
            }
            if previous_tab != self.bottom_tab {
                self.editor_focus = if self.bottom_tab == BottomTab::Mixer { EditorFocus::Mixer }
                    else { EditorFocus::Timeline };
                if let Some((tid, pitch)) = self.piano_roll.cancel_active_drag() {
                    self.send_command(Command::NoteOff { track_id: tid, pitch });
                }
            }
            let avail_h = ui.available_height();
            // The arrangement fits its tracks (up to 8, then it scrolls) unless the user has
            // dragged the divider; double-clicking the divider returns to fit-to-tracks.
            let rows = self.project.tracks.len().clamp(1, 8) as f32;
            let min_editor = if compact { 136.0 } else { 240.0 };
            let max_timeline_h = (avail_h - min_editor).max(92.0);
            let sublane_h: f32 = self
                .project
                .tracks
                .iter()
                .take(rows as usize)
                .filter(|track| !track.is_frozen())
                .map(|track| {
                    self.timeline
                        .automation_lanes
                        .get(&track.id)
                        .map_or(0, Vec::len) as f32
                        * crate::timeline::AUTO_LANE_HEIGHT
                })
                .sum();
            let master_sublane_h = if self.timeline.show_master_automation {
                self.timeline.row_height()
                    + self.timeline.master_auto_lanes.len() as f32
                        * crate::timeline::AUTO_LANE_HEIGHT
            } else {
                0.0
            };
            let fit_h = 112.0 + rows * self.timeline.row_height() + sublane_h + master_sublane_h
                + if self.timeline.tempo_lane.visible { tempo_lane::HEIGHT } else { 0.0 }
                + if self.project.tempo_points.is_empty() { 0.0 } else { 12.0 };
            let timeline_h = self
                .arrange_height
                .unwrap_or(if compact { fit_h.min(180.0) } else { fit_h })
                .clamp(92.0, max_timeline_h);

            let mut timeline_dirty = false;
            let mut audio_clips_dirty = false;
            let mut open_audio_modal = false;
            let mut timeline_seek = None;
            let mut timeline_cmds = Vec::new();
            let mut deleted_track_id = None;
            let mut duplicated_track_id = None;
            let mut save_template_track_id = None;
            let mut add_template = None;
            let mut track_render_action = None;
            let mut clip_process_request = None;
            let mut timeline_status = None;

            if self.bottom_tab == BottomTab::PianoRoll {
                let (arrange_rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), timeline_h),
                    egui::Sense::hover(),
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(arrange_rect), |ui| {
                    ui.set_clip_rect(arrange_rect.intersect(ui.clip_rect()));
                    let rec_preview = self.recording_preview();
                    self.timeline.track_levels = self
                        .project
                        .tracks
                        .iter()
                        .map(|t| (t.id, self.mixer.track_level(t.id)))
                        .collect();
                    let mut t_out = self.timeline.ui(
                        ui,
                        &mut self.project,
                        &self.audio_cache,
                        &mut self.selected_track_id,
                        &mut self.selected_clip,
                        &mut self.editor_focus,
                        self.transport.playhead_tick,
                        total_display_bars,
                        rec_preview,
                    );
                    timeline_dirty = t_out.sequence_dirty;
                    audio_clips_dirty = t_out.audio_clips_dirty || t_out.tempo_changed;
                    if t_out.full_engine_sync {
                        // Section edit: tempo points, frozen clips, routing
                        // and CLAP mounts all shifted — resync everything
                        // together instead of sequence/audio alone.
                        self.sync_project_to_engine(false, Some(ui_time));
                        timeline_dirty = false;
                        audio_clips_dirty = false;
                    } else if t_out.tempo_changed {
                        self.sync_tempo_to_engine();
                    }
                    open_audio_modal = t_out.open_audio_import_modal;
                    timeline_seek = t_out.seek_tick;
                    timeline_cmds = t_out.commands;
                    deleted_track_id = t_out.deleted_track_id;
                    duplicated_track_id = t_out.duplicate_track_id;
                    save_template_track_id = t_out.save_template_track_id;
                    add_template = t_out.add_template.take();
                    if t_out.refresh_templates {
                        self.refresh_track_templates();
                    }
                    track_render_action = t_out.track_render_action;
                    clip_process_request = t_out.clip_process.take();
                    if t_out.open_clip_editor {
                        self.editor_focus = EditorFocus::PianoRoll;
                        ui.ctx().memory_mut(|m| m.stop_text_input());
                    }
                    if let Some(path) = t_out.relink_path {
                        self.files.picker = Some(FilePicker::RelinkAudio(path));
                    }
                    if let Some(hint) = self.timeline.hover_hint {
                        self.status_bar.hover_hint = Some(hint);
                    }
                    if let Some(message) = t_out.status.take() {
                        timeline_status = Some(message);
                    }
                    if t_out.loop_changed {
                        self.send_command(Command::SetLoopEnabled(
                            self.project.transport.loop_region.enabled,
                        ));
                        self.send_command(Command::SetLoopRange {
                            start_tick: self.project.transport.loop_region.start_tick,
                            end_tick: self.project.transport.loop_region.end_tick,
                        });
                    }
                    frame_gesture_active |= t_out.gesture_active;
                    frame_discrete_edited |= t_out.discrete_edited;
                });
                if let Some(height) = arrange_divider(ui, timeline_h, 92.0, max_timeline_h) {
                    self.arrange_height = height;
                }
            }
            else {
                self.timeline.file_drop_target = None;
                self.timeline.file_drop_new_track_tick = None;
            }

            // A sample-browser drag released this frame lands on the target
            // the timeline computed from the pointer position. Take the
            // candidate once and branch inside it: taking again in an
            // else-if made the new-track branch unreachable.
            if let Some(path) = self.samples.drop_candidate.take() {
                if let Some((track_id, pad)) = self.device_chain.drum_rack_pad_drop.take() {
                    self.stop_sample_preview();
                    self.load_drum_pad_sample(track_id, pad, path, ui_time);
                } else if let Some((track_id, tick)) = self.timeline.file_drop_target {
                    self.stop_sample_preview();
                    self.import_audio_at(path, track_id, tick);
                } else if let Some(tick) = self.timeline.file_drop_new_track_tick {
                    // Track creation waits for a successful decode (one
                    // atomic undo step via MediaUse::ImportNewTrack).
                    self.stop_sample_preview();
                    self.import_audio_new_track(path, tick);
                }
            }

            if open_audio_modal {
                self.files.picker = Some(FilePicker::ImportAudio);
            }
            if let Some(message) = timeline_status {
                if message.starts_with("Deleted ") {
                    self.set_undoable_status(message, ui_time);
                } else {
                    self.set_status(message, false, ui_time);
                }
            }

            for cmd in timeline_cmds {
                self.send_command(cmd);
            }

            if let Some(action) = track_render_action {
                frame_discrete_edited |= self.request_track_render(action, ui_time);
            }
            if let Some((process, clips)) = clip_process_request {
                self.request_clip_process(process, &clips, ui_time);
            }
            if let Some(id) = duplicated_track_id {
                self.duplicate_track(id, ui_time);
                frame_discrete_edited = true;
            }
            if let Some(id) = save_template_track_id {
                self.save_track_template(id, ui_time);
            }
            if let Some(path) = add_template {
                frame_discrete_edited |= self.add_track_from_template(&path, ui_time);
            }
            if let Some(del_tid) = deleted_track_id
                && self.recording.session.as_ref().is_some_and(|session| session.track_id == del_tid)
            {
                self.set_status("Finish recording before deleting this track", true, ui_time);
            } else if let Some(del_tid) = deleted_track_id
                && self.project.delete_track(del_tid)
            {
                let mut released = Vec::new();
                self.qwerty_held.retain(|_, &mut (tid, pitch)| {
                    if tid == del_tid {
                        released.push(Command::NoteOff {
                            track_id: tid,
                            pitch,
                        });
                        false
                    } else {
                        true
                    }
                });
                if let Some((tid, pitch)) = self.mouse_held_note
                    && tid == del_tid
                {
                    self.mouse_held_note = None;
                    released.push(Command::NoteOff {
                        track_id: tid,
                        pitch,
                    });
                }
                for cmd in released {
                    self.send_command(cmd);
                }
                self.send_command(Command::RemoveTrack { track_id: del_tid });
                self.sync_clap_plugins_to_engine(Some(ui_time));
                self.timeline.clear_track_ui_state(del_tid);
                self.sync_selection_bounds();
                timeline_dirty = true;
                audio_clips_dirty = true;
                frame_discrete_edited = true;
                self.set_undoable_status("Deleted track", ui_time);
            }

            // Seeking mid-take would misplace the recording against the timeline.
            if let Some(tick) = timeline_seek.filter(|_| self.recording.session.is_none()) {
                let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                self.transport
                    .issue_seek_tick(tick, &mut self.project.transport, cmd_tx);
            }

            if self.bottom_tab == BottomTab::Mixer {
                ui.separator();
            }

            match self.bottom_tab {
                BottomTab::PianoRoll => {
                    let midi_clip_id = match self.selected_clip {
                        Some(SelectedClip::Midi(cid)) => Some(cid),
                        Some(SelectedClip::Audio(_)) | None => None,
                    };

                    if midi_clip_id.is_none() && let Some((track_id, pitch)) = self.piano_roll.close_clip() {
                        self.send_command(Command::NoteOff { track_id, pitch });
                    }
                    if let (Some(tid), Some(SelectedClip::Audio(ac_id))) =
                        (self.selected_track_id, self.selected_clip)
                    {
                        let editor_out = self.audio_editor.ui(
                            ui,
                            &mut self.project,
                            tid,
                            ac_id,
                            &self.audio_cache,
                            self.transport.playhead_tick,
                        );
                        if editor_out.slice_to_sampler {
                            self.slice_clip_to_sampler(tid, ac_id, ui_time);
                        }
                        if editor_out.delete_clip && self.project.delete_audio_clip(tid, ac_id) {
                            self.selected_clip = first_selected_clip(&self.project, Some(tid));
                            audio_clips_dirty = true;
                            frame_discrete_edited = true;
                        }
                        if let Some(path) = editor_out.relink_path {
                            self.files.picker = Some(FilePicker::RelinkAudio(path));
                        }
                        if let Some(path) = editor_out.retry_path {
                            self.relink_audio(path.clone(), path);
                        }
                        if let Some(process) = editor_out.clip_process {
                            self.request_clip_process(process, &[(tid, ac_id)], ui_time);
                        }
                        if let Some(tick) = editor_out.seek_tick
                            && self.recording.session.is_none()
                        {
                            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                            self.transport
                                .issue_seek_tick(tick, &mut self.project.transport, cmd_tx);
                        }
                        frame_gesture_active |= editor_out.gesture_active;
                        frame_discrete_edited |= editor_out.discrete_edited;
                        audio_clips_dirty |= editor_out.audio_clips_dirty;

                        if timeline_dirty {
                            self.queue_sync(edit::Sync::SEQUENCE);
                        }
                        if audio_clips_dirty {
                            self.queue_sync(edit::Sync::AUDIO);
                        }
                    } else if self.selected_clip.is_none() {
                        ui.vertical_centered(|ui| {
                            ui.add_space(12.0);
                            ui.label(theme::heading("Start arranging").size(20.0));
                            ui.add_space(2.0);
                            ui.label(
                                egui::RichText::new("Pick a clip above, create one on the selected track, or open the starter demo.")
                                    .color(theme::palette::TEXT_MUTED),
                            );
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                // Center the three buttons as a group.
                                let width = 400.0;
                                ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
                                if ui
                                    .add(theme::Button::primary("Create MIDI Clip").with_icon(theme::Icon::Plus).large())
                                    .clicked()
                                    && let Some(track) = self.selected_track_id
                                {
                                    let signature = self.project.transport.time_signature;
                                    let start = daw_core::snap_tick_floor(
                                        self.transport.playhead_tick,
                                        self.timeline.snap.ticks(signature),
                                    );
                                    self.selected_clip = self
                                        .project
                                        .add_clip(
                                            track,
                                            "MIDI Clip",
                                            start,
                                            2 * signature.ticks_per_bar(),
                                        )
                                        .map(SelectedClip::Midi);
                                    self.editor_focus = EditorFocus::PianoRoll;
                                    timeline_dirty = true;
                                    frame_discrete_edited = true;
                                }
                                if ui.add(theme::Button::new("Import Audio or MIDI").large()).clicked() {
                                    self.files.picker = Some(FilePicker::ImportMedia);
                                }
                                if ui.add(theme::Button::new("Open 4-Bar Demo").large()).clicked() {
                                    self.request_project_action(ProjectAction::Demo, ui_time);
                                    self.rebase_frame_undo();
                                }
                            });
                        });
                        if timeline_dirty {
                            self.queue_sync(edit::Sync::SEQUENCE);
                        }
                        if audio_clips_dirty {
                            self.queue_sync(edit::Sync::AUDIO);
                        }
                    } else {
                        self.piano_roll.pitch_flash = self.pitch_flash;
                        let p_out = self.piano_roll.ui(
                            ui,
                            &mut self.project,
                            self.selected_track_id,
                            midi_clip_id,
                            &mut self.editor_focus,
                            self.transport.playhead_tick,
                        );

                        if let Some(hint) = self.piano_roll.hover_hint {
                            self.status_bar.hover_hint = Some(hint);
                        }
                        if let Some((track_id, clip_id)) = p_out.switch_clip {
                            self.selected_track_id = Some(track_id);
                            self.selected_clip = Some(SelectedClip::Midi(clip_id));
                            self.bottom_tab = BottomTab::PianoRoll;
                        }
                        for (track_id, is_on, pitch, vel) in p_out.audition_events {
                            if is_on {
                                self.send_command(Command::NoteOn {
                                    track_id,
                                    pitch,
                                    velocity: vel,
                                });
                            } else {
                                self.send_command(Command::NoteOff { track_id, pitch });
                            }
                        }

                        frame_gesture_active |= p_out.gesture_active;
                        frame_discrete_edited |= p_out.discrete_edited;
                        if let Some(message) = p_out.status {
                            if message.starts_with("Cleared ") || message.starts_with("Deleted ") {
                                self.set_undoable_status(message, ui_time);
                            } else {
                                self.set_status(message, false, ui_time);
                            }
                        }
                        if p_out.open_shortcuts {
                            self.show_shortcuts = true;
                        }
                        if let Some(tick) = p_out.seek_tick.filter(|_| self.recording.session.is_none()) {
                            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                            self.transport
                                .issue_seek_tick(tick, &mut self.project.transport, cmd_tx);
                        }
                        if p_out.loop_changed {
                            self.send_command(Command::SetLoopEnabled(
                                self.project.transport.loop_region.enabled,
                            ));
                            self.send_command(Command::SetLoopRange {
                                start_tick: self.project.transport.loop_region.start_tick,
                                end_tick: self.project.transport.loop_region.end_tick,
                            });
                        }

                        if timeline_dirty || p_out.sequence_dirty {
                            self.queue_sync(edit::Sync::SEQUENCE);
                        }
                        if audio_clips_dirty {
                            self.queue_sync(edit::Sync::AUDIO);
                        }
                    }
                }
                BottomTab::Devices => {
                    let (dc_gesture, dc_discrete) = self.draw_device_chain(ui, ui_time);
                    frame_gesture_active |= dc_gesture;
                    frame_discrete_edited |= dc_discrete;
                    if timeline_dirty {
                        self.queue_sync(edit::Sync::SEQUENCE);
                    }
                    if audio_clips_dirty {
                        self.queue_sync(edit::Sync::AUDIO);
                    }
                }
                BottomTab::Mixer => {
                    if timeline_dirty {
                        self.queue_sync(edit::Sync::SEQUENCE);
                    }
                    if audio_clips_dirty {
                        self.queue_sync(edit::Sync::AUDIO);
                    }
                    // Built-in dynamics meters for the strips' GR bars.
                    let mut gr_levels: Vec<(u64, f32)> = Vec::new();
                    for ((tid, slot), rec) in &self.clap.mounted {
                        if slot.is_effect()
                            && matches!(
                                rec.config.plugin_id.as_str(),
                                daw_plugins::COMPRESSOR_ID | daw_plugins::LIMITER_ID
                            )
                            && let Some(value) = self
                                .clap
                                .instances
                                .get_mut(&rec.instance_id)
                                .and_then(|loaded| loaded.read_builtin_meter())
                        {
                            gr_levels.push((*tid, value));
                        }
                    }
                    // Native-editor window state per master insert, for the
                    // mixer strip's Window toggles.
                    let master_windows: Vec<(u64, bool, bool)> = self
                        .project
                        .master_effects
                        .iter()
                        .enumerate()
                        .map(|(index, _)| {
                            let role =
                                daw_engine::clap_host::ClapPluginRole::Effect(index as u8);
                            self.clap
                                .mounted
                                .get(&(daw_core::MASTER_BUS_ID, role))
                                .and_then(|record| {
                                    self.clap.instances.get_mut(&record.instance_id).map(|loaded| {
                                        (
                                            record.instance_id,
                                            loaded.has_editor(),
                                            loaded.editor_open(),
                                        )
                                    })
                                })
                                .unwrap_or((0, false, false))
                        })
                        .collect();
                    self.mixer.playhead_tick = self.transport.playhead_tick;
                    self.mixer.midi_learn_mode = self.midi_learn_mode;
                    self.mixer.midi_learn_target = self.midi_learn_target.clone();
                    let m_out = self.mixer.ui(
                        ui,
                        &mut self.project,
                        &mut self.selected_track_id,
                        compact,
                        &self.clap.discovered,
                        &gr_levels,
                        &master_windows,
                    );
                    let mixer_gesture = m_out.gesture_active;
                    for cmd in m_out.commands {
                        if mixer_gesture {
                            match &cmd {
                                Command::SetTrackVolume { track_id, volume } => {
                                    self.note_auto_write_with_snapshot(
                                        *track_id,
                                        auto_write::AutoLaneKind::Volume,
                                        *volume,
                                        ui_time,
                                        self.frame_before.clone(),
                                    );
                                }
                                Command::SetTrackPan { track_id, pan } => {
                                    self.note_auto_write_with_snapshot(
                                        *track_id,
                                        auto_write::AutoLaneKind::Pan,
                                        *pan,
                                        ui_time,
                                        self.frame_before.clone(),
                                    );
                                }
                                Command::SetMasterVolume(volume) => {
                                    self.note_auto_write_with_snapshot(
                                        daw_core::MASTER_BUS_ID,
                                        auto_write::AutoLaneKind::Volume,
                                        *volume,
                                        ui_time,
                                        self.frame_before.clone(),
                                    );
                                }
                                _ => {}
                            }
                        }
                        self.send_command(cmd);
                    }
                    if let Some((tid, kind, value)) = m_out.auto_write {
                        self.note_auto_write_with_snapshot(
                            tid,
                            kind,
                            value,
                            ui_time,
                            self.frame_before.clone(),
                        );
                    }
                    // Right-click Automate / MIDI Learn / Master devices
                    // (UX Batch 1.1 + 3.4).
                    if let Some((track_id, param)) = m_out.open_auto_lane {
                        if track_id == daw_core::MASTER_BUS_ID {
                            self.timeline.show_master_automation = true;
                            if !self.timeline.master_auto_lanes.contains(&param) {
                                self.timeline.master_auto_lanes.push(param);
                            }
                        } else {
                            let lanes =
                                self.timeline.automation_lanes.entry(track_id).or_default();
                            if !lanes.contains(&param) {
                                lanes.push(param);
                            }
                        }
                    }
                    if let Some(target) = m_out.learn_target {
                        self.midi_learn_mode = true;
                        self.arm_midi_learn(target, ui_time);
                    }
                    if m_out.select_master_devices {
                        self.bottom_tab = BottomTab::Devices;
                        self.selected_track_id = Some(daw_core::MASTER_BUS_ID);
                    }
                    if let Some(action) = m_out.track_render_action {
                        frame_discrete_edited |= self.request_track_render(action, ui_time);
                    }
                    if let Some(id) = m_out.duplicate_track_id {
                        self.duplicate_track(id, ui_time);
                        frame_discrete_edited = true;
                    }
                    if let Some(delay) = m_out.add_return {
                        self.add_return(delay, ui_time);
                        frame_discrete_edited = true;
                    }
                    if m_out.add_group {
                        self.add_group(ui_time);
                        frame_discrete_edited = true;
                    }
                    // Deferred mixer FX edits: each is one undoable edit
                    // through the funnel (plug-in state folded in first, one
                    // undo step, frame snapshot rebased so other mixer edits
                    // this frame still record).
                    if let Some((track_id, fx_idx)) = m_out.fx_remove_request {
                        self.edit(edit::Sync::PLUGINS, |app| {
                            app.apply_fx_remove(track_id, fx_idx)
                        });
                    }
                    if let Some((src_track, src_idx, dst_track, dst_idx, clone)) =
                        m_out.fx_drop_request
                    {
                        self.edit(edit::Sync::PLUGINS, |app| {
                            app.apply_fx_drop(src_track, src_idx, dst_track, dst_idx, clone)
                        });
                    }
                    // Deferred master-bus structural edits, same ordering.
                    if m_out.master_fx_remove_request.is_some()
                        || m_out.master_fx_bypass_request.is_some()
                        || m_out.master_fx_add_request.is_some()
                    {
                        self.edit(edit::Sync::PLUGINS, |app| {
                            if let Some(index) = m_out.master_fx_remove_request
                                && index < app.project.master_effects.len()
                            {
                                app.project.master_effects.remove(index);
                            }
                            if let Some(index) = m_out.master_fx_bypass_request
                                && let Some(cfg) = app.project.master_effects.get_mut(index)
                            {
                                cfg.bypassed = !cfg.bypassed;
                            }
                            if let Some(cfg) = m_out.master_fx_add_request.clone()
                                && app.project.master_effects.len() < daw_core::MAX_TRACK_EFFECTS
                            {
                                app.project.master_effects.push(cfg);
                            }
                        });
                    }
                    if m_out.master_effects_changed {
                        self.queue_sync(edit::Sync::PLUGINS);
                    }
                    if m_out.effects_changed {
                        self.queue_sync(edit::Sync::PLUGINS);
                    }
                    if let Some(track_id) = m_out.open_device_chain {
                        self.selected_track_id = Some(track_id);
                        self.bottom_tab = BottomTab::Devices;
                    }
                    if let Some(role) = m_out.open_master_editor {
                        self.clap.editor_slot = Some((daw_core::MASTER_BUS_ID, role));
                    }
                    if let Some((id, title)) = m_out.toggle_master_window {
                        self.toggle_clap_window(id, &title, ui_time);
                    }
                    if m_out.show_inspector {
                        if compact {
                            self.show_compact_inspector = true;
                        } else {
                            self.show_synth_panel = true;
                        }
                    }
                    frame_gesture_active |= m_out.gesture_active;
                    frame_discrete_edited |= m_out.discrete_edited;
                }
            }
        });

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
            frame_gesture_active,
            frame_discrete_edited,
        );
        if ended_gesture {
            self.update_dirty_state();
        }
        self.flush_queued_sync();

        self.draw_audio_to_midi_panel(&ctx, ui_time);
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
        // Record popup/menu state for next frame's Escape ownership (the
        // keyboard handler runs before editors draw this frame's menus).
        self.popup_open_last_frame = ctx.any_popup_open();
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

/// "Ctrl+Shift+D" in the platform's style.
pub(crate) fn duplicate_track_shortcut(ctx: &egui::Context) -> String {
    ctx.format_shortcut(&egui::KeyboardShortcut::new(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::D,
    ))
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

fn dialog_keyboard_id() -> egui::Id {
    egui::Id::NULL.with("editor shortcuts blocked by dialog")
}

fn editor_shortcuts_allowed(ctx: &egui::Context) -> bool {
    ctx.input(|input| input.focused)
        && !ctx.data(|data| {
            data.get_temp::<bool>(dialog_keyboard_id())
                .unwrap_or_default()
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
    let bar_ticks = project.transport.time_signature.ticks_per_bar().max(1);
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
        .max(project.tempo_points.last().map_or(0, |point| point.tick));
    (max_tick.div_ceil(bar_ticks) as u32).max(4)
}

/// First-run tips, shown one at a time above the editors.
const TIPS: &[&str] = &[
    "Double-click an empty lane to add a MIDI clip, or drop audio files onto a track.",
    "Press Space to play or stop. Shift+drag on either ruler draws a loop.",
    "Double-click a clip's name strip, or press F2, to rename it.",
    "Alt-click S to solo just one track. Alt-click M unmutes everything.",
    "Right-click a track for color, duplicate, and move. Drag a header to reorder.",
    "Type into any value: 8 ms, 2.5 kHz, -6 dB, or L30 all work.",
    "Turn on Computer Keys to play notes with A W S E D…; Z and X change octave.",
    "Click the position readout to switch between bars and minutes:seconds.",
    "Press Ctrl+K to search every command by name.",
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
