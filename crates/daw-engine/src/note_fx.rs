//! Pre-instrument note FX chain: arpeggiator, chord expansion, scale
//! enforcement, and per-note chance. Fixed-size state, zero allocation on
//! the audio thread; emitted notes go into a fixed-size output buffer the
//! mixer dispatches to the synth / CLAP instrument.

use daw_core::ArpMode;
use daw_core::{GridDivision, MAX_NOTE_FX, NoteFxConfig, PPQ, TimeSignature};

use crate::synth::NoteSource;

/// One note produced by the chain: `(pitch, velocity, is_on)`, tagged with
/// the originating source so dispatch releases the right voice bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FxNote {
    pub pitch: u8,
    pub velocity: u8,
    pub on: bool,
    pub source: NoteSource,
    pub note_id: Option<u64>,
    /// Explicit MIDI channel carried through the chain, or the track default.
    pub channel: Option<u8>,
}

/// Fixed-size emission buffer for one `note_on`/`note_off`/`tick` call.
#[derive(Debug, Clone, Copy)]
pub struct FxOut {
    pub notes: [FxNote; 128],
    pub len: usize,
}

impl Default for FxOut {
    fn default() -> Self {
        Self::new()
    }
}

impl FxOut {
    pub const fn new() -> Self {
        Self {
            notes: [FxNote {
                channel: None,
                pitch: 60,
                velocity: 0,
                on: false,
                source: NoteSource::Sequencer,
                note_id: None,
            }; 128],
            len: 0,
        }
    }

    fn push(
        &mut self,
        pitch: u8,
        velocity: u8,
        on: bool,
        source: NoteSource,
        note_id: Option<u64>,
        channel: Option<u8>,
    ) {
        if self.len < self.notes.len() {
            self.notes[self.len] = FxNote {
                pitch,
                velocity,
                on,
                source,
                note_id,
                channel,
            };
            self.len += 1;
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = FxNote> + '_ {
        self.notes[..self.len].iter().copied()
    }
}

#[derive(Clone, Copy)]
struct HeldNote {
    /// Pitch actually sounded after scale/chord expansion.
    pitch: u8,
    /// Original input pitch of the physical note that produced this tone.
    /// Note-offs match on it so releasing one key only lifts that key's
    /// expansion, never a sibling chord or a compounded tone.
    root_pitch: u8,
    velocity: u8,
    source: NoteSource,
    /// Root note ID of the originating note (all expanded tones share it).
    note_id: Option<u64>,
    /// Voice ID emitted for this exact tone (root ID, or its chord derivative).
    tone_id: Option<u64>,
    /// Explicit MIDI channel carried from the originating note.
    channel: Option<u8>,
}

/// Deterministic per-interval voice identity for chord tones: the root
/// keeps the source note ID, each interval position gets its own.
fn chord_note_id(base: Option<u64>, interval_index: usize) -> Option<u64> {
    base.map(|id| {
        daw_core::derive_note_id(
            id,
            daw_core::NoteSalt::ChordInterval(u8::try_from(interval_index).unwrap_or(u8::MAX)),
        )
    })
}

/// One arpeggiator pitch currently sounding, with its origin.
#[derive(Clone, Copy)]
struct ArpSounding {
    pitch: u8,
    source: NoteSource,
    /// Voice ID emitted for this tone.
    note_id: Option<u64>,
    /// Root note ID of the originating physical note (chase filtering).
    root_note_id: Option<u64>,
    /// Input pitch of the originating physical note before note FX.
    input_pitch: u8,
    /// Explicit MIDI channel carried from the originating note.
    channel: Option<u8>,
}

/// Pre-allocated note-FX state for one track channel.
pub struct TrackNoteFxChain {
    configs: [Option<NoteFxConfig>; MAX_NOTE_FX],
    held: [Option<HeldNote>; 64],
    /// Arpeggiator pattern: pitches currently sounding.
    arp_sounding: [Option<ArpSounding>; 16],
    arp_sounding_count: usize,
    arp_index: usize,
    arp_up: bool,
    /// Continuous sample-phase accumulator for the arpeggiator clock:
    /// stepping is driven by rendered frames (not song-tick comparisons),
    /// so it keeps stepping while stopped and resyncs cleanly on seeks.
    arp_phase: f64,
    next_step_phase: Option<f64>,
    gate_off_phase: Option<f64>,
    /// Last tick() call's sample rate / bpm, for step sizing in note_on.
    arp_sr: u32,
    arp_bpm: f32,
    last_tick: u64,
    signature: TimeSignature,
    rng: u32,
}

impl Default for TrackNoteFxChain {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl TrackNoteFxChain {
    /// Creates a chain whose arpeggiator clock starts at the engine's
    /// sample rate, so a note-on before the first [`Self::tick`] sizes its
    /// first step correctly.
    pub fn new(sample_rate: u32) -> Self {
        Self {
            configs: [None; MAX_NOTE_FX],
            held: [None; 64],
            arp_sounding: [None; 16],
            arp_sounding_count: 0,
            arp_index: 0,
            arp_up: true,
            arp_phase: 0.0,
            next_step_phase: None,
            gate_off_phase: None,
            arp_sr: sample_rate.max(1),
            arp_bpm: 120.0,
            last_tick: 0,
            signature: TimeSignature::FOUR_FOUR,
            rng: 0x9E37_79B9,
        }
    }

