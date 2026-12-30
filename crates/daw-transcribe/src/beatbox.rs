//! Beatboxing, heard through examples of the person's own sounds.
//!
//! Mouths differ far more than drum kits do, so nothing here assumes what a
//! kick sounds like. The recording starts with a few of each sound, and every
//! later hit gets the name of the sound it is closest to.
use crate::transcribe::{TranscribedNote, TranscriptionConfig};
use crate::{AudioBuffer, Result, msg};

const BANDS: usize = 8;
const SLICES: usize = 3;
const FEATURES: usize = BANDS * SLICES;
/// Upper edges of all bands but the last, in Hz.
const EDGES: [f32; BANDS - 1] = [150.0, 300.0, 600.0, 1_200.0, 2_400.0, 4_800.0, 9_000.0];
/// End of each slice of a hit, in hops.
const SLICE_ENDS: [usize; SLICES] = [6, 16, 32];
const HOP_SECS: f64 = 0.005;
/// Nothing further below a hit's loudest part describes it (dB).
const FLOOR_DB: f32 = -40.0;
/// Silence that ends one group of example sounds.
const PAUSE_SECS: f64 = 1.0;
const FEWEST: usize = 2;
/// Sounds closer than this are one sound: about 3 dB in every part.
const LEAST_APART: f32 = 12.0;

/// Kick, snare and closed hi-hat, in the order they are taught.
const PITCHES: [u8; 3] = [36, 38, 42];
const NAMES: [&str; 3] = ["kick", "snare", "hi-hat"];

/// What one person's three sounds are like, in tenths of a decibel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Voice {
    sounds: [[i16; FEATURES]; 3],
    /// How many examples each was learned from.
    pub heard: [u8; 3],
}

