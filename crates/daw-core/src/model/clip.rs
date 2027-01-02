//! MIDI notes, controllers, takes, MIDI and audio clips, fades, stretch modes and warp markers.

use super::*;

/// A single MIDI note event in PPQ tick space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiNote {
    pub id: u64,
    pub pitch: u8,
    pub velocity: u8,
    pub start_tick: u64,
    pub duration_ticks: u64,
    /// Explicit MIDI channel (`0..=15`) this note was recorded on, or `None`
    /// to follow the track's configured MIDI channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
}

impl MidiNote {
    /// End tick of the note (`start_tick + duration_ticks`).
    #[must_use]
    pub const fn end_tick(self) -> u64 {
        self.start_tick.saturating_add(self.duration_ticks)
    }
}

/// A persisted expressive MIDI controller event inside a [`Clip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MidiControlKind {
    /// Standard MIDI CC (e.g., 1 = Mod Wheel, 11 = Expression, 64 = Sustain Pedal).
    ControlChange(u8),
    /// 14-bit signed pitch bend (`-8192..=8191`).
    PitchBend,
    /// Channel pressure / mono aftertouch (`0..=127`).
    ChannelPressure,
    /// Polyphonic key pressure for one pitch (`0..=127`).
    PolyPressure(u8),
    /// A timed MIDI patch selection, preserving the source channel.
    ProgramChange,
}

impl MidiControlKind {
    /// Deterministic ordering key: CC numbers ascending, then pitch bend,
    /// channel pressure and per-pitch poly pressure.
    #[must_use]
    pub fn order_key(self) -> u16 {
        match self {
            Self::ControlChange(cc) => u16::from(cc.min(119)),
            Self::PitchBend => 120,
            Self::ChannelPressure => 121,
            Self::PolyPressure(pitch) => 122 + u16::from(pitch.min(127)),
            // Program is a distinct state key from both bank selectors.
            Self::ProgramChange => 250,
        }
    }

    /// Stable same-tick MIDI dispatch order. Bank selects and program
    /// changes are an ordered protocol: a program latches the bank before
    /// it, while a later same-tick selector is pending for the NEXT program.
    /// RPN/NRPN selection and Data Entry are similarly ordered. Keep the
    /// original order within each family and before note pressure.
    #[must_use]
    pub fn dispatch_order(self) -> u16 {
        match self {
            Self::ControlChange(0 | 32) | Self::ProgramChange => 0,
            Self::ControlChange(6 | 38 | 96..=101) => 6,
            Self::PolyPressure(pitch) => 123 + u16::from(pitch.min(127)),
            _ => self.order_key(),
        }
    }

    /// The selectors and latch of the MIDI bank/program protocol.
    #[must_use]
    pub const fn is_bank_program(self) -> bool {
        matches!(self, Self::ControlChange(0 | 32) | Self::ProgramChange)
    }

    /// Whether same-tick ordering between commands matters on one effective channel.
    #[must_use]
    pub const fn is_ordered_setup(self) -> bool {
        matches!(
            self,
            Self::ControlChange(0 | 6 | 32 | 38 | 96..=101) | Self::ProgramChange
        )
    }

    /// A track-following channel and an explicit channel can resolve to the
    /// same receiver. Do not reorder bank/program or RPN/NRPN commands even
    /// across their raw channel spellings; independent receivers do not need
    /// a tie-breaker.
    #[must_use]
    pub const fn dispatch_channel(self, raw: Option<u8>) -> Option<u8> {
        if self.is_ordered_setup() { None } else { raw }
    }

    /// Clamps `value` into this kind's valid range (CC, program and pressure
    /// `0..=127`, bend `-8192..=8191`).
    #[must_use]
    pub fn clamp_value(self, value: i16) -> i16 {
        match self {
            Self::ControlChange(_)
            | Self::ChannelPressure
            | Self::PolyPressure(_)
            | Self::ProgramChange => value.clamp(0, 127),
            Self::PitchBend => value.clamp(-8192, 8191),
        }
    }

    /// Whether this kind survives sanitization (channel-mode CCs `120..=127`
    /// and out-of-range poly-pressure pitches do not).
    #[must_use]
    pub const fn is_persistable(self) -> bool {
        match self {
            Self::ControlChange(cc) => cc <= 119,
            Self::PolyPressure(pitch) => pitch <= 127,
            Self::PitchBend | Self::ChannelPressure | Self::ProgramChange => true,
        }
    }
}

/// One timestamped controller point in a clip, at a clip-local tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiControlPoint {
    pub id: u64,
    pub tick: u64, // clip-local tick
    pub kind: MidiControlKind,
    /// `0..=127` for CC, program and pressure, `-8192..=8191` for PitchBend.
    pub value: i16,
    /// Explicit MIDI channel (`0..=15`) this point was recorded on, or
    /// `None` to follow the track's configured MIDI channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
}

impl MidiControlPoint {
    /// Shared stable ordering for persisted/editable controller points.
    #[must_use]
    pub fn dispatch_key(&self) -> (u64, u16, Option<u8>) {
        (
            self.tick,
            self.kind.dispatch_order(),
            self.kind.dispatch_channel(self.channel),
        )
    }
}

/// One alternate recorded pass of a MIDI clip (comping lane).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiTake {
    pub name: String,
    pub notes: Vec<MidiNote>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_events: Vec<MidiControlPoint>,
}

/// Which MIDI recording a clip or take was cut from, and where the clip
/// begins in it. This is for MIDI what file and offset are for audio: notes
/// change when they are edited, so they cannot say which take they are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiSource {
    /// Zero while unknown, as in takes recorded by OverDAW 1.4 and earlier.
    pub id: u64,
    /// Ticks from the start of the recording to the clip's content start
    /// ([`Clip::content_start`]). Negative in front of the recording.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub start: i64,
}

/// One alternate recorded pass of an audio clip: a window into a source file
/// (loop passes share one continuous WAV with different offsets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTake {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recording_gaps: Vec<(f64, f64)>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub recording_errors: u64,
    pub name: String,
    pub file_path: String,
    pub offset_secs: f64,
}

/// A MIDI clip placed on a track timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clip {
    /// Optional step editor source. Ordinary MIDI notes remain the playback data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<Box<crate::steps::Pattern>>,
    pub id: u64,
    pub name: String,
    pub start_tick: u64,
    pub length_ticks: u64,
    pub notes: Vec<MidiNote>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trimmed_notes: Vec<MidiNote>,
    /// Controller points hidden to the left, in source coordinates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trimmed_control_events: Vec<MidiControlPoint>,
    /// IDs of controller values introduced by a left trim. Authored events
    /// with the same value at the boundary must survive an extension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trim_chase_ids: Vec<u64>,
    /// Hidden prefixes in the same order as `takes`. The active index is
    /// empty: its prefix lives on the clip and travels with it on a switch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trimmed_takes: Vec<MidiTake>,
    #[serde(default)]
    pub offset_ticks: u64,
    /// Expressive controller events (sustain, mod wheel, pitch bend, …) in clip-local ticks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_events: Vec<MidiControlPoint>,
    /// Repeat the clip's pattern (notes / audio window) across its full length.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub looped: bool,
    /// Length of one loop cycle in ticks when `looped == true`. `None` uses `length_ticks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_length_ticks: Option<u64>,
    /// Alternate loop-recording passes; `clip.notes` mirrors `takes[active_take]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes: Vec<MidiTake>,
    #[serde(default)]
    pub active_take: usize,
    /// Where the takes come from, in the order of `takes`. Without takes, at
    /// most one: where the clip itself comes from. See [`Clip::source`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<MidiSource>,
    /// Muted clips stay on the timeline but produce no playback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// Per-clip color override (palette slot); `None` inherits the track color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
}

/// Full repetitions and the optional partial tail of a MIDI clip.
#[derive(Clone, Copy)]
struct MidiOccurrenceWindow {
    cycle: u64,
    complete: u64,
    tail: u64,
}

impl MidiOccurrenceWindow {
    fn starts(self, offset: u64) -> impl Iterator<Item = (u64, u64, u64)> {
        let count = if offset < self.cycle {
            self.complete + u64::from(offset < self.tail)
        } else {
            0
        };
        (0..count).map(move |iter| {
            // The full-cycle count and the partial-tail check prove that
            // base + offset is strictly before the clip end (even at u64::MAX).
            let base = iter * self.cycle;
            (iter, base, base + offset)
        })
    }
}

impl Clip {
    /// Length of one loop cycle in ticks (`length_ticks` when unset/zero).
    #[must_use]
    pub fn loop_cycle_ticks(&self) -> u64 {
        self.loop_length_ticks
            .filter(|&cycle| cycle > 0)
            .unwrap_or(self.length_ticks)
            .max(1)
    }

    /// Exclusive end of the editable MIDI source. Repeats share one source;
    /// a short arrangement may expose only the beginning of that source.
    #[must_use]
    pub fn editable_midi_ticks(&self) -> u64 {
        if self.looped {
            self.loop_cycle_ticks().min(self.length_ticks.max(1))
        } else {
            self.length_ticks
        }
    }