    /// Syncs the arpeggiator clock rate/tempo without touching held notes.
    /// Called when the engine tempo changes so the next note-on sizes its
    /// first step at the current tempo even before the next [`Self::tick`].
    pub fn set_tempo(&mut self, sample_rate: u32, bpm: f32) {
        self.arp_sr = sample_rate.max(1);
        if bpm.is_finite() && bpm > 0.0 {
            self.arp_bpm = bpm;
        }
    }

    /// Replaces the configuration and silences any held/arpeggiated notes
    /// (returned in `out` for the mixer to dispatch as note-offs). An
    /// identical configuration is a no-op: unrelated engine syncs re-send
    /// the same configs and must not kill held notes or arpeggios.
    pub fn set_configs(&mut self, configs: &[NoteFxConfig], out: &mut FxOut) {
        let incoming = &configs[..configs.len().min(MAX_NOTE_FX)];
        let current_count = self.configs.iter().filter(|cfg| cfg.is_some()).count();
        if current_count == incoming.len()
            && self
                .configs
                .iter()
                .flatten()
                .zip(incoming.iter())
                .all(|(current, next)| current == next)
        {
            return;
        }
        self.release_all(out);
        self.configs = [None; MAX_NOTE_FX];
        for (slot, cfg) in self
            .configs
            .iter_mut()
            .zip(configs.iter().take(MAX_NOTE_FX))
        {
            *slot = Some(*cfg);
        }
    }

    #[must_use]
    pub fn last_tick(&self) -> u64 {
        self.last_tick
    }

    #[must_use]
    pub fn has_enabled(&self) -> bool {
        self.configs.iter().flatten().any(NoteFxConfig::is_enabled)
    }

    /// Whether the chain is sounding this sequencer voice. A note that was
    /// already playing when the first Note FX was switched on is not here.
    pub(crate) fn sounds(&self, voice_id: u64, pitch: u8) -> bool {
        self.held.iter().flatten().any(|note| {
            note.source == NoteSource::Sequencer
                && note.tone_id == Some(voice_id)
                && note.pitch == pitch
        }) || self.arp_sounding.iter().flatten().any(|note| {
            note.source == NoteSource::Sequencer
                && note.note_id == Some(voice_id)
                && note.pitch == pitch
        })
    }

    fn arp_config(&self) -> Option<(GridDivision, ArpMode, u8, f32)> {
        self.configs.iter().flatten().find_map(|cfg| match cfg {
            NoteFxConfig::Arpeggiator {
                enabled: true,
                rate,
                mode,
                octaves,
                gate,
            } => Some((*rate, *mode, *octaves, *gate)),
            _ => None,
        })
    }

    fn next_rand(&mut self) -> u32 {
        // xorshift32
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x
    }

    fn apply_chance(&mut self, pitch: u8) -> bool {
        let _ = pitch;
        let probability = self.configs.iter().flatten().find_map(|cfg| match cfg {
            NoteFxConfig::NoteChance {
                enabled: true,
                probability,
            } => Some(*probability),
            _ => None,
        });
        match probability {
            Some(p) => (self.next_rand() % 10_000) as f32 / 10_000.0 < p,
            None => true,
        }
    }

    fn snap_scale(&self, pitch: u8) -> u8 {
        for cfg in self.configs.iter().flatten() {
            if let NoteFxConfig::ScaleEnforcer {
                enabled: true,
                root,
                kind,
            } = cfg
            {
                return enforce_scale(pitch, *root, *kind as usize);
            }
        }
        pitch
    }

    /// Feeds a note-on through the chain at song `tick`.
    #[allow(clippy::too_many_arguments)]
    pub fn note_on(
        &mut self,
        pitch: u8,
        velocity: u8,
        channel: Option<u8>,
        tick: u64,
        source: NoteSource,
        note_id: Option<u64>,
        out: &mut FxOut,
    ) {
        self.last_tick = tick.max(self.last_tick);
        if !self.apply_chance(pitch) {
            return;
        }
        let root_pitch = pitch;
        let pitch = self.snap_scale(pitch);
        // Slot-ordered expansion: Chord configs before the Arpeggiator
        // feed their tones into the held set the arp pattern walks;
        // chords after it harmonize each arp step (in `arp_step`).
        // Held notes are keyed by origin and sounded pitch. Two stacked
        // chords may reach the same pitch; emit it only once per root.
        let mut tones = [pitch; 16];
        let mut tone_count = 1_usize;
        let mut seen_arp = false;
        for cfg in self.configs.iter().flatten() {
            match cfg {
                NoteFxConfig::Chord {
                    enabled: true,
                    intervals,
                } if !seen_arp => {
                    let base_count = tone_count;
                    for index in 0..base_count {
                        let tone_pitch = tones[index];
                        for &interval in intervals {
                            let p = i16::from(tone_pitch) + i16::from(interval);
                            if (0..=127).contains(&p)
                                && tone_count < tones.len()
                                && !tones[..tone_count].contains(&(p as u8))
                            {
                                tones[tone_count] = p as u8;
                                tone_count += 1;
                            }
                        }
                    }
                }
                NoteFxConfig::Arpeggiator { enabled: true, .. } => {
                    seen_arp = true;
                }
                _ => {}
            }
        }
        // Remember every expanded tone for arpeggiation / chord cleanup,
        // deduplicated by origin+tone so a mount/bypass re-chase never appends
        // a second held entry for the same note.
        for (index, &tone_pitch) in tones[..tone_count].iter().enumerate() {
            let tone_id = if index == 0 {
                note_id
            } else {
                chord_note_id(note_id, index - 1)
            };
            if let Some(existing) = self.held.iter_mut().find(|h| {
                h.is_some_and(|note| {
                    note.source == source
                        && note.note_id == note_id
                        && note.channel == channel
                        && note.root_pitch == root_pitch
                        && note.pitch == tone_pitch
                })
            }) {
                if let Some(note) = existing {
                    note.pitch = tone_pitch;
                    note.velocity = velocity;
                    note.tone_id = tone_id;
                }
            } else if let Some(slot) = self.held.iter_mut().find(|h| h.is_none()) {
                *slot = Some(HeldNote {
                    pitch: tone_pitch,
                    root_pitch,
                    velocity,
                    source,
                    note_id,
                    tone_id,
                    channel,
                });
            } else {
                // No release slot: skip just this tone, never a held voice.
                continue;
            }
            if !seen_arp {
                out.push(tone_pitch, velocity, true, source, tone_id, channel);
            }
        }
        if seen_arp && self.next_step_phase.is_none() {
            self.arp_step(out);
        }
    }

