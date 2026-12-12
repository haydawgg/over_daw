# OverDAW AI Studio context - daw-ui: app shell, timeline, transport and theme

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (10 files):
- `crates/daw-ui/Cargo.toml` (35 lines, 1.0 KB)
- `crates/daw-ui/src/main.rs` (4027 lines, 169.2 KB)
- `crates/daw-ui/src/timeline.rs` (8675 lines, 393.0 KB)
- `crates/daw-ui/src/theme.rs` (2928 lines, 102.5 KB)
- `crates/daw-ui/src/transport.rs` (1541 lines, 64.3 KB)
- `crates/daw-ui/src/status_bar.rs` (549 lines, 24.3 KB)
- `crates/daw-ui/src/workspace_layout.rs` (161 lines, 5.3 KB)
- `crates/daw-ui/src/app_settings.rs` (248 lines, 9.4 KB)
- `crates/daw-ui/src/modal_focus.rs` (26 lines, 1.0 KB)
- `crates/daw-ui/src/capture.rs` (127 lines, 4.6 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-ui/Cargo.toml` (35 lines, 1.0 KB)

````toml
[package]
name = "daw-ui"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
hound.workspace = true
daw-core.workspace = true
daw-engine.workspace = true
daw-plugins.workspace = true
eframe.workspace = true
egui.workspace = true
rtrb.workspace = true
tempfile.workspace = true
rfd.workspace = true
serde.workspace = true
serde_json.workspace = true

# Audio backends, forwarded to daw-engine (e.g. `cargo run -p daw-ui --features jack`).
[features]
default = []
# Audio-to-MIDI ML backends: ONNX Runtime inference (HTDemucs + Basic Pitch)
# instead of the built-in DSP fallbacks. `cuda` adds the CUDA EP first.
onnx = ["daw-engine/onnx"]
cuda = ["daw-engine/cuda", "onnx"]
directml = ["daw-engine/directml", "onnx"]
coreml = ["daw-engine/coreml", "onnx"]
rocm = ["daw-engine/rocm", "onnx"]
migraphx = ["daw-engine/migraphx", "onnx"]
asio = ["daw-engine/asio"]
jack = ["daw-engine/jack"]
pipewire = ["daw-engine/pipewire"]
realtime = ["daw-engine/realtime"]
realtime-dbus = ["daw-engine/realtime-dbus"]
````

### FILE `crates/daw-ui/src/main.rs` (4027 lines, 169.2 KB)

````rust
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
        let track_valid = self
            .selected_track_id
            .is_some_and(|tid| self.project.track(tid).is_some());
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
        self.end_recording_for_engine_restart();
        let position = self.transport.playhead_tick;
        let was_playing = self.project.transport.playing;
        self.release_all_live_inputs();
        self.snapshot_all_clap_states_into_project();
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
        let (host, ch) = match AudioHost::start_with_options(
            host_id,
            device_name,
            daw_engine::AudioOutputOptions {
                sample_rate: self.output_sample_rate,
                buffer_size: self.output_buffer_size,
            },
            &self.project,
        ) {
            Ok(connected) => connected,
            Err(err) => {
                self.audio_error = Some(err.to_string());
                return;
            }
        };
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
        self.audio_backend_note = match host_id {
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
        // the take (its clip insert targets the pre-undo tracks).
        if self.recording.session.is_some() {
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
        if self.recording.session.is_some() {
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
        if self.recording.session.is_some() {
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
````

### FILE `crates/daw-ui/src/timeline.rs` (8675 lines, 393.0 KB)

````rust
//! Arrangement timeline view rendered with `egui::Painter`.
//!
//! Pins the bar/beat ruler above vertical scrolling, displays the loop bracket,
//! track gutter (Mute/Solo/Delete/+ Track), MIDI & audio clip blocks with previews,
//! and click/drag/resize/delete interactions.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use daw_core::{Command, GridDivision, MAX_TRACKS, Project, snap_tick, snap_tick_floor};
use daw_engine::AudioBufferCache;
use eframe::egui;

use crate::clipboard::{self, ClipRef, ClipboardItem};
use crate::tempo_lane::{self, TempoLane};
use crate::theme::{self, Button, Icon, Kind, OnStyle, role};
use crate::{EditorFocus, SelectedClip};

pub(crate) const TRACK_ROW_HEIGHT: f32 = 56.0;
/// Small, medium (default), and large track rows.
const ROW_HEIGHTS: [f32; 3] = [40.0, TRACK_ROW_HEIGHT, 88.0];

/// Result returned from [`TimelineView::ui`] so the host can dispatch audio updates cleanly.
#[derive(Debug, Default)]
pub struct TimelineOutput {
    pub sequence_dirty: bool,
    pub audio_clips_dirty: bool,
    pub open_audio_import_modal: bool,
    pub seek_tick: Option<u64>,
    pub commands: Vec<Command>,
    pub deleted_track_id: Option<u64>,
    /// Track to copy below itself (main runs it so plug-ins and the engine follow).
    pub duplicate_track_id: Option<u64>,
    /// Track whose sound to save as a track template.
    pub save_template_track_id: Option<u64>,
    /// Track template file to add as a new track.
    pub add_template: Option<std::path::PathBuf>,
    /// The template menu opened: re-read the templates folder.
    pub refresh_templates: bool,
    pub track_render_action: Option<crate::track_render::TrackRenderAction>,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    pub open_clip_editor: bool,
    pub relink_path: Option<std::path::PathBuf>,
    /// Offline edit to run on these `(track, audio clip)` pairs.
    pub clip_process: Option<(crate::clip_process::ClipProcess, Vec<(u64, u64)>)>,
    pub loop_changed: bool,
    pub tempo_changed: bool,
    /// Section edits (insert silence / delete / duplicate time) shifted
    /// tempo points, frozen clips and every track: the host must resync
    /// tempo map, tracks, CLAP mounts, sequence and audio schedule together.
    pub full_engine_sync: bool,
    /// Short confirmation for the status bar (e.g. "Copied clip “Verse”").
    pub status: Option<String>,
}

/// Live automation writing mode (runtime only, never persisted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AutoWriteMode {
    #[default]
    Read,
    Touch,
    Latch,
}

/// Which track parameter an automation lane edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoParam {
    Volume,
    Pan,
    /// Stable `return_id` key into the track's `send_automation`.
    Send {
        return_id: u64,
    },
    /// Stable `(slot, param_id)` key into the track's `param_automation`
    /// (never a vector index, so removing an earlier lane or swapping a
    /// plug-in cannot silently retarget this open lane).
    Plugin {
        slot: u8,
        param_id: u32,
    },
}

/// Where an automation lane lives: a track or the master bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaneTarget {
    Track(u64),
    Master,
}

impl LaneTarget {
    fn id(self) -> u64 {
        match self {
            Self::Track(id) => id,
            Self::Master => daw_core::MASTER_BUS_ID,
        }
    }
}

/// Empty lane returned for a send that has no stored points yet.
static EMPTY_AUTOMATION_LANE: daw_core::AutomationLane = daw_core::AutomationLane {
    enabled: false,
    points: Vec::new(),
};

/// Master plug-in parameter lane by stable `(slot, param_id)`.
fn master_param_lane(
    project: &daw_core::Project,
    slot: u8,
    param_id: u32,
) -> Option<&daw_core::ParamLane> {
    project
        .master_param_automation
        .iter()
        .find(|p| p.slot == slot && p.param_id == param_id)
}

/// Every automation lane available on a target (master only has volume and
/// master insert parameters).
fn target_all(project: &daw_core::Project, target: LaneTarget) -> Vec<AutoParam> {
    match target {
        LaneTarget::Master => {
            let mut lanes = vec![AutoParam::Volume];
            lanes.extend(
                project
                    .master_param_automation
                    .iter()
                    .map(|p| AutoParam::Plugin {
                        slot: p.slot,
                        param_id: p.param_id,
                    }),
            );
            lanes
        }
        LaneTarget::Track(id) => project
            .track(id)
            .map_or_else(Vec::new, |track| AutoParam::all(project, track)),
    }
}

fn lane_exists(project: &daw_core::Project, target: LaneTarget, param: AutoParam) -> bool {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => true,
            AutoParam::Plugin { slot, param_id } => {
                master_param_lane(project, slot, param_id).is_some()
            }
            AutoParam::Pan | AutoParam::Send { .. } => false,
        },
        LaneTarget::Track(id) => project
            .track(id)
            .is_some_and(|track| param.exists(project, track)),
    }
}

fn lane_title(project: &daw_core::Project, target: LaneTarget, param: AutoParam) -> String {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => "Master Volume".to_owned(),
            AutoParam::Plugin { slot, param_id } => master_param_lane(project, slot, param_id)
                .map_or_else(|| "Master Parameter".to_owned(), |p| p.name.clone()),
            AutoParam::Pan | AutoParam::Send { .. } => "Master".to_owned(),
        },
        LaneTarget::Track(id) => project.track(id).map_or_else(
            || "Automation".to_owned(),
            |track| param.title(project, track),
        ),
    }
}

fn lane_range(
    project: &daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> (f64, f64, bool) {
    if target == LaneTarget::Master
        && let AutoParam::Plugin { slot, param_id } = param
    {
        return master_param_lane(project, slot, param_id)
            .map_or((0.0, 1.0, false), |p| (p.min, p.max, p.stepped));
    }
    if target == LaneTarget::Master && param == AutoParam::Volume {
        return (0.0, 1.5, false);
    }
    project
        .track(target.id())
        .map_or((0.0, 1.0, false), |track| param.range(track))
}

fn lane_static_value(project: &daw_core::Project, target: LaneTarget, param: AutoParam) -> f32 {
    if target == LaneTarget::Master {
        return match param {
            AutoParam::Volume => project.master_volume,
            AutoParam::Plugin { .. } => 0.5,
            AutoParam::Pan | AutoParam::Send { .. } => 0.0,
        };
    }
    project
        .track(target.id())
        .map_or(0.0, |track| param.static_value(track))
}

/// Read-only lane lookup for a track or the master bus.
fn lane_ref(
    project: &daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> Option<&daw_core::AutomationLane> {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => Some(&project.master_volume_automation),
            AutoParam::Plugin { slot, param_id } => {
                master_param_lane(project, slot, param_id).map(|p| &p.lane)
            }
            AutoParam::Pan | AutoParam::Send { .. } => None,
        },
        LaneTarget::Track(track_id) => {
            let track = project.track(track_id)?;
            Some(match param {
                AutoParam::Volume => &track.volume_automation,
                AutoParam::Pan => &track.pan_automation,
                AutoParam::Send { return_id } => track
                    .send_automation
                    .iter()
                    .find(|send| send.return_id == return_id)
                    .map_or(&EMPTY_AUTOMATION_LANE, |send| &send.lane),
                AutoParam::Plugin { slot, param_id } => {
                    &track
                        .param_automation
                        .iter()
                        .find(|p| p.slot == slot && p.param_id == param_id)?
                        .lane
                }
            })
        }
    }
}

/// Mutable lane lookup for a track or the master bus. Send lanes and
/// master plug-in lanes are created on first edit.
fn lane_mut(
    project: &mut daw_core::Project,
    target: LaneTarget,
    param: AutoParam,
) -> Option<&mut daw_core::AutomationLane> {
    match target {
        LaneTarget::Master => match param {
            AutoParam::Volume => Some(&mut project.master_volume_automation),
            AutoParam::Plugin { slot, param_id } => {
                let existing = project
                    .master_param_automation
                    .iter()
                    .position(|p| p.slot == slot && p.param_id == param_id);
                if let Some(index) = existing {
                    return Some(&mut project.master_param_automation[index].lane);
                }
                if project.master_param_automation.len() >= daw_core::MAX_PARAM_LANES {
                    return None;
                }
                project.master_param_automation.push(daw_core::ParamLane {
                    plugin_uid: 0,
                    slot,
                    param_id,
                    name: "Parameter".to_owned(),
                    min: 0.0,
                    max: 1.0,
                    stepped: false,
                    lane: daw_core::AutomationLane::default(),
                });
                Some(&mut project.master_param_automation.last_mut().unwrap().lane)
            }
            AutoParam::Pan | AutoParam::Send { .. } => None,
        },
        LaneTarget::Track(track_id) => {
            if let AutoParam::Send { return_id } = param
                && !project.send_targets(track_id).contains(&return_id)
            {
                return None;
            }
            let track = project.track_mut(track_id)?;
            Some(match param {
                AutoParam::Volume => &mut track.volume_automation,
                AutoParam::Pan => &mut track.pan_automation,
                AutoParam::Send { return_id } => {
                    let existing = track
                        .send_automation
                        .iter()
                        .position(|send| send.return_id == return_id);
                    if let Some(index) = existing {
                        return Some(&mut track.send_automation[index].lane);
                    }
                    if track.send_automation.len() >= daw_core::MAX_RETURNS {
                        return None;
                    }
                    track.send_automation.push(daw_core::SendLane {
                        return_id,
                        lane: daw_core::AutomationLane::default(),
                    });
                    &mut track.send_automation.last_mut().unwrap().lane
                }
                AutoParam::Plugin { slot, param_id } => {
                    let existing = track
                        .param_automation
                        .iter()
                        .position(|param| param.slot == slot && param.param_id == param_id);
                    if let Some(index) = existing {
                        return Some(&mut track.param_automation[index].lane);
                    }
                    if track.param_automation.len() >= daw_core::MAX_PARAM_LANES {
                        return None;
                    }
                    track.param_automation.push(daw_core::ParamLane {
                        plugin_uid: 0,
                        slot,
                        param_id,
                        name: "Parameter".to_owned(),
                        min: 0.0,
                        max: 1.0,
                        stepped: false,
                        lane: daw_core::AutomationLane::default(),
                    });
                    &mut track.param_automation.last_mut().unwrap().lane
                }
            })
        }
    }
}

/// Plug-in parameter lanes draw in violet.
const PLUGIN_LANE_COLOR: egui::Color32 = egui::Color32::from_rgb(196, 150, 255);

/// Height of one expandable automation sub-lane row.
pub(crate) const AUTO_LANE_HEIGHT: f32 = 44.0;
/// Height of one vertical take sub-lane row.
const TAKE_LANE_HEIGHT: f32 = 34.0;

impl AutoParam {
    /// Every lane the track can show, in menu / cycling order.
    fn all(project: &daw_core::Project, track: &daw_core::Track) -> Vec<AutoParam> {
        let mut lanes = vec![Self::Volume, Self::Pan];
        if !track.is_return() {
            // Only returns a send could reach without closing a routing cycle.
            lanes.extend(
                project
                    .send_targets(track.id)
                    .into_iter()
                    .map(|return_id| Self::Send { return_id }),
            );
        }
        lanes.extend(track.param_automation.iter().map(|p| Self::Plugin {
            slot: p.slot,
            param_id: p.param_id,
        }));
        lanes
    }

    /// Whether this lane still exists on `track`.
    fn exists(self, project: &daw_core::Project, track: &daw_core::Track) -> bool {
        match self {
            Self::Plugin { .. } => self.param_lane(track).is_some(),
            Self::Send { return_id } => {
                project
                    .track(return_id)
                    .is_some_and(daw_core::Track::is_return)
                    && project.send_targets(track.id).contains(&return_id)
            }
            _ => true,
        }
    }

    fn param_lane(self, track: &daw_core::Track) -> Option<&daw_core::ParamLane> {
        match self {
            Self::Plugin { slot, param_id } => track
                .param_automation
                .iter()
                .find(|p| p.slot == slot && p.param_id == param_id),
            _ => None,
        }
    }

    fn title(self, project: &daw_core::Project, track: &daw_core::Track) -> String {
        match self {
            Self::Volume => "Volume".to_owned(),
            Self::Pan => "Pan".to_owned(),
            Self::Send { return_id } => project
                .track(return_id)
                .map_or_else(|| "Send".to_owned(), |t| format!("Send → {}", t.name)),
            Self::Plugin { .. } => self
                .param_lane(track)
                .map_or_else(|| "Parameter".to_owned(), |p| p.name.clone()),
        }
    }

    fn color(self) -> egui::Color32 {
        match self {
            Self::Volume => egui::Color32::from_rgb(255, 196, 96),
            Self::Pan => egui::Color32::from_rgb(120, 214, 255),
            Self::Send { .. } => theme::role::MONITOR,
            Self::Plugin { .. } => PLUGIN_LANE_COLOR,
        }
    }

    fn lane(self, track: &daw_core::Track) -> &daw_core::AutomationLane {
        match self {
            Self::Volume => &track.volume_automation,
            Self::Pan => &track.pan_automation,
            Self::Send { return_id } => track
                .send_automation
                .iter()
                .find(|send| send.return_id == return_id)
                .map_or(&EMPTY_AUTOMATION_LANE, |send| &send.lane),
            Self::Plugin { slot, param_id } => {
                &track
                    .param_automation
                    .iter()
                    .find(|p| p.slot == slot && p.param_id == param_id)
                    .expect("lane checked to exist before draw")
                    .lane
            }
        }
    }

    fn lane_mut(self, track: &mut daw_core::Track) -> &mut daw_core::AutomationLane {
        match self {
            Self::Volume => &mut track.volume_automation,
            Self::Pan => &mut track.pan_automation,
            Self::Send { return_id } => {
                if let Some(index) = track
                    .send_automation
                    .iter()
                    .position(|send| send.return_id == return_id)
                {
                    return &mut track.send_automation[index].lane;
                }
                track.send_automation.push(daw_core::SendLane {
                    return_id,
                    lane: daw_core::AutomationLane::default(),
                });
                &mut track.send_automation.last_mut().unwrap().lane
            }
            Self::Plugin { slot, param_id } => {
                &mut track
                    .param_automation
                    .iter_mut()
                    .find(|p| p.slot == slot && p.param_id == param_id)
                    .expect("lane checked to exist before draw")
                    .lane
            }
        }
    }

    /// Lane height fraction (`0..=1`) for a parameter value.
    fn norm_of(self, value: f32) -> f32 {
        match self {
            Self::Volume => crate::mixer::gain_to_fader(value),
            Self::Pan => (value.clamp(-1.0, 1.0) + 1.0) * 0.5,
            Self::Send { .. } => value.clamp(0.0, 1.0),
            Self::Plugin { .. } => value.clamp(0.0, 1.0),
        }
    }

    fn value_from_norm(self, norm: f32) -> f32 {
        let norm = norm.clamp(0.0, 1.0);
        match self {
            Self::Volume => crate::mixer::fader_to_gain(norm),
            Self::Pan => {
                let pan = norm * 2.0 - 1.0;
                // Snap to center within 2 %.
                if pan.abs() < 0.02 { 0.0 } else { pan }
            }
            Self::Send { .. } | Self::Plugin { .. } => norm,
        }
    }

    /// `range` is the plug-in parameter's `(min, max, stepped)` for plug-in lanes.
    fn format(self, value: f32, range: (f64, f64, bool)) -> String {
        match self {
            Self::Volume => crate::mixer::format_db(value),
            Self::Pan => crate::mixer::format_pan(value),
            Self::Send { .. } => format!("{:.0}%", value.clamp(0.0, 1.0) * 100.0),
            Self::Plugin { .. } => {
                let (min, max, stepped) = range;
                let v = min + f64::from(value.clamp(0.0, 1.0)) * (max - min);
                if stepped || v.abs() >= 100.0 {
                    format!("{v:.0}")
                } else if v.abs() >= 10.0 {
                    format!("{v:.1}")
                } else {
                    format!("{v:.2}")
                }
            }
        }
    }

    fn range(self, track: &daw_core::Track) -> (f64, f64, bool) {
        match self {
            Self::Send { .. } => (0.0, 1.0, false),
            _ => self
                .param_lane(track)
                .map_or((0.0, 1.0, false), |p| (p.min, p.max, p.stepped)),
        }
    }

    /// The fader / knob value the lane falls back to.
    fn static_value(self, track: &daw_core::Track) -> f32 {
        match self {
            Self::Volume => track.volume,
            Self::Pan => track.pan,
            Self::Send { return_id } => track.send_level(return_id),
            Self::Plugin { .. } => 0.5,
        }
    }
}

/// A lane name cut to fit the automation chip.
fn chip_name(name: &str) -> String {
    let mut chars = name.chars();
    let short: String = chars.by_ref().take(8).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

/// An automation point or segment being dragged.
#[derive(Debug, Clone, Copy, PartialEq)]
struct AutoDrag {
    track_id: u64,
    param: AutoParam,
    index: usize,
    /// Alt+drag on a segment bends it: `(curve at the press, pointer y at the press)`.
    bend: Option<(f32, f32)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum TimelineDrag {
    None,
    ScrubbingRuler,
    LoopEdge {
        start: bool,
    },
    /// Shift+drag on the ruler: draws a new loop from `anchor` (snapped tick).
    LoopNew {
        anchor: u64,
    },
    Moving {
        track_id: u64,
        clip: SelectedClip,
        grab_offset_ticks: i64,
    },
    Trimming {
        track_id: u64,
        clip: SelectedClip,
        start: bool,
    },
    /// Dragging a marker flag along the ruler.
    Marker {
        id: u64,
    },
    /// Dragging an audio clip's fade-in (or fade-out) handle.
    Fade {
        track_id: u64,
        clip_id: u64,
        fade_out: bool,
    },
    /// Alt+drag inside an audio clip: slip the source window without moving the clip.
    Slip {
        track_id: u64,
        clip_id: u64,
        start_x: f32,
        start_offset_secs: f64,
    },
    /// Rubber-band selection across lanes (screen-space origin/current).
    Marquee {
        origin: egui::Pos2,
        current: egui::Pos2,
    },
}

/// Interactive Arrangement View state.
pub struct TimelineView {
    pub pixels_per_beat: f32,
    pub snap: GridDivision,
    drag: TimelineDrag,
    /// Warp markers snapshot at slip-drag start; each frame's markers are
    /// recomputed from it (see `daw_core::shifted_warp_markers`), so drag
    /// reversals stay lossless.
    slip_start_warp_markers: Vec<daw_core::WarpMarker>,
    last_ruler_seek: Option<u64>,
    menu_clip: Option<(u64, SelectedClip)>,
    /// Empty-lane right-click target: `(track_id, snapped tick)`.
    menu_lane: Option<(u64, u64)>,
    /// Every selected clip. Always contains the primary selection (the clip the piano
    /// roll edits) when there is one.
    pub(crate) selection: Vec<ClipRef>,
    /// Selection snapshot at marquee-drag start (Shift/Ctrl adds to it).
    marquee_base: Vec<ClipRef>,
    /// Take-pill rects from the previous frame (click targets), and the
    /// rects being collected for the next frame while painting.
    take_pill_rects: Vec<(u64, SelectedClip, egui::Rect)>,
    take_pill_rects_next: Vec<(u64, SelectedClip, egui::Rect)>,
    /// Open take-switcher menu for this clip, if any.
    take_menu: Option<(u64, SelectedClip)>,
    /// Tracks showing an automation lane over their clips, and which parameter.
    pub(crate) automation_lanes: HashMap<u64, Vec<AutoParam>>,
    /// Master automation sub-lane section under the tracks.
    pub(crate) show_master_automation: bool,
    pub(crate) master_auto_lanes: Vec<AutoParam>,
    /// Group track ids whose member tracks are folded away (folder view).
    pub(crate) collapsed_groups: HashSet<u64>,
    /// Track ids whose clip take-lanes are expanded vertically.
    pub(crate) expanded_takes: HashSet<u64>,
    /// Contextual hint for the status bar, set while hovering a clip.
    pub(crate) hover_hint: Option<&'static str>,
    /// Peaks of the audio take being recorded (drawn in the recording box).
    pub(crate) recording_peaks: Vec<f32>,
    /// Sample rate of the audio take being recorded.
    pub(crate) recording_sample_rate: u32,
    pub(crate) tempo_lane: TempoLane,
    auto_drag: Option<AutoDrag>,
    /// Automation right-click target: `(track_id, lane param, point index)`.
    auto_menu: Option<(u64, AutoParam, Option<usize>)>,
    /// Inline track rename: `(track_id, draft name, focus already requested)`.
    renaming: Option<(u64, String, bool)>,
    /// Inline clip rename: `(track_id, clip, draft name, focus already requested)`.
    clip_renaming: Option<(u64, SelectedClip, String, bool)>,
    /// Current peak level per track id (linear), drawn as a meter on each header.
    pub track_levels: HashMap<u64, f32>,
    /// Saved track templates offered by the "From template" menu (kept
    /// current by the app; see `track_templates`).
    pub track_templates: Vec<crate::track_templates::TemplateEntry>,
    /// Index into [`ROW_HEIGHTS`].
    row_height_index: usize,
    /// Track whose header is being dragged to a new position.
    track_drag: Option<u64>,
    /// Inline marker rename: `(marker_id, draft, focus already requested)`.
    marker_renaming: Option<(u64, String, bool)>,
    /// Ruler right-click target: `(marker under the pointer, snapped tick)`.
    ruler_menu: (Option<u64>, u64),
    pub(crate) file_drop_target: Option<(u64, u64)>,
    /// A sample-browser file drag is in flight (set by the app shell before
    /// the timeline draws, so drop lanes highlight during the drag).
    pub(crate) browser_file_dragging: bool,
    /// Pointer is below the last track lane: dropping imports onto a new
    /// track created at this snapped tick.
    pub(crate) file_drop_new_track_tick: Option<u64>,
    pub(crate) viewport_ticks: Option<(u64, u64)>,
    pub(crate) follow_playhead: bool,
    /// Automation points move/duplicate/delete along with their clips.
    pub(crate) auto_follow: bool,
    /// Live automation writing mode for fader/pan/plug-in drags while playing.
    pub auto_write_mode: AutoWriteMode,
    /// Touch release: how long the value glides back to the lane's
    /// underlying (or the control's pre-gesture) value, in milliseconds.
    /// `0` jumps back immediately.
    pub touch_return_ms: f32,
    pending_scroll_tick: Option<u64>,
    /// Lanes + ruler viewport, its left edge, and horizontal scroll from the previous
    /// frame, used to keep the tick under the mouse fixed while Ctrl+wheel zooming.
    zoom_anchor: Option<(egui::Rect, f32, f32)>,
    /// First track header's rect from the last frame (test positioning).
    #[cfg(test)]
    pub(crate) last_track_header_rect: Option<egui::Rect>,
    /// Per-track header rects from the last frame (test positioning).
    #[cfg(test)]
    pub(crate) last_track_header_rects: Vec<(u64, egui::Rect)>,
    /// Per-track lane rects from the last frame (test positioning).
    #[cfg(test)]
    pub(crate) last_lane_rects: Vec<(u64, egui::Rect)>,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            pixels_per_beat: 48.0,
            snap: GridDivision::Beat,
            drag: TimelineDrag::None,
            slip_start_warp_markers: Vec::new(),
            last_ruler_seek: None,
            menu_clip: None,
            menu_lane: None,
            selection: Vec::new(),
            marquee_base: Vec::new(),
            take_pill_rects: Vec::new(),
            take_pill_rects_next: Vec::new(),
            take_menu: None,
            automation_lanes: HashMap::new(),
            show_master_automation: false,
            master_auto_lanes: vec![AutoParam::Volume],
            collapsed_groups: HashSet::new(),
            expanded_takes: HashSet::new(),
            hover_hint: None,
            recording_peaks: Vec::new(),
            recording_sample_rate: 0,
            tempo_lane: TempoLane::default(),
            auto_drag: None,
            auto_menu: None,
            renaming: None,
            clip_renaming: None,
            track_levels: HashMap::new(),
            track_templates: Vec::new(),
            row_height_index: 1,
            track_drag: None,
            marker_renaming: None,
            ruler_menu: (None, 0),
            file_drop_target: None,
            browser_file_dragging: false,
            file_drop_new_track_tick: None,
            viewport_ticks: None,
            follow_playhead: false,
            auto_follow: true,
            auto_write_mode: AutoWriteMode::Read,
            touch_return_ms: 0.0,
            pending_scroll_tick: None,
            zoom_anchor: None,
            #[cfg(test)]
            last_track_header_rect: None,
            #[cfg(test)]
            last_track_header_rects: Vec::new(),
            #[cfg(test)]
            last_lane_rects: Vec::new(),
        }
    }
}

impl TimelineView {
    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some() || self.clip_renaming.is_some() || self.marker_renaming.is_some()
    }

    /// Clears per-track UI state (open automation lanes, active drags/menus) for a deleted track.
    pub(crate) fn clear_track_ui_state(&mut self, track_id: u64) {
        self.automation_lanes.remove(&track_id);
        if self.auto_drag.is_some_and(|d| d.track_id == track_id) {
            self.auto_drag = None;
        }
        if self.auto_menu.is_some_and(|(t, _, _)| t == track_id) {
            self.auto_menu = None;
        }
    }

    /// Closes one open automation lane on a track or the master bus.
    fn close_target_lane(&mut self, target: LaneTarget, param: AutoParam) {
        match target {
            LaneTarget::Track(track_id) => self.close_auto_lane(track_id, param),
            LaneTarget::Master => {
                self.master_auto_lanes.retain(|p| *p != param);
                if self.master_auto_lanes.is_empty() {
                    self.show_master_automation = false;
                }
            }
        }
    }

    /// Closes one open automation sub-lane on a track.
    pub(crate) fn close_auto_lane(&mut self, track_id: u64, param: AutoParam) {
        let mut remove_track = false;
        if let Some(params) = self.automation_lanes.get_mut(&track_id) {
            params.retain(|p| *p != param);
            remove_track = params.is_empty();
        }
        if remove_track {
            self.automation_lanes.remove(&track_id);
        }
    }

    /// Whether this track row is folded away inside a collapsed group.
    fn track_hidden(&self, project: &Project, idx: usize) -> bool {
        project.tracks[idx].output_bus.is_some_and(|gid| {
            gid != project.tracks[idx].id && self.collapsed_groups.contains(&gid)
        })
    }

    /// Resets transient per-project UI state when opening or creating a project.
    pub(crate) fn reset_project_state(&mut self) {
        self.drag = TimelineDrag::None;
        self.last_ruler_seek = None;
        self.menu_clip = None;
        self.menu_lane = None;
        self.selection.clear();
        self.automation_lanes.clear();
        self.show_master_automation = false;
        self.master_auto_lanes = vec![AutoParam::Volume];
        self.collapsed_groups.clear();
        self.expanded_takes.clear();
        self.auto_drag = None;
        self.auto_menu = None;
        self.renaming = None;
        self.clip_renaming = None;
        self.marker_renaming = None;
        self.track_drag = None;
        self.tempo_lane = TempoLane::default();
    }

    /// Renders the arrangement toolbar, pinned ruler, track gutter, and scrollable clip canvas.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        audio_cache: &AudioBufferCache,
        selected_track_id: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        editor_focus: &mut EditorFocus,
        playhead_tick: u64,
        total_display_bars: u32,
        recording_preview: Option<(u64, u64, u64)>,
    ) -> TimelineOutput {
        let mut out = TimelineOutput::default();
        let pane_top = ui.cursor().top();
        // Screen rect of the header of the clip being renamed, found while painting.
        let mut rename_rect: Option<egui::Rect> = None;
        let sig = project.transport.time_signature;
        let tempo = project.tempo_map();
        let ticks_per_beat = sig.ticks_per_beat().max(1);
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let snap_step = self.snap.ticks(sig);
        self.apply_wheel_zoom(ui, ticks_per_beat);
        self.sync_selection(project, *selected_track_id, *selected_clip);
        self.automation_lanes.retain(|id, params| {
            let Some(track) = project.track(*id) else {
                return false;
            };
            params.retain(|param| param.exists(project, track));
            !params.is_empty()
        });
        if self.auto_drag.is_some_and(|d| {
            !self
                .automation_lanes
                .get(&d.track_id)
                .is_some_and(|params| params.contains(&d.param))
        }) {
            self.auto_drag = None;
        }
        let mut actions: Vec<ClipAction> = Vec::new();

        let release = ui.input(|input| input.pointer.primary_released());
        if !release && !ui.input(|i| i.pointer.primary_down()) {
            self.drag = TimelineDrag::None;
            self.auto_drag = None;
            self.last_ruler_seek = None;
        }
        self.file_drop_target = None;
        self.file_drop_new_track_tick = None;
        self.hover_hint = None;

        // Toolbar row.
        let view_width = ui.available_width();
        ui.horizontal_wrapped(|ui| {
            if theme::editor_heading(ui, "Arrangement", *editor_focus == EditorFocus::Timeline)
                .clicked()
            {
                *editor_focus = EditorFocus::Timeline;
            }
            ui.add_space(6.0);

            let can_add_track = project.tracks.len() < MAX_TRACKS;
            // Ctrl+T works from any pane; the piano keys ignore Ctrl chords.
            let add_track_shortcut = can_add_track
                && crate::editor_shortcuts_allowed(ui.ctx())
                && !ui.ctx().text_edit_focused()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T));
            if ui
                .add_enabled(
                    can_add_track,
                    Button::new("Track")
                        .with_icon(Icon::Plus)
                        .small()
                        .tooltip(format!(
                            "Add a track ({})",
                            clipboard::shortcut_text(ui.ctx(), egui::Key::T)
                        )),
                )
                .on_disabled_hover_text(format!("Maximum {MAX_TRACKS} tracks reached"))
                .clicked()
                || add_track_shortcut
            {
                add_track(
                    project,
                    &mut out,
                    selected_track_id,
                    selected_clip,
                    editor_focus,
                );
            }

            let (template_button, ()) = ui
                .add_enabled_ui(can_add_track, |ui| {
                    let (response, _) = theme::menu_button(
                        ui,
                        Button::new("From Template")
                            .small()
                            .tooltip("Add a track from a saved track template"),
                        |ui| {
                            if self.track_templates.is_empty() {
                                ui.label(
                                    egui::RichText::new(
                                        "No templates yet. Right-click a track header and \
                                         choose “Save as Track Template”.",
                                    )
                                    .color(theme::palette::TEXT_MUTED),
                                );
                            }
                            for template in &self.track_templates {
                                if ui.button(&template.name).clicked() {
                                    out.add_template = Some(template.path.clone());
                                    ui.close();
                                }
                            }
                        },
                    );
                    (response, ())
                })
                .inner;
            if template_button.clicked() {
                out.refresh_templates = true;
            }

            if ui
                .add_enabled(
                    selected_track_id.is_some(),
                    Button::new("Clip").with_icon(Icon::Plus).small().tooltip(
                        "Create a 2-bar MIDI clip at the playhead (or double-click a lane)",
                    ),
                )
                .clicked()
                && let Some(tid) = *selected_track_id
            {
                let start_tick = snap_tick_floor(playhead_tick, snap_step);
                let len = 2 * ticks_per_bar;
                let clip_count = project.track(tid).map_or(0, |t| t.clips.len());
                if let Some(cid) =
                    project.add_clip(tid, format!("Clip {}", clip_count + 1), start_tick, len)
                {
                    *selected_clip = Some(SelectedClip::Midi(cid));
                    *editor_focus = EditorFocus::PianoRoll;
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                }
            }

            if ui
                .add_enabled(
                    selected_track_id.is_some(),
                    Button::new("Audio…")
                        .with_icon(Icon::Plus)
                        .small()
                        .tooltip("Import a WAV, FLAC, MP3, or OGG file onto the selected track"),
                )
                .clicked()
            {
                *editor_focus = EditorFocus::Timeline;
                out.open_audio_import_modal = true;
            }

            ui.add_space(10.0);
            theme::Dropdown::new(
                "arrangement_snap",
                match self.snap {
                    GridDivision::Bar => "Bar",
                    GridDivision::Beat => "Beat",
                    _ => "Off",
                },
            )
            .small()
            .width(62.0)
            .tooltip("Snap edits to the grid")
            .show(ui, |ui| {
                for (div, label) in [
                    (GridDivision::Bar, "Bar"),
                    (GridDivision::Beat, "Beat"),
                    (GridDivision::Off, "Off"),
                ] {
                    if ui.selectable_value(&mut self.snap, div, label).clicked() {
                        ui.close();
                    }
                }
            });
            ui.add_space(10.0);
            if ui
                .add(
                    Button::icon(Icon::Minus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom out (Ctrl+scroll)"),
                )
                .clicked()
            {
                self.pixels_per_beat = (self.pixels_per_beat / 1.25).clamp(0.01, 160.0);
            }
            if ui
                .add(
                    Button::icon(Icon::Plus)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Zoom in (Ctrl+scroll)"),
                )
                .clicked()
            {
                self.pixels_per_beat = (self.pixels_per_beat * 1.25).clamp(0.01, 160.0);
            }
            if ui
                .add(Button::icon(Icon::Fit).small().kind(Kind::Ghost).tooltip(
                    if self.selection.is_empty() {
                        "Fit the whole song"
                    } else {
                        "Fit the selected clips (deselect to fit the whole song)"
                    },
                ))
                .clicked()
            {
                let gutter = (view_width * 0.22).clamp(144.0, 190.0);
                let width = view_width - gutter - 6.0;
                let ticks_per_beat = sig.ticks_per_beat().max(1);
                match clipboard::group_span(project, &self.selection) {
                    Some((start, end)) if end > start => {
                        // Leave a little room on both sides of the selection.
                        let beats = (end - start) as f32 / ticks_per_beat as f32;
                        self.pixels_per_beat = (width * 0.9 / beats).clamp(0.01, 160.0);
                        let margin =
                            (width * 0.05 / self.pixels_per_beat * ticks_per_beat as f32) as u64;
                        self.pending_scroll_tick = Some(start.saturating_sub(margin));
                    }
                    _ => {
                        let beats =
                            total_display_bars.max(1) as f32 * f32::from(sig.numerator.max(1));
                        self.pixels_per_beat = (width / beats).clamp(0.01, 160.0);
                        self.pending_scroll_tick = Some(0);
                    }
                }
            }
            if ui
                .add(
                    Button::new("Follow")
                        .small()
                        .toggled(self.follow_playhead, role::ACCENT, OnStyle::Tint)
                        .tooltip("Scroll to keep the playhead in view while playing"),
                )
                .clicked()
            {
                self.follow_playhead = !self.follow_playhead;
            }
            if ui
                .add(
                    Button::new("Auto Follow")
                        .small()
                        .toggled(self.auto_follow, role::ACCENT, OnStyle::Tint)
                        .tooltip(
                            "Automation points move, duplicate, and delete along with their clips",
                        ),
                )
                .clicked()
            {
                self.auto_follow = !self.auto_follow;
            }
            theme::segmented_with_tips(
                ui,
                "auto_write_mode",
                &mut self.auto_write_mode,
                &[
                    (AutoWriteMode::Read, "Read"),
                    (AutoWriteMode::Touch, "Touch"),
                    (AutoWriteMode::Latch, "Latch"),
                ],
                &[
                    "Automation lanes play back as written",
                    "Write automation while dragging faders/knobs during playback; release ramps back",
                    "Write automation during playback and keep writing the held value after release, until stop",
                ],
                theme::Size::Small,
            );
            if self.auto_write_mode == AutoWriteMode::Touch {
                ui.add(
                    egui::DragValue::new(&mut self.touch_return_ms)
                        .range(0.0..=2_000.0)
                        .speed(5.0)
                        .suffix(" ms"),
                )
                .on_hover_text(
                    "Touch return time: how long a released control glides back to the \
                     automation underneath (or to where it was before you touched it)",
                );
            }
            if ui
                .add(
                    Button::new(format!("Rows {}", ["S", "M", "L"][self.row_height_index]))
                        .small()
                        .tooltip("Track height: click to cycle small, medium, and large"),
                )
                .clicked()
            {
                self.row_height_index = (self.row_height_index + 1) % ROW_HEIGHTS.len();
            }
            ui.add_space(10.0);
            let group_len = self.selection.len();
            let group = self.selection.clone();
            let label = if group_len > 1 {
                format!("Actions ({group_len})")
            } else {
                "Actions".to_owned()
            };
            theme::menu_button(ui, Button::new(label).small(), |ui| {
                ui.set_min_width(230.0);
                let action = if let (Some(track), Some(clip)) = (*selected_track_id, *selected_clip)
                {
                    clip_menu(
                        ui,
                        project,
                        audio_cache,
                        track,
                        clip,
                        playhead_tick,
                        snap_step,
                        &group,
                    )
                } else {
                    ui.weak("Select a clip to edit it.");
                    selected_track_id.and_then(|track| {
                        paste_menu_item(
                            ui,
                            track,
                            snap_tick_floor(playhead_tick, snap_step),
                            "Paste at Playhead",
                        )
                    })
                };
                ui.separator();
                let select_all = ui
                    .add(
                        egui::Button::new("Select All Clips")
                            .shortcut_text(clipboard::shortcut_text(ui.ctx(), egui::Key::A)),
                    )
                    .clicked();
                ui.separator();
                let loop_region = project.transport.loop_region;
                let loop_ok = loop_region.enabled && loop_region.is_valid();
                let mut section_action: Option<ClipAction> = None;
                for (label, section) in [
                    ("Insert Loop Length as Silence", ClipAction::InsertSilence),
                    ("Delete Loop Time (Ripple)", ClipAction::DeleteTime),
                    ("Duplicate Loop Section", ClipAction::DuplicateTime),
                ] {
                    if ui
                        .add_enabled(loop_ok, egui::Button::new(label))
                        .on_disabled_hover_text("Enable and set a loop region first")
                        .clicked()
                    {
                        section_action = Some(section);
                    }
                }
                if let Some(action) = action
                    .or(section_action)
                    .or(select_all.then_some(ClipAction::SelectAll))
                {
                    actions.push(action);
                    ui.close();
                }
            });
        });

        ui.add_space(4.0);

        // Markers get their own strip under the bar numbers.
        let ruler_height = if project.markers.is_empty() {
            24.0_f32
        } else {
            34.0
        } + if project.tempo_points.is_empty() {
            0.0
        } else {
            12.0
        };
        let lane_height = self.row_height();
        // Small rows put the name and buttons on one line.
        let compact_rows = lane_height < 50.0;
        let gutter_width = (ui.available_width() * 0.22).clamp(144.0, 190.0);

        let canvas_bars = total_display_bars.saturating_add(2).max(8);
        let canvas_ticks = u64::from(canvas_bars) * ticks_per_bar;
        let beats_per_bar = u32::from(sig.numerator.max(1));
        let canvas_beats = canvas_bars.saturating_mul(beats_per_bar);
        let label_stride = (44.0 / (self.pixels_per_beat * beats_per_bar as f32))
            .ceil()
            .max(1.0) as u32;
        let label_stride = label_stride.next_power_of_two();
        let beat_stride = if self.pixels_per_beat >= 10.0 {
            1
        } else {
            label_stride * beats_per_bar
        };
        let canvas_width = (canvas_beats as f32 * self.pixels_per_beat).max(400.0);
        let px_per_tick = self.pixels_per_beat / (ticks_per_beat as f32);

        // 1. Reserve pinned Header + Bar/Beat Ruler row ABOVE vertical scroll.
        let mut ruler_viewport_rect = egui::Rect::NOTHING;
        let mut ruler_resp_opt = None;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (spacer_rect, _) = ui
                .allocate_exact_size(egui::vec2(gutter_width, ruler_height), egui::Sense::hover());
            ui.painter()
                .rect_filled(spacer_rect, 0.0, egui::Color32::from_rgb(26, 30, 38));
            ui.painter().text(
                egui::pos2(spacer_rect.left() + 8.0, spacer_rect.center().y),
                egui::Align2::LEFT_CENTER,
                "TRACKS",
                egui::FontId::proportional(9.5),
                theme::palette::TEXT_FAINT,
            );
            let master_button = egui::Rect::from_center_size(
                egui::pos2(spacer_rect.right() - 84.0, spacer_rect.center().y),
                egui::vec2(54.0, 20.0),
            );
            if ui
                .put(
                    master_button,
                    Button::new("Master")
                        .small()
                        .toggled(
                            self.show_master_automation,
                            AutoParam::Volume.color(),
                            OnStyle::Tint,
                        )
                        .tooltip("Show master volume and master plug-in automation lanes"),
                )
                .clicked()
            {
                self.show_master_automation = !self.show_master_automation;
            }
            let tempo_button = egui::Rect::from_center_size(
                egui::pos2(spacer_rect.right() - 26.0, spacer_rect.center().y),
                egui::vec2(46.0, 20.0),
            );
            if ui
                .put(
                    tempo_button,
                    Button::new("Tempo")
                        .small()
                        .toggled(self.tempo_lane.visible, role::ACCENT, OnStyle::Tint)
                        .tooltip("Show the tempo changes lane"),
                )
                .clicked()
            {
                self.tempo_lane.visible = !self.tempo_lane.visible;
            }

            let ruler_w = ui.available_width().max(120.0);
            let (r_rect, r_resp) = ui.allocate_exact_size(
                egui::vec2(ruler_w, ruler_height),
                egui::Sense::click_and_drag(),
            );
            r_resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    "Arrangement ruler: click to move the playhead",
                )
            });
            ruler_viewport_rect = r_rect;
            ruler_resp_opt = Some(r_resp.on_hover_text(
                "Click or drag to move the playhead · drag a loop edge to resize the loop
Shift+drag: draw a new loop · right-click: add a marker (or press M)",
            ));
        });

        let tempo_response = self.tempo_lane.visible.then(|| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (name_rect, _) = ui.allocate_exact_size(
                    egui::vec2(gutter_width, tempo_lane::HEIGHT),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(name_rect, 0.0, theme::palette::BG0);
                ui.painter().text(
                    name_rect.left_center() + egui::vec2(8.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    "Tempo",
                    egui::FontId::proportional(11.0),
                    theme::palette::TEXT_MUTED,
                );
                ui.allocate_exact_size(
                    egui::vec2(ruler_viewport_rect.width(), tempo_lane::HEIGHT),
                    egui::Sense::click_and_drag(),
                )
                .1
                .on_hover_text(
                    "Double-click to add or edit a tempo change. Drag a point to move it.",
                )
            })
            .inner
        });

        // 2. Vertically scrollable Track Gutter + Horizontally scrollable Track Lanes.
        let mut h_scroll_x = 0.0_f32;
        let mut lanes_viewport = egui::Rect::NOTHING;
        let mut clip_has_focus = false;
        let mut lane_rects = Vec::with_capacity(project.tracks.len());
        #[cfg(test)]
        {
            self.last_track_header_rects.clear();
            self.last_lane_rects.clear();
        }
        let mut horizontal_scroll = egui::ScrollArea::horizontal()
            .id_salt("timeline_horizontal_scroll")
            .auto_shrink([false, false]);
        if let Some(tick) = self.pending_scroll_tick.take().or_else(|| {
            let (start, end) = self.viewport_ticks?;
            (self.follow_playhead
                && project.transport.playing
                && (playhead_tick < start || playhead_tick >= end))
                .then_some(playhead_tick)
        }) {
            horizontal_scroll =
                horizontal_scroll.horizontal_scroll_offset(tick as f32 * px_per_tick);
        }
        egui::ScrollArea::vertical()
            .id_salt("timeline_vertical_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // Left Track Gutter.
                    ui.vertical(|ui| {
                        ui.set_width(gutter_width);
                        ui.spacing_mut().item_spacing.y = 0.0;

                        let mut rows_origin = ui.cursor().left_top();
                        let mut move_request: Option<(u64, usize)> = None;
                        for idx in 0..project.tracks.len() {
                            if self.track_hidden(project, idx) {
                                continue;
                            }
                            let track_id = project.tracks[idx].id;
                            let track_name = project.tracks[idx].name.clone();
                            let muted = project.tracks[idx].muted;
                            let solo = project.tracks[idx].solo;
                            // Silent because another track is soloed (not muted itself).
                            let solo_silenced = !solo
                                && !muted
                                && !project.tracks[idx].is_return()
                                && project.tracks.iter().any(|t| t.solo && !t.is_return())
                                && !daw_core::Track::solo_audible(
                                    &project.tracks[idx],
                                    &project.tracks,
                                );
                            let armed = project.tracks[idx].armed;
                            let monitor = project.tracks[idx].monitor_input;
                            let accepts_clips = project.tracks[idx].accepts_clips();
                            let is_return = project.tracks[idx].is_return();
                            let accent = crate::track_accent_color(&project.tracks[idx]);
                            let is_selected = *selected_track_id == Some(track_id);

                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                egui::vec2(gutter_width, lane_height),
                                egui::Sense::click_and_drag(),
                            );
                            if idx == 0 {
                                rows_origin = row_rect.left_top();
                                #[cfg(test)]
                                {
                                    self.last_track_header_rect = Some(row_rect);
                                }
                            }
                            #[cfg(test)]
                            self.last_track_header_rects.push((track_id, row_rect));
                            if row_resp.drag_started() {
                                self.track_drag = Some(track_id);
                            }
                            row_resp.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::Button,
                                    true,
                                    is_selected,
                                    &track_name,
                                )
                            });
                            if row_resp.clicked() {
                                *selected_track_id = Some(track_id);
                                let still_valid = match *selected_clip {
                                    Some(SelectedClip::Midi(cid)) => {
                                        project.clip(track_id, cid).is_some()
                                    }
                                    Some(SelectedClip::Audio(cid)) => {
                                        project.audio_clip(track_id, cid).is_some()
                                    }
                                    None => false,
                                };
                                if !still_valid {
                                    *selected_clip = first_clip_on_track(project, track_id);
                                }
                                *editor_focus = EditorFocus::Timeline;
                            }
                            let track_count = project.tracks.len();
                            if row_resp.double_clicked() {
                                self.renaming = Some((track_id, track_name.clone(), false));
                            }
                            row_resp.context_menu(|ui| {
                                if ui
                                    .add(egui::Button::new("Rename Track").shortcut_text("F2"))
                                    .clicked()
                                {
                                    self.renaming = Some((track_id, track_name.clone(), false));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(
                                        track_count < MAX_TRACKS,
                                        egui::Button::new("Duplicate Track")
                                            .shortcut_text(crate::duplicate_track_shortcut(ui.ctx())),
                                    )
                                    .clicked()
                                {
                                    out.duplicate_track_id = Some(track_id);
                                    ui.close();
                                }
                                if ui
                                    .button("Save as Track Template")
                                    .on_hover_text(
                                        "Save this track's instrument, effects and mix settings \
                                         (no clips or automation) to reuse in any project",
                                    )
                                    .clicked()
                                {
                                    out.save_template_track_id = Some(track_id);
                                    ui.close();
                                }
                                if ui.add_enabled(idx > 0, egui::Button::new("Move Up")).clicked() {
                                    move_request = Some((track_id, idx - 1));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(idx + 1 < track_count, egui::Button::new("Move Down"))
                                    .clicked()
                                {
                                    move_request = Some((track_id, idx + 1));
                                    ui.close();
                                }
                                ui.separator();
                                let open: Vec<AutoParam> =
                                    self.automation_lanes.get(&track_id).cloned().unwrap_or_default();
                                let track = &project.tracks[idx];
                                let track_is_return = track.is_return();
                                let params: Vec<(AutoParam, String)> = AutoParam::all(project, track)
                                    .into_iter()
                                    .filter(|_| !track.is_frozen())
                                    .map(|p| (p, p.title(project, track)))
                                    .collect();
                                for (param, title) in params {
                                    if ui
                                        .add(egui::Button::selectable(
                                            open.contains(&param),
                                            format!("Show {title} Automation"),
                                        ))
                                        .clicked()
                                    {
                                        let lanes =
                                            self.automation_lanes.entry(track_id).or_default();
                                        if !lanes.contains(&param) {
                                            lanes.push(param);
                                        }
                                        ui.close();
                                    }
                                }
                                if ui.add_enabled(!open.is_empty(), egui::Button::new("Hide Automation")).clicked() {
                                    self.automation_lanes.remove(&track_id);
                                    ui.close();
                                }
                                if let Some(action) = crate::track_render::track_render_menu(ui, track, track_count) {
                                    out.track_render_action = Some(action);
                                    ui.close();
                                }
                                ui.separator();
                                ui.label(
                                    egui::RichText::new("Color")
                                        .size(11.0)
                                        .color(theme::palette::TEXT_MUTED),
                                );
                                if let Some(color) = crate::color_swatches(ui, project.tracks[idx].color) {
                                    project.tracks[idx].color = Some(color);
                                    out.discrete_edited = true;
                                    ui.close();
                                }
                                ui.separator();
                                // Mirror the model rule exactly: never the
                                // sole remaining track, the last non-return
                                // track, or the last Instrument-kind track.
                                let can_delete = project.tracks.len() > 1
                                    && !(project.tracks.iter().filter(|t| !t.is_return()).count() <= 1
                                        && !track_is_return
                                        || (project.tracks[idx].kind
                                            == daw_core::TrackKind::Instrument
                                            && project
                                                .tracks
                                                .iter()
                                                .filter(|t| t.kind == daw_core::TrackKind::Instrument)
                                                .count()
                                                <= 1));
                                if ui
                                    .add_enabled(can_delete, egui::Button::new("Delete Track"))
                                    .on_disabled_hover_text(
                                        "A project needs at least one instrument track",
                                    )
                                    .clicked()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    out.deleted_track_id = Some(track_id);
                                    ui.close();
                                }
                            });

                            let bg = if is_selected {
                                egui::Color32::from_rgb(40, 48, 62)
                            } else {
                                egui::Color32::from_rgb(28, 33, 42)
                            };
                            ui.painter().rect_filled(row_rect, 2.0, bg);
                            // Members of a group indent 10 px with the group's accent bar.
                            let (bar_left, bar_color) =
                                match project.tracks[idx].output_bus {
                                    Some(gid)
                                        if project
                                            .tracks
                                            .iter()
                                            .find(|t| t.id == gid)
                                            .is_some_and(|g| g.is_group()) =>
                                    {
                                        let group_accent = project
                                            .tracks
                                            .iter()
                                            .find(|t| t.id == gid)
                                            .map_or(accent, |g| crate::track_accent_color(g));
                                        (row_rect.left() + 10.0, group_accent)
                                    }
                                    _ => (row_rect.left(), accent),
                                };
                            ui.painter().rect_filled(
                                egui::Rect::from_min_max(
                                    egui::pos2(bar_left, row_rect.top()),
                                    egui::pos2(bar_left + 4.0, row_rect.bottom()),
                                ),
                                1.0,
                                bar_color,
                            );
                            ui.painter().rect_stroke(
                                row_rect,
                                2.0,
                                egui::Stroke::new(
                                    1.0,
                                    if is_selected {
                                        accent
                                    } else {
                                        egui::Color32::from_rgb(44, 50, 62)
                                    },
                                ),
                                egui::StrokeKind::Inside,
                            );
                            let level = self.track_levels.get(&track_id).copied().unwrap_or(0.0);
                            crate::mixer::paint_zoned_level(
                                ui.painter(),
                                egui::Rect::from_min_max(
                                    egui::pos2(row_rect.right() - 8.0, row_rect.top() + 6.0),
                                    egui::pos2(row_rect.right() - 5.0, row_rect.bottom() - 6.0),
                                ),
                                level,
                                true,
                            );

                            let inner_rect = egui::Rect::from_min_max(
                                egui::pos2(row_rect.left() + 8.0, row_rect.top() + 4.0),
                                egui::pos2(row_rect.right() - 12.0, row_rect.bottom() - 4.0),
                            );
                            let mut child =
                                ui.new_child(egui::UiBuilder::new().max_rect(inner_rect));
                            let header_body = |ui: &mut egui::Ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(3.0, 2.0);
                                ui.horizontal(|ui| {
                                    if compact_rows {
                                        ui.set_max_width((inner_rect.width() - 134.0).max(24.0));
                                    }
                                    let editing = self
                                        .renaming
                                        .as_ref()
                                        .is_some_and(|(id, _, _)| *id == track_id);
                                    if editing && let Some((_, draft, focused)) = self.renaming.as_mut() {
                                        let response = ui.add(
                                            egui::TextEdit::singleline(draft)
                                                .desired_width(ui.available_width() - 4.0)
                                                .hint_text("Track name"),
                                        );
                                        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
                                        if !*focused {
                                            response.request_focus();
                                            *focused = true;
                                        } else if response.lost_focus() || !response.has_focus() || cancel {
                                            let name = draft.trim().to_owned();
                                            if !cancel && !name.is_empty() && name != track_name {
                                                out.status = Some(format!("Renamed “{track_name}” to “{name}”"));
                                                project.tracks[idx].name = name;
                                                out.discrete_edited = true;
                                            }
                                            self.renaming = None;
                                        }
                                        return;
                                    }
                                    if project.tracks[idx].is_group()
                                        && project
                                            .tracks
                                            .iter()
                                            .any(|t| t.output_bus == Some(track_id))
                                    {
                                        let collapsed =
                                            self.collapsed_groups.contains(&track_id);
                                        if ui
                                            .add(
                                                Button::new(if collapsed { "▸" } else { "▾" })
                                                    .small()
                                                    .tooltip(if collapsed {
                                                        "Expand group members"
                                                    } else {
                                                        "Collapse group members"
                                                    }),
                                            )
                                            .clicked()
                                        {
                                            if collapsed {
                                                self.collapsed_groups.remove(&track_id);
                                            } else {
                                                self.collapsed_groups.insert(track_id);
                                            }
                                        }
                                    }
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&track_name)
                                                .strong()
                                                .color(if muted || solo_silenced {
                                                    theme::palette::TEXT_FAINT
                                                } else {
                                                    egui::Color32::from_rgb(224, 232, 242)
                                                }),
                                        )
                                        .selectable(false)
                                        .truncate(),
                                    )
                                    .on_hover_text(if solo_silenced {
                                        "Silent: another track is soloed
Double-click or press F2 to rename · right-click for track options"
                                    } else {
                                        "Double-click or press F2 to rename · right-click for track options"
                                    });
                                    // No hover-only delete ×: track deletion
                                    // lives in the header context menu, keeping
                                    // headers stable under pointer movement.
                                });
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = if compact_rows { 2.0 } else { 4.0 };
                                    let toggle = |text: &str, on: bool, color, style, tip: &str| {
                                        // R / In / A read as icons; M and S stay letters (the DAW convention).
                                        let btn = match text {
                                            "R" => Button::icon(Icon::Record),
                                            "In" => Button::icon(Icon::Monitor),
                                            "A" => Button::icon(Icon::Automation),
                                            _ => Button::new(text),
                                        }
                                            .min_width(if compact_rows { 18.0 } else { 26.0 })
                                            .toggled(on, color, style)
                                            .accessible_label(tip)
                                            .tooltip(tip);
                                        if compact_rows { btn.small() } else { btn }
                                    };
                                    if !accepts_clips {
                                        let (label, tip, color) = if is_return {
                                            (
                                                "RETURN",
                                                "Return track: fed by other tracks' sends",
                                                theme::role::MONITOR,
                                            )
                                        } else if project.tracks[idx].is_group() {
                                            (
                                                "GROUP",
                                                "Group bus: sums its member tracks",
                                                theme::role::ACCENT,
                                            )
                                        } else {
                                            (
                                                "FROZEN",
                                                "Frozen track: plays its rendered audio; unfreeze to edit",
                                                theme::palette::TEXT_MUTED,
                                            )
                                        };
                                        ui.label(
                                            egui::RichText::new(label)
                                                .size(10.0)
                                                .color(color),
                                        )
                                        .on_hover_text(tip);
                                    } else {
                                    if ui
                                        .add(toggle(
                                            "R",
                                            armed,
                                            role::RECORD,
                                            OnStyle::Solid,
                                            "Record arm: MIDI recording and live input go to this track",
                                        ))
                                        .clicked()
                                    {
                                        let alt = ui.input(|i| i.modifiers.alt);
                                        if alt {
                                            crate::recording::set_track_armed_exclusive(
                                                project, track_id, !armed,
                                            );
                                        } else {
                                            crate::recording::set_track_armed(
                                                project, track_id, !armed,
                                            );
                                        }
                                        out.discrete_edited = true;
                                    }
                                    if ui
                                        .add(toggle(
                                            "In",
                                            monitor,
                                            role::MONITOR,
                                            OnStyle::Tint,
                                            "Input monitoring: hear live MIDI through this track",
                                        ))
                                        .clicked()
                                    {
                                        project.tracks[idx].monitor_input = !monitor;
                                        out.discrete_edited = true;
                                    }
                                    }
                                    ui.add_space(if compact_rows { 2.0 } else { 4.0 });
                                    if ui
                                        .add(toggle("M", muted, role::MUTE, OnStyle::Solid, "Mute · Alt-click: unmute all"))
                                        .clicked()
                                    {
                                        let alt = ui.input(|i| i.modifiers.alt);
                                        out.commands.extend(crate::click_mute(project, track_id, alt));
                                        out.discrete_edited = true;
                                    }
                                    // Returns are not soloable: they follow the tracks feeding them.
                                    if !is_return && ui
                                        .add(toggle("S", solo, role::SOLO, OnStyle::Solid, "Solo · Alt-click: solo only this track"))
                                        .clicked()
                                    {
                                        let alt = ui.input(|i| i.modifiers.alt);
                                        out.commands.extend(crate::click_solo(project, track_id, alt));
                                        out.discrete_edited = true;
                                    }
                                    let shown = self.automation_lanes.contains_key(&track_id);
                                    let track = &project.tracks[idx];
                                    let reading = track.volume_automation.is_active()
                                        || track.pan_automation.is_active()
                                        || track.param_automation.iter().any(|p| p.lane.is_active());
                                    let a_tip = if reading {
                                        "Automation (in use): show or hide the automation lane"
                                    } else {
                                        "Automation: draw volume, pan, or plug-in parameter changes over this track's lane"
                                    };
                                    if ui
                                        .add(toggle("A", shown || reading, AutoParam::Volume.color(), if shown { OnStyle::Solid } else { OnStyle::Tint }, a_tip))
                                        .clicked()
                                    {
                                        if shown {
                                            self.automation_lanes.remove(&track_id);
                                        } else {
                                            self.automation_lanes
                                                .insert(track_id, vec![AutoParam::Volume]);
                                        }
                                    }
                                });
                            };
                            if compact_rows {
                                child.horizontal(header_body);
                            } else {
                                child.vertical(header_body);
                            }
                            // Automation sub-headers aligned with the sub-lane rows.
                            if !project.tracks[idx].is_frozen() {
                                let lane_params: Vec<AutoParam> = self
                                    .automation_lanes
                                    .get(&track_id)
                                    .cloned()
                                    .unwrap_or_default();
                                for (lane_pos, param) in lane_params.iter().enumerate() {
                                    let param = *param;
                                    let (rect, _) = ui.allocate_exact_size(
                                        egui::vec2(gutter_width, AUTO_LANE_HEIGHT),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        rect,
                                        2.0,
                                        egui::Color32::from_rgb(32, 38, 48),
                                    );
                                    // Render inside the rect allocated above;
                                    // allocating again would consume a second
                                    // AUTO_LANE_HEIGHT and misalign every row.
                                    let mut lane_ui = ui.new_child(
                                        egui::UiBuilder::new().max_rect(rect).layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                        ),
                                    );
                                    lane_ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 3.0;
                                            let title = param.title(project, &project.tracks[idx]);
                                            let mut chosen: Option<AutoParam> = None;
                                            theme::Dropdown::new(
                                                format!("auto_lane_{track_id}_{lane_pos}"),
                                                title,
                                            )
                                            .small()
                                            .width(74.0)
                                            .tooltip("Automation parameter for this lane")
                                            .show(ui, |ui| {
                                                for option in
                                                    AutoParam::all(project, &project.tracks[idx])
                                                {
                                                    if option != param
                                                        && lane_params.contains(&option)
                                                    {
                                                        continue;
                                                    }
                                                    if ui
                                                        .selectable_label(
                                                            option == param,
                                                            option
                                                                .title(project, &project.tracks[idx]),
                                                        )
                                                        .clicked()
                                                    {
                                                        chosen = Some(option);
                                                        ui.close();
                                                    }
                                                }
                                            });
                                            if let Some(next_param) = chosen
                                                && let Some(params) = self
                                                    .automation_lanes
                                                    .get_mut(&track_id)
                                                && let Some(slot) =
                                                    params.iter_mut().find(|p| **p == param)
                                            {
                                                *slot = next_param;
                                            }
                                            let enabled =
                                                param.lane(&project.tracks[idx]).enabled;
                                            if ui
                                                .add(
                                                    Button::new(if enabled {
                                                        "Read"
                                                    } else {
                                                        "Off"
                                                    })
                                                    .small()
                                                    .toggled(
                                                        enabled,
                                                        role::ACCENT,
                                                        OnStyle::Tint,
                                                    )
                                                    .tooltip(
                                                        "Read: the lane drives the track · Off: the fader / knob does",
                                                    ),
                                                )
                                                .clicked()
                                            {
                                                let lane =
                                                    param.lane_mut(&mut project.tracks[idx]);
                                                lane.enabled = !lane.enabled;
                                                out.sequence_dirty = true;
                                                out.discrete_edited = true;
                                            }
                                            if ui
                                                .add(
                                                    Button::icon(Icon::Plus)
                                                        .small()
                                                        .kind(Kind::Ghost)
                                                        .tooltip("Add automation lane"),
                                                )
                                                .clicked()
                                                && let Some(next_param) =
                                                    AutoParam::all(project, &project.tracks[idx])
                                                        .into_iter()
                                                        .find(|p| !lane_params.contains(p))
                                            {
                                                self.automation_lanes
                                                    .entry(track_id)
                                                    .or_default()
                                                    .push(next_param);
                                            }
                                            if ui
                                                .add(
                                                    Button::icon(Icon::Close)
                                                        .small()
                                                        .kind(Kind::Ghost)
                                                        .tooltip("Close this automation lane"),
                                                )
                                                .clicked()
                                            {
                                                self.close_auto_lane(track_id, param);
                                            }
                                    });
                                }
                            }
                            // Take-lane sub-headers aligned with the take rows.
                            if !project.tracks[idx].is_frozen()
                                && self.expanded_takes.contains(&track_id)
                            {
                                let take_count = project.tracks[idx]
                                    .clips
                                    .iter()
                                    .map(|c| c.takes.len())
                                    .chain(
                                        project.tracks[idx]
                                            .audio_clips
                                            .iter()
                                            .map(|c| c.takes.len()),
                                    )
                                    .max()
                                    .unwrap_or(0);
                                if take_count > 1 {
                                    for take_idx in 0..take_count {
                                        let (rect, _) = ui.allocate_exact_size(
                                            egui::vec2(gutter_width, TAKE_LANE_HEIGHT),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            rect,
                                            2.0,
                                            egui::Color32::from_rgb(32, 38, 48),
                                        );
                                        let mut lane_ui = ui.new_child(
                                            egui::UiBuilder::new().max_rect(rect).layout(
                                                egui::Layout::left_to_right(egui::Align::Center),
                                            ),
                                        );
                                        lane_ui.label(
                                            egui::RichText::new(format!(
                                                "Take {}",
                                                take_idx + 1
                                            ))
                                            .small()
                                            .color(theme::palette::TEXT_MUTED),
                                        );
                                        lane_ui.label(
                                            egui::RichText::new("drag to comp")
                                                .small()
                                                .color(theme::palette::TEXT_FAINT),
                                        );
                                    }
                                }
                            }
                        }

                        if let Some(drag_id) = self.track_drag {
                            let from = project.tracks.iter().position(|t| t.id == drag_id);
                            match (from, ui.ctx().pointer_latest_pos()) {
                                (Some(from), Some(pos)) => {
                                    let count = project.tracks.len();
                                    // Cumulative row starts (sub-lanes add height).
                                    let mut starts = Vec::with_capacity(count + 1);
                                    let mut acc = rows_origin.y;
                                    for (t_idx, t) in project.tracks.iter().enumerate() {
                                        starts.push(acc);
                                        if self.track_hidden(project, t_idx) {
                                            continue;
                                        }
                                        let extra = if t.is_frozen() {
                                            0.0
                                        } else {
                                            let takes_extra =
                                                if self.expanded_takes.contains(&t.id) {
                                                    let take_rows = t
                                                        .clips
                                                        .iter()
                                                        .map(|c| c.takes.len())
                                                        .chain(
                                                            t.audio_clips
                                                                .iter()
                                                                .map(|c| c.takes.len()),
                                                        )
                                                        .max()
                                                        .filter(|&n| n > 1)
                                                        .unwrap_or(0);
                                                    TAKE_LANE_HEIGHT * take_rows as f32
                                                } else {
                                                    0.0
                                                };
                                            AUTO_LANE_HEIGHT
                                                * self
                                                    .automation_lanes
                                                    .get(&t.id)
                                                    .map_or(0, Vec::len) as f32
                                                + takes_extra
                                        };
                                        acc += lane_height + extra;
                                    }
                                    starts.push(acc);
                                    let slot = starts
                                        .iter()
                                        .position(|&y| pos.y < y)
                                        .map_or(count, |i| i.saturating_sub(1))
                                        .min(count);
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                    if slot != from && slot != from + 1 {
                                        ui.painter().hline(
                                            rows_origin.x..=rows_origin.x + gutter_width,
                                            starts[slot],
                                            egui::Stroke::new(2.0, role::ACCENT),
                                        );
                                    }
                                    if !ui.input(|i| i.pointer.primary_down()) {
                                        self.track_drag = None;
                                        move_request = Some((drag_id, if slot > from { slot - 1 } else { slot }));
                                    }
                                }
                                _ => self.track_drag = None,
                            }
                        }
                        if let Some((id, to)) = move_request
                            && project.move_track(id, to)
                        {
                            out.discrete_edited = true;
                        }

                        if self.show_master_automation {
                            let (header_rect, _) = ui.allocate_exact_size(
                                egui::vec2(gutter_width, lane_height),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                header_rect,
                                0.0,
                                egui::Color32::from_rgb(30, 35, 44),
                            );
                            ui.painter().text(
                                header_rect.left_center() + egui::vec2(8.0, 0.0),
                                egui::Align2::LEFT_CENTER,
                                "MASTER",
                                egui::FontId::proportional(11.0),
                                theme::palette::TEXT,
                            );
                            let master_lanes = self.master_auto_lanes.clone();
                            for (lane_pos, param) in master_lanes.iter().enumerate() {
                                let param = *param;
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(gutter_width, AUTO_LANE_HEIGHT),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    rect,
                                    2.0,
                                    egui::Color32::from_rgb(28, 38, 46),
                                );
                                let mut lane_ui = ui.new_child(
                                    egui::UiBuilder::new().max_rect(rect).layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                    ),
                                );
                                lane_ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 3.0;
                                    let title = lane_title(project, LaneTarget::Master, param);
                                    let mut chosen: Option<AutoParam> = None;
                                    theme::Dropdown::new(
                                        format!("master_auto_lane_{lane_pos}"),
                                        title,
                                    )
                                    .small()
                                    .width(96.0)
                                    .tooltip("Master automation parameter for this lane")
                                    .show(ui, |ui| {
                                        for option in target_all(project, LaneTarget::Master) {
                                            if option != param && master_lanes.contains(&option) {
                                                continue;
                                            }
                                            if ui
                                                .selectable_label(
                                                    option == param,
                                                    lane_title(project, LaneTarget::Master, option),
                                                )
                                                .clicked()
                                            {
                                                chosen = Some(option);
                                                ui.close();
                                            }
                                        }
                                    });
                                    if let Some(next) = chosen
                                        && let Some(slot) =
                                            self.master_auto_lanes.iter_mut().find(|p| **p == param)
                                    {
                                        *slot = next;
                                    }
                                    let enabled = lane_ref(project, LaneTarget::Master, param)
                                        .is_some_and(|lane| lane.enabled);
                                    if ui
                                        .add(
                                            Button::new(if enabled { "Read" } else { "Off" })
                                                .small()
                                                .toggled(
                                                    enabled,
                                                    role::ACCENT,
                                                    OnStyle::Tint,
                                                )
                                                .tooltip(
                                                    "Read: the lane drives the master · Off: the fader / knob does",
                                                ),
                                        )
                                        .clicked()
                                        && let Some(lane) =
                                            lane_mut(project, LaneTarget::Master, param)
                                    {
                                        lane.enabled = !lane.enabled;
                                        out.sequence_dirty = true;
                                        out.discrete_edited = true;
                                    }
                                    if ui
                                        .add(
                                            Button::icon(Icon::Close)
                                                .small()
                                                .kind(Kind::Ghost)
                                                .tooltip("Close this master automation lane"),
                                        )
                                        .clicked()
                                    {
                                        self.close_target_lane(LaneTarget::Master, param);
                                    }
                                });
                            }
                        }

                        if project.tracks.len() < MAX_TRACKS {
                            ui.add_space(4.0);
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(gutter_width, 26.0),
                                egui::Sense::click(),
                            );
                            resp.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Button, true, "Add Track")
                            });
                            let resp = resp.on_hover_text(format!(
                                "Add a track ({})",
                                clipboard::shortcut_text(ui.ctx(), egui::Key::T)
                            ));
                            let hovered = resp.hovered();
                            let painter = ui.painter();
                            if hovered {
                                painter.rect_filled(rect, 2.0, egui::Color32::from_rgb(28, 33, 42));
                            }
                            painter.rect_stroke(
                                rect,
                                2.0,
                                egui::Stroke::new(
                                    1.0,
                                    if hovered {
                                        role::ACCENT.gamma_multiply(0.7)
                                    } else {
                                        egui::Color32::from_rgb(40, 46, 58)
                                    },
                                ),
                                egui::StrokeKind::Inside,
                            );
                            painter.text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "+  Add Track",
                                egui::FontId::proportional(12.0),
                                if hovered {
                                    theme::palette::TEXT
                                } else {
                                    theme::palette::TEXT_MUTED
                                },
                            );
                            if resp.clicked() {
                                add_track(
                                    project,
                                    &mut out,
                                    selected_track_id,
                                    selected_clip,
                                    editor_focus,
                                );
                            }
                        }
                    });

                    // Right Horizontally Scrollable Track Lanes.
                    let h_out = horizontal_scroll.show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;

                            let mut lanes_top = None;
                            let mut lanes_bottom = 0.0_f32;
                            let mut lanes_left = 0.0_f32;
                            let mut lanes_right = 0.0_f32;

                            for track_idx in 0..project.tracks.len() {
                                if self.track_hidden(project, track_idx) {
                                    continue;
                                }
                                let track_id = project.tracks[track_idx].id;
                                let is_track_selected = *selected_track_id == Some(track_id);
                                // Muted, or silent because another track is soloed.
                                let track_muted = project.tracks[track_idx].muted
                                    || (!project.tracks[track_idx].solo
                                        && !project.tracks[track_idx].is_return()
                                        && project.tracks.iter().any(|t| t.solo && !t.is_return())
                                        && !daw_core::Track::solo_audible(
                                            &project.tracks[track_idx],
                                            &project.tracks,
                                        ));

                                let (lane_rect, lane_resp) = ui.allocate_exact_size(
                                    egui::vec2(canvas_width, lane_height),
                                    egui::Sense::click_and_drag(),
                                );
                                let lane_label = format!("{} lane", project.tracks[track_idx].name);
                                lane_resp.widget_info(|| {
                                    egui::WidgetInfo::labeled(egui::Role::Group, true, &lane_label)
                                });
                                if lanes_top.is_none() {
                                    lanes_top = Some(lane_rect.top());
                                    lanes_left = lane_rect.left();
                                    lanes_right = lane_rect.right();
                                }
                                lanes_bottom = lane_rect.bottom();
                                lane_rects.push((
                                    track_id,
                                    lane_rect,
                                    lane_rect.intersect(ui.clip_rect()),
                                ));
                                #[cfg(test)]
                                self.last_lane_rects.push((track_id, lane_rect));

                                // An open automation lane takes the lane's mouse input.
                                let frozen = project.tracks[track_idx].is_frozen();
                                // Hover cursor over MIDI & audio clip bodies / resize edges.
                                let hovered_clip = lane_resp.hover_pos().filter(|_| !frozen).and_then(|pos| {
                                    find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    )
                                });
                                if let Some((hit, _, _)) = hovered_clip {
                                    self.hover_hint = Some(match hit {
                                        SelectedClip::Audio(_) => {
                                            "Drag: Move · Edges: Trim · Alt+Drag: Slip · Dots: Fade · 0: Mute"
                                        }
                                        SelectedClip::Midi(_) => {
                                            "Drag: Move · Edges: Trim · Double-click: Edit · 0: Mute"
                                        }
                                    });
                                }
                                if let Some((_, _, edge)) = hovered_clip {
                                    ui.ctx().set_cursor_icon(if edge.is_some() {
                                        egui::CursorIcon::ResizeHorizontal
                                    } else {
                                        egui::CursorIcon::Grab
                                    });
                                }

                                // Clip click / double-click / drag / right-click.
                                // Ctrl/Cmd or Shift adds to / removes from the selection.
                                let additive =
                                    ui.input(|i| i.modifiers.command || i.modifiers.shift);
                                if frozen {
                                    if lane_resp.clicked() || lane_resp.secondary_clicked() {
                                        *selected_track_id = Some(track_id);
                                        *selected_clip = None;
                                        *editor_focus = EditorFocus::Timeline;
                                        self.selection.clear();
                                    }
                                    if lane_resp.double_clicked() {
                                        out.status = Some("Unfreeze the track to edit its clips".to_owned());
                                    }
                                    lane_resp.clone().on_hover_text("Unfreeze the track to edit its clips");
                                    lane_resp.context_menu(|ui| {
                                        if ui.button("Unfreeze Track").clicked() {
                                            out.track_render_action = Some(crate::track_render::TrackRenderAction::Unfreeze(track_id));
                                            ui.close();
                                        }
                                    });
                                } else if lane_resp.secondary_clicked()
                                    && let Some(pos) = lane_resp.hover_pos()
                                    && let Some(&(pill_track, pill_clip, _)) = self
                                        .take_pill_rects
                                        .iter()
                                        .find(|(_, _, rect)| rect.contains(pos))
                                {
                                    *selected_track_id = Some(pill_track);
                                    *selected_clip = Some(pill_clip);
                                    self.selection = vec![(pill_track, pill_clip)];
                                    self.take_menu = Some((pill_track, pill_clip));
                                } else if lane_resp.drag_started()
                                    && let Some(pos) = ui
                                        .input(|i| i.pointer.press_origin())
                                        .or_else(|| lane_resp.interact_pointer_pos())
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    ui.ctx().memory_mut(|m| m.stop_text_input());
                                    *selected_track_id = Some(track_id);
                                    if let Some(&(pill_track, pill_clip, _)) = self
                                        .take_pill_rects
                                        .iter()
                                        .find(|(_, _, rect)| rect.contains(pos))
                                    {
                                        *selected_track_id = Some(pill_track);
                                        *selected_clip = Some(pill_clip);
                                        self.selection = vec![(pill_track, pill_clip)];
                                        // Left-click toggles vertical take lanes;
                                        // right-click opens the quick switcher.
                                        if self.expanded_takes.contains(&pill_track) {
                                            self.expanded_takes.remove(&pill_track);
                                        } else {
                                            self.expanded_takes.insert(pill_track);
                                        }
                                    } else if let Some((clip_id, fade_out)) = fade_handle_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    ) {
                                        let hit = SelectedClip::Audio(clip_id);
                                        self.selection = vec![(track_id, hit)];
                                        *selected_clip = Some(hit);
                                        self.drag = TimelineDrag::Fade {
                                            track_id,
                                            clip_id,
                                            fade_out,
                                        };
                                    } else if let Some((hit, cstart, is_resize)) = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    ) {
                                        if !self.selection.contains(&(track_id, hit)) {
                                            if additive {
                                                self.selection.push((track_id, hit));
                                            } else {
                                                self.selection = vec![(track_id, hit)];
                                            }
                                        }
                                        *selected_clip = Some(hit);
                                        let pointer_tick =
                                            pointer_tick(pos, lane_rect, px_per_tick);
                                        let slip = match hit {
                                            SelectedClip::Audio(cid)
                                                if ui.input(|i| i.modifiers.alt)
                                                    && is_resize.is_none() =>
                                            {
                                                project.audio_clip(track_id, cid).map(|ac| {
                                                    TimelineDrag::Slip {
                                                        track_id,
                                                        clip_id: cid,
                                                        start_x: pos.x,
                                                        start_offset_secs: ac.offset_secs,
                                                    }
                                                })
                                            }
                                            _ => None,
                                        };
                                        self.drag = slip.unwrap_or(match is_resize {
                                            Some(start) => TimelineDrag::Trimming {
                                                track_id,
                                                clip: hit,
                                                start,
                                            },
                                            None => TimelineDrag::Moving {
                                                track_id,
                                                clip: hit,
                                                grab_offset_ticks: pointer_tick as i64
                                                    - cstart as i64,
                                            },
                                        });
                                        if let TimelineDrag::Slip {
                                            track_id: slip_track,
                                            clip_id: slip_clip,
                                            ..
                                        } = self.drag
                                        {
                                            self.slip_start_warp_markers = project
                                                .audio_clip(slip_track, slip_clip)
                                                .map_or_default(|ac| ac.warp_markers.clone());
                                        }
                                    } else {
                                        // Empty-lane drag: rubber-band (marquee)
                                        // selection across lanes. Shift/Ctrl
                                        // adds to the pre-drag selection.
                                        self.marquee_base = if additive {
                                            self.selection.clone()
                                        } else {
                                            Vec::new()
                                        };
                                        if !additive {
                                            self.selection.clear();
                                        }
                                        self.drag = TimelineDrag::Marquee {
                                            origin: pos,
                                            current: pos,
                                        };
                                    }
                                } else if lane_resp.double_clicked()
                                    && let Some(pos) = lane_resp.interact_pointer_pos()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    ui.ctx().memory_mut(|m| m.stop_text_input());
                                    *selected_track_id = Some(track_id);
                                    if let Some((hit, _, _)) = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    ) {
                                        *selected_clip = Some(hit);
                                        // Double-click the name strip to rename; the body opens
                                        // the editor.
                                        let on_header = hit.bounds(project, track_id).is_some_and(
                                            |(start, len)| {
                                                let r = clip_rect(lane_rect, start, len, px_per_tick);
                                                pos.y <= r.top() + CLIP_HEADER_HEIGHT
                                            },
                                        );
                                        if on_header {
                                            self.start_clip_rename(project, track_id, hit);
                                        } else {
                                            out.open_clip_editor = true;
                                        }
                                    } else {
                                        let raw_tick = ((pos.x - lane_rect.left()).max(0.0)
                                            / px_per_tick)
                                            .round()
                                            as u64;
                                        let start_tick = snap_tick_floor(raw_tick, snap_step);
                                        let clip_num = project.tracks[track_idx].clips.len() + 1;
                                        if let Some(cid) = project.add_clip(
                                            track_id,
                                            format!("Clip {clip_num}"),
                                            start_tick,
                                            2 * ticks_per_bar,
                                        ) {
                                            *selected_clip = Some(SelectedClip::Midi(cid));
                                            out.sequence_dirty = true;
                                            out.discrete_edited = true;
                                            out.open_clip_editor = true;
                                        }
                                    }
                                } else if lane_resp.clicked()
                                    && let Some(pos) = lane_resp.interact_pointer_pos()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    ui.ctx().memory_mut(|m| m.stop_text_input());
                                    let hit = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    )
                                    .map(|(hit, _, _)| (track_id, hit));
                                    match hit {
                                        Some(entry) if additive => {
                                            if let Some(index) =
                                                self.selection.iter().position(|e| *e == entry)
                                            {
                                                self.selection.remove(index);
                                                let primary = self.selection.last().copied();
                                                *selected_track_id =
                                                    Some(primary.map_or(track_id, |e| e.0));
                                                *selected_clip = primary.map(|e| e.1);
                                            } else {
                                                self.selection.push(entry);
                                                *selected_track_id = Some(track_id);
                                                *selected_clip = Some(entry.1);
                                            }
                                        }
                                        Some(entry) => {
                                            self.selection = vec![entry];
                                            *selected_track_id = Some(track_id);
                                            *selected_clip = Some(entry.1);
                                        }
                                        None => {
                                            *selected_track_id = Some(track_id);
                                            if !additive {
                                                self.selection.clear();
                                                *selected_clip = None;
                                            }
                                        }
                                    }
                                } else if lane_resp.secondary_clicked()
                                    && let Some(pos) = lane_resp.interact_pointer_pos()
                                {
                                    *editor_focus = EditorFocus::Timeline;
                                    ui.ctx().memory_mut(|m| m.stop_text_input());
                                    *selected_track_id = Some(track_id);
                                    self.menu_clip = find_any_clip_hit(
                                        &project.tracks[track_idx],
                                        lane_rect,
                                        px_per_tick,
                                        pos,
                                    )
                                    .map(|(hit, _, _)| (track_id, hit));
                                    self.menu_lane = None;
                                    if let Some((_, clip)) = self.menu_clip {
                                        if !self.selection.contains(&(track_id, clip)) {
                                            self.selection = vec![(track_id, clip)];
                                        }
                                        *selected_clip = Some(clip);
                                    } else {
                                        let tick = snap_tick_floor(
                                            pointer_tick(pos, lane_rect, px_per_tick),
                                            snap_step,
                                        );
                                        self.menu_lane = Some((track_id, tick));
                                    }
                                }

                                if let Some((owner, clip)) = self.menu_clip
                                    && owner == track_id
                                    && !frozen
                                {
                                    let group = self.selection.clone();
                                    lane_resp.context_menu(|ui| {
                                        if let Some(action) = clip_menu(
                                            ui,
                                            project,
                                            audio_cache,
                                            track_id,
                                            clip,
                                            playhead_tick,
                                            snap_step,
                                            &group,
                                        ) {
                                            actions.push(action);
                                        }
                                    });
                                } else if let Some((owner, tick)) = self.menu_lane
                                    && owner == track_id
                                    && !frozen
                                {
                                    lane_resp.context_menu(|ui| {
                                        if ui.button("New MIDI Clip Here").clicked() {
                                            actions.push(ClipAction::NewClip {
                                                track: track_id,
                                                tick,
                                            });
                                            ui.close();
                                        }
                                        if let Some(action) =
                                            paste_menu_item(ui, track_id, tick, "Paste Here")
                                        {
                                            actions.push(action);
                                            ui.close();
                                        }
                                    });
                                }

                                // Paint lane background & bar/beat lines.
                                let lp = ui.painter_at(lane_rect);
                                // Lanes sit below the panel surface so clips, not chrome, stand out.
                                let lane_bg = if is_track_selected {
                                    egui::Color32::from_rgb(24, 29, 38)
                                } else if track_idx % 2 == 1 {
                                    // Subtle zebra striping on odd lanes.
                                    egui::Color32::from_rgb(19, 22, 30)
                                } else {
                                    LANE_BG
                                };
                                lp.rect_filled(lane_rect, 0.0, lane_bg);
                                // Zebra bar shading (theme tokens).
                                for beat in visible_beats(
                                    lane_rect.left(),
                                    lp.clip_rect(),
                                    self.pixels_per_beat,
                                    canvas_beats,
                                    beat_stride,
                                ) {
                                    let x = lane_rect.left() + (beat as f32) * self.pixels_per_beat;
                                    let is_bar = beat.is_multiple_of(beats_per_bar);
                                    if is_bar {
                                        let bar_idx = beat / beats_per_bar.max(1);
                                        let x1 = (x + beats_per_bar as f32
                                            * self.pixels_per_beat)
                                            .min(lane_rect.right());
                                        lp.rect_filled(
                                            egui::Rect::from_min_max(
                                                egui::pos2(x, lane_rect.top()),
                                                egui::pos2(x1, lane_rect.bottom()),
                                            ),
                                            0.0,
                                            if bar_idx.is_multiple_of(2) {
                                                theme::palette::CANVAS.gamma_multiply(0.55)
                                            } else {
                                                theme::palette::CANVAS_ALT.gamma_multiply(0.55)
                                            },
                                        );
                                    }
                                    lp.line_segment(
                                        [
                                            egui::pos2(x, lane_rect.top()),
                                            egui::pos2(x, lane_rect.bottom()),
                                        ],
                                        egui::Stroke::new(
                                            1.0,
                                            if is_bar {
                                                egui::Color32::from_rgb(48, 56, 70)
                                            } else {
                                                egui::Color32::from_rgb(31, 36, 46)
                                            },
                                        ),
                                    );
                                }
                                lp.line_segment(
                                    [
                                        egui::pos2(lane_rect.left(), lane_rect.bottom()),
                                        egui::pos2(lane_rect.right(), lane_rect.bottom()),
                                    ],
                                    egui::Stroke::new(1.0, egui::Color32::from_rgb(40, 46, 58)),
                                );

                                let track_accent = crate::track_accent_color(&project.tracks[track_idx]);
                                if let Some(clip) = &project.tracks[track_idx].frozen {
                                    let cr = clip_rect(lane_rect, clip.start_tick, clip.length_ticks, px_per_tick);
                                    let decoded = audio_cache.get_cached(Path::new(&clip.file_path));
                                    let fill = if decoded.is_some() {
                                        clip_fill(track_accent, is_track_selected)
                                    } else {
                                        egui::Color32::from_rgb(94, 44, 52)
                                    };
                                    lp.rect_filled(cr, 4.0, fill);
                                    let label = if decoded.is_some() { "Frozen" } else { "Frozen · audio unavailable" };
                                    lp.text(cr.min + egui::vec2(6.0, 3.0), egui::Align2::LEFT_TOP, label,
                                        egui::FontId::proportional(11.0), egui::Color32::WHITE);
                                    if let Some(buffer) = decoded {
                                        let mut waveform = cr.shrink(4.0);
                                        waveform.min.y += 12.0;
                                        draw_arranged_waveform(&lp, waveform, buffer, clip, &tempo, track_accent);
                                    }
                                    continue;
                                }
                                // Collapsed group: translucent silhouettes of member clips.
                                if project.tracks[track_idx].is_group()
                                    && self.collapsed_groups.contains(&track_id)
                                {
                                    for member in project.tracks.iter().filter(|t| {
                                        t.output_bus == Some(track_id)
                                    }) {
                                        let member_accent =
                                            crate::track_accent_color(member);
                                        for clip in member
                                            .clips
                                            .iter()
                                            .map(|c| (c.start_tick, c.length_ticks))
                                            .chain(
                                                member.audio_clips.iter().map(|c| {
                                                    (c.start_tick, c.length_ticks)
                                                }),
                                            )
                                        {
                                            let cr = clip_rect(
                                                lane_rect,
                                                clip.0,
                                                clip.1,
                                                px_per_tick,
                                            );
                                            lp.rect_filled(
                                                cr.shrink(1.0),
                                                3.0,
                                                member_accent.gamma_multiply(0.32),
                                            );
                                        }
                                    }
                                }
                                // Paint MIDI clips in this track.
                                for clip in &project.tracks[track_idx].clips {
                                    let cr = clip_rect(
                                        lane_rect,
                                        clip.start_tick,
                                        clip.length_ticks,
                                        px_per_tick,
                                    );
                                    let selected = self
                                        .selection
                                        .contains(&(track_id, SelectedClip::Midi(clip.id)));
                                    let (_, focused) = register_clip(
                                        ui,
                                        cr,
                                        track_id,
                                        SelectedClip::Midi(clip.id),
                                        &clip.name,
                                        selected_track_id,
                                        selected_clip,
                                        editor_focus,
                                        &mut clip_has_focus,
                                    );
                                    // Off-screen clips stay registered (keyboard focus, screen
                                    // readers) but are not painted.
                                    if !cr.intersects(lp.clip_rect())
                                        && !self.clip_renaming.as_ref().is_some_and(|r| {
                                            (r.0, r.1) == (track_id, SelectedClip::Midi(clip.id))
                                        })
                                    {
                                        continue;
                                    }
                                    let clip_accent = crate::clip_accent_color(
                                        &project.tracks[track_idx],
                                        clip.color,
                                    );
                                    let fill = if track_muted || clip.muted {
                                        egui::Color32::from_rgb(66, 72, 82)
                                    } else {
                                        clip_fill(clip_accent, selected)
                                    };
                                    lp.rect_filled(cr, 4.0, fill);
                                    if clip.muted {
                                        // Diagonal hatch marks muted clips.
                                        let mut x = cr.left() + 6.0;
                                        while x < cr.right() - 4.0 {
                                            lp.line_segment(
                                                [
                                                    egui::pos2(x, cr.bottom() - 3.0),
                                                    egui::pos2(x + 8.0, cr.top() + 3.0),
                                                ],
                                                egui::Stroke::new(
                                                    1.0,
                                                    egui::Color32::from_rgba_unmultiplied(
                                                        200, 205, 215, 70,
                                                    ),
                                                ),
                                            );
                                            x += 14.0;
                                        }
                                    }
                                    // Track identity left accent bar.
                                    lp.rect_filled(
                                        egui::Rect::from_min_max(
                                            cr.min,
                                            egui::pos2(
                                                (cr.left() + 3.0).min(cr.right()),
                                                cr.bottom(),
                                            ),
                                        ),
                                        1.0,
                                        clip_accent.gamma_multiply(if clip.muted { 0.4 } else { 1.0 }),
                                    );
                                    lp.rect_stroke(
                                        cr,
                                        4.0,
                                        egui::Stroke::new(
                                            if focused {
                                                2.5
                                            } else if selected {
                                                2.0
                                            } else {
                                                1.0
                                            },
                                            if focused {
                                                theme::role::FOCUS
                                            } else {
                                                clip_outline(clip_accent, selected)
                                            },
                                        ),
                                        egui::StrokeKind::Inside,
                                    );

                                    let header_h = CLIP_HEADER_HEIGHT;
                                    let header_rect = egui::Rect::from_min_max(
                                        cr.min,
                                        egui::pos2(
                                            cr.right(),
                                            (cr.top() + header_h).min(cr.bottom()),
                                        ),
                                    );
                                    lp.rect_filled(
                                        header_rect,
                                        CLIP_HEADER_RADIUS,
                                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 56),
                                    );
                                    if self.clip_renaming.as_ref().is_some_and(|r| {
                                        (r.0, r.1) == (track_id, SelectedClip::Midi(clip.id))
                                    }) {
                                        rename_rect = Some(header_rect.intersect(lp.clip_rect()));
                                    }
                                    lp.with_clip_rect(header_rect).text(
                                        egui::pos2(cr.left() + 6.0, cr.top() + 2.0),
                                        egui::Align2::LEFT_TOP,
                                        format!(
                                            "{}MIDI · {}",
                                            if clip.muted { "[Muted] " } else { "" },
                                            clip.name
                                        ),
                                        egui::FontId::proportional(11.0),
                                        egui::Color32::WHITE,
                                    );
                                    if clip.takes.len() > 1 {
                                        let rect = paint_take_pill(
                                            &lp,
                                            cr,
                                            clip.takes.len(),
                                            clip.active_take,
                                        );
                                        self.take_pill_rects_next
                                            .push((track_id, SelectedClip::Midi(clip.id), rect));
                                    }

                                    let preview_rect = egui::Rect::from_min_max(
                                        egui::pos2(cr.left() + 2.0, cr.top() + header_h + 2.0),
                                        egui::pos2(cr.right() - 2.0, cr.bottom() - 3.0),
                                    );
                                    if preview_rect.height() > 4.0 && !clip.notes.is_empty() {
                                        let (min_p, max_p) = clip
                                            .notes
                                            .iter()
                                            .fold((127_u8, 0_u8), |(lo, hi), n| {
                                                (lo.min(n.pitch), hi.max(n.pitch))
                                            });
                                        let span = f32::from((max_p.saturating_sub(min_p)).max(12));
                                        let clip_len_f = clip.length_ticks.max(1) as f32;
                                        let pp = lp.with_clip_rect(preview_rect);
                                        let draw_note = |start_t: u64, end_t: u64, pitch: u8| {
                                            let x0 = preview_rect.left()
                                                + preview_rect.width()
                                                    * (start_t as f32 / clip_len_f);
                                            let x1 = (preview_rect.left()
                                                + preview_rect.width()
                                                    * (end_t as f32 / clip_len_f))
                                                .max(x0 + 2.0);
                                            let norm_y =
                                                1.0 - (f32::from(pitch - min_p) / span);
                                            let y = preview_rect.top()
                                                + norm_y * (preview_rect.height() - 2.0);
                                            pp.line_segment(
                                                [egui::pos2(x0, y), egui::pos2(x1, y)],
                                                egui::Stroke::new(
                                                    2.0,
                                                    lerp_color(
                                                        track_accent,
                                                        egui::Color32::WHITE,
                                                        0.72,
                                                    ),
                                                ),
                                            );
                                        };
                                        if clip.looped {
                                            let cycle = clip.loop_cycle_ticks().max(1);
                                            for n in &clip.notes {
                                                if n.start_tick >= cycle {
                                                    continue;
                                                }
                                                let mut iter_start = 0_u64;
                                                let mut painted = 0_u64;
                                                while iter_start < clip.length_ticks
                                                    && painted
                                                        < daw_core::MAX_LOOP_ITERATIONS_PER_CLIP
                                                {
                                                    let s = iter_start + n.start_tick;
                                                    let e = (s + n.duration_ticks)
                                                        .min(iter_start + cycle)
                                                        .min(clip.length_ticks);
                                                    if e > s {
                                                        draw_note(s, e, n.pitch);
                                                    }
                                                    iter_start = iter_start.saturating_add(cycle);
                                                    painted += 1;
                                                }
                                            }
                                        } else {
                                            for n in &clip.notes {
                                                if n.start_tick >= clip.length_ticks {
                                                    continue;
                                                }
                                                let end_t = (n.start_tick + n.duration_ticks)
                                                    .min(clip.length_ticks);
                                                draw_note(n.start_tick, end_t, n.pitch);
                                            }
                                        }
                                    }
                                    if clip.looped {
                                        paint_loop_dividers(
                                            &lp,
                                            cr,
                                            clip.length_ticks,
                                            clip.loop_cycle_ticks(),
                                        );
                                    }
                                    if selected
                                        || hovered_clip.is_some_and(|(hit, _, _)| {
                                            hit == SelectedClip::Midi(clip.id)
                                        })
                                    {
                                        paint_clip_trim_handle(&lp, cr);
                                    }
                                }

                                // Paint Audio clips in this track (with downsampled peak waveforms).
                                for ac in &project.tracks[track_idx].audio_clips {
                                    let cr = clip_rect(
                                        lane_rect,
                                        ac.start_tick,
                                        ac.length_ticks,
                                        px_per_tick,
                                    );
                                    let selected = self
                                        .selection
                                        .contains(&(track_id, SelectedClip::Audio(ac.id)));
                                    let (_, focused) = register_clip(
                                        ui,
                                        cr,
                                        track_id,
                                        SelectedClip::Audio(ac.id),
                                        &ac.name,
                                        selected_track_id,
                                        selected_clip,
                                        editor_focus,
                                        &mut clip_has_focus,
                                    );
                                    // Off-screen clips stay registered (keyboard focus, screen
                                    // readers) but are not painted.
                                    if !cr.intersects(lp.clip_rect())
                                        && !self.clip_renaming.as_ref().is_some_and(|r| {
                                            (r.0, r.1) == (track_id, SelectedClip::Audio(ac.id))
                                        })
                                    {
                                        continue;
                                    }
                                    let decoded = audio_cache.get_cached(Path::new(&ac.file_path));
                                    let missing = decoded.is_none();

                                    let clip_accent = crate::clip_accent_color(
                                        &project.tracks[track_idx],
                                        ac.color,
                                    );
                                    let fill = if missing {
                                        egui::Color32::from_rgb(94, 44, 52)
                                    } else if track_muted || ac.muted {
                                        egui::Color32::from_rgb(66, 72, 82)
                                    } else {
                                        clip_fill(clip_accent, selected)
                                    };
                                    lp.rect_filled(cr, 4.0, fill);
                                    if ac.muted {
                                        let mut x = cr.left() + 6.0;
                                        while x < cr.right() - 4.0 {
                                            lp.line_segment(
                                                [
                                                    egui::pos2(x, cr.bottom() - 3.0),
                                                    egui::pos2(x + 8.0, cr.top() + 3.0),
                                                ],
                                                egui::Stroke::new(
                                                    1.0,
                                                    egui::Color32::from_rgba_unmultiplied(
                                                        200, 205, 215, 70,
                                                    ),
                                                ),
                                            );
                                            x += 14.0;
                                        }
                                    }
                                    lp.rect_filled(
                                        egui::Rect::from_min_max(
                                            cr.min,
                                            egui::pos2(
                                                (cr.left() + 3.0).min(cr.right()),
                                                cr.bottom(),
                                            ),
                                        ),
                                        1.0,
                                        track_accent,
                                    );
                                    lp.rect_stroke(
                                        cr,
                                        4.0,
                                        egui::Stroke::new(
                                            if focused {
                                                2.5
                                            } else if selected {
                                                2.0
                                            } else {
                                                1.0
                                            },
                                            if focused {
                                                theme::role::FOCUS
                                            } else if missing {
                                                egui::Color32::from_rgb(220, 108, 108)
                                            } else {
                                                clip_outline(clip_accent, selected)
                                            },
                                        ),
                                        egui::StrokeKind::Inside,
                                    );

                                    let header_h = CLIP_HEADER_HEIGHT;
                                    let header_rect = egui::Rect::from_min_max(
                                        cr.min,
                                        egui::pos2(
                                            cr.right(),
                                            (cr.top() + header_h).min(cr.bottom()),
                                        ),
                                    );
                                    lp.rect_filled(
                                        header_rect,
                                        CLIP_HEADER_RADIUS,
                                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 56),
                                    );
                                    if self.clip_renaming.as_ref().is_some_and(|r| {
                                        (r.0, r.1) == (track_id, SelectedClip::Audio(ac.id))
                                    }) {
                                        rename_rect = Some(header_rect.intersect(lp.clip_rect()));
                                    }
                                    let mut title_label = if missing {
                                        format!("AUD · {} (missing)", ac.name)
                                    } else if ac.muted {
                                        format!("[Muted] AUD · {}", ac.name)
                                    } else {
                                        format!("AUD · {}", ac.name)
                                    };
                                    if ac.has_pitch_shift() {
                                        let semis = i32::from(ac.pitch_semitones);
                                        let cents = ac.detune_cents.round() as i32;
                                        title_label.push_str(&match (semis, cents) {
                                            (0, c) => format!(" ({c:+} ct)"),
                                            (s, 0) => format!(" ({s:+} st)"),
                                            (s, c) => format!(" ({s:+} st {c:+} ct)"),
                                        });
                                    }
                                    lp.with_clip_rect(header_rect).text(
                                        egui::pos2(cr.left() + 6.0, cr.top() + 2.0),
                                        egui::Align2::LEFT_TOP,
                                        title_label,
                                        egui::FontId::proportional(11.0),
                                        egui::Color32::WHITE,
                                    );
                                    if ac.takes.len() > 1 {
                                        let rect = paint_take_pill(
                                            &lp,
                                            cr,
                                            ac.takes.len(),
                                            ac.active_take,
                                        );
                                        self.take_pill_rects_next
                                            .push((track_id, SelectedClip::Audio(ac.id), rect));
                                    }

                                    let preview_rect = egui::Rect::from_min_max(
                                        egui::pos2(cr.left() + 2.0, cr.top() + header_h + 2.0),
                                        egui::pos2(cr.right() - 2.0, cr.bottom() - 3.0),
                                    );
                                    if let Some(buf) = decoded
                                        && preview_rect.height() > 4.0
                                        && !buf.peaks.is_empty()
                                    {
                                        draw_arranged_waveform(
                                            &lp.with_clip_rect(preview_rect),
                                            preview_rect,
                                            buf,
                                            ac,
                                            &tempo,
                                            lerp_color(clip_accent, egui::Color32::WHITE, 0.72),
                                        );
                                    }
                                    paint_fades(&lp, cr, ac, px_per_tick);
                                    if ac.looped {
                                        paint_loop_dividers(
                                            &lp,
                                            cr,
                                            ac.length_ticks,
                                            ac.loop_cycle_ticks(),
                                        );
                                    }
                                    if selected
                                        || hovered_clip.is_some_and(|(hit, _, _)| {
                                            hit == SelectedClip::Audio(ac.id)
                                        })
                                    {
                                        paint_clip_trim_handle(&lp, cr);
                                        if cr.width() >= 24.0 {
                                            for (_, center) in fade_handle_centers(cr, ac, px_per_tick) {
                                                lp.circle(
                                                    center,
                                                    4.0,
                                                    egui::Color32::WHITE,
                                                    egui::Stroke::new(1.0, egui::Color32::from_black_alpha(160)),
                                                );
                                            }
                                        }
                                    }
                                }
                                // Automatic crossfade X-zones for overlapping neighbors.
                                {
                                    let mut sorted: Vec<&daw_core::AudioClip> = project.tracks
                                        [track_idx]
                                        .audio_clips
                                        .iter()
                                        .collect();
                                    sorted.sort_by_key(|ac| (ac.start_tick, ac.id));
                                    for pair in sorted.windows(2) {
                                        let (a, b) = (pair[0], pair[1]);
                                        let a_end = a
                                            .start_tick
                                            .saturating_add(a.length_ticks);
                                        let b_end = b
                                            .start_tick
                                            .saturating_add(b.length_ticks);
                                        if a_end <= b.start_tick
                                            || b.start_tick <= a.start_tick
                                            || a_end >= b_end
                                        {
                                            continue;
                                        }
                                        let x0 = lane_rect.left()
                                            + b.start_tick as f32 * px_per_tick;
                                        let x1 = lane_rect.left()
                                            + a_end as f32 * px_per_tick;
                                        let zone = egui::Rect::from_min_max(
                                            egui::pos2(x0, lane_rect.top()),
                                            egui::pos2(x1, lane_rect.bottom()),
                                        );
                                        if x1 <= x0 || !lp.clip_rect().intersects(zone) {
                                            continue;
                                        }
                                        let stroke = egui::Stroke::new(
                                            1.0,
                                            egui::Color32::from_white_alpha(90),
                                        );
                                        lp.line_segment(
                                            [
                                                egui::pos2(x0, lane_rect.top()),
                                                egui::pos2(x1, lane_rect.bottom()),
                                            ],
                                            stroke,
                                        );
                                        lp.line_segment(
                                            [
                                                egui::pos2(x0, lane_rect.bottom()),
                                                egui::pos2(x1, lane_rect.top()),
                                            ],
                                            stroke,
                                        );
                                    }
                                }
                                // Live recording preview block on armed track.
                                if let Some((rec_track, rec_start, rec_end)) = recording_preview
                                    && rec_track == track_id
                                {
                                    let rec_len =
                                        rec_end.saturating_sub(rec_start).max(ticks_per_beat);
                                    let rec_rect =
                                        clip_rect(lane_rect, rec_start, rec_len, px_per_tick);
                                    lp.rect_filled(
                                        rec_rect,
                                        4.0,
                                        egui::Color32::from_rgb(150, 38, 46),
                                    );
                                    lp.rect_stroke(
                                        rec_rect,
                                        4.0,
                                        egui::Stroke::new(
                                            2.0,
                                            egui::Color32::from_rgb(255, 118, 118),
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                    if !self.recording_peaks.is_empty() {
                                        let wave = lp.with_clip_rect(rec_rect.shrink(2.0));
                                        let mid = rec_rect.center().y + 6.0;
                                        let half = (rec_rect.height() - 20.0).max(4.0) * 0.5;
                                        let rate = self.recording_sample_rate.max(1);
                                        let start_sample = tempo.tick_to_sample(rec_start, rate);
                                        let bucket_frames = crate::recording::RECORDING_PEAK_FRAMES as u64;
                                        let step_ticks = tempo.sample_to_tick_f64(start_sample + bucket_frames, rate) - rec_start as f64;
                                        let step_px = step_ticks as f32 * px_per_tick;
                                        // Merge peaks so each drawn column is at least a pixel wide.
                                        let per_px = (1.0 / step_px.max(1e-3)).ceil().max(1.0) as usize;
                                        for (column, chunk) in self.recording_peaks.chunks(per_px).enumerate() {
                                            let peak = chunk.iter().fold(0.0_f32, |a, &b| a.max(b)).min(1.0);
                                            let sample = start_sample.saturating_add((column * per_px) as u64 * bucket_frames);
                                            let tick = tempo.sample_to_tick_f64(sample, rate);
                                            let x = rec_rect.left() + (tick - rec_start as f64).max(0.0) as f32 * px_per_tick;
                                            if x > rec_rect.right() {
                                                break;
                                            }
                                            let h = (peak * half).max(0.5);
                                            wave.vline(x, (mid - h)..=(mid + h), egui::Stroke::new(1.0, egui::Color32::from_rgb(255, 214, 214)));
                                        }
                                    }
                                    lp.with_clip_rect(rec_rect).text(
                                        egui::pos2(rec_rect.left() + 6.0, rec_rect.top() + 3.0),
                                        egui::Align2::LEFT_TOP,
                                        "● Recording…",
                                        egui::FontId::proportional(11.0),
                                        egui::Color32::WHITE,
                                    );
                                }
                                if !frozen {
                                    let params: Vec<AutoParam> = self
                                        .automation_lanes
                                        .get(&track_id)
                                        .cloned()
                                        .unwrap_or_default();
                                    for param in params {
                                        let (sub_rect, sub_resp) = ui.allocate_exact_size(
                                            egui::vec2(canvas_width, AUTO_LANE_HEIGHT),
                                            egui::Sense::click_and_drag(),
                                        );
                                        lanes_bottom = sub_rect.bottom();
                                        self.automation_lane(
                                            ui,
                                            project,
                                            LaneTarget::Track(track_id),
                                            param,
                                            sub_rect,
                                            &sub_resp,
                                            px_per_tick,
                                            snap_step,
                                            &mut out,
                                        );
                                    }
                                    // Vertical take lanes (swipe-comping): one
                                    // row per take; dragging across a row comps
                                    // that take into the clip over the range.
                                    if self.expanded_takes.contains(&track_id) {
                                        let track = &project.tracks[track_idx];
                                        let take_count = track
                                            .clips
                                            .iter()
                                            .map(|c| c.takes.len())
                                            .max()
                                            .into_iter()
                                            .chain(
                                                track
                                                    .audio_clips
                                                    .iter()
                                                    .map(|c| c.takes.len()),
                                            )
                                            .max()
                                            .unwrap_or(0);
                                        if take_count > 1 {
                                            // Snapshot take structure before lending `project` mutably on swipe.
                                            let midi_takes: Vec<(u64, usize, usize)> = track
                                                .clips
                                                .iter()
                                                .filter(|c| c.takes.len() > 1)
                                                .map(|c| (c.id, c.active_take, c.takes.len()))
                                                .collect();
                                            let audio_takes: Vec<(u64, usize, usize)> = track
                                                .audio_clips
                                                .iter()
                                                .filter(|c| c.takes.len() > 1)
                                                .map(|c| (c.id, c.active_take, c.takes.len()))
                                                .collect();
                                            let accent = crate::track_accent_color(track);
                                            for take_idx in 0..take_count {
                                                let (sub_rect, sub_resp) =
                                                    ui.allocate_exact_size(
                                                        egui::vec2(
                                                            canvas_width,
                                                            TAKE_LANE_HEIGHT,
                                                        ),
                                                        egui::Sense::click_and_drag(),
                                                    );
                                                lanes_bottom = sub_rect.bottom();
                                                let lp = ui.painter();
                                                lp.rect_filled(
                                                    sub_rect,
                                                    2.0,
                                                    if take_idx % 2 == 0 {
                                                        egui::Color32::from_rgb(24, 29, 38)
                                                    } else {
                                                        egui::Color32::from_rgb(20, 24, 32)
                                                    },
                                                );
                                                // Mini previews per clip on this take row.
                                                for clip in
                                                    project.tracks[track_idx].clips.iter()
                                                {
                                                    let Some(take) =
                                                        clip.takes.get(take_idx)
                                                    else {
                                                        continue;
                                                    };
                                                    let cr = clip_rect(
                                                        sub_rect,
                                                        clip.start_tick,
                                                        clip.length_ticks,
                                                        px_per_tick,
                                                    );
                                                    if clip.active_take == take_idx {
                                                        lp.rect_stroke(
                                                            cr,
                                                            2.0,
                                                            egui::Stroke::new(
                                                                1.5,
                                                                accent,
                                                            ),
                                                            egui::StrokeKind::Inside,
                                                        );
                                                    }
                                                    for note in &take.notes {
                                                        let nx = cr.left()
                                                            + note.start_tick as f32
                                                                * px_per_tick;
                                                        let nw = (note.duration_ticks
                                                            as f32
                                                            * px_per_tick)
                                                            .max(2.0);
                                                        lp.rect_filled(
                                                            egui::Rect::from_min_size(
                                                                egui::pos2(nx, cr.top() + 4.0),
                                                                egui::vec2(
                                                                    nw,
                                                                    (cr.height() - 8.0)
                                                                        .max(3.0),
                                                                ),
                                                            ),
                                                            1.0,
                                                            accent.gamma_multiply(0.7),
                                                        );
                                                    }
                                                }
                                                for ac in
                                                    project.tracks[track_idx].audio_clips.iter()
                                                {
                                                    let Some(take) =
                                                        ac.takes.get(take_idx)
                                                    else {
                                                        continue;
                                                    };
                                                    let cr = clip_rect(
                                                        sub_rect,
                                                        ac.start_tick,
                                                        ac.length_ticks,
                                                        px_per_tick,
                                                    );
                                                    if ac.active_take == take_idx {
                                                        lp.rect_stroke(
                                                            cr,
                                                            2.0,
                                                            egui::Stroke::new(
                                                                1.5,
                                                                accent,
                                                            ),
                                                            egui::StrokeKind::Inside,
                                                        );
                                                    }
                                                    if let Some(buf) = audio_cache
                                                        .get_cached(Path::new(
                                                            &take.file_path,
                                                        ))
                                                    {
                                                        let mut view = ac.clone();
                                                        view.offset_secs =
                                                            take.offset_secs;
                                                        draw_arranged_waveform(
                                                            &lp.with_clip_rect(cr),
                                                            cr.shrink(1.0),
                                                            buf,
                                                            &view,
                                                            &tempo,
                                                            accent.gamma_multiply(0.8),
                                                        );
                                                    }
                                                }
                                                // Swipe-comp on drag release; plain click activates the take.
                                                let drag_range = if sub_resp.dragged()
                                                    || sub_resp.drag_stopped()
                                                {
                                                    let origin = ui.input(|i| {
                                                        i.pointer.press_origin()
                                                    });
                                                    let current = sub_resp
                                                        .interact_pointer_pos()
                                                        .or_else(|| {
                                                            ui.input(|i| {
                                                                i.pointer.latest_pos()
                                                            })
                                                        });
                                                    match (origin, current) {
                                                        (Some(a), Some(b)) => {
                                                            let t0 = snap_tick_floor(
                                                                pointer_tick(
                                                                    a,
                                                                    sub_rect,
                                                                    px_per_tick,
                                                                ),
                                                                snap_step,
                                                            );
                                                            let t1 = snap_tick_floor(
                                                                pointer_tick(
                                                                    b,
                                                                    sub_rect,
                                                                    px_per_tick,
                                                                ),
                                                                snap_step,
                                                            );
                                                            Some((t0.min(t1), t0.max(t1)))
                                                        }
                                                        _ => None,
                                                    }
                                                } else {
                                                    None
                                                };
                                                if sub_resp.drag_stopped()
                                                    && let Some((t0, t1)) = drag_range
                                                    && t1 > t0
                                                {
                                                    let mut comped = false;
                                                    // No early exit: a swipe spanning
                                                    // several clips comps them all.
                                                    for &(cid, _, tc) in &midi_takes {
                                                        if take_idx < tc
                                                            && project.comp_midi_take_range(
                                                                track_id,
                                                                cid,
                                                                take_idx,
                                                                t0,
                                                                t1,
                                                            )
                                                        {
                                                            comped = true;
                                                            out.sequence_dirty = true;
                                                        }
                                                    }
                                                    // Mixed swipes comp both: audio takes
                                                    // comp even when MIDI already comped.
                                                    for &(cid, _, tc) in &audio_takes {
                                                            if take_idx < tc
                                                                && project.comp_audio_take_range(
                                                                    track_id,
                                                                    cid,
                                                                    take_idx,
                                                                    t0,
                                                                    t1,
                                                                )
                                                            {
                                                                comped = true;
                                                                out.audio_clips_dirty =
                                                                    true;
                                                            }
                                                    }
                                                    if comped {
                                                        out.discrete_edited = true;
                                                        out.status =
                                                            Some(format!(
                                                                "Comped Take {} into the clip",
                                                                take_idx + 1
                                                            ));
                                                    }
                                                } else if sub_resp.clicked() {
                                                    let pos = sub_resp
                                                        .interact_pointer_pos()
                                                        .or_else(|| {
                                                            ui.input(|i| {
                                                                i.pointer.latest_pos()
                                                            })
                                                        });
                                                    if let Some(pos) = pos {
                                                        let tick = pointer_tick(
                                                            pos,
                                                            sub_rect,
                                                            px_per_tick,
                                                        );
                                                        // Only the clip covering the clicked tick switches.
                                                        for &(cid, active, tc) in
                                                            &midi_takes
                                                        {
                                                            let covers = project
                                                                .clip(track_id, cid)
                                                                .is_some_and(|c| {
                                                                    c.start_tick <= tick
                                                                        && tick
                                                                            < c.start_tick
                                                                                .saturating_add(
                                                                                    c.length_ticks,
                                                                                )
                                                                });
                                                            if covers
                                                                && take_idx < tc
                                                                && take_idx != active
                                                                && project.set_midi_clip_take(
                                                                    track_id,
                                                                    cid,
                                                                    take_idx,
                                                                )
                                                            {
                                                                out.sequence_dirty = true;
                                                                out.discrete_edited = true;
                                                                break;
                                                            }
                                                        }
                                                        for &(cid, active, tc) in
                                                            &audio_takes
                                                        {
                                                            let covers = project
                                                                .audio_clip(track_id, cid)
                                                                .is_some_and(|c| {
                                                                    c.start_tick <= tick
                                                                        && tick < c.end_tick()
                                                                });
                                                            if covers
                                                                && take_idx < tc
                                                                && take_idx != active
                                                                && project.set_audio_clip_take(
                                                                    track_id,
                                                                    cid,
                                                                    take_idx,
                                                                )
                                                            {
                                                                out.audio_clips_dirty = true;
                                                                out.discrete_edited = true;
                                                                break;
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if self.show_master_automation {
                                let (header_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(canvas_width, lane_height),
                                    egui::Sense::hover(),
                                );
                                lanes_bottom = header_rect.bottom();
                                let lp = ui.painter_at(header_rect);
                                lp.rect_filled(
                                    header_rect,
                                    0.0,
                                    egui::Color32::from_rgb(28, 33, 42),
                                );
                                lp.text(
                                    header_rect.left_center() + egui::vec2(8.0, 0.0),
                                    egui::Align2::LEFT_CENTER,
                                    "MASTER BUS · fader & insert automation",
                                    egui::FontId::proportional(11.0),
                                    theme::palette::TEXT_MUTED,
                                );
                                let master_lanes = self.master_auto_lanes.clone();
                                for param in master_lanes {
                                    let (sub_rect, sub_resp) = ui.allocate_exact_size(
                                        egui::vec2(canvas_width, AUTO_LANE_HEIGHT),
                                        egui::Sense::click_and_drag(),
                                    );
                                    lanes_bottom = sub_rect.bottom();
                                    self.automation_lane(
                                        ui,
                                        project,
                                        LaneTarget::Master,
                                        param,
                                        sub_rect,
                                        &sub_resp,
                                        px_per_tick,
                                        snap_step,
                                        &mut out,
                                    );
                                }
                            }

                            let pointer = ui.input(|input| {
                                input
                                    .pointer
                                    .interact_pos()
                                    .or_else(|| input.pointer.latest_pos())
                            });
                            let drop_lane = pointer.and_then(|pos| {
                                lane_rects
                                    .iter()
                                    .find(|(track, _, visible)| {
                                        visible.contains(pos)
                                            && project
                                                .track(*track)
                                                .is_some_and(daw_core::Track::accepts_clips)
                                    })
                                    .map(|&(track, rect, _)| (track, rect, pos))
                            });
                            if let Some((track, rect, pos)) = drop_lane {
                                let tick = snap_tick_floor(
                                    pointer_tick(pos, rect, px_per_tick),
                                    snap_step,
                                );
                                self.file_drop_target = Some((track, tick));
                                if self.browser_file_dragging
                                    || ui.input(|input| !input.raw.hovered_files.is_empty())
                                {
                                    ui.painter().rect_filled(rect, 2.0, theme::role::ACCENT.gamma_multiply(0.18));
                                    let x = rect.left() + tick as f32 * px_per_tick;
                                    ui.painter().vline(
                                        x,
                                        rect.y_range(),
                                        egui::Stroke::new(2.0, theme::role::DROP_TARGET),
                                    );
                                    ui.painter().text(
                                        egui::pos2(x + 5.0, rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        format!(
                                            "Drop on {} · {}",
                                            project.track(track).unwrap().name,
                                            daw_core::tick_to_musical_position(tick, sig)
                                        ),
                                        egui::FontId::proportional(12.0),
                                        theme::role::DROP_TARGET,
                                    );
                                }
                            } else if project.tracks.len() < MAX_TRACKS
                                && let Some(pos) = pointer
                                && let Some((_, last_rect, _)) = lane_rects.last()
                                && pos.y > last_rect.bottom()
                                && last_rect.contains(egui::pos2(pos.x, last_rect.center().y))
                            {
                                // Below the last lane: dropping creates a new
                                // track with the imported clip.
                                let tick = snap_tick_floor(
                                    pointer_tick(pos, *last_rect, px_per_tick),
                                    snap_step,
                                );
                                self.file_drop_new_track_tick = Some(tick);
                                if self.browser_file_dragging
                                    || ui.input(|input| !input.raw.hovered_files.is_empty())
                                {
                                    let zone = egui::Rect::from_min_max(
                                        egui::pos2(last_rect.left(), last_rect.bottom()),
                                        egui::pos2(last_rect.right(), last_rect.bottom() + 28.0),
                                    );
                                    ui.painter().rect_filled(
                                        zone,
                                        2.0,
                                        theme::role::ACCENT.gamma_multiply(0.18),
                                    );
                                    ui.painter().text(
                                        egui::pos2(zone.left() + 6.0, zone.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        format!(
                                            "Drop to create a new track · {}",
                                            daw_core::tick_to_musical_position(tick, sig)
                                        ),
                                        egui::FontId::proportional(12.0),
                                        theme::role::DROP_TARGET,
                                    );
                                }
                            }
                            match self.drag {
                                TimelineDrag::Moving {
                                    track_id,
                                    clip,
                                    grab_offset_ticks,
                                } => {
                                    // Off the lanes (above, below, or over the headers) the
                                    // clip follows the nearest lane rather than cancelling.
                                    let move_lane = drop_lane.or_else(|| {
                                        let pos = pointer?;
                                        lane_rects
                                            .iter()
                                            .min_by(|a, b| {
                                                let d = |r: &egui::Rect| {
                                                    (pos.y.clamp(r.top(), r.bottom()) - pos.y).abs()
                                                };
                                                d(&a.2).total_cmp(&d(&b.2))
                                            })
                                            .map(|&(track, rect, _)| (track, rect, pos))
                                    });
                                    if let Some((target, rect, pos)) = move_lane
                                        && let Some((old_start, length)) =
                                            clip.bounds(project, track_id)
                                    {
                                        let relative = (pointer_tick(pos, rect, px_per_tick) as i64
                                            - grab_offset_ticks)
                                            .max(0)
                                            as u64;
                                        let tick = snap_tick(relative, snap_step);
                                        let group = if self.selection.len() > 1
                                            && self.selection.contains(&(track_id, clip))
                                        {
                                            self.selection.clone()
                                        } else {
                                            vec![(track_id, clip)]
                                        };
                                        // Track delta is in project.tracks index space
                                        // (what `move_clips` expects), NOT lane-rect
                                        // space: collapsed-group members have no lane,
                                        // so lane indices diverge from track indices.
                                        let proj_index_of = |id: u64| {
                                            project.tracks.iter().position(|t| t.id == id)
                                        };
                                        let track_delta = proj_index_of(target).unwrap_or(0) as i64
                                            - proj_index_of(track_id).unwrap_or(0) as i64;
                                        let earliest = clipboard::group_span(project, &group)
                                            .map_or(0, |(start, _)| start);
                                        let tick_delta = (tick as i64 - old_start as i64)
                                            .max(-(earliest as i64));
                                        // Drops must land on visible, clip-accepting tracks.
                                        let fits = group.iter().all(|&(t, _)| {
                                            proj_index_of(t).is_some_and(|i| {
                                                let to = i as i64 + track_delta;
                                                (0..project.tracks.len() as i64).contains(&to)
                                                    && project.tracks[to as usize].accepts_clips()
                                                    && !self.track_hidden(project, to as usize)
                                                    && lane_rects.iter().any(|(lane_track, _, _)| {
                                                        *lane_track
                                                            == project.tracks[to as usize].id
                                                    })
                                            })
                                        });
                                        if fits {
                                            for &(member_track, member) in &group {
                                                let Some((start, len)) =
                                                    member.bounds(project, member_track)
                                                else {
                                                    continue;
                                                };
                                                let Some(dest_idx) = proj_index_of(member_track)
                                                    .and_then(|i| {
                                                        usize::try_from(i as i64 + track_delta)
                                                            .ok()
                                                    })
                                                else {
                                                    continue;
                                                };
                                                let dest_track_id = project.tracks[dest_idx].id;
                                                let Some(lane) = lane_rects
                                                    .iter()
                                                    .position(|(t, _, _)| *t == dest_track_id)
                                                else {
                                                    continue;
                                                };
                                                let at = (start as i64 + tick_delta) as u64;
                                                let label = if member == clip {
                                                    format!(
                                                        "{} · {}",
                                                        project
                                                            .track(lane_rects[lane].0)
                                                            .map_or("", |t| t.name.as_str()),
                                                        daw_core::tick_to_musical_position(at, sig)
                                                    )
                                                } else {
                                                    String::new()
                                                };
                                                paint_placement(
                                                    ui,
                                                    clip_rect(lane_rects[lane].1, at, len, px_per_tick),
                                                    &label,
                                                );
                                            }
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                        } else {
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                                        }
                                        if release && fits {
                                            if group.len() == 1 {
                                                if clip.move_to(project, track_id, target, tick) {
                                                    if self.auto_follow {
                                                        project.carry_automation_on_move(
                                                            track_id,
                                                            target,
                                                            old_start,
                                                            old_start + length,
                                                            tick as i64 - old_start as i64,
                                                        );
                                                    }
                                                    self.selection = vec![(target, clip)];
                                                    *selected_track_id = Some(target);
                                                    *selected_clip = Some(clip);
                                                    mark_clip_edit(&mut out, clip);
                                                }
                                            } else if (tick_delta, track_delta) != (0, 0)
                                                && let Some(moved) = clipboard::move_clips(
                                                    project,
                                                    &group,
                                                    tick_delta,
                                                    track_delta,
                                                    self.auto_follow,
                                                )
                                            {
                                                mark_group_edit(&mut out, &moved);
                                                if let Some(&(t, c)) =
                                                    moved.iter().find(|(_, c)| *c == clip)
                                                {
                                                    *selected_track_id = Some(t);
                                                    *selected_clip = Some(c);
                                                }
                                                self.selection = moved;
                                            }
                                        }
                                        let _ = length;
                                    } else {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                                    }
                                }
                                TimelineDrag::Trimming {
                                    track_id,
                                    clip,
                                    start,
                                } => {
                                    if let Some(pos) = pointer
                                        && let Some((_, rect, _)) =
                                            lane_rects.iter().find(|(id, _, _)| *id == track_id)
                                        && let Some((old_start, length)) =
                                            clip.bounds(project, track_id)
                                    {
                                        let tick = snap_tick(
                                            pointer_tick(pos, *rect, px_per_tick),
                                            snap_step,
                                        );
                                        let end = old_start.saturating_add(length);
                                        let min_len = snap_step.max(60);
                                        let (next_start, next_length) = if start {
                                            let next = clip
                                                .trim_start_tick(project, track_id, tick.min(end.saturating_sub(min_len.min(length))))
                                                .unwrap_or(old_start);
                                            (next, end.saturating_sub(next).max(1))
                                        } else {
                                            (old_start, tick.saturating_sub(old_start).max(min_len))
                                        };
                                        paint_placement(
                                            ui,
                                            clip_rect(*rect, next_start, next_length, px_per_tick),
                                            &format_clip_length(
                                                next_length,
                                                ticks_per_bar,
                                                ticks_per_beat,
                                            ),
                                        );
                                        ui.ctx()
                                            .set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                                        if release {
                                            let changed =
                                                if start {
                                                    clip.trim_start(project, track_id, next_start)
                                                } else {
                                                    match clip {
                                                        SelectedClip::Midi(id) => project
                                                            .resize_clip(track_id, id, next_length),
                                                        SelectedClip::Audio(id) => project
                                                            .resize_audio_clip(
                                                                track_id,
                                                                id,
                                                                next_length,
                                                            ),
                                                    }
                                                };
                                            if changed {
                                                mark_clip_edit(&mut out, clip);
                                            }
                                        }
                                    }
                                }
                                TimelineDrag::Fade {
                                    track_id,
                                    clip_id,
                                    fade_out,
                                } => {
                                    if let Some(pos) = pointer
                                        && let Some((_, rect, _)) =
                                            lane_rects.iter().find(|(id, _, _)| *id == track_id)
                                        && let Some(ac) = project.audio_clip_mut(track_id, clip_id)
                                    {
                                        let tick = pointer_tick(pos, *rect, px_per_tick);
                                        let end = ac.start_tick.saturating_add(ac.length_ticks);
                                        let previous = (ac.fade_in_ticks, ac.fade_out_ticks);
                                        if fade_out {
                                            ac.fade_out_ticks = end
                                                .saturating_sub(tick)
                                                .min(ac.length_ticks.saturating_sub(ac.fade_in_ticks));
                                        } else {
                                            ac.fade_in_ticks = tick
                                                .saturating_sub(ac.start_tick)
                                                .min(ac.length_ticks.saturating_sub(ac.fade_out_ticks));
                                        }
                                        out.audio_clips_dirty |= previous != (ac.fade_in_ticks, ac.fade_out_ticks);
                                        let (from, to) = if fade_out {
                                            (end.saturating_sub(ac.fade_out_ticks), end)
                                        } else {
                                            (ac.start_tick, ac.start_tick.saturating_add(ac.fade_in_ticks))
                                        };
                                        let secs = tempo.tick_to_seconds(to) - tempo.tick_to_seconds(from);
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                                        egui::Tooltip::always_open(
                                            ui.ctx().clone(),
                                            ui.layer_id(),
                                            egui::Id::unique("fade_drag_tip"),
                                            egui::PopupAnchor::Pointer,
                                        )
                                        .show(|ui| {
                                            ui.label(format!(
                                                "Fade {}: {}",
                                                if fade_out { "out" } else { "in" },
                                                theme::format_unit(secs, theme::Unit::Seconds)
                                            ));
                                        });
                                        if release {
                                            mark_clip_edit(&mut out, SelectedClip::Audio(clip_id));
                                        } else {
                                            out.gesture_active = true;
                                        }
                                    }
                                }
                                TimelineDrag::Slip {
                                    track_id,
                                    clip_id,
                                    start_x,
                                    start_offset_secs,
                                } => {
                                    let source_path =
                                        project.audio_clip(track_id, clip_id).map(|ac| {
                                            (ac.file_path.clone(), ac.start_tick)
                                        });
                                    if let Some(pos) = pointer
                                        && let Some((path, clip_start)) = source_path
                                        && let Some(buf) =
                                            audio_cache.get_cached(std::path::Path::new(&path))
                                    {
                                        let full_secs = buf.duration_secs();
                                        if let Some(ac) =
                                            project.audio_clip_mut(track_id, clip_id)
                                        {
                                            let window_secs =
                                                ac.source_duration_secs(&tempo);
                                            let max_offset =
                                                (full_secs - window_secs).max(0.0);
                                            let dtick = ((pos.x - start_x)
                                                / px_per_tick.max(1e-4))
                                                .round() as i64;
                                            let delta_secs = tempo.tick_to_seconds(
                                                clip_start.saturating_add_signed(dtick),
                                            ) - tempo.tick_to_seconds(clip_start);
                                            let new_offset = (start_offset_secs
                                                - delta_secs)
                                                .clamp(0.0, max_offset);
                                            if (ac.offset_secs - new_offset).abs()
                                                > f64::EPSILON
                                            {
                                                ac.offset_secs = new_offset;
                                                ac.warp_markers =
                                                    daw_core::shifted_warp_markers(
                                                        &self.slip_start_warp_markers,
                                                        new_offset - start_offset_secs,
                                                    );
                                                out.audio_clips_dirty = true;
                                            }
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                            if release {
                                                mark_clip_edit(
                                                    &mut out,
                                                    SelectedClip::Audio(clip_id),
                                                );
                                            } else {
                                                out.gesture_active = true;
                                            }
                                        }
                                    }
                                }
                                TimelineDrag::Marquee { origin, current } => {
                                    let current = pointer.unwrap_or(current);
                                    let band = egui::Rect::from_two_pos(origin, current);
                                    let mut selection = self.marquee_base.clone();
                                    for &(lane_track, rect, _) in &lane_rects {
                                        let Some(track) = project.track(lane_track) else {
                                            continue;
                                        };
                                        for clip in &track.clips {
                                            let entry = (lane_track, SelectedClip::Midi(clip.id));
                                            if !selection.contains(&entry)
                                                && clip_rect(
                                                    rect,
                                                    clip.start_tick,
                                                    clip.length_ticks,
                                                    px_per_tick,
                                                )
                                                .intersects(band)
                                            {
                                                selection.push(entry);
                                            }
                                        }
                                        for clip in &track.audio_clips {
                                            let entry =
                                                (lane_track, SelectedClip::Audio(clip.id));
                                            if !selection.contains(&entry)
                                                && clip_rect(
                                                    rect,
                                                    clip.start_tick,
                                                    clip.length_ticks,
                                                    px_per_tick,
                                                )
                                                .intersects(band)
                                            {
                                                selection.push(entry);
                                            }
                                        }
                                    }
                                    if let Some(&(track, clip)) = selection.last() {
                                        *selected_track_id = Some(track);
                                        *selected_clip = Some(clip);
                                    }
                                    self.selection = selection;
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                                    // Overlay the band, clipped to the lanes area.
                                    if let (Some(first), Some(last)) =
                                        (lane_rects.first(), lane_rects.last())
                                    {
                                        let lanes_area = egui::Rect::from_min_max(
                                            egui::pos2(first.1.left(), first.1.top()),
                                            egui::pos2(last.1.right(), last.1.bottom()),
                                        );
                                        let shown = band.intersect(lanes_area);
                                        if shown.is_positive() {
                                            let painter = ui.painter_at(shown);
                                            painter.rect_filled(
                                                shown,
                                                1.0,
                                                egui::Color32::from_rgba_unmultiplied(
                                                    122, 224, 255, 28,
                                                ),
                                            );
                                            painter.rect_stroke(
                                                shown,
                                                1.0,
                                                egui::Stroke::new(
                                                    1.0,
                                                    egui::Color32::from_rgb(122, 224, 255),
                                                ),
                                                egui::StrokeKind::Inside,
                                            );
                                        }
                                    }
                                }
                                _ => {}
                            }

                            // Full-height loop-region wash across all lanes
                            // (translucent amber, dashed boundaries), under
                            // the playhead line but over the clips.
                            if let Some(top_y) = lanes_top {
                                let loop_region = project.transport.loop_region;
                                if loop_region.enabled && loop_region.is_valid() {
                                    let lx0 = lanes_left
                                        + (loop_region.start_tick as f32) * px_per_tick;
                                    let lx1 = lanes_left
                                        + (loop_region.end_tick as f32) * px_per_tick;
                                    let wash_rect = egui::Rect::from_min_max(
                                        egui::pos2(lx0.max(lanes_left), top_y),
                                        egui::pos2(lx1.min(lanes_right), lanes_bottom),
                                    );
                                    if wash_rect.is_positive() {
                                        let overlay = ui.painter_at(wash_rect);
                                        overlay.rect_filled(
                                            wash_rect,
                                            0.0,
                                            egui::Color32::from_rgba_unmultiplied(
                                                250, 194, 72, 34,
                                            ),
                                        );
                                        for x in [lx0, lx1] {
                                            paint_dashed_vline(
                                                &overlay,
                                                x,
                                                top_y,
                                                lanes_bottom,
                                                egui::Color32::from_rgb(250, 194, 72),
                                            );
                                        }
                                    }
                                }
                            }

                            // Vertical playhead line across all track lanes.
                            if let Some(top_y) = lanes_top {
                                let playhead_x = lanes_left + (playhead_tick as f32) * px_per_tick;
                                if playhead_x >= lanes_left && playhead_x <= lanes_right {
                                    let overlay = ui.painter_at(egui::Rect::from_min_max(
                                        egui::pos2(lanes_left, top_y),
                                        egui::pos2(lanes_right, lanes_bottom),
                                    ));
                                    overlay.line_segment(
                                        [
                                            egui::pos2(playhead_x, top_y),
                                            egui::pos2(playhead_x, lanes_bottom),
                                        ],
                                        egui::Stroke::new(
                                            1.8,
                                            egui::Color32::from_rgb(110, 232, 255),
                                        ),
                                    );
                                }
                            }
                        });
                    });
                    h_scroll_x = h_out.state.clamped_offset().x;
                    lanes_viewport = h_out.inner_rect;
                });
            });

        // 3. Paint & handle interaction on the pinned Bar/Beat Ruler synced to `h_scroll_x`.
        if let Some(response) = tempo_response {
            let changed = self.tempo_lane.draw(
                ui,
                &response,
                tempo_lane::LaneLayout {
                    origin_x: ruler_viewport_rect.left() - h_scroll_x,
                    px_per_tick,
                    snap_step,
                    end_tick: canvas_ticks,
                },
                project,
            );
            out.tempo_changed |= changed;
            out.discrete_edited |= changed;
        }
        if let Some(ruler_resp) = ruler_resp_opt {
            let ruler_origin_x = ruler_viewport_rect.left() - h_scroll_x;
            self.zoom_anchor = Some((
                ruler_viewport_rect.union(lanes_viewport),
                ruler_viewport_rect.left(),
                h_scroll_x,
            ));
            let first_tick = (h_scroll_x / px_per_tick).round() as u64;
            self.viewport_ticks = Some((
                first_tick,
                first_tick
                    .saturating_add((ruler_viewport_rect.width() / px_per_tick).ceil() as u64),
            ));
            ruler_resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    format!(
                        "Arrangement ruler · {}",
                        daw_core::tick_to_musical_position(playhead_tick, sig)
                    ),
                )
            });
            if ruler_resp.has_focus() && crate::editor_shortcuts_allowed(ui.ctx()) {
                let interval = snap_step.max(ticks_per_beat);
                if crate::key_pressed_once(ui, egui::Key::ArrowLeft) {
                    out.seek_tick = Some(playhead_tick.saturating_sub(interval));
                }
                if crate::key_pressed_once(ui, egui::Key::ArrowRight) {
                    out.seek_tick = Some(playhead_tick.saturating_add(interval).min(canvas_ticks));
                }
            }
            if ruler_resp.hovered() || ruler_resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let ruler_tick_at = |x: f32| {
                snap_tick(
                    ((x - ruler_origin_x).max(0.0) / px_per_tick) as u64,
                    snap_step,
                )
                .min(canvas_ticks)
            };
            // Marker flags along the ruler's bottom edge.
            let marker_font = egui::FontId::proportional(10.5);
            let marker_flags: Vec<(u64, egui::Rect)> = project
                .markers
                .iter()
                .map(|m| {
                    let x = ruler_origin_x + m.tick as f32 * px_per_tick;
                    let w = ui
                        .painter()
                        .layout_no_wrap(m.name.clone(), marker_font.clone(), egui::Color32::WHITE)
                        .size()
                        .x
                        + 10.0;
                    (
                        m.id,
                        egui::Rect::from_min_size(
                            egui::pos2(x, ruler_viewport_rect.bottom() - 13.0),
                            egui::vec2(w.min(160.0), 12.0),
                        ),
                    )
                })
                .collect();
            let marker_at = |pos: egui::Pos2| {
                marker_flags
                    .iter()
                    .rev()
                    .find(|(_, r)| r.expand2(egui::vec2(3.0, 1.0)).contains(pos))
                    .map(|(id, _)| *id)
            };
            if ruler_resp.secondary_clicked()
                && let Some(pos) = ruler_resp.interact_pointer_pos()
            {
                self.ruler_menu = (marker_at(pos), ruler_tick_at(pos.x));
            }
            egui::Popup::context_menu(&ruler_resp).show(|ui| {
                let (target, tick) = self.ruler_menu;
                if let Some(id) = target {
                    if ui.button("Rename Marker").clicked() {
                        let name = project
                            .markers
                            .iter()
                            .find(|m| m.id == id)
                            .map(|m| m.name.clone());
                        self.marker_renaming = name.map(|n| (id, n, false));
                        ui.close();
                    }
                    if ui.button("Delete Marker").clicked() {
                        out.discrete_edited |= project.delete_marker(id);
                        ui.close();
                    }
                } else if ui.button("Add Marker Here").clicked() {
                    project.add_marker(tick);
                    out.discrete_edited = true;
                    ui.close();
                }
                if ui
                    .add(egui::Button::new("Add Marker at Playhead").shortcut_text("M"))
                    .clicked()
                {
                    project.add_marker(playhead_tick);
                    out.discrete_edited = true;
                    ui.close();
                }
                let loop_region = project.transport.loop_region;
                if loop_region.enabled && loop_region.is_valid() {
                    ui.separator();
                    for (label, section) in [
                        ("Insert Loop Length as Silence", ClipAction::InsertSilence),
                        ("Delete Loop Time (Ripple)", ClipAction::DeleteTime),
                        ("Duplicate Loop Section", ClipAction::DuplicateTime),
                    ] {
                        if ui.button(label).clicked() {
                            actions.push(section);
                            ui.close();
                        }
                    }
                }
            });
            let press_marker = ui
                .input(|i| i.pointer.press_origin())
                .and_then(marker_at)
                .filter(|_| !ui.input(|i| i.modifiers.shift));
            if ruler_resp.drag_started()
                && let Some(id) = press_marker
            {
                self.drag = TimelineDrag::Marker { id };
                *editor_focus = EditorFocus::Timeline;
            } else if ruler_resp.drag_started() && ui.input(|i| i.modifiers.shift) {
                if let Some(pos) = ui.input(|input| input.pointer.press_origin()) {
                    self.drag = TimelineDrag::LoopNew {
                        anchor: ruler_tick_at(pos.x),
                    };
                }
                *editor_focus = EditorFocus::Timeline;
            } else if ruler_resp.drag_started() {
                self.drag = ui
                    .input(|input| input.pointer.press_origin())
                    .and_then(|pos| {
                        let region = project.transport.loop_region;
                        if !region.enabled {
                            return None;
                        }
                        [region.start_tick, region.end_tick]
                            .into_iter()
                            .enumerate()
                            .map(|(index, tick)| {
                                (
                                    index,
                                    (ruler_origin_x + tick as f32 * px_per_tick - pos.x).abs(),
                                )
                            })
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .filter(|&(_, distance)| distance <= 7.0)
                            .map(|(index, _)| TimelineDrag::LoopEdge { start: index == 0 })
                    })
                    .unwrap_or(TimelineDrag::ScrubbingRuler);
                *editor_focus = EditorFocus::Timeline;
            }
            let mut loop_edge_preview_x: Option<f32> = None;
            if let TimelineDrag::LoopEdge { start } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                let tick = snap_tick(
                    ((pos.x - ruler_origin_x).max(0.0) / px_per_tick) as u64,
                    snap_step,
                )
                .min(canvas_ticks);
                let region = &mut project.transport.loop_region;
                let next = if start {
                    tick.min(region.end_tick.saturating_sub(1))
                } else {
                    tick.max(region.start_tick.saturating_add(1))
                };
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    let endpoint = if start {
                        &mut region.start_tick
                    } else {
                        &mut region.end_tick
                    };
                    if *endpoint != next {
                        *endpoint = next;
                        out.loop_changed = true;
                        out.discrete_edited = true;
                    }
                } else {
                    // Painted after the ruler background below, or it would be covered.
                    loop_edge_preview_x = Some(ruler_origin_x + next as f32 * px_per_tick);
                }
            }
            let mut loop_new_preview: Option<(f32, f32)> = None;
            if let TimelineDrag::LoopNew { anchor } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                let tick = ruler_tick_at(pos.x);
                let min_len = snap_step.max(1);
                let (mut start, mut end) = (anchor.min(tick), anchor.max(tick));
                if end - start < min_len {
                    end = (start + min_len).min(canvas_ticks.max(min_len));
                    start = end.saturating_sub(min_len);
                }
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    let region = &mut project.transport.loop_region;
                    if (region.start_tick, region.end_tick, region.enabled) != (start, end, true) {
                        region.start_tick = start;
                        region.end_tick = end;
                        region.enabled = true;
                        out.loop_changed = true;
                        out.discrete_edited = true;
                    }
                } else {
                    loop_new_preview = Some((
                        ruler_origin_x + start as f32 * px_per_tick,
                        ruler_origin_x + end as f32 * px_per_tick,
                    ));
                }
            }
            if let TimelineDrag::Marker { id } = self.drag
                && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
            {
                project.move_marker(id, ruler_tick_at(pos.x));
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                if release {
                    out.discrete_edited = true;
                } else {
                    out.gesture_active = true;
                }
            }
            let clicked_marker = ruler_resp
                .interact_pointer_pos()
                .filter(|_| ruler_resp.clicked() || ruler_resp.double_clicked())
                .and_then(marker_at);
            if (ruler_resp.clicked()
                || (ruler_resp.dragged() && self.drag == TimelineDrag::ScrubbingRuler))
                && let Some(pos) = ruler_resp.interact_pointer_pos()
            {
                *editor_focus = EditorFocus::Timeline;
                let tick = (((pos.x - ruler_origin_x).max(0.0) / px_per_tick).round() as u64)
                    .min(canvas_ticks);
                if ruler_resp.clicked()
                    || ruler_resp.drag_started()
                    || self.last_ruler_seek != Some(tick)
                {
                    self.last_ruler_seek = Some(tick);
                    out.seek_tick = Some(tick);
                }
            }

            // A click on a flag jumps exactly to its marker; a double-click renames it.
            if let Some(id) = clicked_marker
                && let Some(marker) = project.markers.iter().find(|m| m.id == id)
            {
                out.seek_tick = Some(marker.tick);
                self.last_ruler_seek = Some(marker.tick);
                if ruler_resp.double_clicked() {
                    self.marker_renaming = Some((id, marker.name.clone(), false));
                }
            }

            let rp = ui.painter_at(ruler_viewport_rect);
            rp.rect_filled(
                ruler_viewport_rect,
                0.0,
                egui::Color32::from_rgb(24, 28, 36),
            );
            if ruler_resp.has_focus() {
                rp.rect_stroke(
                    ruler_viewport_rect,
                    2.0,
                    egui::Stroke::new(2.0, theme::role::FOCUS),
                    egui::StrokeKind::Inside,
                );
            }

            let loop_region = project.transport.loop_region;
            if loop_region.enabled && loop_region.is_valid() {
                let lx0 = ruler_origin_x + (loop_region.start_tick as f32) * px_per_tick;
                let lx1 = ruler_origin_x + (loop_region.end_tick as f32) * px_per_tick;
                let bracket = egui::Rect::from_min_max(
                    egui::pos2(lx0, ruler_viewport_rect.top()),
                    egui::pos2(lx1, ruler_viewport_rect.bottom()),
                );
                rp.rect_filled(
                    bracket,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(250, 194, 72, 42),
                );
                rp.line_segment(
                    [
                        egui::pos2(lx0, ruler_viewport_rect.top() + 1.0),
                        egui::pos2(lx1, ruler_viewport_rect.top() + 1.0),
                    ],
                    egui::Stroke::new(3.0, egui::Color32::from_rgb(250, 194, 72)),
                );
                for x in [lx0, lx1] {
                    rp.vline(
                        x,
                        ruler_viewport_rect.y_range(),
                        egui::Stroke::new(2.0, theme::role::LOOP),
                    );
                }
            }

            let punch = project.transport.punch_region;
            if (punch.punch_in || punch.punch_out) && punch.is_valid() {
                let px0 = ruler_origin_x + (punch.start_tick as f32) * px_per_tick;
                let px1 = ruler_origin_x + (punch.end_tick as f32) * px_per_tick;
                let bar = egui::Rect::from_min_max(
                    egui::pos2(px0, ruler_viewport_rect.bottom() - 5.0),
                    egui::pos2(px1, ruler_viewport_rect.bottom() - 1.0),
                );
                rp.rect_filled(bar, 1.0, theme::role::RECORD.gamma_multiply(0.85));
                for x in [px0, px1] {
                    rp.vline(
                        x,
                        (ruler_viewport_rect.bottom() - 8.0)..=ruler_viewport_rect.bottom(),
                        egui::Stroke::new(2.0, theme::role::RECORD),
                    );
                }
            }

            if let Some((x0, x1)) = loop_new_preview {
                let band = egui::Rect::from_x_y_ranges(x0..=x1, ruler_viewport_rect.y_range());
                rp.rect_filled(
                    band,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(250, 194, 72, 60),
                );
                for x in [x0, x1] {
                    rp.vline(
                        x,
                        ruler_viewport_rect.y_range(),
                        egui::Stroke::new(2.0, theme::role::LOOP),
                    );
                }
            }
            if let Some(x) = loop_edge_preview_x {
                rp.vline(
                    x,
                    ruler_viewport_rect.y_range(),
                    egui::Stroke::new(2.0, theme::role::LOOP),
                );
            }

            for beat in visible_beats(
                ruler_origin_x,
                ruler_viewport_rect,
                self.pixels_per_beat,
                canvas_beats,
                beat_stride,
            ) {
                let x = ruler_origin_x + (beat as f32) * self.pixels_per_beat;
                let is_bar = beat.is_multiple_of(beats_per_bar);
                let tick_top = if is_bar {
                    ruler_viewport_rect.top()
                } else {
                    ruler_viewport_rect.center().y
                };
                rp.line_segment(
                    [
                        egui::pos2(x, tick_top),
                        egui::pos2(x, ruler_viewport_rect.bottom()),
                    ],
                    egui::Stroke::new(
                        if is_bar { 1.5 } else { 1.0 },
                        if is_bar {
                            egui::Color32::from_rgb(108, 122, 144)
                        } else {
                            egui::Color32::from_rgb(56, 64, 78)
                        },
                    ),
                );
                if is_bar
                    && beat < canvas_beats
                    && (beat / beats_per_bar).is_multiple_of(label_stride)
                {
                    let bar_num = (beat / beats_per_bar) + 1;
                    rp.text(
                        egui::pos2(x + 4.0, ruler_viewport_rect.top() + 4.0),
                        egui::Align2::LEFT_TOP,
                        format!("{bar_num}"),
                        egui::FontId::monospace(11.0),
                        egui::Color32::from_rgb(192, 204, 220),
                    );
                }
            }

            let mut marker_rename_rect = None;
            for (id, flag) in &marker_flags {
                let Some(marker) = project.markers.iter().find(|m| m.id == *id) else {
                    continue;
                };
                let x = flag.left();
                rp.vline(
                    x,
                    ruler_viewport_rect.y_range(),
                    egui::Stroke::new(1.5, MARKER_COLOR),
                );
                rp.rect_filled(
                    *flag,
                    egui::CornerRadius {
                        nw: 0,
                        ne: 3,
                        sw: 0,
                        se: 3,
                    },
                    MARKER_COLOR,
                );
                rp.with_clip_rect(flag.intersect(ruler_viewport_rect)).text(
                    egui::pos2(x + 4.0, flag.center().y),
                    egui::Align2::LEFT_CENTER,
                    &marker.name,
                    marker_font.clone(),
                    egui::Color32::from_rgb(28, 22, 20),
                );
                ui.painter().with_clip_rect(lanes_viewport).vline(
                    x,
                    lanes_viewport.y_range(),
                    egui::Stroke::new(1.0, MARKER_COLOR.gamma_multiply(0.35)),
                );
                if self.marker_renaming.as_ref().is_some_and(|r| r.0 == *id) {
                    marker_rename_rect = Some(*flag);
                }
            }
            self.show_marker_rename(ui, project, marker_rename_rect, &mut out);

            tempo_lane::ruler_marks(
                &rp,
                ruler_viewport_rect,
                ruler_origin_x,
                px_per_tick,
                &project.tempo_points,
            );
            let ruler_playhead_x = ruler_origin_x + (playhead_tick as f32) * px_per_tick;
            if ruler_playhead_x >= ruler_viewport_rect.left()
                && ruler_playhead_x <= ruler_viewport_rect.right()
            {
                rp.line_segment(
                    [
                        egui::pos2(ruler_playhead_x, ruler_viewport_rect.top()),
                        egui::pos2(ruler_playhead_x, ruler_viewport_rect.bottom()),
                    ],
                    egui::Stroke::new(2.0, egui::Color32::from_rgb(110, 232, 255)),
                );
            }
        }

        // Delete selected MIDI or audio clip on Delete/Backspace when timeline has exclusive focus.
        let owns_shortcuts = *editor_focus == EditorFocus::Timeline
            && crate::editor_shortcuts_allowed(ui.ctx())
            && (clip_has_focus || !ui.ctx().text_edit_focused());
        if owns_shortcuts {
            if ui.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::D,
                )
            }) && let Some(track) = *selected_track_id
            {
                out.duplicate_track_id = Some(track);
            }
            if crate::key_pressed_once(ui, egui::Key::M) && ui.input(|i| i.modifiers.is_none()) {
                project.add_marker(playhead_tick);
                out.discrete_edited = true;
                out.status =
                    Some("Added a marker at the playhead (drag its flag to move it)".to_owned());
            }
            for (key, forward) in [(egui::Key::ArrowLeft, false), (egui::Key::ArrowRight, true)] {
                if !theme::slider_has_focus(ui.ctx())
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, key))
                    && let Some(marker) = project.adjacent_marker(playhead_tick, forward)
                {
                    out.seek_tick = Some(marker.tick);
                }
            }
            let edit = crate::clipboard::edit_shortcuts(ui);
            let delete = crate::key_pressed_once(ui, egui::Key::Delete)
                || crate::key_pressed_once(ui, egui::Key::Backspace);
            let has_selection = !self.selection.is_empty();
            if edit.select_all {
                actions.push(ClipAction::SelectAll);
            } else if has_selection && edit.cut {
                actions.push(ClipAction::Cut);
            } else if has_selection && edit.copy {
                actions.push(ClipAction::Copy);
            } else if has_selection && delete {
                actions.push(ClipAction::Delete);
            } else if has_selection && edit.duplicate {
                actions.push(ClipAction::Duplicate);
            } else if has_selection && edit.loop_selection {
                actions.push(ClipAction::LoopSelection);
            } else if self.selection.len() == 1 && edit.split {
                actions.push(ClipAction::Split);
            } else if self.selection.len() > 1
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::J))
            {
                actions.push(ClipAction::Join);
            } else if has_selection
                && crate::key_pressed_once(ui, egui::Key::Num0)
                && ui.input(|i| i.modifiers.is_none())
            {
                actions.push(ClipAction::ToggleMute);
            } else if crate::key_pressed_once(ui, egui::Key::F2) {
                // F2 renames the one selected clip, otherwise the selected track.
                if self.selection.len() == 1 {
                    actions.push(ClipAction::Rename);
                } else if let Some(track) =
                    selected_track_id.and_then(|id| project.tracks.iter().find(|t| t.id == id))
                {
                    self.renaming = Some((track.id, track.name.clone(), false));
                }
            }
            if let (Some(item), Some(track)) = (edit.paste, *selected_track_id) {
                actions.push(ClipAction::Paste {
                    track,
                    tick: snap_tick_floor(playhead_tick, snap_step),
                    item,
                });
            }
        }
        for action in actions {
            self.apply_clip_action(
                ui,
                project,
                action,
                selected_track_id,
                selected_clip,
                playhead_tick,
                &mut out,
            );
        }
        if owns_shortcuts && !theme::slider_has_focus(ui.ctx()) {
            if selected_clip.is_some() && crate::key_pressed_once(ui, egui::Key::Enter) {
                out.open_clip_editor = true;
            }
            self.navigate_clips(
                ui,
                project,
                selected_track_id,
                selected_clip,
                playhead_tick,
                snap_step.max(1),
                &mut out,
            );
        }

        // Clip moves and trims only change the project on release. Holding them as a gesture
        // takes the undo snapshot once at the start instead of cloning the project every
        // frame of the drag.
        if !release
            && matches!(
                self.drag,
                TimelineDrag::Moving { .. }
                    | TimelineDrag::Trimming { .. }
                    | TimelineDrag::Slip { .. }
            )
        {
            out.gesture_active = true;
        }
        if release {
            self.drag = TimelineDrag::None;
        }

        self.take_pill_rects = std::mem::take(&mut self.take_pill_rects_next);
        self.show_take_menu(ui, project, &mut out);
        self.show_clip_rename(ui, project, rename_rect, &mut out);
        theme::pane_focus_frame(ui, pane_top, *editor_focus == EditorFocus::Timeline);
        out
    }

    /// Height of one track row (lane and header).
    pub(crate) fn row_height(&self) -> f32 {
        ROW_HEIGHTS[self.row_height_index]
    }

    /// Inline name field over a marker flag. Enter or clicking away keeps the name;
    /// Escape cancels.
    fn show_marker_rename(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        rect: Option<egui::Rect>,
        out: &mut TimelineOutput,
    ) {
        let Some((id, draft, focused)) = self.marker_renaming.as_mut() else {
            return;
        };
        let Some(rect) = rect else {
            if *focused {
                self.marker_renaming = None;
            }
            return;
        };
        let id = *id;
        let response = egui::Area::new(egui::Id::unique("timeline_marker_rename"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_top() - egui::vec2(1.0, 4.0))
            .show(ui.ctx(), |ui| {
                ui.add(
                    egui::TextEdit::singleline(draft)
                        .desired_width(rect.width().max(120.0))
                        .font(egui::TextStyle::Small)
                        .hint_text("Marker name"),
                )
            })
            .inner;
        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !*focused {
            response.request_focus();
            *focused = true;
            return;
        }
        if response.lost_focus() || !response.has_focus() || cancel {
            let name = draft.clone();
            self.marker_renaming = None;
            if !cancel && project.rename_marker(id, &name) {
                out.discrete_edited = true;
            }
        }
    }

    fn start_clip_rename(&mut self, project: &Project, track: u64, clip: SelectedClip) {
        let name = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).map(|c| c.name.clone()),
            SelectedClip::Audio(id) => project.audio_clip(track, id).map(|c| c.name.clone()),
        };
        if let Some(name) = name {
            self.clip_renaming = Some((track, clip, name, false));
        }
    }

    /// Inline name field over the renamed clip's header. Enter or clicking away keeps
    /// the name; Escape cancels. Scrolled out of view, the rename is dropped.
    /// Floating take switcher opened from a clip's "Take N/M ▾" pill.
    fn show_take_menu(&mut self, ui: &egui::Ui, project: &mut Project, out: &mut TimelineOutput) {
        let Some((track_id, clip)) = self.take_menu else {
            return;
        };
        let Some(rect) = self
            .take_pill_rects
            .iter()
            .find(|(track, selected, _)| *track == track_id && *selected == clip)
            .map(|(_, _, rect)| *rect)
        else {
            self.take_menu = None;
            return;
        };
        let (take_count, active) = match clip {
            SelectedClip::Midi(id) => project
                .clip(track_id, id)
                .map_or((0, 0), |c| (c.takes.len(), c.active_take)),
            SelectedClip::Audio(id) => project
                .audio_clip(track_id, id)
                .map_or((0, 0), |c| (c.takes.len(), c.active_take)),
        };
        if take_count == 0 {
            self.take_menu = None;
            return;
        }
        // Dismiss on a press outside the pill and its menu footprint.
        let menu_rect = egui::Rect::from_min_size(
            rect.left_bottom(),
            egui::vec2(140.0, take_count as f32 * 26.0 + 12.0),
        );
        if ui.input(|i| i.pointer.primary_pressed())
            && let Some(pos) = ui.input(|i| i.pointer.press_origin())
            && !rect.contains(pos)
            && !menu_rect.contains(pos)
        {
            self.take_menu = None;
            return;
        }
        let mut chosen: Option<usize> = None;
        egui::Area::new(egui::Id::unique("timeline_take_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_bottom())
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(130.0);
                    for index in 0..take_count {
                        let label = format!(
                            "Take {} {}",
                            index + 1,
                            if index == active { "✓" } else { "" }
                        );
                        if ui.button(label).clicked() {
                            chosen = Some(index);
                        }
                    }
                });
            });
        if let Some(index) = chosen {
            self.take_menu = None;
            let changed = match clip {
                SelectedClip::Midi(id) => project.set_midi_clip_take(track_id, id, index),
                SelectedClip::Audio(id) => project.set_audio_clip_take(track_id, id, index),
            };
            if changed {
                mark_clip_edit(out, clip);
            }
        }
    }

    fn show_clip_rename(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        rect: Option<egui::Rect>,
        out: &mut TimelineOutput,
    ) {
        let Some((track, clip, draft, focused)) = self.clip_renaming.as_mut() else {
            return;
        };
        let Some(rect) = rect.filter(|r| r.width() > 24.0) else {
            // A rename started by a menu or F2 runs after painting, so the header isn't
            // known until next frame. Drop it only once it has actually been shown.
            if *focused {
                self.clip_renaming = None;
            } else {
                ui.ctx().request_repaint();
            }
            return;
        };
        let (track, clip) = (*track, *clip);
        let width = rect.width().max(140.0);
        let response = egui::Area::new(egui::Id::unique("timeline_clip_rename"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_top() - egui::vec2(1.0, 3.0))
            .show(ui.ctx(), |ui| {
                ui.add(
                    egui::TextEdit::singleline(draft)
                        .desired_width(width)
                        .font(egui::TextStyle::Small)
                        .hint_text("Clip name"),
                )
            })
            .inner;
        let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !*focused {
            response.request_focus();
            *focused = true;
            return;
        }
        if !(response.lost_focus() || !response.has_focus() || cancel) {
            return;
        }
        let name = draft.trim().to_owned();
        self.clip_renaming = None;
        if cancel || name.is_empty() {
            return;
        }
        let slot = match clip {
            SelectedClip::Midi(id) => project.clip_mut(track, id).map(|c| &mut c.name),
            SelectedClip::Audio(id) => project.audio_clip_mut(track, id).map(|c| &mut c.name),
        };
        if let Some(slot) = slot
            && *slot != name
        {
            out.status = Some(format!("Renamed clip “{slot}” to “{name}”"));
            *slot = name;
            out.discrete_edited = true;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn navigate_clips(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        playhead: u64,
        step: u64,
        out: &mut TimelineOutput,
    ) {
        let Some(key) = [
            egui::Key::ArrowLeft,
            egui::Key::ArrowRight,
            egui::Key::ArrowUp,
            egui::Key::ArrowDown,
        ]
        .into_iter()
        .find(|&key| crate::key_pressed_once(ui, key)) else {
            return;
        };
        let Some(track) = *selected_track else {
            return;
        };
        let index = project
            .tracks
            .iter()
            .position(|row| row.id == track)
            .unwrap_or_default();
        let visible: Vec<usize> = (0..project.tracks.len())
            .filter(|&i| !self.track_hidden(project, i))
            .collect();
        let target = match key {
            egui::Key::ArrowUp | egui::Key::ArrowDown => {
                let pos = visible.iter().position(|&i| i == index).unwrap_or_default();
                let next_pos = if key == egui::Key::ArrowUp {
                    pos.saturating_sub(1)
                } else {
                    (pos + 1).min(visible.len().saturating_sub(1))
                };
                visible.get(next_pos).copied().unwrap_or(index)
            }
            _ => index,
        };
        let target_id = project.tracks[target].id;
        let current = selected_clip
            .and_then(|clip| clip.bounds(project, track))
            .map_or(playhead, |(tick, _)| tick);
        let alt_down = ui.input(|input| {
            input.modifiers.alt
                || input.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::Key {
                            key: event_key,
                            pressed: true,
                            repeat: false,
                            modifiers,
                            ..
                        } if *event_key == key && modifiers.alt
                    )
                })
        });
        if alt_down && self.selection.len() > 1 {
            let ticks = match key {
                egui::Key::ArrowLeft => -(step as i64),
                egui::Key::ArrowRight => step as i64,
                _ => 0,
            };
            let tracks = target as i64 - index as i64;
            let group = self.selection.clone();
            if let Some(moved) =
                clipboard::move_clips(project, &group, ticks, tracks, self.auto_follow)
            {
                mark_group_edit(out, &moved);
                if let Some(&(t, c)) = moved.iter().find(|(_, c)| Some(*c) == *selected_clip) {
                    *selected_track = Some(t);
                    self.reveal_clip(ui, project, t, c);
                }
                self.selection = moved;
            }
            return;
        }
        if alt_down {
            if let Some(clip) = *selected_clip {
                let tick = match key {
                    egui::Key::ArrowLeft => current.saturating_sub(step),
                    egui::Key::ArrowRight => current.saturating_add(step),
                    _ => current,
                };
                if clip.move_to(project, track, target_id, tick) {
                    if self.auto_follow
                        && let Some((_, len)) = clip.bounds(project, target_id)
                    {
                        project.carry_automation_on_move(
                            track,
                            target_id,
                            current,
                            current + len,
                            tick as i64 - current as i64,
                        );
                    }
                    mark_clip_edit(out, clip);
                    *selected_track = Some(target_id);
                    self.pending_scroll_tick = Some(tick);
                }
            }
            return;
        }
        let row = &project.tracks[target];
        if row.is_frozen() {
            *selected_clip = None;
            return;
        }
        let mut clips = row
            .clips
            .iter()
            .map(|clip| (clip.start_tick, SelectedClip::Midi(clip.id)))
            .chain(
                row.audio_clips
                    .iter()
                    .map(|clip| (clip.start_tick, SelectedClip::Audio(clip.id))),
            )
            .collect::<Vec<_>>();
        clips.sort_by_key(|&(tick, _)| tick);
        let next = match key {
            egui::Key::ArrowLeft | egui::Key::ArrowRight => {
                let index = clips
                    .iter()
                    .position(|&(_, clip)| Some(clip) == *selected_clip);
                match (key, index) {
                    (egui::Key::ArrowLeft, Some(index)) => clips.get(index.saturating_sub(1)),
                    (egui::Key::ArrowRight, Some(index)) => {
                        clips.get(index + 1).or_else(|| clips.last())
                    }
                    _ => clips.first(),
                }
            }
            _ => clips
                .iter()
                .min_by_key(|&&(tick, _)| tick.abs_diff(current)),
        };
        *selected_track = Some(target_id);
        *selected_clip = next.map(|&(_, clip)| clip);
        if let Some(&(tick, clip)) = next {
            if self
                .viewport_ticks
                .is_none_or(|(start, end)| tick < start || tick >= end)
            {
                self.pending_scroll_tick = Some(tick);
            }
            ui.memory_mut(|memory| memory.request_focus(clip_widget_id(clip)));
        }
    }

    /// Ctrl+wheel (or trackpad pinch) zooms time around the mouse position.
    fn apply_wheel_zoom(&mut self, ui: &egui::Ui, ticks_per_beat: u64) {
        let Some((area, left, scroll_x)) = self.zoom_anchor else {
            return;
        };
        let (zoom, pointer, alt, wheel) = ui.input(|i| {
            let wheel = i
                .raw
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::MouseWheel { delta, .. } => Some(delta.y),
                    _ => None,
                })
                .sum::<f32>();
            (
                i.zoom_delta(),
                i.pointer.hover_pos(),
                i.modifiers.alt,
                wheel,
            )
        });
        let Some(pointer) = pointer.filter(|p| area.contains(*p)) else {
            return;
        };
        // Alt+wheel steps the track height.
        if alt && wheel != 0.0 {
            self.row_height_index = if wheel > 0.0 {
                (self.row_height_index + 1).min(ROW_HEIGHTS.len() - 1)
            } else {
                self.row_height_index.saturating_sub(1)
            };
            return;
        }
        if (zoom - 1.0).abs() < 1e-4 {
            return;
        }
        let local_x = pointer.x - left;
        let tick_at = |ppb: f32, px: f32| px / (ppb / ticks_per_beat as f32);
        let anchor_tick = tick_at(self.pixels_per_beat, scroll_x + local_x);
        self.pixels_per_beat = (self.pixels_per_beat * zoom).clamp(0.01, 160.0);
        let left_tick = anchor_tick - tick_at(self.pixels_per_beat, local_x);
        self.pending_scroll_tick = Some(left_tick.max(0.0).round() as u64);
    }

    pub(crate) fn scroll_to(&mut self, tick: u64) {
        self.pending_scroll_tick = Some(tick);
    }

    /// Scrolls `clip` into view (if needed) and gives it keyboard focus.
    fn reveal_clip(&mut self, ui: &egui::Ui, project: &Project, track: u64, clip: SelectedClip) {
        if let Some((tick, length)) = clip.bounds(project, track)
            && self
                .viewport_ticks
                .is_none_or(|(start, end)| tick < start || tick.saturating_add(length) > end)
        {
            self.pending_scroll_tick = Some(tick);
        }
        ui.memory_mut(|memory| memory.request_focus(clip_widget_id(clip)));
    }

    /// Keeps the multi-selection consistent with the primary selection owned by the app
    /// (which undo, recording, and other panes may change).
    fn sync_selection(
        &mut self,
        project: &Project,
        track: Option<u64>,
        clip: Option<SelectedClip>,
    ) {
        self.selection
            .retain(|&(t, c)| c.bounds(project, t).is_some());
        match (track, clip) {
            (Some(t), Some(c)) if !self.selection.contains(&(t, c)) => {
                self.selection = vec![(t, c)];
            }
            (_, None) => self.selection.clear(),
            _ => {}
        }
    }

    /// Selects `clips` (the first becomes primary), marks them edited, and scrolls to them.
    fn select_edited(
        &mut self,
        ui: &egui::Ui,
        project: &Project,
        clips: Vec<ClipRef>,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        out: &mut TimelineOutput,
    ) {
        let Some(&(track, clip)) = clips.first() else {
            return;
        };
        mark_group_edit(out, &clips);
        *selected_track = Some(track);
        *selected_clip = Some(clip);
        self.selection = clips;
        self.reveal_clip(ui, project, track, clip);
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_clip_action(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        action: ClipAction,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        playhead: u64,
        out: &mut TimelineOutput,
    ) {
        let sig = project.transport.time_signature;
        let group = self.selection.clone();
        match action {
            ClipAction::Edit => out.open_clip_editor = true,
            ClipAction::Rename => {
                let target = match self.selection.as_slice() {
                    [only] => Some(*only),
                    _ => selected_track.zip(*selected_clip),
                };
                if let Some((track, clip)) = target {
                    self.start_clip_rename(project, track, clip);
                }
            }
            ClipAction::Copy | ClipAction::Cut => {
                let Some(item) = ClipboardItem::from_clips(project, &group) else {
                    out.status = Some("Select clips to copy".to_owned());
                    return;
                };
                let label = clipboard::clips_label(project, &group);
                clipboard::store(ui.ctx(), item);
                if matches!(action, ClipAction::Cut) {
                    mark_group_edit(out, &group);
                    clipboard::delete_clips(project, &group, self.auto_follow);
                    self.selection.clear();
                    *selected_clip = None;
                    out.status = Some(format!("Cut {label}"));
                } else {
                    out.status = Some(format!("Copied {label}"));
                }
            }
            ClipAction::Delete => {
                let label = clipboard::clips_label(project, &group);
                mark_group_edit(out, &group);
                clipboard::delete_clips(project, &group, self.auto_follow);
                self.selection.clear();
                *selected_clip = None;
                out.status = Some(format!("Deleted {label}"));
            }
            ClipAction::Paste { track, tick, item } => {
                if project.track(track).is_some_and(daw_core::Track::is_frozen) {
                    out.status = Some("Unfreeze the track before pasting clips".to_owned());
                    return;
                }
                let ClipboardItem::Clips(clips) = item else {
                    out.status =
                        Some("The clipboard holds notes: paste them in the piano roll".to_owned());
                    return;
                };
                let pasted = clipboard::paste_clips(project, track, tick, &clips);
                out.status = Some(format!(
                    "Pasted {} at {}",
                    clipboard::clips_label(project, &pasted),
                    daw_core::tick_to_musical_position(tick, sig)
                ));
                self.select_edited(ui, project, pasted, selected_track, selected_clip, out);
            }
            ClipAction::LoopSelection => {
                if let Some((start, end)) = clipboard::group_span(project, &group) {
                    let region = &mut project.transport.loop_region;
                    region.start_tick = start;
                    region.end_tick = end.max(start + 1);
                    region.enabled = true;
                    out.loop_changed = true;
                    out.discrete_edited = true;
                    out.status = Some(format!(
                        "Looping {} to {}",
                        daw_core::tick_to_musical_position(start, sig),
                        daw_core::tick_to_musical_position(end, sig)
                    ));
                }
            }
            ClipAction::Duplicate => {
                let copies = clipboard::duplicate_clips(project, &group, self.auto_follow);
                out.status = Some(format!(
                    "Duplicated {}",
                    clipboard::clips_label(project, &copies)
                ));
                self.select_edited(ui, project, copies, selected_track, selected_clip, out);
            }
            ClipAction::Split => {
                if let (Some(track), Some(clip)) = (*selected_track, *selected_clip)
                    && let Some(right) = clip.split(project, track, playhead)
                {
                    mark_clip_edit(out, clip);
                    *selected_clip = Some(right);
                    self.selection = vec![(track, right)];
                } else {
                    out.status = Some("Move the playhead inside the clip to split it".to_owned());
                }
            }
            ClipAction::Join => {
                if let Some((track, ids)) = joinable_midi_clips(&self.selection)
                    && let Some(joined) = project.join_clips(track, &ids)
                {
                    let clip = SelectedClip::Midi(joined);
                    mark_clip_edit(out, clip);
                    *selected_track = Some(track);
                    *selected_clip = Some(clip);
                    self.selection = vec![(track, clip)];
                    out.status = Some(format!("Joined {} clips", ids.len()));
                } else {
                    out.status = Some(
                        "Select two or more MIDI clips on the same track to join them".to_owned(),
                    );
                }
            }
            ClipAction::Locate(path) => out.relink_path = Some(path),
            ClipAction::FollowTempo(enabled) => {
                let tempo = project.tempo_map();
                let targets = audio_targets(&group, *selected_track, *selected_clip);
                for &(track, id) in &targets {
                    if let Some(clip) = project.audio_clip_mut(track, id) {
                        clip.set_follow_tempo(enabled, &tempo);
                    }
                }
                out.audio_clips_dirty = true;
                out.discrete_edited = true;
                let noun = clipboard::count_label(targets.len(), "audio clip");
                out.status = Some(if enabled {
                    format!("{noun} now follow the project tempo")
                } else {
                    format!("{noun} now keep their original speed")
                });
            }
            ClipAction::ToggleMute => {
                let targets: Vec<ClipRef> = if group.is_empty() {
                    selected_track
                        .zip(*selected_clip)
                        .map(|pair| vec![pair])
                        .unwrap_or_default()
                } else {
                    group.clone()
                };
                let mut changed = false;
                for (track_id, clip_ref) in &targets {
                    match clip_ref {
                        SelectedClip::Midi(id) => {
                            if let Some(clip) = project.clip_mut(*track_id, *id) {
                                clip.muted = !clip.muted;
                                changed = true;
                            }
                        }
                        SelectedClip::Audio(id) => {
                            if let Some(clip) = project.audio_clip_mut(*track_id, *id) {
                                clip.muted = !clip.muted;
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    if targets
                        .iter()
                        .any(|(_, c)| matches!(c, SelectedClip::Audio(_)))
                    {
                        out.audio_clips_dirty = true;
                    }
                    if targets
                        .iter()
                        .any(|(_, c)| matches!(c, SelectedClip::Midi(_)))
                    {
                        out.sequence_dirty = true;
                    }
                    out.discrete_edited = true;
                    out.status = Some("Toggled clip mute (0)".to_owned());
                }
            }
            ClipAction::SetClipColor(color) => {
                let targets: Vec<ClipRef> = if group.is_empty() {
                    selected_track
                        .zip(*selected_clip)
                        .map(|pair| vec![pair])
                        .unwrap_or_default()
                } else {
                    group.clone()
                };
                for (track_id, clip_ref) in &targets {
                    match clip_ref {
                        SelectedClip::Midi(id) => {
                            if let Some(clip) = project.clip_mut(*track_id, *id) {
                                clip.color = color;
                            }
                        }
                        SelectedClip::Audio(id) => {
                            if let Some(clip) = project.audio_clip_mut(*track_id, *id) {
                                clip.color = color;
                            }
                        }
                    }
                }
                out.discrete_edited = true;
            }
            ClipAction::LoopClip(enabled) => {
                let changed = match *selected_clip {
                    Some(SelectedClip::Midi(id)) => (*selected_track)
                        .is_some_and(|track| project.set_clip_looped(track, id, enabled)),
                    Some(SelectedClip::Audio(id)) => (*selected_track)
                        .is_some_and(|track| project.set_audio_clip_looped(track, id, enabled)),
                    None => false,
                };
                if changed && let Some(clip) = *selected_clip {
                    mark_clip_edit(out, clip);
                }
            }
            ClipAction::ExpandTakes => {
                let Some(track) = *selected_track else {
                    return;
                };
                match *selected_clip {
                    Some(SelectedClip::Midi(id)) => {
                        let Some(source) = project.clip(track, id).cloned() else {
                            return;
                        };
                        for (position, index) in (0..source.takes.len())
                            .filter(|&i| i != source.active_take)
                            .enumerate()
                        {
                            let mut copy = source.clone();
                            copy.id = project.allocate_id();
                            copy.start_tick =
                                source.start_tick + (position as u64 + 1) * source.length_ticks;
                            copy.name = format!("{} (Take {})", source.name, index + 1);
                            copy.reassign_note_ids(|| project.allocate_id());
                            let new_id = copy.id;
                            project.track_mut(track).unwrap().clips.push(copy);
                            project.set_midi_clip_take(track, new_id, index);
                            // The copy materialises one take; it must not keep
                            // the source's take lane (stale mirror + dup ids).
                            if let Some(clip) = project.clip_mut(track, new_id) {
                                clip.takes.clear();
                                clip.active_take = 0;
                            }
                        }
                    }
                    Some(SelectedClip::Audio(id)) => {
                        let Some(source) = project.audio_clip(track, id).cloned() else {
                            return;
                        };
                        for (position, index) in (0..source.takes.len())
                            .filter(|&i| i != source.active_take)
                            .enumerate()
                        {
                            let mut copy = source.clone();
                            copy.id = project.allocate_id();
                            copy.start_tick =
                                source.start_tick + (position as u64 + 1) * source.length_ticks;
                            copy.name = format!("{} (Take {})", source.name, index + 1);
                            let new_id = copy.id;
                            project.track_mut(track).unwrap().audio_clips.push(copy);
                            project.set_audio_clip_take(track, new_id, index);
                            if let Some(clip) = project.audio_clip_mut(track, new_id) {
                                clip.takes.clear();
                                clip.active_take = 0;
                            }
                        }
                    }
                    None => return,
                }
                if let Some(clip) = *selected_clip {
                    mark_clip_edit(out, clip);
                }
                out.status = Some("Expanded takes into clips".to_owned());
            }
            ClipAction::FlattenTake => {
                let Some(track) = *selected_track else {
                    return;
                };
                let changed = match *selected_clip {
                    Some(SelectedClip::Midi(id)) => {
                        project.clip_mut(track, id).is_some_and(|clip| {
                            let changed = !clip.takes.is_empty();
                            clip.takes.clear();
                            clip.active_take = 0;
                            changed
                        })
                    }
                    Some(SelectedClip::Audio(id)) => {
                        project.audio_clip_mut(track, id).is_some_and(|clip| {
                            let changed = !clip.takes.is_empty();
                            clip.takes.clear();
                            clip.active_take = 0;
                            changed
                        })
                    }
                    None => false,
                };
                if changed && let Some(clip) = *selected_clip {
                    mark_clip_edit(out, clip);
                }
            }
            ClipAction::InsertSilence | ClipAction::DeleteTime | ClipAction::DuplicateTime => {
                let region = project.transport.loop_region;
                if region.enabled && region.is_valid() {
                    match action {
                        ClipAction::InsertSilence => {
                            project.insert_time(region.start_tick, region.length_ticks())
                        }
                        ClipAction::DeleteTime => {
                            project.delete_time(region.start_tick, region.end_tick)
                        }
                        _ => project.duplicate_time(region.start_tick, region.end_tick),
                    }
                    out.sequence_dirty = true;
                    out.audio_clips_dirty = true;
                    out.full_engine_sync = true;
                    out.discrete_edited = true;
                    out.status = Some(match action {
                        ClipAction::InsertSilence => "Inserted loop length of silence".to_owned(),
                        ClipAction::DeleteTime => "Deleted loop time (ripple)".to_owned(),
                        _ => "Duplicated loop section".to_owned(),
                    });
                }
            }
            ClipAction::Process(process) => {
                out.clip_process = Some((
                    process,
                    audio_targets(&group, *selected_track, *selected_clip),
                ));
            }
            ClipAction::NewClip { track, tick } => {
                let number = project.track(track).map_or(0, |t| t.clips.len()) + 1;
                if let Some(id) = project.add_clip(
                    track,
                    format!("Clip {number}"),
                    tick,
                    2 * sig.ticks_per_bar(),
                ) {
                    let clip = SelectedClip::Midi(id);
                    self.select_edited(
                        ui,
                        project,
                        vec![(track, clip)],
                        selected_track,
                        selected_clip,
                        out,
                    );
                }
            }
            ClipAction::SelectAll => {
                self.selection = project
                    .tracks
                    .iter()
                    .filter(|track| !track.is_frozen())
                    .flat_map(|t| {
                        t.clips
                            .iter()
                            .map(move |c| (t.id, SelectedClip::Midi(c.id)))
                            .chain(
                                t.audio_clips
                                    .iter()
                                    .map(move |c| (t.id, SelectedClip::Audio(c.id))),
                            )
                    })
                    .collect();
                if let Some(&(track, clip)) = self
                    .selection
                    .iter()
                    .find(|e| Some(e.1) == *selected_clip)
                    .or(self.selection.first())
                {
                    *selected_track = Some(track);
                    *selected_clip = Some(clip);
                }
                out.status = Some(format!(
                    "Selected {}",
                    clipboard::count_label(self.selection.len(), "clip")
                ));
            }
        }
    }
}

/// An arrangement edit requested from a menu or shortcut, applied to the selection.
enum ClipAction {
    Edit,
    Rename,
    Copy,
    Cut,
    Paste {
        track: u64,
        tick: u64,
        item: ClipboardItem,
    },
    Duplicate,
    LoopSelection,
    Split,
    Join,
    Delete,
    ToggleMute,
    SetClipColor(Option<u8>),
    Locate(std::path::PathBuf),
    FollowTempo(bool),
    LoopClip(bool),
    ExpandTakes,
    FlattenTake,
    InsertSilence,
    DeleteTime,
    DuplicateTime,
    Process(crate::clip_process::ClipProcess),
    NewClip {
        track: u64,
        tick: u64,
    },
    SelectAll,
}

/// The audio clips an audio-only action applies to: the selection, else the selected clip.
fn audio_targets(
    group: &[ClipRef],
    track: Option<u64>,
    clip: Option<SelectedClip>,
) -> Vec<(u64, u64)> {
    let fallback = track.zip(clip);
    let refs = if group.is_empty() {
        fallback.as_slice()
    } else {
        group
    };
    refs.iter()
        .filter_map(|&(track, clip)| match clip {
            SelectedClip::Audio(id) => Some((track, id)),
            SelectedClip::Midi(_) => None,
        })
        .collect()
}

/// The shared track and clip IDs when `group` is two or more MIDI clips on one track.
fn joinable_midi_clips(group: &[ClipRef]) -> Option<(u64, Vec<u64>)> {
    let (track, _) = *group.first()?;
    let ids = group
        .iter()
        .map(|&(owner, clip)| match clip {
            SelectedClip::Midi(id) if owner == track => Some(id),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (ids.len() >= 2).then_some((track, ids))
}

fn mark_group_edit(out: &mut TimelineOutput, clips: &[ClipRef]) {
    for &(_, clip) in clips {
        mark_clip_edit(out, clip);
    }
}

/// "Paste" entry backed by the in-app clipboard (menus can't read the OS clipboard).
fn paste_menu_item(ui: &mut egui::Ui, track: u64, tick: u64, label: &str) -> Option<ClipAction> {
    let item = clipboard::in_app(ui.ctx()).filter(|item| matches!(item, ClipboardItem::Clips(_)));
    let button =
        egui::Button::new(label).shortcut_text(clipboard::shortcut_text(ui.ctx(), egui::Key::V));
    let clicked = ui
        .add_enabled(item.is_some(), button)
        .on_disabled_hover_text("Copy a clip first")
        .clicked();
    clicked
        .then_some(item)
        .flatten()
        .map(|item| ClipAction::Paste { track, tick, item })
}

/// Renders downsampled min/max waveform peak columns inside `rect` without scanning PCM samples.
pub fn draw_waveform_peaks(
    painter: &egui::Painter,
    rect: egui::Rect,
    peaks: &[(f32, f32)],
    start_frac: f64,
    span_frac: f64,
    gain: f32,
    color: egui::Color32,
) {
    draw_waveform(painter, rect, peaks, gain, color, |u| {
        start_frac + u * span_frac
    });
}

fn draw_arranged_waveform(
    painter: &egui::Painter,
    rect: egui::Rect,
    audio: &daw_core::DecodedAudio,
    clip: &daw_core::AudioClip,
    tempo: &daw_core::TempoMap,
    color: egui::Color32,
) {
    let source_secs = audio.duration_secs().max(1e-6);
    if clip.looped {
        // Repeat the source window once per loop cycle across the clip.
        let cycle = clip.loop_cycle_ticks().max(1);
        let len = clip.length_ticks.max(1);
        let window = clip.source_duration_secs(tempo);
        let mut seg_start = 0_u64;
        let mut painted = 0_u64;
        while seg_start < len && painted < daw_core::MAX_LOOP_ITERATIONS_PER_CLIP {
            let seg_end = (seg_start + cycle).min(len);
            let x0 = rect.left() + rect.width() * (seg_start as f32 / len as f32);
            let x1 = rect.left() + rect.width() * (seg_end as f32 / len as f32);
            let sub = egui::Rect::from_min_max(
                egui::pos2(x0, rect.top()),
                egui::pos2(x1.max(x0 + 1.0), rect.bottom()),
            );
            // Every loop segment replays the same source window from the
            // clip offset (matching engine playback), scaled if the final
            // segment is partial.
            let src_start = clip.offset_secs;
            let src_len = ((seg_end - seg_start) as f64 / cycle as f64) * window;
            draw_waveform_peaks(
                painter,
                sub,
                &audio.peaks,
                src_start / source_secs,
                src_len / source_secs,
                clip.gain,
                color,
            );
            seg_start = seg_end;
            painted += 1;
        }
        return;
    }
    let start = tempo.tick_to_seconds(clip.start_tick);
    if clip.follow_tempo {
        // Stretched audio spreads its source window evenly over the clip's beats.
        let duration = clip.source_duration_secs(tempo);
        draw_waveform_peaks(
            painter,
            rect,
            &audio.peaks,
            clip.offset_secs / source_secs,
            duration / source_secs,
            clip.gain,
            color,
        );
    } else if tempo.is_constant() {
        let duration = tempo.tick_to_seconds(clip.end_tick()) - start;
        draw_waveform_peaks(
            painter,
            rect,
            &audio.peaks,
            clip.offset_secs / source_secs,
            duration / source_secs,
            clip.gain,
            color,
        );
    } else {
        draw_waveform(painter, rect, &audio.peaks, clip.gain, color, |u| {
            let tick = clip.start_tick as f64 + u * clip.length_ticks as f64;
            (tempo.tick_to_seconds_f64(tick) - start + clip.offset_secs) / source_secs
        });
    }
}

pub(crate) fn draw_waveform(
    painter: &egui::Painter,
    rect: egui::Rect,
    peaks: &[(f32, f32)],
    gain: f32,
    color: egui::Color32,
    source_fraction: impl Fn(f64) -> f64,
) {
    if peaks.is_empty() || rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }

    let mid_y = rect.center().y;
    let half_h = (rect.height() * 0.48).max(1.0);
    let cols = (rect.width() / 2.0).round().clamp(4.0, 512.0) as usize;
    let dx = rect.width() / (cols as f32);
    let n_bins = peaks.len();
    let gain_scale = gain.clamp(0.0, 2.0);

    painter.line_segment(
        [
            egui::pos2(rect.left(), mid_y),
            egui::pos2(rect.right(), mid_y),
        ],
        egui::Stroke::new(0.6, color.linear_multiply(0.35)),
    );

    for col in 0..cols {
        let u0 = (col as f64) / (cols as f64);
        let u1 = ((col + 1) as f64) / (cols as f64);
        let f0 = source_fraction(u0);
        let f1 = source_fraction(u1);
        if f0 >= 1.0 {
            continue;
        }
        let b0 = ((f0 * n_bins as f64).floor() as usize).min(n_bins - 1);
        let b1 = ((f1.min(1.0) * n_bins as f64).ceil() as usize)
            .max(b0 + 1)
            .min(n_bins);

        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &(bin_lo, bin_hi) in &peaks[b0..b1] {
            lo = lo.min(bin_lo);
            hi = hi.max(bin_hi);
        }
        if !lo.is_finite() || !hi.is_finite() {
            continue;
        }
        let y_top =
            (mid_y - (hi * gain_scale).clamp(-1.0, 1.0) * half_h).clamp(rect.top(), rect.bottom());
        let y_bot =
            (mid_y - (lo * gain_scale).clamp(-1.0, 1.0) * half_h).clamp(rect.top(), rect.bottom());
        let x = rect.left() + (col as f32 + 0.5) * dx;
        painter.line_segment(
            [egui::pos2(x, y_top), egui::pos2(x, y_bot.max(y_top + 1.0))],
            egui::Stroke::new(1.5, color),
        );
    }
}

/// Linear blend from `a` (t = 0) to `b` (t = 1).
fn lerp_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    egui::Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// Clip body tinted with its track's accent color.
/// Appends a track named after its position, registers it with the engine, and
/// selects it.
fn add_track(
    project: &mut Project,
    out: &mut TimelineOutput,
    selected_track_id: &mut Option<u64>,
    selected_clip: &mut Option<SelectedClip>,
    editor_focus: &mut EditorFocus,
) {
    let (tid, cmd) = crate::append_track(project);
    out.commands.push(cmd);
    *selected_track_id = Some(tid);
    *selected_clip = None;
    *editor_focus = EditorFocus::Timeline;
    out.discrete_edited = true;
}

/// Marker flags and their guide lines.
const MARKER_COLOR: egui::Color32 = egui::Color32::from_rgb(255, 150, 110);

/// Height of a clip's name strip (double-click it to rename).
const CLIP_HEADER_HEIGHT: f32 = 15.0;

/// Clip headers round only the top corners, matching the clip body's 4 px radius.
const CLIP_HEADER_RADIUS: egui::CornerRadius = egui::CornerRadius {
    nw: 4,
    ne: 4,
    sw: 0,
    se: 0,
};

/// Unselected lane background (recessed below `palette::BG1`).
const LANE_BG: egui::Color32 = egui::Color32::from_rgb(15, 18, 25);

/// Clip bodies stay dark so their note previews and labels carry the contrast.
fn clip_fill(accent: egui::Color32, selected: bool) -> egui::Color32 {
    lerp_color(LANE_BG, accent, if selected { 0.46 } else { 0.30 })
}

fn clip_outline(accent: egui::Color32, selected: bool) -> egui::Color32 {
    if selected {
        lerp_color(accent, egui::Color32::WHITE, 0.6)
    } else {
        accent
    }
}

fn first_clip_on_track(project: &Project, track_id: u64) -> Option<SelectedClip> {
    let track = project.track(track_id).filter(|t| !t.is_frozen())?;
    track
        .clips
        .first()
        .map(|c| SelectedClip::Midi(c.id))
        .or_else(|| track.audio_clips.first().map(|c| SelectedClip::Audio(c.id)))
}

fn visible_beats(
    origin: f32,
    viewport: egui::Rect,
    pixels_per_beat: f32,
    last_beat: u32,
    stride: u32,
) -> impl Iterator<Item = u32> {
    let first = ((viewport.left() - origin - 40.0) / pixels_per_beat).floor() as u32;
    let last = ((viewport.right() - origin) / pixels_per_beat).ceil() as u32;
    (first / stride * stride..=last.min(last_beat)).step_by(stride as usize)
}

fn clip_rect(
    lane_rect: egui::Rect,
    start_tick: u64,
    length_ticks: u64,
    px_per_tick: f32,
) -> egui::Rect {
    let x0 = lane_rect.left() + (start_tick as f32) * px_per_tick;
    let w = ((length_ticks as f32) * px_per_tick).max(10.0);
    egui::Rect::from_min_max(
        egui::pos2(x0, lane_rect.top() + 3.0),
        egui::pos2(x0 + w, lane_rect.bottom() - 3.0),
    )
}

fn find_any_clip_hit(
    track: &daw_core::Track,
    lane_rect: egui::Rect,
    px_per_tick: f32,
    pos: egui::Pos2,
) -> Option<(SelectedClip, u64, Option<bool>)> {
    // Match visual z-order: Audio clips draw above MIDI clips.
    for ac in track.audio_clips.iter().rev() {
        let cr = clip_rect(lane_rect, ac.start_tick, ac.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_edge(cr, pos);
            return Some((SelectedClip::Audio(ac.id), ac.start_tick, is_resize));
        }
    }
    for clip in track.clips.iter().rev() {
        let cr = clip_rect(lane_rect, clip.start_tick, clip.length_ticks, px_per_tick);
        if cr.contains(pos) {
            let is_resize = clip_trim_edge(cr, pos);
            return Some((SelectedClip::Midi(clip.id), clip.start_tick, is_resize));
        }
    }
    None
}

impl TimelineView {
    /// A track's volume or pan automation, drawn over its (dimmed) clips and edited with the
    /// mouse: click adds a point, drag moves it, Alt+drag a segment bends it, double-click
    /// deletes a point, right-click for more. The chip at the left switches the parameter
    /// and turns the lane between Read and Off.
    #[allow(clippy::too_many_arguments)]
    fn automation_lane(
        &mut self,
        ui: &egui::Ui,
        project: &mut Project,
        target: LaneTarget,
        param: AutoParam,
        lane_rect: egui::Rect,
        lane_resp: &egui::Response,
        px_per_tick: f32,
        snap_step: u64,
        out: &mut TimelineOutput,
    ) {
        let track_id = target.id();
        if !lane_exists(project, target, param) {
            self.close_target_lane(target, param);
            return;
        }
        let title = lane_title(project, target, param);
        let range = lane_range(project, target, param);
        let visible = lane_rect.intersect(ui.clip_rect());
        if !visible.is_positive() {
            return;
        }
        let painter = ui.painter_at(lane_rect);
        let inner = lane_rect.shrink2(egui::vec2(0.0, 6.0));
        let y_of = |value: f32| inner.bottom() - inner.height() * param.norm_of(value);
        let value_at_y =
            |y: f32| param.value_from_norm((inner.bottom() - y) / inner.height().max(1.0));
        let x_of = |tick: u64| lane_rect.left() + tick as f32 * px_per_tick;
        let tick_at_x = |x: f32| ((x - lane_rect.left()).max(0.0) / px_per_tick).round() as u64;
        let point_hit = |lane: &daw_core::AutomationLane, pos: egui::Pos2| {
            lane.points
                .iter()
                .position(|p| egui::pos2(x_of(p.tick), y_of(p.value)).distance(pos) <= 7.0)
        };

        // Parameter / mode chip at the visible left edge.
        let chip = egui::Rect::from_min_size(
            egui::pos2(visible.left() + 6.0, lane_rect.top() + 4.0),
            egui::vec2(132.0, 18.0),
        );
        let (name_rect, mode_rect) = chip.split_left_right_at_x(chip.left() + 84.0);
        let id = ui
            .scope_id()
            .with(("automation_chip", track_id, format!("{param:?}")));
        let name_resp = ui
            .interact(name_rect, id.with("param"), egui::Sense::click())
            .on_hover_text(if matches!(param, AutoParam::Plugin { .. }) {
                format!("{title}: click for the next automation lane")
            } else {
                "Switch to the next automation lane (volume, pan, plug-in parameters)".to_owned()
            });
        let mode_resp = ui
            .interact(mode_rect, id.with("mode"), egui::Sense::click())
            .on_hover_text("Read: the lane drives the track · Off: the fader / knob does");
        name_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{title} automation"))
        });
        let enabled = lane_ref(project, target, param).is_some_and(|lane| lane.enabled);
        mode_resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, enabled, "Read automation")
        });
        if name_resp.clicked() {
            // Cycle this lane to the next parameter (closing it if that lane
            // is already open below).
            let all = target_all(project, target);
            let next = all
                .iter()
                .position(|p| *p == param)
                .map_or(all.first().copied().unwrap_or(param), |at| {
                    all[(at + 1) % all.len()]
                });
            match target {
                LaneTarget::Track(id) => {
                    let mut remove_track = false;
                    if let Some(params) = self.automation_lanes.get_mut(&id) {
                        if params.contains(&next) {
                            params.retain(|p| *p != param);
                        } else if let Some(slot) = params.iter_mut().find(|p| **p == param) {
                            *slot = next;
                        }
                        remove_track = params.is_empty();
                    }
                    if remove_track {
                        self.automation_lanes.remove(&id);
                    }
                }
                LaneTarget::Master => {
                    if self.master_auto_lanes.contains(&next) {
                        self.master_auto_lanes.retain(|p| *p != param);
                    } else if let Some(slot) =
                        self.master_auto_lanes.iter_mut().find(|p| **p == param)
                    {
                        *slot = next;
                    }
                    if self.master_auto_lanes.is_empty() {
                        self.show_master_automation = false;
                    }
                }
            }
        }
        if mode_resp.clicked()
            && let Some(lane) = lane_mut(project, target, param)
        {
            lane.enabled = !lane.enabled;
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }
        let pos = lane_resp
            .interact_pointer_pos()
            .or_else(|| lane_resp.hover_pos());
        let press_origin = ui.input(|i| i.pointer.press_origin());
        let on_chip = name_resp.hovered()
            || mode_resp.hovered()
            || pos.is_some_and(|p| chip.contains(p))
            || press_origin.is_some_and(|p| chip.contains(p));

        // Editing.
        let lane = lane_ref(project, target, param).unwrap_or(&EMPTY_AUTOMATION_LANE);
        let hovered_point = pos.filter(|_| !on_chip).and_then(|p| point_hit(lane, p));
        if hovered_point.is_some()
            || self
                .auto_drag
                .is_some_and(|d| d.track_id == track_id && d.bend.is_none())
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        } else if lane_resp.hovered() && !on_chip {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let mut changed = false;
        if !on_chip && lane_resp.double_clicked() {
            if let Some(index) = hovered_point {
                if let Some(lane) = lane_mut(project, target, param) {
                    lane.points.remove(index);
                }
                changed = true;
            }
        } else if !on_chip
            && lane_resp.drag_started()
            && let Some(press) = press_origin
        {
            let alt = ui.input(|i| i.modifiers.alt);
            let lane = lane_mut(project, target, param).expect("lane exists and is mutable");
            let tick = tick_at_x(press.x);
            if let Some(index) = point_hit(lane, press) {
                self.auto_drag = Some(AutoDrag {
                    track_id,
                    param,
                    index,
                    bend: None,
                });
            } else if alt {
                let index = lane.points.partition_point(|p| p.tick <= tick);
                if index > 0 && index < lane.points.len() {
                    let curve = lane.points[index - 1].curve;
                    self.auto_drag = Some(AutoDrag {
                        track_id,
                        param,
                        index: index - 1,
                        bend: Some((curve, press.y)),
                    });
                }
            } else {
                if lane.points.is_empty() {
                    lane.enabled = true;
                }
                // The drag that follows records the new point as one undo step.
                let index = lane.insert_point(snap_tick(tick, snap_step), value_at_y(press.y));
                self.auto_drag = Some(AutoDrag {
                    track_id,
                    param,
                    index,
                    bend: None,
                });
                out.sequence_dirty = true;
            }
        } else if !on_chip
            && lane_resp.clicked()
            && hovered_point.is_none()
            && let Some(pos) = pos
        {
            let lane = lane_mut(project, target, param).expect("lane exists and is mutable");
            if lane.points.is_empty() {
                lane.enabled = true;
            }
            lane.insert_point(snap_tick(tick_at_x(pos.x), snap_step), value_at_y(pos.y));
            changed = true;
        } else if !on_chip && lane_resp.secondary_clicked() {
            self.auto_menu = Some((track_id, param, hovered_point));
        }

        if let Some(drag) = self
            .auto_drag
            .filter(|d| d.track_id == track_id && d.param == param)
        {
            let lane = lane_mut(project, target, param).expect("lane exists and is mutable");
            if let Some(pointer) = ui.input(|i| i.pointer.interact_pos())
                && drag.index < lane.points.len()
            {
                match drag.bend {
                    Some((start_curve, start_y)) => {
                        if let Some(next) = lane.points.get(drag.index + 1).copied() {
                            let rising = next.value >= lane.points[drag.index].value;
                            let up = (start_y - pointer.y) / 50.0;
                            let curve =
                                (start_curve + if rising { -up } else { up }).clamp(-1.0, 1.0);
                            lane.points[drag.index].curve = curve;
                            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                            egui::Tooltip::always_open(
                                ui.ctx().clone(),
                                ui.layer_id(),
                                egui::Id::unique("automation_drag_tip"),
                                egui::PopupAnchor::Pointer,
                            )
                            .show(|ui| {
                                let label = if curve.abs() < 0.01 {
                                    "Linear".to_owned()
                                } else {
                                    format!("Curve {:+.0}%", curve * 100.0)
                                };
                                ui.label(label);
                            });
                        }
                    }
                    None => {
                        let low = if drag.index == 0 {
                            0
                        } else {
                            lane.points[drag.index - 1].tick + 1
                        };
                        let high = lane
                            .points
                            .get(drag.index + 1)
                            .map_or(u64::MAX, |p| p.tick.saturating_sub(1));
                        let tick =
                            snap_tick(tick_at_x(pointer.x), snap_step).clamp(low, high.max(low));
                        let value = value_at_y(pointer.y.clamp(inner.top(), inner.bottom()));
                        let point = &mut lane.points[drag.index];
                        point.tick = tick;
                        point.value = value;
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        egui::Tooltip::always_open(
                            ui.ctx().clone(),
                            ui.layer_id(),
                            egui::Id::unique("automation_drag_tip"),
                            egui::PopupAnchor::Pointer,
                        )
                        .show(|ui| {
                            ui.label(format!("{title} {}", param.format(value, range)));
                        });
                    }
                }
                out.sequence_dirty = true;
            }
            if ui.input(|i| i.pointer.primary_down()) {
                out.gesture_active = true;
            } else {
                self.auto_drag = None;
                out.discrete_edited = true;
            }
        }

        if self
            .auto_menu
            .is_some_and(|(t, p, _)| t == track_id && p == param)
        {
            let point = self.auto_menu.and_then(|(_, _, p)| p);
            lane_resp.context_menu(|ui| {
                if let Some(lane) = lane_mut(project, target, param) {
                    if let Some(index) = point.filter(|&i| i < lane.points.len()) {
                        if ui.button("Delete Point").clicked() {
                            lane.points.remove(index);
                            changed = true;
                            ui.close();
                        }
                        let bent = lane.points.get(index).is_some_and(|p| p.curve != 0.0);
                        if ui
                            .add_enabled(bent, egui::Button::new("Straighten Curve"))
                            .clicked()
                        {
                            lane.points[index].curve = 0.0;
                            changed = true;
                            ui.close();
                        }
                        ui.separator();
                    }
                    let mut read = lane.enabled;
                    if ui
                        .checkbox(&mut read, "Read (the lane drives the parameter)")
                        .changed()
                    {
                        lane.enabled = read;
                        changed = true;
                    }
                    if ui
                        .add_enabled(
                            !lane.points.is_empty(),
                            egui::Button::new(format!("Clear {title} Automation")),
                        )
                        .clicked()
                    {
                        lane.points.clear();
                        // Clearing the points also clears Read, so an emptied lane
                        // does not keep driving the parameter.
                        lane.enabled = false;
                        changed = true;
                        ui.close();
                    }
                }
                ui.separator();
                let others: Vec<(AutoParam, String)> = target_all(project, target)
                    .into_iter()
                    .filter(|p| *p != param)
                    .map(|p| (p, lane_title(project, target, p)))
                    .collect();
                for (other, other_title) in others {
                    if ui
                        .button(format!("Show {other_title} Automation"))
                        .clicked()
                    {
                        match target {
                            LaneTarget::Track(id) => {
                                let lanes = self.automation_lanes.entry(id).or_default();
                                if !lanes.contains(&other) {
                                    lanes.push(other);
                                }
                            }
                            LaneTarget::Master => {
                                self.show_master_automation = true;
                                if !self.master_auto_lanes.contains(&other) {
                                    self.master_auto_lanes.push(other);
                                }
                            }
                        }
                        ui.close();
                    }
                }
                if let AutoParam::Plugin { slot, param_id } = param
                    && ui.button(format!("Remove {title} Lane")).clicked()
                {
                    // Stable (slot, param_id) keys: sibling open lanes need
                    // no index remapping after this removal.
                    match target {
                        LaneTarget::Track(id) => {
                            if let Some(track) = project.track_mut(id)
                                && let Some(at) = track
                                    .param_automation
                                    .iter()
                                    .position(|p| p.slot == slot && p.param_id == param_id)
                            {
                                track.param_automation.remove(at);
                            }
                        }
                        LaneTarget::Master => {
                            if let Some(at) = project
                                .master_param_automation
                                .iter()
                                .position(|p| p.slot == slot && p.param_id == param_id)
                            {
                                project.master_param_automation.remove(at);
                            }
                        }
                    }
                    self.close_target_lane(target, param);
                    match target {
                        LaneTarget::Track(id) => {
                            let lanes = self.automation_lanes.entry(id).or_default();
                            if !lanes.contains(&AutoParam::Volume) {
                                lanes.push(AutoParam::Volume);
                            }
                        }
                        LaneTarget::Master => {
                            if self.master_auto_lanes.is_empty() {
                                self.master_auto_lanes.push(AutoParam::Volume);
                            }
                        }
                    }
                    self.auto_drag = None;
                    out.sequence_dirty = true;
                    out.discrete_edited = true;
                    ui.close();
                    return;
                }
                if ui.button("Hide Automation").clicked() {
                    self.close_target_lane(target, param);
                    ui.close();
                }
            });
            if !lane_resp.context_menu_opened() {
                self.auto_menu = None;
            }
        }
        if changed {
            out.sequence_dirty = true;
            out.discrete_edited = true;
        }

        // The lane menu can remove this lane.
        if !lane_exists(project, target, param) {
            return;
        }

        // Painting: dim the clips, then the curve on top.
        let lane = lane_ref(project, target, param).unwrap_or(&EMPTY_AUTOMATION_LANE);
        let color = if lane.enabled {
            param.color()
        } else {
            theme::palette::TEXT_FAINT
        };
        painter.rect_filled(lane_rect, 0.0, egui::Color32::from_black_alpha(120));
        let reference = match param {
            AutoParam::Volume => 1.0,
            AutoParam::Pan => 0.0,
            AutoParam::Send { .. } => 0.0,
            AutoParam::Plugin { .. } => 0.5,
        };
        painter.hline(
            visible.x_range(),
            y_of(reference),
            egui::Stroke::new(1.0, egui::Color32::from_white_alpha(28)),
        );
        if lane.points.is_empty() {
            let y = y_of(lane_static_value(project, target, param));
            let mut x = visible.left();
            while x < visible.right() {
                painter.hline(
                    x..=(x + 6.0).min(visible.right()),
                    y,
                    egui::Stroke::new(1.5, color.gamma_multiply(0.6)),
                );
                x += 12.0;
            }
            if lane_rect.height() >= 30.0 {
                painter.text(
                    egui::pos2(chip.right() + 10.0, chip.center().y),
                    egui::Align2::LEFT_CENTER,
                    format!(
                        "Click to add {} points · Alt+drag bends a segment",
                        title.to_lowercase()
                    ),
                    egui::FontId::proportional(11.0),
                    theme::palette::TEXT_MUTED,
                );
            }
        } else {
            let mut line = Vec::with_capacity(lane.points.len() * 8 + 2);
            line.push(egui::pos2(
                visible.left().min(x_of(lane.points[0].tick)),
                y_of(lane.points[0].value),
            ));
            for (index, point) in lane.points.iter().enumerate() {
                let start = egui::pos2(x_of(point.tick), y_of(point.value));
                line.push(start);
                if let Some(next) = lane.points.get(index + 1) {
                    let end_x = x_of(next.tick);
                    if point.curve != 0.0 && end_x > visible.left() && start.x < visible.right() {
                        let steps = ((end_x - start.x) / 4.0).clamp(2.0, 48.0) as usize;
                        for step in 1..steps {
                            let t = step as f32 / steps as f32;
                            let value = point.value
                                + (next.value - point.value)
                                    * daw_core::automation_curve(t, point.curve);
                            line.push(egui::pos2(start.x + (end_x - start.x) * t, y_of(value)));
                        }
                    }
                }
            }
            let last = lane.points[lane.points.len() - 1];
            line.push(egui::pos2(
                visible.right().max(x_of(last.tick)),
                y_of(last.value),
            ));
            painter.add(egui::Shape::line(line, egui::Stroke::new(2.0, color)));
            if let Some(drag) = self
                .auto_drag
                .filter(|d| d.track_id == track_id && d.param == param && d.bend.is_some())
                && let (Some(a), Some(b)) =
                    (lane.points.get(drag.index), lane.points.get(drag.index + 1))
            {
                let (x0, x1) = (x_of(a.tick), x_of(b.tick));
                let seg_steps = ((x1 - x0) / 4.0).clamp(2.0, 48.0) as usize;
                let seg: Vec<egui::Pos2> = (0..=seg_steps)
                    .map(|step| {
                        let t = step as f32 / seg_steps as f32;
                        let value =
                            a.value + (b.value - a.value) * daw_core::automation_curve(t, a.curve);
                        egui::pos2(x0 + (x1 - x0) * t, y_of(value))
                    })
                    .collect();
                painter.add(egui::Shape::line(
                    seg,
                    egui::Stroke::new(3.0, egui::Color32::WHITE),
                ));
            }
            let active = self
                .auto_drag
                .filter(|d| d.track_id == track_id && d.param == param && d.bend.is_none())
                .map(|d| d.index);
            for (index, point) in lane.points.iter().enumerate() {
                let center = egui::pos2(x_of(point.tick), y_of(point.value));
                if !visible.expand(6.0).contains(center) {
                    continue;
                }
                let hot = hovered_point == Some(index) || active == Some(index);
                painter.circle(
                    center,
                    if hot { 5.0 } else { 3.5 },
                    if hot { egui::Color32::WHITE } else { color },
                    egui::Stroke::new(1.0, egui::Color32::from_black_alpha(180)),
                );
            }
            if let Some(index) = hovered_point.filter(|_| self.auto_drag.is_none()) {
                let point = lane.points[index];
                let center = egui::pos2(x_of(point.tick), y_of(point.value));
                painter.text(
                    center + egui::vec2(8.0, -8.0),
                    egui::Align2::LEFT_BOTTOM,
                    param.format(point.value, range),
                    egui::FontId::monospace(10.5),
                    egui::Color32::WHITE,
                );
            }
        }

        // Chip on top of everything.
        let chip_painter = ui.painter();
        chip_painter.rect(
            chip,
            4.0,
            theme::palette::BG2,
            egui::Stroke::new(1.0, theme::palette::BORDER),
            egui::StrokeKind::Inside,
        );
        if name_resp.hovered() {
            chip_painter.rect_filled(name_rect.shrink(1.0), 3.0, theme::palette::BG4);
        }
        chip_painter.text(
            name_rect.center(),
            egui::Align2::CENTER_CENTER,
            format!("{} ▾", chip_name(&title)),
            egui::FontId::proportional(11.0),
            param.color(),
        );
        let mode_fill = if lane.enabled {
            param.color().gamma_multiply(0.85)
        } else {
            theme::palette::BG3
        };
        chip_painter.rect_filled(mode_rect.shrink(2.0), 3.0, mode_fill);
        chip_painter.text(
            mode_rect.center(),
            egui::Align2::CENTER_CENTER,
            if lane.enabled { "Read" } else { "Off" },
            egui::FontId::proportional(11.0),
            if lane.enabled {
                theme::palette::TEXT_ON_LIGHT
            } else {
                theme::palette::TEXT_MUTED
            },
        );
    }
}

/// Centers of an audio clip's fade-in and fade-out handles, just under the name strip:
/// `[(false, fade-in), (true, fade-out)]`.
fn fade_handle_centers(
    cr: egui::Rect,
    ac: &daw_core::AudioClip,
    px_per_tick: f32,
) -> [(bool, egui::Pos2); 2] {
    let y = (cr.top() + CLIP_HEADER_HEIGHT + 5.0).min(cr.bottom() - 4.0);
    let inner = (cr.left() + 6.0)..=(cr.right() - 6.0).max(cr.left() + 6.0);
    [
        (
            false,
            egui::pos2(
                (cr.left() + ac.fade_in_ticks as f32 * px_per_tick)
                    .clamp(*inner.start(), *inner.end()),
                y,
            ),
        ),
        (
            true,
            egui::pos2(
                (cr.right() - ac.fade_out_ticks as f32 * px_per_tick)
                    .clamp(*inner.start(), *inner.end()),
                y,
            ),
        ),
    ]
}

/// The fade handle under `pos`: `(audio clip id, is the fade-out handle)`.
fn fade_handle_hit(
    track: &daw_core::Track,
    lane_rect: egui::Rect,
    px_per_tick: f32,
    pos: egui::Pos2,
) -> Option<(u64, bool)> {
    track.audio_clips.iter().rev().find_map(|ac| {
        let cr = clip_rect(lane_rect, ac.start_tick, ac.length_ticks, px_per_tick);
        if cr.width() < 24.0 {
            return None;
        }
        fade_handle_centers(cr, ac, px_per_tick)
            .into_iter()
            .find(|(_, center)| center.distance(pos) <= 7.0)
            .map(|(fade_out, _)| (ac.id, fade_out))
    })
}

/// Dashed vertical dividers at every loop-cycle boundary inside a looped clip.
fn paint_loop_dividers(
    painter: &egui::Painter,
    cr: egui::Rect,
    length_ticks: u64,
    cycle_ticks: u64,
) {
    if cycle_ticks == 0 || length_ticks <= cycle_ticks {
        return;
    }
    let stroke = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(80));
    let mut boundary = cycle_ticks;
    // Cap at the playback iteration budget: a crafted/huge length must
    // never turn painting into an unbounded loop.
    let mut painted = 0_u64;
    while boundary < length_ticks && painted < daw_core::MAX_LOOP_ITERATIONS_PER_CLIP {
        let x = cr.left() + cr.width() * (boundary as f32 / length_ticks as f32);
        let mut y = cr.top() + 2.0;
        while y < cr.bottom() - 2.0 {
            let seg_end = (y + 4.0).min(cr.bottom() - 2.0);
            painter.line_segment([egui::pos2(x, y), egui::pos2(x, seg_end)], stroke);
            y += 7.0;
        }
        boundary = boundary.saturating_add(cycle_ticks);
        painted += 1;
    }
}

/// Shades the faded part of an audio clip and draws its fade curve over it
/// (the clip's own curve, as the engine renders it).
fn paint_fades(
    painter: &egui::Painter,
    cr: egui::Rect,
    ac: &daw_core::AudioClip,
    px_per_tick: f32,
) {
    let top = (cr.top() + CLIP_HEADER_HEIGHT).min(cr.bottom());
    let height = cr.bottom() - top;
    if height < 4.0 {
        return;
    }
    for (fade_out, ticks) in [(false, ac.fade_in_ticks), (true, ac.fade_out_ticks)] {
        let width = (ticks as f32 * px_per_tick).min(cr.width());
        if width < 1.0 {
            continue;
        }
        let edge = if fade_out { cr.right() } else { cr.left() };
        let dir = if fade_out { -1.0 } else { 1.0 };
        let curve = if fade_out {
            ac.fade_out_curve
        } else {
            ac.fade_in_curve
        };
        let y_at = |t: f32| cr.bottom() - height * curve.eval(t);
        let steps = (width / 3.0).ceil().max(1.0) as usize;
        for i in 0..steps {
            let t0 = i as f32 / steps as f32;
            let t1 = (i + 1) as f32 / steps as f32;
            let (x0, x1) = (edge + dir * width * t0, edge + dir * width * t1);
            painter.rect_filled(
                egui::Rect::from_x_y_ranges(x0.min(x1)..=x0.max(x1), top..=y_at((t0 + t1) / 2.0)),
                0.0,
                egui::Color32::from_black_alpha(90),
            );
        }
        let curve: Vec<egui::Pos2> = (0..=24)
            .map(|i| {
                let t = i as f32 / 24.0;
                egui::pos2(edge + dir * width * t, y_at(t))
            })
            .collect();
        painter.add(egui::Shape::line(
            curve,
            egui::Stroke::new(1.5, egui::Color32::from_white_alpha(210)),
        ));
    }
}

fn clip_trim_edge(clip: egui::Rect, pos: egui::Pos2) -> Option<bool> {
    let width = (clip.width() * 0.22).clamp(2.0, 8.0);
    if pos.x < clip.left() + width {
        Some(true)
    } else if pos.x >= clip.right() - width {
        Some(false)
    } else {
        None
    }
}

/// Rect of a clip header's take pill (`Take N/M ▾`), if the clip fits one.
fn take_pill_rect(cr: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(cr.right() - 68.0, cr.top() + 1.0),
        egui::pos2(
            cr.right() - 2.0,
            (cr.top() + CLIP_HEADER_HEIGHT - 1.0).min(cr.bottom()),
        ),
    )
}

/// Paints the take pill and returns its rect (recorded for click handling).
fn paint_take_pill(
    painter: &egui::Painter,
    cr: egui::Rect,
    take_count: usize,
    active_take: usize,
) -> egui::Rect {
    let rect = take_pill_rect(cr);
    painter.rect_filled(
        rect,
        3.0,
        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 110),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        format!("Take {}/{} ▾", active_take + 1, take_count),
        egui::FontId::proportional(10.0),
        egui::Color32::WHITE,
    );
    rect
}

fn paint_clip_trim_handle(painter: &egui::Painter, clip: egui::Rect) {
    let inset = (clip.width() * 0.11).clamp(1.0, 4.0);
    for x in [clip.left() + inset, clip.right() - inset] {
        let grip =
            egui::Rect::from_center_size(egui::pos2(x, clip.bottom() - 9.0), egui::vec2(2.0, 9.0));
        painter.rect_filled(grip, 1.0, egui::Color32::from_white_alpha(190));
    }
}

fn pointer_tick(pos: egui::Pos2, lane: egui::Rect, pixels_per_tick: f32) -> u64 {
    ((pos.x - lane.left()).max(0.0) / pixels_per_tick).round() as u64
}

/// Dashed vertical boundary (6 px on, 4 px off) spanning `top..=bottom`.
fn paint_dashed_vline(
    painter: &egui::Painter,
    x: f32,
    top: f32,
    bottom: f32,
    color: egui::Color32,
) {
    let mut y = top;
    while y < bottom {
        let end = (y + 6.0).min(bottom);
        painter.line_segment(
            [egui::pos2(x, y), egui::pos2(x, end)],
            egui::Stroke::new(1.5, color),
        );
        y += 10.0;
    }
}

/// Clip length for drag badges: whole bars as "2 Bars", otherwise beats.
pub(crate) fn format_clip_length(
    length_ticks: u64,
    ticks_per_bar: u64,
    ticks_per_beat: u64,
) -> String {
    let tpb = ticks_per_bar.max(1);
    if length_ticks.is_multiple_of(tpb) {
        let bars = length_ticks / tpb;
        return if bars == 1 {
            "1 Bar".to_owned()
        } else {
            format!("{bars} Bars")
        };
    }
    let beats = length_ticks as f64 / ticks_per_beat.max(1) as f64;
    if (beats - beats.round()).abs() < 0.01 {
        let whole = beats.round() as u64;
        if whole == 1 {
            "1 Beat".to_owned()
        } else {
            format!("{whole} Beats")
        }
    } else {
        format!("{beats:.1} Beats")
    }
}

fn paint_placement(ui: &egui::Ui, rect: egui::Rect, label: &str) {
    ui.painter().vline(
        rect.left(),
        ui.clip_rect().y_range(),
        egui::Stroke::new(1.0, theme::role::ACCENT),
    );
    let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
    painter.rect_filled(
        rect,
        4.0,
        egui::Color32::from_rgba_unmultiplied(90, 180, 214, 95),
    );
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, theme::role::ACCENT_HOVER),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.min + egui::vec2(5.0, 4.0),
        egui::Align2::LEFT_TOP,
        label,
        egui::FontId::proportional(11.0),
        egui::Color32::WHITE,
    );
    // Floating drag badge pill, bottom-right of the placement rect.
    if !label.is_empty() && rect.is_positive() {
        let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
        let galley = painter.layout_no_wrap(
            label.to_owned(),
            egui::FontId::proportional(11.0),
            egui::Color32::WHITE,
        );
        let badge_size = egui::vec2(galley.size().x + 16.0, 18.0);
        let badge = egui::Rect::from_min_size(
            egui::pos2(
                (rect.right() - badge_size.x - 4.0).max(rect.left() + 2.0),
                (rect.bottom() - badge_size.y - 4.0).max(rect.top() + 2.0),
            ),
            badge_size,
        )
        .intersect(rect);
        if badge.is_positive() {
            painter.rect_filled(
                badge,
                9.0,
                egui::Color32::from_rgba_unmultiplied(10, 14, 20, 200),
            );
            painter.rect_stroke(
                badge,
                9.0,
                egui::Stroke::new(1.0, theme::role::ACCENT_HOVER.gamma_multiply(0.7)),
                egui::StrokeKind::Inside,
            );
            painter.galley(
                badge.center() - galley.size() * 0.5,
                galley,
                egui::Color32::WHITE,
            );
        }
    }
}

fn mark_clip_edit(out: &mut TimelineOutput, clip: SelectedClip) {
    match clip {
        SelectedClip::Midi(_) => out.sequence_dirty = true,
        SelectedClip::Audio(_) => out.audio_clips_dirty = true,
    }
    out.discrete_edited = true;
}

fn clip_widget_id(clip: SelectedClip) -> egui::Id {
    egui::Id::NULL.with(("arrangement clip", clip))
}

#[allow(clippy::too_many_arguments)]
fn register_clip(
    ui: &egui::Ui,
    rect: egui::Rect,
    track: u64,
    clip: SelectedClip,
    name: &str,
    selected_track: &mut Option<u64>,
    selected_clip: &mut Option<SelectedClip>,
    editor_focus: &mut EditorFocus,
    clip_has_focus: &mut bool,
) -> (bool, bool) {
    let mut focused = false;
    let visible = rect.intersect(ui.clip_rect());
    if visible.is_positive() {
        let id = clip_widget_id(clip);
        let response = ui.interact(visible, id, egui::Sense::focusable_noninteractive());
        if response.gained_focus()
            || ui.input(|input| {
                input.has_accesskit_action_request(id, egui::accesskit::Action::Click)
            })
        {
            *selected_track = Some(track);
            *selected_clip = Some(clip);
            *editor_focus = EditorFocus::Timeline;
        }
        focused = response.has_focus();
        *clip_has_focus |= focused;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, *selected_clip == Some(clip), name)
        });
        ui.ctx()
            .accesskit_node_builder(id, |node| node.add_action(egui::accesskit::Action::Click));
    }
    (*selected_clip == Some(clip), focused)
}

#[allow(clippy::too_many_arguments)]
fn clip_menu(
    ui: &mut egui::Ui,
    project: &Project,
    cache: &AudioBufferCache,
    track: u64,
    clip: SelectedClip,
    playhead: u64,
    snap_step: u64,
    group: &[ClipRef],
) -> Option<ClipAction> {
    let group_len = group.len();
    let ctx = ui.ctx().clone();
    let shortcut = |key| clipboard::shortcut_text(&ctx, key);
    let label = |verb: &str| {
        if group_len > 1 {
            format!("{verb} {group_len} Clips")
        } else {
            verb.to_owned()
        }
    };
    let mut action = None;
    if group_len <= 1
        && ui
            .add(egui::Button::new("Edit Clip").shortcut_text("Enter"))
            .clicked()
    {
        action = Some(ClipAction::Edit);
    }
    if group_len <= 1
        && ui
            .add(egui::Button::new("Rename Clip").shortcut_text("F2"))
            .on_hover_text("Or double-click the clip's name")
            .clicked()
    {
        action = Some(ClipAction::Rename);
    }
    ui.separator();
    if ui
        .add(egui::Button::new(label("Copy")).shortcut_text(shortcut(egui::Key::C)))
        .clicked()
    {
        action = Some(ClipAction::Copy);
    }
    if ui
        .add(egui::Button::new(label("Cut")).shortcut_text(shortcut(egui::Key::X)))
        .clicked()
    {
        action = Some(ClipAction::Cut);
    }
    if let Some(paste) = paste_menu_item(
        ui,
        track,
        snap_tick_floor(playhead, snap_step),
        "Paste at Playhead",
    ) {
        action = Some(paste);
    }
    ui.separator();
    if ui
        .add(egui::Button::new(label("Duplicate")).shortcut_text(shortcut(egui::Key::D)))
        .clicked()
    {
        action = Some(ClipAction::Duplicate);
    }
    if ui
        .add(egui::Button::new(label("Loop")).shortcut_text(shortcut(egui::Key::L)))
        .on_hover_text("Loop playback over the selected clips")
        .clicked()
    {
        action = Some(ClipAction::LoopSelection);
    }
    if group_len <= 1 {
        let mut looped = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).is_some_and(|c| c.looped),
            SelectedClip::Audio(id) => project.audio_clip(track, id).is_some_and(|c| c.looped),
        };
        if ui
            .checkbox(&mut looped, "Loop Clip")
            .on_hover_text("Repeat this clip's pattern across its full length")
            .changed()
        {
            action = Some(ClipAction::LoopClip(looped));
        }
        let take_count = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).map_or(0, |c| c.takes.len()),
            SelectedClip::Audio(id) => project.audio_clip(track, id).map_or(0, |c| c.takes.len()),
        };
        if take_count > 1
            && ui
                .button("Expand Takes")
                .on_hover_text("Place a copy of the clip per take, side by side")
                .clicked()
        {
            action = Some(ClipAction::ExpandTakes);
        }
        if take_count > 0
            && ui
                .button("Flatten Active Take")
                .on_hover_text("Discard alternate takes, keeping the active one")
                .clicked()
        {
            action = Some(ClipAction::FlattenTake);
        }
    }
    {
        let currently_muted = match clip {
            SelectedClip::Midi(id) => project.clip(track, id).is_some_and(|c| c.muted),
            SelectedClip::Audio(id) => project.audio_clip(track, id).is_some_and(|c| c.muted),
        };
        let verb = if currently_muted {
            "Unmute Clip"
        } else {
            "Mute Clip"
        };
        if ui
            .add(egui::Button::new(label(verb)).shortcut_text("0"))
            .on_hover_text("Muted clips produce no playback")
            .clicked()
        {
            action = Some(ClipAction::ToggleMute);
            ui.close();
        }
        if group_len <= 1 {
            ui.label(
                egui::RichText::new("Color")
                    .size(11.0)
                    .color(theme::palette::TEXT_MUTED),
            );
            let current = match clip {
                SelectedClip::Midi(id) => project.clip(track, id).and_then(|c| c.color),
                SelectedClip::Audio(id) => project.audio_clip(track, id).and_then(|c| c.color),
            };
            if let Some(color) = crate::color_swatches(ui, current) {
                action = Some(ClipAction::SetClipColor(Some(color)));
                ui.close();
            }
            if current.is_some() && ui.button("Reset Color (Track)").clicked() {
                action = Some(ClipAction::SetClipColor(None));
                ui.close();
            }
        }
    }
    let can_split = group_len <= 1
        && clip.bounds(project, track).is_some_and(|(start, length)| {
            playhead > start && playhead < start.saturating_add(length)
        });
    if ui
        .add_enabled(
            can_split,
            egui::Button::new("Split at Playhead").shortcut_text(shortcut(egui::Key::E)),
        )
        .clicked()
    {
        action = Some(ClipAction::Split);
    }
    if group_len > 1 {
        let joinable = joinable_midi_clips(group).is_some();
        if ui
            .add_enabled(
                joinable,
                egui::Button::new(format!("Join {group_len} Clips"))
                    .shortcut_text(shortcut(egui::Key::J)),
            )
            .on_hover_text("Merge the selected MIDI clips into one clip")
            .on_disabled_hover_text("Select two or more MIDI clips on the same track to join them")
            .clicked()
        {
            action = Some(ClipAction::Join);
        }
    }
    let audio = audio_targets(group, Some(track), Some(clip));
    if !audio.is_empty() {
        ui.separator();
        let mut follow = audio.iter().all(|&(track, id)| {
            project
                .audio_clip(track, id)
                .is_some_and(|c| c.follow_tempo)
        });
        if ui
            .checkbox(&mut follow, "Follow Project Tempo")
            .on_hover_text(
                "Stretch the audio so it keeps its length in beats when the tempo changes",
            )
            .changed()
        {
            action = Some(ClipAction::FollowTempo(follow));
        }
        ui.menu_button("Process Audio", |ui| {
            use crate::clip_process::ClipProcess;
            ui.set_min_width(190.0);
            let mut pick = |ui: &mut egui::Ui, text: &str, hint: &str, process| {
                if ui.button(text).on_hover_text(hint).clicked() {
                    action = Some(ClipAction::Process(process));
                    ui.close();
                }
            };
            pick(
                ui,
                "Reverse",
                "Play the clip backwards",
                ClipProcess::Reverse,
            );
            pick(
                ui,
                "Normalize",
                "Raise the level so the loudest peak reaches 0 dBFS",
                ClipProcess::Normalize,
            );
            ui.separator();
            for (text, semitones) in [
                ("Pitch Up an Octave", 12),
                ("Pitch Up a Semitone", 1),
                ("Pitch Down a Semitone", -1),
                ("Pitch Down an Octave", -12),
            ] {
                pick(
                    ui,
                    text,
                    "Shift the pitch without changing the length",
                    ClipProcess::Pitch(semitones),
                );
            }
            ui.separator();
            for (text, percent) in [
                ("Time-Stretch 50%", 50_u16),
                ("Time-Stretch 75%", 75),
                ("Time-Stretch 150%", 150),
                ("Time-Stretch 200%", 200),
            ] {
                pick(
                    ui,
                    text,
                    "Keep the pitch, change the length",
                    ClipProcess::Stretch(percent),
                );
            }
        });
    }
    if let SelectedClip::Audio(id) = clip
        && let Some(audio) = project.audio_clip(track, id)
        && cache.cached_failure(Path::new(&audio.file_path)).is_some()
        && ui.button("Locate File…").clicked()
    {
        action = Some(ClipAction::Locate(audio.file_path.clone().into()));
    }
    ui.separator();
    if ui
        .add(egui::Button::new(label("Delete")).shortcut_text("Del"))
        .clicked()
    {
        action = Some(ClipAction::Delete);
    }
    if action.is_some() {
        ui.close();
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_timeline_frame(
        ctx: &egui::Context,
        view: &mut TimelineView,
        project: &mut Project,
        selected_track: &mut Option<u64>,
        selected_clip: &mut Option<SelectedClip>,
        focus: &mut EditorFocus,
        events: Vec<egui::Event>,
    ) -> (TimelineOutput, egui::FullOutput) {
        let cache = AudioBufferCache::default();
        let mut out = TimelineOutput::default();
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 320.0),
                )),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| {
                out = view.ui(
                    ui,
                    project,
                    &cache,
                    selected_track,
                    selected_clip,
                    focus,
                    0,
                    8,
                    None,
                );
            },
        );
        frame.textures_delta.clear();
        (out, frame)
    }

    #[test]
    fn plugin_lane_key_stays_stable_after_earlier_lane_removal() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let t = project.track_mut(track).unwrap();
        for (slot, param_id, name) in [(1_u8, 5_u32, "First"), (2, 9, "Second")] {
            t.param_automation.push(daw_core::ParamLane {
                plugin_uid: 0,
                slot,
                param_id,
                name: name.to_owned(),
                min: 0.0,
                max: 1.0,
                stepped: false,
                lane: daw_core::AutomationLane::default(),
            });
        }
        let second = AutoParam::Plugin {
            slot: 2,
            param_id: 9,
        };
        // Removing the earlier lane shifts vector indices; the stable key
        // must still resolve to "Second".
        let t = project.track_mut(track).unwrap();
        t.param_automation.remove(0);
        assert_eq!(
            second
                .param_lane(project.track(track).unwrap())
                .unwrap()
                .name,
            "Second"
        );
        assert!(second.exists(&project, project.track(track).unwrap()));
    }

    #[test]
    fn ctrl_j_joins_selected_midi_clips_on_one_track() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let a = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let b = project.add_clip(t1, "B", 3_840, 1_920).unwrap();
        project.add_note(t1, b, 62, 100, 0, 480).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(a));
        let mut focus = EditorFocus::Timeline;
        let chord = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        let mut frame = |project: &mut Project, events| {
            let out = run_timeline_frame(
                &ctx,
                &mut view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
            .0;
            (out, selected_clip)
        };

        frame(&mut project, vec![]);
        frame(&mut project, vec![chord(egui::Key::A)]);
        let (out, selected) = frame(&mut project, vec![chord(egui::Key::J)]);
        assert!(out.sequence_dirty && out.discrete_edited);
        assert_eq!(project.tracks[0].clips.len(), 1);
        let joined = &project.tracks[0].clips[0];
        assert_eq!(
            (joined.id, joined.start_tick, joined.length_ticks),
            (a, 0, 5_760)
        );
        assert_eq!(joined.notes[0].start_tick, 3_840);
        assert_eq!(selected, Some(SelectedClip::Midi(a)));

        // Clips on different tracks can't be joined.
        let t2 = project.add_track("Bass").unwrap();
        project.add_clip(t2, "C", 0, 1_920).unwrap();
        frame(&mut project, vec![chord(egui::Key::A)]);
        frame(&mut project, vec![chord(egui::Key::J)]);
        assert_eq!(
            project.tracks[0].clips.len() + project.tracks[1].clips.len(),
            2
        );
    }

    #[test]
    fn held_delete_repeat_removes_only_one_clip() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let c1 = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let _c2 = project.add_clip(t1, "B", 1_920, 1_920).unwrap();
        let _c3 = project.add_clip(t1, "C", 3_840, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(c1));
        let mut focus = EditorFocus::Timeline;

        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );

        let key_del = |repeat| egui::Event::Key {
            key: egui::Key::Delete,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::NONE,
        };
        // Initial Delete press removes only clip A and clears selection.
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![key_del(false)],
        );
        assert_eq!(project.tracks[0].clips.len(), 2);
        assert_eq!(selected_clip, None);

        // Key-repeat events while held must not delete additional clips.
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![key_del(true)],
        );
        assert_eq!(project.tracks[0].clips.len(), 2);
    }

    #[test]
    fn ctrl_l_loops_the_selection_and_ctrl_t_adds_a_track() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let clip = SelectedClip::Midi(project.add_clip(t1, "A", 1_920, 3_840).unwrap());
        project.transport.loop_region.enabled = false;
        view.selection = vec![(t1, clip)];
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(clip);
        let mut focus = EditorFocus::Timeline;
        let ctrl = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        for events in [vec![], vec![ctrl(egui::Key::L)]] {
            let (out, _) = run_timeline_frame(
                &ctx,
                &mut view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
            if out.loop_changed {
                assert!(out.discrete_edited);
            }
        }
        let region = project.transport.loop_region;
        assert!(region.enabled);
        assert_eq!((region.start_tick, region.end_tick), (1_920, 5_760));

        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![ctrl(egui::Key::T)],
        );
        assert_eq!(project.tracks.len(), 2);
        assert_eq!(selected_track, Some(project.tracks[1].id));

        // Ctrl+E with the playhead (tick 0) outside the clip explains instead of failing silently.
        view.selection = vec![(t1, clip)];
        selected_track = Some(t1);
        selected_clip = Some(clip);
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![ctrl(egui::Key::E)],
        );
        assert!(out.status.is_some_and(|s| s.contains("playhead")));
        assert_eq!(project.tracks[0].clips.len(), 1);
    }

    #[test]
    fn clip_rename_commits_on_enter_and_cancels_on_escape() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let id = project.add_clip(t1, "A", 0, 3_840).unwrap();
        let clip = SelectedClip::Midi(id);
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(clip);
        let mut focus = EditorFocus::Timeline;
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let tap = |k| {
            let mut release = key(k);
            if let egui::Event::Key { pressed, .. } = &mut release {
                *pressed = false;
            }
            vec![key(k), release]
        };
        // F2 with one clip selected opens the clip's name field.
        view.selection = vec![(t1, clip)];
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            tap(egui::Key::F2),
        );
        assert!(
            view.clip_renaming
                .as_ref()
                .is_some_and(|r| (r.0, r.1) == (t1, clip))
        );
        view.clip_renaming = None;
        // With no clip selected, F2 renames the track instead.
        view.selection.clear();
        selected_clip = None;
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            tap(egui::Key::F2),
        );
        assert!(view.renaming.as_ref().is_some_and(|r| r.0 == t1));
        view.renaming = None;
        selected_clip = Some(clip);

        let mut rename = |view: &mut TimelineView, project: &mut Project, draft: &str, end| {
            view.start_clip_rename(project, t1, clip);
            let mut last = TimelineOutput::default();
            for step in 0..3 {
                if step == 2 {
                    view.clip_renaming.as_mut().unwrap().2 = draft.to_owned();
                }
                let events = if step == 2 { tap(end) } else { vec![] };
                (last, _) = run_timeline_frame(
                    &ctx,
                    view,
                    project,
                    &mut selected_track,
                    &mut selected_clip,
                    &mut focus,
                    events,
                );
            }
            assert!(view.clip_renaming.is_none());
            last
        };
        let out = rename(&mut view, &mut project, "  Verse ", egui::Key::Enter);
        assert!(out.discrete_edited);
        assert_eq!(project.clip(t1, id).unwrap().name, "Verse");
        let out = rename(&mut view, &mut project, "Chorus", egui::Key::Escape);
        assert!(!out.discrete_edited);
        assert_eq!(project.clip(t1, id).unwrap().name, "Verse");
    }

    #[test]
    fn m_adds_a_marker_and_ctrl_arrows_jump_between_markers() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let key = |key, modifiers| {
            vec![
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers,
                },
            ]
        };
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            key(egui::Key::M, egui::Modifiers::NONE),
        );
        assert!(out.discrete_edited);
        assert_eq!(project.markers.len(), 1);
        assert_eq!(project.markers[0].tick, 0);
        project.add_marker(3_840);
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            key(egui::Key::ArrowRight, egui::Modifiers::COMMAND),
        );
        assert_eq!(out.seek_tick, Some(3_840));
    }

    #[test]
    fn drag_badge_length_formatting() {
        // 4/4 at 960 PPQ: bar = 3840 ticks, beat = 960.
        assert_eq!(format_clip_length(7_680, 3_840, 960), "2 Bars");
        assert_eq!(format_clip_length(3_840, 3_840, 960), "1 Bar");
        assert_eq!(format_clip_length(1_920, 3_840, 960), "2 Beats");
        assert_eq!(format_clip_length(960, 3_840, 960), "1 Beat");
        assert_eq!(format_clip_length(1_440, 3_840, 960), "1.5 Beats");
    }

    #[test]
    fn fade_handles_hit_at_the_fade_edges_and_stay_inside_the_clip() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let id = project
            .add_audio_clip(t1, "Loop", "loop.wav", 0, 1_920)
            .unwrap();
        let px_per_tick = 0.1; // 192 px wide clip
        let lane = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 56.0));
        let track = project.track(t1).unwrap().clone();
        let cr = clip_rect(lane, 0, 1_920, px_per_tick);
        let [(_, fade_in), (_, fade_out)] =
            fade_handle_centers(cr, &track.audio_clips[0], px_per_tick);
        assert_eq!(
            fade_handle_hit(&track, lane, px_per_tick, fade_in),
            Some((id, false))
        );
        assert_eq!(
            fade_handle_hit(&track, lane, px_per_tick, fade_out),
            Some((id, true))
        );
        assert_eq!(
            fade_handle_hit(&track, lane, px_per_tick, cr.center()),
            None
        );

        let clip = project.audio_clip_mut(t1, id).unwrap();
        clip.fade_in_ticks = 1_500;
        clip.fade_out_ticks = 1_500;
        clip.clamp_fades();
        assert_eq!((clip.fade_in_ticks, clip.fade_out_ticks), (1_500, 420));
        assert!(project.resize_audio_clip(t1, id, 960));
        let clip = project.audio_clip(t1, id).unwrap();
        assert_eq!((clip.fade_in_ticks, clip.fade_out_ticks), (960, 0));
    }

    #[test]
    fn ctrl_shift_d_asks_to_duplicate_the_selected_track() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![egui::Event::Key {
                key: egui::Key::D,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            }],
        );
        assert_eq!(out.duplicate_track_id, Some(t1));
        assert_eq!(view.row_height(), TRACK_ROW_HEIGHT);
    }

    #[test]
    fn clip_duplicate_copy_and_paste_shortcuts() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let c1 = project.add_clip(t1, "Hook", 0, 1_920).unwrap();
        project.add_note(t1, c1, 60, 100, 0, 480).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(c1));
        let mut focus = EditorFocus::Timeline;
        let mut run = |view: &mut TimelineView,
                       project: &mut Project,
                       selected_clip: &mut Option<SelectedClip>,
                       events| {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                selected_clip,
                &mut focus,
                events,
            )
        };

        run(&mut view, &mut project, &mut selected_clip, vec![]);

        let ctrl_d = egui::Event::Key {
            key: egui::Key::D,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        let out = run(&mut view, &mut project, &mut selected_clip, vec![ctrl_d]).0;
        assert!(out.sequence_dirty && out.discrete_edited);
        assert_eq!(project.tracks[0].clips.len(), 2);
        assert_eq!(project.tracks[0].clips[1].start_tick, 1_920);
        assert_eq!(
            selected_clip,
            Some(SelectedClip::Midi(project.tracks[0].clips[1].id))
        );

        let copied = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Copy],
        )
        .1;
        let copied = crate::clipboard::copied_text(&copied).expect("copy writes the clipboard");
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Paste("from another app".to_owned())],
        )
        .0;
        assert!(!out.sequence_dirty, "foreign clipboard text must not paste");
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Paste(copied)],
        )
        .0;
        assert!(out.sequence_dirty);
        assert_eq!(project.tracks[0].clips.len(), 3);
        // Pasted at the playhead (tick 0) with its own clip and note ids.
        let pasted = &project.tracks[0].clips[2];
        assert_eq!(pasted.start_tick, 0);
        assert_eq!(pasted.notes.len(), 1);
        assert_ne!(pasted.notes[0].id, project.tracks[0].clips[0].notes[0].id);

        run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Cut],
        );
        assert_eq!(project.tracks[0].clips.len(), 2);
        assert_eq!(selected_clip, None);
    }

    #[test]
    fn ctrl_wheel_zooms_the_arrangement_over_the_lanes() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let mut selected_track = project.tracks.first().map(|t| t.id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, events| {
            run_timeline_frame(
                &ctx,
                view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
        };
        frame(&mut view, vec![]);
        frame(
            &mut view,
            vec![egui::Event::PointerMoved(egui::pos2(600.0, 70.0))],
        );
        let before = view.pixels_per_beat;
        frame(
            &mut view,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -3.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::COMMAND,
            }],
        );
        for _ in 0..30 {
            frame(&mut view, vec![]);
        }
        assert!(
            view.pixels_per_beat < before * 0.8,
            "{}",
            view.pixels_per_beat
        );
    }

    #[test]
    fn select_all_and_group_delete_and_duplicate() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let a = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let _b = project.add_clip(t2, "B", 1_920, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(a));
        let mut focus = EditorFocus::Timeline;
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        let mut run = |view: &mut TimelineView,
                       project: &mut Project,
                       selected_clip: &mut Option<SelectedClip>,
                       events| {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                selected_clip,
                &mut focus,
                events,
            )
            .0
        };
        run(&mut view, &mut project, &mut selected_clip, vec![]);
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![key(egui::Key::A)],
        );
        assert_eq!(view.selection.len(), 2);
        assert_eq!(out.status.as_deref(), Some("Selected 2 clips"));

        // Duplicate shifts the two-clip group by its 3840-tick span on the same tracks.
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![key(egui::Key::D)],
        );
        assert_eq!(out.status.as_deref(), Some("Duplicated 2 clips"));
        assert_eq!(project.tracks[0].clips[1].start_tick, 3_840);
        assert_eq!(project.tracks[1].clips[1].start_tick, 5_760);
        assert_eq!(view.selection.len(), 2);

        // Delete removes the whole (duplicated) selection and nothing else.
        let out = run(
            &mut view,
            &mut project,
            &mut selected_clip,
            vec![egui::Event::Key {
                key: egui::Key::Delete,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(out.status.as_deref(), Some("Deleted 2 clips"));
        assert_eq!(project.tracks[0].clips.len(), 1);
        assert_eq!(project.tracks[1].clips.len(), 1);
        assert!(view.selection.is_empty() && selected_clip.is_none());
    }

    #[test]
    fn ctrl_click_toggles_clips_in_the_selection() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let a = SelectedClip::Midi(project.add_clip(t1, "A", 0, 1_920).unwrap());
        let b = SelectedClip::Midi(project.add_clip(t2, "B", 1_920, 1_920).unwrap());
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut click = |view: &mut TimelineView,
                         selected_track: &mut Option<u64>,
                         selected_clip: &mut Option<SelectedClip>,
                         pos: egui::Pos2,
                         modifiers: egui::Modifiers| {
            for events in [
                vec![egui::Event::PointerMoved(pos)],
                vec![egui::Event::PointerButton {
                    pos,
                    pressed: true,
                    button: egui::PointerButton::Primary,
                    modifiers,
                }],
                vec![egui::Event::PointerButton {
                    pos,
                    pressed: false,
                    button: egui::PointerButton::Primary,
                    modifiers,
                }],
            ] {
                let mut raw_events = vec![egui::Event::ModifiersChanged(modifiers)];
                raw_events.extend(events);
                run_timeline_frame(
                    &ctx,
                    view,
                    &mut project,
                    selected_track,
                    selected_clip,
                    &mut focus,
                    raw_events,
                );
            }
        };
        click(
            &mut view,
            &mut selected_track,
            &mut selected_clip,
            egui::pos2(0.0, 0.0),
            egui::Modifiers::NONE,
        );
        // Lane rects: find where the clips are drawn from the view's layout.
        let lane_x = |tick: u64| 190.0 + tick as f32 * (48.0 / 960.0) + 20.0;
        let row_y = |row: usize| 85.0 + row as f32 * TRACK_ROW_HEIGHT;
        click(
            &mut view,
            &mut selected_track,
            &mut selected_clip,
            egui::pos2(lane_x(0), row_y(0)),
            egui::Modifiers::NONE,
        );
        assert_eq!(view.selection, vec![(t1, a)]);
        click(
            &mut view,
            &mut selected_track,
            &mut selected_clip,
            egui::pos2(lane_x(1_920), row_y(1)),
            egui::Modifiers::COMMAND,
        );
        assert_eq!(view.selection, vec![(t1, a), (t2, b)]);
        assert_eq!((selected_track, selected_clip), (Some(t2), Some(b)));
        click(
            &mut view,
            &mut selected_track,
            &mut selected_clip,
            egui::pos2(lane_x(0), row_y(0)),
            egui::Modifiers::COMMAND,
        );
        assert_eq!(view.selection, vec![(t2, b)]);
        assert_eq!((selected_track, selected_clip), (Some(t2), Some(b)));
    }

    #[test]
    fn clip_drag_released_below_the_lanes_lands_on_the_nearest_lane() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let clip = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let lane_x = |tick: u64| 190.0 + tick as f32 * (48.0 / 960.0) + 20.0;
        let row_y = |row: usize| 85.0 + row as f32 * TRACK_ROW_HEIGHT;
        let start = egui::pos2(lane_x(0), row_y(0));
        // Well below the last lane, where the move used to be refused and dropped.
        let below = egui::pos2(lane_x(0), row_y(1) + TRACK_ROW_HEIGHT * 1.5);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![egui::Event::PointerMoved(start)],
            vec![button(start, true)],
            vec![egui::Event::PointerMoved(start + egui::vec2(0.0, 12.0))],
            vec![egui::Event::PointerMoved(egui::pos2(start.x, row_y(1)))],
            vec![egui::Event::PointerMoved(below)],
            vec![button(below, false)],
        ] {
            run_timeline_frame(
                &ctx,
                &mut view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            );
        }
        assert!(
            project.clip(t1, clip).is_none(),
            "the clip should have left track 1"
        );
        assert_eq!(project.tracks[1].clips.len(), 1);
        assert_eq!(project.tracks[1].id, t2);
    }

    #[test]
    fn double_click_track_header_renames_inline() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let mut selected_track = project.tracks.first().map(|t| t.id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
            .0
        };
        frame(&mut view, &mut project, vec![]);
        let header = view
            .last_track_header_rect
            .expect("the first track header is laid out")
            .left_top()
            + egui::vec2(70.0, 12.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: header,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(header)],
        );
        frame(&mut view, &mut project, vec![button(true), button(false)]);
        frame(&mut view, &mut project, vec![button(true), button(false)]);
        assert!(
            view.renaming.is_some(),
            "double-click starts an inline rename"
        );
        frame(&mut view, &mut project, vec![]);
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        frame(
            &mut view,
            &mut project,
            vec![
                key(egui::Key::A, egui::Modifiers::COMMAND),
                egui::Event::Text("Bass".to_owned()),
            ],
        );
        let out = frame(
            &mut view,
            &mut project,
            vec![key(egui::Key::Enter, egui::Modifiers::NONE)],
        );
        frame(&mut view, &mut project, vec![]);
        assert_eq!(project.tracks[0].name, "Bass");
        assert!(view.renaming.is_none());
        assert!(out.discrete_edited || project.tracks[0].name == "Bass");
    }

    #[test]
    fn right_click_on_empty_lane_offers_new_clip_and_paste() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let mut selected_track = project.tracks.first().map(|t| t.id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, events| {
            run_timeline_frame(
                &ctx,
                view,
                &mut project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
            .1
        };
        frame(&mut view, vec![]);
        let pos = egui::pos2(600.0, 85.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Secondary,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut view, vec![egui::Event::PointerMoved(pos)]);
        // Press and release in one frame, like a fast OS right-click.
        frame(&mut view, vec![button(true), button(false)]);
        assert!(
            view.menu_lane.is_some(),
            "right-click should target the lane"
        );
        let out = frame(&mut view, vec![]);
        let update = out.platform_output.accesskit_update.unwrap();
        let labels: Vec<_> = update.nodes.iter().filter_map(|(_, n)| n.label()).collect();
        assert!(labels.contains(&"New MIDI Clip Here"), "{labels:?}");
    }

    #[test]
    fn timeline_exposes_clips_and_ruler_in_accesskit_and_moves_via_keyboard() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let c1 = project.add_clip(t1, "Hook", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(c1));
        let mut focus = EditorFocus::Timeline;

        let (_, frame) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        let update = frame.platform_output.accesskit_update.unwrap();
        let names: Vec<_> = update
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label())
            .collect();
        assert!(names.contains(&"Hook"));
        assert!(
            names
                .iter()
                .any(|label| label.starts_with("Arrangement ruler"))
        );

        // Alt+ArrowDown moves the selected clip onto Track 2.
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::ALT,
            }],
        );
        assert!(out.sequence_dirty && out.discrete_edited);
        assert_eq!(selected_track, Some(t2));
        assert!(project.clip(t2, c1).is_some());
    }

    #[test]
    fn track_headers_align_with_their_clip_lanes() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut project = crate::empty_project();
        for index in 0..3 {
            let track = project.add_track(format!("Track {index} check")).unwrap();
            project
                .add_clip(track, format!("Clip {index} check"), 0, 1_920)
                .unwrap();
        }
        let (_, frame) = run_timeline_frame(
            &ctx,
            &mut TimelineView::default(),
            &mut project,
            &mut None,
            &mut None,
            &mut EditorFocus::Timeline,
            vec![],
        );
        let nodes = frame.platform_output.accesskit_update.unwrap().nodes;
        let row_center = |label: &str| {
            let bounds = nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.role() == egui::Role::Button && node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("Missing bounds for {label}"));
            (bounds.y0 + bounds.y1) * 0.5
        };
        for index in 0..3 {
            let header = row_center(&format!("Track {index} check"));
            let clip = row_center(&format!("Clip {index} check"));
            assert!(
                (header - clip).abs() < 1.0,
                "Track {index}: header={header}, clip={clip}"
            );
        }
    }

    #[test]
    fn send_automation_lanes_are_offered_and_created_on_first_edit() {
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        let ret = project.add_return_track("Delay").unwrap();
        let track = project.track(track_id).unwrap();
        let lanes = AutoParam::all(&project, track);
        assert!(lanes.contains(&AutoParam::Send { return_id: ret }));
        let return_track = project.track(ret).unwrap();
        assert!(
            !AutoParam::all(&project, return_track)
                .iter()
                .any(|p| matches!(p, AutoParam::Send { .. })),
            "return tracks cannot send to themselves"
        );

        let param = AutoParam::Send { return_id: ret };
        let lane = lane_mut(&mut project, LaneTarget::Track(track_id), param).unwrap();
        lane.insert_point(0, 0.75);
        lane.enabled = true;
        let track = project.track(track_id).unwrap();
        let saved = &track.send_automation[0];
        assert_eq!(saved.return_id, ret);
        assert_eq!(saved.lane.points[0].value, 0.75);
        assert_eq!(
            project.compile_sequence().automation[0].sends[0].return_id,
            ret
        );

        // A return that outputs into a group must not offer that group a send
        // automation lane: it would close Return -> Group -> Return.
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(ret, Some(group)));
        let group_track = project.track(group).unwrap();
        assert!(
            !AutoParam::all(&project, group_track).contains(&AutoParam::Send { return_id: ret }),
            "cycle-forming send automation must not be offered"
        );
        assert!(
            lane_mut(
                &mut project,
                LaneTarget::Track(group),
                AutoParam::Send { return_id: ret }
            )
            .is_none(),
            "cycle-forming send automation must not be creatable"
        );
    }

    #[test]
    fn automation_lane_ui_adds_drags_switches_and_deletes_points() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut frame = |view: &mut TimelineView, project: &mut Project, events| {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
        };

        // Click the "A" automation toggle in the track header to reveal the Volume lane.
        let (_, output) = frame(&mut view, &mut project, vec![]);
        let nodes = output.platform_output.accesskit_update.unwrap().nodes;
        let a_bounds = nodes
            .iter()
            .find_map(|(_, node)| {
                node.label()
                    .filter(|l| l.starts_with("Automation:"))
                    .and_then(|_| node.bounds())
            })
            .expect("Automation button should exist in AccessKit");
        let a_pos = egui::pos2(
            ((a_bounds.x0 + a_bounds.x1) * 0.5) as f32,
            ((a_bounds.y0 + a_bounds.y1) * 0.5) as f32,
        );
        let tap = |pos| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    pressed: true,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    pressed: false,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        frame(&mut view, &mut project, tap(a_pos));
        assert_eq!(
            view.automation_lanes.get(&t1).cloned(),
            Some(vec![AutoParam::Volume])
        );

        // Clicking inside the lane adds the first point and switches Read on.
        let (_, output) = frame(&mut view, &mut project, vec![]);
        let nodes = output.platform_output.accesskit_update.unwrap().nodes;
        let chip_bounds = nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some("Volume automation"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("Volume automation chip should be exposed");
        let add_pos = egui::pos2(chip_bounds.x1 as f32 + 120.0, chip_bounds.y1 as f32 + 14.0);
        let (out, _) = frame(&mut view, &mut project, tap(add_pos));
        assert!(out.sequence_dirty && out.discrete_edited);
        assert!(project.tracks[0].volume_automation.enabled);
        assert_eq!(project.tracks[0].volume_automation.points.len(), 1);

        // Clicking the parameter chip switches to Pan without dropping a Volume point behind it.
        let chip_pos = egui::pos2(
            ((chip_bounds.x0 + chip_bounds.x1) * 0.5) as f32,
            ((chip_bounds.y0 + chip_bounds.y1) * 0.5) as f32,
        );
        frame(&mut view, &mut project, tap(chip_pos));
        assert_eq!(
            view.automation_lanes.get(&t1).cloned(),
            Some(vec![AutoParam::Pan])
        );
        assert_eq!(project.tracks[0].volume_automation.points.len(), 1);

        // Switch back to Volume, drag the point, then double-click to delete it.
        frame(&mut view, &mut project, vec![]);
        frame(&mut view, &mut project, tap(chip_pos));
        assert_eq!(
            view.automation_lanes.get(&t1).cloned(),
            Some(vec![AutoParam::Volume])
        );
        // The Volume lane now lives in a 44px sub-row under the clip lane;
        // derive its geometry from the chip (lane top + 4, lane left + 6).
        let px_per_tick = view.pixels_per_beat / 960.0;
        let inner_top = chip_bounds.y0 as f32 + 2.0;
        let inner_h = AUTO_LANE_HEIGHT - 12.0;
        let lane_left = chip_bounds.x0 as f32 - 6.0;
        let point_pos = |pt: daw_core::AutomationPoint| {
            egui::pos2(
                lane_left + pt.tick as f32 * px_per_tick,
                (inner_top + inner_h) - inner_h * AutoParam::Volume.norm_of(pt.value),
            )
        };
        let pt = project.tracks[0].volume_automation.points[0];
        let start_pos = point_pos(pt);
        let moved_pos = egui::pos2(start_pos.x + 48.0, inner_top + 4.0);
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(start_pos)],
        );
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerButton {
                pos: start_pos,
                pressed: true,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let (out, _) = frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(moved_pos)],
        );
        assert!(out.gesture_active && out.sequence_dirty);
        let (out, _) = frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerButton {
                pos: moved_pos,
                pressed: false,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(out.discrete_edited && !out.gesture_active);
        let moved_pt = project.tracks[0].volume_automation.points[0];
        assert!(moved_pt.tick > pt.tick && moved_pt.value > pt.value);

        let pt_pos = point_pos(moved_pt);
        let press_at = |pos, pressed| {
            vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        // Pause past egui's double-click window after the drag before double-clicking to delete.
        for _ in 0..35 {
            frame(&mut view, &mut project, vec![]);
        }
        frame(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(pt_pos)],
        );
        frame(&mut view, &mut project, press_at(pt_pos, true));
        frame(&mut view, &mut project, press_at(pt_pos, false));
        frame(&mut view, &mut project, press_at(pt_pos, true));
        let (out, _) = frame(&mut view, &mut project, press_at(pt_pos, false));
        assert!(out.sequence_dirty && out.discrete_edited);
        assert!(project.tracks[0].volume_automation.points.is_empty());

        // Clicking the Read/Off portion of the chip toggles automation Read off.
        let mode_bounds = nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some("Read automation"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("Read automation chip should be exposed");
        let mode_pos = egui::pos2(
            ((mode_bounds.x0 + mode_bounds.x1) * 0.5) as f32,
            ((mode_bounds.y0 + mode_bounds.y1) * 0.5) as f32,
        );
        let (out, _) = frame(&mut view, &mut project, tap(mode_pos));
        assert!(out.sequence_dirty && out.discrete_edited);
        assert!(!project.tracks[0].volume_automation.enabled);
    }

    #[test]
    fn compact_row_header_buttons_fit_inside_gutter() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut view = TimelineView {
            row_height_index: 0,
            ..Default::default()
        };
        let mut project = crate::empty_project();
        let mut selected_track = Some(project.tracks[0].id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let (_, output) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        let nodes = output.platform_output.accesskit_update.unwrap().nodes;
        let a_bounds = nodes
            .iter()
            .find_map(|(_, node)| {
                node.label()
                    .filter(|l| l.starts_with("Automation:"))
                    .and_then(|_| node.bounds())
            })
            .expect("Automation button should exist in compact rows");
        assert!(
            a_bounds.x1 <= 190.0,
            "compact header A button overflowed gutter: x1={}",
            a_bounds.x1
        );
    }

    #[test]
    fn marquee_drag_selects_clips_across_tracks() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let c1 = project.add_clip(t1, "First Clip", 0, 1_920).unwrap();
        let c2 = project.add_clip(t2, "Second Clip", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut run = |view: &mut TimelineView,
                       project: &mut Project,
                       events: Vec<egui::Event>|
         -> egui::FullOutput {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
            .1
        };
        let frame = run(&mut view, &mut project, vec![]);
        let bounds_of = |frame: &egui::FullOutput, label: &str| -> egui::Rect {
            let node = frame
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("Missing bounds for {label}"));
            egui::Rect::from_min_max(
                egui::pos2(node.x0 as f32, node.y0 as f32),
                egui::pos2(node.x1 as f32, node.y1 as f32),
            )
        };
        let clip1 = bounds_of(&frame, "First Clip");
        let clip2 = bounds_of(&frame, "Second Clip");
        // Start in empty lane space right of clip 1, drag to cover clip 2 too.
        let origin = egui::pos2(clip1.right() + 16.0, clip1.center().y);
        let current = egui::pos2(clip2.left() + 6.0, clip2.center().y);
        let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        run(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(origin), button(origin, true)],
        );
        run(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(origin + egui::vec2(8.0, 0.0))],
        );
        run(
            &mut view,
            &mut project,
            vec![egui::Event::PointerMoved(current)],
        );
        run(&mut view, &mut project, vec![button(current, false)]);

        assert!(
            view.selection.contains(&(t1, SelectedClip::Midi(c1))),
            "selection {:?}",
            view.selection
        );
        assert!(
            view.selection.contains(&(t2, SelectedClip::Midi(c2))),
            "selection {:?}",
            view.selection
        );
    }

    #[test]
    fn open_sub_lanes_stack_below_clips_and_clips_stay_clickable() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        ctx.enable_accesskit();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let clip = project.add_clip(t1, "StackClip", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let mut run = |view: &mut TimelineView,
                       project: &mut Project,
                       events: Vec<egui::Event>|
         -> (TimelineOutput, egui::FullOutput) {
            run_timeline_frame(
                &ctx,
                view,
                project,
                &mut selected_track,
                &mut selected_clip,
                &mut focus,
                events,
            )
        };
        let bounds_of = |frame: &egui::FullOutput, label: &str| -> egui::Rect {
            let node = frame
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("Missing bounds for {label}"));
            egui::Rect::from_min_max(
                egui::pos2(node.x0 as f32, node.y0 as f32),
                egui::pos2(node.x1 as f32, node.y1 as f32),
            )
        };
        let tap = |pos: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    pressed: true,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    pressed: false,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };

        // Open Volume + Pan sub-lanes directly, then render.
        view.automation_lanes
            .insert(t1, vec![AutoParam::Volume, AutoParam::Pan]);
        let (_, frame) = run(&mut view, &mut project, vec![]);
        let clip_bounds = bounds_of(&frame, "StackClip");
        let volume_chip = bounds_of(&frame, "Volume automation");
        let pan_chip = bounds_of(&frame, "Pan automation");
        assert!(
            volume_chip.top() >= clip_bounds.bottom() - 2.0,
            "volume sub-lane not below clip lane: chip {} clip {}",
            volume_chip.top(),
            clip_bounds.bottom()
        );
        assert!(
            pan_chip.top() > volume_chip.top(),
            "pan sub-lane not stacked below volume"
        );

        // Clips remain clickable while sub-lanes are open.
        run(&mut view, &mut project, tap(clip_bounds.center()));
        assert_eq!(selected_clip, Some(SelectedClip::Midi(clip)));
        assert!(view.selection.contains(&(t1, SelectedClip::Midi(clip))));
    }

    #[test]
    fn zero_key_mutes_selected_midi_clip_and_marks_sequence_dirty() {
        // Regression test (audit #4 / test #4): muting a MIDI clip changes
        // the compiled sequence, so the engine must be resynced.
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let a = project.add_clip(t1, "A", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = Some(SelectedClip::Midi(a));
        let mut focus = EditorFocus::Timeline;
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        let (out, _) = run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![egui::Event::Key {
                key: egui::Key::Num0,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(project.clip(t1, a).unwrap().muted, "0 key must mute");
        assert!(
            out.sequence_dirty,
            "MIDI clip mute must sync the engine sequence"
        );
    }

    #[test]
    fn open_sub_lanes_do_not_shift_the_next_track_header_or_lane() {
        // Regression test (audit P0-5 / test #3): gutter sub-headers used
        // to allocate AUTO_LANE_HEIGHT twice, pushing track 2's header
        // 44px per open lane below its clip lane.
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Second").unwrap();
        project.add_clip(t1, "A", 0, 1_920).unwrap();
        project.add_clip(t2, "B", 0, 1_920).unwrap();
        let mut selected_track = Some(t1);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        view.automation_lanes
            .insert(t1, vec![AutoParam::Volume, AutoParam::Pan]);

        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );

        let header2 = view
            .last_track_header_rects
            .iter()
            .find(|(id, _)| *id == t2)
            .map(|(_, rect)| *rect)
            .expect("track 2 header rect captured");
        let lane2 = view
            .last_lane_rects
            .iter()
            .find(|(id, _)| *id == t2)
            .map(|(_, rect)| *rect)
            .expect("track 2 lane rect captured");
        assert!(
            (header2.center().y - lane2.center().y).abs() < 1.0,
            "track 2 header center {} vs lane center {}",
            header2.center().y,
            lane2.center().y
        );
    }

    #[test]
    fn collapsed_group_hides_member_rows_and_expanding_restores_them() {
        let ctx = egui::Context::default();
        let mut view = TimelineView::default();
        let mut project = crate::empty_project();
        let member = project.tracks[0].id;
        let group = project.add_group_track("Bus").unwrap();
        assert!(project.set_output_bus(member, Some(group)));
        let mut selected_track = Some(member);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;

        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        assert!(
            view.last_track_header_rects
                .iter()
                .any(|(id, _)| *id == member),
            "member header visible before collapse"
        );

        view.collapsed_groups.insert(group);
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        assert!(
            view.last_track_header_rects
                .iter()
                .any(|(id, _)| *id == group),
            "group header stays visible when collapsed"
        );
        assert!(
            !view
                .last_track_header_rects
                .iter()
                .any(|(id, _)| *id == member),
            "member header hidden when group collapsed"
        );
        assert!(
            !view.last_lane_rects.iter().any(|(id, _)| *id == member),
            "member lane hidden when group collapsed"
        );

        view.collapsed_groups.remove(&group);
        run_timeline_frame(
            &ctx,
            &mut view,
            &mut project,
            &mut selected_track,
            &mut selected_clip,
            &mut focus,
            vec![],
        );
        assert!(
            view.last_track_header_rects
                .iter()
                .any(|(id, _)| *id == member),
            "member header restored after expanding"
        );
    }
}
````

### FILE `crates/daw-ui/src/theme.rs` (2928 lines, 102.5 KB)

````rust
//! OverDAW design system: Material 3–inspired dark tonal surfaces, semantic role colors,
//! typography, vector icons, and reusable workstation widgets.
//!
//! Rules of thumb:
//! - Prefer tonal surface stepping (`BG0` -> `BG1` -> `CARD` -> `BG3`) over heavy borders.
//! - One **Primary** button per view (the action the view exists for).
//! - **Secondary** for ordinary actions, **Ghost** inside toolbars, **Danger** for
//!   destructive actions (red appears on hover / focus, not at rest).
//! - Each on-state color has exactly one meaning (see [`role`]).
//! - Heights come from [`Size`] (20 / 24 / 32 pt); radii from [`radius`] (4 / 8 / 12 / 16 pt).

// The full kit is ported ahead of the surfaces that use it; later passes adopt the rest.
#![allow(dead_code)]

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontFamily, FontId, Margin, Pos2, Rect, Response, Sense,
    Shadow, Stroke, StrokeKind, Ui, Vec2, Widget, pos2, vec2,
};

/// 4-step Material 3 Pro Studio corner radius ramp.
pub mod radius {
    /// Notes, value boxes, keycaps, meter wells, progress tracks.
    pub const XS: u8 = 4;
    /// Buttons, track cards, clip cards, workspace wells, segmented tracks.
    pub const SM: u8 = 8;
    /// Inspector cards, transport capsules, popovers, snackbars, menus.
    pub const MD: u8 = 12;
    /// Dialogs and command palette.
    pub const LG: u8 = 16;
}

/// Surface and text colors (Material 3 Dark cool slate-navy tonal ramp).
pub mod palette {
    use eframe::egui::Color32;

    /// Deepest window/recessed background behind panels and readouts (`surface_dim`).
    pub const BG0: Color32 = Color32::from_rgb(14, 17, 23);
    /// Recessed workspace canvas (timeline lanes, piano grid).
    pub const CANVAS: Color32 = Color32::from_rgb(13, 16, 23);
    /// Alternate bar shading on the canvas (zebra bars).
    pub const CANVAS_ALT: Color32 = Color32::from_rgb(17, 21, 30);
    /// Pinned ruler strips above editing canvases.
    pub const RULER: Color32 = Color32::from_rgb(20, 24, 33);
    /// Primary panels (`surface`).
    pub const BG1: Color32 = Color32::from_rgb(20, 24, 33);
    /// Tonal cards sitting on `BG1` (`surface_container`).
    pub const CARD: Color32 = Color32::from_rgb(27, 32, 44);
    /// Raised surfaces: dialogs, menus, popovers, snackbars (`surface_container_high`).
    pub const BG2: Color32 = Color32::from_rgb(34, 40, 54);
    /// Controls at rest (`surface_container_highest`).
    pub const BG3: Color32 = Color32::from_rgb(42, 50, 66);
    /// Controls on hover.
    pub const BG4: Color32 = Color32::from_rgb(51, 61, 79);
    /// Subtle structural hairline between sections (`outline_variant`, ~7% white).
    pub const DIVIDER: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
    /// Subtle hairline for tonal outlines (~7% white).
    pub const CARD_BORDER: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
    /// Control borders and text inputs (`outline`, ~16% white).
    pub const BORDER: Color32 = Color32::from_rgba_premultiplied(41, 41, 41, 41);
    /// Borders on hover / emphasis (~28% white).
    pub const BORDER_STRONG: Color32 = Color32::from_rgba_premultiplied(72, 72, 72, 72);
    /// Primary text.
    pub const TEXT: Color32 = Color32::from_rgb(228, 233, 241);
    /// Secondary text and labels (≥ 7:1 on BG1).
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(166, 176, 194);
    /// Hints and disabled text (≥ 4.5:1 on BG0 through BG3).
    pub const TEXT_FAINT: Color32 = Color32::from_rgb(146, 156, 176);
    /// Text on light fills (amber, gold, teal).
    pub const TEXT_ON_LIGHT: Color32 = Color32::from_rgb(16, 19, 25);
}

/// One color per meaning (Material 3 Dark semantic tokens).
pub mod role {
    use eframe::egui::Color32;

    /// Primary M3 Dark accent (`#8AB4F8` Google Dark Blue).
    pub const ACCENT: Color32 = Color32::from_rgb(138, 180, 248);
    /// Ink on filled Primary buttons (`#062E6F`, WCAG AA/AAA on `ACCENT`).
    pub const ON_PRIMARY: Color32 = Color32::from_rgb(6, 46, 111);
    /// Tonal container for selected segments & active tonal chips (`#1D3557`).
    pub const PRIMARY_CONTAINER: Color32 = Color32::from_rgb(29, 53, 87);
    /// Text/icon inside `PRIMARY_CONTAINER` (`#D3E3FD`).
    pub const ON_PRIMARY_CONTAINER: Color32 = Color32::from_rgb(211, 227, 253);
    /// Hover accent (`#A8C7FA`).
    pub const ACCENT_HOVER: Color32 = Color32::from_rgb(168, 199, 250);
    /// Unified keyboard focus ring across all editors.
    pub const FOCUS: Color32 = ACCENT;
    /// Playhead needle and scrubber handle.
    pub const PLAYHEAD: Color32 = Color32::from_rgb(110, 214, 255);
    /// Studio transport / dBFS numeric readout ink (`#E4E9F1`).
    pub const READOUT: Color32 = Color32::from_rgb(228, 233, 241);
    /// Record arm and recording.
    pub const RECORD: Color32 = Color32::from_rgb(198, 60, 68);
    /// Mute (magenta-rose: distinct hue from record red).
    pub const MUTE: Color32 = Color32::from_rgb(202, 100, 180);
    /// Solo.
    pub const SOLO: Color32 = Color32::from_rgb(232, 158, 56);
    /// Transport loop.
    pub const LOOP: Color32 = Color32::from_rgb(220, 196, 98);
    /// Input monitoring.
    pub const MONITOR: Color32 = Color32::from_rgb(66, 188, 164);
    /// Metronome.
    pub const METRONOME: Color32 = Color32::from_rgb(154, 130, 238);
    /// Playing transport.
    pub const PLAY: Color32 = Color32::from_rgb(76, 188, 120);
    /// Destructive actions.
    pub const DANGER: Color32 = Color32::from_rgb(218, 82, 82);
    /// M3 Dark error container (`#3B1E24`) for error snackbars and alerts.
    pub const DANGER_CONTAINER: Color32 = Color32::from_rgb(59, 30, 36);
    /// Text/icon on `DANGER_CONTAINER` (`#FFB4AB`).
    pub const ON_DANGER_CONTAINER: Color32 = Color32::from_rgb(255, 180, 171);
    /// Audio online indicator.
    pub const ONLINE: Color32 = Color32::from_rgb(76, 188, 120);
    /// Live numeric displays: playhead, timecode, master level.
    pub const DISPLAY: Color32 = READOUT;
    /// Where a dragged file or clip will land.
    pub const DROP_TARGET: Color32 = PLAY;
    /// Timeline markers.
    pub const MARKER: Color32 = Color32::from_rgb(242, 154, 118);
    /// Automation lanes.
    pub const AUTO_VOLUME: Color32 = Color32::from_rgb(242, 192, 104);
    pub const AUTO_PAN: Color32 = Color32::from_rgb(128, 206, 246);
    pub const AUTO_PARAM: Color32 = Color32::from_rgb(192, 152, 246);
}

/// Soft shadow for popovers, menus, and snackbars.
pub const SHADOW_POPUP: Shadow = Shadow {
    offset: [0, 4],
    blur: 14,
    spread: 0,
    color: Color32::from_black_alpha(115),
};

/// Deeper shadow for modal sheets and floating tool windows.
pub const SHADOW_ELEVATED: Shadow = Shadow {
    offset: [0, 8],
    blur: 24,
    spread: 0,
    color: Color32::from_black_alpha(150),
};

/// Font family for semibold UI text (falls back to the regular face).
pub fn semibold() -> FontFamily {
    FontFamily::Name("ui-semibold".into())
}

pub(crate) fn medium() -> FontFamily {
    FontFamily::Name("ui-medium".into())
}

/// 5-step Material 3 Pro Studio type scale (zero sub-10 pt text).
pub mod typography {
    use super::*;

    /// 15 pt JetBrains Mono tabular readout (Position, BPM, Meter, Loop bounds).
    pub fn readout() -> FontId {
        FontId::new(15.0, FontFamily::Monospace)
    }

    /// 15 pt Inter SemiBold (Window titles, empty-state heading, Inspector track title).
    pub fn title() -> FontId {
        FontId::new(15.0, semibold())
    }

    /// 13 pt Inter Regular (Buttons, menu items, settings labels, command palette rows).
    pub fn body() -> FontId {
        FontId::new(13.0, FontFamily::Proportional)
    }

    /// 13 pt Inter Medium.
    pub fn body_medium() -> FontId {
        FontId::new(13.0, medium())
    }

    /// 12 pt Inter Medium (Toolbar controls, Inspector row captions, clip titles).
    pub fn label() -> FontId {
        FontId::new(12.0, medium())
    }

    /// 12 pt Inter Regular.
    pub fn label_regular() -> FontId {
        FontId::new(12.0, FontFamily::Proportional)
    }

    /// 12 pt JetBrains Mono Regular (Parameter value boxes, readouts).
    pub fn label_mono() -> FontId {
        FontId::new(12.0, FontFamily::Monospace)
    }

    /// 10.5 pt Inter SemiBold uppercase (Card overlines, badges).
    pub fn micro() -> FontId {
        FontId::new(10.5, semibold())
    }

    /// 10.5 pt JetBrains Mono Regular (Meter dB ticks, keycaps, gutter pitch labels).
    pub fn micro_mono() -> FontId {
        FontId::new(10.5, FontFamily::Monospace)
    }
}

/// Loads the UI typeface and installs the type scale and widget visuals.
pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(egui::Theme::Dark, apply_style);
}

/// Bundle the same fonts on every platform (Inter in three weights, JetBrains Mono NL for
/// numbers), retaining egui's glyph fallbacks.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    for (family, name, bytes) in [
        (
            FontFamily::Proportional,
            "Inter Regular",
            include_bytes!("../assets/inter/Inter-Regular.ttf").as_slice(),
        ),
        (
            medium(),
            "Inter Medium",
            include_bytes!("../assets/inter/Inter-Medium.ttf").as_slice(),
        ),
        (
            semibold(),
            "Inter SemiBold",
            include_bytes!("../assets/inter/Inter-SemiBold.ttf").as_slice(),
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
        let mut faces = fallback.clone();
        faces.insert(0, name.into());
        fonts.families.insert(family, faces);
    }
    fonts.font_data.insert(
        "JetBrains Mono NL".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/jetbrains-mono/JetBrainsMonoNL-Regular.ttf"
        ))),
    );
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "JetBrains Mono NL".into());
    ctx.set_fonts(fonts);
}

fn apply_style(style: &mut egui::Style) {
    use egui::{TextStyle, style::WidgetVisuals};
    use palette::*;

    style.text_styles = [
        (
            TextStyle::Small,
            FontId::new(10.5, FontFamily::Proportional),
        ),
        (TextStyle::Body, typography::body()),
        (TextStyle::Button, typography::body_medium()),
        (TextStyle::Heading, typography::title()),
        (TextStyle::Monospace, typography::label_mono()),
    ]
    .into();

    let v = &mut style.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = BG1;
    v.window_fill = BG2;
    v.faint_bg_color = CARD;
    v.extreme_bg_color = BG0;
    v.text_edit_bg_color = Some(BG0);
    v.window_stroke = Stroke::new(1.0, DIVIDER);
    v.window_corner_radius = CornerRadius::same(radius::LG);
    v.window_shadow = SHADOW_ELEVATED;
    v.menu_corner_radius = CornerRadius::same(radius::MD);
    v.popup_shadow = SHADOW_POPUP;
    v.weak_text_color = Some(TEXT_FAINT);
    v.hyperlink_color = role::ACCENT;
    v.error_fg_color = role::ON_DANGER_CONTAINER;
    v.warn_fg_color = role::SOLO;
    v.selection.bg_fill = role::PRIMARY_CONTAINER;
    v.selection.stroke = Stroke::new(1.0, role::ON_PRIMARY_CONTAINER);
    v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.55 };
    v.slider_trailing_fill = true;

    let widget = |weak_bg: Color32, bg: Color32, border: Color32, fg: Color32, expansion: f32| {
        WidgetVisuals {
            bg_fill: bg,
            weak_bg_fill: weak_bg,
            bg_stroke: Stroke::new(1.0, border),
            corner_radius: CornerRadius::same(radius::SM),
            fg_stroke: Stroke::new(1.0, fg),
            expansion,
        }
    };
    v.widgets.noninteractive = widget(CARD, BG1, DIVIDER, TEXT_MUTED, 0.0);
    v.widgets.inactive = widget(BG3, BG0, BORDER, TEXT, 0.0);
    v.widgets.hovered = widget(BG4, BG0, BORDER_STRONG, Color32::WHITE, 0.0);
    v.widgets.active = widget(BG4, BG2, role::ACCENT, Color32::WHITE, 0.0);
    v.widgets.open = widget(BG4, BG3, role::ACCENT, Color32::WHITE, 0.0);
    // Themed widgets carry their own Material 3 disabled tokens (quiet BG3 wash +
    // TEXT_FAINT ink); egui's blanket 50 % opacity dim would mute those tokens a
    // second time and push disabled text below 3.5:1 contrast.
    v.disabled_alpha = 1.0;

    let s = &mut style.spacing;
    s.item_spacing = vec2(8.0, 8.0);
    s.button_padding = vec2(12.0, 4.0);
    s.interact_size = vec2(40.0, 24.0);
    s.menu_margin = Margin::same(8);
    s.window_margin = Margin::same(16);
    s.slider_rail_height = 4.0;
    style.drag_value_text_style = egui::TextStyle::Monospace;
    style.animation_time = 0.12;
}

/// Control heights on the 20 / 24 / 32 scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Small,
    Medium,
    Large,
}

impl Size {
    pub const fn height(self) -> f32 {
        match self {
            Self::Small => 20.0,
            Self::Medium => 24.0,
            Self::Large => 32.0,
        }
    }

    const fn font(self) -> f32 {
        match self {
            Self::Small => 12.0,
            Self::Medium => 13.0,
            Self::Large => 13.0,
        }
    }

    const fn pad(self) -> f32 {
        match self {
            Self::Small => 8.0,
            Self::Medium => 12.0,
            Self::Large => 16.0,
        }
    }

    const fn radius(self) -> u8 {
        match self {
            Self::Small | Self::Medium | Self::Large => radius::SM,
        }
    }

    const fn icon(self) -> f32 {
        match self {
            Self::Small => 11.0,
            Self::Medium => 13.0,
            Self::Large => 14.0,
        }
    }
}

/// Visual weight of a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

/// How a toggle shows its on state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnStyle {
    /// Solid role-colored fill (record armed, mute, solo, loop).
    Solid,
    /// Tinted fill with role-colored text, for "normal" on states such as input
    /// monitoring, so a column of them doesn't shout.
    Tint,
}

/// Vector icons painted at any size (no icon font needed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Play,
    Stop,
    Record,
    Loop,
    Metronome,
    Plus,
    Minus,
    ChevronUp,
    ChevronDown,
    Close,
    Fit,
    #[allow(dead_code)] // Part of the icon set; kept available for help affordances.
    Help,
    Window,
    Alert,
    /// Speaker: input monitoring.
    Monitor,
    /// Breakpoint curve: automation lanes.
    Automation,
    /// Magnifying glass: command palette and parameter filters.
    Search,
    Undo,
    Redo,
    #[allow(dead_code)] // Part of the icon set; not drawn anywhere yet.
    Check,
    Music,
    #[allow(dead_code)] // Part of the icon set; kept available for audio input headers.
    Mic,
    /// Vertical 3-dot overflow menu (`⋮`).
    MoreVert,
    /// Left-sidebar panel: Track Inspector toggle.
    Sliders,
    /// Mini piano keys: Keyboard panel toggle.
    Piano,
}

/// A themed button, toggle, or icon button.
#[must_use = "add it with `ui.add(...)`"]
pub struct Button {
    text: String,
    icon: Option<Icon>,
    icon_color: Option<Color32>,
    leading_dot: Option<Color32>,
    kind: Kind,
    size: Size,
    min_width: f32,
    pill: bool,
    toggle: Option<(bool, Color32, OnStyle)>,
    /// Play↔pause morph amount for [`Icon::Play`] (0 = play, 1 = pause).
    morph: Option<f32>,
    /// 0..=1 glow added on top of the fill (recording pulse, count-in beat).
    glow: f32,
    tooltip: Option<String>,
    accessible_label: Option<String>,
    chevron: bool,
    corners: Option<CornerRadius>,
    fixed_width: Option<f32>,
}

impl Button {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            icon: None,
            icon_color: None,
            leading_dot: None,
            kind: Kind::Secondary,
            size: Size::Medium,
            min_width: 0.0,
            pill: false,
            toggle: None,
            morph: None,
            glow: 0.0,
            tooltip: None,
            accessible_label: None,
            chevron: false,
            corners: None,
            fixed_width: None,
        }
    }

    /// Icon-only button (give it a tooltip for its name).
    pub fn icon(icon: Icon) -> Self {
        Self::new("").with_icon(icon)
    }

    pub fn primary(text: impl Into<String>) -> Self {
        Self::new(text).kind(Kind::Primary)
    }

    pub fn danger(text: impl Into<String>) -> Self {
        Self::new(text).kind(Kind::Danger)
    }

    pub fn toggled(mut self, on: bool, color: Color32, style: OnStyle) -> Self {
        self.toggle = Some((on, color, style));
        self
    }

    pub fn with_icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Overrides the icon's color while the button is enabled (e.g., idle red record dot).
    pub fn icon_color(mut self, color: Color32) -> Self {
        self.icon_color = Some(color);
        self
    }

    /// Draws a small status light before the label (e.g., audio online/offline chip).
    pub fn leading_dot(mut self, color: Color32) -> Self {
        self.leading_dot = Some(color);
        self
    }

    pub fn kind(mut self, kind: Kind) -> Self {
        self.kind = kind;
        self
    }

    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    pub fn small(self) -> Self {
        self.size(Size::Small)
    }

    pub fn large(self) -> Self {
        self.size(Size::Large)
    }

    pub fn pill(mut self) -> Self {
        self.pill = true;
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    pub fn morph(mut self, amount: f32) -> Self {
        self.morph = Some(amount.clamp(0.0, 1.0));
        self
    }

    pub fn glow(mut self, amount: f32) -> Self {
        self.glow = amount.clamp(0.0, 1.0);
        self
    }

    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn accessible_label(mut self, text: impl Into<String>) -> Self {
        self.accessible_label = Some(text.into());
        self
    }

    /// Overrides the corner radii (joined split buttons square their inner edges).
    pub fn corners(mut self, corners: CornerRadius) -> Self {
        self.corners = Some(corners);
        self
    }

    /// Exact width, even narrower than the height (split-button chevrons).
    pub fn fixed_width(mut self, width: f32) -> Self {
        self.fixed_width = Some(width);
        self
    }

    /// Adds a ▾ chevron (for buttons that open a menu).
    pub fn menu(mut self) -> Self {
        self.chevron = true;
        self
    }
}

/// Mixes two colors in gamma space (`t = 0` → `a`).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t.clamp(0.0, 1.0))
}

/// Relative luminance (WCAG).
fn luminance(c: Color32) -> f32 {
    let ch = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
}

/// Readable text color for a fill: white or near-black, whichever contrasts more.
pub fn text_on(fill: Color32) -> Color32 {
    let l = luminance(fill);
    let on_white = 1.05 / (l + 0.05);
    let on_dark = (l + 0.05) / (luminance(palette::TEXT_ON_LIGHT) + 0.05);
    if on_dark > on_white {
        palette::TEXT_ON_LIGHT
    } else {
        Color32::WHITE
    }
}

struct Look {
    fill: Color32,
    border: Color32,
    text: Color32,
}

impl Button {
    fn look(&self, enabled: bool, hover: f32, press: f32) -> Look {
        use palette::*;
        let rest = match (self.toggle, self.kind) {
            (Some((true, color, OnStyle::Solid)), _) => Look {
                fill: color,
                border: color,
                text: text_on(color),
            },
            (Some((true, color, OnStyle::Tint)), _) => Look {
                fill: if color == role::ACCENT {
                    role::PRIMARY_CONTAINER
                } else {
                    mix(BG2, color, 0.22)
                },
                border: Color32::TRANSPARENT,
                text: if color == role::ACCENT {
                    role::ON_PRIMARY_CONTAINER
                } else {
                    mix(TEXT, color, 0.45)
                },
            },
            (Some((false, _, _)), _) | (None, Kind::Secondary) => Look {
                fill: BG3,
                border: Color32::TRANSPARENT,
                text: TEXT,
            },
            (None, Kind::Primary) => Look {
                fill: role::ACCENT,
                border: role::ACCENT,
                text: role::ON_PRIMARY,
            },
            (None, Kind::Ghost) => Look {
                fill: Color32::TRANSPARENT,
                border: Color32::TRANSPARENT,
                text: TEXT_MUTED,
            },
            (None, Kind::Danger) => Look {
                fill: BG3,
                border: Color32::TRANSPARENT,
                text: role::ON_DANGER_CONTAINER,
            },
        };
        if !enabled {
            // Material 3 disabled tokens: a quiet BG3 wash with muted-but-readable ink,
            // never the filled primary's dark ink blended toward the dark panel. A
            // latched Solid toggle keeps a dimmed tint of its own hue so its state
            // stays legible; everything else reads as a plain disabled control.
            if let Some((true, color, OnStyle::Solid)) = self.toggle {
                let fill = mix(color, BG1, 0.5);
                return Look {
                    fill,
                    border: fill,
                    text: text_on(fill),
                };
            }
            return Look {
                fill: if rest.fill == Color32::TRANSPARENT {
                    rest.fill
                } else {
                    BG3
                },
                border: Color32::TRANSPARENT,
                text: TEXT_FAINT,
            };
        }
        let hovered = match (self.toggle, self.kind) {
            (Some((true, color, OnStyle::Solid)), _) => Look {
                fill: mix(
                    color,
                    if rest.text == Color32::WHITE {
                        BG1
                    } else {
                        Color32::WHITE
                    },
                    0.12,
                ),
                border: mix(color, Color32::WHITE, 0.28),
                text: rest.text,
            },
            (None, Kind::Primary) => Look {
                fill: mix(role::ACCENT, Color32::WHITE, 0.14),
                border: role::ACCENT_HOVER,
                text: role::ON_PRIMARY,
            },
            (None, Kind::Danger) => Look {
                fill: mix(role::DANGER, BG1, 0.18),
                border: role::DANGER,
                text: Color32::WHITE,
            },
            (None, Kind::Ghost) => Look {
                fill: BG3,
                border: Color32::TRANSPARENT,
                text: TEXT,
            },
            (Some((true, color, OnStyle::Tint)), _) => Look {
                fill: mix(rest.fill, BG4, 0.55),
                border: mix(Color32::TRANSPARENT, color, 0.45),
                text: Color32::WHITE,
            },
            _ => Look {
                fill: mix(rest.fill, BG4, 0.85),
                border: BORDER,
                text: Color32::WHITE,
            },
        };
        let mut look = Look {
            fill: mix(rest.fill, hovered.fill, hover),
            border: mix(rest.border, hovered.border, hover),
            text: mix(rest.text, hovered.text, hover),
        };
        // Material tonal state layer on press (no geometry shrink).
        let press_darkening = if luminance(look.text) < 0.2 {
            0.08
        } else {
            0.22
        };
        look.fill = mix(look.fill, BG1, press_darkening * press);
        look
    }
}

impl Widget for Button {
    fn ui(self, ui: &mut Ui) -> Response {
        let size = self.size;
        let font = FontId::new(
            size.font(),
            if self.kind == Kind::Ghost && self.toggle.is_none() {
                FontFamily::Proportional
            } else {
                medium()
            },
        );
        let galley = (!self.text.is_empty()).then(|| {
            ui.painter()
                .layout_no_wrap(self.text.clone(), font, Color32::PLACEHOLDER)
        });
        let dot_w = if self.leading_dot.is_some() { 8.0 } else { 0.0 };
        let icon_w = if self.icon.is_some() {
            size.icon()
        } else {
            0.0
        };
        let gap = 6.0;
        let text_w = galley.as_ref().map_or(0.0, |g| g.size().x);
        let mut content_w = dot_w + icon_w + text_w;
        if self.leading_dot.is_some() && (self.icon.is_some() || galley.is_some()) {
            content_w += gap;
        }
        if self.icon.is_some() && galley.is_some() {
            content_w += gap;
        }
        if self.chevron {
            content_w += gap + 7.0;
        }
        let icon_only = galley.is_none() && self.icon.is_some() && self.leading_dot.is_none();
        let width = if let Some(width) = self.fixed_width {
            width
        } else if icon_only {
            size.height().max(self.min_width)
        } else {
            (content_w + 2.0 * size.pad()).max(self.min_width)
        };
        let (rect, response) = ui.allocate_exact_size(vec2(width, size.height()), Sense::click());
        let enabled = ui.is_enabled();
        let label = self.accessible_label.as_deref().unwrap_or_else(|| {
            if self.text.is_empty() {
                self.tooltip.as_deref().unwrap_or_default()
            } else {
                &self.text
            }
        });
        let toggled = self.toggle.map(|(on, _, _)| on);
        response.widget_info(|| match toggled {
            Some(on) => egui::WidgetInfo::selected(egui::Role::Button, enabled, on, label),
            None => egui::WidgetInfo::labeled(egui::Role::Button, enabled, label),
        });

        if ui.is_rect_visible(rect) {
            let ctx = ui.ctx();
            let hover = ctx.animate_bool_with_time_and_easing(
                response.id.with("hover"),
                response.hovered() && enabled,
                0.09,
                emath_ease_out,
            );
            let press = ctx.animate_bool_with_time(
                response.id.with("press"),
                response.is_pointer_button_down_on() && enabled,
                0.06,
            );
            let focus = ctx.animate_bool_with_time(
                response.id.with("focus"),
                response.has_focus() && enabled,
                0.10,
            );
            let look = self.look(enabled, hover, press);
            let radius = self.corners.unwrap_or(CornerRadius::same(if self.pill {
                (size.height() * 0.5).round() as u8
            } else {
                size.radius()
            }));
            let painter = ui.painter();
            painter.rect(
                rect,
                radius,
                look.fill,
                if look.border == Color32::TRANSPARENT {
                    Stroke::NONE
                } else {
                    Stroke::new(1.0, look.border)
                },
                StrokeKind::Inside,
            );
            if self.glow > 0.0 {
                let glow_color = self.toggle.map_or(role::ACCENT, |(_, color, _)| color);
                let glow = mix(glow_color, Color32::WHITE, 0.6).gamma_multiply(self.glow);
                painter.rect_stroke(rect, radius, Stroke::new(2.0, glow), StrokeKind::Inside);
            }
            if focus > 0.0 {
                painter.rect_stroke(
                    rect.expand(2.0),
                    CornerRadius::same(radius.nw.saturating_add(2)),
                    Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }

            let mut x = rect.center().x - content_w / 2.0;
            let cy = rect.center().y;
            if let Some(dot) = self.leading_dot {
                let center = pos2(x + dot_w / 2.0, cy);
                let dot_color = if enabled {
                    dot
                } else {
                    mix(dot, palette::BG1, 0.55)
                };
                painter.circle_filled(center, 4.5, dot_color.gamma_multiply(0.26));
                painter.circle_filled(center, 2.8, dot_color);
                x += dot_w + gap;
            }
            if let Some(icon) = self.icon {
                let center = pos2(x + icon_w / 2.0, cy);
                let tint = if enabled {
                    self.icon_color.unwrap_or(look.text)
                } else {
                    look.text
                };
                match (icon, self.morph) {
                    (Icon::Play, Some(t)) => paint_play_pause(painter, center, icon_w, tint, t),
                    _ => paint_icon(painter, icon, center, icon_w, tint),
                }
                x += icon_w + if galley.is_some() { gap } else { 0.0 };
            }
            if let Some(galley) = galley {
                let pos = pos2(x, cy - galley.size().y / 2.0);
                x += galley.size().x;
                painter.galley(pos, galley, look.text);
            }
            if self.chevron {
                paint_icon(
                    painter,
                    Icon::ChevronDown,
                    pos2(x + gap + 3.5, cy),
                    7.0,
                    mix(look.text, look.fill, 0.25),
                );
            }
        }

        let mut response = response;
        if let Some(tip) = self.tooltip {
            response = response.on_hover_text(tip);
        }
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        response
    }
}

fn emath_ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t) * (1.0 - t)
}

/// Material 3–style tonal card container for inspector sections, dialog groups, and empty states.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    card_with_margin(ui, Margin::same(12), add)
}

pub fn card_with_margin<R>(
    ui: &mut Ui,
    margin: Margin,
    add: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::Frame::new()
        .fill(palette::CARD)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(radius::MD))
        .inner_margin(margin)
        // A Frame lays out with its parent's layout; cards are vertical
        // stacks even inside a horizontal row (the Devices chain), or
        // their contents squeeze into one overlapping line.
        .show(ui, |ui| ui.vertical(add).inner)
}

/// Subtle vertical divider line inside horizontal toolbars and LCD clusters.
pub fn divider_v(ui: &mut Ui, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(1.0, height), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, palette::DIVIDER);
}

/// Pill-shaped search input with a leading magnifying glass and trailing clear (`×`) button.
pub fn search_field(ui: &mut Ui, id_salt: &str, query: &mut String, hint: &str) -> Response {
    let mut cleared = false;
    let mut edit_resp = None;
    egui::Frame::new()
        .fill(palette::BG0)
        .stroke(Stroke::new(1.0, palette::BORDER))
        .corner_radius(CornerRadius::same(radius::MD))
        .inner_margin(Margin::symmetric(12, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (icon_rect, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
                paint_icon(
                    ui.painter(),
                    Icon::Search,
                    icon_rect.center(),
                    12.0,
                    palette::TEXT_FAINT,
                );
                let clear_w = if query.is_empty() { 0.0 } else { 22.0 };
                let field_w = (ui.available_width() - clear_w).max(60.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(query)
                        .id_salt(id_salt)
                        .hint_text(hint)
                        .frame(egui::Frame::NONE)
                        .desired_width(field_w),
                );
                if !query.is_empty()
                    && ui
                        .add(
                            Button::icon(Icon::Close)
                                .small()
                                .kind(Kind::Ghost)
                                .tooltip("Clear search"),
                        )
                        .clicked()
                {
                    query.clear();
                    cleared = true;
                }
                edit_resp = Some(resp);
            });
        });
    let mut resp = edit_resp.expect("search field always creates TextEdit");
    if cleared {
        resp.mark_changed();
        resp.request_focus();
    }
    resp
}

/// Google Workspace–style rounded search trigger pill for the header bar (`Search commands…`).
/// Shrinks cleanly to an icon-only search button when `width < 64.0`.
pub fn search_trigger(ui: &mut Ui, placeholder: &str, shortcut: &str, width: f32) -> Response {
    let compact = width < 64.0;
    let w = if compact {
        Size::Medium.height()
    } else {
        width
    };
    let (rect, response) = ui.allocate_exact_size(vec2(w, Size::Medium.height()), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            format!("{placeholder} ({shortcut})"),
        )
    });
    if ui.is_rect_visible(rect) {
        let ctx = ui.ctx();
        let hover = ctx.animate_bool_with_time_and_easing(
            response.id.with("hover"),
            response.hovered(),
            0.09,
            emath_ease_out,
        );
        let focus =
            ctx.animate_bool_with_time(response.id.with("focus"), response.has_focus(), 0.10);
        let fill = if compact {
            mix(Color32::TRANSPARENT, palette::BG3, hover)
        } else {
            mix(palette::BG0, palette::BG2, hover)
        };
        let border = if compact {
            Color32::TRANSPARENT
        } else {
            mix(palette::DIVIDER, palette::BORDER, hover)
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(if compact { radius::SM } else { radius::MD }),
            fill,
            if border == Color32::TRANSPARENT {
                Stroke::NONE
            } else {
                Stroke::new(1.0, border)
            },
            StrokeKind::Inside,
        );
        if focus > 0.0 {
            painter.rect_stroke(
                rect.expand(2.0),
                CornerRadius::same(if compact {
                    radius::SM + 2
                } else {
                    radius::MD + 2
                }),
                Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                StrokeKind::Inside,
            );
        }
        if compact {
            paint_icon(
                painter,
                Icon::Search,
                rect.center(),
                Size::Medium.icon(),
                mix(palette::TEXT_MUTED, palette::TEXT, hover),
            );
        } else {
            paint_icon(
                painter,
                Icon::Search,
                pos2(rect.left() + 14.0, rect.center().y),
                12.0,
                mix(palette::TEXT_FAINT, palette::TEXT_MUTED, hover),
            );
            let show_placeholder = width >= 140.0;
            if show_placeholder {
                painter.text(
                    pos2(rect.left() + 26.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    placeholder,
                    typography::label_regular(),
                    mix(palette::TEXT_FAINT, palette::TEXT_MUTED, hover),
                );
            }
            if !shortcut.is_empty() && width >= 92.0 {
                let galley = painter.layout_no_wrap(
                    shortcut.to_owned(),
                    typography::micro_mono(),
                    palette::TEXT_FAINT,
                );
                let pill = Rect::from_min_size(
                    pos2(rect.right() - galley.size().x - 14.0, rect.center().y - 8.0),
                    vec2(galley.size().x + 8.0, 16.0),
                );
                painter.rect_filled(pill, CornerRadius::same(radius::XS), palette::BG2);
                painter.galley(
                    pill.center() - galley.size() / 2.0,
                    galley,
                    palette::TEXT_FAINT,
                );
            }
        }
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// Compact keyboard shortcut keycap chip (`Ctrl+K`, `Space`, `F1`).
pub fn keycap(ui: &mut Ui, text: &str) {
    if text.is_empty() {
        return;
    }
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        typography::micro_mono(),
        palette::TEXT_MUTED,
    );
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x + 10.0, 18.0), Sense::hover());
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(radius::XS),
        palette::BG0,
        Stroke::new(1.0, palette::DIVIDER),
        StrokeKind::Inside,
    );
    painter.galley(
        rect.center() - galley.size() / 2.0,
        galley,
        palette::TEXT_MUTED,
    );
}

/// Compact tonal status pill (`MIDI`, `MIC`, `AUTO`, `RETURN`).
pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), typography::micro(), Color32::PLACEHOLDER);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 12.0, 18.0), Sense::hover());
    let fill = mix(palette::BG2, color, 0.22);
    let ink = mix(palette::TEXT, color, 0.35);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(9), fill);
    painter.galley(rect.center() - galley.size() / 2.0, galley, ink);
    resp
}

/// Segmented control: one frame, equal-height segments, animated M3 tonal sliding indicator.
/// Returns `true` when the value changed.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut T,
    options: &[(T, &str)],
    size: Size,
) -> bool {
    segmented_with_tips(ui, id_salt, value, options, &[], size)
}

/// [`segmented`] with a hover tooltip per option (`tips[i]` for `options[i]`).
pub fn segmented_with_tips<T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut T,
    options: &[(T, &str)],
    tips: &[&str],
    size: Size,
) -> bool {
    let font = FontId::new(size.font(), semibold());
    let galleys: Vec<_> = options
        .iter()
        .map(|(_, label)| {
            ui.painter()
                .layout_no_wrap((*label).to_owned(), font.clone(), Color32::PLACEHOLDER)
        })
        .collect();
    let pad = (size.pad() - 2.0).max(6.0);
    let seg_w: Vec<f32> = galleys.iter().map(|g| g.size().x + 2.0 * pad).collect();
    let total: f32 = seg_w.iter().sum::<f32>() + 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, size.height()), Sense::hover());
    let painter = ui.painter_at(rect.expand(2.0));
    let radius = CornerRadius::same(size.radius());
    painter.rect_filled(rect, radius, palette::BG0);

    let base_id = ui.scope_id().with(("segmented", id_salt));
    let mut seg_rects = Vec::with_capacity(options.len());
    let mut x = rect.left() + 2.0;
    for w in &seg_w {
        seg_rects.push(Rect::from_min_size(
            pos2(x, rect.top() + 2.0),
            vec2(*w, rect.height() - 4.0),
        ));
        x += *w;
    }

    let mut changed = false;
    let mut responses = Vec::with_capacity(options.len());
    for (index, ((option, label), seg)) in options.iter().zip(&seg_rects).enumerate() {
        let mut response = ui.interact(*seg, base_id.with(index), Sense::click());
        if let Some(tip) = tips.get(index).filter(|tip| !tip.is_empty()) {
            response = response.on_hover_text(*tip);
        }
        let selected = *value == *option;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), selected, *label)
        });
        if response.clicked() && !selected {
            *value = *option;
            changed = true;
        }
        responses.push((response, *option == *value));
    }

    let seg_radius = CornerRadius::same(radius::XS);
    if let Some(sel_idx) = options.iter().position(|(opt, _)| *opt == *value) {
        let target = seg_rects[sel_idx];
        let rel_x = target.left() - rect.left();
        let anim_x = ui
            .ctx()
            .animate_value_with_time(base_id.with("slide_x"), rel_x, 0.14);
        let anim_w =
            ui.ctx()
                .animate_value_with_time(base_id.with("slide_w"), target.width(), 0.14);
        let indicator = Rect::from_min_size(
            pos2(rect.left() + anim_x, rect.top() + 2.0),
            vec2(anim_w, rect.height() - 4.0),
        );
        painter.rect_filled(indicator, seg_radius, role::PRIMARY_CONTAINER);
    }

    for ((seg, galley), (response, selected)) in seg_rects.iter().zip(galleys).zip(responses) {
        let hover = ui.ctx().animate_bool_with_time(
            response.id.with("hover"),
            response.hovered() && !selected,
            0.09,
        );
        if !selected && hover > 0.0 {
            painter.rect_filled(
                *seg,
                seg_radius,
                mix(Color32::TRANSPARENT, palette::BG3, hover),
            );
        }
        let focus =
            ui.ctx()
                .animate_bool_with_time(response.id.with("focus"), response.has_focus(), 0.10);
        if focus > 0.0 {
            painter.rect_stroke(
                *seg,
                seg_radius,
                Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                StrokeKind::Inside,
            );
        }
        let text = if selected {
            role::ON_PRIMARY_CONTAINER
        } else {
            mix(palette::TEXT_MUTED, palette::TEXT, hover)
        };
        painter.galley(seg.center() - galley.size() / 2.0, galley, text);
        if response.hovered() && !selected {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }
    changed
}

/// Material 3 Switch (`34×18` pill track + animated circular thumb).
#[must_use = "add it with `ui.add(...)`"]
pub struct Switch<'a> {
    on: &'a mut bool,
    text: String,
    color: Color32,
    tooltip: Option<String>,
    accessible_label: Option<String>,
}

impl<'a> Switch<'a> {
    pub fn new(on: &'a mut bool) -> Self {
        Self {
            on,
            text: String::new(),
            color: role::ACCENT,
            tooltip: None,
            accessible_label: None,
        }
    }

    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }

    pub fn color(mut self, color: Color32) -> Self {
        self.color = color;
        self
    }

    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn accessible_label(mut self, text: impl Into<String>) -> Self {
        self.accessible_label = Some(text.into());
        self
    }
}

impl Widget for Switch<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        const TRACK: Vec2 = vec2(34.0, 18.0);
        let galley = (!self.text.is_empty()).then(|| {
            ui.painter()
                .layout_no_wrap(self.text.clone(), typography::body(), Color32::PLACEHOLDER)
        });
        let gap = if galley.is_some() { 8.0 } else { 0.0 };
        let text_w = galley.as_ref().map_or(0.0, |g| g.size().x);
        let height = TRACK.y.max(galley.as_ref().map_or(0.0, |g| g.size().y));
        let (rect, mut response) =
            ui.allocate_exact_size(vec2(TRACK.x + gap + text_w, height), Sense::click());
        let enabled = ui.is_enabled();
        if enabled && response.clicked() {
            *self.on = !*self.on;
            response.mark_changed();
        }
        let label = self.accessible_label.as_deref().unwrap_or_else(|| {
            if self.text.is_empty() {
                self.tooltip.as_deref().unwrap_or("Toggle")
            } else {
                &self.text
            }
        });
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Switch, enabled, *self.on, label)
        });

        if ui.is_rect_visible(rect) {
            let ctx = ui.ctx();
            let anim = ctx.animate_bool_with_time_and_easing(
                response.id.with("switch"),
                *self.on,
                0.12,
                emath_ease_out,
            );
            let hover = ctx.animate_bool_with_time(
                response.id.with("hover"),
                enabled && response.hovered(),
                0.09,
            );
            let focus = ctx.animate_bool_with_time(
                response.id.with("focus"),
                enabled && response.has_focus(),
                0.10,
            );
            let track_rect =
                Rect::from_min_size(pos2(rect.left(), rect.center().y - TRACK.y * 0.5), TRACK);
            let on_track = if enabled {
                mix(self.color, Color32::WHITE, 0.08 * hover)
            } else {
                mix(self.color, palette::BG1, 0.55)
            };
            let off_track = if enabled {
                mix(palette::BG3, palette::BG4, hover)
            } else {
                mix(palette::BG3, palette::BG1, 0.5)
            };
            let track_fill = mix(off_track, on_track, anim);
            let off_stroke = mix(palette::BORDER, palette::BORDER_STRONG, hover);
            let stroke_alpha = 1.0 - anim;
            let painter = ui.painter();
            painter.rect(
                track_rect,
                CornerRadius::same(9),
                track_fill,
                if stroke_alpha > 0.01 {
                    Stroke::new(1.0, off_stroke.gamma_multiply(stroke_alpha))
                } else {
                    Stroke::NONE
                },
                StrokeKind::Inside,
            );
            if focus > 0.0 {
                painter.rect_stroke(
                    track_rect.expand(2.0),
                    CornerRadius::same(11),
                    Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }
            let thumb_x = egui::lerp((track_rect.left() + 9.0)..=(track_rect.right() - 9.0), anim);
            let thumb_r = egui::lerp(5.2..=6.5, anim) + 0.5 * hover;
            let on_thumb = if self.color == role::ACCENT {
                role::ON_PRIMARY
            } else {
                text_on(self.color)
            };
            let off_thumb = mix(palette::TEXT_MUTED, palette::TEXT, hover);
            let thumb_fill = if enabled {
                mix(off_thumb, on_thumb, anim)
            } else {
                mix(palette::TEXT_FAINT, palette::BG1, 0.45)
            };
            painter.circle_filled(pos2(thumb_x, track_rect.center().y), thumb_r, thumb_fill);
            if let Some(galley) = galley {
                let text_color = if enabled {
                    mix(palette::TEXT_MUTED, palette::TEXT, 0.4 + 0.6 * anim)
                } else {
                    palette::TEXT_FAINT
                };
                painter.galley(
                    pos2(
                        track_rect.right() + gap,
                        rect.center().y - galley.size().y * 0.5,
                    ),
                    galley,
                    text_color,
                );
            }
        }
        if let Some(tip) = self.tooltip {
            response = response.on_hover_text(tip);
        }
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        response
    }
}

/// Material 3 Dropdown button + popup menu, styled identically to [`Button::menu`].
#[must_use = "call `.show(ui, ...)`"]
pub struct Dropdown {
    id_salt: egui::IdSalt,
    selected_text: String,
    size: Size,
    width: Option<f32>,
    min_width: f32,
    tooltip: Option<String>,
    accessible_label: Option<String>,
}

impl Dropdown {
    pub fn new(
        id_salt: impl std::hash::Hash + std::fmt::Debug,
        selected_text: impl Into<String>,
    ) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            selected_text: selected_text.into(),
            size: Size::Medium,
            width: None,
            min_width: 0.0,
            tooltip: None,
            accessible_label: None,
        }
    }

    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    pub fn small(self) -> Self {
        self.size(Size::Small)
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    #[allow(dead_code)]
    pub fn min_width(mut self, min_width: f32) -> Self {
        self.min_width = min_width;
        self
    }

    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    #[allow(dead_code)]
    pub fn accessible_label(mut self, text: impl Into<String>) -> Self {
        self.accessible_label = Some(text.into());
        self
    }

    pub fn show<R>(self, ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> (Response, Option<R>) {
        let size = self.size;
        let font = FontId::new(size.font(), medium());
        let gap = 6.0;
        let chevron_w = 7.0;
        let width = if let Some(w) = self.width {
            w.max(36.0)
        } else {
            let g = ui.painter().layout_no_wrap(
                self.selected_text.clone(),
                font.clone(),
                Color32::PLACEHOLDER,
            );
            (g.size().x + gap + chevron_w + 2.0 * size.pad()).max(self.min_width)
        };
        let (rect, _) = ui.allocate_exact_size(vec2(width, size.height()), Sense::hover());
        let id = ui.scope_id().with(("dropdown", self.id_salt));
        let mut response = ui.interact(rect, id, Sense::click());
        let enabled = ui.is_enabled();
        let label = self
            .accessible_label
            .as_deref()
            .unwrap_or(&self.selected_text);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, enabled, label));

        if ui.is_rect_visible(rect) {
            let ctx = ui.ctx();
            let hover = ctx.animate_bool_with_time_and_easing(
                response.id.with("hover"),
                response.hovered() && enabled,
                0.09,
                emath_ease_out,
            );
            let press = ctx.animate_bool_with_time(
                response.id.with("press"),
                response.is_pointer_button_down_on() && enabled,
                0.06,
            );
            let focus = ctx.animate_bool_with_time(
                response.id.with("focus"),
                response.has_focus() && enabled,
                0.10,
            );
            let look = Button::new("")
                .kind(Kind::Secondary)
                .look(enabled, hover, press);
            let radius = CornerRadius::same(size.radius());
            let painter = ui.painter();
            painter.rect(
                rect,
                radius,
                look.fill,
                if look.border == Color32::TRANSPARENT {
                    Stroke::NONE
                } else {
                    Stroke::new(1.0, look.border)
                },
                StrokeKind::Inside,
            );
            if focus > 0.0 {
                painter.rect_stroke(
                    rect.expand(2.0),
                    CornerRadius::same(radius.nw.saturating_add(2)),
                    Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }
            let max_text_w = (rect.width() - 2.0 * size.pad() - gap - chevron_w).max(12.0);
            let mut job = egui::text::LayoutJob::single_section(
                self.selected_text.clone(),
                egui::TextFormat::simple(font, look.text),
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(max_text_w);
            let galley = painter.layout_job(job);
            let cy = rect.center().y;
            let text_x = if self.width.is_some() {
                rect.left() + size.pad()
            } else {
                let content_w = galley.size().x + gap + chevron_w;
                rect.center().x - content_w * 0.5
            };
            painter.galley(pos2(text_x, cy - galley.size().y * 0.5), galley, look.text);
            let chevron_pos_x = rect.right() - size.pad() - 3.5;
            paint_icon(
                painter,
                Icon::ChevronDown,
                pos2(chevron_pos_x, cy),
                7.0,
                mix(look.text, look.fill, 0.25),
            );
        }
        if let Some(tip) = self.tooltip {
            response = response.on_hover_text(tip);
        }
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let inner = egui::Popup::menu(&response)
            .show(|ui| {
                ui.set_min_width(rect.width().max(110.0));
                content(ui)
            })
            .map(|inner| inner.inner);
        (response, inner)
    }
}

/// Clean Material 3 dialog sheet frame (`BG2`, `16 px` radius, `16 px` padding).
pub fn dialog_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(palette::BG2)
        .stroke(Stroke::new(1.0, palette::DIVIDER))
        .corner_radius(CornerRadius::same(radius::LG))
        .shadow(SHADOW_ELEVATED)
        .inner_margin(Margin::same(16))
}

/// Borderless Material 3 dialog header bar: 15 pt title on left, optional badge, Ghost Close on right.
/// Returns `true` when closed via the Close button.
pub fn dialog_header(
    ui: &mut Ui,
    title: &str,
    status_badge: Option<(&str, Color32)>,
    open: &mut bool,
) -> bool {
    let mut closed = false;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(title)
                .family(semibold())
                .size(15.0)
                .color(palette::TEXT),
        );
        if let Some((text, color)) = status_badge {
            ui.add_space(4.0);
            badge(ui, text, color);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(
                    Button::icon(Icon::Close)
                        .kind(Kind::Ghost)
                        .tooltip("Close (Esc)")
                        .accessible_label(format!("Close {title}")),
                )
                .clicked()
            {
                *open = false;
                closed = true;
            }
        });
    });
    ui.add_space(8.0);
    closed
}

/// Determinate Material 3 linear progress bar (`4 px` rounded track, animated primary fill).
pub fn linear_progress(ui: &mut Ui, fraction: f32) {
    let width = ui.available_width().max(48.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let clamped = fraction.clamp(0.0, 1.0);
        let animated =
            ui.ctx()
                .animate_value_with_time(ui.scope_id().with("linear_progress"), clamped, 0.16);
        let painter = ui.painter();
        let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 4.0));
        painter.rect_filled(track, CornerRadius::same(radius::XS), palette::BG0);
        let fill_w = (track.width() * animated).max(if animated > 0.0 { 4.0 } else { 0.0 });
        if fill_w > 0.0 {
            let fill = Rect::from_min_size(track.left_top(), vec2(fill_w, track.height()));
            painter.rect_filled(fill, CornerRadius::same(radius::XS), role::ACCENT);
        }
    }
}

/// A themed button that opens a dropdown menu (adds a ▾ chevron).
pub fn menu_button<R>(
    ui: &mut Ui,
    button: Button,
    content: impl FnOnce(&mut Ui) -> R,
) -> (Response, Option<R>) {
    let response = ui.add(button.menu());
    let inner = egui::Popup::menu(&response)
        .show(content)
        .map(|inner| inner.inner);
    (response, inner)
}

/// A right-aligned button row (dialog footer) that only takes its own height.
pub fn footer(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(
        vec2(width, Size::Large.height()),
        egui::Layout::right_to_left(egui::Align::Center),
        add,
    );
}

/// Small status light.
pub fn status_dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    let painter = ui.painter();
    painter.circle_filled(rect.center(), 5.0, color.gamma_multiply(0.25));
    painter.circle_filled(rect.center(), 3.0, color);
}

/// Shared caption column width across Inspector and Settings rails.
pub const CAPTION_WIDTH: f32 = 72.0;

/// Muted caption placed before a control ("Snap", "Range", …).
pub fn caption(ui: &mut Ui, text: &str) -> Response {
    ui.label(
        egui::RichText::new(text)
            .size(12.0)
            .color(palette::TEXT_MUTED),
    )
}

/// Caption in a fixed-width column so a stack of rows lines up on a single 72 px rail.
pub fn caption_fixed(ui: &mut Ui, text: &str) {
    let (rect, _) =
        ui.allocate_exact_size(vec2(CAPTION_WIDTH, Size::Small.height()), Sense::hover());
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat::simple(typography::label_regular(), palette::TEXT_MUTED),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(CAPTION_WIDTH - 4.0);
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(
        pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
        galley,
        palette::TEXT_MUTED,
    );
}

/// How a parameter's value is shown and typed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Unit {
    /// `0..=1` shown as a percentage.
    Percent,
    /// Seconds, shown as ms below one second.
    Seconds,
    /// Hertz, shown as kHz from 1000.
    Hertz,
}

/// Width of every parameter value box, so rows line up.
pub const VALUE_WIDTH: f32 = 64.0;

pub fn format_unit(value: f64, unit: Unit) -> String {
    match unit {
        Unit::Percent => format!("{:.0} %", value * 100.0),
        Unit::Seconds if value < 0.01 => format!("{:.1} ms", value * 1000.0),
        Unit::Seconds if value < 1.0 => format!("{:.0} ms", value * 1000.0),
        Unit::Seconds => format!("{value:.2} s"),
        Unit::Hertz if value < 1000.0 => format!("{value:.0} Hz"),
        Unit::Hertz => format!("{:.1} kHz", value / 1000.0),
    }
}

/// Reads a typed value: "65" or "65 %"; "8 ms", "1.2 s", or a bare number (ms above 5,
/// otherwise seconds); "800", "800 Hz", "8k", or "8 kHz".
pub fn parse_unit(text: &str, unit: Unit) -> Option<f64> {
    let text = text.trim().to_ascii_lowercase();
    let number = |t: &str| t.trim().parse::<f64>().ok();
    match unit {
        Unit::Percent => number(text.trim_end_matches('%')).map(|v| v / 100.0),
        Unit::Seconds => {
            if let Some(ms) = text.strip_suffix("ms") {
                number(ms).map(|v| v / 1000.0)
            } else if let Some(s) = text.strip_suffix('s') {
                number(s)
            } else {
                number(&text).map(|v| if v > 5.0 { v / 1000.0 } else { v })
            }
        }
        Unit::Hertz => {
            let text = text.trim_end_matches("hz").trim();
            match text.strip_suffix('k') {
                Some(khz) => number(khz).map(|v| v * 1000.0),
                None => number(text),
            }
        }
    }
}

/// A parameter row: caption, slider, optional double-click reset, and a fixed-width value box.
pub fn param_with_reset(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    unit: Unit,
    logarithmic: bool,
    reset: Option<f32>,
) -> Response {
    ui.horizontal(|ui| {
        caption_fixed(ui, label);
        let gap = ui.spacing().item_spacing.x;
        ui.spacing_mut().slider_width = (ui.available_width() - VALUE_WIDTH - 2.0 * gap).max(48.0);
        let (lo, hi) = (*range.start(), *range.end());
        let slider_width = ui.spacing().slider_width;
        let mut s = Slider::new(value, range.clone())
            .logarithmic(logarithmic)
            .width(slider_width)
            .label(label);
        if let Some(default) = reset {
            s = s.reset(default);
        }
        let slider = ui.add(s);
        let field = value_box_sized(
            ui,
            vec2(VALUE_WIDTH, ui.spacing().interact_size.y),
            egui::DragValue::new(value)
                .range(range)
                .speed(f64::from(hi - lo) / 300.0)
                .custom_formatter(move |v, _| format_unit(v, unit))
                .custom_parser(move |t| parse_unit(t, unit)),
        );
        slider.union(field)
    })
    .inner
}

/// A captioned parameter row without an explicit reset point.
pub fn param(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    unit: Unit,
    logarithmic: bool,
) -> Response {
    param_with_reset(ui, label, value, range, unit, logarithmic, None)
}

/// One caption plus an arbitrary widget on the same row.
pub fn labeled(ui: &mut Ui, text: &str, add: impl FnOnce(&mut Ui) -> Response) -> Response {
    ui.horizontal(|ui| {
        caption_fixed(ui, text);
        ui.spacing_mut().slider_width = (ui.available_width() - 62.0).max(48.0);
        add(ui)
    })
    .inner
}

/// Pane title for the editor that owns note or clip shortcuts. The focused pane gets a single
/// 6 px focus dot left of its title (its workspace well also gets a focus perimeter).
pub fn editor_heading(ui: &mut Ui, text: &str, active: bool) -> Response {
    let (dot_rect, _) = ui.allocate_exact_size(vec2(6.0, 14.0), Sense::hover());
    let dot =
        ui.ctx()
            .animate_bool_with_time(ui.scope_id().with(("pane_focus_dot", text)), active, 0.12);
    if dot > 0.0 {
        ui.painter()
            .circle_filled(dot_rect.center(), 3.0, role::FOCUS.gamma_multiply(dot));
    } else {
        ui.painter()
            .circle_stroke(dot_rect.center(), 2.5, Stroke::new(1.0, palette::BORDER));
    }
    let text = heading(text).color(if active {
        palette::TEXT
    } else {
        palette::TEXT_MUTED
    });
    let response = ui
        .add(egui::Label::new(text).truncate().sense(Sense::click()))
        .on_hover_text(if active {
            "This editor has the keyboard (shortcuts apply here)"
        } else {
            "Click to send shortcuts to this editor"
        });
    if response.clicked() {
        response.surrender_focus();
    }
    response
}

/// Kept for call sites that mark their pane; the focus cue now lives on the workspace well
/// ([`workspace_well`]) and the title dot ([`editor_heading`]).
pub fn pane_focus_frame(_ui: &Ui, _top: f32, _active: bool) {}

/// Full-width ghost button with a dashed outline and a leading `+`, for "add another" slots.
pub fn dashed_button(ui: &mut Ui, text: &str) -> Response {
    let height = Size::Medium.height();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), text));
    let hovered = resp.hovered();
    let ink = if hovered {
        palette::TEXT
    } else {
        palette::TEXT_MUTED
    };
    let line = if hovered {
        palette::BORDER_STRONG
    } else {
        palette::BORDER
    };
    let painter = ui.painter();
    if hovered {
        painter.rect_filled(rect, CornerRadius::same(radius::SM), palette::BG2);
    }
    let r = rect.shrink(0.5);
    let corners = [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    for edge in corners.windows(2) {
        painter.extend(egui::Shape::dashed_line(
            &[edge[0], edge[1]],
            Stroke::new(1.0, line),
            4.0,
            3.0,
        ));
    }
    let galley = painter.layout_no_wrap(format!("+  {text}"), typography::label_regular(), ink);
    painter.galley(rect.center() - galley.size() / 2.0, galley, ink);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Rounded workspace well behind an editor pane (arrangement, editors, mixer).
pub fn workspace_well(painter: &egui::Painter, rect: Rect, fill: Color32) {
    painter.rect_filled(rect, CornerRadius::same(radius::SM), fill);
}

/// Focus perimeter drawn over a workspace well whose editor owns the keyboard.
pub fn workspace_focus(painter: &egui::Painter, rect: Rect, active: bool) {
    if active {
        painter.rect_stroke(
            rect,
            CornerRadius::same(radius::SM),
            Stroke::new(1.0, role::FOCUS.gamma_multiply(0.45)),
            StrokeKind::Inside,
        );
    }
}

/// Section heading in semibold (15 pt Title).
pub fn heading(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text)
        .family(semibold())
        .size(15.0)
        .color(palette::TEXT)
}

/// Small uppercase overline for card and readout sections (`SENDS`, `FILTER`, `TEMPO`).
pub fn micro_heading(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text.into().to_uppercase())
        .family(semibold())
        .size(10.5)
        .color(palette::TEXT_FAINT)
}

/// Recessed well visuals for a typed value (`DragValue`) so it reads as a readout rather
/// than a raised picker.
pub fn value_box(ui: &mut Ui, widget: impl Widget) -> Response {
    ui.scope(|ui| {
        recess_values(ui);
        ui.add(widget)
    })
    .inner
}

/// Gives every `DragValue` added to `ui` afterwards the recessed value-box look.
pub fn recess_values(ui: &mut Ui) {
    let w = &mut ui.visuals_mut().widgets;
    w.inactive.weak_bg_fill = palette::BG0;
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.corner_radius = CornerRadius::same(radius::XS);
    w.hovered.weak_bg_fill = palette::BG0;
    w.hovered.bg_stroke = Stroke::new(1.0, palette::BORDER);
    w.hovered.corner_radius = CornerRadius::same(radius::XS);
    w.active.weak_bg_fill = palette::BG0;
    w.active.bg_stroke = Stroke::new(1.0, role::ACCENT);
    w.active.corner_radius = CornerRadius::same(radius::XS);
}

/// [`value_box`] at a fixed size.
pub fn value_box_sized(ui: &mut Ui, size: Vec2, widget: impl Widget) -> Response {
    ui.scope(|ui| {
        recess_values(ui);
        ui.add_sized(size, widget)
    })
    .inner
}

/// A framed read-only value (e.g. the current octave).
pub fn readout(ui: &mut Ui, text: &str, min_width: f32) -> Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), typography::label_mono(), palette::TEXT);
    let (rect, response) = ui.allocate_exact_size(
        vec2(
            (galley.size().x + 16.0).max(min_width),
            Size::Small.height(),
        ),
        Sense::hover(),
    );
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(radius::XS), palette::BG0);
    painter.galley(rect.center() - galley.size() / 2.0, galley, palette::TEXT);
    response
}

/// Themed horizontal slider: recessed 4 px rail, lit fill, `10×14` pill thumb, optional
/// unity tick, double-click reset, keyboard nudging, and automation tinting. Use
/// [`Slider::bipolar`] for center-out values such as pan.
#[must_use = "add it with `ui.add(...)`"]
pub struct Slider<'a> {
    value: &'a mut f32,
    range: std::ops::RangeInclusive<f32>,
    width: Option<f32>,
    label: String,
    reset: Option<f32>,
    tick: Option<f32>,
    tint: Option<Color32>,
    live_value: Option<f32>,
    fill: Color32,
    bipolar: bool,
    logarithmic: bool,
    height: f32,
    vertical: bool,
    step: Option<f32>,
}

impl<'a> Slider<'a> {
    pub fn new(value: &'a mut f32, range: std::ops::RangeInclusive<f32>) -> Self {
        Self {
            value,
            range,
            width: None,
            label: String::new(),
            reset: None,
            tick: None,
            tint: None,
            live_value: None,
            fill: role::ACCENT,
            bipolar: false,
            logarithmic: false,
            height: Size::Small.height(),
            vertical: false,
            step: None,
        }
    }

    /// Center-out fill with a detent notch at 0 (or the range's midpoint when 0 is outside it).
    pub fn bipolar(value: &'a mut f32, range: std::ops::RangeInclusive<f32>) -> Self {
        let mut slider = Self::new(value, range);
        slider.bipolar = true;
        slider
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// Accessible name (screen readers, UI tests).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Value restored on double-click.
    pub fn reset(mut self, value: f32) -> Self {
        self.reset = Some(value);
        self
    }

    /// Small reference tick across the rail at `value` (e.g. 0 dB).
    pub fn tick(mut self, value: f32) -> Self {
        self.tick = Some(value);
        self
    }

    /// Tints the fill and thumb ring while an automation lane drives this value.
    pub fn automation(mut self, color: Option<Color32>) -> Self {
        self.tint = color;
        self
    }

    /// Shows a live audible automation marker along the rail while automated.
    pub fn live_value(mut self, value: Option<f32>) -> Self {
        self.live_value = value;
        self
    }

    pub fn fill(mut self, color: Color32) -> Self {
        self.fill = color;
        self
    }

    pub fn logarithmic(mut self, logarithmic: bool) -> Self {
        self.logarithmic = logarithmic;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// Vertical orientation (mixer faders): `width` is the throw length and
    /// `height` is the cross-axis thickness.
    pub fn vertical(mut self) -> Self {
        self.vertical = true;
        self
    }

    /// Snaps the value to multiples of `step` from the range start (stepped plug-in params).
    pub fn step_by(mut self, step: f32) -> Self {
        self.step = Some(step);
        self
    }

    fn center(&self) -> f32 {
        let (lo, hi) = (*self.range.start(), *self.range.end());
        if lo < 0.0 && hi > 0.0 {
            0.0
        } else {
            (lo + hi) * 0.5
        }
    }

    fn to_norm(&self, value: f32) -> f32 {
        let (lo, hi) = (*self.range.start(), *self.range.end());
        if hi <= lo {
            return 0.0;
        }
        if self.logarithmic && lo > 0.0 {
            ((value.max(lo) / lo).ln() / (hi / lo).ln()).clamp(0.0, 1.0)
        } else {
            ((value - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
    }

    fn denormalize(&self, t: f32) -> f32 {
        let (lo, hi) = (*self.range.start(), *self.range.end());
        let t = t.clamp(0.0, 1.0);
        if self.logarithmic && lo > 0.0 {
            lo * (hi / lo).powf(t)
        } else {
            lo + (hi - lo) * t
        }
    }
}

impl Widget for Slider<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        const THUMB: Vec2 = vec2(10.0, 14.0);
        let length = self
            .width
            .unwrap_or_else(|| ui.spacing().slider_width)
            .max(24.0);
        let alloc = if self.vertical {
            vec2(self.height, length)
        } else {
            vec2(length, self.height)
        };
        let (rect, mut response) = ui.allocate_exact_size(alloc, Sense::click_and_drag());
        let enabled = ui.is_enabled();
        let travel_x = rect.x_range().shrink(THUMB.x / 2.0);
        let travel_y = rect.y_range().shrink(THUMB.y / 2.0);
        let before = *self.value;

        if enabled {
            if response.double_clicked() {
                if let Some(reset) = self.reset {
                    *self.value = reset;
                }
            } else if (response.dragged() || response.is_pointer_button_down_on())
                && let Some(pos) = response.interact_pointer_pos()
            {
                let t = if self.vertical {
                    (travel_y.max - pos.y) / travel_y.span().max(1.0)
                } else {
                    (pos.x - travel_x.min) / travel_x.span().max(1.0)
                };
                *self.value = self.denormalize(t);
            }
            if response.has_focus() {
                // Editors drawn before this slider's panel consult
                // `slider_has_focus` so their arrow shortcuts don't steal keys.
                ui.ctx().data_mut(|data| {
                    data.insert_persisted(
                        egui::Id::NULL.with("theme_slider_focus"),
                        response.id.value(),
                    );
                });
                let steps: f32 = ui.input_mut(|i| {
                    let modifiers = i.modifiers;
                    if modifiers.command || modifiers.ctrl || modifiers.alt {
                        return 0.0;
                    }
                    let unit = if modifiers.shift { 0.2 } else { 1.0 };
                    let mut steps = 0.0;
                    for key in [egui::Key::ArrowRight, egui::Key::ArrowUp] {
                        if i.consume_key(modifiers, key) {
                            steps += unit;
                        }
                    }
                    for key in [egui::Key::ArrowLeft, egui::Key::ArrowDown] {
                        if i.consume_key(modifiers, key) {
                            steps -= unit;
                        }
                    }
                    steps
                });
                if steps != 0.0 {
                    if let Some(step) = self.step.filter(|s| *s > 0.0) {
                        *self.value += stepped_nudge(steps, step, self.range.clone());
                    } else {
                        *self.value = self.denormalize(self.to_norm(*self.value) + steps * 0.01);
                    }
                }
            }
            let (lo, hi) = (*self.range.start(), *self.range.end());
            if let Some(step) = self.step.filter(|s| *s > 0.0) {
                *self.value = lo + ((*self.value - lo) / step).round() * step;
            }
            *self.value = self.value.clamp(lo.min(hi), hi.max(lo));
        }
        if *self.value != before {
            response.mark_changed();
        }
        let value = *self.value;
        let label = self.label.clone();
        response.widget_info(|| egui::WidgetInfo::slider(enabled, f64::from(value), &label));

        if ui.is_rect_visible(rect) {
            let hover = ui.ctx().animate_bool_with_time(
                response.id.with("hover"),
                enabled && (response.hovered() || response.dragged()),
                0.09,
            );
            let focus = ui.ctx().animate_bool_with_time(
                response.id.with("focus"),
                enabled && response.has_focus(),
                0.10,
            );
            let painter = ui.painter();
            let center = rect.center();
            let thumb_size = if self.vertical {
                vec2(THUMB.y, THUMB.x)
            } else {
                THUMB
            };
            let rail = if self.vertical {
                Rect::from_x_y_ranges(
                    (center.x - 2.0)..=(center.x + 2.0),
                    rect.y_range().shrink(1.0),
                )
            } else {
                Rect::from_x_y_ranges(
                    rect.x_range().shrink(1.0),
                    (center.y - 2.0)..=(center.y + 2.0),
                )
            };
            painter.rect(
                rail,
                CornerRadius::same(2),
                palette::BG0,
                if hover > 0.0 {
                    Stroke::new(1.0, palette::BORDER.gamma_multiply(hover))
                } else {
                    Stroke::NONE
                },
                StrokeKind::Outside,
            );
            // Position along the throw (0 = min, 1 = max), then map to a point.
            let point_of = |v: f32| {
                let t = self.to_norm(v);
                if self.vertical {
                    pos2(center.x, egui::lerp(travel_y.flipped(), t))
                } else {
                    pos2(egui::lerp(travel_x, t), center.y)
                }
            };
            let thumb_pos = point_of(value);
            let fill_color = {
                let base = self.tint.unwrap_or(self.fill);
                if enabled {
                    base
                } else {
                    mix(base, palette::BG1, 0.6)
                }
            };
            let fill_rect = if self.bipolar {
                let c = point_of(self.center());
                if self.vertical {
                    Rect::from_min_max(
                        pos2(rail.left(), c.y.min(thumb_pos.y)),
                        pos2(rail.right(), c.y.max(thumb_pos.y)),
                    )
                } else {
                    Rect::from_min_max(
                        pos2(c.x.min(thumb_pos.x), rail.top()),
                        pos2(c.x.max(thumb_pos.x), rail.bottom()),
                    )
                }
            } else if self.vertical {
                Rect::from_min_max(
                    pos2(rail.left(), thumb_pos.y),
                    pos2(rail.right(), rail.bottom()),
                )
            } else {
                Rect::from_min_max(
                    pos2(rail.left(), rail.top()),
                    pos2(thumb_pos.x, rail.bottom()),
                )
            };
            if fill_rect.width() > 0.5 && fill_rect.height() > 0.5 {
                painter.rect_filled(
                    fill_rect,
                    CornerRadius::same(2),
                    fill_color.gamma_multiply(0.85),
                );
            }
            if self.bipolar {
                let c = point_of(self.center());
                if self.vertical {
                    painter.line_segment(
                        [pos2(c.x - 5.0, c.y), pos2(c.x + 5.0, c.y)],
                        Stroke::new(1.0, palette::BORDER_STRONG),
                    );
                } else {
                    painter.line_segment(
                        [pos2(c.x, center.y - 5.0), pos2(c.x, center.y + 5.0)],
                        Stroke::new(1.0, palette::BORDER_STRONG),
                    );
                }
            }
            if let Some(tick) = self.tick {
                let p = point_of(tick);
                if self.vertical {
                    for (a, b) in [
                        (rect.left() + 1.0, rail.left() - 2.0),
                        (rail.right() + 2.0, rect.right() - 1.0),
                    ] {
                        painter.line_segment(
                            [pos2(a, p.y), pos2(b, p.y)],
                            Stroke::new(1.0, palette::TEXT_FAINT),
                        );
                    }
                } else {
                    for (a, b) in [
                        (rect.top() + 1.0, rail.top() - 2.0),
                        (rail.bottom() + 2.0, rect.bottom() - 1.0),
                    ] {
                        painter.line_segment(
                            [pos2(p.x, a), pos2(p.x, b)],
                            Stroke::new(1.0, palette::TEXT_FAINT),
                        );
                    }
                }
            }
            let thumb = Rect::from_center_size(thumb_pos, thumb_size);
            let thumb_fill = if enabled {
                mix(palette::TEXT_MUTED, Color32::WHITE, hover)
            } else {
                palette::BG4
            };
            painter.rect(
                thumb,
                CornerRadius::same(5),
                thumb_fill,
                Stroke::new(
                    if self.tint.is_some() { 1.5 } else { 1.0 },
                    self.tint.unwrap_or(palette::BG0),
                ),
                StrokeKind::Inside,
            );
            painter.line_segment(
                [
                    pos2(thumb.left() + 2.5, thumb_pos.y),
                    pos2(thumb.right() - 2.5, thumb_pos.y),
                ],
                Stroke::new(1.0, palette::BG0.gamma_multiply(0.6)),
            );
            if focus > 0.0 {
                painter.rect_stroke(
                    thumb.expand(2.0),
                    CornerRadius::same(7),
                    Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }
            if let Some(live) = self.live_value {
                let color = self.tint.unwrap_or(self.fill);
                let live_pos = point_of(live);
                painter.line_segment(
                    [
                        pos2(live_pos.x, rect.top() + 1.0),
                        pos2(live_pos.x, rect.bottom() - 1.0),
                    ],
                    Stroke::new(2.0, color),
                );
                painter.circle_filled(live_pos, 4.5, color.gamma_multiply(0.32));
                painter.circle_filled(live_pos, 2.8, Color32::WHITE);
            }
        }
        if enabled && (response.hovered() || response.dragged()) {
            ui.ctx().set_cursor_icon(if self.vertical {
                egui::CursorIcon::ResizeVertical
            } else {
                egui::CursorIcon::ResizeHorizontal
            });
        }
        response
    }
}

/// Whether a themed slider currently owns keyboard focus. Editors drawn
/// before the panel containing the focused slider (the audio-clip panel and
/// floating plug-in windows paint after the editors) consult this so their
/// arrow-key shortcuts do not steal keys from the slider. The focused
/// widget's id is compared live, so a stale registration can never match a
/// widget that does not currently hold focus.
pub fn slider_has_focus(ctx: &egui::Context) -> bool {
    let Some(focused) = ctx.memory(|memory| memory.focused()) else {
        return false;
    };
    ctx.data_mut(|data| data.get_persisted::<u64>(egui::Id::NULL.with("theme_slider_focus")))
        .is_some_and(|slider| slider == focused.value())
}

/// Paints the play triangle morphing into pause bars (`t` 0 → 1).
pub fn paint_play_pause(painter: &egui::Painter, center: Pos2, size: f32, color: Color32, t: f32) {
    let p = |x: f32, y: f32| center + vec2(x, y) * size;
    let lerp = |a: (f32, f32), b: (f32, f32)| p(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    let left = vec![
        lerp((-0.4, -0.5), (-0.42, -0.5)),
        lerp((0.06, -0.24), (-0.1, -0.5)),
        lerp((0.06, 0.24), (-0.1, 0.5)),
        lerp((-0.4, 0.5), (-0.42, 0.5)),
    ];
    let right = vec![
        lerp((0.06, -0.24), (0.1, -0.5)),
        lerp((0.5, 0.0), (0.42, -0.5)),
        lerp((0.5, 0.0), (0.42, 0.5)),
        lerp((0.06, 0.24), (0.1, 0.5)),
    ];
    painter.add(egui::Shape::convex_polygon(left, color, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(right, color, Stroke::NONE));
}

/// Paints `icon` centered on `center`, `size` points across.
pub fn paint_icon(painter: &egui::Painter, icon: Icon, center: Pos2, size: f32, color: Color32) {
    let p = |x: f32, y: f32| center + vec2(x, y) * size;
    let thin = Stroke::new((size / 8.0).max(1.3), color);
    match icon {
        Icon::Play => paint_play_pause(painter, center, size, color, 0.0),
        Icon::Stop => {
            painter.rect_filled(
                Rect::from_center_size(center, Vec2::splat(size * 0.80)),
                2.0,
                color,
            );
        }
        Icon::Record => {
            painter.circle_filled(center, size * 0.42, color);
        }
        Icon::Loop => {
            let r = 0.16;
            let arc = |cx: f32, cy: f32, from: f32, to: f32| -> Vec<Pos2> {
                (0..=6)
                    .map(|i| {
                        let a = from + (to - from) * i as f32 / 6.0;
                        p(cx + r * a.cos(), cy + r * a.sin())
                    })
                    .collect()
            };
            use std::f32::consts::{FRAC_PI_2, PI};
            let mut top = vec![p(-0.46, 0.06)];
            top.extend(arc(-0.30, -0.12, PI, PI + FRAC_PI_2));
            top.push(p(0.22, -0.28));
            let mut bottom = vec![p(0.46, -0.06)];
            bottom.extend(arc(0.30, 0.12, 0.0, FRAC_PI_2));
            bottom.push(p(-0.22, 0.28));
            painter.add(egui::Shape::line(top, thin));
            painter.add(egui::Shape::line(bottom, thin));
            let head = 0.14;
            painter.add(egui::Shape::convex_polygon(
                vec![p(0.44, -0.28), p(0.22, -0.28 - head), p(0.22, -0.28 + head)],
                color,
                Stroke::NONE,
            ));
            painter.add(egui::Shape::convex_polygon(
                vec![p(-0.44, 0.28), p(-0.22, 0.28 + head), p(-0.22, 0.28 - head)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Metronome => {
            let body = [
                p(-0.36, 0.5),
                p(0.36, 0.5),
                p(0.14, -0.5),
                p(-0.14, -0.5),
                p(-0.36, 0.5),
            ];
            painter.add(egui::Shape::line(body.to_vec(), thin));
            painter.line_segment([p(0.0, 0.3), p(0.32, -0.42)], thin);
        }
        Icon::Plus => {
            painter.line_segment([p(-0.42, 0.0), p(0.42, 0.0)], thin);
            painter.line_segment([p(0.0, -0.42), p(0.0, 0.42)], thin);
        }
        Icon::Minus => {
            painter.line_segment([p(-0.42, 0.0), p(0.42, 0.0)], thin);
        }
        Icon::ChevronUp => {
            painter.add(egui::Shape::line(
                vec![p(-0.42, 0.2), p(0.0, -0.22), p(0.42, 0.2)],
                thin,
            ));
        }
        Icon::ChevronDown => {
            painter.add(egui::Shape::line(
                vec![p(-0.42, -0.2), p(0.0, 0.22), p(0.42, -0.2)],
                thin,
            ));
        }
        Icon::Close => {
            painter.line_segment([p(-0.36, -0.36), p(0.36, 0.36)], thin);
            painter.line_segment([p(-0.36, 0.36), p(0.36, -0.36)], thin);
        }
        Icon::Fit => {
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let corner = p(0.45 * sx, 0.45 * sy);
                painter.line_segment([corner, corner - vec2(0.3 * sx, 0.0) * size], thin);
                painter.line_segment([corner, corner - vec2(0.0, 0.3 * sy) * size], thin);
            }
        }
        Icon::Help => {
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                "?",
                FontId::new(size * 1.15, semibold()),
                color,
            );
        }
        Icon::Window => {
            let r = Rect::from_center_size(center, vec2(size * 0.95, size * 0.8));
            painter.rect_stroke(r, 1.5, thin, StrokeKind::Inside);
            painter.line_segment(
                [
                    pos2(r.left(), r.top() + size * 0.22),
                    pos2(r.right(), r.top() + size * 0.22),
                ],
                thin,
            );
        }
        Icon::Monitor => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    p(-0.46, -0.14),
                    p(-0.24, -0.14),
                    p(0.02, -0.4),
                    p(0.02, 0.4),
                    p(-0.24, 0.14),
                    p(-0.46, 0.14),
                ],
                color,
                Stroke::NONE,
            ));
            for radius in [0.2, 0.38] {
                let points = (0..=8)
                    .map(|i| {
                        let a = -0.9 + 1.8 * i as f32 / 8.0;
                        p(0.08 + radius * a.cos(), radius * a.sin())
                    })
                    .collect();
                painter.add(egui::Shape::line(points, thin));
            }
        }
        Icon::Automation => {
            let nodes = [p(-0.46, 0.3), p(-0.12, -0.3), p(0.14, 0.1), p(0.46, -0.22)];
            painter.add(egui::Shape::line(nodes.to_vec(), thin));
            for node in nodes {
                painter.circle_filled(node, size * 0.1, color);
            }
        }
        Icon::Alert => {
            painter.add(egui::Shape::convex_polygon(
                vec![p(0.0, -0.5), p(0.5, 0.42), p(-0.5, 0.42)],
                color,
                Stroke::NONE,
            ));
            let ink = palette::TEXT_ON_LIGHT;
            painter.line_segment([p(0.0, -0.18), p(0.0, 0.12)], Stroke::new(1.4, ink));
            painter.circle_filled(p(0.0, 0.27), 0.9, ink);
        }
        Icon::Search => {
            painter.circle_stroke(p(-0.10, -0.10), size * 0.30, thin);
            painter.line_segment([p(0.12, 0.12), p(0.42, 0.42)], thin);
        }
        Icon::Undo | Icon::Redo => {
            let dir = if icon == Icon::Undo { -1.0 } else { 1.0 };
            let pts = [
                p(-0.34 * dir, 0.32),
                p(0.12 * dir, 0.32),
                p(0.34 * dir, 0.18),
                p(0.34 * dir, -0.04),
                p(0.12 * dir, -0.18),
                p(-0.34 * dir, -0.18),
            ];
            painter.add(egui::Shape::line(pts.to_vec(), thin));
            painter.add(egui::Shape::line(
                vec![
                    p(-0.12 * dir, -0.38),
                    p(-0.36 * dir, -0.18),
                    p(-0.12 * dir, 0.02),
                ],
                thin,
            ));
        }
        Icon::Check => {
            painter.add(egui::Shape::line(
                vec![p(-0.38, 0.02), p(-0.10, 0.30), p(0.42, -0.28)],
                thin,
            ));
        }
        Icon::Music => {
            painter.circle_filled(p(-0.26, 0.30), size * 0.15, color);
            painter.circle_filled(p(0.26, 0.20), size * 0.15, color);
            painter.line_segment([p(-0.13, 0.28), p(-0.13, -0.34)], thin);
            painter.line_segment([p(0.39, 0.18), p(0.39, -0.42)], thin);
            painter.line_segment(
                [p(-0.13, -0.34), p(0.39, -0.42)],
                Stroke::new((size / 5.5).max(1.8), color),
            );
        }
        Icon::Mic => {
            let body = Rect::from_center_size(p(0.0, -0.14), vec2(size * 0.34, size * 0.50));
            painter.rect_stroke(body, size * 0.17, thin, StrokeKind::Inside);
            let cradle: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let a = std::f32::consts::PI * i as f32 / 8.0;
                    p(0.32 * a.cos(), -0.06 + 0.32 * a.sin())
                })
                .collect();
            painter.add(egui::Shape::line(cradle, thin));
            painter.line_segment([p(0.0, 0.26), p(0.0, 0.44)], thin);
            painter.line_segment([p(-0.20, 0.44), p(0.20, 0.44)], thin);
        }
        Icon::MoreVert => {
            let r = (size * 0.095).max(1.2);
            for y in [-0.32, 0.0, 0.32] {
                painter.circle_filled(p(0.0, y), r, color);
            }
        }
        Icon::Sliders => {
            // Left-sidebar panel: a filled sidebar strip, a divider, and control rows
            // in the remaining area.
            let r = Rect::from_center_size(center, vec2(size * 0.92, size * 0.76));
            painter.rect_stroke(r, 1.5, thin, StrokeKind::Inside);
            let split_x = r.left() + size * 0.28;
            let sidebar = Rect::from_min_max(
                pos2(r.left() + 1.0, r.top() + 1.0),
                pos2(split_x, r.bottom() - 1.0),
            );
            painter.rect_filled(sidebar, 1.0, color.gamma_multiply(0.85));
            painter.line_segment([pos2(split_x, r.top()), pos2(split_x, r.bottom())], thin);
            for (y, x) in [(-0.19, 0.20), (0.0, 0.06), (0.19, 0.14)] {
                painter.line_segment([p(-0.08, y), p(0.38, y)], thin);
                painter.circle_filled(p(x, y), (size * 0.09).max(1.2), color);
            }
        }
        Icon::Piano => {
            // Mini piano: white-key divisions full height, two black keys hanging
            // from the top edge between the white keys.
            let r = Rect::from_center_size(center, vec2(size * 0.92, size * 0.72));
            painter.rect_stroke(r, 1.5, thin, StrokeKind::Inside);
            for dx in [-0.23, 0.0, 0.23] {
                painter.line_segment([p(dx, -0.36), p(dx, 0.36)], thin);
            }
            for dx in [-0.115, 0.115] {
                let bk = Rect::from_min_max(p(dx - 0.07, -0.34), p(dx + 0.07, 0.02));
                painter.rect_filled(bk, 0.5, color);
            }
        }
    }
}

/// 0..=1 brightness of a once-per-second pulse (for "recording").
pub fn pulse(ctx: &egui::Context, hz: f64) -> f32 {
    ctx.request_repaint_after(std::time::Duration::from_millis(33));
    let t = ctx.input(|i| i.time) * hz;
    (0.5 + 0.5 * (t * std::f64::consts::TAU).cos()) as f32
}

/// Keyboard nudge for a stepped slider: the same share of the range as an
/// unstepped slider (1% per arrow press, 0.2% with Shift), rounded to whole
/// steps but never less than one step, so Shift is finer than a plain press
/// on large ranges, several presses in one frame all count, and a press can
/// never round back to no movement on small ranges.
fn stepped_nudge(steps: f32, step: f32, range: std::ops::RangeInclusive<f32>) -> f32 {
    let span = (range.end() - range.start()).abs();
    let whole = (steps * 0.01 * span / step).round();
    let whole = if whole == 0.0 { steps.signum() } else { whole };
    whole * step
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_colors_meet_wcag_aa_on_the_surfaces_they_sit_on() {
        use palette::*;
        for bg in [BG0, CANVAS, BG1, CARD, BG2, BG3] {
            assert!(
                contrast(TEXT_FAINT, bg) >= 4.5,
                "faint on {bg:?}: {}",
                contrast(TEXT_FAINT, bg)
            );
        }
        for bg in [BG0, CANVAS, BG1, CARD, BG2, BG3, BG4] {
            assert!(contrast(TEXT_MUTED, bg) >= 4.5, "muted on {bg:?}");
            assert!(contrast(TEXT, bg) >= 7.0, "text on {bg:?}");
        }
    }

    #[test]
    fn size_padding_grows_monotonically_with_size() {
        assert!(Size::Small.pad() < Size::Medium.pad());
        assert!(Size::Medium.pad() < Size::Large.pad());
    }

    #[test]
    fn parameter_units_format_and_parse() {
        assert_eq!(format_unit(0.65, Unit::Percent), "65 %");
        assert_eq!(format_unit(0.008, Unit::Seconds), "8.0 ms");
        assert_eq!(format_unit(0.16, Unit::Seconds), "160 ms");
        assert_eq!(format_unit(1.25, Unit::Seconds), "1.25 s");
        assert_eq!(format_unit(800.0, Unit::Hertz), "800 Hz");
        assert_eq!(format_unit(8000.0, Unit::Hertz), "8.0 kHz");
        assert_eq!(parse_unit("65 %", Unit::Percent), Some(0.65));
        assert_eq!(parse_unit("8 ms", Unit::Seconds), Some(0.008));
        assert_eq!(parse_unit("1.2 s", Unit::Seconds), Some(1.2));
        assert_eq!(parse_unit("250", Unit::Seconds), Some(0.25));
        assert_eq!(parse_unit("1.5", Unit::Seconds), Some(1.5));
        assert_eq!(parse_unit("8k", Unit::Hertz), Some(8000.0));
        assert_eq!(parse_unit("2.5 kHz", Unit::Hertz), Some(2500.0));
        assert_eq!(parse_unit("440 Hz", Unit::Hertz), Some(440.0));
        assert_eq!(parse_unit("loud", Unit::Percent), None);
        for (v, unit) in [
            (0.42, Unit::Percent),
            (0.3, Unit::Seconds),
            (12_000.0, Unit::Hertz),
        ] {
            let back = parse_unit(&format_unit(v, unit), unit).unwrap();
            assert!((back - v).abs() / v < 0.01, "{unit:?} {v} -> {back}");
        }
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_tokens_meet_contrast_targets() {
        use palette::*;
        assert!(contrast(TEXT, BG1) >= 12.0);
        assert!(
            contrast(TEXT_MUTED, BG1) >= 7.0,
            "{}",
            contrast(TEXT_MUTED, BG1)
        );
        assert!(
            contrast(TEXT_FAINT, BG1) >= 4.5,
            "{}",
            contrast(TEXT_FAINT, BG1)
        );
        assert!(contrast(TEXT, BG3) >= 9.0);
        assert!(
            contrast(role::ON_PRIMARY, role::ACCENT) >= 4.5,
            "{}",
            contrast(role::ON_PRIMARY, role::ACCENT)
        );
        assert!(
            contrast(role::ON_PRIMARY_CONTAINER, role::PRIMARY_CONTAINER) >= 7.0,
            "{}",
            contrast(role::ON_PRIMARY_CONTAINER, role::PRIMARY_CONTAINER)
        );
        assert!(
            contrast(role::ON_DANGER_CONTAINER, role::DANGER_CONTAINER) >= 7.0,
            "{}",
            contrast(role::ON_DANGER_CONTAINER, role::DANGER_CONTAINER)
        );
        assert!(contrast(role::READOUT, BG0) >= 9.0);
        assert!(contrast(role::PLAYHEAD, CANVAS) >= 7.0);
        for color in [
            role::RECORD,
            role::MUTE,
            role::SOLO,
            role::LOOP,
            role::MONITOR,
            role::METRONOME,
        ] {
            assert!(contrast(text_on(color), color) >= 4.5, "{color:?}");
        }
    }

    #[test]
    fn record_and_mute_are_distinct_hues() {
        let hue = |c: Color32| egui::ecolor::Hsva::from(c).h;
        let d = (hue(role::RECORD) - hue(role::MUTE)).abs();
        let d = d.min(1.0 - d);
        assert!(d > 0.1, "record and mute hues are only {d} apart");
    }

    #[test]
    fn active_loop_uses_dark_text_when_rendered() {
        let ctx = egui::Context::default();
        install(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.add(Button::new("Loop").toggled(true, role::LOOP, OnStyle::Solid));
        });
        output.textures_delta.clear();
        let meshes = ctx.tessellate(output.shapes, output.pixels_per_point);
        assert!(meshes.iter().any(|primitive| {
            let egui::epaint::Primitive::Mesh(mesh) = &primitive.primitive else {
                return false;
            };
            mesh.vertices
                .iter()
                .any(|v| v.color == palette::TEXT_ON_LIGHT)
        }));
    }

    #[test]
    fn disabled_primary_button_uses_readable_m3_disabled_tokens() {
        // The disabled Export pill in Export WAV: a quiet BG3 wash with muted-but-
        // readable ink, never the filled primary's dark ink blended toward the panel.
        let look = Button::primary("Export").look(false, 0.0, 0.0);
        assert_eq!(look.fill, palette::BG3);
        assert_eq!(look.text, palette::TEXT_FAINT);
        let ratio = contrast(look.text, look.fill);
        assert!(ratio >= 3.5, "disabled Export contrast: {ratio}");
        // Secondary, Ghost, and Danger follow the same disabled tokens.
        for button in [
            Button::new("Cancel"),
            Button::new("Undo").kind(Kind::Ghost),
            Button::danger("Delete"),
        ] {
            let look = button.look(false, 0.0, 0.0);
            assert_eq!(look.text, palette::TEXT_FAINT);
            assert!(
                contrast(look.text, look.fill) >= 3.5,
                "{}: {}",
                button.text,
                contrast(look.text, look.fill)
            );
        }
        // Enabled primary keeps its AA ink on the accent fill.
        let enabled = Button::primary("Export").look(true, 0.0, 0.0);
        assert!(contrast(enabled.text, enabled.fill) >= 4.5);
    }

    #[test]
    fn disabled_widgets_render_their_tokens_at_full_opacity() {
        // egui's blanket `disabled_alpha` dim is off (see `apply_style`); the themed
        // disabled tokens must reach the screen unmuted.
        let ctx = egui::Context::default();
        install(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.add_enabled(false, Button::primary("Export"));
        });
        output.textures_delta.clear();
        let meshes = ctx.tessellate(output.shapes, output.pixels_per_point);
        assert!(
            meshes.iter().any(|primitive| {
                let egui::epaint::Primitive::Mesh(mesh) = &primitive.primitive else {
                    return false;
                };
                mesh.vertices.iter().any(|v| v.color == palette::BG3)
            }),
            "the disabled Primary must paint its exact BG3 token"
        );
    }

    #[test]
    fn button_text_keeps_contrast_across_hover_and_press() {
        let check = |button: Button| {
            for hover in [0.0, 0.25, 0.5, 0.75, 1.0] {
                for press in [0.0, 1.0] {
                    let look = button.look(true, hover, press);
                    let ratio = contrast(look.text, look.fill);
                    assert!(
                        ratio >= 4.5,
                        "{} at hover={hover}, press={press}: {ratio}",
                        button.text
                    );
                }
            }
        };
        check(Button::primary("Primary"));
        check(Button::danger("Delete"));
        check(Button::new("Inspector").toggled(true, role::ACCENT, OnStyle::Tint));
        check(Button::new("Loop").toggled(true, role::LOOP, OnStyle::Tint));
        check(Button::new("Click").toggled(true, role::METRONOME, OnStyle::Tint));
        check(Button::new("Monitor").toggled(true, role::MONITOR, OnStyle::Tint));
        for color in [
            role::RECORD,
            role::MUTE,
            role::SOLO,
            role::LOOP,
            role::MONITOR,
            role::METRONOME,
            role::PLAY,
        ] {
            check(Button::new(format!("{color:?}")).toggled(true, color, OnStyle::Solid));
        }
    }

    #[test]
    fn switch_and_dropdown_render_cleanly() {
        let ctx = egui::Context::default();
        install(&ctx);
        let mut on = true;
        let mut choice = 0;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.add(Switch::new(&mut on).text("Monitor"));
            Dropdown::new("test_dd", "Option A").show(ui, |ui| {
                ui.selectable_value(&mut choice, 0, "Option A");
                ui.selectable_value(&mut choice, 1, "Option B");
            });
            segmented(
                ui,
                "test_seg",
                &mut choice,
                &[(0, "Arrange"), (1, "Mixer")],
                Size::Medium,
            );
        });
        output.textures_delta.clear();
    }

    #[test]
    fn stepped_slider_nudges_respect_shift_and_press_count() {
        // Small range: every press is at least one step, Shift included.
        assert_eq!(stepped_nudge(1.0, 1.0, 0.0..=8.0), 1.0);
        assert_eq!(stepped_nudge(0.2, 1.0, 0.0..=8.0), 1.0);
        assert_eq!(stepped_nudge(-0.2, 1.0, 0.0..=8.0), -1.0);
        // Large range: Shift is finer than a plain press.
        assert_eq!(stepped_nudge(1.0, 1.0, 0.0..=1000.0), 10.0);
        assert_eq!(stepped_nudge(0.2, 1.0, 0.0..=1000.0), 2.0);
        // Two presses in one frame move twice as far.
        assert_eq!(stepped_nudge(2.0, 1.0, 0.0..=1000.0), 20.0);
        assert_eq!(stepped_nudge(0.4, 1.0, 0.0..=8.0), 1.0);
    }
}
````

### FILE `crates/daw-ui/src/transport.rs` (1541 lines, 64.3 KB)

````rust
//! Transport bar UI: Play/Stop, BPM slider, loop toggle & range, click-to-seek strip,
//! and live bar/beat/tick playhead readout bound directly to `Project::transport`.

use crate::engine_commands::EngineCommands;
use crate::theme::{self, Button, Icon, OnStyle, Size, palette, role};
use daw_core::{
    Command, MAX_BPM, MIN_BPM, TelemetrySnapshot, TempoMap, TimeSignature, TransportState,
    tick_to_musical_position,
};
use eframe::egui;

/// Recording display & control options passed into [`TransportBar::ui`].
pub struct TransportRecordUi<'a> {
    pub recording: bool,
    pub count_in_beats_left: Option<u32>,
    pub count_in_bars: &'a mut u8,
    pub pre_roll_bars: &'a mut u8,
    pub punch_region: &'a mut daw_core::PunchRegion,
    pub loop_region: daw_core::LoopRegion,
    /// Record the audio input (true) or MIDI (false).
    pub record_audio: &'a mut bool,
    /// MIDI recording overdubs into an existing overlapping clip (true) or replaces (false).
    pub midi_overdub: &'a mut bool,
    /// Hear the audio input through the armed track.
    pub monitor_audio: &'a mut bool,
    pub metronome_enabled: &'a mut bool,
    pub metronome_gain: &'a mut f32,
    /// 0..=1 flash at each count-in beat (1 right on the beat).
    pub count_in_flash: f32,
    /// Name of the armed track recording lands on, when one is armed.
    pub armed_track_name: Option<String>,
    /// Display name of the active audio input ("System default" when unset).
    pub audio_input_name: Option<String>,
    /// Active input channel label, e.g. `Input 2 (Mono)`.
    pub audio_channel_label: Option<String>,
    /// Retrospective buffer holds played notes waiting to be captured.
    pub capture_ready: bool,
    /// MIDI Learn is on: Play/Stop/Record clicks arm a learn target
    /// instead of performing their transport action.
    pub midi_learn_mode: bool,
    /// Currently armed learn target (for the overlay's WAIT state).
    pub midi_learn_target: Option<daw_core::MidiLearnTarget>,
    /// Precomputed mapping badges for Play / Stop / Record, in that order.
    pub learn_badges: [Option<String>; 3],
}

/// Master output shown at the right end of the transport row, visible in every view.
pub struct TransportMasterUi<'a> {
    pub volume: &'a mut f32,
    pub peak_left: f32,
    pub peak_right: f32,
    /// Decaying peak-hold levels painted as ticks on the master meter.
    pub hold_left: f32,
    pub hold_right: f32,
    /// Latched when the output went over 0 dBFS; cleared by clicking the meter.
    pub clipped: &'a mut bool,
}

/// Center status-well toast between the readout capsule and Master.
#[allow(
    dead_code,
    reason = "kept for caller compatibility; the status pill supersedes the transport toast"
)]
pub struct TransportToastUi {
    /// Current status message, if any.
    pub message: Option<String>,
    /// Subtle context shown when idle (project / selection summary).
    pub idle_context: String,
    /// The message came from an undoable edit.
    pub allow_undo: bool,
    /// History currently has an undo step to offer.
    pub can_undo: bool,
}

/// Transport button clicked while MIDI Learn is active.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TransportLearnTarget {
    #[default]
    Play,
    Stop,
    Record,
}

/// Action and undo-tracking signals returned by [`TransportBar::ui`].
#[derive(Debug, Default, Clone, Copy)]
pub struct TransportOutput {
    pub learn_transport: Option<TransportLearnTarget>,
    pub gesture_active: bool,
    pub discrete_edited: bool,
    pub overview_tick: Option<u64>,
    pub stopped: bool,
    pub record_toggled: bool,
    /// Retrospective MIDI capture requested.
    pub capture_clicked: bool,
    pub open_audio_settings: bool,
    pub metronome_changed: bool,
    pub monitor_toggled: bool,
    /// Master fader value while dragging, for Touch/Latch automation writes.
    pub master_volume_written: Option<f32>,
    /// The undo toast's Undo pill was clicked.
    pub undo_clicked: bool,
}

/// Transient UI state for the DAW transport bar (canonical settings live in `TransportState`).
pub struct TransportBar {
    pub playhead_sample: u64,
    pub playhead_tick: u64,
    pub sample_rate: u32,
    pending_seek_generation: u64,
    requested_playing: Option<bool>,
    last_seek_tick: Option<u64>,
    /// Recent tap-tempo presses (`ui` time, seconds).
    taps: Vec<f64>,
    /// Show the position as minutes:seconds instead of bar:beat:tick.
    show_clock: bool,
    /// Marker positions to draw on the overview (set by the app each frame).
    pub marker_ticks: Vec<u64>,
    pub show_overview: bool,
    /// Hide the overview regardless of `show_overview` (e.g. in the Mixer view).
    pub suppress_overview: bool,
    /// Overview drag: ticks between the visible window's left edge and the pointer.
    overview_grab: Option<u64>,
}

impl Default for TransportBar {
    fn default() -> Self {
        Self {
            playhead_sample: 0,
            playhead_tick: 0,
            sample_rate: 48_000,
            pending_seek_generation: 0,
            requested_playing: None,
            last_seek_tick: None,
            taps: Vec::new(),
            show_clock: false,
            marker_ticks: Vec::new(),
            show_overview: false,
            suppress_overview: false,
            overview_grab: None,
        }
    }
}

/// Meters offered in the time-signature menu.
const TIME_SIGNATURES: [(u8, u8); 8] = [
    (2, 4),
    (3, 4),
    (4, 4),
    (5, 4),
    (6, 8),
    (7, 8),
    (9, 8),
    (12, 8),
];

/// Tempo from tap times: the average of the last (up to) four intervals, or `None`
/// until there are two taps.
pub(crate) fn tap_tempo(taps: &[f64]) -> Option<f64> {
    let recent = &taps[taps.len().saturating_sub(5)..];
    if recent.len() < 2 {
        return None;
    }
    let span = recent[recent.len() - 1] - recent[0];
    let interval = span / (recent.len() - 1) as f64;
    (interval > 0.0).then(|| (60.0 / interval).clamp(MIN_BPM, MAX_BPM))
}

/// Beat-pulse intensity: `1.0` on the beat, fading to `0` by 22% through it.
pub(crate) fn beat_pulse_intensity(playhead_tick: u64, ticks_per_beat: u64) -> f32 {
    let tpb = ticks_per_beat.max(1);
    let phase = (playhead_tick % tpb) as f32 / tpb as f32;
    if phase < 0.22 {
        1.0 - phase / 0.22
    } else {
        0.0
    }
}

/// One decay step of a meter peak-hold tick (never below the current level).
pub(crate) fn peak_hold_decay(hold: f32, level: f32, dt_secs: f32) -> f32 {
    (hold * (-dt_secs.max(0.0) / 1.2).exp()).max(level.max(0.0))
}

impl TransportBar {
    /// Updates engine-owned runtime playhead fields from atomic telemetry.
    ///
    /// Uses the engine's acknowledged playback state and ignores stale positions during seeks.
    pub fn sync_from_telemetry(
        &mut self,
        telemetry: &TelemetrySnapshot,
        transport: &mut TransportState,
    ) {
        self.sample_rate = telemetry.sample_rate.max(1);
        if telemetry.applied_seek_generation >= self.pending_seek_generation {
            self.playhead_sample = telemetry.playhead_sample;
            self.playhead_tick = telemetry.playhead_tick;
            transport.playhead_tick = telemetry.playhead_tick;
            transport.playing = telemetry.playing;
            self.requested_playing = None;
        }
    }

    /// Resets transient seek generation tracking when restarting the audio stream.
    pub fn reset_stream_state(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate.max(1);
        self.playhead_sample = 0;
        self.playhead_tick = 0;
        self.pending_seek_generation = 0;
        self.requested_playing = None;
        self.last_seek_tick = None;
    }

    /// Emits a generation-tagged `Command::SeekTick` and immediately updates UI playhead state.
    pub fn issue_seek_tick(
        &mut self,
        tick: u64,
        transport: &mut TransportState,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        self.playhead_tick = tick;
        transport.playhead_tick = tick;
        if let Some(tx) = cmd_tx {
            self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
            tx.send(Command::SeekTick {
                tick,
                generation: self.pending_seek_generation,
            });
        }
    }

    /// Whether playback is running or has been requested (the engine may not have caught up).
    pub fn playing_target(&self, transport: &TransportState) -> bool {
        self.requested_playing.unwrap_or(transport.playing)
    }

    /// Starts or pauses playback unless that is already the requested state.
    pub fn set_playing(
        &mut self,
        transport: &mut TransportState,
        playing: bool,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        if self.playing_target(transport) != playing {
            self.toggle_play(transport, cmd_tx);
        }
    }

    /// Toggles Play/Pause and dispatches the command to the audio engine.
    pub fn toggle_play(
        &mut self,
        transport: &mut TransportState,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        if let Some(tx) = cmd_tx {
            let playing = !self.playing_target(transport);
            self.requested_playing = Some(playing);
            self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
            tx.send(Command::SetPlayingAcknowledged {
                playing,
                generation: self.pending_seek_generation,
            });
        }
    }

    /// Stops playback and rewinds the playhead to loop start (or 0) with a monotonic generation.
    pub fn stop_and_rewind(
        &mut self,
        transport: &mut TransportState,
        cmd_tx: Option<&mut EngineCommands>,
    ) {
        let target_tick = if transport.loop_region.enabled {
            transport.loop_region.start_tick
        } else {
            0
        };
        self.playhead_tick = target_tick;
        transport.playhead_tick = target_tick;
        if let Some(tx) = cmd_tx {
            self.requested_playing = Some(false);
            self.pending_seek_generation = self.pending_seek_generation.saturating_add(1);
            tx.send(Command::StopAndRewind {
                generation: self.pending_seek_generation,
            });
        } else {
            transport.playing = false;
        }
    }

    /// Renders transport controls and live playhead readout bound directly to `transport`.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        transport: &mut TransportState,
        timing: &TempoMap,
        tracks: &[daw_core::Shared<daw_core::Track>],
        total_display_bars: u32,
        viewport: Option<(u64, u64)>,
        record: TransportRecordUi<'_>,
        master: TransportMasterUi<'_>,
        // Kept for caller compatibility; the unified status pill (status_bar.rs)
        // now owns every toast/message, so the transport bar no longer renders one.
        _toast: TransportToastUi,
        mut cmd_tx: Option<&mut EngineCommands>,
    ) -> TransportOutput {
        let mut out = TransportOutput::default();
        let sig = transport.time_signature;
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let max_bars = total_display_bars.max(4);
        let recording = record.recording || record.count_in_beats_left.is_some();

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let audio_ready = cmd_tx.is_some();

            // Play ↔ Pause: one fixed-size icon button whose glyph morphs.
            let playing_target = self.playing_target(transport);
            let morph = ui.ctx().animate_bool_with_time(
                egui::Id::NULL.with("transport_play_morph"),
                playing_target,
                0.14,
            );
            let play = Button::icon(Icon::Play)
                .large()
                .min_width(60.0)
                .morph(morph)
                .toggled(transport.playing, role::PLAY, OnStyle::Solid)
                .tooltip(if playing_target {
                    "Pause (Space)"
                } else {
                    "Play (Space)"
                });
            let play_resp = ui
                .add_enabled(
                    (audio_ready && !recording) || record.midi_learn_mode,
                    play,
                )
                .on_disabled_hover_text(if audio_ready {
                    "Stop recording first"
                } else {
                    "Choose an audio output in Audio & MIDI to enable playback"
                });
            if record.midi_learn_mode {
                crate::midi_learn::paint_learn_overlay(
                    ui,
                    play_resp.rect,
                    record.midi_learn_target
                        == Some(daw_core::MidiLearnTarget::TransportPlay),
                    record.learn_badges[0].as_deref(),
                );
            }
            if play_resp.clicked() {
                if record.midi_learn_mode {
                    out.learn_transport = Some(TransportLearnTarget::Play);
                } else {
                    self.toggle_play(transport, cmd_tx.as_deref_mut());
                }
            }

            let stop_resp = ui.add(
                Button::icon(Icon::Stop)
                    .large()
                    .min_width(60.0)
                    .tooltip("Stop and return to the start"),
            );
            if record.midi_learn_mode {
                crate::midi_learn::paint_learn_overlay(
                    ui,
                    stop_resp.rect,
                    record.midi_learn_target
                        == Some(daw_core::MidiLearnTarget::TransportStop),
                    record.learn_badges[1].as_deref(),
                );
            }
            if stop_resp.clicked() {
                if record.midi_learn_mode {
                    out.learn_transport = Some(TransportLearnTarget::Stop);
                } else {
                    out.stopped = true;
                }
            }

            // Record: red when armed for capture, pulsing while recording, flashing on
            // each count-in beat with the beats left shown beside the dot.
            let counting = record.count_in_beats_left;
            let rec_text = counting.map_or_else(String::new, |beats| beats.to_string());
            let active = recording;
            let glow = if record.recording {
                0.35 + 0.65 * theme::pulse(ui.ctx(), 1.0)
            } else if counting.is_some() {
                record.count_in_flash
            } else {
                0.0
            };
            let rec = Button::new(rec_text)
                .with_icon(Icon::Record)
                .large()
                // Wide enough for the dot plus a two-digit count-in, so it never resizes.
                .min_width(72.0)
                .toggled(active, role::RECORD, OnStyle::Solid)
                .glow(glow)
                .accessible_label(match counting {
                    Some(beats) => format!("Cancel count-in, {beats} beats left"),
                    None if record.recording => "Stop recording".to_owned(),
                    None => "Record MIDI".to_owned(),
                })
                .tooltip(if record.recording {
                    "Stop recording"
                } else if counting.is_some() {
                    "Counting in — click to cancel"
                } else {
                    "Record MIDI onto the armed track"
                });
            let options = ui
                .allocate_ui_with_layout(
                    egui::vec2(100.0, Size::Large.height()),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let rec_resp = ui
                            .add_enabled(audio_ready || record.midi_learn_mode, rec)
                            .on_disabled_hover_text("Choose an audio output before recording");
                        if record.midi_learn_mode {
                            crate::midi_learn::paint_learn_overlay(
                                ui,
                                rec_resp.rect,
                                record.midi_learn_target
                                    == Some(daw_core::MidiLearnTarget::TransportRecord),
                                record.learn_badges[2].as_deref(),
                            );
                        }
                        if rec_resp.clicked() {
                            if record.midi_learn_mode {
                                out.learn_transport = Some(TransportLearnTarget::Record);
                            } else {
                                out.record_toggled = true;
                            }
                        }
                        if !active && audio_ready {
                            // Idle record dot stays red so the button reads as "record".
                            theme::paint_icon(
                                ui.painter(),
                                Icon::Record,
                                rec_resp.rect.center(),
                                14.0,
                                role::RECORD,
                            );
                        }

                        // Hairline separating the record action from its options.
                        theme::divider_v(ui, 18.0);
                        ui.add(
                            Button::icon(Icon::ChevronDown)
                                .large()
                                .min_width(26.0)
                                .tooltip(
                                    "Recording options: source, count-in, and metronome level",
                                ),
                        )
                    },
                )
                .inner;
            if ui
                .add_enabled(
                    record.capture_ready && !recording,
                    Button::new("Capture")
                        .small()
                        .tooltip(
                            "Capture the phrase you just played (without recording) as a MIDI clip",
                        ),
                )
                .on_disabled_hover_text("Play some notes first, then capture them")
                .clicked()
            {
                out.capture_clicked = true;
            }
            egui::Popup::menu(&options)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_min_width(220.0);
                    ui.label(theme::heading("Record"));
                    let mut audio = *record.record_audio;
                    if theme::segmented(
                        ui,
                        "record_source",
                        &mut audio,
                        &[(false, "MIDI"), (true, "Audio In")],
                        Size::Small,
                    ) {
                        *record.record_audio = audio;
                    }
                    let armed = record
                        .armed_track_name
                        .as_deref()
                        .unwrap_or("the armed track");
                    if audio {
                        let input_name = record
                            .audio_input_name
                            .as_deref()
                            .unwrap_or("System default");
                        let channel_label = record
                            .audio_channel_label
                            .as_deref()
                            .unwrap_or("Stereo 1–2");
                        ui.weak(format!(
                            "Records the audio input ({input_name} · {channel_label}) onto {armed}."
                        ));
                        ui.horizontal(|ui| {
                            let (icon_rect, _) = ui
                                .allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                            theme::paint_icon(
                                ui.painter(),
                                Icon::Mic,
                                icon_rect.center(),
                                13.0,
                                palette::TEXT_MUTED,
                            );
                            if ui
                                .checkbox(record.monitor_audio, "Monitor input")
                                .on_hover_text(
                                    "Hear the input through the armed track's effects and fader. \
                                     Use headphones: speakers can feed back into a microphone.",
                                )
                                .clicked()
                            {
                                out.monitor_toggled = true;
                            }
                        });
                        if ui
                            .add(Button::new("Audio & MIDI Settings…").small())
                            .clicked()
                        {
                            out.open_audio_settings = true;
                            ui.close();
                        }
                    } else {
                        ui.weak(format!("Records MIDI notes onto {armed}."));
                        let mut overdub = *record.midi_overdub;
                        if theme::segmented(
                            ui,
                            "record_midi_mode",
                            &mut overdub,
                            &[(false, "Replace"), (true, "Overdub")],
                            Size::Small,
                        ) {
                            *record.midi_overdub = overdub;
                        }
                        ui.weak(
                            "Overdub merges the take into the clip under the playhead instead of making a new one.",
                        );
                    }
                    ui.add_space(6.0);
                    ui.label(theme::heading("Count-in"));
                    let mut bars = *record.count_in_bars;
                    if theme::segmented(
                        ui,
                        "count_in",
                        &mut bars,
                        &[(0, "Off"), (1, "1 bar"), (2, "2 bars")],
                        Size::Small,
                    ) {
                        *record.count_in_bars = bars;
                    }
                    ui.label(theme::heading("Pre-Roll"));
                    let mut pre_roll = *record.pre_roll_bars;
                    if theme::segmented(
                        ui,
                        "pre_roll",
                        &mut pre_roll,
                        &[(0, "Off"), (1, "1 bar"), (2, "2 bars")],
                        Size::Small,
                    ) {
                        *record.pre_roll_bars = pre_roll.min(4);
                    }
                    ui.add_space(6.0);
                    ui.label(theme::heading("Auto Punch"));
                    ui.checkbox(&mut record.punch_region.punch_in, "Punch In");
                    ui.checkbox(&mut record.punch_region.punch_out, "Punch Out");
                    if ui
                        .add(Button::new("Set Punch = Loop").small())
                        .clicked()
                    {
                        record.punch_region.start_tick = record.loop_region.start_tick;
                        record.punch_region.end_tick = record.loop_region.end_tick;
                        record.punch_region.punch_in = true;
                        record.punch_region.punch_out = true;
                    }
                    ui.add_space(6.0);
                    ui.label(theme::heading("Metronome level"));
                    let mut percent = *record.metronome_gain * 100.0;
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            theme::Slider::new(&mut percent, 0.0..=100.0)
                                .width(150.0)
                                .label("Metronome level"),
                        );
                        ui.label(format!("{percent:.0} %"));
                        if resp.changed() {
                            *record.metronome_gain = percent / 100.0;
                            out.metronome_changed = true;
                        }
                    });
                });

            if let Some(armed) = &record.armed_track_name {
                ui.label(
                    egui::RichText::new(format!("→ {armed}"))
                        .size(11.0)
                        .color(palette::TEXT_MUTED),
                )
                .on_hover_text("Recording goes to this track");
            }

            // Loop range values, edited in the readout capsule below; the toggle
            // itself sits here beside the metronome. From/To read and edit as
            // "bar" or "bar.beat" (To is the last beat included).
            let loop_on = transport.loop_region.enabled;
            let ticks_per_beat = sig.ticks_per_beat().max(1);
            let beats_per_bar = (ticks_per_bar / ticks_per_beat).max(1);
            let max_beats = (u64::from(max_bars) + 16) * beats_per_bar;
            let region = transport.loop_region;
            let mut start_beat = (region.start_tick / ticks_per_beat).min(max_beats - 1);
            let mut end_beat = region
                .end_tick
                .div_ceil(ticks_per_beat)
                .clamp(start_beat + 1, max_beats);

            let click_on = *record.metronome_enabled;
            let click_resp = ui.add(
                Button::icon(Icon::Metronome)
                    .large()
                    .min_width(40.0)
                    .toggled(click_on, role::METRONOME, OnStyle::Solid)
                    .tooltip("Metronome (the count-in always clicks)"),
            );
            if click_resp.clicked() {
                *record.metronome_enabled = !click_on;
                out.metronome_changed = true;
            }

            {
                let loop_resp = ui.add_enabled(
                    !recording,
                    Button::icon(Icon::Loop)
                        .large()
                        .min_width(40.0)
                        .toggled(loop_on, role::LOOP, OnStyle::Tint)
                        .icon_color(if loop_on {
                            role::LOOP
                        } else {
                            palette::TEXT_MUTED
                        })
                        .accessible_label("Loop")
                        .tooltip("Loop playback between the bars in the readout"),
                );
                if loop_resp.clicked() {
                    transport.loop_region.enabled = !loop_on;
                    if let Some(tx) = cmd_tx.as_deref_mut() {
                        tx.send(Command::SetLoopEnabled(transport.loop_region.enabled));
                    }
                    out.discrete_edited = true;
                }
            }

            if !audio_ready
                && ui
                    .add(Button::primary("Set Up Audio…").large())
                    .on_hover_text("Choose an audio output device to enable playback")
                    .clicked()
            {
                out.open_audio_settings = true;
            }

            ui.add_space(4.0);

            // One recessed readout capsule: POSITION / TEMPO / METER / LOOP share a
            // matte BG0 well, the same cell height, and 1 px hairline dividers.
            let readout = if self.show_clock {
                format_clock(self.playhead_tick, timing)
            } else {
                tick_to_musical_position(self.playhead_tick, sig).to_string()
            };
            let current = transport.time_signature;
            let mut chosen = None;
            let (start_resp, end_resp) = egui::Frame::new()
                .fill(palette::BG0)
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(20)))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(
                                egui::RichText::new("POSITION")
                                    .size(9.0)
                                    .color(palette::TEXT_FAINT),
                            );
                            ui.allocate_ui_with_layout(
                                egui::vec2(104.0, 20.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    let clicked = ui
                                        .add(
                                            egui::Label::new(
                                                egui::RichText::new(readout.clone())
                                                    .monospace()
                                                    .size(15.0)
                                                    .color(role::DISPLAY),
                                            )
                                            .sense(egui::Sense::click()),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text(if self.show_clock {
                                            "Minutes : seconds · click for bar : beat : tick"
                                        } else {
                                            "Bar : beat : tick · click for minutes : seconds"
                                        })
                                        .clicked();
                                    if clicked {
                                        self.show_clock = !self.show_clock;
                                    }
                                    // Beat-pulse dot: lit at each beat's start,
                                    // green playing / red recording / gray stopped.
                                    let pulse =
                                        beat_pulse_intensity(self.playhead_tick, ticks_per_beat);
                                    let (dot_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(12.0, 20.0),
                                        egui::Sense::hover(),
                                    );
                                    let dot_color = if record.recording {
                                        role::RECORD
                                    } else if playing_target {
                                        role::ONLINE
                                    } else {
                                        palette::TEXT_FAINT
                                    };
                                    let alpha = if playing_target || record.recording {
                                        (0.25 + 0.75 * pulse).clamp(0.0, 1.0)
                                    } else {
                                        0.35
                                    };
                                    ui.painter().circle_filled(
                                        dot_rect.center(),
                                        2.5 + 2.0 * pulse,
                                        dot_color.gamma_multiply(alpha),
                                    );
                                },
                            );
                        });
                        theme::divider_v(ui, 32.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(
                                egui::RichText::new("TEMPO")
                                    .size(9.0)
                                    .color(palette::TEXT_FAINT),
                            );
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                // Tempo is locked while a take is recording: the
                                // take's timing is measured against it.
                                if recording {
                                    ui.disable();
                                }
                                let bpm_resp = ui
                                    .add_sized(
                                        [64.0, 20.0],
                                        egui::DragValue::new(&mut transport.bpm)
                                            .range(MIN_BPM..=MAX_BPM)
                                            .speed(0.2)
                                            .fixed_decimals(1)
                                            .suffix(" BPM"),
                                    )
                                    .on_hover_text(
                                        "Drag or click to set the tempo at the start of the song",
                                    );
                                if bpm_resp.dragged() {
                                    out.gesture_active = true;
                                } else if bpm_resp.changed() {
                                    out.discrete_edited = true;
                                }
                                let now = ui.input(|i| i.time);
                                if ui
                                    .add(
                                        Button::new("Tap")
                                            .small()
                                            .kind(theme::Kind::Ghost)
                                            .tooltip("Tap in time (2+ taps) to set the tempo"),
                                    )
                                    .clicked()
                                {
                                    if self.taps.last().is_some_and(|&last| now - last > 2.0) {
                                        self.taps.clear();
                                    }
                                    self.taps.push(now);
                                    if self.taps.len() > 8 {
                                        self.taps.remove(0);
                                    }
                                    if let Some(bpm) = tap_tempo(&self.taps) {
                                        transport.bpm = (bpm * 10.0).round() / 10.0;
                                        out.discrete_edited = true;
                                    }
                                }
                            });
                        });
                        theme::divider_v(ui, 32.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(
                                egui::RichText::new("METER")
                                    .size(9.0)
                                    .color(palette::TEXT_FAINT),
                            );
                            theme::Dropdown::new(
                                "transport_time_signature",
                                format!("{}/{}", current.numerator, current.denominator),
                            )
                            .small()
                            .width(62.0)
                            .tooltip("Time signature")
                            .show(ui, |ui| {
                                for (numerator, denominator) in TIME_SIGNATURES {
                                    let signature = TimeSignature {
                                        numerator,
                                        denominator,
                                    };
                                    if ui
                                        .selectable_label(
                                            signature == current,
                                            format!("{numerator}/{denominator}"),
                                        )
                                        .clicked()
                                        && signature != current
                                    {
                                        chosen = Some(signature);
                                        ui.close();
                                    }
                                }
                            });
                        });
                        theme::divider_v(ui, 32.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(
                                egui::RichText::new("LOOP")
                                    .size(9.0)
                                    .color(palette::TEXT_FAINT),
                            );
                            ui.horizontal_centered(|ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                // Like the Loop toggle, the loop range is locked
                                // while recording (loop passes become takes).
                                if recording {
                                    ui.disable();
                                }
                                let start_resp = ui
                                    .add_sized(
                                        [38.0, 20.0],
                                        egui::DragValue::new(&mut start_beat)
                                            .range(0..=max_beats - 1)
                                            .speed(0.2)
                                            .custom_formatter(|v, _| {
                                                format_loop_start(v as u64, beats_per_bar)
                                            })
                                            .custom_parser(|text| {
                                                parse_loop_start(text, beats_per_bar)
                                            }),
                                    )
                                    .on_hover_text("Loop start: bar or bar.beat (2 or 2.3)");
                                ui.label(
                                    egui::RichText::new("–")
                                        .size(13.0)
                                        .color(palette::TEXT_MUTED),
                                );
                                let end_resp = ui
                                    .add_sized(
                                        [38.0, 20.0],
                                        egui::DragValue::new(&mut end_beat)
                                            .range(1..=max_beats)
                                            .speed(0.2)
                                            .custom_formatter(|v, _| {
                                                format_loop_end(v as u64, beats_per_bar)
                                            })
                                            .custom_parser(|text| {
                                                parse_loop_end(text, beats_per_bar)
                                            }),
                                    )
                                    .on_hover_text(
                                        "Loop end, inclusive: bar or bar.beat (4 = through bar 4)",
                                    );
                                (start_resp, end_resp)
                            })
                            .inner
                        })
                        .inner
                    })
                    .inner
                })
                .inner;
            if let Some(signature) = chosen {
                transport.time_signature = signature;
                if let Some(tx) = cmd_tx.as_deref_mut() {
                    tx.send(Command::SetTimeSignature(signature));
                }
                out.discrete_edited = true;
            }
            let loop_range_changed = start_resp.changed() || end_resp.changed();
            if start_resp.dragged()
                || start_resp.is_pointer_button_down_on()
                || end_resp.dragged()
                || end_resp.is_pointer_button_down_on()
            {
                out.gesture_active = true;
            } else if loop_range_changed {
                out.discrete_edited = true;
            }
            if loop_range_changed {
                // Only the edited end moves, so the other keeps any sub-beat position.
                let mut start_tick = if start_resp.changed() {
                    start_beat * ticks_per_beat
                } else {
                    region.start_tick
                };
                let mut end_tick = if end_resp.changed() {
                    end_beat * ticks_per_beat
                } else {
                    region.end_tick
                };
                if end_tick <= start_tick {
                    if start_resp.changed() {
                        end_tick = start_tick + ticks_per_beat;
                    } else {
                        start_tick = end_tick.saturating_sub(ticks_per_beat);
                    }
                }
                transport.loop_region.start_tick = start_tick;
                transport.loop_region.end_tick = end_tick;
                if let Some(tx) = cmd_tx.as_deref_mut() {
                    tx.send(Command::SetLoopRange {
                        start_tick,
                        end_tick,
                    });
                }
            }

            // Master output, pinned to the right of the row. When the window is too narrow
            // for it, it moves to its own line instead of painting over the loop controls.
            const MASTER_WIDTH: f32 = 285.0;
            // (`available_width` ignores the row's used space in a wrapping layout.)
            if ui.max_rect().right() - ui.cursor().left() < MASTER_WIDTH {
                ui.end_row();
            }
            egui::Frame::new()
                .fill(palette::BG0)
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(20)))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        draw_master_meter(
                            ui,
                            master.peak_left,
                            master.peak_right,
                            master.hold_left,
                            master.hold_right,
                            master.clipped,
                        );
                        ui.label(
                            egui::RichText::new(crate::mixer::format_db(*master.volume))
                                .monospace()
                                .size(12.0)
                                .color(role::DISPLAY),
                        );
                        ui.spacing_mut().slider_width = 74.0;
                        let mut position = crate::mixer::gain_to_fader(*master.volume);
                        let response = crate::mixer::volume_slider(ui, &mut position, false);
                        if response.double_clicked() || response.changed() {
                            *master.volume = if response.double_clicked() {
                                1.0
                            } else {
                                crate::mixer::fader_to_gain(position)
                            };
                            if let Some(tx) = cmd_tx.as_deref_mut() {
                                tx.send(Command::SetMasterVolume(*master.volume));
                            }
                        }
                        if response.dragged()
                            || (response.is_pointer_button_down_on()
                                && ui.input(|i| i.pointer.primary_down()))
                        {
                            out.gesture_active = true;
                            out.master_volume_written = Some(*master.volume);
                        } else if response.double_clicked() || response.changed() {
                            out.discrete_edited = true;
                        }
                        theme::caption(ui, "Master");
                    });
                });
        });

        // Interactive bar progress & click-to-seek strip.
        ui.add_space(4.0);
        if !self.show_overview || self.suppress_overview {
            return out;
        }
        out.overview_tick = self.draw_bar_progress(
            ui,
            transport,
            tracks,
            max_bars,
            viewport,
            if recording || out.stopped {
                None
            } else {
                cmd_tx
            },
        );
        out
    }

    fn draw_bar_progress(
        &mut self,
        ui: &mut egui::Ui,
        transport: &mut TransportState,
        tracks: &[daw_core::Shared<daw_core::Track>],
        total_display_bars: u32,
        viewport: Option<(u64, u64)>,
        cmd_tx: Option<&mut EngineCommands>,
    ) -> Option<u64> {
        let sig = transport.time_signature;
        let ticks_per_bar = sig.ticks_per_bar().max(1);
        let total_ticks = u64::from(total_display_bars.max(4)) * ticks_per_bar;
        let desired_size = egui::vec2(ui.available_width().max(120.0), 28.0);
        let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click_and_drag());
        let resp = resp
            .on_hover_text("Click to seek · drag the highlighted window to scroll the arrangement");
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Song overview"));
        let mut navigate_to = None;

        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        if (resp.clicked() || resp.dragged())
            && let Some(pointer_pos) = resp.interact_pointer_pos()
            && crate::editor_shortcuts_allowed(ui.ctx())
        {
            let frac = ((pointer_pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
            let seek_tick = (f64::from(frac) * (total_ticks as f64)).round() as u64;
            // Grab the visible window where it was pressed (or by its middle when the press
            // lands outside it) so dragging pans smoothly instead of jumping.
            if resp.drag_started() {
                self.overview_grab = Some(match viewport {
                    Some((start, end)) if (start..=end).contains(&seek_tick) => seek_tick - start,
                    Some((start, end)) => (end - start) / 2,
                    None => 0,
                });
            }
            let target = seek_tick.saturating_sub(self.overview_grab.unwrap_or(0));
            if resp.clicked() || resp.drag_started() || self.last_seek_tick != Some(target) {
                self.last_seek_tick = Some(target);
                navigate_to = resp.dragged().then_some(target);
                // A plain click seeks. Dragging the overview pans the arranger.
                if resp.clicked() {
                    self.issue_seek_tick(seek_tick, transport, cmd_tx);
                }
            }
        } else if !resp.dragged() {
            self.last_seek_tick = None;
            self.overview_grab = None;
        }

        let painter = ui.painter_at(rect);
        // A minimap, not a second ruler: quiet background, small labels, loop as a thin band.
        painter.rect_filled(rect, 3.0, crate::theme::palette::BG1);
        painter.rect_stroke(
            rect,
            3.0,
            egui::Stroke::new(1.0, crate::theme::palette::BORDER),
            egui::StrokeKind::Inside,
        );

        let total_f = total_ticks as f32;

        // Loop region highlight.
        if transport.loop_region.enabled && transport.loop_region.is_valid() {
            let start_frac = (transport.loop_region.start_tick.min(total_ticks) as f32) / total_f;
            let end_frac = (transport.loop_region.end_tick.min(total_ticks) as f32) / total_f;
            let loop_rect = egui::Rect::from_min_max(
                egui::pos2(rect.left() + rect.width() * start_frac, rect.top()),
                egui::pos2(rect.left() + rect.width() * end_frac, rect.bottom()),
            );
            painter.rect_filled(
                egui::Rect::from_min_max(
                    loop_rect.left_top(),
                    egui::pos2(loop_rect.right(), loop_rect.top() + 2.0),
                ),
                1.0,
                crate::theme::role::LOOP.gamma_multiply(0.8),
            );
        }

        // Beat & bar grid ticks across the full project extent.
        let beats_per_bar = u64::from(sig.numerator.max(1));
        let total_beats = u64::from(total_display_bars.max(4)) * beats_per_bar;
        let min_label_spacing = 56.0;
        let label_count = (rect.width() / min_label_spacing).max(1.0) as u64;
        let bar_step = u64::from(total_display_bars)
            .div_ceil(label_count)
            .max(1)
            .next_power_of_two();
        let beat_step = if rect.width() / total_beats as f32 >= 8.0 {
            1
        } else {
            beats_per_bar * bar_step
        };
        for beat in (0..=total_beats).step_by(beat_step as usize) {
            let x = rect.left() + rect.width() * (beat as f32 / total_beats as f32);
            let is_bar = beat.is_multiple_of(beats_per_bar);
            let color = if is_bar {
                crate::theme::palette::BORDER
            } else {
                crate::theme::palette::BG2
            };
            painter.line_segment(
                [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                egui::Stroke::new(if is_bar { 1.5 } else { 1.0 }, color),
            );
            if is_bar && beat < total_beats && (beat / beats_per_bar).is_multiple_of(bar_step) {
                let bar_num = beat / beats_per_bar + 1;
                painter.text(
                    egui::pos2(x + 4.0, rect.top() + 8.0),
                    egui::Align2::LEFT_CENTER,
                    bar_num.to_string(),
                    egui::FontId::proportional(10.0),
                    crate::theme::palette::TEXT_FAINT,
                );
            }
        }

        let lane_height = (rect.height() - 15.0) / tracks.len().max(1) as f32;
        for (index, track) in tracks.iter().enumerate() {
            let y = rect.top() + 13.0 + index as f32 * lane_height;
            let color = crate::track_accent_color(track);
            let intervals = track
                .clips
                .iter()
                .map(|clip| (clip.start_tick, clip.length_ticks))
                .chain(
                    track
                        .audio_clips
                        .iter()
                        .map(|clip| (clip.start_tick, clip.length_ticks)),
                );
            for (start, length) in intervals {
                let x = |tick: u64| {
                    rect.left() + rect.width() * (tick.min(total_ticks) as f32 / total_f)
                };
                let region = egui::Rect::from_min_max(
                    egui::pos2(x(start), y),
                    egui::pos2(
                        x(start.saturating_add(length)).max(x(start) + 1.0),
                        y + (lane_height - 1.0).clamp(1.0, 5.0),
                    ),
                );
                painter.rect_filled(region, 1.0, color);
            }
        }

        // Playhead needle: only wrap when loop is enabled; clamp past end otherwise.
        let (needle_tick, past_end) = if transport.loop_region.enabled {
            (self.playhead_tick.min(total_ticks), false)
        } else {
            (
                self.playhead_tick.min(total_ticks),
                self.playhead_tick > total_ticks,
            )
        };
        let playhead_x = rect.left() + rect.width() * ((needle_tick as f32) / total_f);
        if let Some((start, end)) = viewport {
            let x =
                |tick: u64| rect.left() + rect.width() * (tick.min(total_ticks) as f32 / total_f);
            let visible = egui::Rect::from_min_max(
                egui::pos2(x(start), rect.top()),
                egui::pos2(x(end).max(x(start) + 1.0).min(rect.right()), rect.bottom()),
            );
            if visible.is_positive() {
                painter.rect_filled(visible, 2.0, egui::Color32::from_white_alpha(10));
                painter.rect_stroke(
                    visible,
                    2.0,
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(136, 178, 205)),
                    egui::StrokeKind::Inside,
                );
            }
        }
        for &tick in &self.marker_ticks {
            let x = rect.left() + rect.width() * (tick.min(total_ticks) as f32 / total_f);
            painter.vline(
                x,
                rect.y_range(),
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgb(255, 150, 110).gamma_multiply(0.8),
                ),
            );
        }
        let needle_color = if past_end {
            egui::Color32::from_rgb(250, 194, 72)
        } else {
            egui::Color32::from_rgb(110, 232, 255)
        };
        painter.line_segment(
            [
                egui::pos2(playhead_x, rect.top()),
                egui::pos2(playhead_x, rect.bottom()),
            ],
            egui::Stroke::new(2.0, needle_color),
        );
        navigate_to
    }
}

/// Compact horizontal L/R output meter with a latched clip light (click to clear).
fn draw_master_meter(
    ui: &mut egui::Ui,
    peak_left: f32,
    peak_right: f32,
    hold_left: f32,
    hold_right: f32,
    clipped: &mut bool,
) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(96.0, 20.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Meter,
            true,
            "Master level meter (click to clear the clip light)",
        )
    });
    if response.clicked() {
        *clipped = false;
    }
    let response = response.on_hover_text(if *clipped {
        "Master output clipped (went over 0 dBFS). Click to clear."
    } else {
        "Master output level, -60 to 0 dBFS"
    });
    let painter = ui.painter_at(rect);
    painter.rect(
        rect,
        4.0,
        palette::BG0,
        egui::Stroke::new(1.0, palette::BORDER),
        egui::StrokeKind::Inside,
    );
    let led = egui::Rect::from_min_max(
        egui::pos2(rect.right() - 16.0, rect.top() + 4.0),
        egui::pos2(rect.right() - 4.0, rect.bottom() - 4.0),
    );
    painter.rect_filled(led, 2.0, if *clipped { role::DANGER } else { palette::BG3 });
    let bars = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 4.0, rect.top() + 4.0),
        egui::pos2(led.left() - 4.0, rect.bottom() - 4.0),
    );
    let row_h = (bars.height() - 2.0) / 2.0;
    for (index, (amp, hold)) in [(peak_left, hold_left), (peak_right, hold_right)]
        .into_iter()
        .enumerate()
    {
        let row = egui::Rect::from_min_size(
            egui::pos2(bars.left(), bars.top() + index as f32 * (row_h + 2.0)),
            egui::vec2(bars.width(), row_h),
        );
        crate::mixer::paint_zoned_level(&painter, row, amp, false);
        // 2 px peak-hold tick at the decaying hold level.
        let hold_db = if hold > 1e-5 {
            20.0 * hold.log10()
        } else {
            -60.0
        };
        let hold_norm = ((hold_db + 60.0) / 60.0).clamp(0.0, 1.0);
        if hold_norm > 0.01 {
            let x =
                (row.left() + row.width() * hold_norm).clamp(row.left() + 1.0, row.right() - 1.0);
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(x - 1.0, row.top()),
                    egui::pos2(x + 1.0, row.bottom()),
                ),
                0.0,
                if hold >= 0.97 {
                    role::DANGER
                } else {
                    egui::Color32::WHITE.gamma_multiply(0.85)
                },
            );
        }
    }
    if response.hovered() && *clipped {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// "2" for a bar line, "2.3" for beat 3 of bar 2 (`beat` is 0-based).
/// Playhead as `mm:ss.mmm` at the project tempo.
fn format_clock(tick: u64, tempo: &TempoMap) -> String {
    let millis = (tempo.tick_to_seconds(tick) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}.{:03}",
        millis / 60_000,
        millis / 1000 % 60,
        millis % 1000
    )
}

fn format_loop_start(beat: u64, beats_per_bar: u64) -> String {
    let (bar, beat_in_bar) = (beat / beats_per_bar + 1, beat % beats_per_bar + 1);
    if beat_in_bar == 1 {
        bar.to_string()
    } else {
        format!("{bar}.{beat_in_bar}")
    }
}

/// Inclusive end: "4" through the end of bar 4, "3.2" through beat 2 of bar 3.
/// `end_beat` is the exclusive end in 0-based beats.
fn format_loop_end(end_beat: u64, beats_per_bar: u64) -> String {
    if end_beat.is_multiple_of(beats_per_bar) {
        (end_beat / beats_per_bar).to_string()
    } else {
        let last = end_beat.saturating_sub(1);
        format!("{}.{}", last / beats_per_bar + 1, last % beats_per_bar + 1)
    }
}

/// Parses "bar" or "bar.beat" into `(bar, Some(beat))`, both 1-based and in range.
fn parse_bar_beat(text: &str, beats_per_bar: u64) -> Option<(u64, Option<u64>)> {
    let mut parts = text.trim().splitn(2, ['.', ':']);
    let bar: u64 = parts.next()?.trim().parse().ok()?;
    let beat = match parts.next() {
        Some(beat) if !beat.trim().is_empty() => Some(beat.trim().parse::<u64>().ok()?),
        _ => None,
    };
    (bar >= 1 && beat.is_none_or(|b| (1..=beats_per_bar).contains(&b))).then_some((bar, beat))
}

fn parse_loop_start(text: &str, beats_per_bar: u64) -> Option<f64> {
    let (bar, beat) = parse_bar_beat(text, beats_per_bar)?;
    Some(((bar - 1) * beats_per_bar + beat.unwrap_or(1) - 1) as f64)
}

fn parse_loop_end(text: &str, beats_per_bar: u64) -> Option<f64> {
    let (bar, beat) = parse_bar_beat(text, beats_per_bar)?;
    Some(match beat {
        None => bar * beats_per_bar,
        Some(beat) => (bar - 1) * beats_per_bar + beat,
    } as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_and_options_stay_put_during_count_in_at_minimum_width() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.enable_accesskit();
        let mut bar = TransportBar::default();
        let mut transport = TransportState::default();
        let (producer, _consumer) = rtrb::RingBuffer::new(8);
        let mut commands = EngineCommands::new(producer);
        let mut draw = |count_in_beats_left, recording| {
            let mut count_in_bars = 2;
            let mut metronome_enabled = false;
            let mut metronome_gain = 0.5;
            let mut master_volume = 1.0;
            let mut master_clipped = false;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 480.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    bar.ui(
                        ui,
                        &mut transport,
                        &TempoMap::constant(daw_core::DEFAULT_BPM),
                        &[],
                        8,
                        None,
                        TransportRecordUi {
                            recording,
                            count_in_beats_left,
                            count_in_bars: &mut count_in_bars,
                            pre_roll_bars: &mut 0,
                            punch_region: &mut daw_core::PunchRegion::default(),
                            loop_region: daw_core::LoopRegion::default(),
                            record_audio: &mut false,
                            midi_overdub: &mut false,
                            monitor_audio: &mut false,
                            metronome_enabled: &mut metronome_enabled,
                            metronome_gain: &mut metronome_gain,
                            count_in_flash: 1.0,
                            armed_track_name: None,
                            audio_input_name: None,
                            audio_channel_label: None,
                            capture_ready: false,
                            midi_learn_mode: false,
                            midi_learn_target: None,
                            learn_badges: [None, None, None],
                        },
                        TransportMasterUi {
                            volume: &mut master_volume,
                            peak_left: 0.0,
                            peak_right: 0.0,
                            hold_left: 0.0,
                            hold_right: 0.0,
                            clipped: &mut master_clipped,
                        },
                        TransportToastUi {
                            message: None,
                            idle_context: "test".to_owned(),
                            allow_undo: false,
                            can_undo: false,
                        },
                        Some(&mut commands),
                    );
                },
            );
            output.textures_delta.clear();
            let nodes = output.platform_output.accesskit_update.unwrap().nodes;
            let bounds = |prefix: &str| {
                nodes
                    .iter()
                    .find_map(|(_, node)| {
                        node.label().filter(|label| label.starts_with(prefix))?;
                        node.bounds()
                    })
                    .unwrap()
            };
            let record = if recording {
                "Stop recording"
            } else if count_in_beats_left.is_some() {
                "Cancel count-in"
            } else {
                "Record MIDI"
            };
            (bounds(record), bounds("Recording options"))
        };
        let idle = draw(None, false);
        assert_eq!(draw(Some(24), false), idle);
        assert_eq!(draw(Some(1), false), idle);
        assert_eq!(draw(None, true), idle);
    }

    #[test]
    fn beat_pulse_lights_first_22_percent_of_each_beat() {
        let tpb = 960;
        assert_eq!(beat_pulse_intensity(0, tpb), 1.0);
        let mid = beat_pulse_intensity(105, tpb); // ~11% through
        assert!((mid - 0.5).abs() < 0.05, "{mid}");
        assert_eq!(beat_pulse_intensity(300, tpb), 0.0);
        assert_eq!(beat_pulse_intensity(tpb, tpb), 1.0);
        assert_eq!(beat_pulse_intensity(tpb * 3 + 300, tpb), 0.0);
    }

    #[test]
    fn peak_hold_decays_toward_level_and_never_below_it() {
        let mut hold = peak_hold_decay(0.0, 0.8, 0.016);
        assert_eq!(hold, 0.8);
        hold = peak_hold_decay(hold, 0.0, 0.016);
        assert!(hold < 0.8 && hold > 0.7, "{hold}");
        hold = peak_hold_decay(hold, 0.0, 10.0);
        assert!(hold < 0.01, "{hold}");
        assert_eq!(peak_hold_decay(0.1, 0.5, 0.016), 0.5);
    }

    #[test]
    fn tap_tempo_averages_recent_intervals() {
        assert_eq!(tap_tempo(&[1.0]), None);
        assert_eq!(tap_tempo(&[1.0, 1.5]), Some(120.0));
        // Uses the last five taps (four intervals) only.
        let taps = [0.0, 3.0, 3.5, 4.0, 4.5, 5.0];
        assert_eq!(tap_tempo(&taps), Some(120.0));
        assert_eq!(tap_tempo(&[0.0, 10.0]), Some(MIN_BPM));
    }
}

#[cfg(test)]
mod loop_field_tests {
    use super::*;

    #[test]
    fn clock_readout_uses_the_tempo() {
        let ppq = u64::from(daw_core::PPQ);
        assert_eq!(format_clock(0, &TempoMap::constant(120.0)), "00:00.000");
        // At 120 BPM a beat lasts half a second.
        assert_eq!(
            format_clock(ppq / 4, &TempoMap::constant(120.0)),
            "00:00.125"
        );
        assert_eq!(
            format_clock(ppq * 130, &TempoMap::constant(120.0)),
            "01:05.000"
        );
        assert_eq!(
            format_clock(ppq * 3, &TempoMap::constant(90.0)),
            "00:02.000"
        );
    }

    #[test]
    fn loop_fields_round_trip_bars_and_beats() {
        assert_eq!(format_loop_start(0, 4), "1");
        assert_eq!(format_loop_start(6, 4), "2.3");
        assert_eq!(format_loop_end(16, 4), "4");
        assert_eq!(format_loop_end(10, 4), "3.2");
        for beat in 0..32 {
            assert_eq!(
                parse_loop_start(&format_loop_start(beat, 4), 4),
                Some(beat as f64)
            );
            let end = beat + 1;
            assert_eq!(
                parse_loop_end(&format_loop_end(end, 4), 4),
                Some(end as f64)
            );
        }
        assert_eq!(parse_loop_start("2:3", 4), Some(6.0));
        assert_eq!(parse_loop_start("0", 4), None);
        assert_eq!(parse_loop_end("3.5", 4), None);
    }
}
````

### FILE `crates/daw-ui/src/status_bar.rs` (549 lines, 24.3 KB)

````rust
//! Status messages, selection summary, and audio meters.

use daw_core::TelemetrySnapshot;
use eframe::egui;

use crate::{DawApp, EditorFocus, clipboard, theme};

#[derive(Default)]
pub(super) struct StatusBar {
    /// Latest info message and when it was set.
    info: Option<(String, f64)>,
    /// The info message was an undoable edit (the status pill shows Undo).
    info_undoable: bool,
    /// Unread errors, newest last. They stay until dismissed.
    errors: Vec<String>,
    /// Contextual hover hint for this frame (cleared at frame start, set by
    /// the timeline / piano roll / mixer under the cursor).
    pub hover_hint: Option<&'static str>,
    /// Audio-callback load with peak hold and slow decay.
    dsp_load: f32,
    /// Engine overrun count most recently read, and the count the user last cleared to.
    seen_overruns: u64,
    overrun_baseline: u64,
    /// Seconds left to flash the overload warning.
    overrun_flash: f32,
}

impl StatusBar {
    pub(super) fn expire_info(&mut self, ui_time: f64) {
        self.hover_hint = None;
        if self
            .info
            .as_ref()
            .is_some_and(|(_, set_time)| ui_time - set_time > 5.0)
        {
            self.info = None;
            self.info_undoable = false;
        }
    }

    pub(super) fn reset_engine_load(&mut self) {
        self.dsp_load = 0.0;
        self.seen_overruns = 0;
        self.overrun_baseline = 0;
        self.overrun_flash = 0.0;
    }

    pub(super) fn update_engine_load(&mut self, snap: &TelemetrySnapshot, dt_secs: f32) {
        self.dsp_load = (self.dsp_load * (-dt_secs / 0.8).exp()).max(snap.dsp_load);
        self.overrun_flash = (self.overrun_flash - dt_secs).max(0.0);
        if snap.overruns > self.seen_overruns {
            self.overrun_flash = 3.0;
        }
        self.seen_overruns = snap.overruns;
    }
}

impl DawApp {
    #[cfg(test)]
    pub(crate) fn status_messages_for_test(&self) -> Vec<String> {
        self.status_bar
            .errors
            .iter()
            .cloned()
            .chain(self.status_bar.info.as_ref().map(|(msg, _)| msg.clone()))
            .collect()
    }

    pub(super) fn set_status(&mut self, msg: impl Into<String>, is_error: bool, ui_time: f64) {
        const MAX_ERRORS: usize = 5;
        let msg = msg.into();
        if is_error {
            self.status_bar.errors.retain(|existing| *existing != msg);
            self.status_bar.errors.push(msg);
            let overflow = self.status_bar.errors.len().saturating_sub(MAX_ERRORS);
            self.status_bar.errors.drain(..overflow);
        } else {
            self.status_bar.info = Some((msg, ui_time));
            self.status_bar.info_undoable = false;
        }
    }

    /// Like [`Self::set_status`] for info messages, but the status pill
    /// offers an inline Undo button for this message.
    pub(super) fn set_undoable_status(&mut self, msg: impl Into<String>, ui_time: f64) {
        self.status_bar.info = Some((msg.into(), ui_time));
        self.status_bar.info_undoable = true;
    }

    /// Status-pill state: `(message, allow_undo)`. Errors win over info
    /// and never offer Undo.
    pub(super) fn toast_state(&self) -> (Option<String>, bool) {
        if let Some(error) = self.status_bar.errors.last() {
            return (Some(error.clone()), false);
        }
        match &self.status_bar.info {
            Some((msg, _)) => (Some(msg.clone()), self.status_bar.info_undoable),
            None => (None, false),
        }
    }

    /// Clears the current info message (used after its Undo pill fires).
    pub(super) fn clear_toast(&mut self) {
        self.status_bar.info = None;
        self.status_bar.info_undoable = false;
    }

    pub(super) fn draw_status_bar(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        // Status bar: messages on the left (errors stay until dismissed), audio on the right.
        egui::Panel::bottom("status_bar")
            .exact_size(24.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::palette::BG0)
                    .inner_margin(egui::Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| {
                use theme::{palette, role};
                ui.horizontal_centered(|ui| {
                    // Messages live in the status bar so they never cover the editor or mixer.
                    let message = self
                        .status_bar
                        .errors
                        .last()
                        .cloned()
                        .or_else(|| self.status_bar.info.as_ref().map(|entry| entry.0.clone()));
                    if let Some(message) = message {
                        let is_error = !self.status_bar.errors.is_empty();
                        egui::Frame::new()
                            .fill(if is_error {
                                role::DANGER_CONTAINER
                            } else {
                                palette::BG2
                            })
                            .stroke(if is_error {
                                egui::Stroke::new(1.0, role::DANGER.gamma_multiply(0.5))
                            } else {
                                egui::Stroke::NONE
                            })
                            .corner_radius(egui::CornerRadius::same(9))
                            .inner_margin(egui::Margin::symmetric(8, 1))
                            .show(ui, |ui| {
                                // Reserve room for the DSP/device readout on the
                                // right so a long message truncates instead of
                                // overlapping it. Set on the frame's child ui so
                                // it cannot shrink the outer row's layout area.
                                ui.set_max_width(
                                    (ui.available_width() - 380.0).clamp(160.0, 560.0),
                                );
                                ui.spacing_mut().button_padding = egui::vec2(6.0, 0.0);
                                theme::status_dot(
                                    ui,
                                    if is_error { role::DANGER } else { role::ACCENT },
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&message).size(11.5).color(
                                            if is_error {
                                                role::ON_DANGER_CONTAINER
                                            } else {
                                                palette::TEXT_MUTED
                                            },
                                        ),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&message);
                                // Unified pill (UX 1.4): multi-error count and
                                // the Undo affordance for undoable edits live
                                // here — the transport bar no longer duplicates
                                // the toast.
                                let error_count = self.status_bar.errors.len();
                                if error_count > 1 {
                                    theme::badge(ui, &format!("{error_count}"), role::DANGER);
                                }
                                if !is_error
                                    && self.status_bar.info_undoable
                                    && self.history.can_undo()
                                    && ui.add(theme::Button::new("Undo").small()).clicked()
                                {
                                    self.clear_toast();
                                    self.perform_undo(ui_time);
                                }
                                if message.starts_with("Exported ")
                                    && ui
                                        .add(theme::Button::new("Show in Folder").small())
                                        .clicked()
                                {
                                    self.show_export_folder(ui_time);
                                }
                                if message.contains("missing")
                                    && ui.add(theme::Button::new("Locate…").small()).clicked()
                                {
                                    self.files.show_missing_media = true;
                                }
                                // Route to Audio & MIDI Settings when there is
                                // no output, or when the input failed to open
                                // (the error text alone is a dead end).
                                if (self.audio_host.is_none()
                                    || message.starts_with("Can't open the audio input"))
                                    && ui.add(theme::Button::new("Set Up Audio").small()).clicked()
                                {
                                    self.show_audio_settings = true;
                                }
                                if ui
                                    .add(
                                        theme::Button::icon(theme::Icon::Close)
                                            .small()
                                            .kind(theme::Kind::Ghost)
                                            .accessible_label("Dismiss message")
                                            .tooltip("Dismiss message"),
                                    )
                                    .clicked()
                                    && self.status_bar.errors.pop().is_none()
                                {
                                    self.status_bar.info = None;
                                }
                            });
                    } else if let Some(hint) = self.status_bar.hover_hint {
                        ui.label(
                            egui::RichText::new(hint)
                                .size(11.0)
                                .color(palette::TEXT_FAINT),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let detail = self.audio_host.as_ref().map_or_else(
                            || "No audio output".to_owned(),
                            |host| {
                                format!(
                                    "{} · {:.1} kHz · {}",
                                    host.device_name,
                                    f64::from(host.sample_rate) / 1000.0,
                                    host.host_id.name()
                                )
                            },
                        );
                        // Fixed budget: in a right-to-left layout an unsized
                        // truncating label claims the whole row width and pushes
                        // the DSP meter left over the message pill.
                        ui.add_sized(
                            [240.0, ui.spacing().interact_size.y],
                            egui::Label::new(
                                egui::RichText::new(&detail)
                                    .size(11.0)
                                    .color(palette::TEXT_FAINT),
                            )
                            .truncate(),
                        )
                        .on_hover_text(detail);
                        theme::status_dot(
                            ui,
                            if self.audio_host.is_some() {
                                role::ONLINE
                            } else {
                                role::DANGER
                            },
                        );
                        if self.media_loader.is_loading() {
                            ui.spinner().on_hover_text("Loading audio");
                        }
                        if self.files.export.is_running() {
                            let total = self
                                .files
                                .export
                                .progress_total
                                .load(std::sync::atomic::Ordering::Relaxed);
                            if total > 0 {
                                ui.add_space(10.0);
                                let done = self
                                    .files
                                    .export
                                    .progress_done
                                    .load(std::sync::atomic::Ordering::Relaxed);
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Export {:.0}%",
                                        done as f64 * 100.0 / total as f64
                                    ))
                                    .size(11.0)
                                    .color(palette::TEXT_MUTED),
                                )
                                .on_hover_text("Export in progress");
                            }
                        }
                        if self.audio_host.is_some() {
                            ui.add_space(10.0);
                            let overloads = self
                                .status_bar
                                .seen_overruns
                                .saturating_sub(self.status_bar.overrun_baseline);
                            let dsp_resp = dsp_meter(
                                ui,
                                self.status_bar.dsp_load,
                                overloads,
                                self.status_bar.overrun_flash > 0.0,
                            );
                            // Click-to-open engine diagnostics (Feature 5):
                            // latency/PDC + cache RAM, replacing the old
                            // click-to-reset-overruns behavior (now a button
                            // inside the popover).
                            egui::Popup::menu(&dsp_resp)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_min_width(270.0);
                                    ui.label(theme::heading("Audio Engine & Latency"));
                                    ui.add_space(4.0);
                                    if let Some(host) = &self.audio_host {
                                        let snap = self.latest_telemetry.as_ref();
                                        let block = snap.map_or(0, |s| s.block_frames);
                                        let block_ms = f64::from(block) * 1000.0
                                            / f64::from(host.sample_rate.max(1));
                                        let pdc = snap.map_or(0, |s| s.output_latency_frames);
                                        let pdc_ms = f64::from(pdc) * 1000.0
                                            / f64::from(host.sample_rate.max(1));
                                        let capped = snap.is_some_and(|s| s.latency_capped);

                                        ui.monospace(format!(
                                            "Backend   {}\nRate      {} Hz ({} ch)\nBuffer    {} smp ({:.1} ms)\nPDC       {} smp ({:.1} ms){}\nDSP Peak  {:.0}% ({} overruns)",
                                            host.host_id.name(),
                                            host.sample_rate,
                                            host.channels,
                                            block,
                                            block_ms,
                                            pdc,
                                            pdc_ms,
                                            if capped { " [CAPPED]" } else { "" },
                                            self.status_bar.dsp_load * 100.0,
                                            overloads,
                                        ));
                                    }
                                    ui.separator();
                                    let used_mb =
                                        self.audio_cache.resident_bytes() as f64
                                            / (1024.0 * 1024.0);
                                    let max_mb =
                                        self.audio_cache.max_bytes() as f64 / (1024.0 * 1024.0);
                                    ui.monospace(format!(
                                        "Audio Cache  {used_mb:.1} / {max_mb:.0} MiB\nPlug-ins     {} mounted",
                                        self.clap.mounted.len()
                                    ));
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(theme::Button::new("Reset Overruns").small())
                                            .clicked()
                                        {
                                            self.status_bar.overrun_baseline =
                                                self.status_bar.seen_overruns;
                                        }
                                        if ui
                                            .add(theme::Button::new("Audio Settings…").small())
                                            .clicked()
                                        {
                                            self.show_audio_settings = true;
                                            ui.close();
                                        }
                                    });
                                });
                        }
                        if self.recording.live_input.is_some() {
                            ui.add_space(10.0);
                            input_meter(ui, self.recording.input_level);
                        }
                        if let Some(summary) = self.selection_summary() {
                            ui.add_space(14.0);
                            ui.label(
                                egui::RichText::new(summary)
                                    .size(11.5)
                                    .color(palette::TEXT_MUTED),
                            );
                        }
                    });
                });
            });
    }

    /// Status-bar summary of what is selected in the focused editor.
    fn selection_summary(&self) -> Option<String> {
        let notes = match self.editor_focus {
            EditorFocus::PianoRoll => self.piano_roll.selection_summary(&self.project),
            EditorFocus::Mixer => return None,
            EditorFocus::Timeline => None,
        };
        notes.or_else(|| {
            let selection = &self.timeline.selection;
            let (start, end) = clipboard::group_span(&self.project, selection)?;
            let bar = self.project.transport.time_signature.ticks_per_bar().max(1) as f64;
            let bars = (end - start) as f64 / bar;
            let count = selection.len();
            let noun = if count == 1 { "clip" } else { "clips" };
            let length = if (bars - bars.round()).abs() < 0.01 {
                let whole = bars.round() as u64;
                format!("{whole} {}", if whole == 1 { "bar" } else { "bars" })
            } else {
                format!("{bars:.2} bars")
            };
            Some(format!("{count} {noun} · {length}"))
        })
    }
}

/// Status-bar audio input level while recording audio or testing the input.
fn input_meter(ui: &mut egui::Ui, peak: f32) {
    use theme::{palette, role};
    let (rect, response) = ui.allocate_exact_size(egui::vec2(84.0, 16.0), egui::Sense::hover());
    let db = 20.0 * peak.max(1e-6).log10();
    response.on_hover_text(format!("Audio input peak {db:.1} dBFS"));
    let painter = ui.painter();
    let y = rect.center().y;
    painter.text(
        egui::pos2(rect.left(), y),
        egui::Align2::LEFT_CENTER,
        "IN",
        egui::FontId::proportional(10.5),
        palette::TEXT_FAINT,
    );
    let bar = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 18.0, y - 3.0),
        egui::vec2(62.0, 6.0),
    );
    painter.rect_filled(bar, 2.0, palette::BG3);
    // −60..0 dBFS across the bar.
    let fill = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let color = if peak >= 0.99 {
        role::DANGER
    } else if db > -6.0 {
        role::SOLO
    } else {
        role::ONLINE
    };
    painter.rect_filled(
        egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * fill, bar.height())),
        2.0,
        color,
    );
}

/// Status-bar audio engine load: a small bar with the percentage, plus an overload count.
/// Clicking clears the count.
fn dsp_meter(ui: &mut egui::Ui, load: f32, overloads: u64, flash: bool) -> egui::Response {
    use theme::{palette, role};
    let width = if overloads > 0 { 116.0 } else { 84.0 };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            format!(
                "Audio engine load {:.0} percent, {overloads} overloads",
                load * 100.0
            ),
        )
    });
    let painter = ui.painter();
    let y = rect.center().y;
    painter.text(
        egui::pos2(rect.left(), y),
        egui::Align2::LEFT_CENTER,
        "DSP",
        egui::FontId::proportional(10.5),
        palette::TEXT_FAINT,
    );
    let bar = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 26.0, y - 3.0),
        egui::vec2(28.0, 6.0),
    );
    painter.rect_filled(bar, 2.0, palette::BG3);
    let color = if load >= 0.9 {
        role::DANGER
    } else if load >= 0.7 {
        role::SOLO
    } else {
        role::ONLINE
    };
    painter.rect_filled(
        egui::Rect::from_min_size(
            bar.min,
            egui::vec2(bar.width() * load.clamp(0.0, 1.0), bar.height()),
        ),
        2.0,
        color,
    );
    painter.text(
        egui::pos2(bar.right() + 5.0, y),
        egui::Align2::LEFT_CENTER,
        format!("{:.0}%", (load * 100.0).min(999.0)),
        egui::FontId::monospace(10.5),
        palette::TEXT_MUTED,
    );
    if overloads > 0 {
        let warn = if flash { role::DANGER } else { role::SOLO };
        let at = egui::pos2(rect.right() - 30.0, y);
        theme::paint_icon(painter, theme::Icon::Alert, at, 11.0, warn);
        painter.text(
            egui::pos2(at.x + 8.0, y),
            egui::Align2::LEFT_CENTER,
            overloads.min(999).to_string(),
            egui::FontId::monospace(10.5),
            warn,
        );
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.on_hover_text(format!(
        "Audio engine load: {:.0}% of each buffer's time (recent peak).\n\
         Above 100% the buffer is late and you may hear a click or dropout.\n\
         Overloads since cleared: {overloads}. Click to clear.",
        load * 100.0
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undoable_toast_offers_undo_and_perform_undo_restores() {
        let mut app = DawApp::new();
        let before = app.project.clone();
        let original_name = app.project.tracks[0].name.clone();
        app.project.tracks[0].name = "Changed".to_owned();
        assert!(app.commit_edit(&before, crate::edit::Sync::NONE));
        app.set_undoable_status("Deleted clip", 1.0);
        let (message, allow_undo) = app.toast_state();
        assert_eq!(message.as_deref(), Some("Deleted clip"));
        assert!(allow_undo, "toast must allow Undo for an undoable edit");
        assert!(app.history.can_undo());

        // The transport pill's click path: clear_toast + perform_undo.
        app.clear_toast();
        app.perform_undo(2.0);
        assert_eq!(app.project.tracks[0].name, original_name);
        let (_, allow_undo_after) = app.toast_state();
        assert!(
            !allow_undo_after,
            "undo replaces the toast with a plain status"
        );
    }

    #[test]
    fn plain_status_never_allows_toast_undo() {
        let mut app = DawApp::new();
        app.set_status("Just so you know", false, 1.0);
        let (_, allow_undo) = app.toast_state();
        assert!(!allow_undo);
    }
}
````

### FILE `crates/daw-ui/src/workspace_layout.rs` (161 lines, 5.3 KB)

````rust
//! Workspace layout presets (F2–F5, Feature 5): one-key arrangements of
//! inspector / sample browser / keyboard visibility, bottom tab, and
//! arrangement height.

use eframe::egui;

use crate::{BottomTab, DawApp, EditorFocus, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspacePreset {
    Arrange,
    Edit,
    Mix,
    Focus,
}

impl WorkspacePreset {
    pub(crate) const ALL: [Self; 4] = [Self::Arrange, Self::Edit, Self::Mix, Self::Focus];

    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Arrange => "Arrange",
            Self::Edit => "Edit",
            Self::Mix => "Mix",
            Self::Focus => "Focus",
        }
    }

    #[must_use]
    pub(crate) const fn shortcut(self) -> &'static str {
        match self {
            Self::Arrange => "F2",
            Self::Edit => "F3",
            Self::Mix => "F4",
            Self::Focus => "F5",
        }
    }
}

impl DawApp {
    pub(crate) fn current_workspace_preset(&self) -> WorkspacePreset {
        if !self.show_synth_panel
            && !self.samples.open
            && self.bottom_tab == BottomTab::PianoRoll
            && self.arrange_height.is_none()
        {
            return WorkspacePreset::Focus;
        }
        match self.bottom_tab {
            BottomTab::Mixer => WorkspacePreset::Mix,
            BottomTab::PianoRoll if !self.show_synth_panel => WorkspacePreset::Edit,
            _ => WorkspacePreset::Arrange,
        }
    }

    pub(crate) fn apply_workspace_preset(
        &mut self,
        preset: WorkspacePreset,
        content_height: f32,
        ui_time: f64,
    ) {
        let usable = (content_height - 120.0).max(320.0);
        match preset {
            WorkspacePreset::Arrange => {
                self.show_synth_panel = true;
                self.bottom_tab = BottomTab::PianoRoll;
                self.arrange_height = Some((usable * 0.62).max(220.0));
                self.editor_focus = EditorFocus::Timeline;
            }
            WorkspacePreset::Edit => {
                self.show_synth_panel = false;
                self.bottom_tab = BottomTab::PianoRoll;
                self.arrange_height = Some((usable * 0.28).max(150.0));
                self.editor_focus = EditorFocus::PianoRoll;
            }
            WorkspacePreset::Mix => {
                self.show_synth_panel = false;
                self.bottom_tab = BottomTab::Mixer;
                self.arrange_height = Some((usable * 0.22).max(140.0));
                self.editor_focus = EditorFocus::Mixer;
            }
            WorkspacePreset::Focus => {
                self.show_synth_panel = false;
                self.set_sample_browser_open(false);
                self.show_keyboard_panel = false;
                self.bottom_tab = BottomTab::PianoRoll;
                self.arrange_height = None;
            }
        }
        self.save_settings();
        self.set_status(
            format!("Workspace: {} ({})", preset.label(), preset.shortcut()),
            false,
            ui_time,
        );
    }

    pub(crate) fn handle_workspace_hotkeys(
        &mut self,
        ctx: &egui::Context,
        content_height: f32,
        ui_time: f64,
    ) {
        if !crate::editor_shortcuts_allowed(ctx)
            || ctx.text_edit_focused()
            || self.files.blocks_editor_keys()
            || self.show_audio_settings
            || self.audio_to_midi.open
        {
            return;
        }
        // F2 is the timeline's rename key while the Timeline owns shortcuts;
        // workspace Arrange takes it only when focus is elsewhere.
        let timeline_focused = self.editor_focus == EditorFocus::Timeline;
        let chosen = ctx.input_mut(|i| {
            if !timeline_focused && i.consume_key(egui::Modifiers::NONE, egui::Key::F2) {
                Some(WorkspacePreset::Arrange)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::F3) {
                Some(WorkspacePreset::Edit)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::F4) {
                Some(WorkspacePreset::Mix)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::F5) {
                Some(WorkspacePreset::Focus)
            } else {
                None
            }
        });
        if let Some(preset) = chosen {
            self.apply_workspace_preset(preset, content_height, ui_time);
        }
    }

    pub(crate) fn draw_workspace_switcher(
        &mut self,
        ui: &mut egui::Ui,
        content_height: f32,
        ui_time: f64,
    ) {
        let mut active = self.current_workspace_preset();
        let before = active;
        let options = WorkspacePreset::ALL.map(|preset| (preset, preset.label()));
        let tips = [
            "Arrange view (F2): Inspector + large Timeline",
            "Edit view (F3): Tall Piano Roll / Audio Editor",
            "Mix view (F4): Full-height Mixer",
            "Focus view (F5): Hide sidebars for distraction-free writing",
        ];
        if theme::segmented_with_tips(
            ui,
            "workspace_preset_switcher",
            &mut active,
            &options,
            &tips,
            theme::Size::Small,
        ) && active != before
        {
            self.apply_workspace_preset(active, content_height, ui_time);
        }
    }
}
````

### FILE `crates/daw-ui/src/app_settings.rs` (248 lines, 9.4 KB)

````rust
//! Per-user preferences that outlive a project (metronome, count-in), stored as JSON in
//! the OverDAW data directory next to the crash-recovery snapshots.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The per-user OverDAW data directory (`%LOCALAPPDATA%\OverDAW` on Windows).
pub(crate) fn data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let root = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    Some(root?.join("OverDAW"))
}

/// Most recent projects kept in File > Open Recent.
pub(crate) const MAX_RECENT_PROJECTS: usize = 8;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AppSettings {
    pub metronome_enabled: bool,
    pub metronome_gain: f32,
    pub count_in_bars: u8,
    /// Bars of pre-roll context played before punch-in (0..=4).
    #[serde(default)]
    pub pre_roll_bars: u8,
    /// The first-run tip strip was closed.
    pub tips_dismissed: bool,
    /// Interface zoom (Ctrl+= / Ctrl+− / Ctrl+0).
    pub ui_zoom: f32,
    /// Recently opened or saved projects, newest first.
    pub recent_projects: Vec<PathBuf>,
    /// Window layout restored on the next launch.
    pub inspector_open: bool,
    pub inspector_width: f32,
    pub keyboard_open: bool,
    pub mixer_tab: bool,
    /// Record button captures the audio input instead of MIDI.
    pub record_audio: bool,
    /// MIDI recording merges into an existing overlapping clip instead of replacing it.
    #[serde(default)]
    pub midi_overdub: bool,
    /// Enabled live MIDI input ports (reopened at launch).
    #[serde(default)]
    pub midi_input_ports: Vec<String>,
    /// Enabled hardware MIDI output ports.
    #[serde(default)]
    pub midi_output_ports: Vec<String>,
    /// Audio input device for recording (`None` = system default).
    pub input_device: Option<String>,
    /// Which of the input device's channels feed the stereo take.
    #[serde(default)]
    pub input_channels: daw_engine::InputChannelMap,
    /// Requested output sample rate in Hz (`None` = device default).
    pub output_sample_rate: Option<u32>,
    /// Requested fixed output buffer size in frames (`None` = driver default).
    pub output_buffer_size: Option<u32>,
    /// Shifts recorded audio earlier by this many milliseconds to cancel interface latency.
    pub record_offset_ms: f32,
    /// Folders listed in the docked sample browser.
    #[serde(default)]
    pub sample_folders: Vec<PathBuf>,
    /// The docked sample browser panel was open.
    #[serde(default)]
    pub sample_browser_open: bool,
    /// Starred sample-browser files, deduped on load.
    #[serde(default)]
    pub favorite_samples: Vec<PathBuf>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            metronome_enabled: false,
            metronome_gain: 0.5,
            count_in_bars: 1,
            pre_roll_bars: 0,
            tips_dismissed: true,
            ui_zoom: 1.0,
            recent_projects: Vec::new(),
            inspector_open: true,
            inspector_width: 300.0,
            keyboard_open: false,
            mixer_tab: false,
            record_audio: false,
            midi_overdub: false,
            midi_input_ports: Vec::new(),
            midi_output_ports: Vec::new(),
            input_device: None,
            input_channels: daw_engine::InputChannelMap::default(),
            output_sample_rate: None,
            output_buffer_size: None,
            record_offset_ms: 0.0,
            sample_folders: Vec::new(),
            sample_browser_open: false,
            favorite_samples: Vec::new(),
        }
    }
}

impl AppSettings {
    fn path() -> Option<PathBuf> {
        Some(data_dir()?.join("settings.json"))
    }

    /// Loads saved settings, falling back to defaults when missing or unreadable.
    pub(crate) fn load() -> Self {
        Self::path()
            .and_then(|path| Self::load_from(&path))
            .unwrap_or_default()
    }

    fn load_from(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut settings: Self = serde_json::from_str(&text).ok()?;
        settings.metronome_gain = if settings.metronome_gain.is_finite() {
            settings.metronome_gain.clamp(0.0, 1.0)
        } else {
            Self::default().metronome_gain
        };
        settings.count_in_bars = settings.count_in_bars.min(2);
        settings.pre_roll_bars = settings.pre_roll_bars.min(4);
        let defaults = Self::default();
        settings.ui_zoom = if settings.ui_zoom.is_finite() {
            settings.ui_zoom.clamp(0.5, 2.5)
        } else {
            defaults.ui_zoom
        };
        settings.inspector_width = if settings.inspector_width.is_finite() {
            settings.inspector_width.clamp(240.0, 420.0)
        } else {
            defaults.inspector_width
        };
        settings.record_offset_ms = if settings.record_offset_ms.is_finite() {
            settings.record_offset_ms.clamp(-100.0, 200.0)
        } else {
            defaults.record_offset_ms
        };
        if settings
            .output_sample_rate
            .is_some_and(|rate| !daw_engine::STANDARD_SAMPLE_RATES.contains(&rate))
        {
            settings.output_sample_rate = None;
        }
        if let Some(buffer) = settings.output_buffer_size {
            settings.output_buffer_size = Some(daw_engine::clamp_buffer_size(buffer, None, None));
        }
        settings.recent_projects.dedup();
        settings.recent_projects.truncate(MAX_RECENT_PROJECTS);
        settings
            .sample_folders
            .retain(|folder| !folder.as_os_str().is_empty());
        settings.sample_folders.dedup();
        settings
            .favorite_samples
            .retain(|path| !path.as_os_str().is_empty());
        settings.favorite_samples.sort();
        settings.favorite_samples.dedup();
        Some(settings)
    }

    /// Writes settings; failures are returned so the caller can surface them.
    pub(crate) fn save(&self) -> std::io::Result<()> {
        let path = Self::path().ok_or_else(|| std::io::Error::other("no user data directory"))?;
        self.save_to(&path)
    }

    fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        daw_core::file_io::write_atomically(path, &json, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_sanitize() {
        let dir = std::env::temp_dir().join(format!("overdaw-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        let saved = AppSettings {
            metronome_enabled: true,
            metronome_gain: 0.8,
            count_in_bars: 2,
            pre_roll_bars: 2,
            tips_dismissed: true,
            ui_zoom: 1.25,
            recent_projects: vec![PathBuf::from("song.json")],
            inspector_open: false,
            inspector_width: 360.0,
            keyboard_open: true,
            record_audio: true,
            midi_overdub: true,
            midi_input_ports: vec!["Keys".to_owned()],
            midi_output_ports: vec!["Synth".to_owned()],
            input_device: Some("Mic".to_owned()),
            input_channels: daw_engine::InputChannelMap::Mono(2),
            output_sample_rate: Some(48_000),
            output_buffer_size: Some(256),
            record_offset_ms: 12.0,
            sample_folders: vec![PathBuf::from("samples")],
            sample_browser_open: true,
            favorite_samples: vec![PathBuf::from("fav.wav")],
            mixer_tab: true,
        };
        saved.save_to(&path).unwrap();
        assert_eq!(AppSettings::load_from(&path), Some(saved));

        std::fs::write(
            &path,
            r#"{"metronome_gain": 7.0, "count_in_bars": 9, "ui_zoom": 9.0, "inspector_width": 10.0, "output_sample_rate": 12345, "output_buffer_size": 99999, "favorite_samples": ["b.wav", "a.wav", "b.wav", ""]}"#,
        )
        .unwrap();
        let loaded = AppSettings::load_from(&path).unwrap();
        assert_eq!(loaded.metronome_gain, 1.0);
        assert_eq!(loaded.count_in_bars, 2);
        assert_eq!(loaded.ui_zoom, 2.5);
        assert_eq!(loaded.inspector_width, 240.0);
        assert!(loaded.inspector_open);
        assert!(!loaded.metronome_enabled);
        // Settings saved by older builds have no channel map: default to the
        // first stereo pair.
        assert_eq!(
            loaded.input_channels,
            daw_engine::InputChannelMap::StereoPair(0)
        );
        assert_eq!(loaded.output_sample_rate, None, "unknown rates are dropped");
        assert_eq!(loaded.output_buffer_size, Some(8192), "buffers clamp");
        assert!(!loaded.midi_overdub, "older settings default to Replace");
        assert_eq!(
            loaded.favorite_samples,
            vec![PathBuf::from("a.wav"), PathBuf::from("b.wav")],
            "favorites are sorted/deduped and empties dropped"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
````

### FILE `crates/daw-ui/src/modal_focus.rs` (26 lines, 1.0 KB)

````rust
use eframe::egui;

use crate::{DawApp, dialog_keyboard_id};

/// Returns `true` if any modal or floating settings dialog owns keyboard input.
pub(crate) fn any_dialog_blocks_shortcuts(app: &DawApp, ctx: &egui::Context) -> bool {
    app.files.blocks_editor_keys()
        || app.show_audio_settings
        || app.audio_to_midi.open
        || app.show_shortcuts
        || ctx.data(|d| d.get_temp::<bool>(dialog_keyboard_id()).unwrap_or(false))
}

/// Call once inside any modal/dialog window while open to block arrangement/transport shortcuts.
pub(crate) fn claim_modal_keyboard(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(dialog_keyboard_id(), true));
}

/// Returns `true` if `Escape` was pressed and should close the innermost dialog (never firing
/// while a popup/dropdown menu or text field owns Escape).
pub(crate) fn escape_closes_dialog(app: &DawApp, ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && !ctx.text_edit_focused()
        && !ctx.any_popup_open()
        && !app.popup_open_last_frame
}
````

### FILE `crates/daw-ui/src/capture.rs` (127 lines, 4.6 KB)

````rust
//! Developer screenshot mode for checking layouts without driving the desktop.
//!
//! `OVERDAW_CAPTURE=out.ppm` opens a maximized, non-activated window, renders a few frames,
//! writes the window's own framebuffer to `out.ppm`, and exits. It never touches other
//! windows. `OVERDAW_CAPTURE_SCENARIO` picks the starting state (see [`Scenario`]).
//! `OVERDAW_CAPTURE_SCALE` overrides pixels per UI point for display-scale checks, and
//! `OVERDAW_CAPTURE_SIZE=1280x720` sizes the window instead of maximizing it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;

/// Starting state for a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scenario {
    /// A new, empty project.
    Empty,
    /// The starter demo in Arrange & Edit.
    Demo,
    /// The demo with extra tracks and a multi-clip selection.
    Tracks,
    /// The demo in the Mixer tab.
    Mixer,
    /// The demo with the keyboard, Export WAV, and Audio & MIDI panels open.
    Panels,
    /// An audio take recording from the default input (needs an input device).
    Recording,
    /// A two-second take recorded and stopped, so the new audio clip shows.
    Recorded,
    /// The demo with tempo changes and the tempo lane open.
    Tempo,
    /// A generated audio clip that follows a tempo change and is then reversed.
    Stretch,
    /// The demo playing with a built-in EQ (and its spectrum) in Devices.
    Spectrum,
    /// The demo playing with the inspector tuner on.
    Tuner,
}

pub(crate) struct Capture {
    path: PathBuf,
    pub scenario: Scenario,
    frames: u32,
    requested: bool,
    done: Arc<AtomicBool>,
}

impl Capture {
    pub(crate) fn from_env() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("OVERDAW_CAPTURE")?);
        let scenario = match std::env::var("OVERDAW_CAPTURE_SCENARIO").as_deref() {
            Ok("empty") => Scenario::Empty,
            Ok("tracks") => Scenario::Tracks,
            Ok("mixer") => Scenario::Mixer,
            Ok("panels") => Scenario::Panels,
            Ok("recording") => Scenario::Recording,
            Ok("recorded") => Scenario::Recorded,
            Ok("tempo") => Scenario::Tempo,
            Ok("stretch") => Scenario::Stretch,
            Ok("spectrum") => Scenario::Spectrum,
            Ok("tuner") => Scenario::Tuner,
            _ => Scenario::Demo,
        };
        Some(Self {
            path,
            scenario,
            frames: 0,
            requested: false,
            done: Arc::new(AtomicBool::new(false)),
        })
    }

    /// `true` on the one frame where the Recorded scenario stops its take.
    pub(crate) fn stop_recording_now(&self) -> bool {
        self.scenario == Scenario::Recorded && self.frames == 150
    }

    /// Call once per frame. Requests the screenshot after the layout has settled and exits
    /// the process once the image is written.
    pub(crate) fn tick(&mut self, ctx: &egui::Context) {
        ctx.request_repaint();
        if self.frames == 0
            && let Some(scale) = std::env::var("OVERDAW_CAPTURE_SCALE")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|scale| (0.75..=3.0).contains(scale))
        {
            ctx.set_pixels_per_point(scale);
        }
        self.frames += 1;
        if self.done.load(Ordering::Acquire) {
            std::process::exit(0);
        }
        // A recording needs a couple of seconds of input to show.
        let settle = match self.scenario {
            Scenario::Recording => 150,
            Scenario::Recorded => 190,
            Scenario::Stretch => 90,
            Scenario::Spectrum | Scenario::Tuner => 120,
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
    let [width, height] = image.resolution();
    let mut bytes = format!("P6\n{width} {height}\n255\n").into_bytes();
    bytes.reserve(width * height * 3);
    for pixel in image.pixels() {
        bytes.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
    }
    std::fs::write(path, bytes)
}
````

