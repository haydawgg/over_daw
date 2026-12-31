//! OverDAW Sampler: a polyphonic chromatic sampler over a PCM payload.
//!
//! The sample itself travels in the plug-in's extra state section (see
//! [`pack_sample_state`]): hosts load it through the normal state mechanism,
//! the framework hands it to the kernel at activation, and `process` only
//! ever reads the pre-allocated buffer — zero allocation on the audio thread.

use clack_plugin::plugin::features::{INSTRUMENT, SAMPLER, STEREO};

use crate::dsp::{DECLICK_TAIL_SECS, Declick, Svf, db_to_gain};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const ROOT_KEY: usize = 0;
const TUNE: usize = 1;
const START: usize = 2;
const END: usize = 3;
const LOOP: usize = 4;
const ONE_SHOT: usize = 5;
const ATTACK: usize = 6;
const DECAY: usize = 7;
const SUSTAIN: usize = 8;
const RELEASE: usize = 9;
const CUTOFF: usize = 10;
const RESONANCE: usize = 11;
const LEVEL: usize = 12;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Root Key", 0.0, 127.0, 60.0, Unit::Plain).stepped(),
    ParamSpec::new(1, "Tune", -100.0, 100.0, 0.0, Unit::Cents),
    ParamSpec::new(2, "Start", 0.0, 1.0, 0.0, Unit::Percent),
    ParamSpec::new(3, "End", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(4, "Loop", 0.0, 1.0, 0.0, Unit::Percent).stepped(),
    ParamSpec::new(5, "One-Shot", 0.0, 1.0, 0.0, Unit::Percent).stepped(),
    ParamSpec::new(6, "Attack", 0.0, 1.0, 0.005, Unit::Seconds),
    ParamSpec::new(7, "Decay", 0.01, 2.0, 0.2, Unit::Seconds),
    ParamSpec::new(8, "Sustain", 0.0, 1.0, 0.8, Unit::Percent),
    ParamSpec::new(9, "Release", 0.01, 2.0, 0.25, Unit::Seconds),
    ParamSpec::new(10, "Filter Cutoff", 40.0, 20000.0, 18000.0, Unit::Hertz),
    ParamSpec::new(11, "Filter Res", 0.0, 0.9, 0.2, Unit::Plain),
    ParamSpec::new(12, "Level", -24.0, 6.0, 0.0, Unit::Decibels),
];

/// Magic prefix of a packed sample payload (inside the extra state section).
pub const SAMPLE_MAGIC: &[u8; 4] = b"ODS1";
/// Magic prefix of the optional slice table trailing the sample payload:
/// `ODSL` + base key (u8) + count (u8) + `(start_frame, end_frame)` u32 pairs.
pub const SLICE_MAGIC: &[u8; 4] = b"ODSL";
/// Upper bound on sample frames accepted from a state blob (~85 s at 48 kHz stereo).
/// The host enforces the same cap before packing so oversized files are
/// rejected with a clear error instead of silently falling back.
pub const MAX_SAMPLE_FRAMES: usize = 4_000_000;
const MAX_VOICES: usize = 12;

/// Packs decoded stereo PCM into the sampler's extra-state payload format:
/// magic, sample rate (u32 LE), frame count (u32 LE), interleaved f32 LE.
#[must_use]
pub fn pack_sample_state(sample_rate: u32, left: &[f32], right: &[f32]) -> Vec<u8> {
    let frames = left.len().min(right.len());
    let mut out = Vec::with_capacity(12 + frames * 8);
    out.extend_from_slice(SAMPLE_MAGIC);
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(frames as u32).to_le_bytes());
    for index in 0..frames {
        out.extend_from_slice(&left[index].to_le_bytes());
        out.extend_from_slice(&right[index].to_le_bytes());
    }
    out
}

