//! Core musical project data structures.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::command::{NoteEvent, NoteEventKind, ParamAutomation, SequenceData, TrackAutomation};
use crate::midi::ImportedMidi;
use crate::shared::Shared;
use crate::tempo::{TempoMap, TempoPoint, normalize_tempo_points};
use crate::time::{DEFAULT_BPM, GridDivision, LoopRegion, PPQ, TimeSignature, clamp_bpm};

mod automation;
mod automation_edit;
mod budget;
mod clip;
mod clip_edit;
pub use clip_edit::LinkedAudioEdit;
mod comp_expression;
mod compile;
mod control_time;
mod instrument;
mod note_edit;
mod performance;
pub use performance::*;
mod persistence;
mod phrase_links;
mod pitch_inversion;
pub use phrase_links::{PhraseLink, PhraseNews, Unlinked};
mod placement;
pub use placement::{ClipPlacement, TimelineClip};
mod production;
pub use production::*;
mod routing;
pub use routing::{SubmixError, SubmixOutput};
mod sanitize;
mod sections;
pub use sections::SongSection;
mod song_lab;
mod split;
pub use song_lab::*;
pub use split::RangePiece;
mod take_stack;
pub use take_stack::{OverdubbedComp, ReplacedClips};
mod take_versions;
pub use take_versions::*;
mod time_edit;
mod track;
mod tracks;
pub use automation::*;
pub use clip::*;
pub use instrument::*;
pub use track::*;
#[cfg(test)]
mod tests;

/// Maximum number of host modulators per track.
pub const MAX_MODULATORS: usize = 4;
/// Maximum modulation targets per modulator.
pub const MAX_MOD_TARGETS: usize = 4;
/// Maximum pre-instrument note-FX modules per track.
pub const MAX_NOTE_FX: usize = 4;

/// Maximum number of pre-allocated tracks (including buses) supported by the audio mixer.
pub const MAX_TRACKS: usize = 128;
/// Longest track folder name kept, in characters (longer names are cut on load).
pub const MAX_FOLDER_CHARS: usize = 96;
/// Smallest arrangement row a track can be resized to, in UI points.
pub const MIN_LANE_HEIGHT: f32 = 32.0;
/// Largest arrangement row a track can be resized to, in UI points.
pub const MAX_LANE_HEIGHT: f32 = 240.0;
/// Insert-effect slots in each track's CLAP chain.
pub const MAX_TRACK_EFFECTS: usize = 16;
/// Return (send effect) tracks a project may have.
pub const MAX_RETURNS: usize = 16;
/// Maximum number of stereo hardware output pairs the mixer can address.
pub const MAX_OUTPUT_PAIRS: usize = 8;
/// Maximum interleaved output channels passed to the mixer (`MAX_OUTPUT_PAIRS` stereo pairs).
pub const MAX_OUTPUT_CHANNELS: usize = MAX_OUTPUT_PAIRS * 2;
pub const MAX_MIDI_IN_PORTS: usize = 8;
pub const MAX_MIDI_OUT_PORTS: usize = 8;
pub const MAX_MIDI_MAPPINGS: usize = 256;
/// Most plug-in parameter automation lanes per track or on the master.
pub const MAX_PARAM_LANES: usize = 64;
/// Maximum loop repetitions expanded for any single clip.
pub const MAX_LOOP_ITERATIONS_PER_CLIP: u64 = 4_096;
/// Maximum compiled note events (on/off pairs count as two) per project.
pub const MAX_COMPILED_NOTE_EVENTS: usize = 250_000;
/// Maximum compiled control events per project.
pub const MAX_COMPILED_CONTROL_EVENTS: usize = 250_000;
/// Maximum scheduled audio-clip entries per project schedule.
pub const MAX_SCHEDULED_AUDIO_CLIPS: usize = 65_536;
/// Maximum decoded plug-in state blob accepted from project JSON.
pub const MAX_STATE_BLOB_BYTES: usize = 64 * 1024 * 1024;

/// Longest looped-clip length (ticks) for a given cycle at the iteration cap.
fn loop_max_length(cycle: u64) -> u64 {
    cycle.max(1).saturating_mul(MAX_LOOP_ITERATIONS_PER_CLIP)
}
/// Pseudo track id for the master bus plug-in rack (never a real track).
pub const MASTER_BUS_ID: u64 = u64::MAX;

