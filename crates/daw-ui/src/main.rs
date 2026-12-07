//! OverDAW desktop entry point (Milestones 1–5C):
//! - Uses `Project` as the single source of truth for transport, tracks, MIDI/audio clips, mixer, and FX.
//! - Wires UI <-> Engine lock-free `rtrb` command, live MIDI, CLAP node, & garbage queues plus atomic `SharedTelemetry`.
//! - Hosts File/Edit menu bar, `TransportBar`, Synth Rack + CLAP Plugin Hosting (`clack-host`) + track rename,
//!   Mixer, Piano Roll / Audio Clip inspector, Arrangement (`TimelineView` w/ waveform previews), coalesced
//!   `UndoHistory`, project JSON persistence, SMF `.mid`, live `midir` MIDI input, `symphonia` audio clip
//!   import, and offline WAV export.

mod app_settings;
mod audio_settings;
mod capture;
mod clip_edit;
mod clipboard;
mod engine_commands;
mod media;
mod mixer;
mod piano_roll;
mod project_files;
mod theme;
mod timeline;
mod transport;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use daw_core::{
    ClapPluginConfig, Command, Garbage, LiveMidiEvent, MidiNote, PPQ, Project, SharedTelemetry,
    TelemetrySnapshot, Track, UndoHistory, Waveform, monotonic_ns, sample_to_tick,
    tick_to_musical_position,
};
use daw_engine::{
    AudioBufferCache, AudioHost, AudioHostInfo, DiscoveredClapPlugin, EngineChannels, HostId,
    MAX_BLOCK_FRAMES, MidiInputHost, OutputDeviceInfo,
    clap_host::{ClapPluginGarbage, ClapPluginRole, ClapTrackCommand, LoadedClapPlugin},
    TimedMidiEvent, list_available_hosts, list_midi_input_ports, list_output_devices,

};
use eframe::egui;
use engine_commands::EngineCommands;
use media::MediaLoader;
use mixer::MixerView;
use piano_roll::PianoRollView;
use project_files::{FilePicker, FileWorkflow, ProjectAction, Recovery};
use rtrb::{Consumer, Producer};
use timeline::{TimelineView, draw_waveform_peaks};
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

