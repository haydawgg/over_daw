//! Groups of [`DawApp`](crate::DawApp) state that belong together.
//!
//! `DawApp` used to hold every piece of UI state as one flat field list.
//! These structs gather the fields that are always read and changed
//! together, so each subsystem's state is visible in one place.

use std::collections::HashMap;
use std::path::PathBuf;

use daw_core::TelemetrySnapshot;
use daw_engine::clap_host::ClapPluginRole;
use daw_engine::{AudioHost, AudioHostInfo, ClapParamInfo, HostId, OutputDeviceInfo};
use eframe::egui;

use crate::{ActiveEngine, app_settings, audio_settings, auto_write};

/// The audio backend, the running engine and the device setup flow.
pub(crate) struct AudioDevice {
    pub(crate) host: Option<AudioHost>,
    /// The running engine's command and telemetry channels.
    pub(crate) engine: Option<ActiveEngine>,
    /// Identity of the preview voice shared by browser, takes and test tones.
    /// Does not keep a retired recording alive.
    pub(crate) preview_voice: std::sync::Weak<daw_core::DecodedAudio>,
    pub(crate) available_hosts: Vec<AudioHostInfo>,
    pub(crate) selected_host_id: Option<HostId>,
    pub(crate) available_devices: Vec<OutputDeviceInfo>,
    pub(crate) setup_complete: bool,
    /// Unapplied edits in the Audio & MIDI Settings window.
    pub(crate) draft: Option<audio_settings::Draft>,
    pub(crate) requested_output: audio_settings::Output,
    pub(crate) error: Option<String>,
    /// What the driver said, for whoever has to find out why.
    pub(crate) error_detail: Option<String>,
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
            preview_voice: Default::default(),
            available_hosts: Vec::new(),
            selected_host_id: None,
            available_devices: Vec::new(),
            setup_complete: settings.audio_setup_complete,
            draft: None,
            requested_output: audio_settings::Output::from_settings(settings),
            error: None,
            error_detail: None,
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
pub(crate) struct MidiLearnState {
    pub(crate) mode: bool,
    pub(crate) target: Option<daw_core::MidiLearnTarget>,
    /// UI time of the last MIDI Learn CC folded into the open gesture.
    pub(crate) gesture_last: Option<f64>,
    /// The UI's copy of the table last sent to the engine. It learns from
    /// the same hardware events as the engine, tracks held buttons, and
    /// applies the mappings this thread owns (transport, or all of them
    /// without an engine).
    pub(crate) local: Box<daw_core::MidiControlMap>,
    /// The mappings that table was compiled from (`None`: never sent).
    pub(crate) synced: Option<Vec<daw_core::MidiMapping>>,
    /// The project details that table was compiled from.
    pub(crate) synced_signature: Vec<crate::midi_learn::TargetSignature>,
    /// Plug-in parameter names, for automation lanes the engine's changes write.
    pub(crate) param_names: std::collections::HashMap<(u64, u8, u32), String>,
    /// The learn state last sent to the engine.
    pub(crate) armed_sent: Option<bool>,
}

impl Default for MidiLearnState {
    fn default() -> Self {
        Self {
            mode: false,
            target: None,
            gesture_last: None,
            local: daw_core::MidiControlMap::new(),
            synced: None,
            synced_signature: Vec::new(),
            param_names: std::collections::HashMap::new(),
            armed_sent: None,
        }
    }
}

/// The open project file: where it lives, whether it changed, recent files.
pub(crate) struct Document {
    pub(crate) path: Option<PathBuf>,
    /// What the file at `path` held when this session last opened or saved
    /// it. Save asks before it replaces anything else.
    pub(crate) on_disk: Option<daw_save::FileStamp>,
    /// Bumped on every project replacement; exports stamp the generation
    /// they started under so a mid-render switch can't inherit stale state.
    pub(crate) generation: u64,
    /// The project name being edited in the title field, if any.
    pub(crate) title_draft: Option<String>,
    pub(crate) recent: Vec<PathBuf>,
}

impl Document {
    /// Puts `path` at the top of File > Open Recent.
    pub(crate) fn remember_recent(&mut self, path: &std::path::Path) {
        let path = path.to_path_buf();
        self.recent.retain(|p| *p != path);
        self.recent.insert(0, path);
        self.recent.truncate(app_settings::MAX_RECENT_PROJECTS);
    }
}

/// Pane selection within the arrangement workspace.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) enum Panes {
    Timeline,
    #[default]
    Split,
    Editor,
}

