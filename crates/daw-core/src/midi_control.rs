//! Real-time MIDI Learn: the mapping table the audio engine applies to
//! hardware CCs and notes, and the feedback it sends back to the UI.
//!
//! The UI owns the project's [`MidiMapping`](crate::MidiMapping)s. Whenever
//! they (or the plug-ins they point at) change, it compiles them into a
//! fixed-size [`MidiControlTable`] and sends it to the engine, which copies
//! it into its [`MidiControlMap`] without allocating. From then on a knob
//! turn moves the mixer or plug-in on the next audio callback, whatever the
//! UI thread is doing. The engine reports each change as a
//! [`MidiControlFeedback`] so the UI can update the project, its undo
//! history and automation recording.

use crate::{
    LiveMidiEvent, MAX_MIDI_IN_PORTS, MAX_MIDI_MAPPINGS, MidiControlSource, MidiLearnSourceKind,
};

/// A plug-in parameter's plain range, resolved by the UI from an automation
/// lane or the mounted plug-in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamBounds {
    pub min: f64,
    pub max: f64,
    pub stepped: bool,
}

impl ParamBounds {
    /// Plain parameter value for a normalized controller value.
    #[must_use]
    pub fn plain(&self, norm: f32) -> f64 {
        let value = self.min + f64::from(norm.clamp(0.0, 1.0)) * (self.max - self.min);
        if self.stepped { value.round() } else { value }
    }

    /// Normalized value of a plain parameter value (`0.0` for an empty range).
    #[must_use]
    pub fn normalize(&self, plain: f64) -> f32 {
        if self.max > self.min && plain.is_finite() {
            ((plain - self.min) / (self.max - self.min)).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }
}

/// What a compiled mapping drives. Mirrors
/// [`MidiLearnTarget`](crate::MidiLearnTarget), with what the engine needs to
/// apply it on its own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MidiControlTarget {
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
        /// The send exists and may be raised without closing a routing
        /// loop. Otherwise the UI applies it, with the project's checks.
        ready: bool,
    },
    TrackMacro {
        track_id: u64,
        mod_index: u8,
    },
    ClapParam {
        track_id: u64,
        /// `0` = instrument, `n` = insert `n - 1`.
        slot: u8,
        param_id: u32,
        /// `None` until the parameter's range is known.
        bounds: Option<ParamBounds>,
    },
}

impl MidiControlTarget {
    /// Play, Stop and Record: runtime transport state, handled by the UI.
    #[must_use]
    pub const fn is_transport(&self) -> bool {
        matches!(
            self,
            Self::TransportPlay | Self::TransportStop | Self::TransportRecord
        )
    }

    /// Fires once per press (on the rising edge) instead of following the knob.
    #[must_use]
    pub const fn is_switch(&self) -> bool {
        self.is_transport() || matches!(self, Self::TrackMute { .. } | Self::TrackSolo { .. })
    }
}

/// One compiled mapping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MidiControlEntry {
    pub source: MidiControlSource,
    pub target: MidiControlTarget,
    pub min: f32,
    pub max: f32,
    pub invert: bool,
    /// Last known normalized value of a plug-in parameter target (`NaN` when
    /// unknown). Reported with each change so automation Touch can return to
    /// where the parameter sat before a controller sweep.
    pub baseline: f32,
}

impl MidiControlEntry {
    const EMPTY: Self = Self {
        source: MidiControlSource {
            channel: 0,
            kind: MidiLearnSourceKind::Cc(0),
        },
        target: MidiControlTarget::TransportStop,
        min: 0.0,
        max: 1.0,
        invert: false,
        baseline: f32::NAN,
    };
}

/// Fixed-size mapping table sent to the engine in
/// [`Command::SetMidiControlTable`](crate::Command::SetMidiControlTable).
#[derive(Debug, Clone)]
pub struct MidiControlTable {
    entries: [MidiControlEntry; MAX_MIDI_MAPPINGS],
    len: usize,
    /// Bumped by the UI on every table it sends; echoed in feedback.
    pub generation: u32,
    /// The document whose project state may receive feedback from this table.
    pub document_generation: u64,
}

impl MidiControlTable {
    /// An empty table, allocated on the heap (it is about 14 KB).
    #[must_use]
    pub fn new(generation: u32) -> Box<Self> {
        Box::new(Self {
            entries: [MidiControlEntry::EMPTY; MAX_MIDI_MAPPINGS],
            len: 0,
            generation,
            document_generation: 0,
        })
    }

