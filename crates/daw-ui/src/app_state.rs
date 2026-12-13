//! Groups of [`DawApp`](crate::DawApp) state that belong together.
//!
//! `DawApp` used to hold every piece of UI state as one flat field list.
//! These structs gather the fields that are always read and changed
//! together, so each subsystem's state is visible in one place.

use std::collections::HashMap;
use std::path::PathBuf;

use daw_core::{Project, UndoHistory};
use daw_engine::{AudioHost, AudioHostInfo, HostId, OutputDeviceInfo};
use eframe::egui;

use crate::{ActiveEngine, app_settings, audio_settings, auto_write, edit};

/// The audio backend, the running engine and the device setup flow.
pub(crate) struct AudioDevice {
    pub(crate) host: Option<AudioHost>,
    /// The running engine's command and telemetry channels.
    pub(crate) engine: Option<ActiveEngine>,
    pub(crate) available_hosts: Vec<AudioHostInfo>,
    pub(crate) selected_host_id: Option<HostId>,
    pub(crate) available_devices: Vec<OutputDeviceInfo>,
    pub(crate) setup_complete: bool,
    /// Unapplied edits in the Audio & MIDI Settings window.
    pub(crate) draft: Option<audio_settings::Draft>,
    pub(crate) requested_output: audio_settings::Output,
    pub(crate) error: Option<String>,
    /// Stream-error counter value last surfaced to the user (live
    /// disconnect polling in `logic` warns when it increments).
    pub(crate) stream_errors_seen: u64,
    /// Why the opened backend differs from the requested one, when it fell back.
    pub(crate) backend_note: Option<String>,
    /// Cached output-device capabilities for the settings window, keyed by
    /// (host, device); querying CPAL every frame is needlessly expensive.
    #[allow(clippy::type_complexity)]
    pub(crate) caps_cache: Option<(
        Option<daw_engine::HostId>,
        Option<String>,
        daw_engine::DeviceCapabilities,
    )>,
}

impl AudioDevice {
    pub(crate) fn from_settings(settings: &app_settings::AppSettings) -> Self {
        Self {
            host: None,
            engine: None,
            available_hosts: Vec::new(),
            selected_host_id: None,
            available_devices: Vec::new(),
            setup_complete: settings.audio_setup_complete,
            draft: None,
            requested_output: audio_settings::Output::from_settings(settings),
            error: None,
            stream_errors_seen: 0,
            backend_note: None,
            caps_cache: None,
        }
    }
}

/// MIDI output ports and the open output connection.
pub(crate) struct MidiOutputs {
    pub(crate) host: Option<daw_engine::MidiOutputHost>,
    pub(crate) available_ports: Vec<String>,
    pub(crate) enabled_ports: Vec<String>,
}

/// MIDI Learn mode and the gesture its mapped controllers feed.
#[derive(Default)]
pub(crate) struct MidiLearnState {
    pub(crate) mode: bool,
    pub(crate) target: Option<daw_core::MidiLearnTarget>,
    /// UI time of the last MIDI Learn CC folded into the open gesture.
    pub(crate) gesture_last: Option<f64>,
}

/// Undo history and the per-frame edit transaction (see `edit.rs`).
pub(crate) struct UndoState {
    pub(crate) history: UndoHistory,
    pub(crate) gesture_in_progress: bool,
    /// The last committed edit was rolled back by the budget guard.
    pub(crate) last_edit_rejected: bool,
    /// This frame's pre-edit project for widget edits made while drawing
    /// (`None` on frames that cannot edit). See `edit.rs`.
    pub(crate) frame_before: Option<Project>,
    /// The surface owning the current plug-in parameter gesture, if any.
    pub(crate) param_gesture: Option<edit::ParamGestureKey>,
    /// Engine resyncs requested by this frame's widget edits (`edit.rs`).
    pub(crate) frame_sync: edit::Sync,
}

impl Default for UndoState {
    fn default() -> Self {
        Self {
            history: UndoHistory::default(),
            gesture_in_progress: false,
            last_edit_rejected: false,
            frame_before: None,
            param_gesture: None,
            frame_sync: edit::Sync::NONE,
        }
    }
}

