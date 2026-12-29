//! Tempo and key of a sample, from its file name and its sound. Anything
//! uncertain is left out: a wrong tempo would stretch the sample wrongly.
use std::path::Path;

use crate::AudioBuffer;
use crate::musical::{NOTE_NAMES, key_of_pitch_classes};
use crate::transcribe::estimate_tempo_and_phase;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleKey {
    pub root: u8,
    /// `None` when a file name gives only the note.
    pub minor: Option<bool>,
}

impl SampleKey {
    /// `Am`, `F♯`.
    #[must_use]
    pub fn short(self) -> String {
        let suffix = if self.minor == Some(true) { "m" } else { "" };
        format!("{}{suffix}", NOTE_NAMES[usize::from(self.root % 12)])
    }

    /// `A minor`, `F♯ major`.
    #[must_use]
    pub fn long(self) -> String {
        let suffix = match self.minor {
            Some(true) => " minor",
            Some(false) => " major",
            None => "",
        };
        format!("{}{suffix}", NOTE_NAMES[usize::from(self.root % 12)])
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SampleFacts {
    pub seconds: f64,
    pub bpm: Option<f64>,
    pub key: Option<SampleKey>,
    /// Holds clear notes, rather than drums or noise.
    pub tonal: bool,
}

impl SampleFacts {
    /// How many beats the sample fills in a song at `song_bpm`. Half and
    /// double time count as the same tempo, so 87 BPM drums fit a 174 BPM
    /// song unstretched. `None` for one-shots and unknown tempos.
    #[must_use]
    pub fn beats_at(&self, song_bpm: f64) -> Option<f64> {
        let bpm = self.bpm?;
        if !(song_bpm.is_finite() && song_bpm > 0.0) || self.seconds * bpm / 60.0 < 3.9 {
            return None;
        }
        let octave = (song_bpm / bpm).log2().round().exp2();
        Some(self.seconds * bpm * octave / 60.0)
    }
}

/// What the file name alone gives away.
#[must_use]
pub fn from_name(path: &Path) -> (Option<f64>, Option<SampleKey>) {
    let words = words(path);
    (named_bpm(&words), named_key(&words))
}

/// Everything known about a decoded sample.
#[must_use]
pub fn analyze(path: &Path, audio: &AudioBuffer) -> SampleFacts {
    let words = words(path);
    let seconds = audio.duration_secs();
    let (heard, tonal) = heard_key(audio);
    SampleFacts {
        seconds,
        bpm: named_bpm(&words)
            .or_else(|| fitting_number(&words, seconds))
            .or_else(|| heard_bpm(audio)),
        key: named_key(&words).or(heard),
        tonal,
    }
}

fn words(path: &Path) -> Vec<String> {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .split(|c: char| !(c.is_alphanumeric() || "#♯♭.".contains(c)))
        .map(|word| word.trim_matches('.').to_owned())
        .filter(|word| !word.is_empty())
        .collect()
}

fn tempo(word: &str) -> Option<f64> {
    word.parse::<f64>()
        .ok()
        .filter(|bpm| (40.0..=240.0).contains(bpm))
}

fn named_bpm(words: &[String]) -> Option<f64> {
    words.iter().enumerate().find_map(|(i, word)| {
        let word = word.to_lowercase();
        if word == "bpm" {
            return i
                .checked_sub(1)
                .and_then(|before| tempo(&words[before]))
                .or_else(|| words.get(i + 1).and_then(|after| tempo(after)));
        }
        tempo(word.strip_suffix("bpm").or(word.strip_prefix("bpm"))?)
    })
}

/// A bare number counts only when it makes the file whole bars long: that
/// tells `Beat 90` from `Kick 808` or `Take 100`.
fn fitting_number(words: &[String], seconds: f64) -> Option<f64> {
    words.iter().filter_map(|word| tempo(word)).find(|bpm| {
        let bars = seconds * bpm / 240.0;
        bars > 0.98 && (bars - bars.round()).abs() < 0.015
    })
}

fn named_key(words: &[String]) -> Option<SampleKey> {
    words.iter().enumerate().find_map(|(i, word)| {
        let mut rest = word.as_str();
        let letter = rest.chars().next()?;
        let mut root = match letter {
            'C' => 0,
            'D' => 2,
            'E' => 4,
            'F' => 5,
            'G' => 7,
            'A' => 9,
            'B' => 11,
            _ => return None,
        };
        rest = &rest[1..];
        let mut accidental = false;
        for (sign, step) in [("#", 1), ("♯", 1), ("b", 11), ("♭", 11)] {
            if let Some(after) = rest.strip_prefix(sign) {
                (root, rest, accidental) = ((root + step) % 12, after, true);
                break;
            }
        }
        let quality = |text: &str| match text {
            "m" => Some(true),
            _ => match text.to_lowercase().as_str() {
                "min" | "minor" => Some(true),
                "maj" | "major" => Some(false),
                _ => None,
            },
        };
        let minor = if rest.is_empty() {
            words.get(i + 1).and_then(|next| quality(next))
        } else {
            Some(quality(rest)?)
        };
        // A lone letter is as likely a take or a version.
        (minor.is_some() || accidental).then_some(SampleKey { root, minor })
    })
}

/// The tempo at which the file is a whole number of bars, if its hits agree.
fn heard_bpm(audio: &AudioBuffer) -> Option<f64> {
    let seconds = audio.duration_secs();
    if !(2.0..=60.0).contains(&seconds) {
        return None;
    }
    let (heard, _) = estimate_tempo_and_phase(audio)?;
    [4.0, 8.0, 16.0, 32.0, 64.0]
        .map(|beats| beats * 60.0 / seconds)
        .into_iter()
        .filter(|bpm| (70.0..=180.0).contains(bpm))
        .filter(|bpm| {
            let octaves = (bpm / heard).log2();
            octaves.abs() < 1.5 && (octaves - octaves.round()).abs() < 0.03
        })
        .min_by(|a, b| {
            let from_usual = |bpm: &f64| (bpm / 118.0).log2().abs();
            from_usual(a).total_cmp(&from_usual(b))
        })
}

const LOWEST: usize = 45;
const PITCHES: usize = 52;
const WINDOW: usize = 16_384;
const LISTEN_SECS: usize = 20;

/// The key, and whether there are clear notes at all.
fn heard_key(audio: &AudioBuffer) -> (Option<SampleKey>, bool) {
    let none = (None, false);
    let factor = (audio.sample_rate / 11_025).max(1) as usize;
    let rate = f64::from(audio.sample_rate) / factor as f64;
    let mono = audio.mono();
    let low: Vec<f32> = mono
        .chunks_exact(factor)
        .take(LISTEN_SECS * rate as usize)
        .map(|chunk| chunk.iter().sum::<f32>() / factor as f32)
        .collect();
    let window = WINDOW.min(low.len());
    // Shorter than this, neighbouring notes run together.
    if (window as f64) < rate {
        return none;
    }
    // Every semitone, and the crack above it: notes fill the first, drums
    // and noise fill both.
    let mut on = [0.0_f64; PITCHES];
    let mut between = [0.0_f64; PITCHES];
    let hann: Vec<f32> = (0..window)
        .map(|i| {
            let phase = std::f32::consts::TAU * i as f32 / window as f32;
            0.5 - 0.5 * phase.cos()
        })
        .collect();
    for start in (0..=low.len() - window).step_by((window / 2).max(1)) {
        let shaped: Vec<f32> = low[start..start + window]
            .iter()
            .zip(&hann)
            .map(|(sample, gain)| sample * gain)
            .collect();
        for i in 0..PITCHES {
            let hz = |pitch: f64| 440.0 * ((pitch - 69.0) / 12.0).exp2();
            let pitch = (LOWEST + i) as f64;
            on[i] += power(&shaped, hz(pitch), rate);
            between[i] += power(&shaped, hz(pitch + 0.5), rate);
        }
    }
    let (notes, cracks) = (on.iter().sum::<f64>(), between.iter().sum::<f64>());
    if notes <= 1e-9 || notes < 6.0 * cracks {
        return none;
    }
    let mut classes = [0.0_f64; 12];
    for (i, &energy) in on.iter().enumerate() {
        // One note alone rings its fifth and third as overtones.
        let overtone = [19, 28]
            .into_iter()
            .any(|below| i >= below && on[i - below] > energy);
        if !overtone {
            classes[(LOWEST + i) % 12] += energy.sqrt();
        }
    }
    let loudest = classes.iter().copied().fold(0.0, f64::max);
    let sounding = classes.iter().filter(|&&c| c > 0.2 * loudest).count();
    let key = key_of_pitch_classes(&classes)
        .filter(|key| sounding >= 4 && key.correlation > 0.6 && key.margin > 0.04)
        .map(|key| SampleKey {
            root: key.root,
            minor: Some(key.minor),
        });
    (key, true)
}

/// Goertzel: the power of one frequency.
fn power(samples: &[f32], hz: f64, rate: f64) -> f64 {
    let turn = 2.0 * (std::f64::consts::TAU * hz / rate).cos();
    let (mut last, mut before) = (0.0_f64, 0.0_f64);
    for &sample in samples {
        (last, before) = (f64::from(sample) + turn * last - before, last);
    }
    let scale = samples.len() as f64;
    (last * last + before * before - turn * last * before) / (scale * scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    fn named(name: &str) -> (Option<f64>, Option<String>) {
        let (bpm, key) = from_name(Path::new(name));
        (bpm, key.map(SampleKey::long))
    }

    #[test]
    fn names_give_tempo_and_key_only_when_they_say_so() {
        let key = |text: &str| Some(text.to_owned());
        assert_eq!(named("Funk_120bpm_Am.wav"), (Some(120.0), key("A minor")));
        assert_eq!(
            named("Keys 92.5 BPM F#min.wav"),
            (Some(92.5), key("F♯ minor"))
        );
        assert_eq!(
            named("BPM 140 - Ab Major.wav"),
            (Some(140.0), key("A♭ major"))
        );
        assert_eq!(named("Bass_Bb_01.wav"), (None, key("B♭")));
        for name in [
            "Kick 808.wav",
            "Vocal A.wav",
            "Drums 100.wav",
            "Beat Grab.wav",
        ] {
            assert_eq!(named(name), (None, None), "{name}");
        }
    }

    fn buffer(samples: Vec<f32>) -> AudioBuffer {
        AudioBuffer::new(RATE, vec![samples])
    }

    /// Bright tones with overtones: `(pitch, start, seconds)`.
    fn tune(notes: &[(u8, f64, f64)], seconds: f64) -> AudioBuffer {
        let rate = f64::from(RATE);
        let mut out = vec![0.0_f32; (seconds * rate) as usize];
        for &(pitch, start, length) in notes {
            let hz = 440.0 * ((f64::from(pitch) - 69.0) / 12.0).exp2();
            for i in 0..(length * rate) as usize {
                let at = i as f64 / rate;
                let fade = (at * 100.0).min((length - at) * 20.0).min(1.0);
                let sound: f64 = (1..=6)
                    .map(|n| (std::f64::consts::TAU * hz * f64::from(n) * at).sin() / f64::from(n))
                    .sum();
                if let Some(out) = out.get_mut((start * rate) as usize + i) {
                    *out += (0.08 * fade * sound) as f32;
                }
            }
        }
        buffer(out)
    }

    fn drums(bpm: f64, beats: usize) -> AudioBuffer {
        let rate = f64::from(RATE);
        let frames = (beats as f64 * 60.0 / bpm * rate).round() as usize;
        let mut noise = 12_345_u32;
        buffer(
            (0..frames)
                .map(|i| {
                    let at = i as f64 / rate * bpm / 60.0;
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let noise = f64::from(noise) / f64::from(u32::MAX) - 0.5;
                    let since = at.fract() * 60.0 / bpm;
                    let body = if (at as usize).is_multiple_of(2) {
                        (std::f64::consts::TAU * 55.0 * since).sin()
                    } else {
                        noise
                    };
                    let hat = noise * (-(at * 2.0).fract() * 30.0 / bpm * 60.0).exp() * 0.2;
                    (0.7 * body * (-since * 18.0).exp() + hat) as f32
                })
                .collect(),
        )
    }

    #[test]
    fn a_drum_loop_gives_its_tempo_but_no_key() {
        for bpm in [87.0, 120.0, 140.0] {
            let facts = analyze(Path::new("loop.wav"), &drums(bpm, 16));
            let heard = facts.bpm.expect("tempo");
            assert!((heard - bpm).abs() < 0.1, "{bpm} heard as {heard}");
            assert_eq!((facts.key, facts.tonal), (None, false));
        }
    }

    #[test]
    fn a_bare_number_must_fit_the_length() {
        // Two bars at 90 are 5.33 s.
        let still = |seconds: f64| tune(&[(57, 0.0, seconds)], seconds);
        let named = |name: &str, seconds| analyze(Path::new(name), &still(seconds)).bpm;
        assert_eq!(named("Pad 90.wav", 480.0 / 90.0), Some(90.0));
        assert_eq!(named("Pad 90.wav", 4.1), None);
    }

    #[test]
    fn chords_give_a_key_and_one_note_does_not() {
        let chords = |roots: [[u8; 3]; 4]| {
            let notes: Vec<_> = roots
                .iter()
                .enumerate()
                .flat_map(|(i, chord)| chord.map(|pitch| (pitch, 2.0 * i as f64, 1.9)))
                .collect();
            analyze(Path::new("x.wav"), &tune(&notes, 8.0))
        };
        // C F G C, then Am Dm Em Am.
        let major = chords([[60, 64, 67], [60, 65, 69], [59, 62, 67], [60, 64, 67]]);
        assert_eq!(major.key.map(SampleKey::short).as_deref(), Some("C"));
        let minor = chords([[57, 60, 64], [57, 62, 65], [59, 64, 67], [57, 60, 64]]);
        assert_eq!(minor.key.map(SampleKey::short).as_deref(), Some("Am"));
        for pitch in [45, 60, 72] {
            let one = analyze(Path::new("x.wav"), &tune(&[(pitch, 0.0, 3.0)], 3.0));
            assert_eq!((one.key, one.tonal), (None, true), "{pitch}");
        }
    }

    #[test]
    fn half_and_double_time_are_the_same_tempo() {
        let facts = |bpm: f64, beats: f64| SampleFacts {
            seconds: beats * 60.0 / bpm,
            bpm: Some(bpm),
            ..Default::default()
        };
        let beats = |facts: SampleFacts, song| facts.beats_at(song).map(|b| b.round() as u32);
        assert_eq!(beats(facts(124.0, 8.0), 120.0), Some(8));
        assert_eq!(beats(facts(87.0, 8.0), 170.0), Some(16));
        assert_eq!(beats(facts(120.0, 1.0), 120.0), None, "a one-shot");
        assert_eq!(beats(SampleFacts::default(), 120.0), None);
    }
}