    /// Adds an entry; returns false when the table is full.
    pub fn push(&mut self, entry: MidiControlEntry) -> bool {
        let Some(slot) = self.entries.get_mut(self.len) else {
            return false;
        };
        *slot = entry;
        self.len += 1;
        true
    }

    #[must_use]
    pub fn entries(&self) -> &[MidiControlEntry] {
        &self.entries[..self.len]
    }
}

/// Which targets a caller of [`MidiControlMap::action`] applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidiControlScope {
    /// Mixer and plug-in targets (the audio engine).
    Engine,
    /// Transport targets only (the UI, while an engine applies the rest).
    Transport,
    /// Everything (the UI when no engine is running).
    All,
}

impl MidiControlScope {
    const fn covers(self, target: &MidiControlTarget) -> bool {
        match self {
            Self::Engine => !target.is_transport(),
            Self::Transport => target.is_transport(),
            Self::All => true,
        }
    }
}

/// A hardware event matched against the table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MidiControlInput {
    channel: u8,
    kind: MidiLearnSourceKind,
    /// Controller value `0..=1`.
    value: f32,
    /// A press: a CC crossing 64 upwards, or a note-on.
    pub rising: bool,
    /// A mapped CC: it drives its mappings instead of reaching instruments.
    pub consumed: bool,
}

/// What [`MidiControlMap::begin`] made of one hardware event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MidiControlStep {
    /// Not a control event, or nothing is mapped.
    Ignored,
    /// Learn mode captured this source (and disarmed).
    Learned(MidiControlSource),
    /// The CC that was just learned; it stays out of instruments until the
    /// table with its mapping arrives.
    Held,
    /// Walk the table with [`MidiControlMap::action`].
    Input(MidiControlInput),
}

/// One mapping to apply for a hardware event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MidiControlAction {
    pub index: usize,
    pub target: MidiControlTarget,
    /// Normalized value `0..=1`, after the mapping's range and invert.
    pub value: f32,
    pub rising: bool,
}

/// What the engine did with one [`MidiControlAction`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MidiControlResult {
    /// The new fader, pan, send, macro or master value, in project units.
    Value(f32),
    /// The new mute or solo state.
    Switch(bool),
    /// A plug-in parameter moved; `previous` is the normalized value it had
    /// before (`NaN` when unknown).
    Param { previous: f32 },
}

/// Engine → UI report for one hardware control event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MidiControlFeedback {
    /// The audio thread refused these actions rather than applying changes the
    /// UI could never mirror or save. Reported once the UI catches up.
    Rejected {
        document_generation: u64,
        count: u64,
    },
    /// Learn mode captured `source`; the UI creates the mapping.
    Learned { source: MidiControlSource },
    /// A mapping fired.
    Applied {
        /// Generation of the table the engine used.
        generation: u32,
        /// Document that owned this table, even if a newer table is installed.
        document_generation: u64,
        target: MidiControlTarget,
        /// Normalized value `0..=1`, after the mapping's range and invert.
        value: f32,
        rising: bool,
        /// `None`: the engine could not apply it (no such track yet, plug-in
        /// range unknown, send missing or blocked) and left it to the UI.
        result: Option<MidiControlResult>,
    },
}

/// The engine's (and the UI's fallback) live MIDI Learn state: the compiled
/// table plus held-button and learn state. Allocation-free after creation.
#[derive(Debug, Clone)]
pub struct MidiControlMap {
    table: MidiControlTable,
    /// Entries the engine handed to the UI; they stay with the UI until the
    /// next table so values never arrive from both sides out of order.
    deferred: [bool; MAX_MIDI_MAPPINGS],
    /// Held CC buttons by input port, channel and controller.
    high_ccs: [[[u64; 2]; 16]; MAX_MIDI_IN_PORTS],
    /// Mapped CCs by channel, so they do not also reach instruments.
    consumed: [[u64; 2]; 16],
    learn_armed: bool,
    learned_hold: Option<MidiControlSource>,
}

impl MidiControlMap {
    #[must_use]
    pub fn new() -> Box<Self> {
        Box::new(Self {
            table: *MidiControlTable::new(0),
            deferred: [false; MAX_MIDI_MAPPINGS],
            high_ccs: [[[0; 2]; 16]; MAX_MIDI_IN_PORTS],
            consumed: [[0; 2]; 16],
            learn_armed: false,
            learned_hold: None,
        })
    }

