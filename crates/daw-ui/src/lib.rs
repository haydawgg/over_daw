//! OverDAW desktop application (Milestones 1–5C). `main.rs` only calls [`run`]:
//! - Uses `Project` as the single source of truth for transport, tracks, MIDI/audio clips, mixer, and FX.
//! - Wires UI <-> Engine lock-free `rtrb` command, live MIDI, CLAP node, & garbage queues plus atomic `SharedTelemetry`.
//! - Hosts File/Edit menu bar, `TransportBar`, Synth Rack + CLAP Plugin Hosting (`clack-host`) + track rename,
//!   Mixer, Piano Roll / Audio Clip inspector, Arrangement (`TimelineView` w/ waveform previews), coalesced
//!   `UndoHistory`, project JSON persistence, SMF `.mid`, live `midir` MIDI input, `symphonia` audio clip
//!   import, and offline WAV export.

mod app_settings;
mod app_state;
mod appearance;
mod audio_clip_editor;
mod audio_device;
mod audio_settings;
mod audio_to_midi;
mod auto_write;
mod ballistics;
mod browser_drop;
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
mod coproducer;
mod delay_capture;
mod demo;
mod device_chain;
mod edit;
mod edit_target;
mod editor_panel;
mod engine_commands;
mod engine_sync;
#[cfg(test)]
mod feel_tests;
mod go_to_bar;
mod guide;
mod history;
mod keyboard_input;
mod launch;
mod live_views;
mod media;
mod midi_input;
mod midi_learn;
mod mixer;
mod modal_focus;
mod motion;
mod pattern_desk;
mod piano_roll;
mod plugin_probe;
mod plugin_worker;
#[cfg(test)]
mod production_session;
mod project_files;
mod punch;
mod recording;
mod recording_journal;
mod recording_tempo;
mod reference;
mod reliability;
mod sample_browser;
mod shortcuts;
mod song_lab;
mod spectrum;
mod start_screen;
mod starter_sounds;
mod status_bar;
mod step_editor;
mod strip_silence;
mod studio;
mod submix;
mod tempo_lane;
mod theme;
mod timeline;
mod top_panel;
mod track_actions;
mod track_colors;
mod track_inspector;
mod track_render;
mod track_templates;
mod transport;
mod tuner;
mod workspace_layout;
#[cfg(feature = "youtube")]
mod youtube_import;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use daw_core::{
    ClapPluginConfig, Command, Garbage, Project, SharedTelemetry, TelemetrySnapshot, Track,
    monotonic_ns,
};
use daw_engine::{
    AudioBufferCache, AudioHost, EngineChannels, HostId,
    clap_host::{ClapPluginGarbage, ClapPluginRole},
    list_available_hosts, list_input_devices, list_midi_input_ports, list_output_devices,
};
use eframe::egui;
use engine_commands::EngineCommands;
use media::MediaLoader;
use midi_input::MidiInput;
use mixer::MixerView;
use piano_roll::PianoRollView;
use project_files::{FilePicker, FileWorkflow, ProjectAction};
use rtrb::Consumer;
use status_bar::StatusBar;
use timeline::TimelineView;
use transport::{TransportBar, TransportRecordUi};

use commands::CommandId;
use modal_focus::{EditorFocus, FocusManager};
use track_actions::{append_track, click_mute, click_solo};
use track_colors::{clip_accent_color, color_swatches, track_accent_color};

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
    /// What the engine's MIDI Learn applied, for the project to catch up.
    midi_control_rx: Consumer<daw_core::MidiControlFeedback>,
}

/// Window class / Wayland app id. Packaging uses the same id for the
/// desktop entry (`packaging/Packager.toml`).
const APP_ID: &str = "overdaw";
/// Window and taskbar icon. The installers use the same artwork from
/// `assets/icon/` (see `packaging/`).
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon/overdaw-256.png");

