//! Per-user preferences that outlive a project (metronome, count-in), stored as JSON in
//! the OverDAW data directory next to the crash-recovery snapshots.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The per-user OverDAW data directory (`%LOCALAPPDATA%\OverDAW` on Windows).
/// Unit tests get a temporary folder instead, so they can never replace the
/// user's settings or add to their recordings.
pub(crate) fn data_dir() -> Option<PathBuf> {
    #[cfg(test)]
    return Some(test_data_dir());
    #[cfg(not(test))]
    daw_save::data_dir()
}

/// One uniquely owned folder per test process. Do not scour the global
/// temporary directory by name or age: another run or an unrelated program
/// may own a matching folder. The process-static directory is left to the
/// test runner or OS temp-directory policy rather than deleting foreign paths.
#[cfg(test)]
fn new_test_data_dir(parent: &Path) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("overdaw-ui-tests-")
        .tempdir_in(parent)
        .expect("test data folder")
}

#[cfg(test)]
fn test_data_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DIR.get_or_init(|| new_test_data_dir(&std::env::temp_dir()))
        .path()
        .to_path_buf()
}

/// Most recent projects kept in File > Open Recent.
pub(crate) const MAX_RECENT_PROJECTS: usize = 8;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AppSettings {
    pub studio: crate::studio::Library,
    pub shortcuts: crate::shortcuts::Preferences,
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
    pub mixer_strip_size: crate::mixer::StripSize,
    pub arrange_panes: crate::app_state::Panes,
    pub producer_width: f32,
    /// MIDI recording merges into an existing overlapping clip instead of replacing it.
    #[serde(default)]
    pub midi_overdub: bool,
    /// Track > Arm Follows Selection.
    #[serde(default = "default_arm_follows")]
    pub arm_follows_selection: bool,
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
    /// Older settings already represent a configured installation.
    #[serde(default = "legacy_setup_complete")]
    pub audio_setup_complete: bool,
    pub output_backend: Option<String>,
    pub output_device: Option<String>,
    pub audio_safe_mode: bool,
    /// Requested output sample rate in Hz (`None` = device default).
    pub output_sample_rate: Option<u32>,
    /// Requested fixed output buffer size in frames (`None` = driver default).
    pub output_buffer_size: Option<u32>,
    /// Shifts recorded audio earlier by this many milliseconds to cancel interface latency.
    pub record_offset_ms: f32,
    pub calibrated_path: Option<crate::audio_settings::CalibratedPath>,
    /// Folders listed in the docked sample browser.
    #[serde(default)]
    pub sample_folders: Vec<PathBuf>,
    /// The Starter Sounds folder has been listed once; removing it sticks.
    #[serde(default)]
    pub starter_sounds_added: bool,
    /// The docked sample browser panel was open.
    #[serde(default)]
    pub sample_browser_open: bool,
    /// Starred sample-browser files, deduped on load.
    #[serde(default)]
    pub favorite_samples: Vec<PathBuf>,
    /// Live Co-Producer MCP server enabled on desktop launch.
    pub coproducer_enabled: bool,
    /// Auto-select tracks and clips modified by the Co-Producer agent.
    pub coproducer_follow_ai: bool,
    pub coproducer_read_only: bool,
    pub coproducer_propose_only: bool,
    /// View > Reduce Motion: no eased glides or pulsing indicators.
    #[serde(default)]
    pub reduce_motion: bool,
    /// View > Appearance: color theme and accent.
    pub appearance: crate::theme::themes::Appearance,
    /// View > Devices Under Clip Editor: the selected track's device chain
    /// shows as a strip below the clip editor.
    #[serde(default)]
    pub devices_under_editor: bool,
    /// Height of that strip in points (clamped on load).
    #[serde(default = "default_devices_under_height")]
    pub devices_under_height: f32,
    /// Starred plug-ins in the browser, by plug-in id (sorted, deduped on load).
    #[serde(default)]
    pub favorite_plugins: Vec<String>,
    /// Plug-ins most recently loaded from the browser, newest first.
    #[serde(default)]
    pub recent_plugins: Vec<String>,
    pub presets: crate::sample_browser::PresetSettings,
    /// Open the start screen at launch.
    pub show_start_screen: bool,
}