    /// Copies `table` in (real-time safe). Held buttons and learn state carry over.
    pub fn install(&mut self, table: &MidiControlTable) {
        self.table.entries[..table.len].copy_from_slice(&table.entries[..table.len]);
        self.table.len = table.len;
        self.table.generation = table.generation;
        self.table.document_generation = table.document_generation;
        self.deferred = [false; MAX_MIDI_MAPPINGS];
        self.consumed = [[0; 2]; 16];
        for entry in table.entries() {
            if let MidiLearnSourceKind::Cc(cc) = entry.source.kind {
                let channel = usize::from(entry.source.channel.min(15));
                let cc = cc.min(127);
                self.consumed[channel][usize::from(cc / 64)] |= 1 << (cc % 64);
            }
        }
        self.learned_hold = None;
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.table.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.table.len == 0
    }

    #[must_use]
    pub fn generation(&self) -> u32 {
        self.table.generation
    }

    #[must_use]
    pub fn document_generation(&self) -> u64 {
        self.table.document_generation
    }

    #[must_use]
    pub fn entries(&self) -> &[MidiControlEntry] {
        self.table.entries()
    }

    pub fn set_learn_armed(&mut self, armed: bool) {
        self.learn_armed = armed;
    }

    #[must_use]
    pub fn learn_armed(&self) -> bool {
        self.learn_armed
    }

    /// Marks entry `index` as handled by the UI until the next table.
    pub fn defer(&mut self, index: usize) {
        if let Some(flag) = self.deferred.get_mut(index) {
            *flag = true;
        }
    }

    #[must_use]
    pub fn is_deferred(&self, index: usize) -> bool {
        self.deferred.get(index).copied().unwrap_or(false)
    }

    /// Swaps in the latest normalized value of entry `index`, returning the
    /// one it replaces.
    pub fn replace_baseline(&mut self, index: usize, value: f32) -> f32 {
        self.table.entries.get_mut(index).map_or(f32::NAN, |entry| {
            std::mem::replace(&mut entry.baseline, value)
        })
    }

    /// A plug-in parameter was set some other way (a slider, the UI's
    /// fallback path): remember it as the value a controller sweep starts from.
    pub fn note_param_value(&mut self, track_id: u64, slot: u8, param_id: u32, plain: f64) {
        for entry in &mut self.table.entries[..self.table.len] {
            if let MidiControlTarget::ClapParam {
                track_id: t,
                slot: s,
                param_id: p,
                bounds: Some(bounds),
            } = entry.target
                && (t, s, p) == (track_id, slot, param_id)
            {
                entry.baseline = bounds.normalize(plain);
            }
        }
    }

    /// Forgets held-button state (a device restart, an input change).
    pub fn reset_switches(&mut self) {
        self.high_ccs = [[[0; 2]; 16]; MAX_MIDI_IN_PORTS];
    }

    /// Releases the held state of `channel`/`cc` on every port.
    pub fn forget_held_cc(&mut self, channel: u8, cc: u8) {
        let (channel, cc) = (usize::from(channel.min(15)), cc.min(127));
        for port in &mut self.high_ccs {
            port[channel][usize::from(cc / 64)] &= !(1 << (cc % 64));
        }
    }

    /// Whether a mapped (or just-learned) CC owns this event.
    #[must_use]
    pub fn consumes(&self, channel: u8, event: LiveMidiEvent) -> bool {
        let LiveMidiEvent::ControlChange { cc, .. } = event else {
            return false;
        };
        let (channel, cc) = (channel.min(15), cc.min(127));
        self.consumed[usize::from(channel)][usize::from(cc / 64)] >> (cc % 64) & 1 != 0
            || self.learned_hold
                == Some(MidiControlSource {
                    channel,
                    kind: MidiLearnSourceKind::Cc(cc),
                })
    }