    /// Note starts and persistable control events inside the first `cycle`
    /// ticks: what one loop repetition contributes to the compiled-event
    /// budgets (see [`Project::validate_loop_budgets`]).
    pub(super) fn cycle_event_counts(&self, cycle: u64) -> (u64, u64) {
        let notes = self
            .notes
            .iter()
            .filter(|note| note.start_tick < cycle)
            .count() as u64;
        let controls = self
            .control_events
            .iter()
            .filter(|point| point.tick < cycle && point.kind.is_persistable())
            .count() as u64;
        (notes, controls)
    }

    fn midi_occurrence_window(&self) -> MidiOccurrenceWindow {
        let cycle = if self.looped {
            self.loop_cycle_ticks()
        } else {
            self.length_ticks.max(1)
        };
        let complete = self.length_ticks / cycle;
        MidiOccurrenceWindow {
            cycle,
            complete: complete.min(MAX_LOOP_ITERATIONS_PER_CLIP),
            tail: if complete < MAX_LOOP_ITERATIONS_PER_CLIP {
                self.length_ticks % cycle
            } else {
                0
            },
        }
    }

    /// Playback occurrences overlapping a half-open clip-local range. Skip whole
    /// cycles before the range without allocating all repetitions of the clip.
    pub fn note_occurrences_in(
        &self,
        from: u64,
        to: u64,
    ) -> impl Iterator<Item = (&MidiNote, u64, u64)> {
        let window = self.midi_occurrence_window();
        let first = from / window.cycle;
        let last = to
            .div_ceil(window.cycle)
            .min(window.complete + u64::from(window.tail > 0));
        (first..last).flat_map(move |index| {
            let base = index * window.cycle;
            let end = base.saturating_add(window.cycle).min(self.length_ticks);
            self.notes.iter().filter_map(move |note| {
                let start = base.saturating_add(note.start_tick);
                let until = start.saturating_add(note.duration_ticks.max(1)).min(end);
                (start < end && start < to && until > from && from < to)
                    .then_some((note, start, until))
            })
        })
    }

    /// Bounded loop expansion shared by compilation and SMF export:
    /// (note, local_start, local_end) per repetition, each clamped at its
    /// cycle end and at the clip end (matching playback exactly).
    pub fn effective_note_occurrences(&self) -> Vec<(&MidiNote, u64, u64)> {
        self.iter_note_occurrences()
            .map(|(note, _, start, end)| (note, start, end))
            .collect()
    }

    /// Stream (note, repetition index, local start, local end) in source-note
    /// order. Consumers can stop at their event budget without allocating
    /// the expanded clip or rescanning hidden source notes on every repeat.
    pub fn iter_note_occurrences(&self) -> impl Iterator<Item = (&MidiNote, u64, u64, u64)> {
        let window = self.midi_occurrence_window();
        let length = self.length_ticks;
        self.notes.iter().flat_map(move |note| {
            let duration = note.duration_ticks.max(1);
            window
                .starts(note.start_tick)
                .map(move |(iter, base, start)| {
                    let end = start
                        .saturating_add(duration)
                        .min(base.saturating_add(window.cycle))
                        .min(length);
                    (note, iter, start, end)
                })
        })
    }

    /// Bounded loop expansion for control points: (point, local_tick) per
    /// repetition inside the clip length.
    pub fn effective_control_occurrences(&self) -> Vec<(&MidiControlPoint, u64)> {
        self.iter_control_occurrences().collect()
    }

    pub(super) fn iter_control_occurrences(
        &self,
    ) -> impl Iterator<Item = (&MidiControlPoint, u64)> {
        let window = self.midi_occurrence_window();
        self.control_events.iter().flat_map(move |point| {
            window
                .starts(point.tick)
                .map(move |(_, _, local)| (point, local))
        })
    }

    /// Length the clip would have after [`Self::materialize_loop`] clamps
    /// its expansion at the per-clip iteration cap.
    pub(super) fn loop_materialized_length(&self) -> u64 {
        if !self.looped {
            return self.length_ticks;
        }
        self.length_ticks.min(
            self.loop_cycle_ticks()
                .saturating_mul(MAX_LOOP_ITERATIONS_PER_CLIP),
        )
    }

    /// Whether materializing this clip stays inside the per-clip event and
    /// byte caps. Called before any allocation so a safe-mode/hand-edited
    /// project cannot OOM while an edit is being applied.
    pub(super) fn loop_expansion_fits(&self) -> bool {
        if !self.looped {
            return true;
        }
        let cycle = self.loop_cycle_ticks();
        let length = self.loop_materialized_length();
        let iterations = u128::from(length.div_ceil(cycle).max(1));
        let mut notes = 0_u128;
        let mut controls = 0_u128;
        for clip_notes in
            std::iter::once(&self.notes).chain(self.takes.iter().map(|take| &take.notes))
        {
            notes = notes.saturating_add(
                u128::from(
                    clip_notes
                        .iter()
                        .filter(|note| note.start_tick < cycle)
                        .count() as u64,
                )
                .saturating_mul(iterations),
            );
        }
        for clip_controls in std::iter::once(&self.control_events)
            .chain(self.takes.iter().map(|take| &take.control_events))
        {
            controls = controls.saturating_add(
                u128::from(
                    clip_controls
                        .iter()
                        .filter(|point| point.tick < cycle)
                        .count() as u64,
                )
                .saturating_mul(iterations),
            );
        }
        let bytes = notes
            .saturating_mul(std::mem::size_of::<MidiNote>() as u128)
            .saturating_add(
                controls.saturating_mul(std::mem::size_of::<MidiControlPoint>() as u128),
            );
        notes <= MAX_COMPILED_NOTE_EVENTS as u128
            && controls <= MAX_COMPILED_CONTROL_EVENTS as u128
            && bytes <= 64 * 1024 * 1024
    }

    /// Unrolls a looped clip's pattern (notes, controls and every take)
    /// across `[0, length_ticks)` and clears looping, so slicing the result
    /// preserves every repetition. Repeats past the first occurrence get
    /// fresh IDs from `allocate`; occurrences clamp at their cycle end.
    /// Returns `false` without mutating when the expansion exceeds the
    /// per-clip event/byte cap.
    pub fn materialize_loop(&mut self, allocate: &mut impl FnMut() -> u64) -> bool {
        if !self.looped {
            return true;
        }
        if !self.loop_expansion_fits() {
            return false;
        }
        fn unroll_notes(
            notes: &[MidiNote],
            cycle: u64,
            length: u64,
            allocate: &mut impl FnMut() -> u64,
        ) -> Vec<MidiNote> {
            let mut out = Vec::new();
            for note in notes {
                if note.start_tick >= cycle {
                    continue;
                }
                let mut base = 0_u64;
                let mut first = true;
                while base < length {
                    let occ_start = base.saturating_add(note.start_tick);
                    if occ_start >= length {
                        break;
                    }
                    let occ_end = occ_start
                        .saturating_add(note.duration_ticks.max(1))
                        .min(base.saturating_add(cycle))
                        .min(length);
                    if occ_end > occ_start {
                        out.push(MidiNote {
                            id: if first { note.id } else { allocate() },
                            start_tick: occ_start,
                            duration_ticks: occ_end - occ_start,
                            ..*note
                        });
                    }
                    first = false;
                    base = base.saturating_add(cycle);
                }
            }
            out.sort_by_key(|note| note.start_tick);
            out
        }
        fn unroll_controls(
            points: &[MidiControlPoint],
            cycle: u64,
            length: u64,
            allocate: &mut impl FnMut() -> u64,
        ) -> Vec<MidiControlPoint> {
            let mut out = Vec::new();
            for point in points {
                if point.tick >= cycle {
                    continue;
                }
                let mut base = 0_u64;
                let mut first = true;
                while base < length {
                    let tick = base.saturating_add(point.tick);
                    if tick >= length {
                        break;
                    }
                    out.push(MidiControlPoint {
                        id: if first { point.id } else { allocate() },
                        tick,
                        ..*point
                    });
                    first = false;
                    base = base.saturating_add(cycle);
                }
            }
            out.sort_by_key(|point| point.tick);
            out
        }
        let cycle = self.loop_cycle_ticks();
        // Bound expansion the same way compilation does; validated projects
        // never exceed it, and a pathological in-memory clip cannot OOM here.
        let length = self
            .length_ticks
            .min(cycle.saturating_mul(MAX_LOOP_ITERATIONS_PER_CLIP));
        let notes = std::mem::take(&mut self.notes);
        self.notes = unroll_notes(&notes, cycle, length, allocate);
        let controls = std::mem::take(&mut self.control_events);
        self.control_events = unroll_controls(&controls, cycle, length, allocate);
        for take in &mut self.takes {
            let take_notes = std::mem::take(&mut take.notes);
            take.notes = unroll_notes(&take_notes, cycle, length, allocate);
            let take_controls = std::mem::take(&mut take.control_events);
            take.control_events = unroll_controls(&take_controls, cycle, length, allocate);
        }
        // Materialization is explicit about the clamp: the clip now carries
        // only the content that was actually unrolled.
        self.length_ticks = length;
        self.looped = false;
        self.loop_length_ticks = None;
        true
    }

