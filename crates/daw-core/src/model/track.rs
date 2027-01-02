//! Tracks and what hangs off them: plug-in configs, kinds, sends, MIDI Learn, modulators and Note FX.

use super::*;

/// Serializable reference and saved binary state for a hosted plug-in mounted on a track.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClapPluginConfig {
    /// Path to the installed bundle or the built-in bundle identifier.
    pub bundle_path: String,
    /// CLAP identifier or a format-prefixed VST3 or Audio Unit class ID.
    pub plugin_id: String,
    /// Display name cached for UI when offline or before rescanning.
    #[serde(default)]
    pub plugin_name: String,
    /// Bypass flag for this mounted plugin.
    #[serde(default)]
    pub bypassed: bool,
    /// Run this plug-in's audio in a separate host process (crash/hang
    /// isolation). Older projects retain their saved CLAP hosting mode.
    #[serde(default)]
    pub isolated: bool,
    /// Opaque plug-in state or fallback parameter snapshot. Serializes as a
    /// base64 string; legacy integer-array JSON still deserializes.
    #[serde(default, with = "state_blob_serde")]
    pub state_blob: std::sync::Arc<[u8]>,
    /// Track whose post-fader output duck-drives this effect's sidechain
    /// detector (overrides the effect's own input when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidechain_track_id: Option<u64>,
    /// Stable identity of this mounted instance within its chain. Automation
    /// lanes, modulator targets and MIDI mappings reference plug-ins by this
    /// ID, so inserting, removing or reordering a chain cannot re-point
    /// them; positional `slot` fields are derived from it
    /// ([`Project::normalize_plugin_refs`]). `0` = not yet assigned.
    #[serde(default)]
    pub uid: u64,
}

/// Serde shim for `state_blob`: base64 string on write; base64 string,
/// legacy `u8` array, or null/unit on read.
mod state_blob_serde {
    use super::MAX_STATE_BLOB_BYTES;
    use serde::de::{self, SeqAccess, Visitor};
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        blob: &std::sync::Arc<[u8]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        if blob.len() > MAX_STATE_BLOB_BYTES {
            return Err(serde::ser::Error::custom(
                "state_blob exceeds the 64 MiB size limit; project was not saved",
            ));
        }
        serializer.serialize_str(&crate::base64::encode(blob))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<std::sync::Arc<[u8]>, D::Error> {
        struct BlobVisitor;

        impl<'de> Visitor<'de> for BlobVisitor {
            type Value = std::sync::Arc<[u8]>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a base64 string or array of bytes")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                if value.len() > MAX_STATE_BLOB_BYTES.div_ceil(3).saturating_mul(4) {
                    return Err(de::Error::custom(
                        "state_blob exceeds the 64 MiB size limit",
                    ));
                }
                let bytes = crate::base64::decode(value)
                    .map_err(|()| de::Error::custom("invalid base64 in state_blob"))?;
                if bytes.len() > MAX_STATE_BLOB_BYTES {
                    return Err(de::Error::custom(
                        "state_blob exceeds the 64 MiB size limit",
                    ));
                }
                Ok(std::sync::Arc::from(bytes.into_boxed_slice()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut bytes = Vec::new();
                while let Some(byte) = seq.next_element::<u8>()? {
                    if bytes.len() >= MAX_STATE_BLOB_BYTES {
                        return Err(de::Error::custom(
                            "state_blob exceeds the 64 MiB size limit",
                        ));
                    }
                    bytes.push(byte);
                }
                Ok(bytes.into())
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(std::sync::Arc::default())
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(std::sync::Arc::default())
            }
        }

        deserializer.deserialize_any(BlobVisitor)
    }
}

impl ClapPluginConfig {
    /// Returns `true` when both the bundle path and plugin ID are non-empty.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.bundle_path.trim().is_empty() && !self.plugin_id.trim().is_empty()
    }
}