/// The open project file: where it lives, whether it changed, recent files.
pub(crate) struct Document {
    pub(crate) path: Option<PathBuf>,
    /// Bumped on every project replacement; exports stamp the generation
    /// they started under so a mid-render switch can't inherit stale state.
    pub(crate) generation: u64,
    /// The project as last saved or opened, for the dirty check.
    pub(crate) saved: Option<Project>,
    pub(crate) dirty: bool,
    /// The project name being edited in the title field, if any.
    pub(crate) title_draft: Option<String>,
    pub(crate) recent: Vec<PathBuf>,
}

/// Window layout, panel visibility and persisted preferences.
pub(crate) struct Layout {
    /// Settings as last written to disk; layout changes are saved when they differ.
    pub(crate) persisted_settings: app_settings::AppSettings,
    /// Layout autosave is on (off in screenshot mode so captures never touch settings).
    pub(crate) restored: bool,
    pub(crate) ui_zoom: f32,
    pub(crate) inspector_width: f32,
    /// Arrangement height the user dragged to; `None` fits the tracks.
    pub(crate) arrange_height: Option<f32>,
    /// The tip strip was closed (persisted in app settings).
    pub(crate) tips_dismissed: bool,
    pub(crate) tip_index: usize,
    pub(crate) window_title: String,
    /// Keyboard Shortcuts window (F1).
    pub(crate) show_shortcuts: bool,
    pub(crate) show_audio_settings: bool,
    pub(crate) show_synth_panel: bool,
    pub(crate) show_compact_inspector: bool,
    pub(crate) show_keyboard_panel: bool,
}

/// Transport meter and keyboard-flash state decayed each frame.
pub(crate) struct Meters {
    /// Per-pitch flash intensity (selected-track triggers), decayed per frame.
    pub(crate) pitch_flash: [f32; 128],
    pub(crate) peak_left: f32,
    pub(crate) peak_right: f32,
    /// Decaying peak-hold ticks for the transport master meter.
    pub(crate) hold_left: f32,
    pub(crate) hold_right: f32,
    /// Master output went over 0 dBFS; shown on the transport meter until clicked.
    pub(crate) master_clipped: bool,
}

impl Default for Meters {
    fn default() -> Self {
        Self {
            pitch_flash: [0.0; 128],
            peak_left: 0.0,
            peak_right: 0.0,
            hold_left: 0.0,
            hold_right: 0.0,
            master_clipped: false,
        }
    }
}

/// Notes played from the computer keyboard and the on-screen keyboard.
pub(crate) struct LiveKeys {
    pub(crate) computer_keyboard_enabled: bool,
    pub(crate) base_octave: i8,
    /// Held QWERTY keys and the (track, pitch) each one started.
    pub(crate) qwerty_held: HashMap<egui::Key, (u64, u8)>,
    pub(crate) mouse_held_note: Option<(u64, u8)>,
}

impl Default for LiveKeys {
    fn default() -> Self {
        Self {
            computer_keyboard_enabled: false,
            base_octave: 4,
            qwerty_held: HashMap::new(),
            mouse_held_note: None,
        }
    }
}

/// Touch/Latch live automation writing.
#[derive(Default)]
pub(crate) struct AutoWriteState {
    /// In-progress Touch/Latch live automation write, if any.
    pub(crate) session: Option<auto_write::AutoWriteSession>,
    /// UI time of the last throttled sequence sync from live writing.
    pub(crate) last_sync: f64,
    /// Live-write request queued by a slider drag (applied by the app shell).
    pub(crate) request: Option<(u64, auto_write::AutoLaneKind, f32)>,
    /// Pre-gesture normalized value of a control whose live write is about
    /// to start (plug-in parameters), consumed by the session it matches.
    pub(crate) pending_origin: Option<(u64, auto_write::AutoLaneKind, f32)>,
}

/// Metronome switch and level.
pub(crate) struct MetronomeSettings {
    pub(crate) enabled: bool,
    pub(crate) gain: f32,
}