fn default_arm_follows() -> bool {
    true
}

fn legacy_setup_complete() -> bool {
    true
}

/// Plug-ins kept in the browser's Recent group.
pub(crate) const MAX_RECENT_PLUGINS: usize = 8;

/// Default and limits for the Devices strip under the clip editor.
pub(crate) const DEVICES_UNDER_DEFAULT_HEIGHT: f32 = 230.0;
pub(crate) const DEVICES_UNDER_MIN_HEIGHT: f32 = 120.0;
pub(crate) const DEVICES_UNDER_MAX_HEIGHT: f32 = 600.0;

fn default_devices_under_height() -> f32 {
    DEVICES_UNDER_DEFAULT_HEIGHT
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            studio: Default::default(),
            shortcuts: Default::default(),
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
            mixer_strip_size: Default::default(),
            arrange_panes: Default::default(),
            producer_width: 380.,
            midi_overdub: false,
            arm_follows_selection: true,
            midi_input_ports: Vec::new(),
            midi_output_ports: Vec::new(),
            input_device: None,
            input_channels: daw_engine::InputChannelMap::default(),
            audio_setup_complete: false,
            output_backend: None,
            output_device: None,
            audio_safe_mode: false,
            output_sample_rate: None,
            output_buffer_size: None,
            record_offset_ms: 0.0,
            calibrated_path: None,
            sample_folders: Vec::new(),
            starter_sounds_added: false,
            sample_browser_open: false,
            favorite_samples: Vec::new(),
            coproducer_enabled: false,
            coproducer_follow_ai: true,
            coproducer_read_only: false,
            coproducer_propose_only: false,
            reduce_motion: false,
            appearance: Default::default(),
            devices_under_editor: false,
            devices_under_height: DEVICES_UNDER_DEFAULT_HEIGHT,
            favorite_plugins: Vec::new(),
            recent_plugins: Vec::new(),
            presets: Default::default(),
            show_start_screen: true,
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
        settings.producer_width = settings.producer_width.clamp(310., 560.);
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
        settings.devices_under_height = if settings.devices_under_height.is_finite() {
            settings
                .devices_under_height
                .clamp(DEVICES_UNDER_MIN_HEIGHT, DEVICES_UNDER_MAX_HEIGHT)
        } else {
            defaults.devices_under_height
        };
        settings.favorite_plugins.retain(|id| !id.is_empty());
        settings.favorite_plugins.sort();
        settings.favorite_plugins.dedup();
        let mut seen = std::collections::HashSet::new();
        settings
            .recent_plugins
            .retain(|id| !id.is_empty() && seen.insert(id.clone()));
        settings.recent_plugins.truncate(MAX_RECENT_PLUGINS);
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
    fn test_data_allocation_never_removes_a_foreign_prefixed_directory() {
        let parent = tempfile::tempdir().unwrap();
        let foreign = parent.path().join("overdaw-ui-tests-foreign-active");
        std::fs::create_dir(&foreign).unwrap();
        let marker = foreign.join("unrelated-project.json");
        std::fs::write(&marker, b"keep this external sentinel").unwrap();
        #[cfg(unix)]
        {
            let old = std::time::SystemTime::now() - std::time::Duration::from_secs(172_800);
            std::fs::File::open(&foreign)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(old))
                .unwrap();
        }
        let own = new_test_data_dir(parent.path());
        let own_path = own.path().to_owned();
        assert_ne!(own_path, foreign);
        assert_eq!(
            std::fs::read(&marker).unwrap(),
            b"keep this external sentinel"
        );
        drop(own);
        assert!(!own_path.exists());
        assert_eq!(
            std::fs::read(&marker).unwrap(),
            b"keep this external sentinel"
        );
    }

    #[test]
    fn tests_never_use_the_real_data_folder() {
        let real = daw_save::data_dir().expect("user data folder");
        let settings = AppSettings::path().unwrap();
        let recordings = crate::recording::recordings_dir(None);
        for path in [&settings, &recordings] {
            assert!(!path.starts_with(&real), "{path:?}");
            assert!(path.starts_with(std::env::temp_dir()), "{path:?}");
        }
        // Saving through the app lands there too.
        crate::DawApp::new().save_settings();
        assert!(settings.is_file());
    }

    #[test]
    fn settings_round_trip_and_sanitize() {
        let dir = std::env::temp_dir().join(format!("overdaw-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        let saved = AppSettings {
            studio: Default::default(),
            shortcuts: Default::default(),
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
            midi_overdub: true,
            arm_follows_selection: false,
            midi_input_ports: vec!["Keys".to_owned()],
            midi_output_ports: vec!["Synth".to_owned()],
            input_device: Some("Mic".to_owned()),
            input_channels: daw_engine::InputChannelMap::Mono(2),
            audio_setup_complete: true,
            output_backend: Some("Driver".into()),
            output_device: Some("Interface".into()),
            audio_safe_mode: true,
            output_sample_rate: Some(48_000),
            output_buffer_size: Some(256),
            record_offset_ms: 12.0,
            calibrated_path: None,
            sample_folders: vec![PathBuf::from("samples")],
            starter_sounds_added: true,
            sample_browser_open: true,
            favorite_samples: vec![PathBuf::from("fav.wav")],
            mixer_tab: true,
            mixer_strip_size: crate::mixer::StripSize::Expanded,
            arrange_panes: crate::app_state::Panes::Editor,
            producer_width: 452.,
            coproducer_enabled: false,
            coproducer_follow_ai: false,
            coproducer_read_only: true,
            coproducer_propose_only: true,
            reduce_motion: true,
            appearance: crate::theme::themes::Appearance {
                theme: crate::theme::themes::Theme::Ember,
                accent: Some(crate::theme::themes::Accent::Ice),
            },
            devices_under_editor: true,
            devices_under_height: 300.0,
            favorite_plugins: vec!["org.overdaw.eq".to_owned()],
            recent_plugins: vec!["org.overdaw.fm-keys".to_owned()],
            presets: serde_json::from_str(r#"{"auto_preview":false,"favorites":[{"plugin":"org.overdaw.drums","name":"Studio Kit"}],"recent":[{"plugin":"org.overdaw.fm-keys","name":"Warm Tine"}]}"#).unwrap(),
            show_start_screen: false,
        };
        saved.save_to(&path).unwrap();
        assert_eq!(AppSettings::load_from(&path), Some(saved));

        std::fs::write(
            &path,
            r#"{"metronome_gain": 7.0, "count_in_bars": 9, "ui_zoom": 9.0, "inspector_width": 10.0, "output_sample_rate": 12345, "output_buffer_size": 99999, "favorite_samples": ["b.wav", "a.wav", "b.wav", ""], "devices_under_height": 5000.0, "favorite_plugins": ["b", "a", "b", ""], "recent_plugins": ["x", "y", "x", "", "a", "b", "c", "d", "e", "f", "g"]}"#,
        )
        .unwrap();
        let loaded = AppSettings::load_from(&path).unwrap();
        // Settings from before themes keep the look they had.
        assert_eq!(loaded.appearance, Default::default());
        assert!(loaded.audio_setup_complete);
        assert!(!AppSettings::default().audio_setup_complete);
        assert_eq!(loaded.metronome_gain, 1.0);
        assert_eq!(loaded.count_in_bars, 2);
        assert_eq!(loaded.ui_zoom, 2.5);
        assert_eq!(loaded.inspector_width, 240.0);
        assert_eq!(loaded.producer_width, 380.);
        assert_eq!(loaded.arrange_panes, crate::app_state::Panes::Split);
        assert_eq!(loaded.mixer_strip_size, crate::mixer::StripSize::Standard);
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
        assert!(
            !loaded.devices_under_editor,
            "older settings keep Devices in its tab"
        );
        assert_eq!(loaded.devices_under_height, DEVICES_UNDER_MAX_HEIGHT);
        assert_eq!(
            loaded.favorite_plugins,
            vec!["a".to_owned(), "b".to_owned()]
        );
        assert_eq!(
            loaded.recent_plugins,
            ["x", "y", "a", "b", "c", "d", "e", "f"].map(str::to_owned),
            "recents keep their order, drop repeats and empties, and stop at {MAX_RECENT_PLUGINS}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