/// Which live input feeds an armed track while recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TrackInputSource {
    #[default]
    Midi,
    /// Stereo pair starting at the given 0-based hardware channel.
    AudioStereo(u16),
    /// One 0-based hardware channel, recorded to both sides.
    AudioMono(u16),
}

/// What a track carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TrackKind {
    /// MIDI and audio clips played through the built-in synth or a CLAP instrument.
    #[default]
    Instrument,
    /// Submix bus: no clips; sums every track whose `output_bus` points here.
    Group,
    /// No clips: its input is the sum of other tracks' sends (reverb / delay buses).
    Return,
    /// A fader only: no clips and no audio. Scales the gain of every track
    /// whose `vca` points here.
    Vca,
}

impl TrackKind {
    /// Dropdown label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Instrument => "Instrument",
            Self::Group => "Group",
            Self::Return => "Return",
            Self::Vca => "VCA",
        }
    }
}

/// Maximum number of group (submix) buses.
pub const MAX_GROUPS: usize = 16;

/// Maximum number of VCA faders.
pub const MAX_VCAS: usize = 16;

/// A track's engine routing: kind, output bus, direct hardware pair, and
/// sends `(return_id, level, pre_fader)` padded with zero slots.
pub type TrackRouting = (
    TrackKind,
    Option<u64>,
    Option<u8>,
    [(u64, f32, bool); MAX_RETURNS],
);

/// A send from one track to a return track.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrackSend {
    pub return_id: u64,
    /// Linear gain, `0.0..=1.0`.
    pub level: f32,
    /// Tap before the track fader (true) or after it (false, default).
    #[serde(default)]
    pub pre_fader: bool,
}

/// Breakpoint automation for one send level.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SendLane {
    pub return_id: u64,
    pub lane: AutomationLane,
}

/// Hardware gesture that can drive a MIDI Learn mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MidiLearnSourceKind {
    Cc(u8),
    Note(u8),
}

/// Source of one MIDI Learn mapping, including its channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MidiControlSource {
    /// `0..=15`.
    pub channel: u8,
    pub kind: MidiLearnSourceKind,
}

/// Destination a learned CC/note drives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MidiLearnTarget {
    TransportPlay,
    TransportStop,
    TransportRecord,
    MasterVolume,
    TrackVolume {
        track_id: u64,
    },
    TrackPan {
        track_id: u64,
    },
    TrackMute {
        track_id: u64,
    },
    TrackSolo {
        track_id: u64,
    },
    TrackSend {
        track_id: u64,
        return_id: u64,
    },
    TrackMacro {
        track_id: u64,
        mod_index: u8,
    },
    ClapParam {
        track_id: u64,
        /// Derived from `plugin_uid` (see [`Project::normalize_plugin_refs`]).
        slot: u8,
        param_id: u32,
        /// Stable [`ClapPluginConfig::uid`] of the plug-in (`0` = unbound).
        #[serde(default)]
        plugin_uid: u64,
    },
}

const fn default_one() -> f32 {
    1.0
}

/// One MIDI Learn mapping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MidiMapping {
    pub source: MidiControlSource,
    pub target: MidiLearnTarget,
    #[serde(default)]
    pub min: f32,
    #[serde(default = "default_one")]
    pub max: f32,
    #[serde(default)]
    pub invert: bool,
}

/// LFO waveform shapes for host modulators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LfoShape {
    #[default]
    Sine,
    Triangle,
    Square,
    Saw,
}

/// A modulation source evaluated on the audio thread (normalized `-1..=1`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ModSource {
    Lfo {
        shape: LfoShape,
        rate_hz: f32,
        /// Tempo-synced rate in beats, overriding `rate_hz` when set.
        sync_beats: Option<f32>,
        phase: f32,
    },
    EnvFollower {
        source_track_id: Option<u64>,
        attack_ms: f32,
        release_ms: f32,
    },
    Macro {
        value: f32,
    },
}