/// Number of track colors in the UI palette.
pub const TRACK_COLOR_COUNT: u8 = 8;

const fn default_true() -> bool {
    true
}

/// Transport state persisted with the project and mirrored in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TransportState {
    pub playing: bool,
    pub bpm: f64,
    pub loop_region: LoopRegion,
    #[serde(default)]
    pub punch_region: crate::time::PunchRegion,
    pub time_signature: TimeSignature,
    pub playhead_tick: u64,
}

impl Default for TransportState {
    fn default() -> Self {
        Self {
            playing: false,
            bpm: DEFAULT_BPM,
            loop_region: LoopRegion::default(),
            punch_region: crate::time::PunchRegion::default(),
            time_signature: TimeSignature::FOUR_FOUR,
            playhead_tick: 0,
        }
    }
}

/// Current on-disk project schema version. Legacy files without
/// `format_version` deserialize as 0 and upgrade silently; files from a
/// newer version are rejected so they cannot be silently downgraded.
/// Format 4 added meter changes and editable step patterns; format 5 adds
/// per-note/controller channels and pressure, MPE zones, mix snapshots,
/// folders/edit groups and recording gap metadata; format 6 adds VCA faders
/// and the Write/Trim automation modes. Format 7 preserves an enabled creative
/// journal's identity. Format 8 preserves fade offsets on audio clips split
/// inside a fade. Songs without newer features are still written as format
/// 5, 6, or 7 (see [`Project::required_format_version`]).
pub const CURRENT_FORMAT_VERSION: u32 = 8;

/// A device card operation on the active and inactive sounds.
#[derive(Clone, Copy)]
pub enum CompareAction {
    Switch,
    Copy,
}

/// Session-only A/B state. The active sound always lives in the plug-in
/// config, so all editors and automation continue to edit it directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceComparison {
    pub plugin_id: String,
    pub bundle_path: String,
    pub active_b: bool,
    pub inactive: std::sync::Arc<[u8]>,
}

impl DeviceComparison {
    /// Capture the current sound before switching or overwriting the other
    /// side. The first switch seeds both slots from the live device.
    #[must_use]
    pub fn apply(
        cfg: &mut ClapPluginConfig,
        previous: Option<&Self>,
        action: CompareAction,
    ) -> Self {
        let previous = previous.filter(|state| state.matches(cfg));
        let mut comparison = Self {
            plugin_id: cfg.plugin_id.clone(),
            bundle_path: cfg.bundle_path.clone(),
            active_b: previous.is_some_and(|state| state.active_b),
            inactive: cfg.state_blob.clone(),
        };
        if matches!(action, CompareAction::Switch) {
            if let Some(previous) = previous {
                cfg.state_blob = previous.inactive.clone();
            }
            comparison.active_b = !comparison.active_b;
        }
        comparison
    }

    #[must_use]
    pub fn matches(&self, cfg: &ClapPluginConfig) -> bool {
        self.plugin_id == cfg.plugin_id && self.bundle_path == cfg.bundle_path
    }
}