/// Runs OverDAW: the plug-in host or worker when launched as one,
/// otherwise the desktop window. Returns when the window closes.
pub fn run() -> eframe::Result {
    if let Some(status) = daw_engine::clap_host::initialize_plugin_host() {
        if status != std::process::ExitCode::SUCCESS {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(result) = plugin_worker::run_requested() {
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--mcp-stdio")) {
        if let Err(error) = daw_mcp::transport::run_stdio_bridge(None) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let capture = capture::Capture::from_env();
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1340.0, 880.0])
        .with_min_inner_size([960.0, 540.0])
        // Matches `StartupWMClass` in the Linux desktop entry, so docks group
        // the window under the installed launcher.
        .with_app_id(APP_ID);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(APP_ICON_PNG) {
        viewport = viewport.with_icon(icon);
    }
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
    let full_screen = opens_full_screen(
        capture.is_some(),
        std::env::var_os("OVERDAW_WINDOWED").is_some(),
    );
    if full_screen {
        // The inner size above is what F11 returns to.
        viewport = viewport.with_fullscreen(true);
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
            if capture.is_some()
                && std::env::var("OVERDAW_CAPTURE_SCENARIO").as_deref() == Ok("delay")
            {
                return Ok(Box::new(delay_capture::DelayCapture::new()?));
            }
            let mut app = DawApp::desktop();
            if let Some(capture) = capture {
                capture::Capture::apply_scale(&cc.egui_ctx);
                app.coproducer.enabled = false;
                app.set_appearance(&cc.egui_ctx, capture::Capture::appearance());
                app.apply_capture_scenario(capture.scenario);
                app.capture = Some(capture);
            } else {
                if full_screen {
                    // Full screen hides the window's own buttons, so say how to
                    // get them back. Anything more urgent below replaces this.
                    let leave = commands::CommandId::FullScreen
                        .hint(&cc.egui_ctx, "Full screen. Leave it in the View menu");
                    app.set_status(leave, false, 0.0);
                }
                app.files.recovery = daw_save::RecoveryStore::discover();
                app.recover_journaled_takes();
                app.restore_layout(&cc.egui_ctx);
                app.layout.show_audio_settings =
                    !app.audio.setup_complete || app.audio.host.is_none();
                app.refresh_track_templates();
                app.layout.show_start = app.layout.start_at_launch;
                if let Some(song) = launch::song_to_open(
                    std::env::args_os().skip(1),
                    launch::start_dir().as_deref(),
                ) {
                    app.open_at_launch(song, 0.);
                }
            }
            if std::env::args_os().any(|arg| arg == "--pattern-desk") {
                app.set_desk_open(true);
                if app.capture.is_some() {
                    match std::env::var("OVERDAW_CAPTURE_DESK_VIEW").as_deref() {
                        Ok("playlist") => app.desk_show_board(pattern_desk::Board::Playlist),
                        Ok("mixer") => app.desk_native(BottomTab::Mixer),
                        _ => {}
                    }
                }
            }
            Ok(Box::new(app))
        }),
    )
}

struct DawApp {
    project: Project,
    audio_cache: AudioBufferCache,
    reference: reference::ReferenceState,
    live_views: live_views::LiveViews,
    step_editor: step_editor::StepEditor,
    desk: pattern_desk::Desk,
    lab: song_lab::Lab,
    studio: studio::Studio,
    shortcuts: shortcuts::Editor,
    palette: command_palette::Palette,
    go_to_bar: Option<go_to_bar::Prompt>,
    /// A text box had keyboard focus at the start of the previous frame. Text
    /// boxes commit when focus leaves, which can land on a frame with no
    /// input of its own; that frame still needs an undo snapshot.
    text_focus_last_frame: bool,
    submix_prompt: Option<submix::Prompt>,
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
    /// The pane under the arrangement (clip editor or devices) to return to
    /// from the mixer.
    last_pane_tab: BottomTab,

    midi: MidiInput,