    /// Feeds a note-off through the chain.
    pub fn note_off(
        &mut self,
        pitch: u8,
        channel: Option<u8>,
        source: NoteSource,
        note_id: Option<u64>,
        out: &mut FxOut,
    ) {
        let root_pitch = pitch.min(127);
        let arp = self.arp_config().is_some();
        let mut released = 0_usize;
        for slot in &mut self.held {
            let Some(note) = *slot else {
                continue;
            };
            // Match the exact physical note that created the expansion:
            // (source, note_id, root_pitch). A live key has no note_id, so
            // the root pitch keeps sibling chord/arp keys held.
            if note.source == source
                && note.note_id == note_id
                && note.channel == channel
                && note.root_pitch == root_pitch
            {
                *slot = None;
                released += 1;
                if !arp {
                    out.push(
                        note.pitch,
                        0,
                        false,
                        note.source,
                        note.tone_id,
                        note.channel,
                    );
                }
            }
        }
        if arp {
            if released == 0 {
                // A note the arpeggiator never took in (held from before the
                // arp was added or enabled) still sounds raw: release it.
                out.push(root_pitch, 0, false, source, note_id, channel);
            }
            if self.held.iter().all(Option::is_none) {
                self.stop_arp(out);
            }
            return;
        }
        if released == 0 {
            // The chain never expanded this note (chance-dropped, or FX
            // changed mid-note): emit a raw off so nothing hangs.
            out.push(root_pitch, 0, false, source, note_id, channel);
        }
    }

    fn step_samples(&self, rate: GridDivision) -> f64 {
        let bpm = if self.arp_bpm.is_finite() && self.arp_bpm > 0.0 {
            self.arp_bpm as f64
        } else {
            120.0
        };
        (rate.ticks(self.signature).max(1) as f64 / PPQ as f64)
            * (60.0 * f64::from(self.arp_sr.max(1)) / bpm)
    }

    /// Advances the arpeggiator clock by `frames` rendered samples.
    /// Phase-based (not song-tick comparison), so the pattern keeps
    /// stepping while stopped; a backward tick jump (loop wrap / seek)
    /// resyncs the next boundary one step ahead instead of stalling.
    pub fn tick(
        &mut self,
        frames: usize,
        sample_rate: u32,
        bpm: f32,
        signature: TimeSignature,
        now_tick: u64,
        out: &mut FxOut,
    ) {
        self.signature = signature;
        self.arp_sr = sample_rate.max(1);
        if bpm.is_finite() && bpm > 0.0 {
            self.arp_bpm = bpm;
        }
        let backward = now_tick < self.last_tick;
        self.last_tick = now_tick;
        self.arp_phase += frames as f64;
        let Some((rate, _, _, _gate)) = self.arp_config() else {
            return;
        };
        let step_samples = self.step_samples(rate);
        if backward {
            if self.next_step_phase.is_some() {
                self.next_step_phase = Some(self.arp_phase + step_samples);
            }
            return;
        }
        if let Some(off) = self.gate_off_phase
            && self.arp_phase >= off
        {
            self.gate_off_phase = None;
            for slot in self.arp_sounding.iter_mut().take(self.arp_sounding_count) {
                if let Some(entry) = slot.take() {
                    out.push(
                        entry.pitch,
                        0,
                        false,
                        entry.source,
                        entry.note_id,
                        entry.channel,
                    );
                }
            }
            self.arp_sounding_count = 0;
        }
        // Bounded catch-up: a large host buffer must not drop steps, and
        // the drift-free boundary advance in `arp_step` keeps the grid.
        let mut steps = 0_usize;
        while steps < 4
            && self
                .next_step_phase
                .is_some_and(|next| self.arp_phase >= next)
            && self.held.iter().any(Option::is_some)
        {
            self.arp_step(out);
            steps += 1;
        }
        // Still behind after the bounded catch-up (very large block or very
        // short grid): resync one step ahead instead of lagging forever.
        if self
            .next_step_phase
            .is_some_and(|next| self.arp_phase >= next)
        {
            self.next_step_phase = Some(self.arp_phase + step_samples);
        }
    }

    fn stop_arp(&mut self, out: &mut FxOut) {
        for slot in self.arp_sounding.iter_mut().take(self.arp_sounding_count) {
            if let Some(entry) = slot.take() {
                out.push(
                    entry.pitch,
                    0,
                    false,
                    entry.source,
                    entry.note_id,
                    entry.channel,
                );
            }
        }
        self.arp_sounding_count = 0;
        self.next_step_phase = None;
        self.gate_off_phase = None;
        self.arp_index = 0;
    }