/// Top-level DAW project document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// Optional prototype metadata. The playable events remain ordinary clips.
    #[serde(default, skip_serializing_if = "SongLab::empty")]
    pub song_lab: Shared<SongLab>,
    /// Optional stable identity for a user-enabled creative journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal_id: Option<String>,
    /// MIDI clips that share a phrase. They stay ordinary clips, so a version
    /// that ignores this still plays all their notes.
    #[serde(default, skip_serializing_if = "Project::no_phrase_links")]
    pub phrase_links: Shared<Vec<PhraseLink>>,
    pub name: String,
    /// On-disk schema version (see [`CURRENT_FORMAT_VERSION`]).
    #[serde(default)]
    pub format_version: u32,
    pub transport: TransportState,
    /// Step changes after the base tempo at tick zero.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tempo_points: Vec<TempoPoint>,
    #[serde(default)]
    pub signature_points: Vec<crate::SignaturePoint>,
    /// Shared copy-on-write, so project snapshots only copy the tracks that change.
    pub tracks: Vec<Shared<Track>>,
    #[serde(default = "default_next_id")]
    pub next_id: u64,
    #[serde(default = "default_master_volume")]
    pub master_volume: f32,
    #[serde(default)]
    pub mixes: [Option<MixSnapshot>; 2],
    /// Legacy (format < 3) master delay switch: read for migration only,
    /// never written; loading moves an enabled one onto the master rack
    /// (see `master_fx_migration`).
    #[serde(default, skip_serializing)]
    pub master_delay: MasterDelayParams,
    /// Legacy (format < 3) master reverb switch; see `master_delay`.
    #[serde(default, skip_serializing)]
    pub master_reverb: MasterReverbParams,
    /// Plug-ins inserted on the master bus, before the master fader.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub master_effects: Vec<ClapPluginConfig>,
    /// Named positions on the timeline, kept sorted by tick.
    #[serde(default)]
    pub markers: Vec<Marker>,
    /// Master mono compatibility check: collapse the master bus to mono.
    #[serde(default)]
    pub master_mono: bool,
    /// Master fader automation (linear gain, `0.0..=1.5`).
    #[serde(default)]
    pub master_volume_automation: AutomationLane,
    /// Master bus live automation write mode override; `None` follows the
    /// global toolbar mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_automation_mode: Option<AutomationMode>,
    /// Master insert plug-in parameter automation lanes (at most [`MAX_PARAM_LANES`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub master_param_automation: Vec<ParamLane>,
    /// MIDI Learn hardware-control mappings (at most [`MAX_MIDI_MAPPINGS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub midi_mappings: Vec<MidiMapping>,
    /// Undoable scratch slots keyed by (track or master, stable plug-in uid).
    #[serde(skip)]
    pub device_comparisons: Shared<std::collections::BTreeMap<(u64, u64), DeviceComparison>>,
}

/// A named position on the timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub id: u64,
    pub tick: u64,
    pub name: String,
}

const fn default_next_id() -> u64 {
    1
}

/// The Master level of a song saved before the field existed, which is how loud it
/// always played. New songs start at 1.0 (0 dB), where the faders reset to.
const fn default_master_volume() -> f32 {
    0.8
}

impl Default for Project {
    fn default() -> Self {
        Self::demo_4bar()
    }
}

impl Project {
    pub fn signature_map(&self) -> crate::SignatureMap {
        crate::SignatureMap::new(self.transport.time_signature, &self.signature_points)
    }

    pub fn tempo_map(&self) -> TempoMap {
        TempoMap::new(self.transport.bpm, &self.tempo_points)
    }