/// Packs a sample into a complete framework state blob (`ODP1` params plus
/// an `ODX1` extra section holding [`pack_sample_state`]). Parameter values
/// are preserved from `existing_state` when it is a valid `ODP1` blob
/// (unknown/garbage input falls back to spec defaults), so loading a sample
/// never resets the sampler's other settings. This is the form hosts must
/// store as the plug-in's `state_blob` — a bare `ODS1` payload is rejected
/// by the framework loader.
#[must_use]
pub fn pack_full_state(
    existing_state: &[u8],
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
) -> Vec<u8> {
    let mut existing: Vec<(u32, f64)> = Vec::new();
    if existing_state.len() >= 8 && &existing_state[..4] == b"ODP1" {
        let count = u32::from_le_bytes(existing_state[4..8].try_into().unwrap_or([0; 4])).min(1024)
            as usize;
        for index in 0..count {
            let offset = 8 + index * 12;
            if offset + 12 > existing_state.len() {
                break;
            }
            let id = u32::from_le_bytes(
                existing_state[offset..offset + 4]
                    .try_into()
                    .unwrap_or([0; 4]),
            );
            let value = f64::from_le_bytes(
                existing_state[offset + 4..offset + 12]
                    .try_into()
                    .unwrap_or([0; 8]),
            );
            existing.push((id, value));
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"ODP1");
    out.extend_from_slice(&(PARAMS.len() as u32).to_le_bytes());
    for spec in PARAMS {
        let value = existing
            .iter()
            .find(|(id, _)| *id == spec.id)
            .map_or(spec.default, |(_, value)| *value);
        let value = if value.is_finite() {
            value.clamp(spec.min, spec.max)
        } else {
            spec.default
        };
        out.extend_from_slice(&spec.id.to_le_bytes());
        out.extend_from_slice(&value.to_le_bytes());
    }
    let sample = pack_sample_state(sample_rate, left, right);
    out.extend_from_slice(b"ODX1");
    out.extend_from_slice(&(sample.len() as u32).to_le_bytes());
    out.extend_from_slice(&sample);
    out
}

/// Like [`pack_full_state`], plus an `ODSL` slice table appended after the
/// sample payload (still inside the extra section): triggering key
/// `base_key + i` plays slice `i` at unity pitch; other keys fall back to
/// chromatic playback. At most 255 slices are stored.
#[must_use]
pub fn pack_sliced_sampler_state(
    existing_state: &[u8],
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
    base_key: u8,
    slices: &[(u32, u32)],
) -> Vec<u8> {
    let mut out = pack_full_state(existing_state, sample_rate, left, right);
    let count = slices.len().min(255);
    let mut table = Vec::with_capacity(6 + count * 8);
    table.extend_from_slice(SLICE_MAGIC);
    table.push(base_key);
    table.push(count as u8);
    for &(start, end) in &slices[..count] {
        table.extend_from_slice(&start.to_le_bytes());
        table.extend_from_slice(&end.to_le_bytes());
    }
    // The ODX1 length prefix must cover sample + table, or the framework
    // loader would truncate the table before the kernel ever sees it.
    let params_len = 8 + u32::from_le_bytes(out[4..8].try_into().unwrap_or([0; 4])) as usize * 12;
    let extra_len_at = params_len + 4;
    if out.get(params_len..params_len + 4) == Some(b"ODX1") && extra_len_at + 4 <= out.len() {
        let extra_len = read_u32_le(&out, extra_len_at);
        let new_len = extra_len + table.len() as u32;
        out[extra_len_at..extra_len_at + 4].copy_from_slice(&new_len.to_le_bytes());
        out.extend_from_slice(&table);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Sustain,
    FollowSustain,
    Release,
}

#[derive(Clone)]
struct Voice {
    active: bool,
    key: u8,
    note_id: Option<u32>,
    pos: f64,
    vel: f32,
    env: f32,
    stage: Stage,
    filter_l: Svf,
    filter_r: Svf,
    /// Slice region `(start_frame, end_frame)` when the triggering key maps
    /// into the loaded slice table; `None` = chromatic Start/End playback.
    slice: Option<(u32, u32)>,
    /// One-Shot latched at `note_on`: toggling the global parameter
    /// mid-note must not change this voice's release/loop behavior.
    one_shot: bool,
    /// What the voice last put out, to round it off if it is cut there.
    last: [f32; 2],
    /// The sample as last read, how far it recently moved per frame, and
    /// whether the loop just jumped back to its start.
    read: [f32; 2],
    movement: f32,
    wrapped: bool,
    /// Bridges a loop's jump, fading out like [`Declick`]. It goes in before
    /// the filter, which would spread the jump over several frames.
    seam: [f32; 2],
}

impl Voice {
    fn new() -> Self {
        Self {
            active: false,
            key: 0,
            note_id: None,
            pos: 0.0,
            vel: 0.0,
            env: 0.0,
            stage: Stage::Idle,
            filter_l: Svf::default(),
            filter_r: Svf::default(),
            slice: None,
            one_shot: false,
            last: [0.0; 2],
            read: [0.0; 2],
            movement: 0.0,
            wrapped: false,
            seam: [0.0; 2],
        }
    }
}

/// Warm synthesized fallback (a decaying electric-bass pluck) so the sampler
/// sounds musical before any file is loaded.
fn fallback_pcm(sample_rate: f32) -> (u32, Box<[f32]>) {
    let frames = (sample_rate as usize).max(1);
    let mut pcm = vec![0.0_f32; frames * 2];
    // C4 (MIDI 60), matching the default Root Key parameter: the
    // fallback plays in tune with the keyboard as inserted.
    let root = 261.63_f32;
    for frame in 0..frames {
        let t = frame as f32 / sample_rate;
        let decay = (-3.0 * t).exp();
        let mut value = 0.0_f32;
        for (harmonic, gain) in [(1.0_f32, 0.6_f32), (2.0, 0.3), (3.0, 0.15), (4.0, 0.06)] {
            value += gain * (2.0 * std::f32::consts::PI * root * harmonic * t).sin();
        }
        let sample = value * decay * 0.7;
        pcm[frame * 2] = sample;
        pcm[frame * 2 + 1] = sample;
    }
    (sample_rate as u32, pcm.into_boxed_slice())
}

pub struct Sampler {
    sample_rate: f32,
    pcm: Box<[f32]>,
    pcm_rate: u32,
    voices: [Voice; MAX_VOICES],
    bend_semitones: f32,
    last_sustain: f32,
    /// Cached One-Shot parameter (kept current by `sync_params`/`render`)
    /// so `note_off` can ignore releases while one-shot is armed.
    one_shot: bool,
    /// Optional slice table from the extra-state trailing `ODSL` section:
    /// key `slice_base_key + i` plays slice `i` at unity pitch.
    slices: Vec<Option<(u32, u32)>>,
    slice_base_key: u8,
    declick: Declick,
}

impl Sampler {
    /// Interleaved PCM frame count currently loaded.
    pub fn frame_count(&self) -> usize {
        self.pcm.len() / 2
    }

    fn hermite(
        pcm: &[f32],
        frame: usize,
        frac: f64,
        channel: usize,
        v_start: usize,
        v_end: usize,
    ) -> f32 {
        // Clamp every tap inside [v_start, v_end) so slice playback never
        // bleeds frames from the neighbouring slice.
        let get = |index: isize| -> f32 {
            if v_end <= v_start {
                return 0.0;
            }
            let clamped = index.clamp(v_start as isize, v_end as isize - 1);
            pcm.get(clamped as usize * 2 + channel)
                .copied()
                .unwrap_or(0.0)
        };
        let i = frame as isize;
        let (y0, y1, y2, y3) = (get(i - 1), get(i), get(i + 1), get(i + 2));
        let x = frac as f32;
        let c0 = y1;
        let c1 = 0.5 * (y2 - y0);
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
        ((c3 * x + c2) * x + c1) * x + c0
    }
}

impl Kernel for Sampler {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.sampler",
        name: "OverDAW Sampler",
        description: "Polyphonic sampler: load any WAV/FLAC/MP3/OGG and play it chromatically",
        features: &[INSTRUMENT, SAMPLER, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let (pcm_rate, pcm) = fallback_pcm(sample_rate);
        Self {
            sample_rate,
            pcm,
            pcm_rate,
            voices: std::array::from_fn(|_| Voice::new()),
            bend_semitones: 0.0,
            last_sustain: PARAMS[SUSTAIN].default as f32,
            one_shot: false,
            slices: Vec::new(),
            slice_base_key: 0,
            declick: Declick::default(),
        }
    }

    fn reset(&mut self) {
        for voice in &mut self.voices {
            voice.active = false;
            voice.stage = Stage::Idle;
            voice.env = 0.0;
            voice.slice = None;
            voice.last = [0.0; 2];
            voice.filter_l.reset();
            voice.filter_r.reset();
        }
        self.declick = Declick::default();
        self.bend_semitones = 0.0;
    }

    fn load_extra(&mut self, data: &[u8]) {
        if data.len() < 12 || &data[..4] != SAMPLE_MAGIC {
            return;
        }
        let rate = read_u32_le(data, 4).max(1);
        let frames = read_u32_le(data, 8) as usize;
        if frames == 0 || frames > MAX_SAMPLE_FRAMES {
            return;
        }
        let needed = 12 + frames * 8;
        if data.len() < needed {
            return;
        }
        let mut pcm = vec![0.0_f32; frames * 2];
        for (chunk, out) in data[12..needed]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pcm.iter_mut())
        {
            // Crafted/corrupt blobs must not poison voice filters forever.
            let value = f32::from_le_bytes(*chunk);
            *out = if value.is_finite() { value } else { 0.0 };
        }
        self.pcm = pcm.into_boxed_slice();
        self.pcm_rate = rate;
        // Optional trailing slice table after the ODS1 payload:
        // "ODSL" + base_key u8 + count u8 + (start_frame, end_frame) pairs.
        self.slices.clear();
        let tail = &data[needed..];
        if tail.len() >= 6 && &tail[..4] == b"ODSL" {
            self.slice_base_key = tail[4];
            let count = usize::from(tail[5]);
            for index in 0..count {
                let offset = 6 + index * 8;
                if offset + 8 > tail.len() {
                    break;
                }
                let start = read_u32_le(tail, offset);
                let end = read_u32_le(tail, offset + 4);
                // Clamp to the loaded audio. Invalid/empty entries keep
                // their index as `None` so later slices stay on their
                // own keys instead of shifting down in pitch.
                let clamped_end = end.min(frames as u32);
                if (start as usize) < frames && clamped_end > start {
                    self.slices.push(Some((start, clamped_end)));
                } else {
                    self.slices.push(None);
                }
            }
        }
        self.reset();
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        self.note_on_with_id(key, velocity, None);
    }

    fn note_on_with_id(&mut self, key: u8, velocity: f32, note_id: Option<u32>) {
        let key = key.min(127);
        // Retrigger the same note identity; a different ID on the same key
        // takes another voice instead of cutting the first note short.
        let target = self
            .voices
            .iter()
            .position(|voice| voice.active && voice.key == key && voice.note_id == note_id)
            .or_else(|| self.voices.iter().position(|voice| !voice.active))
            .or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| a.env.total_cmp(&b.env))
                    .map(|(index, _)| index)
            });
        let slice = key
            .checked_sub(self.slice_base_key)
            .and_then(|idx| self.slices.get(usize::from(idx)).copied())
            .flatten();
        if let Some(index) = target {
            let voice = &mut self.voices[index];
            if voice.active {
                self.declick.cut(voice.last, self.sample_rate);
            }
            voice.last = [0.0; 2];
            voice.read = [0.0; 2];
            voice.movement = 0.0;
            voice.wrapped = false;
            voice.seam = [0.0; 2];
            voice.active = true;
            voice.key = key;
            voice.note_id = note_id;
            voice.slice = slice;
            // -1.0 = "not yet positioned": render() snaps to the Start frame
            // (Start is a render-time param the kernel does not see here).
            voice.pos = -1.0;
            voice.vel = velocity.clamp(0.0, 1.0);
            voice.env = 0.0;
            voice.stage = Stage::Attack;
            voice.one_shot = self.one_shot;
            voice.filter_l.reset();
            voice.filter_r.reset();
        }
    }

    fn sync_params(&mut self, params: &[f32]) {
        self.one_shot = params.get(ONE_SHOT).is_some_and(|value| *value >= 0.5);
    }

    fn choke(&mut self) {
        // Panic/choke always stops every voice, latched one-shot included.
        self.reset();
    }

    fn note_off(&mut self, key: u8) {
        self.note_off_with_id(key, None);
    }

    fn note_off_with_id(&mut self, key: u8, note_id: Option<u32>) {
        // Voices latched one-shot at note-on ignore note-off entirely, so
        // releasing a short trigger during Attack still finishes the full
        // envelope. Toggling One-Shot mid-note does not affect them.
        for voice in &mut self.voices {
            if voice.active
                && !voice.one_shot
                && voice.key == key
                && note_id.is_none_or(|id| voice.note_id == Some(id))
                && voice.stage != Stage::Release
            {
                voice.stage = Stage::Release;
            }
        }
    }

    fn pitch_bend(&mut self, semitones: f32) {
        self.bend_semitones = semitones.clamp(-12.0, 12.0);
    }

    fn tail_frames(&self, params: &[f32]) -> u32 {
        // Held voices ring out over the linear Release ramp; one-shot
        // voices additionally keep playing to the end of the sample
        // region. Report the longer of the two so auto-tail
        // freeze/export never clips either.
        let release_secs = params.get(RELEASE).copied().unwrap_or(0.25).max(0.001);
        let mut tail = f64::from(release_secs * self.sample_rate);
        if params.get(ONE_SHOT).copied().unwrap_or(0.0) >= 0.5 {
            let frames = self.frame_count();
            let start = (params.get(START).copied().unwrap_or(0.0).clamp(0.0, 1.0) * frames as f32)
                as usize;
            let end =
                (params.get(END).copied().unwrap_or(1.0).clamp(0.0, 1.0) * frames as f32) as usize;
            let end = end.max((start + 1).min(frames));
            // render() advances by (source Hz / device Hz) * pitch for each
            // output frame. A source window therefore lasts MORE output
            // frames when upsampling, not fewer. Use the same pitch range as
            // the voice (there is no six-octave floor in the renderer).
            let output_per_source =
                f64::from(self.sample_rate.max(1.0) as u32) / f64::from(self.pcm_rate.max(1));
            let root = params
                .get(ROOT_KEY)
                .copied()
                .unwrap_or(60.0)
                .round()
                .clamp(0.0, 127.0);
            let tune = params.get(TUNE).copied().unwrap_or(0.0) / 100.0;
            let slowest = (f64::from(-root + tune - 12.0) / 12.0).exp2();
            tail = tail.max(end.saturating_sub(start) as f64 * output_per_source / slowest);
            // A slice ignores key, tune, bend and the global Start/End window.
            for &(start, end) in self.slices.iter().flatten() {
                tail = tail.max(f64::from(end.saturating_sub(start)) * output_per_source);
            }
            // The end of the sample is rounded off, not cut.
            tail += f64::from((DECLICK_TAIL_SECS * self.sample_rate) as u32);
        }
        tail.ceil() as u32
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let frames_total = self.frame_count();
        if frames_total == 0 {
            return;
        }
        let root = params[ROOT_KEY].round().clamp(0.0, 127.0);
        let tune_semitones = params[TUNE] / 100.0;
        let start_frame = (params[START].clamp(0.0, 1.0) * frames_total as f32) as usize;
        let mut end_frame = (params[END].clamp(0.0, 1.0) * frames_total as f32) as usize;
        if end_frame <= start_frame {
            end_frame = (start_frame + 1).min(frames_total);
        }
        let looping = params[LOOP] >= 0.5;
        let one_shot = params[ONE_SHOT] >= 0.5;
        self.one_shot = one_shot;
        let attack = params[ATTACK].max(0.0);
        let decay = params[DECAY].max(0.001);
        let sustain_level = params[SUSTAIN].clamp(0.0, 1.0);
        let sustain_changed = self.last_sustain.to_bits() != sustain_level.to_bits();
        self.last_sustain = sustain_level;
        let release = params[RELEASE].max(0.001);
        let cutoff = params[CUTOFF];
        let resonance = params[RESONANCE];
        let level = db_to_gain(params[LEVEL]);
        let dt = 1.0 / self.sample_rate.max(1.0);
        let sustain_slew = (dt / 0.003).min(1.0);
        let declick_decay = Declick::decay(self.sample_rate);
        let rate_ratio =
            f64::from(self.pcm_rate.max(1)) / f64::from(self.sample_rate.max(1.0) as u32);

        for voice in &mut self.voices {
            if !voice.active {
                continue;
            }
            // Static held notes keep their settled level. A changed target
            // slews without restarting attack/decay or touching released voices.
            if sustain_changed && voice.stage == Stage::Sustain {
                voice.stage = Stage::FollowSustain;
            }
            voice
                .filter_l
                .set(cutoff, 0.707 + resonance, self.sample_rate);
            voice
                .filter_r
                .set(cutoff, 0.707 + resonance, self.sample_rate);
        }

        for frame in 0..left.len().min(right.len()) {
            let [mut mix_l, mut mix_r] = self.declick.next(declick_decay);
            for voice in &mut self.voices {
                if !voice.active {
                    continue;
                }
                // Envelope.
                match voice.stage {
                    Stage::Attack => {
                        voice.env += dt / attack.max(0.0001);
                        if voice.env >= 1.0 {
                            voice.env = 1.0;
                            voice.stage = Stage::Decay;
                        }
                    }
                    Stage::Decay => {
                        voice.env += (sustain_level - voice.env) * (dt / decay).min(1.0);
                        if (voice.env - sustain_level).abs() < 0.001 {
                            voice.stage = Stage::Sustain;
                        }
                    }
                    Stage::Sustain => {}
                    Stage::FollowSustain => {
                        voice.env += (sustain_level - voice.env) * sustain_slew;
                        if (voice.env - sustain_level).abs() < 0.00001 {
                            voice.env = sustain_level;
                            voice.stage = Stage::Sustain;
                        }
                    }
                    Stage::Release => {
                        // Per-voice latch: a voice released while one-shot
                        // was off stays released even if the parameter was
                        // toggled on mid-release (never revived to Sustain).
                        if voice.one_shot {
                            voice.stage = Stage::Sustain;
                        } else {
                            voice.env -= dt / release;
                            if voice.env <= 0.0 {
                                voice.env = 0.0;
                                voice.active = false;
                                voice.stage = Stage::Idle;
                                continue;
                            }
                        }
                    }
                    Stage::Idle => {}
                }
                let semitones =
                    (f32::from(voice.key) - root) + tune_semitones + self.bend_semitones;
                // Sliced notes play their region at unity pitch; chromatic
                // notes use the global Start/End window and pitch ratio.
                let (v_start, v_end, ratio) = match voice.slice {
                    Some((s, e)) => (s as usize, e as usize, rate_ratio),
                    None => (
                        start_frame,
                        end_frame,
                        2.0_f64.powf(f64::from(semitones) / 12.0) * rate_ratio,
                    ),
                };
                let starting = voice.pos < 0.0;
                if starting {
                    voice.pos = v_start as f64;
                }
                let frame_index = voice.pos.floor() as usize;
                let frac = voice.pos - frame_index as f64;
                let read = [0, 1].map(|channel| {
                    Self::hermite(&self.pcm, frame_index, frac, channel, v_start, v_end)
                });
                if starting {
                    // The first frame has nothing before it to have moved
                    // from. A sample that starts loud would otherwise hide
                    // the jumps of a short loop.
                    voice.read = read;
                }
                let step = (read[0] - voice.read[0])
                    .abs()
                    .max((read[1] - voice.read[1]).abs());
                // A loop whose ends meet carries on like the rest of the
                // sound. Only a jump that stands out from it is a click.
                if std::mem::take(&mut voice.wrapped) && step > 2.0 * voice.movement {
                    voice.seam[0] += voice.read[0] - read[0];
                    voice.seam[1] += voice.read[1] - read[1];
                } else {
                    voice.movement = step.max(voice.movement * 0.999);
                }
                voice.read = read;
                let env = (voice.env * voice.vel * level).max(0.0);
                voice.last = [
                    voice.filter_l.process(read[0] + voice.seam[0]).low * env,
                    voice.filter_r.process(read[1] + voice.seam[1]).low * env,
                ];
                voice.seam = voice.seam.map(|seam| {
                    let faded = seam * declick_decay;
                    if faded.abs() < 1e-6 { 0.0 } else { faded }
                });
                mix_l += voice.last[0];
                mix_r += voice.last[1];
                voice.pos += ratio;
                if voice.pos >= v_end as f64 {
                    if looping && !voice.one_shot && v_end > v_start {
                        let span = (v_end - v_start) as f64;
                        voice.pos = v_start as f64 + (voice.pos - v_start as f64) % span;
                        voice.wrapped = true;
                    } else {
                        self.declick.cut(voice.last, self.sample_rate);
                        voice.active = false;
                        voice.stage = Stage::Idle;
                    }
                }
            }
            left[frame] += mix_l;
            right[frame] += mix_r;
        }
    }
}