    /// The song tick where the content starts, hidden front included.
    #[must_use]
    pub fn content_start(&self) -> i64 {
        self.start_tick as i64 - self.offset_ticks as i64
    }

    /// Where take `index` comes from, or the clip itself when it has no
    /// takes. Its ID is zero when that is not known. A clip that was never
    /// cut is its own recording, named by its own ID.
    #[must_use]
    pub fn source(&self, index: usize) -> MidiSource {
        match (self.takes.is_empty(), &self.sources[..]) {
            (true, [only]) if only.id != 0 => *only,
            (true, _) => MidiSource {
                id: self.id,
                start: 0,
            },
            (false, sources) => sources.get(index).copied().unwrap_or_default(),
        }
    }

    /// Notes that the content now starts `ticks` later in its recordings.
    pub(super) fn advance_sources(&mut self, ticks: i64) {
        if ticks == 0 {
            return;
        }
        if self.takes.is_empty() {
            self.sources = vec![self.source(0)];
        } else {
            self.sources.resize(self.takes.len(), MidiSource::default());
        }
        for source in &mut self.sources {
            source.start = source.start.saturating_add(ticks);
        }
    }

    /// Forgets every take but the playing one.
    pub fn flatten_takes(&mut self) {
        if self.takes.is_empty() {
            return;
        }
        let playing = self.source(self.active_take);
        self.sources.clear();
        if playing.id != 0 {
            self.sources.push(playing);
        }
        self.trimmed_takes.clear();
        self.takes.clear();
        self.active_take = 0;
    }

    /// Assigns fresh IDs while keeping the two pieces of a note crossing the trim boundary linked.
    /// Controller points get fresh IDs from the same allocation.
    pub fn reassign_note_ids(&mut self, mut allocate: impl FnMut() -> u64) {
        self.remap_event_ids(|_| allocate());
    }

    /// Remap notes and controller points consistently across takes and trimmed fragments.
    pub fn remap_event_ids(&mut self, mut map: impl FnMut(u64) -> u64) {
        let mut ids = std::collections::HashMap::new();
        for note in self.notes.iter_mut().chain(&mut self.trimmed_notes) {
            note.id = *ids.entry(note.id).or_insert_with_key(|&id| map(id));
        }
        for point in self
            .control_events
            .iter_mut()
            .chain(&mut self.trimmed_control_events)
        {
            point.id = *ids.entry(point.id).or_insert_with_key(|&id| map(id));
        }
        for take in self.takes.iter_mut().chain(&mut self.trimmed_takes) {
            for note in &mut take.notes {
                note.id = *ids.entry(note.id).or_insert_with_key(|&id| map(id));
            }
            for point in &mut take.control_events {
                point.id = *ids.entry(point.id).or_insert_with_key(|&id| map(id));
            }
        }
        self.trim_chase_ids.retain_mut(|id| {
            if let Some(new) = ids.get(id) {
                *id = *new;
                true
            } else {
                false
            }
        });
    }

    pub fn trim_left(&mut self, next: u64) -> bool {
        if self.looped
            || !self.control_events.is_empty()
            || !self.trimmed_control_events.is_empty()
            || !self.takes.is_empty()
        {
            // A left trim rotates/materialises the pattern: unroll first so
            // the content-space trim below sees every repetition. Fresh IDs
            // start above every ID already in this clip; project callers
            // should prefer `Project::trim_clip_left` so IDs come from the
            // global allocator instead.
            let mut nid = 1_u64;
            for note in self.notes.iter().chain(self.trimmed_notes.iter()).chain(
                self.takes
                    .iter()
                    .chain(&self.trimmed_takes)
                    .flat_map(|take| take.notes.iter()),
            ) {
                nid = nid.max(note.id.saturating_add(1));
            }
            for point in self
                .control_events
                .iter()
                .chain(&self.trimmed_control_events)
                .chain(
                    self.takes
                        .iter()
                        .chain(&self.trimmed_takes)
                        .flat_map(|take| take.control_events.iter()),
                )
            {
                nid = nid.max(point.id.saturating_add(1));
            }
            let mut allocate = || {
                let id = nid;
                nid = nid.saturating_add(1);
                id
            };
            return self.trim_left_with(next, &mut allocate);
        }
        self.trim_left_with(next, &mut || 1_u64)
    }

    /// Left-trims the clip, allocating materialised loop repeat IDs from
    /// `allocate` so they can never collide with IDs elsewhere in a project.
    pub fn trim_left_with(&mut self, next: u64, allocate: &mut impl FnMut() -> u64) -> bool {
        self.trim_left_with_channel(next, 0, allocate)
    }

    /// Project callers provide the track's actual channel so inherited and
    /// explicitly recorded controller messages on that channel chase once.
    pub(super) fn trim_left_with_channel(
        &mut self,
        next: u64,
        track_channel: u8,
        allocate: &mut impl FnMut() -> u64,
    ) -> bool {
        if self.looped && !self.materialize_loop(allocate) {
            return false;
        }
        let end = self.start_tick.saturating_add(self.length_ticks);
        let shift = self.start_tick.saturating_sub(next);
        let leading_silence = shift.saturating_sub(self.offset_ticks);
        let offset = self
            .offset_ticks
            .saturating_add(next.saturating_sub(self.start_tick))
            .saturating_sub(shift);
        // Silence put in front moves where the content starts.
        self.advance_sources(-i64::try_from(leading_silence).unwrap_or(i64::MAX));
        let trim = MidiTrim {
            old_offset: self.offset_ticks,
            offset,
            leading_silence,
        };
        trim.notes(&mut self.notes, &mut self.trimmed_notes);
        let old_chase = std::mem::take(&mut self.trim_chase_ids)
            .into_iter()
            .collect::<std::collections::HashSet<_>>();
        trim.controls(
            &mut self.control_events,
            &mut self.trimmed_control_events,
            &old_chase,
            &mut self.trim_chase_ids,
            track_channel,
            allocate,
        );
        self.trimmed_takes
            .resize_with(self.takes.len(), MidiTake::default);
        for (i, (take, prefix)) in self
            .takes
            .iter_mut()
            .zip(&mut self.trimmed_takes)
            .enumerate()
        {
            if i == self.active_take {
                take.notes.clone_from(&self.notes);
                take.control_events.clone_from(&self.control_events);
            } else {
                trim.notes(&mut take.notes, &mut prefix.notes);
                trim.controls(
                    &mut take.control_events,
                    &mut prefix.control_events,
                    &old_chase,
                    &mut self.trim_chase_ids,
                    track_channel,
                    allocate,
                );
            }
        }
        if offset == 0 {
            self.trimmed_takes.clear();
        }
        self.offset_ticks = offset;
        self.start_tick = next;
        self.length_ticks = end.saturating_sub(next).max(1);
        true
    }
}

/// Shape of an audio clip's fade-in / fade-out curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FadeCurve {
    /// Equal-power (`sin`) crossfade curve.
    #[default]
    EqualPower,
    Linear,
    /// Smoothstep S-curve (`x²(3−2x)`).
    SmoothS,
}

impl FadeCurve {
    pub const ALL: [Self; 3] = [Self::EqualPower, Self::Linear, Self::SmoothS];

    /// Fade-in gain at normalized position `x` (`0` = silent, `1` = full),
    /// clamped to `0..=1`. Fade-outs evaluate `1 - x`. The engine renders
    /// with this and every editor draws with it, so what is seen is heard.
    #[must_use]
    pub fn eval(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::EqualPower => (x * std::f32::consts::FRAC_PI_2).sin(),
            Self::Linear => x,
            Self::SmoothS => x * x * (3.0 - 2.0 * x),
        }
    }

    /// Dropdown label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EqualPower => "Equal Power",
            Self::Linear => "Linear",
            Self::SmoothS => "S-Curve",
        }
    }
}

pub(super) const fn default_audio_clip_gain() -> f32 {
    1.0
}

pub(super) fn sanitize_audio_clip_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(0.0, 2.0)
    } else {
        default_audio_clip_gain()
    }
}

pub(super) fn sanitize_offset_secs(offset_secs: f64) -> f64 {
    if offset_secs.is_finite() && offset_secs >= 0.0 {
        offset_secs
    } else {
        0.0
    }
}

/// How a non-destructive pitch shift is rendered when the clip is stretched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StretchMode {
    /// Phase-vocoder spectral stretch: keeps duration and shifts pitch independently.
    #[default]
    Spectral,
    /// Resampling: pitch and speed move together (turntable-style).
    Repitch,
    /// Transient-sliced stretch: preserves sharp drum attacks.
    Beats,
}

impl StretchMode {
    pub const ALL: [Self; 3] = [Self::Spectral, Self::Repitch, Self::Beats];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Spectral => "Spectral",
            Self::Repitch => "Repitch",
            Self::Beats => "Beats",
        }
    }
}

