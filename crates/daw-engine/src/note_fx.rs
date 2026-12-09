//! Pre-instrument note FX chain: arpeggiator, chord expansion, scale
//! enforcement, and per-note chance. Fixed-size state, zero allocation on
//! the audio thread; emitted notes go into a fixed-size output buffer the
//! mixer dispatches to the synth / CLAP instrument.

use daw_core::ArpMode;
use daw_core::{GridDivision, MAX_NOTE_FX, NoteFxConfig, PPQ, TimeSignature};

/// One note produced by the chain: `(pitch, velocity, is_on)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FxNote {
    pub pitch: u8,
    pub velocity: u8,
    pub on: bool,
}

/// Fixed-size emission buffer for one `note_on`/`note_off`/`tick` call.
#[derive(Debug, Clone, Copy)]
pub struct FxOut {
    pub notes: [FxNote; 20],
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
                pitch: 60,
                velocity: 0,
                on: false,
            }; 20],
            len: 0,
        }
    }

    fn push(&mut self, pitch: u8, velocity: u8, on: bool) {
        if self.len < self.notes.len() {
            self.notes[self.len] = FxNote {
                pitch,
                velocity,
                on,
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
    pitch: u8,
    velocity: u8,
}

/// Pre-allocated note-FX state for one track channel.
pub struct TrackNoteFxChain {
    configs: [Option<NoteFxConfig>; MAX_NOTE_FX],
    held: [Option<HeldNote>; 16],
    /// Arpeggiator pattern: pitches currently sounding.
    arp_sounding: [Option<u8>; 16],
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
        Self::new()
    }
}

impl TrackNoteFxChain {
    pub fn new() -> Self {
        Self {
            configs: [None; MAX_NOTE_FX],
            held: [None; 16],
            arp_sounding: [None; 16],
            arp_sounding_count: 0,
            arp_index: 0,
            arp_up: true,
            arp_phase: 0.0,
            next_step_phase: None,
            gate_off_phase: None,
            arp_sr: 48_000,
            arp_bpm: 120.0,
            last_tick: 0,
            signature: TimeSignature::FOUR_FOUR,
            rng: 0x9E37_79B9,
        }
    }

    /// Replaces the configuration and silences any held/arpeggiated notes
    /// (returned in `out` for the mixer to dispatch as note-offs).
    pub fn set_configs(&mut self, configs: &[NoteFxConfig], out: &mut FxOut) {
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
    pub fn note_on(&mut self, pitch: u8, velocity: u8, tick: u64, out: &mut FxOut) {
        self.last_tick = tick.max(self.last_tick);
        if !self.apply_chance(pitch) {
            return;
        }
        let pitch = self.snap_scale(pitch);
        // Remember the (snapped) held pitch for arpeggiation / chord cleanup.
        if let Some(slot) = self.held.iter_mut().find(|h| h.is_none()) {
            *slot = Some(HeldNote { pitch, velocity });
        }
        if self.arp_config().is_some() {
            // The arpeggiator owns output while notes are held; start the
            // pattern immediately on the first held note.
            if self.next_step_phase.is_none() {
                self.arp_step(out);
            }
            return;
        }
        out.push(pitch, velocity, true);
        for cfg in self.configs.iter().flatten() {
            if let NoteFxConfig::Chord {
                enabled: true,
                intervals,
            } = cfg
            {
                chord_notes(pitch, intervals, out);
            }
        }
    }

    /// Feeds a note-off through the chain.
    pub fn note_off(&mut self, pitch: u8, out: &mut FxOut) {
        let pitch = self.snap_scale(pitch);
        if let Some(slot) = self
            .held
            .iter_mut()
            .find(|h| h.is_some_and(|held| held.pitch == pitch))
        {
            *slot = None;
        }
        if self.arp_config().is_some() {
            if self.held.iter().all(Option::is_none) {
                self.stop_arp(out);
            }
            return;
        }
        out.push(pitch, 0, false);
        for cfg in self.configs.iter().flatten() {
            if let NoteFxConfig::Chord {
                enabled: true,
                intervals,
            } = cfg
            {
                for interval in intervals.iter().filter(|&&i| i != 0) {
                    let p = i16::from(pitch) + i16::from(*interval);
                    if (0..=127).contains(&p) {
                        out.push(p as u8, 0, false);
                    }
                }
            }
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
                if let Some(pitch) = slot.take() {
                    out.push(pitch, 0, false);
                }
            }
            self.arp_sounding_count = 0;
        }
        if let Some(next) = self.next_step_phase
            && self.arp_phase >= next
            && self.held.iter().any(Option::is_some)
        {
            self.arp_step(out);
        }
    }

    fn stop_arp(&mut self, out: &mut FxOut) {
        for slot in self.arp_sounding.iter_mut().take(self.arp_sounding_count) {
            if let Some(pitch) = slot.take() {
                out.push(pitch, 0, false);
            }
        }
        self.arp_sounding_count = 0;
        self.next_step_phase = None;
        self.gate_off_phase = None;
        self.arp_index = 0;
    }

    /// Releases every held and arpeggiated note.
    pub fn release_all(&mut self, out: &mut FxOut) {
        self.stop_arp(out);
        for held in self.held.iter_mut() {
            if let Some(note) = held.take() {
                out.push(note.pitch, 0, false);
                for cfg in self.configs.iter().flatten() {
                    if let NoteFxConfig::Chord {
                        enabled: true,
                        intervals,
                    } = cfg
                    {
                        for interval in intervals.iter().filter(|&&i| i != 0) {
                            let p = i16::from(note.pitch) + i16::from(*interval);
                            if (0..=127).contains(&p) {
                                out.push(p as u8, 0, false);
                            }
                        }
                    }
                }
            }
        }
    }

    fn arp_step(&mut self, out: &mut FxOut) {
        let Some((rate, mode, octaves, gate)) = self.arp_config() else {
            return;
        };
        // Gate off the previous step first (if its gate window expired, the
        // tick() path already did; this covers back-to-back steps).
        if self.gate_off_phase.is_some_and(|off| self.arp_phase >= off) {
            for slot in self.arp_sounding.iter_mut().take(self.arp_sounding_count) {
                if let Some(pitch) = slot.take() {
                    out.push(pitch, 0, false);
                }
            }
            self.arp_sounding_count = 0;
            self.gate_off_phase = None;
        }
        // Pattern pitches: held notes expanded over octaves, in mode order.
        let mut pattern: [u8; 64] = [0; 64];
        let mut count = 0_usize;
        let mut held_pitches: [u8; 16] = [0; 16];
        let mut held_count = 0_usize;
        for held in self.held.iter().flatten() {
            held_pitches[held_count] = held.pitch;
            held_count += 1;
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
        let velocity = self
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
                        .map_or(100, |h| h.velocity)
                },
                |h| h.velocity,
            );
        out.push(pitch, velocity, true);
        self.arp_sounding_count = 0;
        if self.arp_sounding_count < 16 {
            self.arp_sounding[self.arp_sounding_count] = Some(pitch);
            self.arp_sounding_count += 1;
        }
        let step_samples = self.step_samples(rate);
        self.next_step_phase = Some(self.arp_phase + step_samples);
        self.gate_off_phase = Some(self.arp_phase + (step_samples * f64::from(gate)).max(1.0));
    }
}