/// A structural edit to a track's insert chain, applied after plug-in states are saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainEdit {
    Remove,
    MoveUp,
    MoveDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BottomTab {
    #[default]
    PianoRoll,
    Mixer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MountedClapRecord {
    instance_id: u64,
    config: ClapPluginConfig,
}

type ClapSlot = (u64, ClapPluginRole);

struct ActiveEngine {
    cmd_tx: EngineCommands,
    armed_track_id: Arc<AtomicU64>,
    telemetry: Arc<SharedTelemetry>,
    garbage_rx: Consumer<Garbage>,
    clap_cmd_tx: Producer<ClapTrackCommand>,
    clap_garbage_rx: Consumer<ClapPluginGarbage>,
    monitor_garbage_rx: Consumer<Box<daw_engine::MonitorFeed>>,
}

mod command_palette;
mod plugin_worker;

fn main() -> eframe::Result {
    if let Some(result) = plugin_worker::run_requested() {
        if let Err(error) = result { eprintln!("{error}"); std::process::exit(1); }
        return Ok(());
    }
    let capture = capture::Capture::from_env();
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1340.0, 880.0])
        .with_min_inner_size([800.0, 480.0]);
    if capture.is_some() {
        // Screenshot mode: fullscreen-sized, and never steal focus from other windows.
        viewport = viewport.with_maximized(true).with_active(false);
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
                app.restore_layout(&cc.egui_ctx);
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
    current_project_path: Option<PathBuf>,
    saved_project: Option<Project>,
    is_dirty: bool,
    /// Keyboard Shortcuts window (F1).
    project_title_draft: Option<String>,
    show_shortcuts: bool,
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
    /// Latest info message and when it was set; fades after a few seconds.
    status_info: Option<(String, f64)>,
    /// Unread errors, newest last. They stay until dismissed, so a later info message
    /// can't hide one.
    status_errors: Vec<String>,
    engine_track_ids: Vec<u64>,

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

    midi_host: Option<MidiInputHost>,
    available_midi_ports: Vec<String>,
    selected_midi_port: Option<String>,
    midi_error: Option<String>,
    last_midi_activity_count: u64,
    last_midi_activity_time: Option<f64>,

    transport: TransportBar,
    timeline: TimelineView,
    piano_roll: PianoRollView,
    mixer: MixerView,
    files: FileWorkflow,
    media_loader: MediaLoader,

    show_audio_settings: bool,
    show_synth_panel: bool,
    show_compact_inspector: bool,
    show_keyboard_panel: bool,
    computer_keyboard_enabled: bool,

    latest_telemetry: Option<TelemetrySnapshot>,
    /// Audio-callback load shown in the status bar (peak-hold with a slow fall).
    dsp_load: f32,
    /// Engine overrun count most recently read, and the count the user last cleared to.
    seen_overruns: u64,
    overrun_baseline: u64,
    /// Seconds left to flash the overload warning after a new overrun.
    overrun_flash: f32,
    meter_peak_left: f32,
    /// Master output went over 0 dBFS; shown on the transport meter until clicked.
    master_clipped: bool,
    meter_peak_right: f32,
    retired_garbage_count: u64,

    discovered_claps: Vec<DiscoveredClapPlugin>,
    clap_scan_rx: Option<mpsc::Receiver<Vec<DiscoveredClapPlugin>>>,
    clap_editor_slot: Option<(u64, ClapPluginRole)>,
    clap_param_filter: String,
    /// A CLAP editor parameter slider is held; one drag is one undo step.
    clap_param_gesture: bool,
    /// `(instance_id, fetched_at, params)` for the open CLAP editor. Listing parameters
    /// crosses the plugin ABI and allocates per parameter, so it is refreshed a few times
    /// a second instead of every frame.
    clap_param_cache: Option<(u64, f64, Vec<daw_engine::ClapParamInfo>)>,
    clap_instances: HashMap<u64, LoadedClapPlugin>,
    mounted_claps: HashMap<(u64, ClapPluginRole), MountedClapRecord>,
    clap_restarting: HashMap<u64, ClapSlot>,
    clap_inactive: Vec<(ClapSlot, LoadedClapPlugin)>,
    clap_error: Option<String>,
    clap_sync_pending: bool,

    count_in_bars: u8,
    record_audio: bool,
    input_device: Option<String>,
    record_offset_ms: f32,
    /// The one open audio input, shared by recording, monitoring, and the settings test;
    /// opened while any of them needs it (see `update_live_input`).
    live_input: Option<daw_engine::AudioInput>,
    /// Audio Settings' "Test Input" is on.
    input_testing: bool,
    /// Hear the input through the armed track (not saved: it can feed back on speakers).
    monitor_audio: bool,
    /// Track the engine was last told to monitor on (`u64::MAX` = resend).
    monitor_sent_track: u64,
    /// Smoothed input peak for the status-bar meter.
    input_level: f32,
    available_inputs: Vec<OutputDeviceInfo>,
    /// Input devices were listed once (the list is fetched lazily; it can be slow).
    inputs_listed: bool,
    record_session: Option<RecordSession>,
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

enum RecordPhase {
    /// The engine plays the count-in clicks and starts playback on the exact frame it ends.
    CountIn {
        started_at: f64,
        total_beats: u32,
        /// Playhead while the engine is stopped for the count-in; recording starts here.
        start_tick: u64,
        /// Guards against stale "playing" telemetry from before the count-in was queued.
        seen_stopped: bool,
    },
    Recording {
        start_tick: u64,
        active_notes: HashMap<u8, (u64, u8)>,
        notes: Vec<MidiNote>,
    },
}

struct RecordSession {
    track_id: u64,
    phase: RecordPhase,
    /// Set when recording the audio input instead of MIDI.
    audio: Option<AudioTake>,
}

/// Audio captured from the input while recording.
struct AudioTake {
    /// Interleaved stereo frames since the recording started.
    samples: Vec<f32>,
    /// The first drain after the count-in has been trimmed to the recording start.
    started: bool,
    sample_rate: u32,
    /// The input's dropped-frame count when the take began.
    dropped_at_start: u64,
}

/// Cancels interface latency in an interleaved stereo take: a positive offset drops the
/// late start, a negative one pads silence in front.
fn apply_record_offset(samples: &mut Vec<f32>, offset_ms: f32, sample_rate: u32) {
    let offset = (f64::from(offset_ms) * f64::from(sample_rate) / 1000.0).round() as i64;
    if offset > 0 {
        samples.drain(..(offset as usize * 2).min(samples.len()));
    } else if offset < 0 {
        samples.splice(0..0, std::iter::repeat_n(0.0, offset.unsigned_abs() as usize * 2));
    }
}

/// Frames per peak in the live recording waveform.
const RECORDING_PEAK_FRAMES: usize = 512;

/// Where new takes are written: beside the saved project, else in the data directory.
fn recordings_dir(project_path: Option<&std::path::Path>) -> std::path::PathBuf {
    if let Some(path) = project_path
        && let Some(parent) = path.parent()
    {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Project");
        return parent.join(format!("{stem} Recordings"));
    }
    app_settings::data_dir().unwrap_or_else(std::env::temp_dir).join("Recordings")
}

impl Drop for DawApp {
    fn drop(&mut self) {
        // Always stop the audio stream and release StartedPluginAudioProcessor handles
        // before dropping UI-owned PluginInstance handles.
        if !self.is_dirty { self.clear_recovery(); }
        self.audio_host = None;
        self.drain_clap_garbage();
        self.close_live_input();
        self.channels = None;
        self.mounted_claps.clear();
        self.clap_instances.clear();
    }
}

impl DawApp {
    fn new() -> Self {
        let mut project = empty_project();
        project.ensure_valid_next_id();
        let selected_track_id = project.tracks.first().map(|t| t.id);
        let selected_clip = first_selected_clip(&project, selected_track_id);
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
            current_project_path: None,
            is_dirty: false,
            project_title_draft: None,
            show_shortcuts: false,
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
            status_info: None,
            status_errors: Vec::new(),
            engine_track_ids,
            selected_track_id,
            selected_clip,
            editor_focus: EditorFocus::PianoRoll,
            bottom_tab: BottomTab::PianoRoll,
            audio_host: None,
            channels: None,
            available_hosts,
            selected_host_id: default_host_id,
            available_devices,
            selected_device: None,
            audio_error: None,
            midi_host: None,
            available_midi_ports,
            selected_midi_port: None,
            midi_error: None,
            last_midi_activity_count: 0,
            last_midi_activity_time: None,
            transport: TransportBar::default(),
            timeline: TimelineView::default(),
            piano_roll: PianoRollView::default(),
            mixer: MixerView::default(),
            files: FileWorkflow::default(),
            media_loader: MediaLoader::new(),
            show_audio_settings: false,
            show_synth_panel: true,
            show_compact_inspector: false,
            show_keyboard_panel: false,
            computer_keyboard_enabled: false,
            latest_telemetry: None,
            dsp_load: 0.0,
            seen_overruns: 0,
            overrun_baseline: 0,
            overrun_flash: 0.0,
            meter_peak_left: 0.0,
            master_clipped: false,
            meter_peak_right: 0.0,
            retired_garbage_count: 0,
            discovered_claps: daw_engine::clap_host::builtin_clap_plugins(),
            clap_scan_rx: None,
            clap_editor_slot: None,
            clap_param_filter: String::new(),
            clap_param_gesture: false,
            clap_param_cache: None,
            clap_instances: HashMap::new(),
            mounted_claps: HashMap::new(),
            clap_restarting: HashMap::new(),
            clap_inactive: Vec::new(),
            clap_error: None,
            clap_sync_pending: false,
            count_in_bars: settings.count_in_bars,
            record_audio: settings.record_audio,
            input_device: settings.input_device.clone(),
            record_offset_ms: settings.record_offset_ms,
            live_input: None,
            input_testing: false,
            monitor_audio: false,
            monitor_sent_track: 0,
            input_level: 0.0,
            available_inputs: Vec::new(),
            inputs_listed: false,
            record_session: None,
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
        if scenario == Scenario::Empty {
            return;
        }
        self.request_project_action(ProjectAction::Demo, 0.0);
        match scenario {
            Scenario::Mixer => {
                self.bottom_tab = BottomTab::Mixer;
                self.add_return(false, 0.0);
                let first = self.project.tracks.first().map(|t| t.id);
                let reverb = self.project.tracks.iter().find(|t| t.is_return()).map(|t| t.id);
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
                    [("Bass", 0, 36_u8), ("Keys", 2, 60), ("Drums", 1, 38)].into_iter().enumerate()
                {
                    let Some(track) = self.project.add_track(name) else { break };
                    if let Some(clip) = self.project.add_clip(track, format!("{name} A"), start * bar, 2 * bar) {
                        for step in 0..8_u64 {
                            let _ = self.project.add_note(track, clip, pitch + (step % 3) as u8 * 2, 100, step * bar / 4, bar / 8);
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
                    let mut lane = daw_core::AutomationLane { enabled: true, points: Vec::new() };
                    lane.insert_point(0, 0.1);
                    lane.insert_point(2 * bar, 0.8);
                    lane.insert_point(4 * bar, 0.3);
                    track.param_automation.push(daw_core::ParamLane {
                        slot: 1,
                        param_id: 5,
                        name: "Makeup".to_owned(),
                        min: 0.0,
                        max: 24.0,
                        stepped: false,
                        lane,
                    });
                    self.timeline.automation_view.insert(track.id, timeline::AutoParam::Plugin(0));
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
                    self.current_project_path = Some(std::path::PathBuf::from(dir).join("Capture.json"));
                }
                self.record_audio = true;
                // The live take also exercises monitoring (this scenario's input is usually silent).
                self.monitor_audio = scenario == Scenario::Recording;
                self.count_in_bars = 0;
                self.start_recording(0.0);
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
            return self.project.track_mut(id);
        }
        self.project.tracks.first_mut()
    }

    fn sync_selection_bounds(&mut self) {
        let track_valid = self
            .selected_track_id
            .is_some_and(|tid| self.project.track(tid).is_some());
        if !track_valid {
            self.selected_track_id = self.project.tracks.first().map(|t| t.id);
        }

        if let Some(tid) = self.selected_track_id {
            let clip_valid = match self.selected_clip {
                Some(SelectedClip::Midi(cid)) => self.project.clip(tid, cid).is_some(),
                Some(SelectedClip::Audio(cid)) => self.project.audio_clip(tid, cid).is_some(),
                None => true,
            };
            if !clip_valid {
                self.selected_clip = first_selected_clip(&self.project, Some(tid));
            }
        } else {
            self.selected_clip = None;
        }

        self.sync_armed_track();
    }

    fn sync_armed_track(&self) {
        if let Some(ch) = &self.channels {
            let monitored = self
                .project
                .tracks
                .iter()
                .find(|t| t.armed && t.monitor_input)
                .map_or(0, |t| t.id);
            ch.armed_track_id.store(monitored, Ordering::Relaxed);
        }
    }

    /// Returns `(track_id, monitor_input)` for live computer/on-screen keyboard input.
    fn live_input_target(&self) -> Option<(u64, bool)> {
        if let Some(track) = self.project.tracks.iter().find(|t| t.armed) {
            return Some((track.id, track.monitor_input));
        }
        let id = self.active_track_id()?;
        let monitor = self.project.track(id).is_some_and(|t| t.monitor_input);
        Some((id, monitor))
    }

    fn is_recording(&self) -> bool {
        matches!(
            self.record_session.as_ref().map(|s| &s.phase),
            Some(RecordPhase::Recording { .. })
        )
    }

    fn count_in_beats_left(&self, ui_time: f64) -> Option<u32> {
        let RecordPhase::CountIn {
            started_at,
            total_beats,
            ..
        } = &self.record_session.as_ref()?.phase
        else {
            return None;
        };
        // Prefer the engine's count (it plays the clicks); fall back to the UI clock until
        // the engine has picked up the count-in command.
        let engine_left = self
            .latest_telemetry
            .map_or(0, |telemetry| telemetry.count_in_beats_left);
        let remaining = if engine_left > 0 {
            engine_left
        } else {
            let beat_secs = self.project.transport.time_signature.ticks_per_beat() as f64 / f64::from(daw_core::PPQ) * 60.0 / self.project.transport.bpm.max(20.0);
            let elapsed = ((ui_time - *started_at).max(0.0) / beat_secs).floor() as u32;
            total_beats.saturating_sub(elapsed).max(1)
        };
        Some(remaining)
    }

    /// 1.0 right on each count-in beat, fading to 0 before the next one.
    fn count_in_flash(&self, ui_time: f64) -> f32 {
        let Some(RecordPhase::CountIn { started_at, .. }) =
            self.record_session.as_ref().map(|session| &session.phase)
        else {
            return 0.0;
        };
        let beat_secs = self.project.transport.time_signature.ticks_per_beat() as f64 / f64::from(daw_core::PPQ) * 60.0 / self.project.transport.bpm.max(20.0);
        let phase = ((ui_time - started_at).max(0.0) / beat_secs).fract() as f32;
        (1.0 - phase).powi(3)
    }

    /// Song tick that was audible at `at_ns` on the [`monotonic_ns`] clock.
    ///
    /// Extrapolates from the engine's last published playhead and steps back one audio
    /// block, since the published position is the block being rendered, not the one heard.
    fn tick_at_ns(&self, at_ns: u64) -> u64 {
        self.latest_telemetry
            .and_then(|t| heard_tick(&t, at_ns))
            .unwrap_or(self.transport.playhead_tick)
    }

    /// Commits or cancels any recording before the engine is replaced, so a count-in
    /// can't wait forever on an engine that no longer exists.
    fn end_recording_for_engine_restart(&mut self) {
        let ui_time = self.last_ui_time;
        match self.record_session.as_ref().map(|session| &session.phase) {
            Some(RecordPhase::CountIn { .. }) => {
                self.record_session = None;
                self.set_status("Count-in cancelled: the audio output changed", true, ui_time);
            }
            Some(RecordPhase::Recording { .. }) => {
                let before = self.project.clone();
                if self.finish_recording(ui_time, true) {
                    self.history.record_snapshot(&before);
                    self.update_dirty_state();
                }
            }
            None => {}
        }
    }

    fn current_settings(&self) -> app_settings::AppSettings {
        app_settings::AppSettings {
            metronome_enabled: self.metronome_enabled,
            metronome_gain: self.metronome_gain,
            count_in_bars: self.count_in_bars,
            tips_dismissed: self.tips_dismissed,
            ui_zoom: self.ui_zoom,
            recent_projects: self.recent_projects.clone(),
            inspector_open: self.show_synth_panel,
            inspector_width: self.inspector_width,
            keyboard_open: self.show_keyboard_panel,
            mixer_tab: self.bottom_tab == BottomTab::Mixer,
            record_audio: self.record_audio,
            input_device: self.input_device.clone(),
            record_offset_ms: self.record_offset_ms,
        }
    }

    fn save_settings(&mut self) {
        let settings = self.current_settings();
        let result = settings.save();
        // Remember what was attempted so a failing disk doesn't retry every frame.
        self.persisted_settings = settings;
        if let Err(err) = result {
            self.set_status(format!("Could not save settings: {err}"), true, self.last_ui_time);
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
        self.recent_projects.truncate(app_settings::MAX_RECENT_PROJECTS);
    }

    fn recording_preview(&self) -> Option<(u64, u64, u64)> {
        let session = self.record_session.as_ref()?;
        let RecordPhase::Recording { start_tick, .. } = session.phase else {
            return None;
        };
        Some((
            session.track_id,
            start_tick,
            self.transport.playhead_tick.max(start_tick),
        ))
    }

    fn record_note_on(&mut self, pitch: u8, velocity: u8, at_ns: u64) {
        let now_tick = self.tick_at_ns(at_ns);
        if let Some(session) = &mut self.record_session
            && let RecordPhase::Recording {
                start_tick,
                active_notes,
                notes,
            } = &mut session.phase
        {
            let rel = now_tick.saturating_sub(*start_tick);
            if let Some((prev_start, prev_vel)) = active_notes.insert(pitch, (rel, velocity)) {
                notes.push(MidiNote {
                    id: 0,
                    pitch,
                    velocity: prev_vel.clamp(1, 127),
                    start_tick: prev_start,
                    duration_ticks: rel.saturating_sub(prev_start).max(60),
                });
            }
        }
    }

    fn record_note_off(&mut self, pitch: u8, at_ns: u64) {
        let now_tick = self.tick_at_ns(at_ns);
        if let Some(session) = &mut self.record_session
            && let RecordPhase::Recording {
                start_tick,
                active_notes,
                notes,
            } = &mut session.phase
            && let Some((note_start, velocity)) = active_notes.remove(&pitch)
        {
            let rel = now_tick.saturating_sub(*start_tick);
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: note_start,
                duration_ticks: rel.saturating_sub(note_start).max(60),
            });
        }
    }

    fn start_recording(&mut self, ui_time: f64) {
        if self.channels.is_none() {
            return;
        }
        let target_track = self
            .project
            .tracks
            .iter()
            .find(|t| t.armed)
            .map(|t| t.id)
            .or_else(|| {
                let id = self.active_track_id()?;
                if let Some(t) = self.project.track_mut(id) {
                    t.armed = true;
                }
                Some(id)
            });
        let Some(track_id) = target_track else {
            return;
        };
        if self.project.track(track_id).is_some_and(daw_core::Track::is_return) {
            if let Some(track) = self.project.track_mut(track_id) {
                track.armed = false;
            }
            self.set_status("Return tracks can't record: select or arm an instrument track", true, ui_time);
            return;
        }
        let audio = if self.record_audio {
            if !self.open_live_input(ui_time) {
                return;
            }
            let Some(input) = self.live_input.as_mut() else { return };
            input.discard();
            Some(AudioTake {
                samples: Vec::new(),
                started: false,
                sample_rate: input.sample_rate,
                dropped_at_start: input.dropped_frames(),
            })
        } else {
            None
        };
        let source = if audio.is_some() { "audio" } else { "MIDI" };
        self.sync_armed_track();
        self.send_command(Command::SetLoopEnabled(false));

        let sig = self.project.transport.time_signature;
        let total_beats = u32::from(self.count_in_bars) * u32::from(sig.numerator.max(1));
        if total_beats > 0 {
            if self.project.transport.playing {
                let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                self.transport
                    .toggle_play(&mut self.project.transport, cmd_tx);
            }
            self.send_command(Command::StartCountIn { beats: total_beats });
            self.record_session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::CountIn {
                    started_at: ui_time,
                    total_beats,
                    start_tick: self.transport.playhead_tick,
                    seen_stopped: false,
                },
            });
            self.set_status(
                format!("Count-in ({} bar)…", self.count_in_bars),
                false,
                ui_time,
            );
        } else {
            let start_tick = self.transport.playhead_tick;
            if !self.project.transport.playing {
                let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                self.transport
                    .toggle_play(&mut self.project.transport, cmd_tx);
            }
            self.record_session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::Recording {
                    start_tick,
                    active_notes: HashMap::new(),
                    notes: Vec::new(),
                },
            });
            self.set_status(format!("Recording {source}…"), false, ui_time);
        }
    }

    fn finish_recording(&mut self, ui_time: f64, commit: bool) -> bool {
        let Some(session) = self.record_session.take() else {
            return false;
        };
        if self.project.transport.playing {
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .toggle_play(&mut self.project.transport, cmd_tx);
        }
        self.send_command(Command::SetLoopEnabled(self.project.transport.loop_region.enabled));
        let RecordSession { track_id, phase, audio } = session;
        let RecordPhase::Recording {
            start_tick,
            active_notes,
            mut notes,
        } = phase
        else {
            self.send_command(Command::CancelCountIn);
            self.set_status("Cancelled count-in", false, ui_time);
            return false;
        };
        if !commit {
            self.set_status("Recording cancelled", false, ui_time);
            return false;
        }
        if let Some(take) = audio {
            return self.finish_audio_take(track_id, start_tick, take, ui_time);
        }

        let end_tick = self.tick_at_ns(monotonic_ns()).max(start_tick);
        let rel_end = end_tick.saturating_sub(start_tick);
        for (pitch, (note_start, velocity)) in active_notes {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: note_start,
                duration_ticks: rel_end.saturating_sub(note_start).max(60),
            });
        }
        if notes.is_empty() {
            self.set_status("Recording stopped (no MIDI notes captured)", false, ui_time);
            return false;
        }

        let sig = self.project.transport.time_signature;
        let bar_ticks = sig.ticks_per_bar().max(1);
        let clip_start = (start_tick / bar_ticks) * bar_ticks;
        let offset = start_tick - clip_start;
        let mut max_note_end = rel_end.saturating_add(offset);
        for note in &mut notes {
            note.start_tick = note.start_tick.saturating_add(offset);
            max_note_end = max_note_end.max(note.end_tick());
        }
        let bars = max_note_end.div_ceil(bar_ticks).max(1);
        let clip_len = bars * bar_ticks;
        let note_count = notes.len();
        if let Some(clip_id) =
            self.project
                .add_clip(track_id, "Recorded MIDI", clip_start, clip_len)
        {
            for note in notes {
                let _ = self.project.add_note(
                    track_id,
                    clip_id,
                    note.pitch,
                    note.velocity,
                    note.start_tick,
                    note.duration_ticks,
                );
            }
            self.selected_track_id = Some(track_id);
            self.selected_clip = Some(SelectedClip::Midi(clip_id));
            self.sync_sequence_to_engine();
            self.set_status(
                format!("Recorded {note_count} MIDI note(s) into clip"),
                false,
                ui_time,
            );
            return true;
        }
        false
    }

    /// Opens the shared audio input if it isn't open, and hands its monitor feed to the
    /// engine when the input and output run at the same rate. `false` (with a status
    /// message) when the device can't be opened.
    fn open_live_input(&mut self, ui_time: f64) -> bool {
        if self.live_input.is_some() {
            return true;
        }
        let host_id = self.audio_host.as_ref().map(|host| host.host_id).or(self.selected_host_id);
        match daw_engine::AudioInput::start(host_id, self.input_device.as_deref()) {
            Ok(mut input) => {
                let output_rate = self.audio_host.as_ref().map(|host| host.sample_rate);
                if let Some(feed) = input.take_monitor_feed() {
                    if output_rate == Some(input.sample_rate) {
                        if let Some(ch) = &mut self.channels {
                            let _ = ch.clap_cmd_tx.push(ClapTrackCommand::SetMonitor { feed: Some(Box::new(feed)) });
                        }
                    } else if self.monitor_audio {
                        self.set_status(
                            format!(
                                "Can't monitor: the input runs at {} Hz and the output at {} Hz",
                                input.sample_rate,
                                output_rate.unwrap_or(0)
                            ),
                            true,
                            ui_time,
                        );
                    }
                }
                self.monitor_sent_track = u64::MAX;
                self.live_input = Some(input);
                true
            }
            Err(err) => {
                self.set_status(format!("Can't open the audio input: {err}"), true, ui_time);
                false
            }
        }
    }

    /// Stops the shared input and detaches its monitor feed from the engine.
    pub(crate) fn close_live_input(&mut self) {
        if self.live_input.take().is_some()
            && let Some(ch) = &mut self.channels
        {
            let _ = ch.clap_cmd_tx.push(ClapTrackCommand::SetMonitor { feed: None });
            let _ = ch.clap_cmd_tx.push(ClapTrackCommand::SetMonitorTrack { track_id: 0 });
        }
        self.monitor_sent_track = 0;
    }

    /// Opens the input while recording audio, monitoring, or testing needs it, closes it
    /// otherwise, and keeps the engine monitoring the armed track.
    fn update_live_input(&mut self, ui_time: f64) {
        let recording_audio = self.record_session.as_ref().is_some_and(|session| session.audio.is_some());
        let monitor_track = if self.record_audio && self.monitor_audio && self.audio_host.is_some() {
            self.project.tracks.iter().find(|t| t.armed && !t.is_return()).map_or(0, |t| t.id)
        } else {
            0
        };
        if !(self.input_testing || recording_audio || monitor_track != 0) {
            self.close_live_input();
            return;
        }
        if !self.open_live_input(ui_time) {
            // Don't retry every frame; the user can turn these back on.
            self.input_testing = false;
            self.monitor_audio = false;
            return;
        }
        if monitor_track != self.monitor_sent_track
            && let Some(ch) = &mut self.channels
            && ch.clap_cmd_tx.push(ClapTrackCommand::SetMonitorTrack { track_id: monitor_track }).is_ok()
        {
            self.monitor_sent_track = monitor_track;
        }
    }

    /// Moves captured input into the take (dropped during a count-in or when not
    /// recording). The first drain after recording starts keeps only the audio since the
    /// start tick.
    fn capture_audio_input(&mut self) {
        let now_tick = self.tick_at_ns(monotonic_ns());
        let bpm = self.project.transport.bpm;
        let Some(input) = &mut self.live_input else {
            self.input_level = 0.0;
            self.timeline.recording_peaks.clear();
            return;
        };
        self.input_level = input.take_peak().max(self.input_level * 0.85);
        let Some(RecordSession { audio: Some(take), phase, .. }) = &mut self.record_session else {
            input.discard();
            self.timeline.recording_peaks.clear();
            return;
        };
        match phase {
            RecordPhase::CountIn { .. } => input.discard(),
            RecordPhase::Recording { .. } if take.started => input.drain_into(&mut take.samples),
            RecordPhase::Recording { start_tick, .. } => {
                let mut fresh = Vec::new();
                input.drain_into(&mut fresh);
                let elapsed = daw_core::tick_to_sample(now_tick.saturating_sub(*start_tick), bpm, take.sample_rate);
                let keep = (elapsed as usize * 2).min(fresh.len());
                take.samples.extend_from_slice(&fresh[fresh.len() - keep..]);
                take.started = true;
            }
        }
        // Live waveform: one peak per RECORDING_PEAK_FRAMES frames.
        let peaks = &mut self.timeline.recording_peaks;
        let complete = take.samples.len() / 2 / RECORDING_PEAK_FRAMES;
        for bucket in peaks.len()..complete {
            let start = bucket * RECORDING_PEAK_FRAMES * 2;
            let slice = &take.samples[start..start + RECORDING_PEAK_FRAMES * 2];
            peaks.push(slice.iter().fold(0.0_f32, |peak, s| peak.max(s.abs())));
        }
        self.timeline.recording_peak_ticks =
            RECORDING_PEAK_FRAMES as f64 / daw_core::samples_per_tick(bpm, take.sample_rate).max(1e-9);
    }

    /// Writes the take to a WAV file and places it as an audio clip at `start_tick`.
    fn finish_audio_take(&mut self, track_id: u64, start_tick: u64, take: AudioTake, ui_time: f64) -> bool {
        let AudioTake { mut samples, started, sample_rate, dropped_at_start } = take;
        let mut dropped = 0;
        if let Some(input) = &mut self.live_input {
            if started {
                input.drain_into(&mut samples);
            }
            dropped = input.dropped_frames().saturating_sub(dropped_at_start);
        }
        apply_record_offset(&mut samples, self.record_offset_ms, sample_rate);
        let frames = samples.len() / 2;
        if frames < sample_rate as usize / 20 {
            self.set_status("Recording stopped (no audio captured)", false, ui_time);
            return false;
        }
        let track_name = self.project.track(track_id).map_or_else(|| "Track".to_owned(), |t| t.name.clone());
        let safe: String = track_name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' { c } else { '_' })
            .collect();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let dir = recordings_dir(self.current_project_path.as_deref());
        // Never overwrite an earlier take (two takes can start in the same second).
        let path = (0..)
            .map(|n| {
                let suffix = if n == 0 { String::new() } else { format!("-{n}") };
                dir.join(format!("{} {stamp}{suffix}.wav", safe.trim()))
            })
            .find(|path| !path.exists() && self.audio_cache.get_cached(path).is_none())
            .unwrap_or_else(|| dir.join(format!("{} {stamp}.wav", safe.trim())));
        if let Err(err) = daw_engine::write_recording_wav(&path, sample_rate, &samples) {
            self.set_status(format!("Could not save the recording to {}: {err}", path.display()), true, ui_time);
            return false;
        }
        let decoded = daw_engine::recording_to_decoded(sample_rate, &samples);
        let length_ticks = daw_core::sample_to_tick(frames as u64, self.project.transport.bpm, sample_rate).max(1);
        let Some(clip_id) = self.project.add_audio_clip(
            track_id,
            format!("{track_name} Take"),
            path.to_string_lossy(),
            start_tick,
            length_ticks,
        ) else {
            return false;
        };
        self.audio_cache.insert(path, decoded);
        self.sync_audio_clips_to_engine();
        self.selected_track_id = Some(track_id);
        self.selected_clip = Some(SelectedClip::Audio(clip_id));
        let secs = frames as f64 / f64::from(sample_rate);
        if dropped > 0 {
            self.set_status(
                format!("Recorded {secs:.1} s of audio; {dropped} frames were lost (the interface was busy)"),
                true,
                ui_time,
            );
        } else {
            self.set_status(format!("Recorded {secs:.1} s of audio onto “{track_name}”"), false, ui_time);
        }
        true
    }

    fn poll_recording(&mut self, ctx: &egui::Context, ui_time: f64) {
        self.update_live_input(ui_time);
        if self.live_input.is_some() {
            // Keep the input drained and its meter moving.
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        let mut hw_events: Vec<TimedMidiEvent> = Vec::new();
        if let Some(midi_host) = &mut self.midi_host {
            midi_host.drain_recorded_events(&mut hw_events);
        }

        let engine_playing = self.latest_telemetry.is_some_and(|t| t.playing);
        let playhead = self.transport.playhead_tick;
        let mut finish_count_in = None;
        if let Some(session) = &mut self.record_session {
            ctx.request_repaint_after(Duration::from_millis(16));
            if let RecordPhase::CountIn {
                start_tick,
                seen_stopped,
                ..
            } = &mut session.phase
            {
                if !engine_playing {
                    *seen_stopped = true;
                    *start_tick = playhead;
                } else if *seen_stopped {
                    finish_count_in = Some(*start_tick);
                }
            }
        }

        if let Some(start_tick) = finish_count_in
            && let Some(session) = &mut self.record_session
        {
            session.phase = RecordPhase::Recording {
                start_tick,
                active_notes: HashMap::new(),
                notes: Vec::new(),
            };
            let source = if session.audio.is_some() { "audio" } else { "MIDI" };
            self.set_status(format!("Recording {source}…"), false, ui_time);
        }
        self.capture_audio_input();

        if self.is_recording() {
            for (ev, at_ns) in hw_events {
                match ev {
                    LiveMidiEvent::NoteOn { pitch, velocity } => {
                        self.record_note_on(pitch, velocity, at_ns);
                    }
                    LiveMidiEvent::NoteOff { pitch } => {
                        self.record_note_off(pitch, at_ns);
                    }
                    LiveMidiEvent::ControlChange { .. } | LiveMidiEvent::PitchBend(_) => {}
                    LiveMidiEvent::AllNotesOff => {
                        let now_tick = self.tick_at_ns(at_ns);
                        if let Some(session) = &mut self.record_session
                            && let RecordPhase::Recording {
                                start_tick,
                                active_notes,
                                notes,
                            } = &mut session.phase
                        {
                            let rel = now_tick.saturating_sub(*start_tick);
                            for (pitch, (note_start, velocity)) in active_notes.drain() {
                                notes.push(MidiNote {
                                    id: 0,
                                    pitch,
                                    velocity: velocity.clamp(1, 127),
                                    start_tick: note_start,
                                    duration_ticks: rel.saturating_sub(note_start).max(60),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    fn start_audio_device(&mut self, host_id: Option<HostId>, device_name: Option<&str>) {
        self.end_recording_for_engine_restart();
        let position = self.transport.playhead_tick;
        let was_playing = self.project.transport.playing;
        self.release_all_live_inputs();
        self.snapshot_clap_states_into_project();
        self.project.transport.playing = false;

        self.audio_host = None;
        self.drain_clap_garbage();
        // The monitor feed belongs to the old engine; the input reopens (and hands its new
        // feed to the new engine) next frame if still needed.
        self.close_live_input();
        self.channels = None;
        self.mounted_claps.clear();
        self.clap_instances.clear();
        self.clap_restarting.clear();
        self.clap_inactive.clear();
        self.clap_sync_pending = false;
        self.clap_error = None;
        self.audio_error = None;
        self.latest_telemetry = None;
        self.dsp_load = 0.0;
        self.seen_overruns = 0;
        self.overrun_baseline = 0;
        self.overrun_flash = 0.0;
        let (host, ch) = match AudioHost::start(host_id, device_name, &self.project) {
            Ok(connected) => connected,
            Err(err) => {
                self.audio_error = Some(err.to_string());
                return;
            }
        };
        let EngineChannels {
            cmd_tx,
            midi_tx,
            armed_track_id,
            telemetry,
            garbage_rx,
            clap_cmd_tx,
            clap_garbage_rx,
            monitor_garbage_rx,
        } = ch;

        self.selected_host_id = Some(host.host_id);
        self.selected_device = Some(host.device_name.clone());
        self.available_devices = list_output_devices(Some(host.host_id)).unwrap_or_default();
        self.transport.reset_stream_state(host.sample_rate);

        self.engine_track_ids = self.project.tracks.iter().map(|t| t.id).collect();

        armed_track_id.store(0, Ordering::Relaxed);

        if let Some(midi_host) = &mut self.midi_host {
            if let Err(err) = midi_host.replace_producer(midi_tx) {
                self.midi_error = Some(err.to_string());
            } else {
                self.midi_error = None;
            }
        } else {
            let mut midi_host = MidiInputHost::new(midi_tx);
            if let Some(port_name) = self.selected_midi_port.clone() {
                if let Err(err) = midi_host.connect(&port_name) {
                    self.midi_error = Some(err.to_string());
                } else {
                    self.midi_error = None;
                }
            }
            self.midi_host = Some(midi_host);
        }

        self.selected_midi_port = self.midi_host.as_ref().and_then(|host| host.connected_port_name()).map(str::to_owned);
        self.audio_host = Some(host);
        self.channels = Some(ActiveEngine {
            cmd_tx: EngineCommands::new(cmd_tx),
            armed_track_id,
            telemetry,
            garbage_rx,
            clap_cmd_tx,
            clap_garbage_rx,
            monitor_garbage_rx,
        });
        self.sync_armed_track();
        self.sync_sequence_to_engine();
        self.sync_audio_clips_to_engine();
        self.sync_clap_plugins_to_engine(None);
        self.send_metronome_params();
        let cmd_tx = self.channels.as_mut().map(|ch| &mut ch.cmd_tx);
        self.transport
            .issue_seek_tick(position, &mut self.project.transport, cmd_tx);
        if was_playing {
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
        if let Some(ch) = &mut self.channels {
            ch.cmd_tx.send(cmd);
        }
    }

    fn sync_sequence_to_engine(&mut self) {
        let seq = daw_core::PreparedSequence::new(self.project.compile_sequence());
        self.send_command(Command::SwapPreparedSequence(seq));
    }

    /// Copies a track (clips, notes, plug-ins) below itself and selects the copy.
    fn duplicate_track(&mut self, id: u64, ui_time: f64) {
        self.snapshot_clap_states_into_project();
        let name = self.project.track(id).map(|t| t.name.clone()).unwrap_or_default();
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
                    format!("the project already has {} return tracks", daw_core::MAX_RETURNS)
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
            .map(|n| if n == 1 { base.to_owned() } else { format!("{base} {n}") })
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
                self.set_status(format!("Added return “{name}”: raise a track's send to feed it"), false, ui_time);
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

    fn sync_project_to_engine(&mut self, stop_and_rewind: bool, ui_time: Option<f64>) {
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
                let (is_return, sends) = t.routing();
                Command::SetTrackRouting { track_id: t.id, is_return, sends }
            })
            .collect();
        for cmd in routing_cmds {
            self.send_command(cmd);
        }

        self.send_command(Command::SetBpm(self.project.transport.bpm));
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
        self.send_command(Command::SetMasterDelay(self.project.master_delay));
        self.send_command(Command::SetMasterReverb(self.project.master_reverb));
        self.sync_sequence_to_engine();
        self.sync_audio_clips_to_engine();
        self.sync_clap_plugins_to_engine(ui_time);

        if stop_and_rewind {
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .stop_and_rewind(&mut self.project.transport, cmd_tx);
        }

        self.engine_track_ids = self.project.tracks.iter().map(|t| t.id).collect();
        self.sync_armed_track();
    }

    fn release_all_live_inputs(&mut self) {
        let mut cmds = Vec::new();
        for (_, (track_id, pitch)) in self.qwerty_held.drain() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        if let Some((track_id, pitch)) = self.mouse_held_note.take() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        if let Some((track_id, pitch)) = self.piano_roll.cancel_active_drag() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        for cmd in cmds {
            self.send_command(cmd);
        }
    }

    fn panic_all_notes(&mut self) {
        self.qwerty_held.clear();
        self.mouse_held_note = None;
        let _ = self.piano_roll.cancel_active_drag();
        self.send_command(Command::AllNotesOff);
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool, ui_time: f64) {
        const MAX_ERRORS: usize = 5;
        let msg = msg.into();
        if is_error {
            self.status_errors.retain(|existing| *existing != msg);
            self.status_errors.push(msg);
            let overflow = self.status_errors.len().saturating_sub(MAX_ERRORS);
            self.status_errors.drain(..overflow);
        } else {
            self.status_info = Some((msg, ui_time));
        }
    }

    fn update_dirty_state(&mut self) {
        let was_dirty = self.is_dirty;
        self.is_dirty = self
            .saved_project
            .as_ref()
            .is_none_or(|saved| projects_differ_ignoring_runtime(saved, &self.project));
        if was_dirty && !self.is_dirty { self.clear_recovery(); }
    }

    fn perform_undo(&mut self, ui_time: f64) {
        // Capture plugin state changed since the last snapshot, so redo can restore it.
        self.snapshot_clap_states_into_project();
        if let Some(prev) = self.history.undo(&self.project) {
            let label = daw_core::describe_change(&prev, &self.project);
            self.gesture_in_progress = false;
            self.release_all_live_inputs();
            self.project = prev;
            self.update_dirty_state();
            self.sync_project_to_engine(false, Some(ui_time));
            self.set_status(format!("Undid: {label}"), false, ui_time);
        }
    }

    fn perform_redo(&mut self, ui_time: f64) {
        if let Some(next) = self.history.redo(&self.project) {
            let label = daw_core::describe_change(&self.project, &next);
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
            self.update_dirty_state();
            self.sync_project_to_engine(false, Some(ui_time));
            let verb = if steps < 0 { "Undid" } else { "Redid" };
            let noun = if moved == 1 { "edit" } else { "edits" };
            self.set_status(format!("{verb} {moved} {noun}"), false, ui_time);
        }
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

    /// File > Open Recent: newest first; missing files are shown but can't be opened.
    fn recent_projects_menu(&self, ui: &mut egui::Ui) -> Option<RecentChoice> {
        ui.set_min_width(260.0);
        let mut choice = None;
        for path in &self.recent_projects {
            let name = path
                .file_stem()
                .map_or_else(|| path.display().to_string(), |stem| stem.to_string_lossy().into_owned());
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
        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
            // Undone steps (redo), furthest first, dimmed.
            for (index, label) in redo.iter().enumerate().take(SHOWN).rev() {
                let text = egui::RichText::new(label).color(theme::palette::TEXT_FAINT).italics();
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
                .add(egui::Button::selectable(undo.is_empty(), "Start of history"))
                .on_hover_text("Undo every stored edit")
                .clicked()
                && !undo.is_empty()
            {
                jump = Some(-(undo.len() as isize));
            }
        });
        jump
    }

    fn drain_clap_garbage(&mut self) {
        let mut retired = Vec::new();
        if let Some(ch) = &mut self.channels {
            while ch.monitor_garbage_rx.pop().is_ok() {}
            while let Ok(ClapPluginGarbage::Node(node)) = ch.clap_garbage_rx.pop() {
                retired.push(node);
            }
        }
        for node in retired {
            self.retired_garbage_count += 1;
            let id = node.instance_id();
            let restarting = self.clap_restarting.remove(&id);
            if let Some(mut instance) = self.clap_instances.remove(&id) {
                instance.deactivate_node(node);
                if let Some(slot) = restarting
                    && self
                        .mounted_claps
                        .get(&slot)
                        .is_some_and(|record| record.instance_id == id)
                {
                    self.clap_inactive.push((slot, instance));
                    continue;
                }
            }
            self.mounted_claps.retain(|_, rec| rec.instance_id != id);
        }
    }

    fn service_clap_instances(&mut self) {
        let (Some(host), Some(ch)) = (&self.audio_host, &mut self.channels) else {
            return;
        };
        let mut state_dirty = false;
        for loaded in self.clap_instances.values_mut() {
            loaded.poll_main_thread();
            loaded.poll_editor();
            if loaded.take_params_rescan() { self.clap_param_cache = None; }
            state_dirty |= loaded.take_state_dirty();
        }
        for (&(track_id, role), rec) in &self.mounted_claps {
            if ch.clap_cmd_tx.slots() == 0 {
                break;
            }
            if !self.clap_restarting.contains_key(&rec.instance_id)
                && self
                    .clap_instances
                    .get(&rec.instance_id)
                    .is_some_and(|loaded| loaded.take_restart_requested())
            {
                ch.clap_cmd_tx
                    .push(ClapTrackCommand::SetNode {
                        track_id,
                        role,
                        node: None,
                    })
                    .expect("reserved a command slot for the restart");
                self.clap_restarting
                    .insert(rec.instance_id, (track_id, role));
            }
        }

        let mut remaining = Vec::new();
        for (slot, mut loaded) in std::mem::take(&mut self.clap_inactive) {
            let Some(record) = self.mounted_claps.get_mut(&slot) else {
                continue;
            };
            if record.instance_id != loaded.instance_id() {
                continue;
            }
            if ch.clap_cmd_tx.slots() == 0 {
                remaining.push((slot, loaded));
                continue;
            }
            match loaded.reactivate(host.sample_rate, MAX_BLOCK_FRAMES) {
                Ok(mut node) => {
                    node.set_bypassed(record.config.bypassed);
                    let id = loaded.instance_id();
                    ch.clap_cmd_tx
                        .push(ClapTrackCommand::SetNode {
                            track_id: slot.0,
                            role: slot.1,
                            node: Some(node),
                        })
                        .expect("reserved a command slot for the reactivated plug-in");
                    record.instance_id = id;
                    self.clap_instances.insert(id, loaded);
                }
                Err(err) => {
                    self.clap_error =
                        Some(format!("Could not restart {}: {err}", loaded.plugin_name));
                    self.mounted_claps.remove(&slot);
                }
            }
        }
        self.clap_inactive = remaining;
        if state_dirty {
            self.snapshot_clap_states_into_project();
            self.update_dirty_state();
        }
    }

    fn snapshot_clap_states_into_project(&mut self) {
        for track in &mut self.project.tracks {
            let effects = track
                .clap_effects
                .iter_mut()
                .enumerate()
                .map(|(index, cfg)| (ClapPluginRole::Effect(index as u8), cfg));
            for (role, cfg) in track
                .clap_instrument
                .as_mut()
                .map(|cfg| (ClapPluginRole::Instrument, cfg))
                .into_iter()
                .chain(effects)
            {
                if let Some(rec) = self.mounted_claps.get_mut(&(track.id, role))
                    && rec.config.bundle_path == cfg.bundle_path
                    && rec.config.plugin_id == cfg.plugin_id
                    && rec.config.state_blob == cfg.state_blob
                    && let Some(loaded) = self.clap_instances.get_mut(&rec.instance_id)
                    && let Ok(blob) = loaded.save_state()
                    && cfg.state_blob.as_ref() != blob.as_slice() {
                        cfg.state_blob = blob.into();
                        rec.config.state_blob = cfg.state_blob.clone();
                    }
            }
        }
    }

    fn poll_clap_scan(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some(rx) = &self.clap_scan_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(found) => {
                let count = found.len();
                self.discovered_claps = found;
                self.clap_scan_rx = None;
                self.set_status(
                    format!("Scanned CLAP plugins: found {count}"),
                    false,
                    ui_time,
                );
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.clap_scan_rx = None;
            }
        }
    }

    fn draw_clap_rack_section(&mut self, ui: &mut egui::Ui, ui_time: f64) -> bool {
        let Some(track_id) = self.active_track_id() else {
            return false;
        };
        let Some(track) = self.project.track_mut(track_id) else {
            return false;
        };

        ui.separator();
        let mut retry = false;
        let scanning = self.clap_scan_rx.is_some();
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::heading("Plug-ins"));
            if scanning {
                ui.spinner();
                ui.weak("Scanning…");
            } else if ui
                .add(
                    theme::Button::new("Scan")
                        .small()
                        .tooltip("Search the standard CLAP folders for plug-ins"),
                )
                .clicked()
            {
                let (tx, rx) = mpsc::channel();
                self.clap_scan_rx = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send(plugin_worker::scan());
                });
            }
            if self.clap_error.is_some() && ui.add(theme::Button::new("Retry").small()).clicked() {
                retry = true;
            }
        });

        let mut changed = false;
        let mut open_editor: Option<(u64, ClapPluginRole)> = None;
        let mut toggle_window: Option<(u64, String)> = None;
        let track_name = track.name.clone();
        let is_return = track.is_return();
        // The chain is edited as a list of optional slots: each existing effect, plus an
        // empty "add" slot while there is room. Removing or reordering is applied after the
        // loop so plug-in states can be saved first (their slot indices change).
        let effect_count = track.clap_effects.len();
        let mut effect_slots: Vec<Option<ClapPluginConfig>> =
            track.clap_effects.drain(..).map(Some).collect();
        if effect_slots.len() < daw_core::MAX_TRACK_EFFECTS {
            effect_slots.push(None);
        }
        let mut instrument_slot = track.clap_instrument.take();
        let mut chain_edit: Option<(usize, ChainEdit)> = None;
        let instrument = (!is_return).then_some(("Instrument".to_owned(), ClapPluginRole::Instrument, &mut instrument_slot, None));
        let effects = effect_slots.iter_mut().enumerate().map(|(index, slot)| {
            let label = if index < effect_count {
                format!("Insert {}", index + 1)
            } else if effect_count == 0 {
                "Insert Effect".to_owned()
            } else {
                "Add Insert".to_owned()
            };
            (label, ClapPluginRole::Effect(index as u8), slot, Some(index))
        });
        for (label, role, slot, effect_index) in instrument.into_iter().chain(effects) {
            let label = label.as_str();
            ui.horizontal(|ui| {
                theme::caption(ui, label);
                if let Some(index) = effect_index.filter(|&index| index < effect_count) {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        use theme::{Button, Icon, Kind};
                        if ui.add(Button::icon(Icon::Close).small().kind(Kind::Ghost).tooltip("Remove this insert")).clicked() {
                            chain_edit = Some((index, ChainEdit::Remove));
                        }
                        if ui
                            .add_enabled(index + 1 < effect_count, Button::icon(Icon::ChevronDown).small().kind(Kind::Ghost).tooltip("Move later in the chain"))
                            .clicked()
                        {
                            chain_edit = Some((index, ChainEdit::MoveDown));
                        }
                        if ui
                            .add_enabled(index > 0, Button::icon(Icon::ChevronUp).small().kind(Kind::Ghost).tooltip("Move earlier in the chain"))
                            .clicked()
                        {
                            chain_edit = Some((index, ChainEdit::MoveUp));
                        }
                    });
                }
            });
            let current = slot.as_ref().map_or("None", |cfg| {
                if cfg.plugin_name.is_empty() {
                    &cfg.plugin_id
                } else {
                    &cfg.plugin_name
                }
            });
            let mut replacement = None;
            egui::ComboBox::from_id_salt((track_id, role))
                .selected_text(current)
                .width(ui.available_width())
                .truncate()
                .show_ui(ui, |ui| {
                    if ui.selectable_label(slot.is_none(), "None").clicked() && slot.is_some() {
                        replacement = Some(None);
                    }
                    let mut plugins = self
                        .discovered_claps
                        .iter()
                        .filter(|plugin| match role {
                            ClapPluginRole::Instrument => plugin.is_instrument,
                            ClapPluginRole::Effect(_) => plugin.is_effect,
                        })
                        .peekable();
                    if plugins.peek().is_none() {
                        ui.weak("No plugins listed. Use Scan to search the CLAP folders.");
                    }
                    for plugin in plugins {
                        let selected = slot.as_ref().is_some_and(|cfg| {
                            cfg.plugin_id == plugin.id && Path::new(&cfg.bundle_path) == plugin.path
                        });
                        if ui
                            .selectable_label(selected, &plugin.name)
                            .on_hover_text(if daw_engine::clap_host::is_builtin_bundle(&plugin.path) {
                                format!("Built into OverDAW. {}", plugin.description.as_deref().unwrap_or_default())
                            } else {
                                plugin.path.display().to_string()
                            })
                            .clicked()
                            && !selected
                        {
                            replacement = Some(Some(ClapPluginConfig {
                                bundle_path: plugin.path.to_string_lossy().into_owned(),
                                plugin_id: plugin.id.clone(),
                                plugin_name: plugin.name.clone(),
                                ..ClapPluginConfig::default()
                            }));
                        }
                    }
                });
            if let Some(config) = replacement {
                *slot = config;
                changed = true;
            }
            if let Some(cfg) = slot {
                let mounted = self.mounted_claps.contains_key(&(track_id, role));
                let instance_id = self
                    .mounted_claps
                    .get(&(track_id, role))
                    .map(|record| record.instance_id);
                let window = instance_id
                    .and_then(|id| self.clap_instances.get_mut(&id))
                    .map(|loaded| (loaded.has_editor(), loaded.editor_open()));
                ui.horizontal(|ui| {
                    use theme::{Button, Icon, OnStyle, palette};
                    if ui
                        .add(
                            Button::new("Bypass")
                                .small()
                                .toggled(cfg.bypassed, palette::TEXT_MUTED, OnStyle::Tint)
                                .tooltip("Pass audio through without this plug-in"),
                        )
                        .clicked()
                    {
                        cfg.bypassed = !cfg.bypassed;
                        changed = true;
                    }
                    let (has_window, window_open) = window.unwrap_or((false, false));
                    if ui
                        .add_enabled(
                            has_window,
                            Button::new("Plugin Window")
                                .with_icon(Icon::Window)
                                .small()
                                .toggled(window_open, theme::role::ACCENT, OnStyle::Tint),
                        )
                        .on_hover_text("Show or hide the plug-in's own editor window")
                        .on_disabled_hover_text(if mounted {
                            "This plug-in has no editor window; use Parameters… instead"
                        } else {
                            "Audio output must be active to open the plug-in"
                        })
                        .clicked()
                        && let Some(id) = instance_id
                    {
                        let name = if cfg.plugin_name.is_empty() { &cfg.plugin_id } else { &cfg.plugin_name };
                        toggle_window = Some((id, format!("{name} — {track_name} ({label})")));
                    }
                    if ui
                        .add_enabled(mounted, Button::new("Parameters…").small())
                        .on_hover_text("Edit this plug-in's parameters as sliders")
                        .on_disabled_hover_text("Audio output must be active to edit plugin")
                        .clicked()
                    {
                        open_editor = Some((track_id, role));
                    }
                });
            }
        }

        // Put the edited slots back on the track, then apply any remove / reorder.
        if let Some(track) = self.project.track_mut(track_id) {
            let before = slot_plugin_ids(track);
            track.clap_instrument = instrument_slot;
            track.clap_effects = effect_slots.into_iter().flatten().collect();
            // A lane automates one plug-in's parameter: drop it when that plug-in is swapped out.
            let after = slot_plugin_ids(track);
            track
                .param_automation
                .retain(|p| before.get(usize::from(p.slot)) == after.get(usize::from(p.slot)));
        }
        if let Some((index, edit)) = chain_edit {
            self.snapshot_clap_states_into_project();
            if let Some(track) = self.project.track_mut(track_id) {
                let len = track.clap_effects.len();
                // Effect `i` is automation slot `i + 1`.
                let slot = index as u8 + 1;
                match edit {
                    ChainEdit::Remove if index < len => {
                        track.clap_effects.remove(index);
                        track.remap_param_slots(|s| match s.cmp(&slot) {
                            std::cmp::Ordering::Less => Some(s),
                            std::cmp::Ordering::Equal => None,
                            std::cmp::Ordering::Greater => Some(s - 1),
                        });
                    }
                    ChainEdit::MoveUp if index > 0 && index < len => {
                        track.clap_effects.swap(index - 1, index);
                        track.remap_param_slots(|s| Some(if s == slot { s - 1 } else if s == slot - 1 { slot } else { s }));
                    }
                    ChainEdit::MoveDown if index + 1 < len => {
                        track.clap_effects.swap(index, index + 1);
                        track.remap_param_slots(|s| Some(if s == slot { s + 1 } else if s == slot + 1 { slot } else { s }));
                    }
                    _ => {}
                }
                changed = true;
            }
        }
        if let Some(slot) = open_editor {
            self.clap_editor_slot = Some(slot);
        }
        if let Some((id, title)) = toggle_window
            && let Some(loaded) = self.clap_instances.get_mut(&id)
        {
            if loaded.editor_open() {
                loaded.close_editor();
            } else if let Err(err) = loaded.open_editor(&title) {
                let message = format!("{}: {err}", loaded.plugin_name);
                self.clap_error = Some(message.clone());
                self.set_status(message, true, ui_time);
            }
        }
        if changed || retry {
            self.sync_clap_plugins_to_engine(Some(ui_time));
        }
        if changed {
            // Parameter lanes follow their plug-ins through the chain.
            self.sync_sequence_to_engine();
        }
        if let Some(err) = &self.clap_error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        changed
    }

    /// A slim, dismissible strip of tips for new users.
    fn draw_tip_strip(&mut self, ui: &mut egui::Ui) {
        if self.tips_dismissed {
            return;
        }
        let tip = TIPS[self.tip_index % TIPS.len()];
        egui::Frame::new()
            .fill(theme::palette::BG2)
            .stroke(egui::Stroke::new(1.0, theme::role::ACCENT.gamma_multiply(0.35)))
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
                    ui.label(egui::RichText::new(tip).size(12.0).color(theme::palette::TEXT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(theme::Button::icon(theme::Icon::Close).small().kind(theme::Kind::Ghost).tooltip("Hide tips (Help ▸ Show Tips brings them back)"))
                            .clicked()
                        {
                            self.tips_dismissed = true;
                            self.save_settings();
                        }
                        if ui.add(theme::Button::new("All shortcuts (F1)").small().kind(theme::Kind::Ghost)).clicked() {
                            self.show_shortcuts = true;
                        }
                        if ui
                            .add(theme::Button::new(format!("Next tip ({}/{})", self.tip_index % TIPS.len() + 1, TIPS.len())).small().kind(theme::Kind::Ghost))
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
        let key = |k| clipboard::shortcut_text(ctx, k);
        let combo = |mods, k| ctx.format_shortcut(&egui::KeyboardShortcut::new(mods, k));
        let groups: [(&str, Vec<(String, &str)>); 5] = [
            (
                "General",
                vec![
                    ("Space".into(), "Play / stop"),
                    (key(egui::Key::Z), "Undo"),
                    (combo(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::Z), "Redo"),
                    (key(egui::Key::Y), "Redo"),
                    (key(egui::Key::S), "Save"),
                    ("Esc".into(), "Release all notes"),
                    (
                        format!(
                            "{} / {}",
                            ctx.format_shortcut(&egui::gui_zoom::kb_shortcuts::ZOOM_IN_SECONDARY),
                            ctx.format_shortcut(&egui::gui_zoom::kb_shortcuts::ZOOM_OUT)
                        ),
                        "Interface bigger / smaller",
                    ),
                    ("F1".into(), "This list"),
                ],
            ),
            (
                "Arrangement",
                vec![
                    (key(egui::Key::T), "Add track"),
                    (duplicate_track_shortcut(ctx), "Duplicate track"),
                    ("F2".into(), "Rename clip or track"),
                    (key(egui::Key::D), "Duplicate clips"),
                    (key(egui::Key::L), "Loop the selection"),
                    (key(egui::Key::E), "Split at the playhead"),
                    (key(egui::Key::J), "Join selected MIDI clips"),
                    ("← / →".into(), "Previous / next clip"),
                    ("↑ / ↓".into(), "Previous / next track"),
                    ("Alt+← / →".into(), "Nudge clips"),
                    ("M".into(), "Add marker at playhead"),
                    (
                        format!("{} / {}", key(egui::Key::ArrowLeft), key(egui::Key::ArrowRight)),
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
        egui::Window::new("Keyboard Shortcuts")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.columns(3, |cols| {
                    for (index, (title, rows)) in groups.iter().enumerate() {
                        let ui = &mut cols[[0, 1, 1, 2, 2][index]];
                        ui.label(theme::heading(*title));
                        egui::Grid::new(("shortcuts", index))
                            .num_columns(2)
                            .spacing(egui::vec2(12.0, 5.0))
                            .show(ui, |ui| {
                                for (keys, action) in rows {
                                    ui.label(
                                        egui::RichText::new(keys)
                                            .monospace()
                                            .size(12.0)
                                            .color(theme::palette::TEXT),
                                    );
                                    ui.label(
                                        egui::RichText::new(*action)
                                            .size(12.0)
                                            .color(theme::palette::TEXT_MUTED),
                                    );
                                    ui.end_row();
                                }
                            });
                        ui.add_space(10.0);
                    }
                });
            });
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_shortcuts = false;
        }
    }

    fn draw_clap_editor_window(&mut self, ctx: &egui::Context, ui_time: f64) {
        let Some((track_id, role)) = self.clap_editor_slot else {
            return;
        };
        let Some(rec) = self.mounted_claps.get(&(track_id, role)) else {
            self.clap_editor_slot = None;
            return;
        };
        let instance_id = rec.instance_id;
        let plugin_name = if rec.config.plugin_name.is_empty() {
            rec.config.plugin_id.clone()
        } else {
            rec.config.plugin_name.clone()
        };
        let track_name = self
            .project
            .track(track_id)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| format!("Track {track_id}"));
        let role_label = match role {
            ClapPluginRole::Instrument => "Instrument",
            ClapPluginRole::Effect(_) => "Insert Effect",
        };
        const PARAM_REFRESH_SECS: f64 = 0.25;
        let stale = self.clap_param_cache.as_ref().is_none_or(|(id, fetched, _)| {
            // Mid-drag, a fresh read could return the value before the audio thread
            // applied the edit and make the slider jump back.
            *id != instance_id
                || (!self.clap_param_gesture && ui_time - fetched >= PARAM_REFRESH_SECS)
        });
        if stale {
            let fresh = self
                .clap_instances
                .get_mut(&instance_id)
                .map(|loaded| loaded.list_params())
                .unwrap_or_default();
            self.clap_param_cache = Some((instance_id, ui_time, fresh));
        }
        let (fetched_at, mut params) = self
            .clap_param_cache
            .take()
            .map_or((ui_time, Vec::new()), |(_, fetched, params)| (fetched, params));

        let mut open = true;
        let mut bypass_changed = false;
        let mut edited_params: Vec<(u32, f64)> = Vec::new();
        let mut param_held = false;
        let mut automate: Option<daw_core::ParamLane> = None;
        let automation_slot = match role {
            ClapPluginRole::Instrument => 0,
            ClapPluginRole::Effect(i) => i + 1,
        };
        let automated: Vec<(u32, bool)> = self
            .project
            .track(track_id)
            .map(|t| {
                t.param_automation
                    .iter()
                    .filter(|p| p.slot == automation_slot)
                    .map(|p| (p.param_id, p.lane.is_active()))
                    .collect()
            })
            .unwrap_or_default();

        egui::Window::new(format!("{plugin_name} ({track_name} · {role_label})"))
            .id(egui::Id::NULL.with("clap_plugin_editor_window"))
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .max_height((ctx.input(|i| i.content_rect().height()) - 100.0).max(200.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(track) = self.project.track_mut(track_id)
                        && let Some(cfg) = plugin_slot_mut(track, role)
                    {
                        bypass_changed = ui.checkbox(&mut cfg.bypassed, "Bypass").changed();
                    }
                    ui.separator();
                    ui.label("Filter:");
                    ui.text_edit_singleline(&mut self.clap_param_filter);
                });
                ui.separator();

                if params.is_empty() {
                    ui.weak("This CLAP plugin exposes no editable parameters.");
                } else {
                    let needle = self.clap_param_filter.trim().to_ascii_lowercase();
                    egui::ScrollArea::vertical()
                        .id_salt("clap_param_editor_scroll")
                        .show(ui, |ui| {
                            for p in &mut params {
                                if !needle.is_empty()
                                    && !p.name.to_ascii_lowercase().contains(&needle)
                                    && !p.module.to_ascii_lowercase().contains(&needle)
                                {
                                    continue;
                                }
                                let title = if p.module.is_empty() {
                                    p.name.clone()
                                } else {
                                    format!("{} / {}", p.module, p.name)
                                };
                                ui.horizontal(|ui| {
                                    let lane = automated.iter().find(|(id, _)| *id == p.id).map(|(_, active)| *active);
                                    let tip = match lane {
                                        Some(true) => "Automated (Read): show its lane in the arrangement",
                                        Some(false) => "Has an automation lane (Off): show it in the arrangement",
                                        None => "Automate this parameter: adds a lane to the track in the arrangement",
                                    };
                                    let mut auto_btn = theme::Button::icon(theme::Icon::Automation).small().tooltip(tip);
                                    if let Some(active) = lane {
                                        auto_btn = auto_btn.toggled(
                                            true,
                                            egui::Color32::from_rgb(196, 150, 255),
                                            if active { theme::OnStyle::Solid } else { theme::OnStyle::Tint },
                                        );
                                    }
                                    if ui.add_enabled(!p.is_readonly, auto_btn).clicked() {
                                        let mut lane = daw_core::ParamLane {
                                            slot: automation_slot,
                                            param_id: p.id,
                                            name: p.name.clone(),
                                            min: p.min_value,
                                            max: p.max_value,
                                            stepped: p.is_stepped,
                                            lane: daw_core::AutomationLane { enabled: true, points: Vec::new() },
                                        };
                                        let start = lane.normalize(p.value);
                                        lane.lane.insert_point(0, start);
                                        automate = Some(lane);
                                    }
                                    ui.add_sized([140.0, 20.0], egui::Label::new(title).truncate());
                                    let mut val = p.value;
                                    let changed = if p.is_stepped
                                        && (p.min_value - 0.0).abs() < 1e-6
                                        && (p.max_value - 1.0).abs() < 1e-6
                                    {
                                        let mut on = val >= 0.5;
                                        let resp = ui.add_enabled(
                                            !p.is_readonly,
                                            egui::Checkbox::without_text(&mut on),
                                        );
                                        if resp.changed() {
                                            val = if on { 1.0 } else { 0.0 };
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        let mut slider =
                                            egui::Slider::new(&mut val, p.min_value..=p.max_value)
                                                .show_value(false);
                                        if p.is_stepped {
                                            slider = slider.step_by(1.0);
                                        }
                                        let resp = ui.add_enabled(!p.is_readonly, slider);
                                        param_held |= resp.is_pointer_button_down_on();
                                        resp.changed()
                                    };
                                    if changed {
                                        p.value = val;
                                        edited_params.push((p.id, val));
                                    }
                                    ui.label(egui::RichText::new(&p.display).small().monospace());
                                });
                            }
                        });
                }
            });

        if open {
            self.clap_param_cache = Some((instance_id, fetched_at, params));
        } else {
            self.clap_editor_slot = None;
        }
        // This window draws after the frame's undo bookkeeping, so it records its own steps.
        if bypass_changed {
            let mut before = self.project.clone();
            if let Some(track) = before.track_mut(track_id)
                && let Some(cfg) = plugin_slot_mut(track, role)
            {
                cfg.bypassed = !cfg.bypassed;
            }
            self.history.record_snapshot(&before);
            self.sync_clap_plugins_to_engine(Some(ui_time));
            self.update_dirty_state();
        }
        if let Some(new_lane) = automate {
            let before = self.project.clone();
            let mut shown = None;
            let mut full = false;
            if let Some(track) = self.project.track_mut(track_id) {
                if let Some(index) = track.param_lane_index(new_lane.slot, new_lane.param_id) {
                    shown = Some(index);
                } else if track.param_automation.len() < daw_core::MAX_PARAM_LANES {
                    track.param_automation.push(new_lane);
                    shown = Some(track.param_automation.len() - 1);
                } else {
                    full = true;
                }
            }
            if let Some(index) = shown {
                self.timeline
                    .automation_view
                    .insert(track_id, timeline::AutoParam::Plugin(index as u8));
                if self.project != before {
                    self.history.record_snapshot(&before);
                    self.sync_sequence_to_engine();
                    self.update_dirty_state();
                    self.set_status("Automation lane added: click in the lane to add points", false, ui_time);
                }
            } else if full {
                self.set_status(
                    format!("A track can automate at most {} plug-in parameters", daw_core::MAX_PARAM_LANES),
                    true,
                    ui_time,
                );
            }
        }
        if (param_held || !edited_params.is_empty()) && !self.clap_param_gesture {
                // The project still holds the pre-edit state; refresh it from the plugin
                // first so undo returns to exactly what was heard.
                self.snapshot_clap_states_into_project();
                self.history.record_snapshot(&self.project);
        }
        if !edited_params.is_empty() {
            if let Some(ch) = &mut self.channels {
                for (param_id, value) in edited_params {
                    let _ = ch.clap_cmd_tx.push(ClapTrackCommand::SetParam {
                        track_id,
                        role,
                        param_id,
                        value,
                    });
                }
            }
            self.is_dirty = true;
        }
        self.clap_param_gesture = param_held;
    }

    fn sync_clap_plugins_to_engine(&mut self, ui_time: Option<f64>) {
        self.drain_clap_garbage();
        self.clap_sync_pending = false;
        let (Some(host), Some(ch)) = (&self.audio_host, &mut self.channels) else {
            return;
        };

        let mut desired = HashMap::new();
        for track in &self.project.tracks {
            if let Some(cfg) = &track.clap_instrument {
                desired.insert((track.id, ClapPluginRole::Instrument), cfg);
            }
            for (index, cfg) in track.clap_effects.iter().take(daw_core::MAX_TRACK_EFFECTS).enumerate() {
                desired.insert((track.id, ClapPluginRole::Effect(index as u8)), cfg);
            }
        }

        // Allow one command per existing and desired slot. The audio thread only frees slots.
        if ch.clap_cmd_tx.slots() < self.mounted_claps.len() + desired.len() {
            self.clap_sync_pending = true;
            return;
        }
        let mut send = |cmd| {
            ch.clap_cmd_tx
                .push(cmd)
                .expect("reserved space for CLAP sync")
        };

        self.mounted_claps.retain(|&(track_id, role), _| {
            if desired.contains_key(&(track_id, role)) {
                return true;
            }
            send(ClapTrackCommand::SetNode {
                track_id,
                role,
                node: None,
            });
            false
        });

        let mut first_err: Option<String> = None;
        for ((track_id, role), cfg) in desired {
            let key = (track_id, role);
            if let Some(rec) = self.mounted_claps.get_mut(&key)
                && rec.config.bundle_path == cfg.bundle_path
                && rec.config.plugin_id == cfg.plugin_id
                && (rec.config.state_blob == cfg.state_blob || (!cfg.state_blob.is_empty() &&
                    self.clap_instances.get_mut(&rec.instance_id).is_some_and(|instance| instance.load_state(&cfg.state_blob).is_ok())))
            {
                rec.config.state_blob = cfg.state_blob.clone();
                if rec.config.bypassed != cfg.bypassed {
                    send(ClapTrackCommand::SetBypassed {
                        track_id,
                        role,
                        bypassed: cfg.bypassed,
                    });
                    rec.config.bypassed = cfg.bypassed;
                }
                continue;
            }

            let state_opt = (!cfg.state_blob.is_empty()).then_some(cfg.state_blob.as_ref());
            match LoadedClapPlugin::load_from_path(
                Path::new(&cfg.bundle_path),
                &cfg.plugin_id,
                &cfg.plugin_name,
                role,
                host.sample_rate,
                MAX_BLOCK_FRAMES,
                state_opt,
            ) {
                Ok((loaded, mut node)) => {
                    node.set_bypassed(cfg.bypassed);
                    let instance_id = loaded.instance_id();
                    send(ClapTrackCommand::SetNode {
                        track_id,
                        role,
                        node: Some(node),
                    });
                    self.clap_instances.insert(instance_id, loaded);
                    self.mounted_claps.insert(
                        key,
                        MountedClapRecord {
                            instance_id,
                            config: cfg.clone(),
                        },
                    );
                }
                Err(err) => {
                    first_err
                        .get_or_insert_with(|| format!("Could not load {}: {err}", cfg.plugin_id));
                    if self.mounted_claps.remove(&key).is_some() {
                        send(ClapTrackCommand::SetNode {
                            track_id,
                            role,
                            node: None,
                        });
                    }
                }
            }
        }

        if let Some(err) = first_err {
            self.clap_error = Some(err.clone());
            if let Some(t) = ui_time {
                self.set_status(err, true, t);
            }
        } else {
            self.clap_error = None;
        }
    }

    fn drain_engine_queues(&mut self, dt_secs: f32) {
        self.drain_clap_garbage();
        self.service_clap_instances();

        let (snap, retired_now) = {
            let Some(ch) = &mut self.channels else {
                return;
            };
            ch.cmd_tx.flush();

            let mut retired = 0_u64;
            while let Ok(garbage) = ch.garbage_rx.pop() {
                drop(garbage);
                retired += 1;
            }

            let snap = ch.telemetry.read_and_reset_peaks();
            (snap, retired)
        };

        self.retired_garbage_count += retired_now;

        let decay = (-dt_secs / 0.12).exp();
        self.meter_peak_left = (self.meter_peak_left * decay).max(snap.peak_left);
        self.meter_peak_right = (self.meter_peak_right * decay).max(snap.peak_right);
        self.master_clipped |= snap.peak_left.max(snap.peak_right) >= 1.0;

        self.mixer.update_track_meters(&snap, dt_secs);
        self.dsp_load = (self.dsp_load * (-dt_secs / 0.8).exp()).max(snap.dsp_load);
        self.overrun_flash = (self.overrun_flash - dt_secs).max(0.0);
        if snap.overruns > self.seen_overruns {
            self.overrun_flash = 3.0;
        }
        self.seen_overruns = snap.overruns;
        self.transport
            .sync_from_telemetry(&snap, &mut self.project.transport);
        self.latest_telemetry = Some(snap);
    }

    fn handle_keyboard_input(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !editor_shortcuts_allowed(ctx)
            || ctx.text_edit_focused()
            || self.files.blocks_editor_keys()
            || self.show_audio_settings
        {
            self.release_all_live_inputs();
            return;
        }

        let Some((active_tid, monitor_input)) = self.live_input_target() else {
            return;
        };

        let mut pending_cmds: Vec<Command> = Vec::new();
        let mut recorded_on: Vec<(u8, u8)> = Vec::new();
        let mut recorded_off: Vec<u8> = Vec::new();
        let mut toggle_play = false;
        let mut panic_all = false;
        let mut undo_requested = false;
        let mut redo_requested = false;
        let mut save_requested = false;
        let mut octave_delta: i8 = 0;
        if self.bottom_tab == BottomTab::Mixer && self.project.tracks.len() < daw_core::MAX_TRACKS
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T)) {
            self.history.record_snapshot(&self.project);
            let (id, cmd) = append_track(&mut self.project);
            self.send_command(cmd);
            self.selected_track_id = Some(id);
            self.selected_clip = None;
            self.update_dirty_state();
        }

        ctx.input_mut(|input| {
            // Check Ctrl/Cmd chords FIRST so Z/Y/S shortcuts never trigger QWERTY piano or octave shifts.
            if input.consume_key(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::Z,
            ) || input.consume_key(egui::Modifiers::COMMAND, egui::Key::Y)
            {
                redo_requested = true;
            } else if input.consume_key(egui::Modifiers::COMMAND, egui::Key::Z) {
                undo_requested = true;
            } else if input.consume_key(egui::Modifiers::COMMAND, egui::Key::S) {
                save_requested = true;
            }

            let no_cmd_mod = !input.modifiers.command
                && !input.modifiers.ctrl
                && !input.modifiers.alt
                && !input.modifiers.mac_cmd;

            if no_cmd_mod
                && input.consume_key(egui::Modifiers::NONE, egui::Key::Space)
            {
                toggle_play = true;
            }
            if input.key_pressed(egui::Key::Escape) {
                panic_all = true;
            }
            if self.computer_keyboard_enabled && no_cmd_mod {
                if input.key_pressed(egui::Key::Z) {
                    octave_delta -= 1;
                }
                if input.key_pressed(egui::Key::X) {
                    octave_delta += 1;
                }
            }

            for &(key, semitone_offset) in QWERTY_PIANO_KEYS {
                if self.computer_keyboard_enabled
                        && no_cmd_mod
                    && input.key_pressed(key)
                    && !self.qwerty_held.contains_key(&key)
                {
                    let pitch = ((i16::from(self.base_octave) + 1) * 12
                        + i16::from(semitone_offset))
                    .clamp(0, 127) as u8;
                    self.qwerty_held.insert(key, (active_tid, pitch));
                    recorded_on.push((pitch, 105));
                    if monitor_input {
                        pending_cmds.push(Command::NoteOn {
                            track_id: active_tid,
                            pitch,
                            velocity: 105,
                        });
                    }
                }
                if input.key_released(key)
                    && let Some((tid, pitch)) = self.qwerty_held.remove(&key)
                {
                    recorded_off.push(pitch);
                    pending_cmds.push(Command::NoteOff {
                        track_id: tid,
                        pitch,
                    });
                }
            }
        });

        let now_ns = monotonic_ns();
        for (pitch, vel) in recorded_on {
            self.record_note_on(pitch, vel, now_ns);
        }
        for pitch in recorded_off {
            self.record_note_off(pitch, now_ns);
        }
        if octave_delta != 0 {
            self.base_octave = (self.base_octave + octave_delta).clamp(1, 7);
        }
        if toggle_play {
            if self.record_session.is_some() {
                let before = self.project.clone();
                if self.finish_recording(ui_time, true) {
                    self.history.record_snapshot(&before);
                    self.update_dirty_state();
                }
            } else {
                let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                self.transport
                    .toggle_play(&mut self.project.transport, cmd_tx);
            }
        }
        if panic_all {
            self.panic_all_notes();
        } else {
            for cmd in pending_cmds {
                self.send_command(cmd);
            }
        }
        if undo_requested {
            self.perform_undo(ui_time);
        } else if redo_requested {
            self.perform_redo(ui_time);
        }
        if save_requested {
            self.save_project_or_pick(false, ui_time);
        }
    }

    fn draw_track_inspector(
        &mut self,
        ui: &mut egui::Ui,
        ui_time: f64,
        gesture_active: &mut bool,
        discrete_edited: &mut bool,
    ) {
        egui::ScrollArea::vertical()
            .id_salt("synth_panel_scroll")
            .show(ui, |ui| {
                let mut pending_cmds = Vec::new();
                let mut synth_gesture = false;
                let mut synth_discrete = false;
                let mut arm_request: Option<(u64, bool)> = None;

                let inspector_returns: Vec<(u64, String)> =
                    self.project.tracks.iter().filter(|t| t.is_return()).map(|t| (t.id, t.name.clone())).collect();
                if let Some(track) = self.active_track_mut() {
                    let tid = track.id;
                    ui.horizontal(|ui| {
                        let (dot, dot_resp) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::click());
                        let dot_resp = dot_resp.on_hover_text("Track color: click to change");
                        dot_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, "Track color")
                        });
                        ui.painter().circle_filled(
                            dot.center(),
                            if dot_resp.hovered() { 6.0 } else { 5.0 },
                            track_accent_color(track),
                        );
                        egui::Popup::menu(&dot_resp).show(|ui| {
                            if let Some(color) = color_swatches(ui, track.color) {
                                track.color = Some(color);
                                synth_discrete = true;
                                ui.close();
                            }
                        });
                        let rename_resp = ui.add(
                            egui::TextEdit::singleline(&mut track.name)
                                .id_salt(("inspector_track_name", tid))
                                .font(egui::FontId::new(15.0, theme::semibold()))
                                .frame(egui::Frame::NONE)
                                .desired_width(ui.available_width()),
                        ).on_hover_text("Click the track name to rename it");
                        if rename_resp.has_focus() {
                            synth_gesture = true;
                        }
                        if rename_resp.lost_focus() {
                            let trimmed = track.name.trim().to_owned();
                            track.name = if trimmed.is_empty() {
                                format!("Track {tid}")
                            } else {
                                trimmed
                            };
                        }
                    });
                    if track.is_return() {
                        ui.weak("Return track: other tracks feed it through their sends, and its insert effects process the mix.");
                    } else {
                    ui.horizontal_wrapped(|ui| {
                        use theme::{Button, Icon, OnStyle, role};
                        if ui
                            .add(
                                Button::new("Record Arm")
                                    .with_icon(Icon::Record)
                                    .small()
                                    .toggled(track.armed, role::RECORD, OnStyle::Solid)
                                    .tooltip("Record MIDI onto this track (R in the track header)"),
                            )
                            .clicked()
                        {
                            arm_request = Some((tid, !track.armed));
                            synth_discrete = true;
                        }
                        if ui
                            .add(
                                Button::new("Monitor")
                                    .small()
                                    .toggled(track.monitor_input, role::MONITOR, OnStyle::Tint)
                                    .tooltip("Hear live MIDI input through this track (In in the track header)"),
                            )
                            .clicked()
                        {
                            track.monitor_input = !track.monitor_input;
                            synth_discrete = true;
                        }
                    });
                    }
                    ui.add_space(4.0);

                    // Volume and pan, the same as the mixer strip, without leaving Arrange.
                    let vol_auto = track.volume_automation.is_active();
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, if vol_auto { "Vol (Auto)" } else { "Volume" });
                        let value_w = 64.0;
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x).max(48.0);
                        let mut position = mixer::gain_to_fader(track.volume);
                        let slider = mixer::volume_slider(ui, &mut position, false)
                            .on_hover_text(if vol_auto {
                                "Volume is automated (Read) — switch the track's Volume lane to Off to control it here"
                            } else {
                                "Track volume · double-click for 0 dB"
                            });
                        let mut changed = false;
                        if slider.double_clicked() {
                            track.volume = 1.0;
                            changed = true;
                        } else if slider.changed() {
                            track.volume = mixer::fader_to_gain(position);
                            changed = true;
                        }
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        let mut db = mixer::gain_to_db(track.volume);
                        let value = ui
                            .add_sized(
                                [value_w, ui.spacing().interact_size.y],
                                mixer::db_drag_value(&mut db),
                            )
                            .on_hover_text(if vol_auto {
                                "Volume is automated (Read) — drag or type a fallback dB level"
                            } else {
                                "Drag or type a level in dB (\"-inf\" for silence)"
                            });
                        if vol_auto {
                            ui.painter().rect_stroke(
                                value.rect,
                                2.0,
                                egui::Stroke::new(1.0, egui::Color32::from_rgb(255, 196, 96)),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if value.changed() {
                            track.volume = mixer::db_to_gain(db);
                            changed = true;
                        }
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if changed {
                            pending_cmds.push(Command::SetTrackVolume {
                                track_id: tid,
                                volume: track.volume,
                            });
                        }
                    });
                    let pan_auto = track.pan_automation.is_active();
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, if pan_auto { "Pan (Auto)" } else { "Pan" });
                        let value_w = 64.0;
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x).max(48.0);
                        let slider = mixer::pan_slider(ui, &mut track.pan)
                            .on_hover_text(if pan_auto {
                                "Pan is automated (Read) — switch the track's Pan lane to Off to control it here"
                            } else {
                                "Track pan · double-click to center"
                            });
                        let mut changed = slider.changed();
                        if slider.double_clicked() {
                            track.pan = 0.0;
                            changed = true;
                        }
                        track_slider_undo(&slider, &mut synth_gesture, &mut synth_discrete);
                        let mut percent = track.pan * 100.0;
                        let value = ui
                            .add_sized(
                                [value_w, ui.spacing().interact_size.y],
                                mixer::pan_drag_value(&mut percent),
                            )
                            .on_hover_text(if pan_auto {
                                "Pan is automated (Read) — drag or type L40, C, R25 for the fallback value"
                            } else {
                                "Drag or type: L40, C, R25"
                            });
                        if pan_auto {
                            ui.painter().rect_stroke(
                                value.rect,
                                2.0,
                                egui::Stroke::new(1.0, egui::Color32::from_rgb(120, 214, 255)),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if value.changed() {
                            track.pan = (percent / 100.0).clamp(-1.0, 1.0);
                            changed = true;
                        }
                        track_slider_undo(&value, &mut synth_gesture, &mut synth_discrete);
                        if changed {
                            pending_cmds.push(Command::SetTrackPan {
                                track_id: tid,
                                pan: track.pan,
                            });
                        }
                    });
                    ui.add_space(6.0);

                    if !track.is_return() && !inspector_returns.is_empty() {
                        ui.label(theme::heading("Sends"));
                        let mut routing_changed = false;
                        for (return_id, return_name) in &inspector_returns {
                            ui.horizontal(|ui| {
                                theme::caption_fixed(ui, return_name);
                                let value_w = 64.0;
                                ui.spacing_mut().slider_width =
                                    (ui.available_width() - value_w - 2.0 * ui.spacing().item_spacing.x).max(48.0);
                                let mut level = track.send_level(*return_id);
                                let resp = ui
                                    .add(
                                        egui::Slider::new(&mut level, 0.0..=1.0)
                                            .custom_formatter(|v, _| theme::format_unit(v, theme::Unit::Percent))
                                            .custom_parser(|t| theme::parse_unit(t, theme::Unit::Percent)),
                                    )
                                    .on_hover_text(format!("Post-fader send to “{return_name}” · double-click for none"));
                                if resp.double_clicked() {
                                    level = 0.0;
                                }
                                if resp.changed() || resp.double_clicked() {
                                    track.set_send(*return_id, level);
                                    routing_changed = true;
                                }
                                track_slider_undo(&resp, &mut synth_gesture, &mut synth_discrete);
                            });
                        }
                        if routing_changed {
                            let (is_return, sends) = track.routing();
                            pending_cmds.push(Command::SetTrackRouting { track_id: tid, is_return, sends });
                        }
                        ui.add_space(6.0);
                    }

                    let clap_instrument = track
                        .clap_instrument
                        .as_ref()
                        .map(|cfg| if cfg.plugin_name.is_empty() { cfg.plugin_id.clone() } else { cfg.plugin_name.clone() });
                    let header = match &clap_instrument {
                        Some(name) => format!("Built-in Synth (bypassed by {name})"),
                        None => "Built-in Synth".to_owned(),
                    };
                    if !track.is_return() {
                    egui::CollapsingHeader::new(theme::heading(header))
                        .id_salt(("builtin_synth", tid, clap_instrument.is_some()))
                        .default_open(clap_instrument.is_none())
                        .show(ui, |ui| {
                    if clap_instrument.is_some() {
                        ui.weak("The CLAP instrument below plays this track; these settings return if you remove it.");
                        // Still editable, but visibly inactive.
                        ui.multiply_opacity(0.45);
                    }
                    ui.horizontal(|ui| {
                        theme::caption_fixed(ui, "Wave");
                        let mut wave = track.patch.waveform;
                        if theme::segmented(
                            ui,
                            "waveform",
                            &mut wave,
                            &[
                                (Waveform::Sine, Waveform::Sine.label()),
                                (Waveform::Saw, Waveform::Saw.label()),
                                (Waveform::Square, Waveform::Square.label()),
                            ],
                            theme::Size::Small,
                        ) {
                            track.patch.waveform = wave;
                            pending_cmds.push(Command::SetTrackWaveform {
                                track_id: tid,
                                waveform: wave,
                            });
                            synth_discrete = true;
                        }
                    });

                    let gain_resp = theme::param(ui, "Level", &mut track.patch.gain, 0.0..=1.0, theme::Unit::Percent, false);
                    if gain_resp.changed() {
                        pending_cmds.push(Command::SetTrackGain {
                            track_id: tid,
                            gain: track.patch.gain,
                        });
                    }
                    track_slider_undo(&gain_resp, &mut synth_gesture, &mut synth_discrete);

                    ui.add_space(4.0);
                    let mut adsr_dirty = false;
                    let atk_resp = theme::param(ui, "Attack", &mut track.patch.adsr.attack_secs, 0.002..=1.0, theme::Unit::Seconds, true);
                    adsr_dirty |= atk_resp.changed();
                    track_slider_undo(&atk_resp, &mut synth_gesture, &mut synth_discrete);

                    let dec_resp = theme::param(ui, "Decay", &mut track.patch.adsr.decay_secs, 0.005..=2.0, theme::Unit::Seconds, true);
                    adsr_dirty |= dec_resp.changed();
                    track_slider_undo(&dec_resp, &mut synth_gesture, &mut synth_discrete);

                    let sus_resp = theme::param(ui, "Sustain", &mut track.patch.adsr.sustain_level, 0.0..=1.0, theme::Unit::Percent, false);
                    adsr_dirty |= sus_resp.changed();
                    track_slider_undo(&sus_resp, &mut synth_gesture, &mut synth_discrete);

                    let rel_resp = theme::param(ui, "Release", &mut track.patch.adsr.release_secs, 0.005..=2.5, theme::Unit::Seconds, true);
                    adsr_dirty |= rel_resp.changed();
                    track_slider_undo(&rel_resp, &mut synth_gesture, &mut synth_discrete);

                    if adsr_dirty {
                        pending_cmds.push(Command::SetTrackAdsr {
                            track_id: tid,
                            adsr: track.patch.adsr,
                        });
                    }
                        });
                    }

                    ui.separator();
                    let mut filter_dirty = false;
                    ui.horizontal(|ui| {
                        ui.label(theme::heading("Filter"));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    theme::Button::new(if track.filter.enabled { "On" } else { "Off" })
                                        .small()
                                        .min_width(44.0)
                                        .toggled(track.filter.enabled, theme::role::ACCENT, theme::OnStyle::Solid)
                                        .tooltip("Low-pass filter on this track"),
                                )
                                .clicked()
                            {
                                track.filter.enabled = !track.filter.enabled;
                                filter_dirty = true;
                                synth_discrete = true;
                            }
                        });
                    });
                    if !track.filter.enabled {
                        ui.label(
                            egui::RichText::new("Bypassed. Settings are kept and apply when you turn it on.")
                                .size(11.0)
                                .color(theme::palette::TEXT_FAINT),
                        );
                    }
                    let cutoff_resp = theme::param(ui, "Cutoff", &mut track.filter.cutoff_hz, 40.0..=18_000.0, theme::Unit::Hertz, true);
                    filter_dirty |= cutoff_resp.changed();
                    track_slider_undo(&cutoff_resp, &mut synth_gesture, &mut synth_discrete);
                    let res_resp = theme::param(ui, "Resonance", &mut track.filter.resonance, 0.0..=0.9, theme::Unit::Percent, false);
                    filter_dirty |= res_resp.changed();
                    track_slider_undo(&res_resp, &mut synth_gesture, &mut synth_discrete);

                    if filter_dirty {
                        pending_cmds.push(Command::SetTrackFilter {
                            track_id: tid,
                            filter: track.filter,
                        });
                    }
                } else {
                    ui.label("No tracks available.");
                }
                if let Some((track_id, armed)) = arm_request {
                    set_track_armed(&mut self.project, track_id, armed);
                }

                // Master volume and output live in the transport bar (every view) and
                // the mixer; the inspector stays scoped to the selected track.

                for cmd in pending_cmds {
                    self.send_command(cmd);
                }

                if self.draw_clap_rack_section(ui, ui_time) {
                    synth_discrete = true;
                }

                *gesture_active |= synth_gesture;
                *discrete_edited |= synth_discrete;
            });
    }

    fn draw_piano_keyboard(&mut self, ui: &mut egui::Ui) {
        let Some((active_tid, monitor_input)) = self.live_input_target() else {
            return;
        };
        // Same octave the QWERTY keys play; 25 keys from C8 still end below MIDI 127.
        let start_midi = ((i16::from(self.base_octave) + 1) * 12).clamp(0, 127 - 24) as u8;
        let num_semitones = 25_u8;
        let end_midi = start_midi + num_semitones - 1;

        let white_notes: Vec<u8> = (start_midi..=end_midi)
            .filter(|&n| !is_black_key(n))
            .collect();
        let black_notes: Vec<u8> = (start_midi..=end_midi)
            .filter(|&n| is_black_key(n))
            .collect();

        let available = ui.available_size();
        let kb_size = egui::vec2(available.x.max(240.0), available.y.clamp(48.0, 138.0));
        let (rect, response) = ui.allocate_exact_size(kb_size, egui::Sense::click_and_drag());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, "Piano keyboard"));
        let painter = ui.painter_at(rect);

        let white_w = rect.width() / (white_notes.len() as f32);
        let black_w = white_w * 0.62;
        let black_h = rect.height() * 0.62;

        let mut white_rects = Vec::with_capacity(white_notes.len());
        for (i, &midi) in white_notes.iter().enumerate() {
            let x0 = rect.left() + (i as f32) * white_w;
            let key_rect = egui::Rect::from_min_max(
                egui::pos2(x0, rect.top()),
                egui::pos2(x0 + white_w - 1.0, rect.bottom()),
            );
            white_rects.push((midi, key_rect));
        }

        let mut black_rects = Vec::with_capacity(black_notes.len());
        for &midi in &black_notes {
            let prev_white_idx = white_notes.iter().position(|&w| w == midi - 1).unwrap_or(0);
            let center_x = rect.left() + ((prev_white_idx + 1) as f32) * white_w;
            let key_rect = egui::Rect::from_min_max(
                egui::pos2(center_x - black_w * 0.5, rect.top()),
                egui::pos2(center_x + black_w * 0.5, rect.top() + black_h),
            );
            black_rects.push((midi, key_rect));
        }

        let pointer_down = response.is_pointer_button_down_on()
            || (response.dragged() && ui.input(|i| i.pointer.primary_down()));
        let hovered_pitch = if pointer_down {
            ui.input(|i| i.pointer.interact_pos()).and_then(|pos| {
                black_rects
                    .iter()
                    .find(|(_, r)| r.contains(pos))
                    .or_else(|| white_rects.iter().find(|(_, r)| r.contains(pos)))
                    .map(|(midi, _)| *midi)
            })
        } else {
            None
        };

        let next_note = hovered_pitch.map(|p| (active_tid, p));
        if next_note != self.mouse_held_note {
            if let Some((old_tid, old_pitch)) = self.mouse_held_note {
                self.record_note_off(old_pitch, monotonic_ns());
                self.send_command(Command::NoteOff {
                    track_id: old_tid,
                    pitch: old_pitch,
                });
            }
            if let Some((new_tid, new_pitch)) = next_note {
                self.record_note_on(new_pitch, 108, monotonic_ns());
                if monitor_input {
                    self.send_command(Command::NoteOn {
                        track_id: new_tid,
                        pitch: new_pitch,
                        velocity: 108,
                    });
                }
            }
            self.mouse_held_note = next_note;
        }

        let is_pitch_active = |midi: u8| -> bool {
            self.mouse_held_note.is_some_and(|(_, p)| p == midi)
                || self.qwerty_held.values().any(|&(_, p)| p == midi)
        };

        for &(midi, key_rect) in &white_rects {
            let active = is_pitch_active(midi);
            let fill = if active {
                egui::Color32::from_rgb(104, 212, 255)
            } else {
                egui::Color32::from_rgb(238, 241, 246)
            };
            painter.rect_filled(key_rect, 3.0, fill);
            painter.rect_stroke(
                key_rect,
                3.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(70, 78, 92)),
                egui::StrokeKind::Inside,
            );

            if midi % 12 == 0 {
                let oct = (midi / 12) as i8 - 1;
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 10.0),
                    egui::Align2::CENTER_CENTER,
                    format!("C{oct}"),
                    egui::FontId::proportional(11.0),
                    egui::Color32::from_rgb(48, 56, 68),
                );
            }
            if let Some(hint) = qwerty_hint_for_offset(midi.saturating_sub(start_midi)) {
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 25.0),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    egui::FontId::monospace(11.0),
                    egui::Color32::from_rgb(110, 120, 136),
                );
            }
        }

        for &(midi, key_rect) in &black_rects {
            let active = is_pitch_active(midi);
            let fill = if active {
                egui::Color32::from_rgb(66, 178, 238)
            } else {
                egui::Color32::from_rgb(28, 32, 40)
            };
            painter.rect_filled(key_rect, 3.0, fill);
            painter.rect_stroke(
                key_rect,
                3.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(12, 15, 20)),
                egui::StrokeKind::Inside,
            );
            if let Some(hint) = qwerty_hint_for_offset(midi.saturating_sub(start_midi)) {
                painter.text(
                    egui::pos2(key_rect.center().x, key_rect.bottom() - 12.0),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    egui::FontId::monospace(11.0),
                    egui::Color32::from_rgb(200, 210, 224),
                );
            }
        }
    }
}