fn is_zero_i8(value: &i8) -> bool {
    *value == 0
}

fn is_zero_f32(value: &f32) -> bool {
    *value == 0.0
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// An audio sample clip placed on a track timeline, referencing an audio file on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioClip {
    pub id: u64,
    pub name: String,
    pub file_path: String,
    pub start_tick: u64,
    pub length_ticks: u64,
    /// Source seconds covered by one window of the clip: the whole clip
    /// when unlooped, ONE loop cycle when looped (never the arranged span
    /// of a looped clip). `None` = derive from the tick span at the
    /// current tempo. Serialized as `duration_secs` for compatibility.
    #[serde(
        rename = "duration_secs",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub source_window_secs: Option<f64>,
    /// Follow-tempo flag and source duration for takes from other files
    /// after slicing a warped take. The active file's warp is not theirs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unwarped_take_window: Option<(bool, f64)>,
    /// Silence inserted on input overflow, as half-open source-file seconds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recording_gaps: Vec<(f64, f64)>,

    #[serde(default)]
    pub recording_errors: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub follow_tempo: bool,
    #[serde(default)]
    pub offset_secs: f64,
    #[serde(default = "default_audio_clip_gain")]
    pub gain: f32,
    /// Fade-in length from the original fade-in anchor, in ticks.
    #[serde(default)]
    pub fade_in_ticks: u64,
    /// Fade-out length before the original fade-out anchor, in ticks.
    #[serde(default)]
    pub fade_out_ticks: u64,
    /// Distance from `start_tick` back to the original fade-in anchor (0 for edge-anchored fades).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub fade_in_offset_ticks: u64,
    /// Distance from `end_tick` forward to the original fade-out anchor (0 for edge-anchored fades).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub fade_out_offset_ticks: u64,
    /// True when this clip's fade-in was sliced by a split/trim and must not be
    /// compressed to the piece length by `clamp_fades`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fade_in_sliced: bool,
    /// True when this clip's fade-out was sliced by a split/trim and must not be
    /// compressed to the piece length by `clamp_fades`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fade_out_sliced: bool,
    /// Fade-in curve shape.
    #[serde(default)]
    pub fade_in_curve: FadeCurve,
    /// Fade-out curve shape.
    #[serde(default)]
    pub fade_out_curve: FadeCurve,
    /// Repeat the clip's audio window across its full length.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub looped: bool,
    /// Length of one loop cycle in ticks when `looped == true`. `None` uses `length_ticks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_length_ticks: Option<u64>,
    /// Alternate loop-recording passes; `file_path`/`offset_secs` mirror `takes[active_take]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes: Vec<AudioTake>,
    #[serde(default)]
    pub active_take: usize,
    /// Muted clips stay on the timeline but produce no playback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// Per-clip color override (palette slot); `None` inherits the track color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
    /// Warp markers pinning source positions to clip ticks, strictly increasing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warp_markers: Vec<WarpMarker>,
    /// Non-destructive transpose in semitones (`-24..=24`).
    #[serde(default, skip_serializing_if = "is_zero_i8")]
    pub pitch_semitones: i8,
    /// Fine tuning in cents (`-100.0..=100.0`).
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub detune_cents: f32,
    /// How stretching and pitch shifting are rendered.
    #[serde(default)]
    pub stretch_mode: StretchMode,
}

/// Geometry of a fixed-duration source window at a new song position.
/// For a loop the window is one cycle; the arranged clip may span many.
struct RetimedWindow {
    source_secs: f64,
    start_secs: f64,
    end_tick: u64,
    window_ticks: u64,
    length_ticks: u64,
}

impl AudioClip {
    /// Total non-destructive transpose in semitones (coarse + fine).
    #[must_use]
    pub fn total_pitch_semitones(&self) -> f32 {
        f32::from(self.pitch_semitones) + self.detune_cents * 0.01
    }

    /// How much faster than its nominal position a repitched clip runs through
    /// its file, so how much further on a cut of it starts. Only for telling
    /// where such a cut belongs; see [`Self::edit_source_origin`]. A clip that
    /// follows tempo changes inside it has no single rate, and gives 1.
    pub(super) fn cut_rate(&self, tempo: &TempoMap) -> f64 {
        if self.stretch_mode == StretchMode::Repitch
            && self.warp_markers.is_empty()
            && !(self.follow_tempo
                && tempo
                    .change_ticks_between(self.start_tick, self.end_tick())
                    .next()
                    .is_some())
        {
            2.0_f64
                .powf(f64::from(self.total_pitch_semitones()) / 12.0)
                .clamp(0.125, 8.0)
        } else {
            1.0
        }
    }

    /// Source seconds per timeline second for a cycle scheduled without an offline
    /// render. The renderer and non-destructive editing must use identical limits.
    #[must_use]
    pub fn direct_playback_rate(
        &self,
        tempo: &TempoMap,
        start_tick: u64,
        end_tick: u64,
        cycle: u64,
    ) -> f64 {
        if self.stretch_mode != StretchMode::Repitch {
            return 1.0;
        }
        let pitch_ratio = 2.0_f64.powf(f64::from(self.total_pitch_semitones()) / 12.0);
        let tempo_ratio = if self.follow_tempo {
            let target_secs =
                (tempo.tick_to_seconds(end_tick) - tempo.tick_to_seconds(start_tick)).max(1e-6);
            let source_secs = self.source_duration_secs(tempo)
                * (end_tick.saturating_sub(start_tick) as f64 / cycle.max(1) as f64);
            (source_secs / target_secs).clamp(0.25, 4.0)
        } else {
            1.0
        };
        (pitch_ratio * tempo_ratio).clamp(0.125, 8.0)
    }

    /// Convert the nominal edit position to the physical source cursor for a
    /// directly played repitch cycle. Duration and warp coordinates stay nominal;
    /// only the new file origin (and take offsets) should advance.
    pub(super) fn edit_source_origin(&self, tick: u64, tempo: &TempoMap, nominal_secs: f64) -> f64 {
        if self.stretch_mode != StretchMode::Repitch || !self.warp_markers.is_empty() {
            return nominal_secs;
        }
        let cycle = if self.looped {
            self.loop_cycle_ticks()
        } else {
            self.length_ticks.max(1)
        };
        let cycle_start = if self.looped {
            tick - tick.saturating_sub(self.start_tick) % cycle
        } else {
            self.start_tick
        };
        let cycle_end = cycle_start.saturating_add(cycle).min(self.end_tick());
        // A tempo-split repitch starts each offline span at its nominal
        // source anchor, but advances within it at the pitch-scaled rate.
        // A cut in the *last* span removes all earlier resets, so the retained
        // suffix can safely play from the physical cursor at the cut, rather
        // than jumping back to nominal time. An earlier cut that keeps later
        // reset anchors needs a richer representation; leave that mapping
        // alone here. Duration/window coordinates must stay nominal.
        if self.follow_tempo {
            if let Some(last_change) = tempo.change_ticks_between(cycle_start, cycle_end).last() {
                if tick >= last_change && tick < cycle_end {
                    let anchor = self.offset_secs
                        + self.source_duration_secs(tempo) * (last_change - cycle_start) as f64
                            / cycle as f64;
                    let pitch = 2.0_f64.powf(f64::from(self.total_pitch_semitones()) / 12.0);
                    return anchor + (nominal_secs - anchor) * pitch;
                }
                return nominal_secs;
            }
            if tick < cycle_start && tempo.change_ticks_between(tick, cycle_end).next().is_some() {
                return nominal_secs;
            }
        }
        let elapsed = tempo.tick_to_seconds(tick) - tempo.tick_to_seconds(cycle_start);
        self.offset_secs + elapsed * self.direct_playback_rate(tempo, cycle_start, cycle_end, cycle)
    }

    /// Mapping used by takes from a different file. They do not inherit the active
    /// recording's warp pins or a window derived from those pins by a prior cut.
    pub(super) fn mapping_for_other_takes(&self) -> Option<Self> {
        if (self.warp_markers.is_empty() && self.unwarped_take_window.is_none())
            || !self
                .takes
                .iter()
                .any(|take| take.file_path != self.file_path)
        {
            return None;
        }
        let mut plain = self.clone();
        plain.warp_markers.clear();
        if let Some((follow, seconds)) = plain.unwarped_take_window.take() {
            plain.follow_tempo = follow;
            plain.source_window_secs = (seconds > 0.0).then_some(seconds);
        }
        Some(plain)
    }

    /// Whether the clip needs a pitch-shifting render.
    #[must_use]
    pub fn has_pitch_shift(&self) -> bool {
        self.pitch_semitones != 0 || self.detune_cents.abs() > 1e-4
    }

    /// Length of one loop cycle in ticks (`length_ticks` when unset/zero).
    #[must_use]
    pub fn loop_cycle_ticks(&self) -> u64 {
        self.loop_length_ticks
            .filter(|&cycle| cycle > 0)
            .unwrap_or(self.length_ticks)
            .max(1)
    }