    /// Publishes a song tempo/map edit only when every microphone clip retains
    /// its exact linked edit scope. A previously incomplete group may stay
    /// incomplete, but a tempo change must not silently create a new pairing.
    pub fn set_tempo_map(
        &mut self,
        bpm: f64,
        mut points: Vec<TempoPoint>,
    ) -> Result<bool, &'static str> {
        let bpm = clamp_bpm(bpm);
        normalize_tempo_points(&mut points);
        if self.transport.bpm == bpm && self.tempo_points == points {
            return Ok(false);
        }
        let before = self.tempo_map();
        let mut trial = self.clone();
        trial.transport.bpm = bpm;
        trial.tempo_points = points;
        trial.retime_audio_for_tempo(&before);
        if before != trial.tempo_map() {
            for track in self.tracks.iter().filter(|track| track.edit_group != 0) {
                for clip in &track.audio_clips {
                    if self.linked_audio_members(track.id, clip.id)
                        != trial.linked_audio_members(track.id, clip.id)
                    {
                        return Err(
                            "Tempo change would misalign linked microphones or match a different take. Unlink tracks or match Follow Tempo settings first.",
                        );
                    }
                }
            }
        }
        *self = trial;
        Ok(true)
    }

    /// Applies a tempo edit and keeps existing audio at its original speed.
    /// For user-facing tempo changes, use [Self::set_tempo_map] to also
    /// protect linked recording identities.
    pub fn retime_audio_for_tempo(&mut self, before: &TempoMap) {
        let after = self.tempo_map();
        if *before == after {
            return;
        }
        for track in &mut self.tracks {
            if track.audio_clips.is_empty()
                && track.frozen.is_none()
                && track.take_versions.saved.is_empty()
            {
                continue;
            }
            let track = &mut **track;
            for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
                clip.retime(before, &after, clip.start_tick);
            }
            for clip in track.version_clips_mut() {
                clip.retime(before, &after, clip.start_tick);
            }
        }
    }

    /// Ensures `next_id` is strictly greater than every existing track, clip, audio clip,
    /// and note ID (`>= 1`).
    pub fn ensure_valid_next_id(&mut self) {
        let mut max_id = 0_u64;
        for track in &self.tracks {
            max_id = max_id.max(track.id);
            for clip in &track.clips {
                max_id = max_id.max(clip.id);
                for note in clip.notes.iter().chain(&clip.trimmed_notes) {
                    max_id = max_id.max(note.id);
                }
                for point in clip
                    .control_events
                    .iter()
                    .chain(&clip.trimmed_control_events)
                {
                    max_id = max_id.max(point.id);
                }
                for take in clip.takes.iter().chain(&clip.trimmed_takes) {
                    for note in &take.notes {
                        max_id = max_id.max(note.id);
                    }
                    for point in &take.control_events {
                        max_id = max_id.max(point.id);
                    }
                }
            }
            for audio_clip in track.media_clips() {
                max_id = max_id.max(audio_clip.id);
            }
            max_id = max_id.max(track.max_version_id());
            // Plug-in uids come from the same counter: a fresh id must
            // never collide with an existing plug-in's identity.
            for cfg in track.clap_instrument.iter().chain(&track.clap_effects) {
                max_id = max_id.max(cfg.uid);
            }
        }
        for cfg in &self.master_effects {
            max_id = max_id.max(cfg.uid);
        }
        for marker in &self.markers {
            max_id = max_id.max(marker.id);
        }
        let candidate = self.next_id.max(max_id.saturating_add(1)).max(1);
        // Never hand out the master-bus sentinel. A project whose counter
        // saturated at u64::MAX is pathological, but it must not make the
        // next allocation address the master rack.
        self.next_id = if candidate == MASTER_BUS_ID {
            1
        } else {
            candidate
        };
    }

    /// Adds a marker named "Marker N" at `tick` and returns its id.
    pub fn add_marker(&mut self, tick: u64) -> u64 {
        let id = self.allocate_id();
        let name = format!("Marker {}", self.markers.len() + 1);
        self.markers.push(Marker { id, tick, name });
        self.markers.sort_by_key(|m| m.tick);
        id
    }

    /// Moves a marker to `tick`. Returns `true` if it moved.
    pub fn move_marker(&mut self, id: u64, tick: u64) -> bool {
        let Some(marker) = self.markers.iter_mut().find(|m| m.id == id) else {
            return false;
        };
        if marker.tick == tick {
            return false;
        }
        marker.tick = tick;
        self.markers.sort_by_key(|m| m.tick);
        true
    }

    /// Renames a marker (trimmed; empty names are refused). Returns `true` if changed.
    pub fn rename_marker(&mut self, id: u64, name: &str) -> bool {
        let name = name.trim();
        match self.markers.iter_mut().find(|m| m.id == id) {
            Some(marker) if !name.is_empty() && marker.name != name => {
                marker.name = name.to_owned();
                true
            }
            _ => false,
        }
    }

    pub fn delete_marker(&mut self, id: u64) -> bool {
        let before = self.markers.len();
        self.markers.retain(|m| m.id != id);
        self.markers.len() != before
    }

    /// The nearest marker strictly after (`forward`) or before `tick`.
    pub fn adjacent_marker(&self, tick: u64, forward: bool) -> Option<&Marker> {
        if forward {
            self.markers.iter().find(|m| m.tick > tick)
        } else {
            self.markers.iter().rev().find(|m| m.tick < tick)
        }
    }

    /// Allocates a globally unique positive identifier within this project.
    pub fn allocate_id(&mut self) -> u64 {
        let id = self.next_id.clamp(1, MASTER_BUS_ID - 1);
        self.next_id = if id >= MASTER_BUS_ID - 1 {
            1
        } else {
            id.saturating_add(1)
        };
        id
    }

    /// Builds a ready-to-play 4-bar demo project (15,360 ticks at 960 PPQ).
    #[must_use]
    pub fn demo_4bar() -> Self {
        let sig = TimeSignature::FOUR_FOUR;
        let bar_ticks = sig.ticks_per_bar();
        let beat = u64::from(PPQ);
        let eighth = beat / 2;
        let total_ticks = 4 * bar_ticks;

        // Four-bar progression: Cm -> Ab -> Eb -> G (bass + warm pad + arp pulse).
        let bar_roots_and_triads: [(u8, [u8; 3]); 4] = [
            (48, [60, 63, 67]), // C3 bass, C4-Eb4-G4
            (44, [56, 60, 63]), // Ab2 bass, Ab3-C4-Eb4
            (51, [58, 63, 67]), // Eb3 bass, Bb3-Eb4-G4
            (43, [55, 59, 62]), // G2 bass, G3-B3-D4
        ];

        let mut next_id = 1_u64;
        let mut alloc = || {
            let id = next_id;
            next_id += 1;
            id
        };

        let track_id = alloc();
        let clip_id = alloc();
        let mut notes = Vec::new();

        for (bar_idx, (bass, triad)) in bar_roots_and_triads.iter().enumerate() {
            let bar_start = (bar_idx as u64) * bar_ticks;

            // Root bass pulse on beats 1 and 3.
            notes.push(MidiNote {
                channel: None,
                id: alloc(),
                pitch: *bass,
                velocity: 108,
                start_tick: bar_start,
                duration_ticks: beat * 2 - 40,
            });

            notes.push(MidiNote {
                channel: None,
                id: alloc(),
                pitch: *bass,
                velocity: 96,
                start_tick: bar_start + beat * 2,
                duration_ticks: beat * 2 - 40,
            });

            // Arpeggiated 8th-note chord figure across all 8 eighth-notes of each bar.
            // Note the final note in bar 4 ends exactly on `total_ticks` to exercise
            // sample-accurate loop-end NoteOff handling.
            for step in 0..8_u64 {
                let pitch = match step % 4 {
                    0 => triad[0],
                    1 => triad[1],
                    2 => triad[2],
                    _ => triad[1] + 12,
                };
                let start_tick = bar_start + step * eighth;
                let duration_ticks = if bar_idx == 3 && step == 7 {
                    total_ticks - start_tick
                } else {
                    eighth - 60
                };
                notes.push(MidiNote {
                    id: alloc(),
                    pitch,
                    velocity: if step % 2 == 0 { 92 } else { 76 },
                    start_tick,
                    duration_ticks,
                    channel: None,
                });
            }
        }

        let clip = Clip {
            pattern: None,
            trimmed_notes: Vec::new(),
            trimmed_control_events: Vec::new(),
            trim_chase_ids: Vec::new(),
            trimmed_takes: Vec::new(),
            offset_ticks: 0,
            id: clip_id,
            name: "4-Bar Synth Groove".to_owned(),
            start_tick: 0,
            length_ticks: total_ticks,
            notes,
            control_events: Vec::new(),
            looped: false,
            loop_length_ticks: None,
            takes: Vec::new(),
            active_take: 0,
            sources: Vec::new(),
            muted: false,
            color: None,
        };

        let track = Track {
            id: track_id,
            name: "Lead Synth".to_owned(),
            volume: 1.0,
            pan: 0.0,
            muted: false,
            solo: false,
            armed: true,
            monitor_input: true,
            patch: SynthPatch::default(),
            filter: FilterParams::default(),
            clips: vec![clip],
            take_versions: Default::default(),
            audio_clips: Vec::new(),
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
            color: Some(0),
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
        };

        Self {
            journal_id: None,
            song_lab: Default::default(),
            phrase_links: Shared::default(),
            name: "OverDAW Starter".to_owned(),
            format_version: CURRENT_FORMAT_VERSION,
            transport: TransportState {
                playing: false,
                bpm: DEFAULT_BPM,
                loop_region: LoopRegion::bars(0, 4, sig, true),
                punch_region: crate::time::PunchRegion::default(),
                time_signature: sig,
                playhead_tick: 0,
            },
            tracks: vec![track.into()],
            tempo_points: Vec::new(),
            signature_points: Vec::new(),
            next_id,
            master_volume: 1.0,
            master_delay: MasterDelayParams::default(),
            master_reverb: MasterReverbParams::default(),
            master_effects: Vec::new(),
            markers: Vec::new(),
            master_mono: false,
            master_volume_automation: AutomationLane::default(),
            master_automation_mode: None,
            master_param_automation: Vec::new(),
            midi_mappings: Vec::new(),
            device_comparisons: Shared::default(),
            mixes: Default::default(),
        }
    }

    /// Looks up a track by ID.
    #[must_use]
    pub fn track(&self, track_id: u64) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == track_id).map(|t| &**t)
    }

    /// Looks up a mutable track by ID.
    pub fn track_mut(&mut self, track_id: u64) -> Option<&mut Track> {
        self.tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .map(|t| &mut **t)
    }

    /// Looks up a clip by `(track_id, clip_id)`.
    #[must_use]
    pub fn clip(&self, track_id: u64, clip_id: u64) -> Option<&Clip> {
        self.track(track_id)?.clips.iter().find(|c| c.id == clip_id)
    }

    /// Looks up a mutable clip by `(track_id, clip_id)`.
    pub fn clip_mut(&mut self, track_id: u64, clip_id: u64) -> Option<&mut Clip> {
        self.track_mut(track_id)
            .filter(|t| !t.is_frozen())?
            .clips
            .iter_mut()
            .find(|c| c.id == clip_id)
    }

    /// Left-trims MIDI clip `(track_id, clip_id)` to `next`, allocating
    /// materialised loop-repeat IDs from the project counter so they stay
    /// globally unique (a clip-local counter could mint IDs already used by
    /// another track).
    pub fn trim_clip_left(&mut self, track_id: u64, clip_id: u64, next: u64) -> bool {
        let Some(track) = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id && !t.is_frozen())
        else {
            return false;
        };
        let track_channel = track.midi_output_channel;
        let Some(clip) = track.clips.iter_mut().find(|c| c.id == clip_id) else {
            return false;
        };
        let next_id = &mut self.next_id;
        clip.trim_left_with_channel(next, track_channel, &mut || {
            let id = (*next_id).max(1);
            *next_id = id.saturating_add(1);
            id
        })
    }
}