    transport: TransportBar,
    timeline: TimelineView,
    tuner: tuner::Tuner,
    piano_roll: PianoRollView,
    audio_editor: audio_clip_editor::AudioClipEditor,
    mixer: MixerView,
    files: FileWorkflow,
    media_loader: MediaLoader,
    samples: sample_browser::SampleBrowser,
    track_render: Option<track_render::TrackRenderJob>,
    clip_process: Option<clip_process::ClipProcessJob>,
    strip_silence: Option<strip_silence::StripSilence>,
    recording_tempo: recording_tempo::RecordingTempo,
    audio_to_midi: audio_to_midi::AudioToMidiPanel,
    #[cfg(feature = "youtube")]
    youtube_import: youtube_import::YouTubeImport,

    latest_telemetry: Option<TelemetrySnapshot>,
    retired_garbage_count: u64,

    clap: clap_ui::ClapHosting,

    recording: recording::RecordingState,
    /// Rolling buffer of recently played (but not recorded) MIDI for
    /// retrospective capture.
    retro: recording::RetrospectiveMidiBuffer,
    ideas: recording::IdeaPanel,
    device_chain: device_chain::DeviceChainState,
    /// `ui_time` of the latest frame, for status messages raised outside `ui`.
    last_ui_time: f64,
    /// Developer screenshot mode (`OVERDAW_CAPTURE`).
    capture: Option<capture::Capture>,
    coproducer: coproducer::CoProducerState,

    /// Undo history, the per-frame edit transaction and the unsaved flag:
    /// the shared edit log every edit goes through (`edit.rs`).
    edits: daw_core::EditLog,
    /// The open project file and recent files.
    doc: app_state::Document,
    /// Window layout, panel visibility and persisted preferences.
    layout: app_state::Layout,
    /// Audio backend, running engine and device setup.
    audio: app_state::AudioDevice,
    midi_out: app_state::MidiOutputs,
    midi_learn: app_state::MidiLearnState,
    /// Touch/Latch live automation writing.
    auto_write: app_state::AutoWriteState,
    meters: app_state::Meters,
    keys: app_state::LiveKeys,
    metronome: app_state::MetronomeSettings,
}

impl Drop for DawApp {
    fn drop(&mut self) {
        // Always stop the audio stream and release StartedPluginAudioProcessor handles
        // before dropping UI-owned PluginInstance handles.
        if !self.edits.is_dirty() {
            self.clear_recovery();
        }
        // Stop the import worker (and any yt-dlp/ffmpeg child) before the
        // process exits; its temp dir is cleaned by the worker's own guards.
        self.audio_to_midi.abandon();
        #[cfg(feature = "youtube")]
        self.youtube_import.abandon();
        self.retire_all_clap_nodes(CLAP_TEARDOWN_TIMEOUT);
        self.audio.host = None;
        self.drain_clap_garbage();
        self.close_live_input();
        self.audio.engine = None;
        self.clap.mounted.clear();
        self.clap.instances.clear();
    }
}

// Builds without the `youtube` feature have no YouTube download dialog.
#[cfg(feature = "youtube")]
impl DawApp {
    fn youtube_import_open(&self) -> bool {
        self.youtube_import.open
    }

    fn youtube_import_running(&self) -> bool {
        self.youtube_import.is_running()
    }
}

#[cfg(not(feature = "youtube"))]
impl DawApp {
    fn youtube_import_open(&self) -> bool {
        false
    }

    fn youtube_import_running(&self) -> bool {
        false
    }
}

impl DawApp {
    // Unit tests start with clean preferences and no host or MIDI connections.
    #[cfg(test)]
    fn new() -> Self {
        Self::from_settings(Default::default(), Vec::new())
    }