impl eframe::App for DawApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let dt = ctx.input(|i| i.unstable_dt).clamp(0.0, 0.1);
        let ui_time = ctx.input(|i| i.time);
        self.last_ui_time = ui_time;
        self.drain_engine_queues(dt);
        if self.clap_sync_pending {
            self.sync_clap_plugins_to_engine(None);
        }
        self.poll_file_jobs(ctx, ui_time);
        self.poll_media(ui_time);
        self.poll_clap_scan(ctx, ui_time);
        self.poll_recording(ctx, ui_time);

        if let Some(midi_host) = &self.midi_host {
            let count = midi_host.activity_count();
            if count != self.last_midi_activity_count {
                self.last_midi_activity_count = count;
                self.last_midi_activity_time = Some(ui_time);
            }
        }
        if self
            .status_info
            .as_ref()
            .is_some_and(|(_, set_time)| ui_time - set_time > 5.0)
        {
            self.status_info = None;
        }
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
            .last_midi_activity_time
            .is_some_and(|t| (ui_time - t) < 0.25);
        if self.project.transport.playing
            || active_voices > 0
            || self.meter_peak_left > 1e-4
            || self.meter_peak_right > 1e-4
            || export_running
            || midi_recent
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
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
                    || (compact && self.show_compact_inspector),
            )
        });
        self.sync_selection_bounds();
        self.draw_command_palette(&ctx, ui_time);
        self.handle_keyboard_input(&ctx, ui_time);

        // Undo needs the pre-edit project, but cloning it every frame is costly for big
        // sessions. Edits only come from input, so skip the copy on hover-only frames
        // (idle, playback) and while an already-started drag is just moving.
        let frame_before = (frame_may_edit(&ctx, self.gesture_in_progress) || self.timeline.is_renaming() || self.project_title_draft.is_some())
            .then(|| self.project.clone());
        let mut frame_gesture_active = false;
        let mut frame_discrete_edited = false;
        let mut skip_frame_undo = false;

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
                            skip_frame_undo = true;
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
                                skip_frame_undo = true;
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
                            skip_frame_undo = true;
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
                        ui.separator();
                        if item(ui, "Import MIDI…", None) {
                            ui.close();
                            self.files.picker = Some(FilePicker::ImportMidi);
                        }
                        if item(ui, "Import Audio…", None) {
                            ui.close();
                            self.files.picker = Some(FilePicker::ImportAudio);
                        }
                        if item(ui, "Export MIDI…", None) {
                            ui.close();
                            self.files.picker = Some(FilePicker::ExportMidi);
                        }
                        if item(ui, "Export WAV…", None) {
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
                            skip_frame_undo = true;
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
                            skip_frame_undo = true;
                        }
                        let history_jump = ui
                            .menu_button("History", |ui| self.history_menu(ui))
                            .inner
                            .flatten();
                        if let Some(steps) = history_jump {
                            ui.close();
                            self.jump_history(steps, ui_time);
                            skip_frame_undo = true;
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
                        if item(ui, "Zoom In", Some(ctx.format_shortcut(&egui::gui_zoom::kb_shortcuts::ZOOM_IN_SECONDARY))) {
                            egui::gui_zoom::zoom_in(&ctx);
                        }
                        if item(ui, "Zoom Out", Some(ctx.format_shortcut(&egui::gui_zoom::kb_shortcuts::ZOOM_OUT))) {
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

                    ui.add_space(10.0);
                    if let Some(draft) = &mut self.project_title_draft {
                        let edit = ui.add(egui::TextEdit::singleline(draft).desired_width(130.0));
                        if !edit.has_focus() && !edit.lost_focus() { edit.request_focus(); }
                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            self.project_title_draft = None;
                        } else if edit.lost_focus() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            let name = draft.trim();
                            if !name.is_empty() && self.project.name != name {
                                self.project.name = name.to_owned();
                                frame_discrete_edited = true;
                            }
                            self.project_title_draft = None;
                        }
                    } else if ui.button(&self.project.name).on_hover_text("Rename project").clicked() {
                        self.project_title_draft = Some(self.project.name.clone());
                    }
                    if self.is_dirty {
                        let save_hint = format!(
                            "Unsaved changes. Click to save ({}).",
                            shortcut(&ctx, egui::Key::S)
                        );
                        if ui
                            .add(
                                egui::Label::new(
                                    egui::RichText::new("Unsaved · Ctrl+S")
                                        .size(11.0)
                                        .color(theme::role::SOLO),
                                )
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(save_hint)
                            .clicked()
                        {
                            self.save_project_or_pick(false, ui_time);
                        }
                    } else if self.current_project_path.is_some() { ui.weak("Saved"); }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        use theme::{Button, Icon, OnStyle, palette, role};
                        let online = self.audio_host.is_some();
                        if ui
                            .add(
                                Button::new(if online {
                                    "Audio & MIDI"
                                } else {
                                    "Audio Offline"
                                })
                                .small()
                                .toggled(self.show_audio_settings, role::ACCENT, OnStyle::Tint)
                                .tooltip("Audio output and MIDI input settings"),
                            )
                            .clicked()
                        {
                            self.show_audio_settings = !self.show_audio_settings;
                        }
                        theme::status_dot(ui, if online { role::ONLINE } else { role::DANGER });
                        if ui
                            .add(
                                Button::primary("Export").small()
                                    .tooltip("Render the song to a WAV file"),
                            )
                            .clicked()
                        {
                            self.files.export.open = !self.files.export.open;
                        }
                        ui.add_space(6.0);
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(1.0, 16.0), egui::Sense::hover());
                        ui.painter().rect_filled(rect, 0.0, palette::BORDER);
                        ui.add_space(6.0);
                        if ui
                            .add(
                                Button::new("Keyboard")
                                    .small()
                                    .toggled(self.show_keyboard_panel, role::ACCENT, OnStyle::Tint)
                                    .tooltip("Show the on-screen keyboard"),
                            )
                            .clicked()
                        {
                            self.show_keyboard_panel = !self.show_keyboard_panel;
                        }
                        let inspector = if compact {
                            &mut self.show_compact_inspector
                        } else {
                            &mut self.show_synth_panel
                        };
                        if ui
                            .add(
                                Button::new("Inspector")
                                    .small()
                                    .toggled(*inspector, role::ACCENT, OnStyle::Tint)
                                    .tooltip("Show the track inspector"),
                            )
                            .clicked()
                        {
                            *inspector = !*inspector;
                        }
                        let _ = Icon::Window;
                    });
                });

                ui.add_space(5.0);
                let recording = self.is_recording();
                let count_in_beats_left = self.count_in_beats_left(ui_time);
                let count_in_before = self.count_in_bars;
                let count_in_flash = self.count_in_flash(ui_time);
                let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
                self.transport.marker_ticks.clear();
                self.transport
                    .marker_ticks
                    .extend(self.project.markers.iter().map(|m| m.tick));
                let previous_bpm = self.project.transport.bpm;
                let transport_out = self.transport.ui(
                    ui,
                    &mut self.project.transport,
                    &self.project.tracks,
                    total_display_bars,
                    self.timeline.viewport_ticks,
                    TransportRecordUi {
                        recording,
                        count_in_beats_left,
                        count_in_bars: &mut self.count_in_bars,
                        record_audio: &mut self.record_audio,
                        monitor_audio: &mut self.monitor_audio,
                        metronome_enabled: &mut self.metronome_enabled,
                        metronome_gain: &mut self.metronome_gain,
                        count_in_flash,
                    },
                    transport::TransportMasterUi {
                        volume: &mut self.project.master_volume,
                        peak_left: self.meter_peak_left,
                        peak_right: self.meter_peak_right,
                        clipped: &mut self.master_clipped,
                    },
                    cmd_tx,
                );
                if previous_bpm != self.project.transport.bpm {
                    let ratio = self.project.transport.bpm / previous_bpm;
                    for clip in self.project.tracks.iter_mut().flat_map(|t| &mut t.audio_clips) {
                        clip.length_ticks = ((clip.length_ticks as f64 * ratio).round() as u64).max(1);
                        clip.fade_in_ticks = (clip.fade_in_ticks as f64 * ratio).round() as u64;
                        clip.fade_out_ticks = (clip.fade_out_ticks as f64 * ratio).round() as u64;
                        clip.clamp_fades();
                    }
                    self.sync_audio_clips_to_engine();
                }
                if transport_out.open_audio_settings {
                    self.show_audio_settings = true;
                }
                if transport_out.metronome_changed {
                    self.send_metronome_params();
                }
                if transport_out.metronome_changed || count_in_before != self.count_in_bars {
                    self.save_settings();
                }
                if transport_out.record_toggled {
                    if self.record_session.is_some() {
                        if self.finish_recording(ui_time, true) {
                            frame_discrete_edited = true;
                        }
                    } else {
                        self.start_recording(ui_time);
                    }
                }
                if transport_out.stopped {
                    if self.record_session.is_some() && self.finish_recording(ui_time, true) {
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
                frame_gesture_active |= transport_out.gesture_active;
                frame_discrete_edited |= transport_out.discrete_edited;
            });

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
                    let message = self.status_errors.last().cloned().or_else(|| self.status_info.as_ref().map(|entry| entry.0.clone()));
                    if let Some(message) = message {
                        let is_error = !self.status_errors.is_empty();
                        ui.scope(|ui| {
                            ui.spacing_mut().button_padding = egui::vec2(6.0, 0.0);
                            ui.set_max_width((ui.available_width() * 0.6).max(200.0));
                            theme::status_dot(ui, if is_error { role::DANGER } else { role::ACCENT });
                            ui.add(egui::Label::new(egui::RichText::new(&message).size(11.5).color(if is_error { palette::TEXT } else { palette::TEXT_MUTED })).truncate())
                                .on_hover_text(&message);
                            if message.starts_with("Exported ") && ui.small_button("Show in Folder").clicked() { self.show_export_folder(ui_time); }
                            if message.starts_with("Deleted ") && self.history.can_undo() && ui.small_button("Undo").clicked() { self.perform_undo(ui_time); }
                            if message.contains("missing") && ui.small_button("Locate…").clicked() { self.files.show_missing_media = true; }
                            if self.audio_host.is_none() && ui.small_button("Set Up Audio").clicked() { self.show_audio_settings = true; }
                            if ui.small_button("×").on_hover_text("Dismiss message").clicked() && self.status_errors.pop().is_none() { self.status_info = None; }
                        });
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
                        ui.add(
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
                        if self.audio_host.is_some() {
                            ui.add_space(10.0);
                            let overloads = self.seen_overruns.saturating_sub(self.overrun_baseline);
                            if dsp_meter(ui, self.dsp_load, overloads, self.overrun_flash > 0.0).clicked() {
                                self.overrun_baseline = self.seen_overruns;
                            }
                        }
                        if self.live_input.is_some() {
                            ui.add_space(10.0);
                            input_meter(ui, self.input_level);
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

        if self.show_compact_inspector && compact {
            let mut open = true;
            egui::Window::new("Track Inspector")
                .open(&mut open)
                .collapsible(false)
                .default_width(245.0)
                .max_height((ctx.input(|i| i.content_rect().height()) - 110.0).max(180.0))
                .show(&ctx, |ui| {
                    self.draw_track_inspector(
                        ui,
                        ui_time,
                        &mut frame_gesture_active,
                        &mut frame_discrete_edited,
                    );
                });
            self.show_compact_inspector = open;
        } else if !compact {
            let mut open = self.show_synth_panel;
            let shown = egui::Panel::left("synth_panel")
                .default_size(self.inspector_width)
                .min_size(240.0)
                .max_size(420.0)
                .frame(
                    egui::Frame::side_top_panel(ui.style())
                        .inner_margin(egui::Margin::symmetric(10, 8)),
                )
                .show_collapsible(ui, &mut open, |ui| {
                    self.draw_track_inspector(
                        ui,
                        ui_time,
                        &mut frame_gesture_active,
                        &mut frame_discrete_edited,
                    );
                });
            // Remember the width the user drags to (not the open/close animation).
            if open
                && self.show_synth_panel
                && let Some(shown) = shown
            {
                let width = shown.response.rect.width().round();
                if (240.0..=420.0).contains(&width) {
                    self.inspector_width = width;
                }
            }
            self.show_synth_panel = open;
        }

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
            // Tips are about arranging and editing; the mixer gets the full height.
            if self.bottom_tab != BottomTab::Mixer {
                self.draw_tip_strip(ui);
            }
            let previous_tab = self.bottom_tab;
            theme::tabs(
                ui,
                &mut self.bottom_tab,
                &[(BottomTab::PianoRoll, "Arrange"), (BottomTab::Mixer, "Mixer")],
            );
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
            let fit_h = 112.0 + rows * self.timeline.row_height();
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
                    audio_clips_dirty = t_out.audio_clips_dirty;
                    open_audio_modal = t_out.open_audio_import_modal;
                    timeline_seek = t_out.seek_tick;
                    timeline_cmds = t_out.commands;
                    deleted_track_id = t_out.deleted_track_id;
                    duplicated_track_id = t_out.duplicate_track_id;
                    if t_out.open_clip_editor {
                        self.editor_focus = EditorFocus::PianoRoll;
                        ui.ctx().memory_mut(|m| m.stop_text_input());
                    }
                    if let Some(path) = t_out.relink_path {
                        self.files.picker = Some(FilePicker::RelinkAudio(path));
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
            }

            if open_audio_modal {
                self.files.picker = Some(FilePicker::ImportAudio);
            }
            if let Some(message) = timeline_status {
                self.set_status(message, false, ui_time);
            }

            for cmd in timeline_cmds {
                if let Command::UpsertTrack { track_id, .. } = cmd
                    && !self.engine_track_ids.contains(&track_id)
                {
                    self.engine_track_ids.push(track_id);
                }
                self.send_command(cmd);
            }

            if let Some(id) = duplicated_track_id {
                self.duplicate_track(id, ui_time);
                frame_discrete_edited = true;
            }
            if let Some(del_tid) = deleted_track_id
                && self.record_session.as_ref().is_some_and(|session| session.track_id == del_tid)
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
                self.engine_track_ids.retain(|&id| id != del_tid);
                self.timeline.clear_track_ui_state(del_tid);
                self.sync_selection_bounds();
                timeline_dirty = true;
                audio_clips_dirty = true;
                frame_discrete_edited = true;
            }

            if let Some(tick) = timeline_seek {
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
                        let sig = self.project.transport.time_signature;
                        let bpm = self.project.transport.bpm;
                        let mut retry_load_path: Option<PathBuf> = None;
                        let mut delete_audio_clip = false;

                        if let (
                            Some(track_name),
                            Some((
                                ac_name,
                                file_path,
                                start_tick,
                                length_ticks,
                                offset_secs,
                                current_gain,
                            )),
                        ) = (
                            self.project.track(tid).map(|t| t.name.clone()),
                            self.project.audio_clip(tid, ac_id).map(|ac| {
                                (
                                    ac.name.clone(),
                                    ac.file_path.clone(),
                                    ac.start_tick,
                                    ac.length_ticks,
                                    ac.offset_secs,
                                    ac.gain,
                                )
                            }),
                        ) {
                            let mut gain_val = current_gain;
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(format!("Audio Clip — {track_name} / {ac_name}"));
                                ui.separator();
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Start: {}  |  Len: {} ticks",
                                        tick_to_musical_position(start_tick, sig),
                                        length_ticks
                                    ))
                                    .small()
                                    .monospace(),
                                );
                                ui.separator();
                                let gain_resp = ui.add(
                                    egui::Slider::new(&mut gain_val, 0.0..=2.0)
                                        .fixed_decimals(2)
                                        .text("Clip Gain"),
                                );
                                if gain_resp.changed()
                                    && self.project.set_audio_clip_gain(tid, ac_id, gain_val)
                                {
                                    audio_clips_dirty = true;
                                }
                                track_slider_undo(
                                    &gain_resp,
                                    &mut frame_gesture_active,
                                    &mut frame_discrete_edited,
                                );

                                ui.separator();
                                if ui.add(theme::Button::danger("Delete Clip").small()).clicked() {
                                    delete_audio_clip = true;
                                }
                            });

                            let source = Path::new(&file_path);
                            let buffer = self.audio_cache.get_cached(source);
                            let failure = self.audio_cache.cached_failure(source);
                            ui.horizontal_wrapped(|ui| {
                                if buffer.is_none() {
                                    if ui.add(theme::Button::new("Locate File…").small()).clicked() {
                                        self.files.picker = Some(FilePicker::RelinkAudio(source.to_path_buf()));
                                    }
                                    if failure.is_some() && ui.add(theme::Button::new("Retry").small()).clicked() {
                                        retry_load_path = Some(source.to_path_buf());
                                    }
                                    if failure.is_some() {
                                        ui.colored_label(ui.visuals().error_fg_color, "Source audio unavailable");
                                    } else {
                                        ui.weak("Loading audio…");
                                    }
                                } else if let Some(buf) = &buffer {
                                    ui.label(format!("{} Hz stereo · {:.2} s", buf.sample_rate, buf.duration_secs()));
                                }
                            });
                            ui.collapsing(crate::project_files::media_name(source), |ui| {
                                ui.label(&file_path);
                                if let Some(error) = failure {
                                    ui.colored_label(ui.visuals().error_fg_color, error);
                                }
                            });

                            ui.add_space(6.0);
                            let preview_size = egui::vec2(ui.available_width(), ui.available_height().clamp(24.0, 110.0));
                            let (wave_rect, _) =
                                ui.allocate_exact_size(preview_size, egui::Sense::hover());
                            let wp = ui.painter_at(wave_rect);
                            wp.rect_filled(wave_rect, 4.0, egui::Color32::from_rgb(20, 26, 32));
                            wp.rect_stroke(
                                wave_rect,
                                4.0,
                                egui::Stroke::new(1.0, egui::Color32::from_rgb(56, 84, 92)),
                                egui::StrokeKind::Inside,
                            );

                            if let Some(buf) = self.audio_cache.get_cached(Path::new(&file_path)) {
                                let full_secs = buf.duration_secs().max(1e-6);
                                let clip_secs =
                                    (length_ticks as f64 / f64::from(PPQ)) * (60.0 / bpm.max(1.0));
                                let start_frac = (offset_secs / full_secs).clamp(0.0, 1.0);
                                let span_frac = (clip_secs / full_secs).max(0.0);
                                draw_waveform_peaks(
                                    &wp,
                                    wave_rect.shrink(6.0),
                                    &buf.peaks,
                                    start_frac,
                                    span_frac,
                                    gain_val,
                                    egui::Color32::from_rgb(138, 246, 222),
                                );
                            }
                        }

                        if delete_audio_clip && self.project.delete_audio_clip(tid, ac_id) {
                            self.selected_clip = first_selected_clip(&self.project, Some(tid));
                            audio_clips_dirty = true;
                            frame_discrete_edited = true;
                        }
                        if let Some(retry_path) = retry_load_path {
                            self.relink_audio(retry_path.clone(), retry_path);
                        }

                        if timeline_dirty {
                            self.sync_sequence_to_engine();
                        }
                        if audio_clips_dirty {
                            self.sync_audio_clips_to_engine();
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
                                    skip_frame_undo = true;
                                }
                            });
                        });
                        if timeline_dirty {
                            self.sync_sequence_to_engine();
                        }
                        if audio_clips_dirty {
                            self.sync_audio_clips_to_engine();
                        }
                    } else {
                        let p_out = self.piano_roll.ui(
                            ui,
                            &mut self.project,
                            self.selected_track_id,
                            midi_clip_id,
                            &mut self.editor_focus,
                            self.transport.playhead_tick,
                        );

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
                            self.set_status(message, false, ui_time);
                        }
                        if let Some(tick) = p_out.seek_tick {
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
                            self.sync_sequence_to_engine();
                        }
                        if audio_clips_dirty {
                            self.sync_audio_clips_to_engine();
                        }
                    }
                }
                BottomTab::Mixer => {
                    if timeline_dirty {
                        self.sync_sequence_to_engine();
                    }
                    if audio_clips_dirty {
                        self.sync_audio_clips_to_engine();
                    }
                    let m_out = self.mixer.ui(
                        ui,
                        &mut self.project,
                        &mut self.selected_track_id,
                        compact,
                    );
                    for cmd in m_out.commands {
                        self.send_command(cmd);
                    }
                    if let Some(id) = m_out.duplicate_track_id {
                        self.duplicate_track(id, ui_time);
                        frame_discrete_edited = true;
                    }
                    if let Some(delay) = m_out.add_return {
                        self.add_return(delay, ui_time);
                        frame_discrete_edited = true;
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

        if !skip_frame_undo {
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
        }

        self.draw_audio_settings(&ctx, ui_time);
        self.draw_clap_editor_window(&ctx, ui_time);
        self.draw_shortcuts_window(&ctx);
        if self.capture.as_ref().is_some_and(capture::Capture::stop_recording_now) {
            let before = self.project.clone();
            if self.finish_recording(ui_time, true) {
                self.history.record_snapshot(&before);
                self.update_dirty_state();
            }
        }
        if let Some(capture) = &mut self.capture {
            capture.tick(&ctx);
        }
        self.handle_dropped_files(&ctx, ui_time);
        self.show_file_workflows(&ctx, frame, ui_time);
    }
}