    /// Learns (when `learning`) or matches one hardware event and updates
    /// held-button state. Walk matches with [`Self::action`].
    pub fn begin(
        &mut self,
        port: u8,
        channel: u8,
        event: LiveMidiEvent,
        learning: bool,
    ) -> MidiControlStep {
        let channel = channel.min(15);
        let (kind, value) = match event {
            LiveMidiEvent::ControlChange { cc, value } => {
                (MidiLearnSourceKind::Cc(cc.min(127)), value)
            }
            LiveMidiEvent::NoteOn { pitch, velocity } => {
                (MidiLearnSourceKind::Note(pitch), velocity)
            }
            _ => return MidiControlStep::Ignored,
        };
        let source = MidiControlSource { channel, kind };
        if learning && !(matches!(kind, MidiLearnSourceKind::Note(_)) && value == 0) {
            self.learn_armed = false;
            if let MidiLearnSourceKind::Cc(cc) = kind {
                // Learning is not a press: the new mapping starts released.
                self.forget_held_cc(channel, cc);
                self.learned_hold = Some(source);
            }
            return MidiControlStep::Learned(source);
        }
        if self.learned_hold == Some(source) {
            return MidiControlStep::Held;
        }
        if self.table.len == 0 {
            return MidiControlStep::Ignored;
        }
        let rising = match kind {
            MidiLearnSourceKind::Cc(cc) => {
                let port = usize::from(port).min(MAX_MIDI_IN_PORTS - 1);
                let word = &mut self.high_ccs[port][usize::from(channel)][usize::from(cc / 64)];
                let bit = 1 << (cc % 64);
                if value >= 64 {
                    let rising = *word & bit == 0;
                    *word |= bit;
                    rising
                } else {
                    *word &= !bit;
                    false
                }
            }
            MidiLearnSourceKind::Note(_) => value > 0,
        };
        let matched = self.entries().iter().any(|entry| entry.source == source);
        if !matched {
            return MidiControlStep::Ignored;
        }
        MidiControlStep::Input(MidiControlInput {
            channel,
            kind,
            value: f32::from(value) / 127.0,
            rising,
            consumed: matches!(kind, MidiLearnSourceKind::Cc(_)),
        })
    }