    fn desktop() -> Self {
        // Can be many gigabytes; the window doesn't wait for it.
        std::thread::spawn(daw_engine::remove_leftover_decodes);
        let available_hosts = list_available_hosts();
        let default_host_id = available_hosts.iter().find(|h| h.is_default).map(|h| h.id);
        let available_devices = list_output_devices(default_host_id).unwrap_or_default();
        let available_midi_ports = list_midi_input_ports().unwrap_or_default();

        let mut app = Self::from_settings(app_settings::AppSettings::load(), available_midi_ports);
        app.audio.available_hosts = available_hosts;
        app.audio.selected_host_id = default_host_id;
        app.audio.available_devices = available_devices;
        app.midi_out.available_ports = daw_engine::list_midi_output_ports().unwrap_or_default();
        if let Err(err) = app.start_audio_device(app.audio.requested_output.clone()) {
            app.audio.error = Some(err.clone());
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
        let saved_project = project.clone();

        Self {
            project,
            audio_cache: AudioBufferCache::default(),
            reference: Default::default(),
            live_views: Default::default(),
            step_editor: Default::default(),
            desk: Default::default(),
            lab: Default::default(),
            studio: studio::Studio::new(settings.studio.clone()),
            shortcuts: shortcuts::Editor::new(settings.shortcuts.clone()),
            palette: Default::default(),
            go_to_bar: None,
            text_focus_last_frame: false,
            submix_prompt: None,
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
            last_pane_tab: BottomTab::PianoRoll,

            midi: {
                let mut midi = MidiInput::new(available_midi_ports);
                midi.enabled_ports = settings.midi_input_ports.clone();
                midi
            },
            transport: TransportBar::default(),
            timeline: TimelineView::default(),
            tuner: tuner::Tuner::default(),
            piano_roll: PianoRollView::with_saved_grooves(settings.studio.grooves.clone()),
            audio_editor: audio_clip_editor::AudioClipEditor::default(),
            mixer: MixerView::default(),
            files: FileWorkflow::new(),
            media_loader: MediaLoader::new(),
            samples: sample_browser::SampleBrowser::from_settings(
                settings.sample_folders.clone(),
                settings.sample_browser_open,
                settings.favorite_samples.clone(),
            )
            .with_preset_settings(settings.presets.clone())
            .with_plugin_lists(
                settings.favorite_plugins.clone(),
                settings.recent_plugins.clone(),
            )
            .offer_starter_sounds(settings.starter_sounds_added),
            track_render: None,
            clip_process: None,
            strip_silence: None,
            recording_tempo: recording_tempo::RecordingTempo::default(),
            audio_to_midi: audio_to_midi::AudioToMidiPanel::default(),
            #[cfg(feature = "youtube")]
            youtube_import: youtube_import::YouTubeImport::default(),
            latest_telemetry: None,
            retired_garbage_count: 0,
            clap: clap_ui::ClapHosting::default(),
            recording: recording::RecordingState::new(&settings),
            retro: recording::RetrospectiveMidiBuffer::default(),
            ideas: Default::default(),
            device_chain: device_chain::DeviceChainState::default(),
            last_ui_time: 0.0,
            capture: None,
            coproducer: coproducer::CoProducerState::from_settings(&settings),

            edits: {
                let mut edits = daw_core::EditLog::default();
                edits.reset(&saved_project, false);
                edits
            },
            doc: app_state::Document {
                path: None,
                on_disk: None,
                generation: 0,
                title_draft: None,
                recent: settings.recent_projects.clone(),
            },
            layout: app_state::Layout {
                panes: Default::default(),
                arrange_panes: settings.arrange_panes,
                producer_width: settings.producer_width,
                producer_cap: None,
                producer_was_visible: false,
                restored: false,
                ui_zoom: 1.0,
                inspector_width: settings.inspector_width,
                arrange_height: None,
                tips_dismissed: settings.tips_dismissed,
                reduce_motion: settings.reduce_motion,
                appearance: Default::default(),
                show_appearance: false,
                tip_index: 0,
                window_title: "OverDAW — Untitled".to_owned(),
                show_shortcuts: false,
                show_guide: false,
                show_audio_settings: false,
                show_synth_panel: true,
                show_mixer_inspector: false,
                show_perform_inspector: false,
                wide_nav: false,
                show_compact_inspector: false,
                show_keyboard_panel: false,
                inspector_tab: Default::default(),
                show_start: false,
                start_at_launch: settings.show_start_screen,
                devices_under: settings.devices_under_editor,
                devices_under_height: settings.devices_under_height,
                persisted_settings: settings.clone(),
            },
            audio: app_state::AudioDevice::from_settings(&settings),
            midi_out: app_state::MidiOutputs {
                host: None,
                available_ports: Vec::new(),
                enabled_ports: settings.midi_output_ports.clone(),
            },
            midi_learn: app_state::MidiLearnState::default(),
            auto_write: app_state::AutoWriteState::default(),
            meters: app_state::Meters::default(),
            keys: app_state::LiveKeys::default(),
            metronome: app_state::MetronomeSettings {
                enabled: settings.metronome_enabled,
                gain: settings.metronome_gain,
            },
        }
    }

    fn master_selected(&self) -> bool {
        self.selected_track_id == Some(daw_core::MASTER_BUS_ID)
    }

    /// Master is a valid device destination, not a missing track selection.
    /// Only absent/stale selections may fall back to the first track.
    fn active_track_id(&self) -> Option<u64> {
        if self.master_selected() {
            return None;
        }
        self.selected_track_id
            .filter(|&id| self.project.track(id).is_some())
            .or_else(|| self.project.tracks.first().map(|t| t.id))
    }

    fn active_track_mut(&mut self) -> Option<&mut Track> {
        let id = self.active_track_id()?;
        self.project
            .track_mut(id)
            .filter(|track| !track.is_frozen())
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

    /// Finishes the active recording (keeping the take) as one undoable edit.
    pub(crate) fn finish_recording_as_edit(&mut self, ui_time: f64) -> bool {
        if self.recording.session.is_none() {
            return false;
        }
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
            let cmd_tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .toggle_play(&mut self.project.transport, cmd_tx);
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
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let io_busy = self.files.export.rendering()
            || self.save_in_progress()
            || self.collect_progress().is_some();
        if let Some(sequence) = self.capture.as_mut().and_then(|c| c.sequence.as_mut()) {
            sequence.input(ctx, input, io_busy, self.transport.playhead_tick);
        }
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        if let Some(sequence) = self.capture.as_mut().and_then(|c| c.sequence.as_mut()) {
            sequence.output(output);
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Meters fall by real elapsed time; a larger cap lets the first frame after
        // an idle gap catch up instead of replaying it in slow motion.
        let dt = ctx.input(|i| i.unstable_dt).clamp(0.0, 0.25);
        let ui_time = ctx.input(|i| i.time);
        self.last_ui_time = ui_time;
        self.drain_engine_queues(dt);
        self.poll_coproducer(ctx, ui_time);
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
        self.update_strip_silence();
        self.poll_audio_to_midi(ui_time);
        #[cfg(feature = "youtube")]
        self.poll_youtube_import(ui_time);
        if self.track_render.is_some()
            || self.clip_process.is_some()
            || self.strip_silence_measuring()
            || self.audio_to_midi.is_running()
            || self.youtube_import_running()
            || self.audio_to_midi.sf_download_active()
        {
            // Worker threads don't wake the UI, so check back for their results.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.poll_clap_scan(ctx, ui_time);
        self.poll_audio_stream_errors(ui_time);
        self.poll_recording(ctx, ui_time);
        let pointer_down = ctx.input(|i| i.pointer.any_down());
        self.poll_auto_write(ui_time, pointer_down);

        if self.midi.poll_activity(ui_time) {
            self.set_status("MIDI input overflowed; some notes were lost", true, ui_time);
        }
        self.status_bar.expire_info(ui_time);
        self.layout.ui_zoom = ctx.zoom_factor();
        if self.layout.restored
            && !ctx.input(|i| i.pointer.any_down())
            && self.current_settings() != self.layout.persisted_settings
        {
            self.save_settings();
        }

        let file_label = self
            .doc
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or(&self.project.name);
        let dirty_suffix = if self.edits.is_dirty() { " *" } else { "" };
        let desired_title = format!("OverDAW — {file_label}{dirty_suffix}");
        if desired_title != self.layout.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(desired_title.clone()));
            self.layout.window_title = desired_title;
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
        let export_running = self.files.export.is_running()
            || self.media_loader.is_loading()
            || self.collect_progress().is_some();
        let midi_recent = self
            .midi
            .last_activity_time
            .is_some_and(|t| (ui_time - t) < 0.25);
        let animating = self.project.transport.playing
            || active_voices > 0
            || self.meters.still_falling()
            || self.mixer.meters_moving()
            || midi_recent;
        if animating {
            // Paced by vsync: a fixed 16 ms timer lands on alternating 2 and 3
            // refreshes on 120/144 Hz screens, which makes the playhead judder.
            ctx.request_repaint();
        } else if export_running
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
        self.focus_audio_clip_keys(compact);
        // The tab can change in the command palette or the menu bar before the editors draw.
        let previous_tab = self.bottom_tab;
        let previous_focus = self.focus.editor;
        if self.bottom_tab != BottomTab::Mixer {
            self.last_pane_tab = self.bottom_tab;
        }
        // Undo needs the pre-edit project, but cloning it every frame is costly for big
        // sessions. Edits only come from input, so skip the copy on hover-only frames
        // (idle, playback) and while an already-started drag is just moving.
        let text_focus = ctx.text_edit_focused();
        let had_text_focus = std::mem::replace(&mut self.text_focus_last_frame, text_focus);
        // Typing and clicking already count through `frame_may_edit`; the
        // frame after focus leaves a field covers its commit-on-blur. A
        // focused field alone must not copy the project on every playback
        // frame.
        let may_edit = self.palette.edit.is_some()
            || had_text_focus
            || frame_may_edit(&ctx, self.edits.dragging())
            || self.timeline.is_renaming()
            || self.mixer.is_renaming()
            || self.doc.title_draft.is_some();
        if may_edit {
            // Fold any drained plug-in parameter state into the project
            // BEFORE capturing the pre-edit snapshot, so an unrelated
            // edit's Undo can never revert a parameter edit (P1-9).
            self.snapshot_clap_states_into_project();
        }
        self.handle_keyboard_input(&ctx, ui_time);
        self.desk_keys(&ctx);
        let content_height = ctx.input(|i| i.content_rect().height());
        self.handle_workspace_hotkeys(&ctx, content_height, ui_time);
        self.arm_selected_track();

        self.edits
            .begin_frame(may_edit.then(|| self.project.clone()));

        let mut edits = FrameEdits::default();
        let total_display_bars = project_total_bars(&self.project);
        self.draw_top_panel(ui, ui_time, compact, total_display_bars, &mut edits);
        self.draw_coproducer_presence(ui, ui_time);
        self.draw_status_bar(ui, ui_time);
        if !self.on_desk_board() {
            self.show_track_inspector(
                ui,
                ui_time,
                compact,
                &mut edits.gesture,
                &mut edits.discrete,
            );
        }
        let frame_snapshot = self.edits.frame_before().cloned();
        self.drain_auto_write_requests(ui_time, frame_snapshot.as_ref());
        self.capture_new_dialogs(&ctx);
        let producer_visible = self.coproducer.visible();
        if producer_visible
            && !self.layout.producer_was_visible
            && ctx.content_rect().width() < 1650.
        {
            self.set_sample_browser_open(false);
        }
        self.layout.producer_was_visible = producer_visible;
        edits.discrete |= self.draw_sample_browser(ui, ui_time);

        let producer_ui = self.reserve_producer(ui);
        self.sync_review_marks();
        let compact_producer = producer_ui.is_none() && self.coproducer.visible();
        self.draw_keyboard_panel(ui, compact);
        // Drop targets are rebuilt by whichever views draw this frame.
        self.timeline.header_drop_rects.clear();
        self.timeline.add_track_drop_rect = None;
        self.mixer.strip_drop_rects.clear();
        self.draw_editor_panel(
            ui,
            ui_time,
            compact,
            total_display_bars,
            (previous_tab, previous_focus),
            &mut edits,
        );
        self.sync_selection_bounds();
        edits.discrete |= self.accept_browser_drops(&ctx, ui_time);

        self.sync_cue_panel();
        self.sync_sound_field(ui_time);
        let frame_before = self.commit_frame_edits(edits.gesture, edits.discrete);
        self.flush_queued_sync();
        self.apply_mixer_requests(&ctx, ui_time);

        self.draw_audio_to_midi_panel(&ctx, ui_time);
        #[cfg(feature = "youtube")]
        self.draw_youtube_import(&ctx, ui_time);
        self.draw_reliability(&ctx);
        if let Some(mut dock) = producer_ui {
            self.draw_producer(&mut dock);
        } else if compact_producer {
            self.draw_coproducer_window(&ctx);
        }
        self.preview_requested_idea(&ctx);
        self.draw_audio_settings(&ctx, ui_time);
        if !self.layout.show_audio_settings {
            // Every close path (window X, Escape, top-bar toggle) lands here;
            // monitoring/recording reopen the input on their own if needed.
            self.recording.input_testing = false;
        }
        self.draw_start_screen(&ctx, ui_time);
        self.draw_clap_editor_window(&ctx, ui_time);
        // The floating plug-in window runs after the inspector drain above;
        // drain again so Touch/Latch writes from its sliders land same-frame.
        self.drain_auto_write_requests(ui_time, frame_before.as_ref());
        self.draw_shortcuts_window(&ctx);
        self.draw_recording_tempo(&ctx, ui_time);
        self.draw_guide_window(&ctx, ui_time);
        self.draw_appearance_window(&ctx);
        self.draw_ideas_window(&ctx, ui_time);
        self.draw_song_lab(&ctx);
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
        self.report_phrase_news(ui_time);
        self.focus.end_pass(&ctx);
    }
}

/// OverDAW opens full screen for people. Screenshot runs keep their own window
/// size, and `OVERDAW_WINDOWED` keeps a hand-run test in an ordinary window.
fn opens_full_screen(capturing: bool, windowed: bool) -> bool {
    !capturing && !windowed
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
    let max_tick = project
        .content_end_tick()
        .max(
            project
                .markers
                .last()
                .map_or(0, |marker| meter.shift_bars(marker.tick, 1)),
        )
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
        theme::role::accent()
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
            theme::role::accent()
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
    fn only_a_real_launch_opens_full_screen() {
        assert!(opens_full_screen(false, false));
        assert!(!opens_full_screen(true, false), "screenshot runs");
        assert!(!opens_full_screen(false, true), "OVERDAW_WINDOWED");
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
        assert!(!daw_core::unsaved_change(&a, &b));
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
            daw_core::unsaved_change(&a, &b),
            "a learned MIDI mapping is project state, not runtime state"
        );
    }

    #[test]
    fn end_gesture_with_release_frame_edit_records_single_undo_step() {
        let mut edits = daw_core::EditLog::default();
        let mut project = Project::demo_4bar();

        // Drag start/move frames hold the drag.
        edits.begin_frame(Some(project.clone()));
        project.tracks[0].volume = 0.5;
        edits.commit_frame(&mut project, true, false);
        assert!(edits.dragging());
        assert_eq!(edits.undo_len(), 0);

        // Release frame mutates final value AND emits discrete_edited=true fallback.
        edits.begin_frame(Some(project.clone()));
        project.tracks[0].volume = 0.25;
        let frame = edits.commit_frame(&mut project, false, true);
        assert!(frame.dirty_may_have_changed);
        assert!(!edits.dragging());
        assert_eq!(edits.undo_len(), 1);
        let undone = edits.undo_project(&project).unwrap();
        assert_eq!(undone.tracks[0].volume, 1.0);
    }
}