/// One modulation destination: plug-in `slot` (0 = instrument, n+1 = effect n),
/// parameter id, and bipolar depth (`-1..=1` of the parameter range).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModTarget {
    /// Derived from `plugin_uid` (see [`Project::normalize_plugin_refs`]).
    pub slot: u8,
    pub param_id: u32,
    pub depth: f32,
    /// Stable [`ClapPluginConfig::uid`] of the target plug-in (`0` = unbound).
    #[serde(default)]
    pub plugin_uid: u64,
}

/// A host modulator and its targets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackModulator {
    pub source: ModSource,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<ModTarget>,
}

impl TrackModulator {
    /// Compiles to the fixed-size RT representation carried by
    /// `Command::SetTrackModulators` (dropping a `Vec` payload on the
    /// audio thread would deallocate there).
    #[must_use]
    pub fn to_fixed(&self) -> FixedTrackModulator {
        let mut targets = [ModTarget {
            slot: 0,
            param_id: 0,
            depth: 0.0,
            plugin_uid: 0,
        }; MAX_MOD_TARGETS];
        let count = self.targets.len().min(MAX_MOD_TARGETS);
        targets[..count].copy_from_slice(&self.targets[..count]);
        FixedTrackModulator {
            source: self.source,
            targets,
            target_count: count as u8,
        }
    }
}

/// Fixed-size `Copy` form of [`TrackModulator`] for RT-safe commands:
/// at most [`MAX_MOD_TARGETS`] targets, `target_count` of them valid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixedTrackModulator {
    pub source: ModSource,
    pub targets: [ModTarget; MAX_MOD_TARGETS],
    pub target_count: u8,
}

/// Arpeggiator direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ArpMode {
    #[default]
    Up,
    Down,
    UpDown,
    Random,
}

/// A pre-instrument note effect (runs before synth / CLAP instrument dispatch).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum NoteFxConfig {
    Arpeggiator {
        enabled: bool,
        rate: GridDivision,
        mode: ArpMode,
        octaves: u8,
        gate: f32,
    },
    Chord {
        enabled: bool,
        intervals: [i8; 4],
    },
    ScaleEnforcer {
        enabled: bool,
        root: u8,
        kind: u8,
    },
    NoteChance {
        enabled: bool,
        probability: f32,
    },
}

impl NoteFxConfig {
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        match self {
            Self::Arpeggiator { enabled, .. }
            | Self::Chord { enabled, .. }
            | Self::ScaleEnforcer { enabled, .. }
            | Self::NoteChance { enabled, .. } => *enabled,
        }
    }
}