/// Small, fast, deterministic mixing function used to derive per-note variation.
const fn splitmix64(state: u64) -> u64 {
    let mut z = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[must_use]
pub fn midi_target_track_id(target: &MidiLearnTarget) -> Option<u64> {
    match target {
        MidiLearnTarget::TrackVolume { track_id }
        | MidiLearnTarget::TrackPan { track_id }
        | MidiLearnTarget::TrackMute { track_id }
        | MidiLearnTarget::TrackSolo { track_id }
        | MidiLearnTarget::TrackSend { track_id, .. }
        | MidiLearnTarget::TrackMacro { track_id, .. }
        | MidiLearnTarget::ClapParam { track_id, .. } => Some(*track_id),
        MidiLearnTarget::TransportPlay
        | MidiLearnTarget::TransportStop
        | MidiLearnTarget::TransportRecord
        | MidiLearnTarget::MasterVolume => None,
    }
}

fn repair_unique_id(id: &mut u64, seen_ids: &mut HashSet<u64>, next_fresh: &mut u64) -> bool {
    if *id == 0 || *id == MASTER_BUS_ID || !seen_ids.insert(*id) {
        let mut assigned = *next_fresh;
        loop {
            if assigned != 0 && assigned != MASTER_BUS_ID && seen_ids.insert(assigned) {
                break;
            }
            assigned = if assigned >= MASTER_BUS_ID - 1 {
                1
            } else {
                assigned.saturating_add(1)
            };
        }
        *next_fresh = if assigned >= MASTER_BUS_ID - 1 {
            1
        } else {
            assigned.saturating_add(1)
        };
        *id = assigned;
        true
    } else {
        false
    }
}