/// Arms or disarms a track. Recording and live input go to a single track, so arming
/// one disarms the rest: what is lit red is exactly what records.
pub(crate) fn set_track_armed(project: &mut Project, track_id: u64, armed: bool) {
    // Return tracks have no input to record.
    let armed = armed && project.track(track_id).is_some_and(|t| !t.is_return());
    for track in &mut project.tracks {
        if track.id == track_id {
            track.armed = armed;
        } else if armed {
            track.armed = false;
        }
    }
}

/// Keeps at most one armed track (projects saved by older builds could arm several).
pub(crate) fn normalize_armed_tracks(project: &mut Project) {
    let mut seen = false;
    for track in &mut project.tracks {
        if track.armed {
            track.armed = !seen;
            seen = true;
        }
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

/// Status-bar audio input level while recording audio or testing the input.
fn input_meter(ui: &mut egui::Ui, peak: f32) {
    use theme::{palette, role};
    let (rect, response) = ui.allocate_exact_size(egui::vec2(84.0, 16.0), egui::Sense::hover());
    let db = 20.0 * peak.max(1e-6).log10();
    response.on_hover_text(format!("Audio input peak {db:.1} dBFS"));
    let painter = ui.painter();
    let y = rect.center().y;
    painter.text(egui::pos2(rect.left(), y), egui::Align2::LEFT_CENTER, "IN", egui::FontId::proportional(10.5), palette::TEXT_FAINT);
    let bar = egui::Rect::from_min_size(egui::pos2(rect.left() + 18.0, y - 3.0), egui::vec2(62.0, 6.0));
    painter.rect_filled(bar, 2.0, palette::BG3);
    // −60..0 dBFS across the bar.
    let fill = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let color = if peak >= 0.99 { role::DANGER } else if db > -6.0 { role::SOLO } else { role::ONLINE };
    painter.rect_filled(egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * fill, bar.height())), 2.0, color);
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
            format!("Audio engine load {:.0} percent, {overloads} overloads", load * 100.0),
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
    let bar = egui::Rect::from_min_size(egui::pos2(rect.left() + 26.0, y - 3.0), egui::vec2(28.0, 6.0));
    painter.rect_filled(bar, 2.0, palette::BG3);
    let color = if load >= 0.9 {
        role::DANGER
    } else if load >= 0.7 {
        role::SOLO
    } else {
        role::ONLINE
    };
    painter.rect_filled(
        egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * load.clamp(0.0, 1.0), bar.height())),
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