/// Window layout, panel visibility and persisted preferences.
pub(crate) struct Layout {
    pub(crate) panes: Panes,
    /// Explicit Arrange choice, independent of temporary layouts such as Perform.
    pub(crate) arrange_panes: Panes,
    pub(crate) producer_width: f32,
    pub(crate) producer_cap: Option<f32>,
    /// Detect an opening transition without fighting a manual Library reopen.
    pub(crate) producer_was_visible: bool,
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
    /// View > Reduce Motion (persisted in app settings).
    pub(crate) reduce_motion: bool,
    /// View > Appearance (persisted in app settings).
    pub(crate) appearance: crate::theme::themes::Appearance,
    pub(crate) show_appearance: bool,
    pub(crate) tip_index: usize,
    pub(crate) window_title: String,
    /// Keyboard Shortcuts window (F1).
    pub(crate) show_shortcuts: bool,
    /// Help ▸ Quick Guide window.
    pub(crate) show_guide: bool,
    pub(crate) show_audio_settings: bool,
    pub(crate) show_synth_panel: bool,
    /// Inspector in the Mixer view, kept apart so the strips get the width by
    /// default without closing the Arrange/Devices inspector.
    pub(crate) show_mixer_inspector: bool,
    /// Inspector in Perform: closed until asked for, so sections get the room.
    pub(crate) show_perform_inspector: bool,
    /// The header had room for the Patterns and Perform views this frame.
    pub(crate) wide_nav: bool,
    pub(crate) show_compact_inspector: bool,
    pub(crate) show_keyboard_panel: bool,
    /// The track inspector tab (not persisted).
    pub(crate) inspector_tab: crate::track_inspector::InspectorTab,
    /// The start screen is open (it waits behind audio setup and recovery).
    pub(crate) show_start: bool,
    /// Open the start screen at launch (persisted in app settings).
    pub(crate) start_at_launch: bool,
    /// The selected track's devices show as a strip under the clip editor
    /// (View > Devices Under Clip Editor, persisted in app settings).
    pub(crate) devices_under: bool,
    /// Height of that strip in points (persisted in app settings).
    pub(crate) devices_under_height: f32,
}

/// Transport meter and keyboard-flash state decayed each frame.
pub(crate) struct Meters {
    /// Per-pitch flash intensity (selected-track triggers), decayed per frame.
    pub(crate) pitch_flash: [f32; 128],
    pub(crate) peak_left: f32,
    pub(crate) peak_right: f32,
    /// Decaying peak-hold ticks for the transport master meter (mirrors `holds`).
    pub(crate) hold_left: f32,
    pub(crate) hold_right: f32,
    holds: [crate::ballistics::PeakHold; 2],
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
            holds: Default::default(),
            master_clipped: false,
        }
    }
}

impl Meters {
    /// Fades the per-pitch keyboard flash (fully lit to dark in 0.14 s).
    pub(crate) fn decay_pitch_flash(&mut self, dt_secs: f32) {
        for flash in &mut self.pitch_flash {
            *flash = (*flash - dt_secs / 0.14).max(0.0);
        }
    }