    pub fn end_tick(&self) -> u64 {
        self.start_tick.saturating_add(self.length_ticks)
    }

    pub fn source_duration_secs(&self, tempo: &TempoMap) -> f64 {
        // `duration_secs` is canonical: for a looped clip it is the source
        // window of ONE loop cycle; otherwise the arranged source window.
        // The fallback therefore spans one cycle when looped.
        self.source_window_secs.unwrap_or_else(|| {
            let end = if self.looped {
                self.start_tick.saturating_add(self.loop_cycle_ticks())
            } else {
                self.end_tick()
            };
            tempo.tick_to_seconds(end) - tempo.tick_to_seconds(self.start_tick)
        })
    }

    /// Source-audio position (seconds, absolute in the file) heard at song
    /// tick `tick`, following warp markers piecewise-linearly. Looped clips
    /// map modulo the loop cycle into the first cycle. Outside the window
    /// the nearest edge segment is extrapolated (non-looped only).
    pub fn source_secs_at_tick(&self, tick: u64, tempo: &TempoMap) -> f64 {
        let window_end = if self.looped {
            self.start_tick.saturating_add(self.loop_cycle_ticks())
        } else {
            self.end_tick()
        };
        if self.looped
            && tick >= self.start_tick
            && !self.follow_tempo
            && self.warp_markers.is_empty()
        {
            let phase = (tick - self.start_tick) % self.loop_cycle_ticks().max(1);
            return self.offset_secs
                + (tempo.tick_to_seconds(tick) - tempo.tick_to_seconds(tick - phase));
        }
        let t = if self.looped {
            let cycle = self.loop_cycle_ticks().max(1);
            let rel = i128::from(tick) - i128::from(self.start_tick);
            self.start_tick
                .saturating_add(rel.rem_euclid(i128::from(cycle)) as u64)
        } else {
            tick
        };
        self.source_secs_at_mapped_tick(t, window_end, tempo)
    }

    /// Source position at `offset_in_cycle` ticks into the (first) loop
    /// cycle. Unlike [`Self::source_secs_at_tick`], an offset exactly equal
    /// to the cycle length evaluates at the window end
    /// (`offset_secs + source_duration_secs`) instead of wrapping to the
    /// cycle start — needed for intervals that end on a cycle boundary.
    pub fn source_secs_at_cycle_offset(&self, offset_in_cycle: u64, tempo: &TempoMap) -> f64 {
        let cycle = self.loop_cycle_ticks();
        if offset_in_cycle >= cycle {
            let window_end = self.start_tick.saturating_add(cycle);
            return self.source_secs_at_mapped_tick(window_end, window_end, tempo);
        }
        let tick = self.start_tick.saturating_add(offset_in_cycle);
        let window_end = if self.looped {
            self.start_tick.saturating_add(cycle)
        } else {
            self.end_tick()
        };
        self.source_secs_at_mapped_tick(tick, window_end, tempo)
    }

    fn source_secs_at_mapped_tick(&self, t: u64, window_end: u64, tempo: &TempoMap) -> f64 {
        if self.warp_markers.is_empty() {
            if self.follow_tempo {
                let span = window_end.saturating_sub(self.start_tick).max(1) as f64;
                let delta = i128::from(t) - i128::from(self.start_tick);
                return self.offset_secs + self.source_duration_secs(tempo) * delta as f64 / span;
            }
            return self.offset_secs
                + (tempo.tick_to_seconds(t) - tempo.tick_to_seconds(self.start_tick));
        }
        let mut points: Vec<(u64, f64)> = Vec::with_capacity(self.warp_markers.len() + 2);
        points.push((self.start_tick, self.offset_secs));
        for marker in &self.warp_markers {
            let tick = self.start_tick.saturating_add(marker.offset_ticks);
            if marker.offset_ticks > 0 && tick < window_end {
                points.push((tick, marker.source_secs));
            }
        }
        points.push((
            window_end,
            self.offset_secs + self.source_duration_secs(tempo),
        ));
        points.sort_by_key(|&(tick, _)| tick);
        let segment = |a: (u64, f64), b: (u64, f64), tick: u64| -> f64 {
            if b.0 <= a.0 {
                return b.1;
            }
            a.1 + (b.1 - a.1) * (tick as f64 - a.0 as f64) / (b.0 - a.0) as f64
        };
        if t <= self.start_tick {
            return segment(points[0], points[1], t);
        }
        for pair in points.windows(2) {
            if t <= pair[1].0 {
                return segment(pair[0], pair[1], t);
            }
        }
        let last = points[points.len() - 2];
        let end = points[points.len() - 1];
        segment(last, end, t)
    }