/// A single instrument/MIDI + audio clip track in a project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: u64,
    pub name: String,
    pub volume: f32,
    pub pan: f32,
    pub muted: bool,
    pub solo: bool,
    #[serde(default)]
    pub armed: bool,
    /// Zero leaves audio editing independent of other tracks.
    #[serde(default)]
    pub edit_group: u8,
    /// Slash-separated arrangement path, independent of signal routing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
    /// Arrangement row height in UI points, set by dragging the track
    /// header's bottom edge. `None` follows the global row size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_height: Option<f32>,
    #[serde(default = "default_true")]
    pub monitor_input: bool,
    pub patch: SynthPatch,
    #[serde(default)]
    pub filter: FilterParams,
    pub clips: Vec<Clip>,
    #[serde(default)]
    pub audio_clips: Vec<AudioClip>,
    /// Saved versions of the take choices, to switch between.
    #[serde(default, skip_serializing_if = "TakeVersions::is_empty")]
    pub take_versions: Shared<TakeVersions>,
    /// Post-fader render used while the original clips and plug-ins are frozen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<AudioClip>,
    #[serde(default)]
    pub clap_instrument: Option<ClapPluginConfig>,
    /// Insert effects, processed in order (at most [`MAX_TRACK_EFFECTS`]).
    #[serde(default)]
    pub clap_effects: Vec<ClapPluginConfig>,
    /// Single insert effect written by older versions; moved into `clap_effects` on load.
    #[serde(default, rename = "clap_effect", skip_serializing)]
    pub legacy_clap_effect: Option<ClapPluginConfig>,
    /// Instrument track, or a return track fed by other tracks' sends.
    #[serde(default)]
    pub kind: TrackKind,
    /// Group bus this track sums into (`None` = Master).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_bus: Option<u64>,
    /// Direct stereo hardware output pair (`None` = route to `output_bus`/Master).
    /// Pair `n` feeds hardware channels `2n+1` and `2n+2` and bypasses the Master fader,
    /// inserts and mono check. Mutually exclusive with `output_bus`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_output: Option<u8>,
    /// Live automation write mode override; `None` follows the global
    /// toolbar mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_mode: Option<AutomationMode>,
    /// VCA fader that scales this track's gain (`None` = no VCA).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vca: Option<u64>,
    /// Post-fader sends to return tracks.
    #[serde(default)]
    pub sends: Vec<TrackSend>,
    /// Send-level automation lanes (at most [`MAX_RETURNS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub send_automation: Vec<SendLane>,
    /// Slot in the UI's track color palette (`0..TRACK_COLOR_COUNT`). Stored so a track
    /// keeps its color when others are added, removed, or reordered.
    #[serde(default)]
    pub color: Option<u8>,
    /// Fader automation (linear gain, `0.0..=1.5`).
    #[serde(default)]
    pub volume_automation: AutomationLane,
    /// Pan automation (`-1.0..=1.0`).
    #[serde(default)]
    pub pan_automation: AutomationLane,
    /// Plug-in parameter automation lanes (at most [`MAX_PARAM_LANES`]).
    #[serde(default)]
    pub param_automation: Vec<ParamLane>,
    /// Pre-fader input trim in dB (`-24.0..=24.0`, default unity).
    #[serde(default)]
    pub input_trim_db: f32,
    /// Invert polarity (multiply both channels by -1), pre-fader.
    #[serde(default)]
    pub phase_invert: bool,
    /// Stereo width via M/S scaling (`0.0` = mono, `1.0` = natural, `2.0` = wide).
    #[serde(default = "default_stereo_width")]
    pub stereo_width: f32,
    /// Host modulators driving CLAP PARAM_MOD targets (at most [`MAX_MODULATORS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modulators: Vec<TrackModulator>,
    /// Pre-instrument note effects (arp/chord/scale/chance), at most [`MAX_NOTE_FX`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_fx: Vec<NoteFxConfig>,
    /// MIDI input port name filter (`None` = every enabled port).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_input_port: Option<String>,
    /// MIDI input channel filter (`None` = omni).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_input_channel: Option<u8>,
    /// MIDI output port name (`None` = no hardware output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_output_port: Option<String>,
    /// MIDI output channel (`0..=15`).
    #[serde(default)]
    pub midi_output_channel: u8,
    /// Live recording input source.
    #[serde(default)]
    pub input_source: TrackInputSource,
}

const fn default_stereo_width() -> f32 {
    1.0
}

impl Track {
    /// A fresh instrument track with default settings.
    #[must_use]
    pub fn new(id: u64, name: impl Into<String>, color: u8) -> Self {
        Self {
            id,
            name: name.into(),
            volume: 1.0,
            pan: 0.0,
            muted: false,
            solo: false,
            armed: false,
            monitor_input: true,
            patch: SynthPatch::default(),
            filter: FilterParams::default(),
            clips: Vec::new(),
            audio_clips: Vec::new(),
            take_versions: Default::default(),
            frozen: None,
            clap_instrument: None,
            clap_effects: Vec::new(),
            legacy_clap_effect: None,
            kind: TrackKind::Instrument,
            output_bus: None,
            hardware_output: None,
            automation_mode: None,
            vca: None,
            edit_group: 0,
            folder: String::new(),
            lane_height: None,
            sends: Vec::new(),
            send_automation: Vec::new(),
            color: Some(color),
            volume_automation: AutomationLane::default(),
            pan_automation: AutomationLane::default(),
            param_automation: Vec::new(),
            input_trim_db: 0.0,
            phase_invert: false,
            stereo_width: 1.0,
            modulators: Vec::new(),
            note_fx: Vec::new(),
            midi_input_port: None,
            midi_input_channel: None,
            midi_output_port: None,
            midi_output_channel: 0,
            input_source: TrackInputSource::Midi,
        }
    }