    /// Folds one telemetry snapshot into the master meter: decaying peaks,
    /// peak-hold ticks, the clip latch and newly triggered pitches.
    pub(crate) fn absorb(&mut self, snap: &TelemetrySnapshot, dt_secs: f32) {
        use crate::ballistics::fall;
        self.peak_left = fall(self.peak_left, snap.peak_left, dt_secs);
        self.peak_right = fall(self.peak_right, snap.peak_right, dt_secs);
        self.holds[0].update(snap.peak_left, dt_secs);
        self.holds[1].update(snap.peak_right, dt_secs);
        self.hold_left = self.holds[0].level;
        self.hold_right = self.holds[1].level;
        self.master_clipped |= snap.peak_left.max(snap.peak_right) >= 1.0;

        for pitch in 0..128 {
            let word = snap.triggered_pitches[pitch / 64];
            if word >> (pitch % 64) & 1 == 1 {
                self.pitch_flash[pitch] = 1.0;
            }
        }
    }

    /// A master bar, hold tick or keyboard flash is still moving, so the UI must
    /// keep repainting until every one of them has settled.
    pub(crate) fn still_falling(&self) -> bool {
        self.peak_left > 0.0
            || self.peak_right > 0.0
            || self.holds.iter().any(crate::ballistics::PeakHold::active)
            || self.pitch_flash.iter().any(|flash| *flash > 0.0)
    }
}

/// Notes played from the computer keyboard and the on-screen keyboard.
pub(crate) struct LiveKeys {
    pub(crate) computer_keyboard_enabled: bool,
    pub(crate) base_octave: i8,
    /// Held QWERTY keys and the (track, pitch) each one started.
    pub(crate) qwerty_held: HashMap<egui::Key, (Vec<u64>, u8)>,
    pub(crate) mouse_held_note: Option<(Vec<u64>, u8)>,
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
    /// In-progress Touch/Latch live automation writes, one per
    /// `(track, lane)`; several lanes can be written at once.
    pub(crate) sessions: Vec<auto_write::AutoWriteSession>,
    /// UI time of the last throttled sequence sync from live writing.
    pub(crate) last_sync: f64,
    /// Live-write requests queued by control drags this frame (applied by
    /// the app shell, in order).
    pub(crate) requests: Vec<(u64, auto_write::AutoLaneKind, f32)>,
    /// Pre-gesture normalized values of controls whose live write is about
    /// to start (plug-in parameters), consumed by the session they match.
    pub(crate) pending_origins: Vec<(u64, auto_write::AutoLaneKind, f32)>,
}

impl AutoWriteState {
    /// Whether any lane is being live-written.
    pub(crate) fn writing(&self) -> bool {
        !self.sessions.is_empty()
    }

    /// Whether `(track_id, kind)` is being live-written.
    pub(crate) fn writing_lane(&self, track_id: u64, kind: &auto_write::AutoLaneKind) -> bool {
        self.sessions
            .iter()
            .any(|session| session.track_id == track_id && session.kind == *kind)
    }

    /// Drops every live-write session and queued request without
    /// committing (undo/redo, project replacement). Callers also drop the
    /// open batch with `EditLog::discard_batch`.
    pub(crate) fn discard(&mut self) {
        self.sessions.clear();
        self.requests.clear();
        self.pending_origins.clear();
    }

    /// Queues a Touch/Latch live-write for a plug-in parameter drag, mirroring
    /// the floating editor window (`clap_ui.rs`). `note_auto_write` ignores
    /// the request unless a write mode is active and the transport plays.
    pub(crate) fn queue_param(
        &mut self,
        track_id: u64,
        role_slot: ClapPluginRole,
        info: &ClapParamInfo,
        value: f64,
    ) {
        let slot = match role_slot {
            ClapPluginRole::Instrument => 0,
            ClapPluginRole::Effect(i) => i + 1,
        };
        let normalize = |value: f64| {
            if info.max_value > info.min_value {
                ((value - info.min_value) / (info.max_value - info.min_value)).clamp(0.0, 1.0)
                    as f32
            } else {
                0.0
            }
        };
        let kind = auto_write::AutoLaneKind::Param {
            slot,
            param_id: info.id,
            min: info.min_value,
            max: info.max_value,
            stepped: info.is_stepped,
            name: info.name.clone(),
        };
        // `info` is this frame's pre-edit snapshot: the value Touch
        // returns to when the parameter had no automation.
        self.pending_origins
            .retain(|(t, k, _)| !(*t == track_id && *k == kind));
        self.pending_origins
            .push((track_id, kind.clone(), normalize(info.value)));
        self.requests.push((track_id, kind, normalize(value)));
    }
}