    /// Compacts sounding entries to the front after scoped removal.
    fn compact_arp_sounding(&mut self) {
        let mut write = 0_usize;
        for read in 0..self.arp_sounding.len() {
            if let Some(entry) = self.arp_sounding[read] {
                self.arp_sounding[write] = Some(entry);
                if write != read {
                    self.arp_sounding[read] = None;
                }
                write += 1;
            }
        }
        self.arp_sounding_count = write;
    }

    /// Releases held/arpeggiated notes originating from `source` only.
    pub fn release_source(&mut self, source: NoteSource, out: &mut FxOut) {
        for slot in &mut self.arp_sounding {
            if slot.is_some_and(|entry| entry.source == source) {
                let entry = slot.take().expect("sounding entry present");
                out.push(
                    entry.pitch,
                    0,
                    false,
                    entry.source,
                    entry.note_id,
                    entry.channel,
                );
            }
        }
        self.compact_arp_sounding();
        for held in self.held.iter_mut() {
            if held.is_some_and(|note| note.source == source) {
                let note = held.take().expect("held entry present");
                Self::release_held(&self.configs, note, out);
            }
        }
        if self.arp_config().is_some() && self.held.iter().all(Option::is_none) {
            self.stop_arp(out);
        }
    }

    /// Releases sequencer notes the `keep` filter rejects (loop/seek chase).
    pub fn release_sequencer_except(
        &mut self,
        track_id: u64,
        keep: &mut impl FnMut(u64, u64, u8) -> bool,
        out: &mut FxOut,
    ) {
        for slot in &mut self.arp_sounding {
            let rejected = slot.is_some_and(|entry| {
                entry.source == NoteSource::Sequencer
                    && !keep(track_id, entry.root_note_id.unwrap_or(0), entry.input_pitch)
            });
            if rejected {
                let entry = slot.take().expect("sounding entry present");
                out.push(
                    entry.pitch,
                    0,
                    false,
                    entry.source,
                    entry.note_id,
                    entry.channel,
                );
            }
        }
        self.compact_arp_sounding();
        for held in self.held.iter_mut() {
            let rejected = held.is_some_and(|note| {
                note.source == NoteSource::Sequencer
                    && !keep(track_id, note.note_id.unwrap_or(0), note.root_pitch)
            });
            if rejected {
                let note = held.take().expect("held entry present");
                Self::release_held(&self.configs, note, out);
            }
        }
        if self.arp_config().is_some() && self.held.iter().all(Option::is_none) {
            self.stop_arp(out);
        }
    }

    /// Pushes the note-off for one held tone (each expanded tone has its own
    /// held entry, so no re-expansion is needed).
    fn release_held(
        _configs: &[Option<NoteFxConfig>; MAX_NOTE_FX],
        note: HeldNote,
        out: &mut FxOut,
    ) {
        out.push(
            note.pitch,
            0,
            false,
            note.source,
            note.tone_id,
            note.channel,
        );
    }

    /// Releases every held and arpeggiated note.
    pub fn release_all(&mut self, out: &mut FxOut) {
        self.stop_arp(out);
        for held in self.held.iter_mut() {
            if let Some(note) = held.take() {
                Self::release_held(&self.configs, note, out);
            }
        }
    }