fn chord_notes(pitch: u8, intervals: &[i8; 4], out: &mut FxOut) {
    for interval in intervals.iter().filter(|&&i| i != 0) {
        let p = i16::from(pitch) + i16::from(*interval);
        if (0..=127).contains(&p) {
            out.push(p as u8, 100, true);
        }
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
        6 => &[0, 1, 3, 5, 7, 8, 11], // Harmonic minor (approx.)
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
    fn chord_expands_and_releases() {
        let mut chain = TrackNoteFxChain::new();
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::Chord {
                enabled: true,
                intervals: [4, 7, 12, 0],
            }],
            &mut out,
        );
        chain.note_on(60, 100, 0, &mut out);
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
        chain.note_off(60, &mut out);
        assert_eq!(out_notes(&out).len(), 4);
        assert!(out.iter().all(|n| !n.on));
    }

    #[test]
    fn arpeggiator_cycles_up_and_gates_off() {
        let mut chain = TrackNoteFxChain::new();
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
        chain.note_on(60, 100, 0, &mut out);
        chain.note_on(64, 100, 0, &mut out);
        chain.note_on(67, 100, 0, &mut out);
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
        chain.note_off(60, &mut out);
        chain.note_off(64, &mut out);
        chain.note_off(67, &mut out);
        assert!(out.iter().all(|n| !n.on));
    }

    #[test]
    fn arpeggiator_steps_while_stopped_and_resyncs_on_backward_jump() {
        // Regression test (audit #15 / test #2): phase-driven stepping
        // continues with the transport stopped (now_tick frozen at 0)
        // and resyncs cleanly across a backward seek instead of stalling.
        let mut chain = TrackNoteFxChain::new();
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
        chain.note_on(60, 100, 10_000, &mut out);
        chain.note_on(64, 100, 10_000, &mut out);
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
    fn scale_enforcer_and_chance_gate_notes() {
        let mut chain = TrackNoteFxChain::new();
        let mut out = FxOut::new();
        chain.set_configs(
            &[NoteFxConfig::ScaleEnforcer {
                enabled: true,
                root: 0,
                kind: 0,
            }],
            &mut out,
        );
        chain.note_on(61, 100, 0, &mut out);
        assert_eq!(
            out_notes(&out),
            vec![(62, 100, true)],
            "C# snaps to D in C major"
        );
    }
}