    #[must_use]
    pub fn is_return(&self) -> bool {
        self.kind == TrackKind::Return
    }

    #[must_use]
    pub fn is_group(&self) -> bool {
        self.kind == TrackKind::Group
    }

    #[must_use]
    pub fn is_vca(&self) -> bool {
        self.kind == TrackKind::Vca
    }

    #[must_use]
    pub fn is_frozen(&self) -> bool {
        self.frozen.is_some()
    }

    #[must_use]
    pub fn accepts_clips(&self) -> bool {
        !self.is_return() && !self.is_group() && !self.is_vca() && !self.is_frozen()
    }

    /// Whether this track stays audible under solo (pure model twin of the
    /// engine's `TrackMixer::solo_audible`). Two passes so soloing one member
    /// of a group never un-mutes its siblings: first propagate downward from
    /// explicitly soloed buses to their descendants, then upward from that set
    /// through `output_bus` and active sends to the ancestor buses/returns
    /// that must render it.
    #[must_use]
    pub fn solo_audible(self_track: &Track, tracks: &[Shared<Track>]) -> bool {
        if self_track.solo {
            return true;
        }
        let mut audible = vec![false; tracks.len()];
        for (index, track) in tracks.iter().enumerate() {
            audible[index] = track.solo && !track.is_return();
        }
        if !audible.iter().any(|&a| a) {
            return false;
        }
        // Pass 1: a soloed bus brings all of its descendants with it.
        loop {
            let mut grew = false;
            for (index, track) in tracks.iter().enumerate() {
                if audible[index] {
                    continue;
                }
                let parent_audible = track.output_bus.is_some_and(|bus| {
                    tracks
                        .iter()
                        .zip(&audible)
                        .any(|(parent, &a)| a && parent.id == bus)
                });
                if parent_audible {
                    audible[index] = true;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        // Pass 2: open the buses/returns carrying an audible signal, without
        // pulling in their other children (pass 1 already finished).
        loop {
            let mut grew = false;
            for (index, track) in tracks.iter().enumerate() {
                if audible[index] {
                    continue;
                }
                let ancestor_of_audible = tracks
                    .iter()
                    .zip(&audible)
                    .any(|(child, &a)| a && child.output_bus == Some(track.id));
                let fed_by_audible = tracks.iter().zip(&audible).any(|(source, &a)| {
                    if !a {
                        return false;
                    }
                    source
                        .sends
                        .iter()
                        .any(|send| send.return_id == track.id && send.level > 0.0)
                        || source
                            .send_automation
                            .iter()
                            .any(|lane| lane.return_id == track.id && lane.lane.is_active())
                });
                if ancestor_of_audible || fed_by_audible {
                    audible[index] = true;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        tracks
            .iter()
            .zip(&audible)
            .any(|(t, &a)| a && t.id == self_track.id)
    }

    /// Audio referenced by the project, including the frozen render and its source clips.
    pub fn media_clips(&self) -> impl Iterator<Item = &AudioClip> {
        self.audio_clips.iter().chain(&self.frozen)
    }

    /// Clips inside the saved take versions.
    pub fn version_clips(&self) -> impl Iterator<Item = &AudioClip> {
        self.take_versions.saved.iter().flat_map(|v| &v.clips)
    }

    /// [`Self::version_clips`] for an edit that reaches every saved clip.
    /// Leaves a track without versions shared.
    pub fn version_clips_mut(&mut self) -> impl Iterator<Item = &mut AudioClip> {
        let versions = (!self.take_versions.saved.is_empty()).then(|| &mut *self.take_versions);
        versions
            .into_iter()
            .flat_map(|versions| &mut versions.saved)
            .flat_map(|version| &mut version.clips)
    }

    /// Replaces the audio clips, here and in every saved version, with
    /// `change` of them.
    pub(super) fn change_audio_clips(
        &mut self,
        mut change: impl FnMut(Vec<AudioClip>) -> Vec<AudioClip>,
    ) {
        self.audio_clips = change(std::mem::take(&mut self.audio_clips));
        self.change_version_clips(change);
    }

    /// Replaces the clips of every saved version with `change` of them.
    /// Versions left without a clip are dropped.
    pub(super) fn change_version_clips(
        &mut self,
        mut change: impl FnMut(Vec<AudioClip>) -> Vec<AudioClip>,
    ) {
        if self.take_versions.saved.is_empty() {
            return;
        }
        let versions = &mut *self.take_versions;
        for version in &mut versions.saved {
            version.clips = change(std::mem::take(&mut version.clips));
        }
        versions.tidy();
    }

    /// MIDI clips inside the saved take versions.
    pub fn version_midi(&self) -> impl Iterator<Item = &Clip> {
        self.take_versions.saved.iter().flat_map(|v| &v.midi)
    }

    /// [`Self::change_version_clips`] for the MIDI clips.
    pub(super) fn change_version_midi(&mut self, mut change: impl FnMut(Vec<Clip>) -> Vec<Clip>) {
        if self.version_midi().next().is_none() {
            return;
        }
        let versions = &mut *self.take_versions;
        for version in &mut versions.saved {
            version.midi = change(std::mem::take(&mut version.midi));
        }
        versions.tidy();
    }

    /// Whether any clip, audio or MIDI, offers two or more takes.
    #[must_use]
    pub fn has_take_choice(&self) -> bool {
        self.audio_clips.iter().any(|c| c.takes.len() > 1)
            || self.clips.iter().any(|c| c.takes.len() > 1)
    }

    pub(super) fn max_version_id(&self) -> u64 {
        let clips = self.take_versions.saved.iter().flat_map(|v| {
            std::iter::once(v.id)
                .chain(v.clips.iter().map(|c| c.id))
                .chain(v.phrases.iter().map(|p| p.id))
        });
        clips
            .chain(self.version_midi().flat_map(Clip::ids))
            .max()
            .unwrap_or(0)
    }

    /// Every referenced media path: each clip's active file plus every
    /// alternate take's file (frozen render and saved take versions
    /// included). Use this — not just `media_clips()` — wherever a path must
    /// be protected from overwrite, retained in cache, or checked for
    /// references, so inactive takes can never be mistaken for free space.
    pub fn all_media_paths(&self) -> impl Iterator<Item = &str> {
        self.media_clips()
            .chain(self.version_clips())
            .flat_map(|clip| {
                std::iter::once(clip.file_path.as_str())
                    .chain(clip.takes.iter().map(|take| take.file_path.as_str()))
            })
    }

    /// Rewrites every path [`Self::all_media_paths`] lists.
    pub fn for_each_media_path(&mut self, mut rewrite: impl FnMut(&mut String)) {
        let mut in_clip = |clip: &mut AudioClip| {
            rewrite(&mut clip.file_path);
            for take in &mut clip.takes {
                rewrite(&mut take.file_path);
            }
        };
        self.audio_clips
            .iter_mut()
            .chain(&mut self.frozen)
            .for_each(&mut in_clip);
        self.version_clips_mut().for_each(in_clip);
    }

    /// Fixed-size modulator list for RT-safe engine commands.
    #[must_use]
    pub fn fixed_modulators(&self) -> [Option<FixedTrackModulator>; MAX_MODULATORS] {
        let mut out = [None; MAX_MODULATORS];
        for (index, modulator) in self.modulators.iter().take(MAX_MODULATORS).enumerate() {
            out[index] = Some(modulator.to_fixed());
        }
        out
    }

    /// Fixed-size note-FX list for RT-safe engine commands.
    #[must_use]
    pub fn fixed_note_fx(&self) -> [Option<NoteFxConfig>; MAX_NOTE_FX] {
        let mut out = [None; MAX_NOTE_FX];
        for (index, config) in self.note_fx.iter().take(MAX_NOTE_FX).enumerate() {
            out[index] = Some(*config);
        }
        out
    }

    /// Audio the engine plays in the current state.
    pub fn playback_audio_clips(&self) -> &[AudioClip] {
        self.frozen
            .as_ref()
            .map_or(self.audio_clips.as_slice(), std::slice::from_ref)
    }

    /// Engine routing: kind, output bus, direct hardware pair, and sends
    /// `(return_id, level, pre_fader)` padded with zero slots.
    #[must_use]
    pub fn routing(&self) -> TrackRouting {
        let mut sends = [(0, 0.0, false); MAX_RETURNS];
        let mut count = 0;
        for send in &self.sends {
            if count >= MAX_RETURNS {
                break;
            }
            sends[count] = (send.return_id, send.level, send.pre_fader);
            count += 1;
        }
        // An automated send may have no static entry (its fader sits at
        // zero on a post-fader send): route it at level 0 so the
        // engine can still evaluate its lane.
        for lane in &self.send_automation {
            if count >= MAX_RETURNS || self.sends.iter().any(|s| s.return_id == lane.return_id) {
                continue;
            }
            sends[count] = (lane.return_id, 0.0, false);
            count += 1;
        }
        (self.kind, self.output_bus, self.hardware_output, sends)
    }

    /// Adjust only the level. A pre-fader cue stays pre-fader through silence.
    pub fn set_send(&mut self, return_id: u64, level: f32) {
        let pre_fader = self
            .sends
            .iter()
            .any(|s| s.return_id == return_id && s.pre_fader);
        self.set_send_with_tap(TrackSend {
            return_id,
            level,
            pre_fader,
        });
    }

    /// Store a send on an already validated route. Zero Post is the default
    /// (no entry); zero Pre is a real tap setting, even when automation is
    /// the only thing driving the return.
    pub fn set_send_with_tap(&mut self, mut send: TrackSend) {
        send.level = if send.level.is_finite() {
            send.level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self
            .sends
            .iter()
            .position(|s| s.return_id == send.return_id)
        {
            Some(i) if send.level == 0.0 && !send.pre_fader => {
                self.sends.remove(i);
            }
            Some(i) => self.sends[i] = send,
            None if (send.level > 0.0 || send.pre_fader) && self.sends.len() < MAX_RETURNS => {
                self.sends.push(send);
            }
            None => {}
        }
    }

    /// Index of the automation lane for `param_id` on plug-in `slot`, if there is one.
    #[must_use]
    pub fn param_lane_index(&self, slot: u8, param_id: u32) -> Option<usize> {
        self.param_automation
            .iter()
            .position(|p| p.slot == slot && p.param_id == param_id)
    }

    /// Plug-in id hosted at `slot` (0 = instrument, n+1 = effect n), if any.
    #[must_use]
    pub fn plugin_id_at_slot(&self, slot: u8) -> Option<&str> {
        match slot {
            0 => self
                .clap_instrument
                .as_ref()
                .map(|cfg| cfg.plugin_id.as_str()),
            n => self
                .clap_effects
                .get(usize::from(n - 1))
                .map(|cfg| cfg.plugin_id.as_str()),
        }
    }

    /// Send level to `return_id` (0 when there is no send).
    #[must_use]
    pub fn send_level(&self, return_id: u64) -> f32 {
        self.sends
            .iter()
            .find(|send| send.return_id == return_id)
            .map_or(0.0, |send| send.level)
    }
}