    /// The inverse of the playback mapping: how many ticks into the clip (or
    /// into one cycle of a looped one) source position `secs` is heard,
    /// through warp markers and tempo. Clamped to the ends of that window.
    #[must_use]
    pub fn tick_offset_at_source_secs(&self, secs: f64, tempo: &TempoMap) -> u64 {
        let window = self.window_ticks();
        let end = self.start_tick.saturating_add(window);
        let source = |offset: u64| {
            self.source_secs_at_mapped_tick(self.start_tick.saturating_add(offset), end, tempo)
        };
        let (mut lo, mut hi) = (0, window);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if source(mid) < secs {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        // `lo` is the first tick at or after `secs`; the one before may be nearer.
        if lo > 0 && secs - source(lo - 1) < source(lo) - secs {
            lo - 1
        } else {
            lo
        }
    }

    /// Source seconds heard from the start to the end of the clip, or of one
    /// cycle of a looped one.
    #[must_use]
    pub fn heard_source_window(&self, tempo: &TempoMap) -> (f64, f64) {
        let end = self.start_tick.saturating_add(self.window_ticks());
        (
            self.source_secs_at_mapped_tick(self.start_tick, end, tempo),
            self.source_secs_at_mapped_tick(end, end, tempo),
        )
    }

    /// Ticks one pass over the source window takes.
    fn window_ticks(&self) -> u64 {
        if self.looped {
            self.loop_cycle_ticks()
        } else {
            self.length_ticks.max(1)
        }
    }

    pub fn set_follow_tempo(&mut self, enabled: bool, tempo: &TempoMap) {
        if enabled == self.follow_tempo {
            return;
        }
        self.source_window_secs = Some(self.source_duration_secs(tempo));
        self.follow_tempo = enabled;
        if !enabled {
            // Force the tick length back to the source window even though the
            // tempo maps are identical: leaving follow mode must end the
            // stretch immediately.
            self.retime_inner(tempo, tempo, self.start_tick, true);
        }
    }

    /// Whether the recording-gap markers use a source-coordinate estimate
    /// for offline stretching/warp rather than the direct playback cursor.
    #[must_use]
    pub fn recording_gap_projection_approximate(&self, tempo: &TempoMap) -> bool {
        if !self.warp_markers.is_empty() {
            return true;
        }
        if self.stretch_mode != StretchMode::Repitch {
            return self.follow_tempo || self.has_pitch_shift();
        }
        self.follow_tempo
            && tempo
                .change_ticks_between(self.start_tick, self.end_tick())
                .any(|tick| {
                    !self.looped
                        || !(tick - self.start_tick).is_multiple_of(self.loop_cycle_ticks())
                })
    }

    /// Project source-file gaps through trims, take offsets and repeated cycles.
    /// Use the actual shared playback rate for direct Repitch. Offline
    /// processing (e.g. a warped or tempo-split render) can read a different
    /// source window; its projected positions remain an estimate if
    /// [Self::recording_gap_projection_approximate] is true.
    /// Limit the number emitted for extremely short loops in long arrangements.
    pub fn gap_ticks(&self, tempo: &TempoMap, from: u64, until: u64) -> Vec<(u64, u64)> {
        const LIMIT: usize = 4096;
        let mut result = Vec::new();
        let end = self.end_tick().min(until);
        if from >= end || end <= self.start_tick {
            return result;
        }
        let cycle = if self.looped {
            self.loop_cycle_ticks()
        } else {
            self.length_ticks
        }
        .max(1);
        // Source diagnostics are file-relative. Sort once so each cycle
        // can stop when a later gap begins beyond its actual source window.
        // Skip gaps wholly before the shared source offset up front.
        let mut gaps: Vec<_> = self
            .recording_gaps
            .iter()
            .take(LIMIT)
            .copied()
            .filter(|&(a, b)| a.is_finite() && b.is_finite() && b > a && b > self.offset_secs)
            .collect();
        gaps.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        if gaps.is_empty() {
            return result;
        }
        let first = from.saturating_sub(self.start_tick) / cycle;
        let mut base = self.start_tick.saturating_add(first.saturating_mul(cycle));
        // Natural-speed unwarped loop iterations use their own elapsed
        // tempo, not the first cycle's tick/source conversion. Other loop
        // modes repeat the authored source mapping in musical time.
        let natural = self.looped && !self.follow_tempo && self.warp_markers.is_empty();
        for _ in 0..MAX_LOOP_ITERATIONS_PER_CLIP {
            if base >= end {
                break;
            }
            let span = cycle.min(self.end_tick().saturating_sub(base));
            if span == 0 {
                break;
            }
            let base_secs = tempo.tick_to_seconds(base);
            let cycle_end = base.saturating_add(span);
            // Match the direct schedule's unwarped Repitch branch. Its
            // pitch/tempo rate can read beyond the nominal window (+pitch)
            // or never reach later source gaps (-pitch). Compute separately
            // for every full or partial cycle, including tempo changes between
            // repeated cycles. Keep the prior source-mapping estimate for
            // offline warp/tempo-span/stretch rendering.
            let direct = self.stretch_mode == StretchMode::Repitch
                && self.warp_markers.is_empty()
                && (!self.follow_tempo
                    || tempo.change_ticks_between(base, cycle_end).next().is_none());
            let rate = direct.then(|| self.direct_playback_rate(tempo, base, cycle_end, cycle));
            let source = |i: u64| {
                if let Some(rate) = rate {
                    self.offset_secs
                        + (tempo.tick_to_seconds(base.saturating_add(i)) - base_secs) * rate
                } else if natural {
                    self.offset_secs + (tempo.tick_to_seconds(base.saturating_add(i)) - base_secs)
                } else if self.looped {
                    self.source_secs_at_cycle_offset(i, tempo)
                } else {
                    self.source_secs_at_tick(self.start_tick.saturating_add(i), tempo)
                }
            };
            let source_end = source(span);
            let inverse = |s: f64| {
                let (mut lo, mut hi) = (0, span);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if source(mid) + 1e-10 < s {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                lo
            };
            for &(a, b) in &gaps {
                if a >= source_end {
                    break;
                }
                let left = inverse(a).min(span - 1);
                let right = inverse(b).max(left + 1).min(span);
                let start = base.saturating_add(left);
                let stop = base.saturating_add(right).min(end);
                if stop > from && start < stop {
                    result.push((start, stop));
                    if result.len() >= LIMIT {
                        result.sort_unstable();
                        return result;
                    }
                }
            }
            base = base.saturating_add(cycle);
        }
        result.sort_unstable();
        result
    }

    /// Updates the clip region after a trim or resize.
    pub fn set_length_ticks(&mut self, length: u64) {
        // A looped clip keeps its source window: extending it adds loop
        // repetitions rather than stretching the source, so `duration_secs`
        // is unchanged. (Callers that materialize a looped clip into an
        // unlooped slice clear `looped` first, so their duration still
        // scales to the sliced window.)
        let length = if self.looped {
            length.max(1).min(loop_max_length(self.loop_cycle_ticks()))
        } else {
            length.max(1)
        };
        if !self.looped
            && let Some((follow, seconds)) = &mut self.unwarped_take_window
        {
            if *follow {
                *seconds *= length as f64 / self.length_ticks.max(1) as f64;
            } else if length != self.length_ticks {
                // Natural playback derives the new window from the timeline.
                *seconds = 0.0;
            }
        }
        self.source_window_secs = if self.looped {
            self.source_window_secs
        } else if self.follow_tempo {
            self.source_window_secs
                .map(|secs| secs * length.max(1) as f64 / self.length_ticks.max(1) as f64)
        } else {
            None
        };
        self.length_ticks = length;
        self.clamp_fades();
    }

    /// Once a slice has no interior warp pins, the two implicit endpoints
    /// still define a linear source-to-tick map. Explicitly keep that map
    /// when it differs from natural speed; leave natural-speed clips with
    /// `follow_tempo` off.
    pub(super) fn preserve_linear_warp_after_slice(&mut self, was_warped: bool, tempo: &TempoMap) {
        if was_warped && self.warp_markers.is_empty() {
            if !self.follow_tempo {
                let natural =
                    tempo.tick_to_seconds(self.end_tick()) - tempo.tick_to_seconds(self.start_tick);
                let retained = self.source_window_secs.unwrap_or(natural);
                // Warp spans interpolate in ticks; matching the endpoints also
                // matches the interior only at a constant tempo. At a tempo
                // step natural playback would move the accents within the slice.
                if (retained - natural).abs() <= 1e-6 * natural.max(1.0)
                    && tempo
                        .change_ticks_between(self.start_tick, self.end_tick())
                        .next()
                        .is_none()
                {
                    self.source_window_secs = None;
                    return;
                }
            }
            self.follow_tempo = true;
        }
    }

    /// Keeps warp markers strictly increasing in both axes after a rescale
    /// that may have compressed two markers onto the same tick.
    fn dedup_warp_markers(&mut self) {
        let mut last: Option<WarpMarker> = None;
        self.warp_markers.retain(|m| {
            let keep = last.is_none_or(|prev| {
                m.offset_ticks > prev.offset_ticks && m.source_secs > prev.source_secs
            });
            if keep {
                last = Some(*m);
            }
            keep
        });
    }

    /// Beat length after moving within this song, without copying takes or
    /// rewriting any fades or warp markers. Uses the same geometry as a move.
    #[must_use]
    pub fn moved_length_ticks(&self, tempo: &TempoMap, start_tick: u64) -> u64 {
        if self.follow_tempo || tempo.is_constant() {
            return self.length_ticks;
        }
        self.retimed_window(tempo, tempo, start_tick).length_ticks
    }

    fn retimed_window(
        &self,
        before: &TempoMap,
        after: &TempoMap,
        start_tick: u64,
    ) -> RetimedWindow {
        let source_secs = self.source_duration_secs(before);
        let start_secs = after.tick_to_seconds(start_tick);
        let end_tick = after.seconds_to_tick(start_secs + source_secs);
        let window_ticks = end_tick.saturating_sub(start_tick).max(1);
        let length_ticks = if self.looped {
            // Preserve the repetition count, including a partial last cycle.
            let old_cycle = u128::from(self.loop_cycle_ticks());
            let scaled = (u128::from(self.length_ticks.max(1)) * u128::from(window_ticks)
                + old_cycle / 2)
                / old_cycle;
            u64::try_from(scaled)
                .unwrap_or(u64::MAX)
                .clamp(1, loop_max_length(window_ticks))
        } else {
            window_ticks
        };
        RetimedWindow {
            source_secs,
            start_secs,
            end_tick,
            window_ticks,
            length_ticks,
        }
    }

    /// Keeps the audio and fade times when its position or the song tempo changes.
    pub fn retime(&mut self, before: &TempoMap, after: &TempoMap, start_tick: u64) {
        self.retime_inner(before, after, start_tick, false);
    }

    /// [`Self::retime`] with an explicit recompute override. Disabling
    /// follow-tempo passes `force_recompute = true` even when the tempo map
    /// did not change, because the clip must snap back from its stretched
    /// tick length to the source window's natural length.
    fn retime_inner(
        &mut self,
        before: &TempoMap,
        after: &TempoMap,
        start_tick: u64,
        force_recompute: bool,
    ) {
        // Pure moves never recompute length: follow-tempo clips keep their
        // tick length at any tempo, and an unchanged constant tempo can
        // only shift the clip (clip-relative warp markers move with it).
        if !force_recompute && (self.follow_tempo || (before == after && before.is_constant())) {
            self.start_tick = start_tick;
            return;
        }
        let geometry = self.retimed_window(before, after, start_tick);
        let old_length = self.length_ticks.max(1);
        if self.looped {
            let old_cycle = self.loop_cycle_ticks();
            let new_cycle = geometry.window_ticks;
            let new_length = geometry.length_ticks;
            if !self.warp_markers.is_empty() {
                let old_cycle128 = u128::from(old_cycle.max(1));
                let new_cycle128 = u128::from(new_cycle);
                for marker in &mut self.warp_markers {
                    let offset = u128::from(marker.offset_ticks);
                    let cycle_index = offset / old_cycle128;
                    let within = offset % old_cycle128;
                    let scaled_within = within * new_cycle128 / old_cycle128;
                    let new_offset = cycle_index * new_cycle128 + scaled_within;
                    marker.offset_ticks = u64::try_from(new_offset).unwrap_or(u64::MAX);
                }
                self.dedup_warp_markers();
            }
            let fade_in = (u128::from(self.fade_in_ticks) * u128::from(new_length)
                + u128::from(old_length) / 2)
                / u128::from(old_length);
            let fade_out = (u128::from(self.fade_out_ticks) * u128::from(new_length)
                + u128::from(old_length) / 2)
                / u128::from(old_length);
            let fade_in_off = (u128::from(self.fade_in_offset_ticks) * u128::from(new_length)
                + u128::from(old_length) / 2)
                / u128::from(old_length);
            let fade_out_off = (u128::from(self.fade_out_offset_ticks) * u128::from(new_length)
                + u128::from(old_length) / 2)
                / u128::from(old_length);
            self.start_tick = start_tick;
            self.loop_length_ticks = Some(new_cycle);
            self.length_ticks = new_length;
            self.source_window_secs = Some(geometry.source_secs);
            self.fade_in_ticks = u64::try_from(fade_in).unwrap_or(u64::MAX);
            self.fade_out_ticks = u64::try_from(fade_out).unwrap_or(u64::MAX);
            self.fade_in_offset_ticks = u64::try_from(fade_in_off).unwrap_or(u64::MAX);
            self.fade_out_offset_ticks = u64::try_from(fade_out_off).unwrap_or(u64::MAX);
            self.clamp_fades();
            return;
        }
        let start = before.tick_to_seconds(self.start_tick);
        let end = before.tick_to_seconds(self.end_tick());
        let vis_in = self.fade_in_ticks.saturating_sub(self.fade_in_offset_ticks);
        let vis_out = self
            .fade_out_ticks
            .saturating_sub(self.fade_out_offset_ticks);
        // A sliced fade can begin before song zero when its clip is moved
        // to the start. The renderer extrapolates that invisible part using
        // the initial tempo; preserve the same time here instead of losing
        // it to saturating tick subtraction on a tempo change.
        let before_zero =
            |ticks: u64| ticks as f64 * 60.0 / (before.bpm_at_tick(0) * f64::from(PPQ));
        let fade_in = before.tick_to_seconds(self.start_tick.saturating_add(vis_in)) - start;
        let fade_in_off = if self.fade_in_offset_ticks > 0 {
            start
                - before.tick_to_seconds(self.start_tick.saturating_sub(self.fade_in_offset_ticks))
                + before_zero(self.fade_in_offset_ticks.saturating_sub(self.start_tick))
        } else {
            0.0
        };
        let fade_out = end - before.tick_to_seconds(self.end_tick().saturating_sub(vis_out))
            + before_zero(vis_out.saturating_sub(self.end_tick()));
        let fade_out_off = if self.fade_out_offset_ticks > 0 {
            before.tick_to_seconds(self.end_tick().saturating_add(self.fade_out_offset_ticks)) - end
        } else {
            0.0
        };
        let duration = geometry.source_secs;
        let new_start = geometry.start_secs;
        let new_end = geometry.end_tick;
        self.start_tick = start_tick;
        self.length_ticks = geometry.length_ticks;
        // Scale the loop cycle with the clip so a tempo change preserves the
        // loop count, and rebase warp markers proportionally inside the new
        // bounds (they pin source positions, which stay put).
        if let Some(cycle) = self.loop_length_ticks {
            self.loop_length_ticks = Some(
                ((cycle as f64 * self.length_ticks as f64 / old_length as f64).round() as u64)
                    .max(1),
            );
        }
        if !self.warp_markers.is_empty() {
            for marker in &mut self.warp_markers {
                let offset = u128::from(marker.offset_ticks);
                let scaled = offset * u128::from(self.length_ticks) / u128::from(old_length);
                marker.offset_ticks = u64::try_from(scaled).unwrap_or(u64::MAX);
            }
            self.dedup_warp_markers();
        }
        self.source_window_secs = Some(duration);
        let new_vis_in = after
            .seconds_to_tick(new_start + fade_in)
            .saturating_sub(start_tick);
        let backwards_ticks = |anchor: u64, target_secs: f64| {
            if target_secs < 0.0 {
                let missing =
                    (-target_secs * after.bpm_at_tick(0) * f64::from(PPQ) / 60.0).round() as u64;
                anchor.saturating_add(missing)
            } else {
                anchor.saturating_sub(after.seconds_to_tick(target_secs))
            }
        };
        let new_in_off = if self.fade_in_offset_ticks > 0 {
            backwards_ticks(start_tick, new_start - fade_in_off)
        } else {
            0
        };
        let new_vis_out = backwards_ticks(new_end, new_start + duration - fade_out);
        let new_out_off = if self.fade_out_offset_ticks > 0 {
            after
                .seconds_to_tick(new_start + duration + fade_out_off)
                .saturating_sub(new_end)
        } else {
            0
        };
        self.fade_in_offset_ticks = new_in_off;
        self.fade_in_ticks = new_vis_in.saturating_add(new_in_off);
        self.fade_out_offset_ticks = new_out_off;
        self.fade_out_ticks = new_vis_out.saturating_add(new_out_off);
        self.clamp_fades();
    }

    /// Project one authored fade along its edge. Returning to its anchor
    /// removes the sliced offset; a fade entirely outside the retained
    /// piece is no longer part of that piece.
    fn project_fade(
        ticks: &mut u64,
        offset: &mut u64,
        sliced: &mut bool,
        removed: u64,
        restored: u64,
        length: u64,
    ) {
        // Apply both directions to the stored offset before clamping.
        let new_offset = offset.saturating_add(removed).saturating_sub(restored);
        if new_offset < *ticks {
            *offset = new_offset;
            *sliced = new_offset > 0 || *ticks > length;
        } else {
            *ticks = 0;
            *offset = 0;
            *sliced = false;
        }
    }

    /// Projects this clip's fade windows and offsets from `[orig_start, orig_end)`
    /// onto a slice `[from, to)` without altering the underlying gain curve.
    pub fn project_fades_to(&mut self, orig_start: u64, orig_end: u64, from: u64, to: u64) {
        let len = to.saturating_sub(from);
        Self::project_fade(
            &mut self.fade_in_ticks,
            &mut self.fade_in_offset_ticks,
            &mut self.fade_in_sliced,
            from.saturating_sub(orig_start),
            orig_start.saturating_sub(from),
            len,
        );
        Self::project_fade(
            &mut self.fade_out_ticks,
            &mut self.fade_out_offset_ticks,
            &mut self.fade_out_sliced,
            orig_end.saturating_sub(to),
            to.saturating_sub(orig_end),
            len,
        );
    }

    /// A right-edge resize keeps an ordinary fade attached to the edge,
    /// but an existing sliced fade still refers to the original envelope.
    /// Project only those anchors before changing length or clamping fades.
    /// Otherwise extending a split print retains the stale offset and the
    /// restored interval audibly fades at the wrong position.
    pub(super) fn project_sliced_fades_for_resize(&mut self, length: u64) {
        if self.fade_in_sliced || self.fade_in_offset_ticks > 0 {
            Self::project_fade(
                &mut self.fade_in_ticks,
                &mut self.fade_in_offset_ticks,
                &mut self.fade_in_sliced,
                0,
                0,
                length,
            );
        }
        if self.fade_out_sliced || self.fade_out_offset_ticks > 0 {
            let removed = self.length_ticks.saturating_sub(length);
            let restored = length.saturating_sub(self.length_ticks);
            Self::project_fade(
                &mut self.fade_out_ticks,
                &mut self.fade_out_offset_ticks,
                &mut self.fade_out_sliced,
                removed,
                restored,
                length,
            );
        }
    }

    /// Keeps both fades inside the clip without overlapping. Fades sliced by
    /// a split or trim preserve their full anchor span unless their visible
    /// portion has collapsed to zero.
    pub fn clamp_fades(&mut self) {
        if self.fade_in_offset_ticks >= self.fade_in_ticks {
            self.fade_in_ticks = 0;
            self.fade_in_offset_ticks = 0;
            self.fade_in_sliced = false;
        } else if self.fade_in_offset_ticks == 0 && !self.fade_in_sliced {
            self.fade_in_ticks = self.fade_in_ticks.min(self.length_ticks);
        }
        let vis_in = self
            .fade_in_ticks
            .saturating_sub(self.fade_in_offset_ticks)
            .min(self.length_ticks);
        if self.fade_out_offset_ticks >= self.fade_out_ticks {
            self.fade_out_ticks = 0;
            self.fade_out_offset_ticks = 0;
            self.fade_out_sliced = false;
        } else if self.fade_out_offset_ticks == 0 && !self.fade_out_sliced {
            self.fade_out_ticks = self
                .fade_out_ticks
                .min(self.length_ticks.saturating_sub(vis_in));
        }
    }
}

/// A warp marker: source-audio position pinned to a tick inside the clip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WarpMarker {
    pub source_secs: f64,
    /// Ticks from the clip's `start_tick` (clip-relative, like note
    /// starts), so moving a clip never touches its markers. Files before
    /// format version 2 stored song-absolute `clip_tick`; they are
    /// converted on load.
    #[serde(alias = "clip_tick")]
    pub offset_ticks: u64,
}

/// Recover the last latched program's selectors AND the subsequent
/// pending selectors. The two snapshots differ whenever a musician
/// preloads the next patch without sending its Program Change yet.
/// Only reconstruct observed selectors; an implicit initial bank remains
/// the receiver's own configured setting.
pub(super) fn bank_prefix(
    hidden: &[MidiControlPoint],
    boundary: &[MidiControlPoint],
    track_channel: u8,
) -> Vec<MidiControlPoint> {
    #[derive(Default)]
    struct Bank {
        selected: [Option<MidiControlPoint>; 2],
        pending: [Option<MidiControlPoint>; 2],
        program: Option<MidiControlPoint>,
    }
    let mut states = std::collections::BTreeMap::<u8, Bank>::new();
    for &point in hidden.iter().filter(|p| p.kind.is_bank_program()) {
        let state = states
            .entry(point.channel.unwrap_or(track_channel))
            .or_default();
        match point.kind {
            MidiControlKind::ControlChange(0) => state.pending[0] = Some(point),
            MidiControlKind::ControlChange(32) => state.pending[1] = Some(point),
            MidiControlKind::ProgramChange => {
                state.selected = state.pending;
                state.program = Some(point);
            }
            _ => unreachable!("bank family"),
        }
    }
    let programs_at_edge: std::collections::BTreeSet<_> = boundary
        .iter()
        .filter(|p| p.tick == 0 && p.kind == MidiControlKind::ProgramChange)
        .map(|p| p.channel.unwrap_or(track_channel))
        .collect();
    let mut out = Vec::new();
    for (channel, state) in states {
        if let Some(program) = state
            .program
            .filter(|_| !programs_at_edge.contains(&channel))
        {
            out.extend(state.selected.into_iter().flatten());
            out.push(program);
            // Pending selectors MUST follow the reconstructed program,
            // even at the same tick. Skip unchanged values.
            for (selected, pending) in state.selected.into_iter().zip(state.pending) {
                if let Some(pending) =
                    pending.filter(|p| selected.is_none_or(|s| s.value != p.value))
                {
                    out.push(pending);
                }
            }
        } else {
            // No older program, or an authored program at the cut will
            // naturally latch the pending bank. Do not replay an old PC.
            out.extend(state.pending.into_iter().flatten());
        }
    }
    out
}

/// One edge move, applied independently to the active and alternate takes.
/// Visible events are local to the new edge. Hidden events remain source-relative.
#[derive(Clone, Copy)]
struct MidiTrim {
    old_offset: u64,
    offset: u64,
    leading_silence: u64,
}

impl MidiTrim {
    fn notes(self, visible: &mut Vec<MidiNote>, hidden: &mut Vec<MidiNote>) {
        let Self {
            old_offset,
            offset,
            leading_silence,
        } = self;
        let mut source = std::mem::take(hidden);
        // Look up only the hidden halves by ID. Repeatedly searching all
        // visible notes here would make dense multi-take edge drags quadratic.
        let mut heads = std::collections::HashMap::with_capacity(source.len());
        for (index, note) in source.iter_mut().enumerate() {
            note.start_tick = note.start_tick.saturating_add(leading_silence);
            heads.insert(note.id, index);
        }
        for mut note in visible.drain(..) {
            note.start_tick = note
                .start_tick
                .saturating_add(old_offset)
                .saturating_add(leading_silence);
            if let Some(index) = heads.remove(&note.id) {
                let prefix = &mut source[index];
                if prefix.end_tick() == note.start_tick {
                    prefix.duration_ticks =
                        prefix.duration_ticks.saturating_add(note.duration_ticks);
                    prefix.pitch = note.pitch;
                    prefix.velocity = note.velocity;
                    prefix.channel = note.channel;
                } else {
                    // A moved attack is no longer attached to its old head.
                    *prefix = note;
                }
            } else {
                source.push(note);
            }
        }
        for note in source {
            let note_end = note.end_tick();
            if note.start_tick < offset {
                hidden.push(MidiNote {
                    duration_ticks: note_end.min(offset) - note.start_tick,
                    ..note
                });
            }
            if note_end > offset {
                visible.push(MidiNote {
                    start_tick: note.start_tick.saturating_sub(offset),
                    duration_ticks: note_end - note.start_tick.max(offset),
                    ..note
                });
            }
        }
    }