/// Metronome switch and level.
pub(crate) struct MetronomeSettings {
    pub(crate) enabled: bool,
    pub(crate) gain: f32,
}

#[cfg(test)]
mod tests {
    use daw_core::SharedTelemetry;

    use super::*;

    fn snapshot(peak_left: f32, peak_right: f32, pitches: &[usize]) -> TelemetrySnapshot {
        let mut snap = SharedTelemetry::default().read_and_reset_peaks();
        snap.peak_left = peak_left;
        snap.peak_right = peak_right;
        snap.triggered_pitches = [0; 2];
        for &pitch in pitches {
            snap.triggered_pitches[pitch / 64] |= 1 << (pitch % 64);
        }
        snap
    }

    #[test]
    fn meters_take_new_peaks_latch_clipping_and_light_triggered_pitches() {
        let mut meters = Meters::default();
        meters.absorb(&snapshot(0.5, 1.2, &[60, 100]), 1.0 / 60.0);
        assert_eq!((meters.peak_left, meters.peak_right), (0.5, 1.2));
        assert!(meters.master_clipped, "a peak at or above 0 dBFS latches");
        assert_eq!(meters.pitch_flash[60], 1.0);
        assert_eq!(meters.pitch_flash[100], 1.0, "second 64-bit word");
        assert_eq!(meters.pitch_flash[61], 0.0);
        assert!(meters.still_falling());

        // Silence afterwards: peaks fall, the clip latch stays until clicked.
        meters.absorb(&snapshot(0.0, 0.0, &[]), 0.5);
        assert!((meters.peak_left - crate::ballistics::fall(0.5, 0.0, 0.5)).abs() < 1e-6);
        assert_eq!(meters.hold_left, 0.5, "the hold tick waits before falling");
        assert!(meters.master_clipped);
        meters.decay_pitch_flash(1.0);
        for _ in 0..200 {
            meters.absorb(&snapshot(0.0, 0.0, &[]), 0.12);
            assert!(meters.hold_left >= meters.peak_left);
        }
        assert!(
            !meters.still_falling(),
            "bars and hold ticks both settle at zero"
        );
        assert_eq!((meters.hold_left, meters.hold_right), (0.0, 0.0));
    }

    #[test]
    fn pitch_flash_fades_out_in_140_ms() {
        let mut meters = Meters::default();
        meters.pitch_flash[64] = 1.0;
        meters.decay_pitch_flash(0.07);
        assert!((meters.pitch_flash[64] - 0.5).abs() < 1e-6);
        meters.decay_pitch_flash(0.1);
        assert_eq!(meters.pitch_flash[64], 0.0, "clamped at dark");
    }

    #[test]
    fn remembering_a_recent_project_moves_it_to_the_top_without_duplicates() {
        let mut doc = Document {
            path: None,
            on_disk: None,
            generation: 0,
            title_draft: None,
            recent: vec!["a".into(), "b".into()],
        };
        doc.remember_recent(std::path::Path::new("b"));
        assert_eq!(doc.recent, [PathBuf::from("b"), PathBuf::from("a")]);
        for i in 0..app_settings::MAX_RECENT_PROJECTS + 3 {
            doc.remember_recent(std::path::Path::new(&format!("p{i}")));
        }
        assert_eq!(doc.recent.len(), app_settings::MAX_RECENT_PROJECTS);
    }
}