    fn arp_step(&mut self, out: &mut FxOut) {
        let Some((rate, mode, octaves, gate)) = self.arp_config() else {
            return;
        };
        // Release the previous step unconditionally: within one chunk the
        // catch-up loop may fire several steps, and every note-on must get
        // its matching note-off even when the gate window has not elapsed.
        for slot in self.arp_sounding.iter_mut().take(self.arp_sounding_count) {
            if let Some(entry) = slot.take() {
                out.push(
                    entry.pitch,
                    0,
                    false,
                    entry.source,
                    entry.note_id,
                    entry.channel,
                );
            }
        }
        self.arp_sounding_count = 0;
        self.gate_off_phase = None;
        // Pattern pitches: held notes expanded over octaves, in mode order.
        let mut pattern: [u8; 64] = [0; 64];
        let mut count = 0_usize;
        let mut held_pitches: [u8; 64] = [0; 64];
        let mut held_count = 0_usize;
        for held in self.held.iter().flatten() {
            if held_count < held_pitches.len() {
                held_pitches[held_count] = held.pitch;
                held_count += 1;
            }
        }
        held_pitches[..held_count].sort_unstable();
        for octave in 0..u32::from(octaves.min(4)) {
            for &pitch in held_pitches[..held_count].iter() {
                let p = i16::from(pitch) + 12 * octave as i16;
                if (0..=127).contains(&p) && count < pattern.len() {
                    pattern[count] = p as u8;
                    count += 1;
                }
            }
        }
        if count == 0 {
            self.next_step_phase = None;
            return;
        }
        let idx = match mode {
            ArpMode::Random => (self.next_rand() as usize) % count,
            ArpMode::Up => {
                let i = self.arp_index % count;
                self.arp_index = self.arp_index.wrapping_add(1);
                i
            }
            ArpMode::Down => {
                let i = (count - 1).saturating_sub(self.arp_index % count);
                self.arp_index = self.arp_index.wrapping_add(1);
                i
            }
            ArpMode::UpDown => {
                if count == 1 {
                    0
                } else {
                    let period = 2 * count - 2;
                    let pos = self.arp_index % period;
                    self.arp_index = (self.arp_index + 1) % period;
                    if pos < count { pos } else { period - pos }
                }
            }
        };
        let _ = self.arp_up;
        let pitch = pattern[idx.min(count - 1)];
        let (velocity, source, root_note_id, root_pitch, channel) = self
            .held
            .iter()
            .flatten()
            .find(|h| h.pitch % 12 == pitch % 12)
            .map_or_else(
                || {
                    self.held
                        .iter()
                        .flatten()
                        .next()
                        .map_or((100, NoteSource::Sequencer, None, pitch, None), |h| {
                            (h.velocity, h.source, h.note_id, h.root_pitch, h.channel)
                        })
                },
                |h| (h.velocity, h.source, h.note_id, h.root_pitch, h.channel),
            );
        // Chord configs after the Arpeggiator harmonize each arp step.
        let mut post_arp_chords: [[i8; 4]; 4] = [[0; 4]; 4];
        let mut post_arp_count = 0_usize;
        if let Some(arp_pos) = self
            .configs
            .iter()
            .position(|cfg| matches!(cfg, Some(NoteFxConfig::Arpeggiator { enabled: true, .. })))
        {
            for cfg in self.configs[arp_pos + 1..].iter().flatten() {
                if let NoteFxConfig::Chord {
                    enabled: true,
                    intervals,
                } = cfg
                    && post_arp_count < post_arp_chords.len()
                {
                    post_arp_chords[post_arp_count] = *intervals;
                    post_arp_count += 1;
                }
            }
        }
        out.push(pitch, velocity, true, source, root_note_id, channel);
        self.arp_sounding_count = 0;
        if self.arp_sounding_count < 16 {
            self.arp_sounding[self.arp_sounding_count] = Some(ArpSounding {
                pitch,
                source,
                note_id: root_note_id,
                root_note_id,
                input_pitch: root_pitch,
                channel,
            });
            self.arp_sounding_count += 1;
        }
        for intervals in &post_arp_chords[..post_arp_count] {
            for (index, &interval) in intervals.iter().enumerate().filter(|&(_, &i)| i != 0) {
                let p = i16::from(pitch) + i16::from(interval);
                if !(0..=127).contains(&p) {
                    continue;
                }
                let tone_id = chord_note_id(root_note_id, index);
                out.push(p as u8, velocity, true, source, tone_id, channel);
                if self.arp_sounding_count < 16 {
                    self.arp_sounding[self.arp_sounding_count] = Some(ArpSounding {
                        pitch: p as u8,
                        source,
                        note_id: tone_id,
                        root_note_id,
                        input_pitch: root_pitch,
                        channel,
                    });
                    self.arp_sounding_count += 1;
                }
            }
        }
        let step_samples = self.step_samples(rate);
        // Advance from the previous boundary (not from `arp_phase`) so the
        // grid never drifts; only the initial step (no boundary yet) and
        // backward seeks resync to `arp_phase + step`.
        self.next_step_phase = Some(self.next_step_phase.unwrap_or(self.arp_phase) + step_samples);
        self.gate_off_phase = Some(self.arp_phase + (step_samples * f64::from(gate)).max(1.0));
    }
}

/// Snap `pitch` to the nearest in-scale pitch (root pitch-class, kind index
/// into the piano-roll scale table replicated here as degree sets).
pub fn enforce_scale(pitch: u8, root: u8, kind: usize) -> u8 {
    let degrees: &[u8] = match kind {
        0 => &[0, 2, 4, 5, 7, 9, 11], // Major
        1 => &[0, 2, 3, 5, 7, 8, 10], // Natural minor
        2 => &[0, 2, 4, 5, 7, 9, 10], // Mixolydian
        3 => &[0, 2, 4, 7, 9],        // Major pentatonic
        4 => &[0, 3, 5, 7, 10],       // Minor pentatonic
        5 => &[0, 2, 3, 5, 7, 9, 10], // Dorian
        6 => &[0, 2, 3, 5, 7, 8, 11], // Harmonic minor
        _ => &[0, 2, 4, 5, 7, 9, 11],
    };
    let in_scale = |p: u8| {
        let degree = (p % 12 + 12 - root % 12) % 12;
        degrees.contains(&degree)
    };
    if in_scale(pitch) {
        return pitch;
    }
    for distance in 1..=12_i16 {
        let up = i16::from(pitch) + distance;
        if up <= 127 && in_scale(up as u8) {
            return up as u8;
        }
        let down = i16::from(pitch) - distance;
        if down >= 0 && in_scale(down as u8) {
            return down as u8;
        }
    }
    pitch
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::{ArpMode, GridDivision};

    fn out_notes(out: &FxOut) -> Vec<(u8, u8, bool)> {
        out.iter().map(|n| (n.pitch, n.velocity, n.on)).collect()
    }

    #[test]
    fn arpeggiator_passes_through_the_off_of_a_note_it_never_took_in() {
        let mut chain = TrackNoteFxChain::new(48_000);
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Sixteenth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.5,
            }],
            &mut FxOut::new(),
        );
        let mut out = FxOut::new();
        chain.note_off(60, None, NoteSource::Live, None, &mut out);
        assert_eq!(out_notes(&out), vec![(60, 0, false)]);
    }

    #[test]
    fn dense_chords_never_emit_untracked_voices_even_at_the_partial_boundary() {
        let mut chain = TrackNoteFxChain::new(48_000);
        chain.set_configs(
            &[NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 0, 0],
            }],
            &mut FxOut::new(),
        );
        let mut ons = Vec::new();
        let mut offs = Vec::new();
        for id in 0..24 {
            let mut out = FxOut::new();
            assert_no_alloc::assert_no_alloc(|| {
                chain.note_on(
                    30 + id,
                    90,
                    Some(2),
                    0,
                    NoteSource::Sequencer,
                    Some(u64::from(id)),
                    &mut out,
                )
            });
            ons.extend(out.iter().map(|n| (n.pitch, n.note_id, n.channel)));
        }
        for id in 0..24 {
            let mut out = FxOut::new();
            assert_no_alloc::assert_no_alloc(|| {
                chain.note_off(
                    30 + id,
                    Some(2),
                    NoteSource::Sequencer,
                    Some(u64::from(id)),
                    &mut out,
                )
            });
            offs.extend(out.iter().map(|n| (n.pitch, n.note_id, n.channel)));
        }
        assert_eq!(ons.len(), 64, "admit each tone that still fits");
        assert!(
            ons.iter().all(|tone| offs.contains(tone)),
            "an emitted tone cannot be released"
        );
        assert!(chain.held.iter().all(Option::is_none));
        let mut out = FxOut::new();
        chain.note_on(
            60,
            90,
            Some(2),
            0,
            NoteSource::Sequencer,
            Some(91),
            &mut out,
        );
        assert_eq!(out.len, 3, "full capacity returns after release");
    }

    #[test]
    fn stacked_intervals_cannot_create_duplicate_unreleasable_voices() {
        let mut chain = TrackNoteFxChain::default();
        let chord = NoteFxConfig::Chord {
            enabled: true,
            intervals: [4, 7, 0, 0],
        };
        let mut out = FxOut::new();
        chain.set_configs(&[chord, chord], &mut out);
        chain.note_on(60, 90, None, 0, NoteSource::Sequencer, Some(31), &mut out);
        let mut ons: Vec<_> = out.iter().map(|n| (n.pitch, n.note_id)).collect();
        let mut out = FxOut::new();
        chain.note_off(60, None, NoteSource::Sequencer, Some(31), &mut out);
        let mut offs: Vec<_> = out.iter().map(|n| (n.pitch, n.note_id)).collect();
        ons.sort_unstable();
        offs.sort_unstable();
        assert_eq!(ons, offs);
    }

    #[test]
    fn chord_expands_and_releases() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 12, 0],
            }],
            &mut out,
        );
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, None, &mut out);
        assert_eq!(
            out_notes(&out),
            vec![
                (60, 100, true),
                (64, 100, true),
                (67, 100, true),
                (72, 100, true)
            ]
        );
        let mut out = FxOut::new();
        chain.note_off(60, None, NoteSource::Sequencer, None, &mut out);
        assert_eq!(out_notes(&out).len(), 4);
        assert!(out.iter().all(|n| !n.on));
    }

    #[test]
    fn chord_tones_get_distinct_ids_and_sound_as_separate_voices() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 12, 0],
            }],
            &mut out,
        );
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(7), &mut out);
        let ids: Vec<Option<u64>> = out.iter().map(|n| n.note_id).collect();
        assert_eq!(ids.len(), 4);
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 4, "every chord tone has its own voice id");
        // Through the synth, distinct IDs must not retrigger one voice.
        let mut synth = crate::synth::Synth::new(48_000);
        for note in out.iter() {
            synth.note_on(note.pitch, note.velocity, note.source, note.note_id);
        }
        assert_eq!(synth.active_voice_count(), 4);
        let mut out = FxOut::new();
        chain.note_off(60, None, NoteSource::Sequencer, Some(7), &mut out);
        for note in out.iter() {
            synth.note_off(note.pitch, note.source, note.note_id);
        }
        let (mut l, mut r) = ([0.0_f32; 64], [0.0_f32; 64]);
        synth.render_add(&mut l, &mut r, 64);
        // Voices that never rendered sit at envelope 0, so a released voice
        // deactivates on the first rendered sample.
        assert_eq!(synth.active_voice_count(), 0);
    }

    #[test]
    fn duplicate_note_on_dedupes_held_entry() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(7), &mut out);
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(7), &mut out);
        let mut out = FxOut::new();
        chain.release_all(&mut out);
        let offs: Vec<_> = out.iter().filter(|n| !n.on && n.pitch == 60).collect();
        assert_eq!(offs.len(), 1, "one held entry for a re-chased note");
    }

    #[test]
    fn overlapping_same_pitch_releases_matching_id() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(1), &mut out);
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(2), &mut out);
        let mut out = FxOut::new();
        chain.note_off(60, None, NoteSource::Sequencer, Some(2), &mut out);
        assert_eq!(out.iter().next().unwrap().note_id, Some(2));
        let mut out = FxOut::new();
        chain.release_all(&mut out);
        assert_eq!(
            out.iter().filter(|n| !n.on).last().unwrap().note_id,
            Some(1),
            "the other overlapping note remains held"
        );
    }

    #[test]
    fn arp_catchup_releases_every_step() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        let mut all: Vec<(u8, bool)> = Vec::new();
        let collect = |out: &FxOut, all: &mut Vec<(u8, bool)>| {
            all.extend(out.iter().map(|n| (n.pitch, n.on)));
        };
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(1), &mut out);
        collect(&out, &mut all);
        chain.note_on(64, 100, None, 0, NoteSource::Sequencer, Some(2), &mut out);
        collect(&out, &mut all);
        // 25_000 frames spans two eighth steps (12_000 samples each).
        let mut out = FxOut::new();
        chain.tick(25_000, 48_000, 120.0, sig, 960, &mut out);
        collect(&out, &mut all);
        let mut out = FxOut::new();
        chain.release_all(&mut out);
        collect(&out, &mut all);
        // Every sounded pitch must be released again. (release_all also
        // emits harmless held-root offs for pitches whose arp voice already
        // gated off; those extra offs have no matching on and are ignored.)
        let mut sounding: Vec<u8> = Vec::new();
        for (pitch, on) in &all {
            if *on {
                sounding.push(*pitch);
            } else if let Some(pos) = sounding.iter().position(|p| p == pitch) {
                sounding.remove(pos);
            }
        }
        assert!(sounding.is_empty(), "stuck arp pitches: {sounding:?}");
        assert!(
            all.iter().filter(|(_, on)| *on).count() >= 3,
            "catch-up emitted multiple steps"
        );
    }

    #[test]
    fn arpeggiator_cycles_up_and_gates_off() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.5,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, None, &mut out);
        chain.note_on(64, 100, None, 0, NoteSource::Sequencer, None, &mut out);
        chain.note_on(67, 100, None, 0, NoteSource::Sequencer, None, &mut out);
        // First note fires immediately (lowest held pitch in Up mode).
        assert!(
            out.iter().any(|n| n.on && n.pitch == 60),
            "{:?}",
            out_notes(&out)
        );
        let step = GridDivision::Eighth.ticks(sig);
        // One eighth at 120 BPM / 48 kHz = 12000 samples.
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, step, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "second step should play 64: {:?}",
            out_notes(&out)
        );
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 2 * step, &mut out);
        assert!(out.iter().any(|n| n.on && n.pitch == 67));
        // Releasing all held notes silences the pattern.
        let mut out = FxOut::new();
        chain.note_off(60, None, NoteSource::Sequencer, None, &mut out);
        chain.note_off(64, None, NoteSource::Sequencer, None, &mut out);
        chain.note_off(67, None, NoteSource::Sequencer, None, &mut out);
        assert!(out.iter().all(|n| !n.on));
    }

    #[test]
    fn arpeggiator_steps_while_stopped_and_resyncs_on_backward_jump() {
        // Regression test (audit #15 / test #2): phase-driven stepping
        // continues with the transport stopped (now_tick frozen at 0)
        // and resyncs cleanly across a backward seek instead of stalling.
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        chain.note_on(60, 100, None, 10_000, NoteSource::Sequencer, None, &mut out);
        chain.note_on(64, 100, None, 10_000, NoteSource::Sequencer, None, &mut out);
        assert!(out.iter().any(|n| n.on && n.pitch == 60));
        // Stopped transport (now_tick pinned at 0): the first call resyncs
        // the boundary (backward from the note_on tick) without stepping…
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 0, &mut out);
        assert!(
            !out.iter().any(|n| n.on),
            "resync call must not burst: {:?}",
            out_notes(&out)
        );
        // …and the next step interval fires normally while still stopped.
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 0, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "stopped stepping should play 64: {:?}",
            out_notes(&out)
        );
        // Forward jump, then a backward seek (loop wrap): resync, then
        // stepping continues from the resynced boundary.
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 480, &mut out);
        assert!(out.iter().any(|n| n.on && n.pitch == 60));
        let mut out = FxOut::new();
        chain.tick(100, 48_000, 120.0, sig, 0, &mut out);
        assert!(!out.iter().any(|n| n.on), "backward resync must not burst");
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 0, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "stepping continues after backward jump: {:?}",
            out_notes(&out)
        );
    }

    #[test]
    fn release_source_only_releases_matching_source() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        chain.note_on(60, 100, None, 0, NoteSource::Live, Some(7), &mut out);
        chain.note_on(64, 100, None, 0, NoteSource::Sequencer, Some(9), &mut out);

        let mut out = FxOut::new();
        chain.release_source(NoteSource::Live, &mut out);
        assert!(
            out.iter()
                .any(|n| !n.on && n.pitch == 60 && n.source == NoteSource::Live),
            "live pitch released: {:?}",
            out.notes[..out.len].iter().collect::<Vec<_>>()
        );
        assert!(
            out.iter().all(|n| n.source == NoteSource::Live),
            "sequencer notes untouched by a live release"
        );
        assert!(
            chain.held.iter().any(|h| h.is_some_and(|h| h.pitch == 64)),
            "sequencer pitch still held"
        );
    }

    #[test]
    fn live_arp_keeps_sibling_keys_held_when_one_is_lifted() {
        // Audit #4: lifting one live key must not remove the other chord
        // tones from the arpeggiator's held set.
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        chain.note_on(60, 100, None, 0, NoteSource::Live, None, &mut out);
        chain.note_on(64, 100, None, 0, NoteSource::Live, None, &mut out);
        chain.note_on(67, 100, None, 0, NoteSource::Live, None, &mut out);
        let mut out = FxOut::new();
        chain.note_off(60, None, NoteSource::Live, None, &mut out);
        assert!(
            chain.held.iter().flatten().all(|h| h.root_pitch != 60),
            "only the lifted key's held entries are removed"
        );
        assert!(
            chain.held.iter().flatten().any(|h| h.pitch == 64)
                && chain.held.iter().flatten().any(|h| h.pitch == 67),
            "E4/G4 stay held"
        );
        // The pattern keeps stepping through the surviving keys.
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 480, &mut out);
        assert!(
            out.iter().any(|n| n.on),
            "arp continues: {:?}",
            out_notes(&out)
        );
    }

    #[test]
    fn stacked_chords_release_every_compounded_tone() {
        // Audit #4: C + [4] then + [7] expands to C/E/G/Bb; release must
        // emit exactly the voices that note-on started.
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[
                NoteFxConfig::Chord {
                    enabled: true,
                    intervals: [4, 0, 0, 0],
                },
                NoteFxConfig::Chord {
                    enabled: true,
                    intervals: [7, 0, 0, 0],
                },
            ],
            &mut out,
        );
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(11), &mut out);
        let mut ons: Vec<(u8, Option<u64>)> = out.iter().map(|n| (n.pitch, n.note_id)).collect();
        assert_eq!(ons.len(), 4, "root plus both chord layers");
        let mut out = FxOut::new();
        chain.note_off(60, None, NoteSource::Sequencer, Some(11), &mut out);
        let mut offs: Vec<(u8, Option<u64>)> = out.iter().map(|n| (n.pitch, n.note_id)).collect();
        ons.sort_unstable();
        offs.sort_unstable();
        assert_eq!(offs, ons, "every compounded tone released exactly once");
        assert!(chain.held.iter().all(Option::is_none));
    }

    #[test]
    fn sequencer_chase_keeps_upper_octave_arp_voice() {
        // Audit #4: the chase filter must see the input pitch, not the
        // octave-shifted arp output.
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 2,
                gate: 0.9,
            }],
            &mut out,
        );
        let sig = TimeSignature::FOUR_FOUR;
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(5), &mut out);
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 480, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 72),
            "second step is the upper octave: {:?}",
            out_notes(&out)
        );
        let mut out = FxOut::new();
        chain.release_sequencer_except(
            1,
            &mut |_: u64, note_id: u64, pitch: u8| note_id == 5 && pitch == 60,
            &mut out,
        );
        assert_eq!(
            out.len, 0,
            "the sounding 72 came from input pitch 60 and must survive"
        );
    }

    #[test]
    fn scale_enforcer_and_chance_gate_notes() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::ScaleEnforcer {
                enabled: true,
                root: 0,
                kind: 0,
            }],
            &mut out,
        );
        chain.note_on(61, 100, None, 0, NoteSource::Sequencer, None, &mut out);
        assert_eq!(
            out_notes(&out),
            vec![(62, 100, true)],
            "C# snaps to D in C major"
        );
    }
    #[test]
    fn chord_tones_inherit_input_velocity() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 12, 0],
            }],
            &mut out,
        );
        chain.note_on(60, 42, None, 0, NoteSource::Sequencer, None, &mut out);
        assert_eq!(
            out_notes(&out),
            vec![
                (60, 42, true),
                (64, 42, true),
                (67, 42, true),
                (72, 42, true)
            ]
        );
    }

    #[test]
    fn arp_first_step_uses_cold_start_rate_and_bpm() {
        // 44.1 kHz / 60 BPM: an eighth note is 22_050 samples. Before the
        // first tick(), the chain must already step at that rate (not the
        // 48 kHz / 120 BPM defaults, whose eighth is 12_000 samples).
        let mut chain = TrackNoteFxChain::new(44_100);
        chain.set_tempo(44_100, 60.0);
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Arpeggiator {
                enabled: true,
                rate: GridDivision::Eighth,
                mode: ArpMode::Up,
                octaves: 1,
                gate: 0.9,
            }],
            &mut out,
        );
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(1), &mut out);
        chain.note_on(64, 100, None, 0, NoteSource::Sequencer, Some(2), &mut out);
        let sig = TimeSignature::FOUR_FOUR;
        let mut out = FxOut::new();
        chain.tick(22_049, 44_100, 60.0, sig, 480, &mut out);
        assert!(
            !out.iter().any(|n| n.on && n.pitch == 64),
            "second step must not fire before 22_050 samples: {:?}",
            out_notes(&out)
        );
        let mut out = FxOut::new();
        chain.tick(1, 44_100, 60.0, sig, 480, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "second step fires at 22_050 samples: {:?}",
            out_notes(&out)
        );
    }

    #[test]
    fn identical_note_fx_config_does_not_release_held_arp() {
        let mut chain = TrackNoteFxChain::new(48_000);
        let cfg = NoteFxConfig::Arpeggiator {
            enabled: true,
            rate: GridDivision::Eighth,
            mode: ArpMode::Up,
            octaves: 1,
            gate: 0.9,
        };
        let mut out = FxOut::new();
        chain.set_configs(&[cfg], &mut out);
        chain.note_on(60, 100, None, 0, NoteSource::Sequencer, Some(1), &mut out);
        chain.note_on(64, 100, None, 0, NoteSource::Sequencer, Some(2), &mut out);
        assert!(out.iter().any(|n| n.on));
        // An unrelated sync re-sends the identical config mid-arp.
        let mut out = FxOut::new();
        chain.set_configs(&[cfg], &mut out);
        assert_eq!(out.len, 0, "identical config must not release notes");
        // The arp is still alive: the next step still fires.
        let sig = TimeSignature::FOUR_FOUR;
        let mut out = FxOut::new();
        chain.tick(12_000, 48_000, 120.0, sig, 480, &mut out);
        assert!(
            out.iter().any(|n| n.on && n.pitch == 64),
            "arp continues after identical re-sync: {:?}",
            out_notes(&out)
        );
    }
}