    /// The action entry `index` takes for `input`, if it matches and is in `scope`.
    #[must_use]
    pub fn action(
        &self,
        index: usize,
        input: &MidiControlInput,
        scope: MidiControlScope,
    ) -> Option<MidiControlAction> {
        let entry = self.entries().get(index)?;
        if entry.source.channel != input.channel
            || entry.source.kind != input.kind
            || !scope.covers(&entry.target)
            // The release or repeat of a switch does nothing; continuous
            // mappings on the same CC still follow every value.
            || (!input.rising && entry.target.is_switch())
        {
            return None;
        }
        let mut norm = entry.min + (entry.max - entry.min) * input.value;
        if entry.invert {
            norm = entry.min + entry.max - norm;
        }
        Some(MidiControlAction {
            index,
            target: entry.target,
            value: norm.clamp(0.0, 1.0),
            rising: input.rising,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cc_entry(cc: u8, target: MidiControlTarget) -> MidiControlEntry {
        MidiControlEntry {
            source: MidiControlSource {
                channel: 0,
                kind: MidiLearnSourceKind::Cc(cc),
            },
            target,
            ..MidiControlEntry::EMPTY
        }
    }

    fn map_with(entries: &[MidiControlEntry]) -> Box<MidiControlMap> {
        let mut table = MidiControlTable::new(7);
        for entry in entries {
            assert!(table.push(*entry));
        }
        let mut map = MidiControlMap::new();
        map.install(&table);
        map
    }

    fn actions(map: &mut MidiControlMap, port: u8, cc: u8, value: u8) -> Vec<MidiControlAction> {
        match map.begin(port, 0, LiveMidiEvent::ControlChange { cc, value }, false) {
            MidiControlStep::Input(input) => (0..map.len())
                .filter_map(|index| map.action(index, &input, MidiControlScope::All))
                .collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn switches_fire_once_per_press_while_continuous_targets_follow() {
        let mut map = map_with(&[
            cc_entry(20, MidiControlTarget::TrackMute { track_id: 1 }),
            cc_entry(20, MidiControlTarget::TrackPan { track_id: 1 }),
        ]);
        let fired = |a: &[MidiControlAction]| a.iter().any(|a| a.index == 0);
        assert!(!fired(&actions(&mut map, 0, 20, 63)));
        assert!(fired(&actions(&mut map, 0, 20, 64)));
        assert!(!fired(&actions(&mut map, 0, 20, 127)), "held");
        assert_eq!(actions(&mut map, 0, 20, 127).len(), 1, "pan still moves");
        assert!(
            fired(&actions(&mut map, 1, 20, 127)),
            "another port is another button"
        );
        assert!(!fired(&actions(&mut map, 0, 20, 10)));
        assert!(fired(&actions(&mut map, 0, 20, 100)));
    }

    #[test]
    fn range_and_invert_shape_the_value() {
        let mut entry = cc_entry(7, MidiControlTarget::TrackVolume { track_id: 1 });
        entry.min = 0.2;
        entry.max = 0.6;
        entry.invert = true;
        let mut map = map_with(&[entry]);
        let value = actions(&mut map, 0, 7, 127)[0].value;
        assert!((value - 0.2).abs() < 1e-6, "{value}");
    }

    #[test]
    fn learning_captures_the_source_and_holds_it_until_the_next_table() {
        let mut map = map_with(&[]);
        let event = LiveMidiEvent::ControlChange { cc: 9, value: 127 };
        let source = MidiControlSource {
            channel: 3,
            kind: MidiLearnSourceKind::Cc(9),
        };
        assert_eq!(
            map.begin(0, 3, event, true),
            MidiControlStep::Learned(source)
        );
        assert!(map.consumes(3, event));
        assert_eq!(map.begin(0, 3, event, false), MidiControlStep::Held);
        map.install(&MidiControlTable::new(1));
        assert!(!map.consumes(3, event));
        assert_eq!(map.begin(0, 3, event, false), MidiControlStep::Ignored);
        // A note-off (velocity 0) is not a learnable press.
        let off = LiveMidiEvent::NoteOn {
            pitch: 60,
            velocity: 0,
        };
        assert_eq!(map.begin(0, 0, off, true), MidiControlStep::Ignored);
    }

    #[test]
    fn mapped_ccs_are_consumed_and_scopes_split_transport() {
        let mut map = map_with(&[
            cc_entry(1, MidiControlTarget::TransportPlay),
            cc_entry(1, MidiControlTarget::MasterVolume),
        ]);
        let event = LiveMidiEvent::ControlChange { cc: 1, value: 127 };
        assert!(map.consumes(0, event));
        assert!(!map.consumes(1, event), "other channel");
        let MidiControlStep::Input(input) = map.begin(0, 0, event, false) else {
            panic!("expected a match");
        };
        assert!(input.consumed && input.rising);
        let engine: Vec<_> = (0..2)
            .filter_map(|i| map.action(i, &input, MidiControlScope::Engine))
            .collect();
        let ui: Vec<_> = (0..2)
            .filter_map(|i| map.action(i, &input, MidiControlScope::Transport))
            .collect();
        assert_eq!(engine[0].target, MidiControlTarget::MasterVolume);
        assert_eq!(ui[0].target, MidiControlTarget::TransportPlay);
        assert_eq!(engine.len() + ui.len(), 2);
    }

    #[test]
    fn install_never_allocates_and_keeps_held_buttons() {
        let mut map = map_with(&[cc_entry(5, MidiControlTarget::TrackSolo { track_id: 2 })]);
        assert_eq!(actions(&mut map, 0, 5, 127).len(), 1);
        let mut table = MidiControlTable::new(8);
        table.push(cc_entry(5, MidiControlTarget::TrackSolo { track_id: 2 }));
        map.defer(0);
        map.install(&table);
        assert!(!map.is_deferred(0));
        assert_eq!(map.generation(), 8);
        assert!(actions(&mut map, 0, 5, 127).is_empty(), "still held");
    }

    #[test]
    fn param_bounds_round_trip() {
        let bounds = ParamBounds {
            min: -24.0,
            max: 24.0,
            stepped: true,
        };
        assert_eq!(bounds.plain(0.5), 0.0);
        assert!((bounds.normalize(12.0) - 0.75).abs() < 1e-6);
        let mut map = map_with(&[cc_entry(
            3,
            MidiControlTarget::ClapParam {
                track_id: 1,
                slot: 1,
                param_id: 4,
                bounds: Some(bounds),
            },
        )]);
        map.note_param_value(1, 1, 4, 12.0);
        assert!((map.replace_baseline(0, 0.1) - 0.75).abs() < 1e-6);
        assert!((map.entries()[0].baseline - 0.1).abs() < 1e-6);
    }
}