/// Little-endian `u32` at `at`, or 0 past the end. Callers check lengths
/// first, so the fallback only guards against a malformed state blob.
fn read_u32_le(bytes: &[u8], at: usize) -> u32 {
    bytes
        .get(at..at.saturating_add(4))
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map_or(0, u32::from_le_bytes)
}

#[cfg(test)]
mod tests {
    use assert_no_alloc::assert_no_alloc;

    use super::*;

    fn sine_pcm(frames: usize) -> (Vec<f32>, Vec<f32>) {
        let left: Vec<f32> = (0..frames)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin() * 0.5)
            .collect();
        let right = left.clone();
        (left, right)
    }

    #[test]
    fn held_sampler_voices_follow_sustain_changes_without_retriggering() {
        let mut params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        params[LOOP] = 1.;
        params[ATTACK] = 0.005;
        params[DECAY] = 0.01;
        params[SUSTAIN] = 0.8;
        let mut sampler = Sampler::new(48_000., 256);
        let (l, r) = sine_pcm(24_000);
        sampler.load_extra(&pack_sample_state(48_000, &l, &r));
        let mut left = [0.; 256];
        let mut right = [0.; 256];
        let mut render = |sampler: &mut Sampler, params: &[f32], blocks: usize| {
            assert_no_alloc(|| {
                for _ in 0..blocks {
                    left.fill(0.);
                    right.fill(0.);
                    sampler.render(params, &mut left, &mut right);
                }
            });
        };
        {
            sampler.note_on_with_id(60, 0.8, Some(11));
            sampler.note_on_with_id(67, 0.7, Some(18));
            render(&mut sampler, &params, 40);
            let active = |sampler: &Sampler, lo: f32, hi: f32| {
                assert_eq!(sampler.voices.iter().filter(|v| v.active).count(), 2);
                for v in sampler.voices.iter().filter(|v| v.active) {
                    assert!(matches!(v.note_id, Some(11 | 18)));
                    assert_eq!(v.stage, Stage::Sustain);
                    assert!((lo..=hi).contains(&v.env), "held envelope {}", v.env);
                }
            };
            active(&sampler, 0.799, 0.8011);
            params[SUSTAIN] = 0.08;
            render(&mut sampler, &params, 40);
            active(&sampler, 0.079, 0.0811);
            params[SUSTAIN] = 0.92;
            render(&mut sampler, &params, 40);
            active(&sampler, 0.9189, 0.921);
            sampler.note_off_with_id(60, Some(11));
            params[SUSTAIN] = 0.45;
            render(&mut sampler, &params, 1);
            assert!(
                sampler
                    .voices
                    .iter()
                    .any(|v| v.note_id == Some(11) && v.stage == Stage::Release)
            );
        }
    }

    #[test]
    fn sampler_plays_chords_bends_loops_and_one_shots_without_allocating() {
        let mut params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        let (left_data, right_data) = sine_pcm(48_000);
        let packed = pack_sample_state(48_000, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        let (mut left, mut right) = (vec![0.0_f32; 512], vec![0.0_f32; 512]);
        let mut chord_peak = 0.0_f32;
        assert_no_alloc(|| {
            for key in [60_u8, 64, 67] {
                sampler.note_on(key, 0.9);
            }
            sampler.pitch_bend(1.0);
            params[END] = 0.25; // first quarter of the sample
            for _ in 0..24 {
                left.fill(0.0);
                right.fill(0.0);
                sampler.render(&params, &mut left, &mut right);
                chord_peak = chord_peak.max(
                    left.iter()
                        .chain(&right)
                        .fold(0.0_f32, |peak, s| peak.max(s.abs())),
                );
            }
        });
        let peak = chord_peak;
        assert!(peak > 0.05 && peak < 2.0, "chord peak {peak}");

        // Looping holds the region; notes release normally.
        params[LOOP] = 1.0;
        sampler.note_off(60);
        assert_no_alloc(|| {
            for _ in 0..8 {
                left.fill(0.0);
                right.fill(0.0);
                sampler.render(&params, &mut left, &mut right);
            }
        });
        // One-shot ignores note-off and plays to the region end, then stops.
        params[ONE_SHOT] = 1.0;
        params[LOOP] = 0.0;
        sampler.note_on(72, 0.9);
        sampler.note_off(72);
        for _ in 0..40 {
            left.fill(0.0);
            right.fill(0.0);
            sampler.render(&params, &mut left, &mut right);
        }
        let tail = left.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(tail < 1e-3, "one-shot voice never finished: {tail}");
    }

    fn assert_one_shot_tail(sampler: &mut Sampler, params: &[f32], key: u8, expected: usize) {
        // Compare the advertised duration to a real, released one-shot at its
        // slowest supported speed. A coherent DC sample makes its end visible.
        sampler.sync_params(params);
        sampler.note_on(key, 1.);
        sampler.note_off(key);
        let faded = expected + (DECLICK_TAIL_SECS * sampler.sample_rate) as usize;
        let mut left = vec![0.; faded + 8];
        let mut right = left.clone();
        sampler.render(params, &mut left, &mut right);
        assert!(left[expected - 2].abs() > 0.01, "actual voice ended early");
        assert!(left[faded + 2..].iter().all(|&v| v == 0.));
        assert_eq!(sampler.tail_frames(params) as usize, faded);
    }

    #[test]
    fn one_shot_tail_uses_device_frames_at_the_actual_playback_speed() {
        let mut params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        params[ONE_SHOT] = 1.;
        params[RELEASE] = 0.001;
        params[ROOT_KEY] = 0.;
        params[START] = 0.25;
        params[END] = 0.75;
        for (source, device) in [(8_000u32, 48_000u32), (48_000, 8_000), (48_000, 48_000)] {
            let samples = vec![0.35; source as usize / 10];
            let mut sampler = Sampler::new(device as f32, 512);
            sampler.load_extra(&pack_sample_state(source, &samples, &samples));
            sampler.pitch_bend(-12.);
            // Half of a 100 ms sample, played one octave down, lasts 100 ms.
            assert_one_shot_tail(&mut sampler, &params, 0, device as usize / 10);

            // A slice ignores pitch/bend and the global window. Make it
            // longer than that narrowed window's own conservative tail.
            params[END] = 0.25;
            sampler.slice_base_key = 36;
            sampler.slices = vec![Some((source / 40, source / 10))];
            assert_one_shot_tail(&mut sampler, &params, 36, device as usize * 3 / 40);
            params[END] = 0.75;
        }
    }

    #[test]
    fn one_shot_tail_covers_low_keys_without_a_render_time_pitch_floor() {
        let mut params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        params[ONE_SHOT] = 1.;
        params[RELEASE] = 0.001;
        params[ROOT_KEY] = 84.;
        let mut sampler = Sampler::new(48_000., 512);
        let pcm = vec![0.35; 64];
        sampler.load_extra(&pack_sample_state(48_000, &pcm, &pcm));
        sampler.pitch_bend(-12.);
        assert_one_shot_tail(&mut sampler, &params, 0, 64 * 256);
    }

    #[test]
    fn slice_table_plays_each_region_at_unity_pitch() {
        // Regression test (audit #14 / test #3): ODSL slices play their own
        // regions at unity pitch under assert_no_alloc.
        let frames = 4_000usize;
        let left: Vec<f32> = (0..frames)
            .map(|i| {
                if i < 1_000 {
                    0.6
                } else if i < 2_000 {
                    -0.6
                } else {
                    0.9
                }
            })
            .collect();
        let right = left.clone();
        let packed = pack_sliced_sampler_state(
            &[],
            48_000,
            &left,
            &right,
            36,
            &[(0, 1_000), (1_000, 2_000)],
        );
        let params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        let render_key = |key: u8| -> Vec<f32> {
            let mut sampler = Sampler::new(48_000.0, 512);
            // The framework hands kernels only the ODX1 extra section.
            let param_count = u32::from_le_bytes(packed[4..8].try_into().unwrap()) as usize;
            let extra_at = 8 + param_count * 12;
            assert_eq!(&packed[extra_at..extra_at + 4], b"ODX1");
            let extra_len =
                u32::from_le_bytes(packed[extra_at + 4..extra_at + 8].try_into().unwrap()) as usize;
            let extra = &packed[extra_at + 8..extra_at + 8 + extra_len];
            sampler.load_extra(extra);
            assert_eq!(sampler.slices.len(), 2, "slice table must parse");
            assert_eq!(sampler.slice_base_key, 36);
            let mut out_l = vec![0.0_f32; 4_096];
            let mut out_r = vec![0.0_f32; 4_096];
            assert_no_alloc(|| {
                sampler.note_on(key, 1.0);
                for block in 0..8 {
                    sampler.render(
                        &params,
                        &mut out_l[block * 512..(block + 1) * 512],
                        &mut out_r[block * 512..(block + 1) * 512],
                    );
                }
            });
            out_l
        };
        let slice0 = render_key(36);
        assert!(
            slice0[400..900].iter().all(|s| *s > 0.25),
            "key 36 should play slice 0 (+0.6 region)"
        );
        assert!(
            slice0[2_500..].iter().all(|s| s.abs() < 0.05),
            "key 36 voice should end at its slice end"
        );
        let slice1 = render_key(37);
        assert!(
            slice1[400..900].iter().all(|s| *s < -0.25),
            "key 37 should play slice 1 (-0.6 region)"
        );
        // Outside the slice map: chromatic fallback plays through regions.
        let chromatic = render_key(60);
        assert!(
            chromatic.iter().take(2_500).any(|s| *s < -0.3),
            "key 60 should fall back to chromatic playback through slice 1's region"
        );
    }

    #[test]
    fn sample_state_round_trips_pcm_and_rate() {
        let (left_data, right_data) = sine_pcm(1_000);
        let packed = pack_sample_state(44_100, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        let fallback_frames = sampler.frame_count();
        sampler.load_extra(&packed);
        assert_eq!(sampler.frame_count(), 1_000);
        assert_eq!(sampler.pcm_rate, 44_100);
        assert_ne!(sampler.frame_count(), fallback_frames);
        assert_eq!(sampler.pcm[0], left_data[0]);
        assert_eq!(sampler.pcm[1], right_data[0]);
        // Garbage payloads are ignored.
        sampler.load_extra(b"garbage");
        assert_eq!(sampler.frame_count(), 1_000);
    }

    #[test]
    fn one_shot_released_during_attack_still_reaches_full_peak() {
        let mut params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        params[ONE_SHOT] = 1.0;
        params[ATTACK] = 0.05; // 50 ms attack at 48 kHz = 2400 frames
        let (left_data, right_data) = sine_pcm(4_800);
        let packed = pack_sample_state(48_000, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        sampler.sync_params(&params);
        sampler.note_on(60, 1.0);
        sampler.note_off(60); // released during Attack: must be ignored

        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        let mut peak_env = 0.0_f32;
        for _ in 0..8 {
            left.fill(0.0);
            right.fill(0.0);
            sampler.render(&params, &mut left, &mut right);
            peak_env = peak_env.max(sampler.voices[0].env);
        }
        assert!(
            peak_env >= 0.99,
            "attack completed despite early release, env peak {peak_env}"
        );
    }

    #[test]
    fn toggling_one_shot_mid_note_does_not_block_release_and_choke_stops_one_shot() {
        let mut params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        params[ONE_SHOT] = 0.0;
        let (left_data, right_data) = sine_pcm(4_800);
        let packed = pack_sample_state(48_000, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        sampler.sync_params(&params);
        sampler.note_on(60, 1.0);
        assert!(!sampler.voices[0].one_shot, "latched off at note-on");

        // Toggle One-Shot on mid-note: the latched voice still releases.
        params[ONE_SHOT] = 1.0;
        sampler.sync_params(&params);
        sampler.note_off(60);
        assert_eq!(
            sampler.voices[0].stage,
            Stage::Release,
            "mid-note toggle must not trap the voice in Sustain"
        );

        // A fresh note-on latches the new setting; choke stops it anyway.
        sampler.note_on(60, 1.0);
        assert!(sampler.voices[0].one_shot, "latched on at the new note-on");
        sampler.choke();
        assert!(
            sampler.voices.iter().all(|v| !v.active),
            "choke silences one-shot voices"
        );
    }

    #[test]
    fn load_extra_clamps_slice_ends_to_loaded_frames() {
        let frames = 1_000_u32;
        let (left_data, right_data) = sine_pcm(frames as usize);
        let mut packed = pack_sample_state(48_000, &left_data, &right_data);
        packed.extend_from_slice(b"ODSL");
        packed.push(36); // slice base key
        packed.push(3); // slice count
        for (start, end) in [(0_u32, frames + 999), (frames + 10, frames + 20), (500, 5)] {
            packed.extend_from_slice(&start.to_le_bytes());
            packed.extend_from_slice(&end.to_le_bytes());
        }
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        assert_eq!(
            sampler.slices,
            vec![Some((0, frames)), None, None],
            "end clamps to frames; out-of-range/empty slices keep their index as None"
        );
    }
    #[test]
    fn slice_playback_does_not_bleed_adjacent_spike() {
        // Slice 0 is constant 0.1; frame 1000 (first frame of slice 1) is
        // a full-scale spike. Hermite taps near the slice end must clamp
        // inside the slice instead of ringing the spike into slice 0.
        let frames = 2_000usize;
        let left: Vec<f32> = (0..frames)
            .map(|i| {
                if i == 1_000 {
                    1.0
                } else if i < 1_000 {
                    0.1
                } else {
                    0.0
                }
            })
            .collect();
        let right = left.clone();
        let packed = pack_sliced_sampler_state(
            &[],
            22_050,
            &left,
            &right,
            36,
            &[(0, 1_000), (1_000, 2_000)],
        );
        let params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        let mut sampler = Sampler::new(48_000.0, 512);
        let param_count = u32::from_le_bytes(packed[4..8].try_into().unwrap()) as usize;
        let extra_at = 8 + param_count * 12;
        let extra_len =
            u32::from_le_bytes(packed[extra_at + 4..extra_at + 8].try_into().unwrap()) as usize;
        let extra = &packed[extra_at + 8..extra_at + 8 + extra_len];
        sampler.load_extra(extra);
        let mut out_l = vec![0.0_f32; 3_072];
        let mut out_r = vec![0.0_f32; 3_072];
        sampler.note_on(36, 1.0);
        for block in 0..6 {
            sampler.render(
                &params,
                &mut out_l[block * 512..(block + 1) * 512],
                &mut out_r[block * 512..(block + 1) * 512],
            );
        }
        let peak = out_l
            .iter()
            .chain(&out_r)
            .fold(0.0_f32, |peak, &s| peak.max(s.abs()));
        assert!(
            out_l[400..900].iter().any(|s| *s > 0.05),
            "slice 0 actually played"
        );
        assert!(
            peak < 0.25,
            "adjacent spike bled into slice 0 playback: peak {peak}"
        );
    }

    #[test]
    fn overlapping_same_key_ids_take_separate_voices_and_release_independently() {
        let (left_data, right_data) = sine_pcm(4_800);
        let packed = pack_sample_state(48_000, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        sampler.note_on_with_id(60, 0.9, Some(11));
        sampler.note_on_with_id(60, 0.9, Some(12));
        assert_eq!(
            sampler
                .voices
                .iter()
                .filter(|voice| voice.active && voice.key == 60)
                .count(),
            2
        );
        sampler.note_off_with_id(60, Some(11));
        assert!(
            sampler.voices.iter().any(|voice| {
                voice.note_id == Some(12) && voice.active && voice.stage != Stage::Release
            }),
            "the second ID must keep sounding"
        );
        sampler.note_off_with_id(60, Some(12));
        assert!(
            sampler
                .voices
                .iter()
                .filter(|voice| voice.note_id == Some(12))
                .all(|voice| voice.stage == Stage::Release)
        );
    }

    /// Largest sample-to-sample jump of the left channel.
    fn biggest_step(samples: &[f32]) -> f32 {
        samples
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0., f32::max)
    }

    /// A sampler holding `pcm`, and parameters with a soft attack.
    fn sampler_with(pcm: &[f32]) -> (Sampler, Vec<f32>) {
        let mut params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        params[ATTACK] = 0.02;
        params[SUSTAIN] = 1.;
        let mut sampler = Sampler::new(48_000., 512);
        sampler.load_extra(&pack_sample_state(48_000, pcm, pcm));
        (sampler, params)
    }

    fn render(sampler: &mut Sampler, params: &[f32], frames: usize) -> Vec<f32> {
        let (mut l, mut r) = (vec![0.; frames], vec![0.; frames]);
        sampler.sync_params(params);
        assert_no_alloc(|| sampler.render(params, &mut l, &mut r));
        l
    }

    #[test]
    fn a_sample_that_stops_above_silence_does_not_click() {
        let (mut sampler, mut params) = sampler_with(&vec![0.5; 9_600]);
        params[ONE_SHOT] = 1.;
        sampler.sync_params(&params);
        sampler.note_on(60, 1.);
        let out = render(&mut sampler, &params, 12_000);
        assert!(out[9_000] > 0.3, "the sample itself is untouched");
        assert!(biggest_step(&out) < 0.03, "{}", biggest_step(&out));
        assert!(out[11_000..].iter().all(|&s| s == 0.), "and then silent");
    }

    #[test]
    fn retriggering_or_stealing_a_voice_does_not_click() {
        let (mut sampler, params) = sampler_with(&vec![0.5; 48_000]);
        sampler.note_on(60, 1.);
        let mut out = render(&mut sampler, &params, 4_800);
        sampler.note_on(60, 1.);
        out.extend(render(&mut sampler, &params, 4_800));
        assert!(
            biggest_step(&out) < 0.03,
            "retrigger {}",
            biggest_step(&out)
        );

        let (mut sampler, params) = sampler_with(&vec![0.5; 48_000]);
        let voices = sampler.voices.len() as u32;
        for id in 0..voices {
            sampler.note_on_with_id(60, 1., Some(id));
        }
        let mut out = render(&mut sampler, &params, 4_800);
        sampler.note_on_with_id(60, 1., Some(voices));
        out.extend(render(&mut sampler, &params, 480));
        let steal = biggest_step(&out[4_700..4_900]);
        assert!(steal < 0.03, "steal {steal}");
    }

    #[test]
    fn a_loop_whose_ends_do_not_meet_does_not_click() {
        // 1.25 cycles of 100 Hz: the loop jumps from the crest back to zero.
        let pcm: Vec<f32> = (0..600)
            .map(|i| 0.5 * (std::f32::consts::TAU * 100. * i as f32 / 48_000.).sin())
            .collect();
        let (mut sampler, mut params) = sampler_with(&pcm);
        params[LOOP] = 1.;
        sampler.note_on(60, 1.);
        let out = render(&mut sampler, &params, 9_600);
        assert!(biggest_step(&out) < 0.03, "{}", biggest_step(&out));
        assert!(out[9_000..].iter().any(|s| s.abs() > 0.2), "still looping");
    }

    #[test]
    fn a_short_loop_that_starts_above_silence_does_not_click() {
        // A quarter cycle of 100 Hz: the loop jumps from zero back to the
        // crest. Starting there is not movement the jump can hide behind.
        let pcm: Vec<f32> = (0..120)
            .map(|i| 0.5 * (std::f32::consts::TAU * 100. * i as f32 / 48_000.).cos())
            .collect();
        let (mut sampler, mut params) = sampler_with(&pcm);
        params[LOOP] = 1.;
        sampler.note_on(60, 1.);
        let out = render(&mut sampler, &params, 9_600);
        assert!(biggest_step(&out) < 0.03, "{}", biggest_step(&out));
        assert!(out[9_000..].iter().any(|s| s.abs() > 0.2), "still looping");
    }

    #[test]
    fn a_seamless_loop_is_left_alone() {
        for hz in [100., 5_000.] {
            let wave = |i: usize| 0.5 * (std::f32::consts::TAU * hz * i as f32 / 48_000.).sin();
            let pcm: Vec<f32> = (0..4_800).map(wave).collect();
            let (mut looped, mut params) = sampler_with(&pcm);
            params[LOOP] = 1.;
            let whole: Vec<f32> = (0..14_400).map(wave).collect();
            let (mut straight, plain) = sampler_with(&whole);
            looped.note_on(60, 1.);
            straight.note_on(60, 1.);
            let a = render(&mut looped, &params, 14_000);
            let b = render(&mut straight, &plain, 14_000);
            let worst = a
                .iter()
                .zip(&b)
                .map(|(a, b)| (a - b).abs())
                .fold(0., f32::max);
            assert!(worst < 0.08, "{hz} Hz differs by {worst}");
        }
    }
}