    fn controls(
        self,
        visible: &mut Vec<MidiControlPoint>,
        hidden: &mut Vec<MidiControlPoint>,
        old_chase: &std::collections::HashSet<u64>,
        chase: &mut Vec<u64>,
        track_channel: u8,
        allocate: &mut impl FnMut() -> u64,
    ) {
        let effective =
            |p: &MidiControlPoint| (p.channel.unwrap_or(track_channel), p.kind.order_key());
        hidden.sort_by_key(|p| p.dispatch_key());
        // Remove unchanged chased values, including both sides of a bank
        // latch. An explicitly edited value still survives extension.
        if self.old_offset > 0 {
            let old_bank = bank_prefix(hidden, &[], track_channel);
            visible.retain(|p| {
                if p.tick != 0 || !old_chase.contains(&p.id) {
                    return true;
                }
                if p.kind.is_bank_program() {
                    !old_bank
                        .iter()
                        .any(|q| effective(q) == effective(p) && q.value == p.value)
                } else {
                    !hidden
                        .iter()
                        .rev()
                        .find(|q| effective(q) == effective(p))
                        .is_some_and(|q| q.value == p.value)
                }
            });
        }
        let mut source = std::mem::take(hidden);
        source.extend(visible.drain(..).map(|mut point| {
            point.tick = point.tick.saturating_add(self.old_offset);
            point
        }));
        for mut point in source {
            point.tick = point.tick.saturating_add(self.leading_silence);
            if point.tick < self.offset {
                hidden.push(point);
            } else {
                point.tick -= self.offset;
                visible.push(point);
            }
        }
        let mut seen = visible
            .iter()
            .filter(|p| p.tick == 0)
            .map(effective)
            .collect::<std::collections::BTreeSet<_>>();
        hidden.sort_by_key(|p| p.dispatch_key());
        // The complete bank prefix must run before authored commands at the
        // new edge. Emit the originally latched bank, PC, then pending bank.
        let mut bank = bank_prefix(hidden, visible, track_channel);
        for point in &mut bank {
            point.id = allocate();
            point.tick = 0;
            chase.push(point.id);
        }
        if !bank.is_empty() {
            bank.append(visible);
            *visible = bank;
        }
        for &point in hidden.iter().rev() {
            if matches!(
                point.kind,
                MidiControlKind::PitchBend
                    | MidiControlKind::ChannelPressure
                    | MidiControlKind::ControlChange(1 | 7 | 10 | 11 | 64 | 66 | 67 | 74)
            ) && seen.insert(effective(&point))
            {
                let id = allocate();
                chase.push(id);
                visible.push(MidiControlPoint {
                    id,
                    tick: 0,
                    ..point
                });
            }
        }
        visible.sort_by_key(|p| p.dispatch_key());
    }
}

/// `clip`'s warp markers whose song tick lies strictly inside `(from, to)`,
/// re-expressed relative to a piece starting at `from`.
///
/// A looped clip stores its markers once, relative to the first cycle, and
/// every repetition replays them (each cycle restarts the same source
/// window, so `source_secs` is identical per cycle). The occurrences in
/// every cycle that intersects `(from, to)` are therefore projected, not
/// only cycle zero's — otherwise slicing, splitting, trimming or comping
/// inside a later repetition silently drops its warp. A range crossing a
/// cycle boundary would replay the source backwards, which one unlooped
/// piece cannot express; the result keeps markers strictly increasing in
/// both axes (the first occurrence wins).
pub(super) fn rebase_warp_markers(clip: &AudioClip, from: u64, to: u64) -> Vec<WarpMarker> {
    let project = |tick: u64, marker: &WarpMarker| {
        (tick > from && tick < to).then(|| WarpMarker {
            offset_ticks: tick - from,
            ..*marker
        })
    };
    if !clip.looped {
        return clip
            .warp_markers
            .iter()
            .filter_map(|marker| {
                project(clip.start_tick.saturating_add(marker.offset_ticks), marker)
            })
            .collect();
    }
    let cycle = clip.loop_cycle_ticks().max(1);
    let first_cycle = from.saturating_sub(clip.start_tick) / cycle;
    let last_cycle = to
        .saturating_sub(clip.start_tick)
        .div_ceil(cycle)
        .min(clip.length_ticks.div_ceil(cycle));
    let mut out: Vec<WarpMarker> = Vec::new();
    for k in first_cycle..last_cycle.max(first_cycle) {
        let cycle_start = clip.start_tick.saturating_add(k.saturating_mul(cycle));
        for marker in clip.warp_markers.iter().filter(|m| m.offset_ticks < cycle) {
            let tick = cycle_start.saturating_add(marker.offset_ticks);
            if tick >= clip.end_tick() {
                continue;
            }
            if let Some(projected) = project(tick, marker)
                && out.last().is_none_or(|prev| {
                    projected.offset_ticks > prev.offset_ticks
                        && projected.source_secs > prev.source_secs
                })
            {
                out.push(projected);
            }
        }
    }
    out
}

/// Warp markers for a clip slipped by `delta_secs` of source, computed from
/// a drag-start snapshot (never by shifting the live markers in place), so
/// dragging right and back left is lossless: shifting a snapshot by `+d`
/// and then by `-d` reproduces it exactly. Marker `source_secs` are
/// absolute in the source file, so a slip moves them by the same delta as
/// the clip offset, preserving every segment's source span.
pub fn shifted_warp_markers(snapshot: &[WarpMarker], delta_secs: f64) -> Vec<WarpMarker> {
    snapshot
        .iter()
        .map(|marker| WarpMarker {
            source_secs: marker.source_secs + delta_secs,
            ..*marker
        })
        .collect()
}