impl Voice {
    #[must_use]
    pub fn to_text(&self) -> String {
        self.sounds
            .iter()
            .flatten()
            .copied()
            .chain(self.heard.map(i16::from))
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[must_use]
    pub fn from_text(text: &str) -> Option<Self> {
        let values = text
            .split_whitespace()
            .map(|value| value.parse::<i16>().ok())
            .collect::<Option<Vec<_>>>()?;
        let (sounds, heard) = values.split_at_checked(3 * FEATURES)?;
        let heard: [i16; 3] = heard.try_into().ok()?;
        let mut voice = Self {
            sounds: [[0; FEATURES]; 3],
            heard: heard.map(|count| count.clamp(0, 255) as u8),
        };
        for (value, &saved) in voice.sounds.iter_mut().flatten().zip(sounds) {
            *value = saved;
        }
        Some(voice)
    }

    /// The closest sound, and how clearly it is the closest (`0..=1`).
    fn name(&self, hit: &Shape) -> (usize, f32) {
        let mut near = [0, 1, 2].map(|sound| (distance(&self.sounds[sound], hit), sound));
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        let [(first, sound), (second, _), _] = near;
        (sound, 1.0 - first / second.max(1e-6))
    }
}

type Shape = [f32; FEATURES];

/// The start of a sound tells more than its tail, which also catches the
/// room and the next breath.
fn distance(sound: &[i16; FEATURES], hit: &Shape) -> f32 {
    let weights = [1.0, 0.8, 0.4];
    sound
        .iter()
        .zip(hit)
        .enumerate()
        .map(|(i, (&a, &b))| weights[i / BANDS] * (f32::from(a) / 10.0 - b).powi(2))
        .sum::<f32>()
        .sqrt()
}

struct Hit {
    secs: f64,
    /// Loudness of the attack, in dB.
    level: f32,
    shape: Shape,
}

/// Learns a voice from the opening of `audio`: a few kicks, a few snares and
/// a few hi-hats, each followed by a pause. Also returns where the beat after
/// them begins.
pub fn learn(audio: &AudioBuffer, config: &TranscriptionConfig) -> Result<(Voice, f64)> {
    let hits = hits(audio, config);
    let mut groups: Vec<&[Hit]> = Vec::new();
    let mut start = 0;
    for i in 1..=hits.len() {
        if i == hits.len() || hits[i].secs - hits[i - 1].secs >= PAUSE_SECS {
            groups.push(&hits[start..i]);
            start = i;
        }
    }
    // A stray click before or between the examples is no group.
    // Only training needs repeated examples. A rest after the first real
    // hit must not make that hit (or a whole sparse performance) disappear.
    let mut groups = groups.into_iter();
    let mut examples: Vec<&[Hit]> = groups
        .by_ref()
        .filter(|group| group.len() >= FEWEST)
        .take(3)
        .collect();
    let (Some(beat), Some(hats), Some(snares), Some(kicks)) = (
        groups.next(),
        examples.pop(),
        examples.pop(),
        examples.pop(),
    ) else {
        return Err(msg(
            "Could not find your sounds. Start with a few kicks, a few snares and a few \
             hi-hats, with at least a second of silence after each, then your beat",
        ));
    };
    let taught = [kicks, snares, hats];
    let mean = |hits: &mut dyn Iterator<Item = &Hit>| {
        let mut sum = [0.0_f32; FEATURES];
        let mut count = 0.0;
        for hit in hits {
            count += 1.0;
            for (sum, value) in sum.iter_mut().zip(&hit.shape) {
                *sum += value;
            }
        }
        sum.map(|sum| (10.0 * sum / f32::max(count, 1.0)).round() as i16)
    };
    let voice = Voice {
        sounds: taught.map(|hits| mean(&mut hits.iter())),
        heard: taught.map(|hits| hits.len().min(255) as u8),
    };
    // Two sounds are only useful if they differ by more than one of them
    // does from itself.
    let spread = |sound: usize| {
        let hits = taught[sound];
        let total: f32 = hits
            .iter()
            .map(|hit| distance(&voice.sounds[sound], &hit.shape))
            .sum();
        total / hits.len() as f32
    };
    for (a, b) in [(0, 1), (1, 2), (0, 2)] {
        let apart = distance(
            &voice.sounds[a],
            &voice.sounds[b].map(|value| f32::from(value) / 10.0),
        );
        if apart < LEAST_APART.max(1.5 * spread(a).max(spread(b))) {
            return Err(msg(format!(
                "Your {} and {} sound too alike to tell apart. Make them more different and \
                 record again",
                NAMES[a], NAMES[b]
            )));
        }
    }
    Ok((voice, beat[0].secs))
}

/// Turns beatboxing into drum notes, naming each hit by `voice`.
#[must_use]
pub fn transcribe(
    audio: &AudioBuffer,
    voice: &Voice,
    config: &TranscriptionConfig,
) -> Vec<TranscribedNote> {
    let hits = hits(audio, config);
    let named: Vec<_> = hits
        .iter()
        .map(|hit| (hit, voice.name(&hit.shape)))
        .collect();
    // A hi-hat is quieter than a kick by nature: loud and soft are relative
    // to the same sound.
    let mut loudest = [f32::NEG_INFINITY; 3];
    for (hit, (sound, _)) in &named {
        loudest[*sound] = loudest[*sound].max(hit.level);
    }
    named
        .into_iter()
        .map(|(hit, (sound, confidence))| TranscribedNote {
            pitch: PITCHES[sound],
            velocity: (120.0 + 4.0 * (hit.level - loudest[sound])).clamp(20.0, 120.0) as u8,
            start_secs: hit.secs,
            end_secs: hit.secs + 0.1,
            confidence: Some(confidence),
            pitch_bend: None,
        })
        .collect()
}

/// Every separate sound in `audio`.
fn hits(audio: &AudioBuffer, config: &TranscriptionConfig) -> Vec<Hit> {
    let energy = band_energy(audio);
    let total: Vec<f32> = energy.iter().map(|bands| bands.iter().sum()).collect();
    let peak = total.iter().copied().fold(0.0, f32::max);
    if peak <= 1e-9 {
        return Vec::new();
    }
    // A hit raises many bands at once, however loud each one is. The floor
    // keeps room noise from counting as a rise.
    let floor = peak * 1e-4;
    let rise: Vec<f32> = (0..energy.len())
        .map(|t| {
            (0..BANDS)
                .map(|band| {
                    let before = (1..=4)
                        .filter_map(|back| t.checked_sub(back))
                        .map(|t| energy[t][band])
                        .fold(0.0, f32::max);
                    ((energy[t][band] + floor) / (before + floor)).ln().max(0.0)
                })
                .sum()
        })
        .collect();
    let needed = 2.0 + 10.0 * config.sanitized().onset_threshold;
    const APART: usize = 16;
    let mut starts: Vec<usize> = Vec::new();
    for t in 0..rise.len() {
        let around = &rise[t.saturating_sub(6)..(t + 7).min(rise.len())];
        let loud = total[t..(t + 10).min(total.len())]
            .iter()
            .copied()
            .fold(0.0, f32::max);
        if rise[t] >= needed
            && around.iter().all(|&other| other <= rise[t])
            && loud > peak * 0.003
            && starts.last().is_none_or(|&last| t - last >= APART)
        {
            starts.push(t);
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &at)| {
            // The rise is steepest just after the sound begins.
            let begin = (at.saturating_sub(4)..at)
                .rev()
                .take_while(|&t| rise[t] > needed * 0.25)
                .last()
                .unwrap_or(at);
            let next = starts.get(i + 1).copied().unwrap_or(energy.len());
            let (shape, level) = shape(&energy[begin..next.max(begin + 1)]);
            Hit {
                secs: begin as f64 * HOP_SECS,
                level,
                shape,
            }
        })
        .collect()
}

/// How a sound's energy spreads over pitch and time, whatever its loudness.
fn shape(energy: &[[f32; BANDS]]) -> (Shape, f32) {
    let mut out = [0.0_f32; FEATURES];
    let mut from = 0;
    for (slice, &to) in SLICE_ENDS.iter().enumerate() {
        // A slice cut off by the next hit keeps the average of what is left.
        let (a, b) = (from.min(energy.len()), to.min(energy.len()));
        for hop in &energy[a..b] {
            for (band, value) in hop.iter().enumerate() {
                out[slice * BANDS + band] += value / (b - a) as f32;
            }
        }
        from = to;
    }
    let loudest = out.iter().copied().fold(1e-12, f32::max);
    let level = 10.0 * loudest.log10();
    (
        out.map(|value| (10.0 * (value.max(1e-12) / loudest).log10()).max(FLOOR_DB)),
        level,
    )
}

fn band_energy(audio: &AudioBuffer) -> Vec<[f32; BANDS]> {
    let rate = audio.sample_rate.max(1) as f32;
    let mono = audio.mono();
    let hop = f64::from(rate) * HOP_SECS;
    let frames = (mono.len() as f64 / hop).floor() as usize;
    let mut out = vec![[0.0_f32; BANDS]; frames];
    // Two one-pole low-passes per edge; a band is what the next edge adds.
    let steps = EDGES.map(|hz| 1.0 - (-std::f32::consts::TAU * hz / rate).exp());
    let mut poles = [[0.0_f32; 2]; BANDS - 1];
    // Breath and handling rumble sit below any mouth sound.
    let rumble = 1.0 - (-std::f32::consts::TAU * 30.0 / rate).exp();
    let mut slow = 0.0_f32;
    for (i, &sample) in mono.iter().enumerate() {
        let Some(out) = out.get_mut((i as f64 / hop) as usize) else {
            break;
        };
        slow += rumble * (sample - slow);
        let sample = sample - slow;
        let mut below = 0.0;
        for band in 0..BANDS {
            let upto = match poles.get_mut(band) {
                Some(pole) => {
                    pole[0] += steps[band] * (sample - pole[0]);
                    pole[1] += steps[band] * (pole[0] - pole[1]);
                    pole[1]
                }
                None => sample,
            };
            out[band] += (upto - below).powi(2) / hop as f32;
            below = upto;
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const RATE: f32 = 44_100.0;

    /// A mouth: how high its kick starts, and how dark its snare and hat are.
    #[derive(Clone, Copy)]
    pub(crate) struct Mouth {
        kick: f32,
        snare: f32,
        hat: f32,
    }

    pub(crate) const MOUTHS: [Mouth; 3] = [
        Mouth {
            kick: 90.0,
            snare: 1_500.0,
            hat: 7_000.0,
        },
        // A boomy "buh", a "pf" of a snare and a sharp "ts".
        Mouth {
            kick: 180.0,
            snare: 3_500.0,
            hat: 9_500.0,
        },
        // Everything lower than usual, as through a laptop microphone.
        Mouth {
            kick: 130.0,
            snare: 700.0,
            hat: 4_000.0,
        },
    ];

    struct Take {
        samples: Vec<f32>,
        noise: u32,
    }

    impl Take {
        fn new(seconds: f32) -> Self {
            let mut take = Self {
                samples: vec![0.0; (seconds * RATE) as usize],
                noise: 99,
            };
            for i in 0..take.samples.len() {
                take.samples[i] = 0.0008 * take.noise();
            }
            take
        }

        fn noise(&mut self) -> f32 {
            self.noise = self
                .noise
                .wrapping_mul(1_664_525)
                .wrapping_add(1_013_904_223);
            self.noise as f32 / u32::MAX as f32 * 2.0 - 1.0
        }

        /// `sound`: 0 kick, 1 snare, 2 hat. No two come out quite the same.
        fn hit(&mut self, mouth: Mouth, sound: usize, secs: f32, gain: f32) {
            let wobble = 1.0 + 0.12 * self.noise();
            let (hz, decay) = match sound {
                0 => (mouth.kick, 22.0),
                1 => (mouth.snare, 25.0),
                _ => (mouth.hat, 45.0),
            };
            let (hz, decay) = (hz * wobble, decay * wobble);
            let (mut a, mut b) = (0.0_f32, 0.0_f32);
            let turn = 2.0 * (std::f32::consts::TAU * hz / RATE).cos();
            let keep = 0.95_f32;
            for i in 0..(0.25 * RATE) as usize {
                let at = i as f32 / RATE;
                let fade = (-at * decay).exp() * (at * 400.0).min(1.0);
                let noise = self.noise();
                let out = if sound == 0 {
                    (std::f32::consts::TAU * hz * at).sin() + 0.03 * noise
                } else {
                    // Noise with a hump at `hz`.
                    (a, b) = (0.05 * noise + keep * turn * a - keep * keep * b, a);
                    a * 3.0
                };
                if let Some(sample) = self.samples.get_mut((secs * RATE) as usize + i) {
                    *sample += gain * 0.5 * fade * out;
                }
            }
        }

        fn audio(self) -> AudioBuffer {
            AudioBuffer::new(RATE as u32, vec![self.samples])
        }
    }

    /// Four of each, then two bars, one hit every quarter second.
    pub(crate) fn lesson(mouth: Mouth) -> (AudioBuffer, Vec<(f64, u8)>) {
        let beat = [0, 2, 1, 2, 0, 0, 1, 2, 0, 2, 1, 2, 0, 2, 1, 1];
        let mut take = Take::new(15.0);
        for sound in 0..3 {
            for i in 0..4 {
                let secs = 0.5 + 3.0 * sound as f32 + 0.45 * i as f32;
                take.hit(mouth, sound, secs, 0.8 - 0.1 * i as f32);
            }
        }
        let mut truth = Vec::new();
        for (i, &sound) in beat.iter().enumerate() {
            let secs = 10.0 + 0.25 * i as f32;
            take.hit(mouth, sound, secs, if i % 4 == 0 { 0.9 } else { 0.5 });
            truth.push((f64::from(secs), PITCHES[sound]));
        }
        (take.audio(), truth)
    }

    #[test]
    fn very_different_mouths_are_each_learned() {
        let config = TranscriptionConfig::import_defaults(crate::StemKind::Drums);
        for (who, mouth) in MOUTHS.into_iter().enumerate() {
            let (audio, truth) = lesson(mouth);
            let (voice, start) = learn(&audio, &config).unwrap();
            assert_eq!(voice.heard, [4, 4, 4], "mouth {who}");
            assert!((start - 10.0).abs() < 0.02, "beat at {start}");
            let notes: Vec<_> = transcribe(&audio, &voice, &config)
                .into_iter()
                .filter(|note| note.start_secs > start - 0.02)
                .collect();
            assert_eq!(notes.len(), truth.len(), "mouth {who}");
            for (note, (secs, pitch)) in notes.iter().zip(truth) {
                assert!((note.start_secs - secs).abs() < 0.02);
                assert_eq!(note.pitch, pitch, "mouth {who} at {secs}");
            }
            assert!(notes[0].velocity > notes[5].velocity, "loud and soft kicks");
        }
    }

    #[test]
    fn a_missing_or_muddled_lesson_says_what_to_do() {
        let config = TranscriptionConfig::import_defaults(crate::StemKind::Drums);
        let error = |take: Take| learn(&take.audio(), &config).unwrap_err().to_string();
        let mut short = Take::new(6.0);
        for i in 0..8 {
            short.hit(MOUTHS[0], i % 3, 0.5 + 0.5 * i as f32, 0.8);
        }
        assert!(error(short).contains("Could not find your sounds"));
        assert!(error(Take::new(3.0)).contains("Could not find your sounds"));

        let mut same = Take::new(14.0);
        for (group, sound) in [0, 1, 1, 0].into_iter().enumerate() {
            for i in 0..4 {
                same.hit(
                    MOUTHS[0],
                    sound,
                    0.5 + 3.0 * group as f32 + 0.45 * i as f32,
                    0.8,
                );
            }
        }
        assert!(error(same).contains("snare and hi-hat"), "same sound twice");
    }

    #[test]
    fn a_voice_survives_saving() {
        let config = TranscriptionConfig::import_defaults(crate::StemKind::Drums);
        let (voice, _) = learn(&lesson(MOUTHS[1]).0, &config).unwrap();
        assert_eq!(Voice::from_text(&voice.to_text()), Some(voice));
        for broken in ["", "1 2 3", "x"] {
            assert_eq!(Voice::from_text(broken), None);
        }
    }
}