pub(crate) fn track_accent_color(track: &daw_core::Track) -> egui::Color32 {
    TRACK_PALETTE[usize::from(track.color.unwrap_or(0)) % TRACK_PALETTE.len()].0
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
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, chosen, *name));
            let painter = ui.painter();
            painter.rect_filled(rect.shrink(if resp.hovered() { 0.0 } else { 1.5 }), 4.0, *color);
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
            cmds.push(Command::SetTrackMute { track_id: t.id, muted });
        }
    }
    cmds
}

/// Solo button: toggles `track_id`; with Alt, solos only this track (or clears every
/// solo when it already was the only one).
pub(crate) fn click_solo(project: &mut Project, track_id: u64, alt: bool) -> Vec<Command> {
    let only_this = project.tracks.iter().all(|t| t.solo == (t.id == track_id));
    let mut cmds = Vec::new();
    for t in &mut project.tracks {
        let solo = if alt {
            t.id == track_id && !only_this
        } else if t.id == track_id {
            !t.solo
        } else {
            continue;
        };
        if t.solo != solo {
            t.solo = solo;
            cmds.push(Command::SetTrackSolo { track_id: t.id, solo });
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

/// Maps a [`monotonic_ns`] timestamp to the song tick heard at that moment, or `None`
/// when the transport isn't playing.
fn heard_tick(t: &TelemetrySnapshot, at_ns: u64) -> Option<u64> {
    if !t.playing || t.published_at_ns == 0 {
        return None;
    }
    let rate = f64::from(t.sample_rate.max(1));
    let elapsed_secs = (at_ns as f64 - t.published_at_ns as f64) / 1e9;
    let heard = t.playhead_sample as f64 + elapsed_secs * rate - f64::from(t.block_frames);
    Some(sample_to_tick(heard.max(0.0) as u64, t.bpm, t.sample_rate))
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
                egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_) | egui::Event::PointerGone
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

/// Plug-in id in each automation slot (instrument, then each insert).
fn slot_plugin_ids(track: &daw_core::Track) -> Vec<Option<String>> {
    std::iter::once(track.clap_instrument.as_ref())
        .chain((0..daw_core::MAX_TRACK_EFFECTS).map(|i| track.clap_effects.get(i)))
        .map(|cfg| cfg.map(|c| c.plugin_id.clone()))
        .collect()
}

/// Display name of a CLAP plug-in (its name, else its id).
pub(crate) fn plugin_label(cfg: &daw_core::ClapPluginConfig) -> &str {
    if cfg.plugin_name.is_empty() {
        &cfg.plugin_id
    } else {
        &cfg.plugin_name
    }
}

fn track_slider_undo(resp: &egui::Response, gesture_active: &mut bool, discrete_edited: &mut bool) {
    if resp.drag_started() || resp.dragged() || resp.is_pointer_button_down_on() {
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

fn projects_differ_ignoring_runtime(a: &Project, b: &Project) -> bool {
    a.name != b.name
        || a.tracks != b.tracks
        || a.next_id != b.next_id
        || a.master_volume != b.master_volume
        || a.master_delay != b.master_delay
        || a.markers != b.markers
        || a.transport.bpm != b.transport.bpm
        || a.transport.loop_region != b.transport.loop_region
        || a.transport.time_signature != b.transport.time_signature
}

fn first_selected_clip(project: &Project, track_id: Option<u64>) -> Option<SelectedClip> {
    let tid = track_id?;
    let track = project.track(tid)?;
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
        .flat_map(|t| t.audio_clips.iter())
        .map(|c| c.start_tick.saturating_add(c.length_ticks))
        .max()
        .unwrap_or(0);
    let max_tick = max_midi_end
        .max(max_audio_end)
        .max(project.transport.loop_region.end_tick);
    (max_tick.div_ceil(bar_ticks) as u32).max(4)
}

const fn is_black_key(midi: u8) -> bool {
    matches!(midi % 12, 1 | 3 | 6 | 8 | 10)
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

const QWERTY_PIANO_KEYS: &[(egui::Key, u8)] = &[
    (egui::Key::A, 0),
    (egui::Key::W, 1),
    (egui::Key::S, 2),
    (egui::Key::E, 3),
    (egui::Key::D, 4),
    (egui::Key::F, 5),
    (egui::Key::T, 6),
    (egui::Key::G, 7),
    (egui::Key::Y, 8),
    (egui::Key::H, 9),
    (egui::Key::U, 10),
    (egui::Key::J, 11),
    (egui::Key::K, 12),
    (egui::Key::O, 13),
    (egui::Key::L, 14),
    (egui::Key::P, 15),
    (egui::Key::Semicolon, 16),
];

const fn qwerty_hint_for_offset(offset: u8) -> Option<&'static str> {
    match offset {
        0 => Some("A"),
        1 => Some("W"),
        2 => Some("S"),
        3 => Some("E"),
        4 => Some("D"),
        5 => Some("F"),
        6 => Some("T"),
        7 => Some("G"),
        8 => Some("Y"),
        9 => Some("H"),
        10 => Some("U"),
        11 => Some("J"),
        12 => Some("K"),
        13 => Some("O"),
        14 => Some("L"),
        15 => Some("P"),
        16 => Some(";"),
        _ => None,
    }
}

/// Draggable divider between the arrangement and the clip editor. Returns `Some(Some(h))`
/// after a drag and `Some(None)` after a double-click (back to fit-to-tracks).
fn arrange_divider(ui: &mut egui::Ui, current: f32, min: f32, max: f32) -> Option<Option<f32>> {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 9.0), egui::Sense::click_and_drag());
    let response = response.on_hover_text("Drag to resize · double-click to fit the tracks");
    let active = response.hovered() || response.dragged();
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let color = if active { theme::role::ACCENT } else { theme::palette::BORDER };
    ui.painter().hline(rect.x_range(), rect.center().y, egui::Stroke::new(if active { 2.0 } else { 1.0 }, color));
    let grip = egui::Rect::from_center_size(rect.center(), egui::vec2(28.0, 3.0));
    ui.painter().rect_filled(grip, 1.5, if active { theme::role::ACCENT } else { theme::palette::BORDER_STRONG });
    if response.double_clicked() {
        Some(None)
    } else if response.dragged() {
        Some(Some((current + response.drag_delta().y).clamp(min, max)))
    } else {
        None
    }
}

/// The plug-in config mounted in `role` on `track`, if any.
fn plugin_slot_mut(track: &mut daw_core::Track, role: ClapPluginRole) -> Option<&mut ClapPluginConfig> {
    match role {
        ClapPluginRole::Instrument => track.clap_instrument.as_mut(),
        ClapPluginRole::Effect(index) => track.clap_effects.get_mut(usize::from(index)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_offset_trims_or_pads_whole_stereo_frames() {
        let take: Vec<f32> = (0..20).map(|i| i as f32).collect();
        let mut late = take.clone();
        apply_record_offset(&mut late, 3.0, 1000);
        assert_eq!(late[..2], [6.0, 7.0], "3 ms at 1 kHz drops 3 frames");
        let mut early = take.clone();
        apply_record_offset(&mut early, -2.0, 1000);
        assert_eq!(early.len(), 24);
        assert_eq!(early[..5], [0.0, 0.0, 0.0, 0.0, 0.0]);
        let mut short = take;
        apply_record_offset(&mut short, 500.0, 1000);
        assert!(short.is_empty());
        assert_eq!(
            recordings_dir(Some(std::path::Path::new("/music/Song.overdaw"))),
            std::path::PathBuf::from("/music/Song Recordings")
        );
    }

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
        assert!(run(vec![button(true)], false), "press");
        // Held but not yet a gesture: a drag may start this frame.
        assert!(run(vec![egui::Event::PointerMoved(egui::pos2(20.0, 10.0))], false));
        // Held inside an existing gesture: the gesture already has its snapshot.
        assert!(!run(vec![egui::Event::PointerMoved(egui::pos2(30.0, 10.0))], true));
        assert!(run(vec![button(false)], true), "release ends the gesture");
        assert!(run(vec![egui::Event::Text("a".to_owned())], false), "typing");
    }

    #[test]
    fn midi_timestamps_map_to_the_heard_tick_between_frames() {
        let telemetry = SharedTelemetry::new(48_000, 120.0, false);
        let mut t = telemetry.read_and_reset_peaks();
        t.playing = true;
        t.bpm = 120.0;
        t.sample_rate = 48_000;
        t.playhead_sample = 96_000; // bar 2 at 120 BPM (one beat = 24_000 frames)
        t.published_at_ns = 1_000_000_000;
        t.block_frames = 480;
        // 0.25 s after publishing = +12_000 frames; minus the 480-frame block being rendered.
        let tick = heard_tick(&t, 1_250_000_000).unwrap();
        let expected = sample_to_tick(96_000 + 12_000 - 480, 120.0, 48_000);
        assert_eq!(tick, expected);
        // Events stamped before the publish (common: MIDI arrives mid-frame) still map backwards.
        assert!(heard_tick(&t, 990_000_000).unwrap() < tick);
        t.playing = false;
        assert_eq!(heard_tick(&t, 1_250_000_000), None);
    }

    #[test]
    fn end_gesture_with_release_frame_edit_records_single_undo_step() {
        let mut history = UndoHistory::default();
        let mut project = Project::demo_4bar();
        let mut gesture_in_progress = false;

        // Drag start/move frames hold gesture active.
        let start = project.clone();
        project.tracks[0].volume = 0.5;
        commit_frame_undo(&mut history, &mut gesture_in_progress, &project, Some(&start), true, false);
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

