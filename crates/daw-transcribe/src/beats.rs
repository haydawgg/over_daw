//! Finds the beats of a performance that was played without a click.
//!
//! [`estimate_tempo_and_phase`](crate::transcribe::estimate_tempo_and_phase)
//! answers with one tempo for the whole file, which suits finished songs.
//! A person playing alone speeds up, breathes and stops, so this module
//! follows each beat instead. It listens for attacks in every pitch range,
//! follows the pulse through time, then puts each beat on the attack it
//! belongs to. Every beat carries how sure it is, so a caller can show the
//! doubtful ones instead of presenting a guess as a fact.
//!
//! Listening ([`BeatFinder::listen`]) is the slow part and happens once.
//! Tracking again at another speed or around corrected beats is quick.

use std::sync::atomic::AtomicBool;

use daw_engine::fft::fft_magnitudes;

use crate::{AudioBuffer, Result, check_cancelled, msg};

/// Analysis frames per second.
const FPS: f64 = 100.0;
/// The tempo of a beat, in beats per minute.
pub const SLOWEST: f64 = 40.0;
pub const FASTEST: f64 = 230.0;
/// Shorter recordings hold too few beats to follow.
pub const MIN_SECS: f64 = 4.0;
/// An hour of audio, far beyond a take.
pub const MAX_SECS: f64 = 3_600.0;
const BANDS_PER_OCTAVE: f64 = 24.0;

/// One beat, in seconds from the start of the audio.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Beat {
    pub secs: f64,
    /// `0.0..=1.0`. Below [`SURE`] the beat is a guess.
    pub sure: f32,
    /// Whether something was played on it. Otherwise its place comes from
    /// its neighbors.
    pub played: bool,
}

/// From here up, a beat can be trusted.
pub const SURE: f32 = 0.5;

/// What to look for. The default leaves everything to the detector.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Search {
    /// Look near this tempo, as when the first answer was half or double.
    pub near_bpm: Option<f64>,
    /// Whether a beat falls into three, as in 6/8.
    pub thirds: bool,
    /// Beats known to be right, in seconds. Others are found around them.
    pub fixed: Vec<f64>,
}

/// Where the bars seem to start.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Downbeat {
    /// Index of the first beat that starts a bar.
    pub first: usize,
    pub sure: f32,
}

/// The attacks in a recording, ready to be searched for beats.
pub struct BeatFinder {
    secs: f64,
    /// Attack strength per frame, evened out over time.
    attacks: Vec<f32>,
    /// The same by pitch range: low, middle and high.
    ranges: [Vec<f32>; 3],
    /// Unsmoothed attack strength, for finding the moment of an attack.
    sharp: Vec<f32>,
    /// Loudness every millisecond, as amplitude.
    envelope: Vec<f32>,
    /// Pitch content per frame, for hearing chords change.
    chroma: Vec<[f32; 12]>,
}

impl BeatFinder {
    /// Listens to a whole recording.
    ///
    /// # Errors
    /// The recording is too short, too long or silent, or `cancel` was set.
    pub fn listen(audio: &AudioBuffer, cancel: &AtomicBool) -> Result<Self> {
        let rate = f64::from(audio.sample_rate);
        let secs = audio.frames() as f64 / rate.max(1.0);
        if !(8_000.0..=384_000.0).contains(&rate) {
            return Err(msg("This sample rate isn't supported."));
        }
        if secs < MIN_SECS {
            return Err(msg("Record at least four seconds to follow its tempo."));
        }
        if secs > MAX_SECS {
            return Err(msg("This recording is too long to follow."));
        }
        let mut mono = single_channel(audio);
        // Work at one level, so a quiet take is heard like a loud one.
        let level = loud_level(&mono, (rate * 0.05) as usize);
        if level < 1e-5 {
            return Err(msg("This recording is silent."));
        }
        for sample in &mut mono {
            *sample = if sample.is_finite() {
                *sample / level
            } else {
                0.0
            };
        }
        let spectra = Spectra::new(&mono, rate, cancel)?;
        let [low, middle, high] = spectra.ranges;
        let sum: Vec<f32> = (0..low.len())
            .map(|i| low[i] + middle[i] + high[i])
            .collect();
        check_cancelled(cancel)?;
        Ok(Self {
            secs,
            attacks: even_out(&sum),
            ranges: [even_out(&low), even_out(&middle), even_out(&high)],
            sharp: sum,
            envelope: envelope(&mono, rate),
            chroma: spectra.chroma,
        })
    }

    /// Length of the recording in seconds.
    #[must_use]
    pub fn secs(&self) -> f64 {
        self.secs
    }

    /// Follows the beat through the recording. `None` when nothing in it
    /// repeats enough to call a beat.
    #[must_use]
    pub fn track(&self, search: &Search) -> Option<Vec<Beat>> {
        let pulse = Pulse::follow(&self.attacks, search)?;
        let fixed: Vec<usize> = search
            .fixed
            .iter()
            .filter(|s| s.is_finite() && (0.0..=self.secs).contains(*s))
            .map(|s| (s * FPS).round() as usize)
            .collect();
        let frames = place_beats(&self.attacks, &pulse, &fixed);
        if frames.len() < 4 {
            return None;
        }
        let agreement = self.agreement(&frames, &pulse, &fixed);
        let mut beats: Vec<Beat> = Vec::with_capacity(frames.len());
        for (i, &frame) in frames.iter().enumerate() {
            let guess = frame as f64 / FPS;
            let pinned = search
                .fixed
                .iter()
                .copied()
                .find(|s| (s * FPS).round() as usize == frame);
            let attack = pinned.or_else(|| self.attack_near(guess, 0.05));
            beats.push(Beat {
                secs: attack.unwrap_or(guess),
                sure: if pinned.is_some() { 1.0 } else { agreement[i] },
                played: attack.is_some(),
            });
        }
        settle_rests(&mut beats);
        doubt_rests(&mut beats);
        Some(beats)
    }

    /// The moment of the attack nearest to `secs`, looking `reach` seconds
    /// either way.
    #[must_use]
    pub fn attack_near(&self, secs: f64, reach: f64) -> Option<f64> {
        let centre = (secs * FPS).round() as i64;
        let reach_frames = (reach * FPS).ceil() as i64;
        let at = |i: i64| -> f32 {
            usize::try_from(i)
                .ok()
                .and_then(|i| self.sharp.get(i))
                .copied()
                .unwrap_or(0.0)
        };
        let floor = self.attack_floor(centre);
        let best = (centre - reach_frames..=centre + reach_frames)
            .filter(|&i| at(i) >= floor && at(i) >= at(i - 1) && at(i) >= at(i + 1))
            // A nearer attack wins over a slightly stronger one.
            .max_by(|&a, &b| {
                let weight = |i: i64| {
                    let away = (i - centre) as f32 / (reach_frames as f32 + 1.0);
                    at(i) * (1.0 - 0.6 * away.abs())
                };
                weight(a).total_cmp(&weight(b))
            })?;
        let (before, peak, after) = (at(best - 1), at(best), at(best + 1));
        let bend = before - 2.0 * peak + after;
        let nudge = if bend.abs() > 1e-6 {
            f64::from(0.5 * (before - after) / bend).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        let heard = (best as f64 + nudge) / FPS;
        Some(self.edge_near(heard).unwrap_or(heard).max(0.0))
    }

    /// How strong a frame must be to count as an attack around `centre`.
    fn attack_floor(&self, centre: i64) -> f32 {
        let from = (centre - 300).max(0) as usize;
        let to = ((centre + 300).max(0) as usize).min(self.sharp.len());
        let mut near: Vec<f32> = self.sharp[from.min(to)..to].to_vec();
        near.sort_by(f32::total_cmp);
        let high = near.get(near.len() * 95 / 100).copied().unwrap_or(0.0);
        (high * 0.25).max(1e-3)
    }

    /// The rise in loudness at an attack, to the millisecond. `None` when a
    /// new note hardly changes the loudness, as in a legato line.
    fn edge_near(&self, secs: f64) -> Option<f64> {
        let ms = |s: f64| (s * 1_000.0).round().max(0.0) as usize;
        let from = ms(secs - 0.035);
        let to = ms(secs + 0.045).min(self.envelope.len());
        let span = self.envelope.get(from..to)?;
        // Follow the steepest climb and take the point a third of the way up.
        let climb = 12.min(span.len().saturating_sub(1));
        if climb < 4 {
            return None;
        }
        let steepest = (0..span.len() - climb)
            .max_by(|&a, &b| (span[a + climb] - span[a]).total_cmp(&(span[b + climb] - span[b])))?;
        let (low, high) = (span[steepest], span[steepest + climb]);
        if high < low * 1.4 + 0.01 {
            return None;
        }
        let mark = low + (high - low) / 3.0;
        let step = (steepest..=steepest + climb).find(|&i| span[i] >= mark)?;
        Some((from + step) as f64 / 1_000.0)
    }

    /// How sure each beat is: the pitch ranges, followed on their own, must
    /// land on the same beats, and the beats must stand out from what is
    /// played between them.
    fn agreement(&self, frames: &[usize], pulse: &Pulse, fixed: &[usize]) -> Vec<f32> {
        let voices: Vec<(&Vec<f32>, Vec<usize>)> = self
            .ranges
            .iter()
            .map(|range| (range, place_beats(range, pulse, fixed)))
            .collect();
        let mut raw = Vec::with_capacity(frames.len());
        for &frame in frames {
            let period = pulse.at(frame);
            let reach = 6.0 * period;
            let (mut votes, mut voters) = (0.0_f32, 0.0_f32);
            for (range, beats) in &voices {
                // A range where nothing happens has no opinion.
                let weight = busy(range, frame, reach);
                voters += weight;
                let nearest = beats
                    .iter()
                    .map(|&b| b.abs_diff(frame) as f64)
                    .fold(f64::INFINITY, f64::min);
                votes += weight * (1.0 - (nearest / (0.2 * period)) as f32).clamp(0.0, 1.0);
            }
            let votes = if voters > 0.0 { votes / voters } else { 0.0 };
            let peak = |at: usize| -> f32 {
                self.attacks
                    .get(at.saturating_sub(3)..(at + 4).min(self.attacks.len()))
                    .map_or(0.0, |s| s.iter().copied().fold(0.0, f32::max).min(1.2))
            };
            raw.push([votes, pulse.strength(frame), peak(frame)]);
        }
        // How much each beat's length differs from the one before. Someone
        // speeding up changes it little by little; without a beat, it jumps.
        let jumps: Vec<f32> = frames
            .windows(3)
            .map(|f| ((f[2] - f[1]) as f32 / (f[1] - f[0]) as f32).ln().powi(2))
            .collect();
        // What is played between the beats, in twelve steps from one to the
        // next. In music the same steps keep coming back.
        let between: Vec<[f32; 11]> = frames
            .windows(2)
            .map(|f| {
                std::array::from_fn(|k| {
                    let at = f[0] as f64 + (f[1] - f[0]) as f64 * (k + 1) as f64 / 12.0;
                    let at = at.round() as usize;
                    self.attacks
                        .get(at.saturating_sub(1)..(at + 2).min(self.attacks.len()))
                        .map_or(0.0, |s| s.iter().copied().fold(0.0, f32::max))
                })
            })
            .collect();
        let familiar = |i: usize| -> f32 {
            let near = &between[i.saturating_sub(6).min(between.len())..(i + 6).min(between.len())];
            let count = near.len().max(1) as f32;
            let (mut steady, mut all) = (0.0, 0.0);
            for k in 0..11 {
                let mean = near.iter().map(|b| b[k]).sum::<f32>() / count;
                steady += mean * mean;
                all += near.iter().map(|b| b[k] * b[k]).sum::<f32>() / count;
            }
            if all < 0.05 {
                1.0
            } else {
                ((steady / all - 0.2) / 0.15).clamp(0.0, 1.0)
            }
        };
        let even = |i: usize| -> f32 {
            let near = &jumps[i.saturating_sub(5).min(jumps.len())..(i + 4).min(jumps.len())];
            let typical = (near.iter().sum::<f32>() / near.len().max(1) as f32).sqrt();
            ((0.15 - typical) / 0.07).clamp(0.0, 1.0)
        };
        // One odd beat among good ones is still a good beat.
        (0..raw.len())
            .map(|i| {
                let near = &raw[i.saturating_sub(4)..(i + 5).min(raw.len())];
                let mean = |k: usize| near.iter().map(|r| r[k]).sum::<f32>() / near.len() as f32;
                (mean(0)
                    * mean(1).max(even(i) * familiar(i))
                    * ((mean(2) - 0.5) / 0.4).clamp(0.0, 1.0))
                .clamp(0.0, 1.0)
            })
            .collect()
    }

    /// Guesses which beats start a bar of `beats_per_bar`, from where the
    /// low notes, accents and chord changes fall.
    #[must_use]
    pub fn downbeat(&self, beats: &[Beat], beats_per_bar: usize) -> Downbeat {
        let bar = beats_per_bar.max(1);
        if bar == 1 || beats.len() < bar * 2 {
            return Downbeat {
                first: 0,
                sure: 0.0,
            };
        }
        let frame = |i: usize| (beats[i].secs * FPS).round() as usize;
        let peak = |curve: &[f32], at: usize| -> f32 {
            curve
                .get(at.saturating_sub(4)..(at + 5).min(curve.len()))
                .map_or(0.0, |s| s.iter().copied().fold(0.0, f32::max))
        };
        let tone = |i: usize| -> [f32; 12] {
            let from = frame(i) + 4;
            let to = beats.get(i + 1).map_or(from + 40, |_| frame(i + 1));
            let mut sum = [0.0_f32; 12];
            for row in self.chroma.iter().take(to).skip(from) {
                for (s, v) in sum.iter_mut().zip(row) {
                    *s += v;
                }
            }
            let length = sum.iter().map(|v| v * v).sum::<f32>().sqrt();
            if length > 1e-6 {
                sum.map(|v| v / length)
            } else {
                sum
            }
        };
        let tones: Vec<_> = (0..beats.len()).map(tone).collect();
        let mut score = vec![(0.0_f32, 0.0_f32); bar];
        for i in 0..beats.len() {
            let change = if i == 0 {
                0.0
            } else {
                1.0 - tones[i]
                    .iter()
                    .zip(&tones[i - 1])
                    .map(|(a, b)| a * b)
                    .sum::<f32>()
            };
            let accent = peak(&self.attacks, frame(i));
            let low = peak(&self.ranges[0], frame(i));
            let slot = &mut score[i % bar];
            slot.0 += 1.6 * change + 0.6 * low + 0.4 * accent;
            slot.1 += 1.0;
        }
        let mean: Vec<f32> = score.iter().map(|(s, n)| s / n.max(1.0)).collect();
        let first = (0..bar)
            .max_by(|&a, &b| mean[a].total_cmp(&mean[b]))
            .unwrap_or(0);
        let runner_up = (0..bar)
            .filter(|&i| i != first)
            .map(|i| mean[i])
            .fold(0.0, f32::max);
        Downbeat {
            first,
            sure: ((mean[first] - runner_up) / mean[first].max(1e-6) * 3.0).clamp(0.0, 1.0),
        }
    }
}

/// Left and right together, or the louder side when they cancel out.
fn single_channel(audio: &AudioBuffer) -> Vec<f32> {
    let mono = audio.mono();
    let energy = |s: &[f32]| s.iter().map(|v| f64::from(*v) * f64::from(*v)).sum::<f64>();
    let loudest = audio
        .channels
        .iter()
        .max_by(|a, b| energy(a).total_cmp(&energy(b)));
    match loudest {
        Some(side) if energy(&mono) < 0.1 * energy(side) => side.to_vec(),
        _ => mono,
    }
}

/// The level of the loud parts.
fn loud_level(samples: &[f32], block: usize) -> f32 {
    let mut levels: Vec<f32> = samples
        .chunks(block.max(1))
        .map(|b| (b.iter().map(|v| v * v).sum::<f32>() / b.len() as f32).sqrt())
        .filter(|v| v.is_finite())
        .collect();
    levels.sort_by(f32::total_cmp);
    levels
        .get(levels.len() * 95 / 100)
        .or(levels.last())
        .copied()
        .unwrap_or(0.0)
}

/// Amplitude over 4 ms, every millisecond.
fn envelope(mono: &[f32], rate: f64) -> Vec<f32> {
    let mut sums = Vec::with_capacity(mono.len() + 1);
    let mut sum = 0.0_f64;
    sums.push(0.0);
    // Leave the rumble out: it hides soft attacks.
    let keep = (-std::f64::consts::TAU * 60.0 / rate).exp();
    let (mut last_in, mut last_out) = (0.0_f64, 0.0_f64);
    for &sample in mono {
        let sample = f64::from(sample);
        last_out = keep * (last_out + sample - last_in);
        last_in = sample;
        sum += last_out * last_out;
        sums.push(sum);
    }
    let count = (mono.len() as f64 / rate * 1_000.0) as usize;
    let half = rate * 0.002;
    (0..count)
        .map(|ms| {
            let centre = ms as f64 * rate / 1_000.0;
            let from = (centre - half).max(0.0) as usize;
            let to = ((centre + half) as usize).min(mono.len());
            let power = (sums[to] - sums[from.min(to)]) / (to - from.min(to)).max(1) as f64;
            power.max(0.0).sqrt() as f32
        })
        .collect()
}

struct Spectra {
    ranges: [Vec<f32>; 3],
    chroma: Vec<[f32; 12]>,
}

impl Spectra {
    fn new(mono: &[f32], rate: f64, cancel: &AtomicBool) -> Result<Self> {
        // About 46 ms, whatever the sample rate.
        let size = ((rate * 0.046) as usize).next_power_of_two();
        let size = if size as f64 > rate * 0.065 {
            size / 2
        } else {
            size
        };
        let hz = rate / size as f64;
        let window: Vec<f32> = (0..size)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos())
            .collect();
        let gain = 2.0 / window.iter().sum::<f32>();
        // Bands narrow enough to tell neighboring notes apart.
        let top = (rate * 0.45).min(16_000.0);
        let mut edges: Vec<usize> = Vec::new();
        let mut at = 30.0_f64;
        while at < top {
            let bin = (at / hz).round().max(1.0) as usize;
            if edges.last() != Some(&bin) {
                edges.push(bin);
            }
            at *= (1.0 / BANDS_PER_OCTAVE).exp2();
        }
        let bands = edges.len().saturating_sub(1);
        if bands < 8 {
            return Err(msg("This sample rate isn't supported."));
        }
        let range_of: Vec<usize> = edges
            .iter()
            .map(|&bin| match bin as f64 * hz {
                f if f < 220.0 => 0,
                f if f < 2_200.0 => 1,
                _ => 2,
            })
            .collect();
        let tone_of: Vec<Option<usize>> = (0..size / 2)
            .map(|bin| {
                let f = bin as f64 * hz;
                (110.0..2_000.0)
                    .contains(&f)
                    .then(|| (69.0 + 12.0 * (f / 440.0).log2()).round() as usize % 12)
            })
            .collect();
        let frames = (mono.len() as f64 / rate * FPS) as usize + 1;
        let mut ranges = [vec![0.0; frames], vec![0.0; frames], vec![0.0; frames]];
        let mut chroma = vec![[0.0_f32; 12]; frames];
        let mut shaped = vec![0.0_f32; size];
        let mut magnitudes = vec![0.0_f32; size / 2];
        // The last few frames, to compare each with the one 20 ms before.
        let mut past = vec![vec![0.0_f32; bands]; 3];
        for frame in 0..frames {
            if frame % 256 == 0 {
                check_cancelled(cancel)?;
            }
            let start = (frame as f64 * rate / FPS).round() as i64 - size as i64 / 2;
            for (i, (slot, w)) in shaped.iter_mut().zip(&window).enumerate() {
                *slot = usize::try_from(start + i as i64)
                    .ok()
                    .and_then(|i| mono.get(i))
                    .map_or(0.0, |s| s * w * gain);
            }
            fft_magnitudes(&shaped, &mut magnitudes);
            for (bin, tone) in tone_of.iter().enumerate() {
                if let Some(tone) = tone {
                    chroma[frame][*tone] += magnitudes[bin];
                }
            }
            past.rotate_right(1);
            for band in 0..bands {
                let bins = &magnitudes[edges[band]..edges[band + 1].min(size / 2)];
                let sum: f32 = bins.iter().map(|m| m * m).sum();
                past[0][band] = (1.0 + 300.0 * sum.sqrt()).ln();
            }
            if frame < 2 {
                // A note that starts with the recording has no "before".
                if frame == 0 {
                    past[1].fill(0.0);
                    past[2].fill(0.0);
                }
            }
            for band in 0..bands {
                let before = &past[2];
                // Neighbors too, so that vibrato isn't taken for new notes.
                let mut held = before[band];
                if band > 0 {
                    held = held.max(before[band - 1]);
                }
                if band + 1 < bands {
                    held = held.max(before[band + 1]);
                }
                ranges[range_of[band]][frame] += (past[0][band] - held).max(0.0);
            }
        }
        // Give the ranges the same say, however many bands they have.
        for (range, curve) in ranges.iter_mut().enumerate() {
            let count = range_of[..bands].iter().filter(|&&r| r == range).count();
            for v in curve.iter_mut() {
                *v /= (count.max(1) as f32).sqrt();
            }
        }
        Ok(Self { ranges, chroma })
    }
}

/// Takes the slow swell out of an attack curve and scales it so that strong
/// attacks come to about 1, in quiet passages too.
fn even_out(curve: &[f32]) -> Vec<f32> {
    let n = curve.len();
    let smooth: Vec<f32> = (0..n)
        .map(|i| {
            let mut sum = 0.0;
            let mut weight = 0.0;
            for (d, w) in [(-2_i64, 0.25), (-1, 0.7), (0, 1.0), (1, 0.7), (2, 0.25)] {
                if let Some(v) = usize::try_from(i as i64 + d)
                    .ok()
                    .and_then(|i| curve.get(i))
                {
                    sum += v * w;
                    weight += w;
                }
            }
            sum / weight
        })
        .collect();
    let mut sums = Vec::with_capacity(n + 1);
    sums.push(0.0_f64);
    for v in &smooth {
        sums.push(sums.last().copied().unwrap_or(0.0) + f64::from(*v));
    }
    let mean = |i: usize, half: usize| -> f32 {
        let (from, to) = (i.saturating_sub(half), (i + half + 1).min(n));
        ((sums[to] - sums[from]) / (to - from).max(1) as f64) as f32
    };
    // The strong attacks around each second.
    let strong = |values: &mut Vec<f32>| -> f32 {
        values.sort_by(f32::total_cmp);
        values.get(values.len() * 96 / 100).copied().unwrap_or(0.0)
    };
    let overall = strong(&mut smooth.clone());
    let step = FPS as usize;
    let marks: Vec<f32> = (0..=n / step)
        .map(|s| {
            let centre = s * step;
            let mut near =
                smooth[centre.saturating_sub(4 * step).min(n)..(centre + 4 * step).min(n)].to_vec();
            strong(&mut near).max(overall * 0.12).max(1e-4)
        })
        .collect();
    (0..n)
        .map(|i| {
            let (s, f) = (i / step, (i % step) as f32 / step as f32);
            let scale = marks[s] * (1.0 - f) + marks[(s + 1).min(marks.len() - 1)] * f;
            ((smooth[i] - mean(i, 25)) / scale).clamp(-0.3, 1.5)
        })
        .collect()
}

/// How much happens in a range around a frame.
fn busy(curve: &[f32], frame: usize, reach: f64) -> f32 {
    let reach = reach as usize;
    let near =
        &curve[frame.saturating_sub(reach).min(curve.len())..(frame + reach).min(curve.len())];
    let strong = near.iter().filter(|v| **v > 0.35).count();
    (strong as f32 / near.len().max(1) as f32 * 12.0).min(1.0)
}

/// The length of a beat over time, in frames.
struct Pulse {
    /// One value per [`Self::STEP`] frames.
    periods: Vec<f64>,
    strengths: Vec<f32>,
}

impl Pulse {
    const STEP: usize = 50;
    /// Half of the stretch each measurement listens to.
    const REACH: usize = 500;
    const PER_OCTAVE: f64 = 48.0;

    fn follow(attacks: &[f32], search: &Search) -> Option<Self> {
        let near_bpm = search.near_bpm;
        let n = attacks.len();
        let (slowest, fastest) = match near_bpm {
            Some(bpm) if bpm.is_finite() && bpm > 0.0 => (
                (bpm / 1.3).clamp(SLOWEST * 0.75, FASTEST),
                (bpm * 1.3).clamp(SLOWEST, FASTEST * 1.3),
            ),
            _ => (SLOWEST, FASTEST),
        };
        let count = ((fastest / slowest).log2() * Self::PER_OCTAVE).round() as usize + 1;
        let bpms: Vec<f64> = (0..count)
            .map(|i| slowest * (i as f64 / Self::PER_OCTAVE).exp2())
            .collect();
        let longest = (60.0 / slowest * FPS * 4.0).ceil() as usize + 2;
        let steps = n / Self::STEP + 1;
        let mut rows: Vec<Vec<f32>> = Vec::with_capacity(steps);
        for step in 0..steps {
            let centre = step * Self::STEP;
            // Near the ends, listen further to the other side.
            let from = centre
                .saturating_sub(Self::REACH)
                .min(n.saturating_sub(2 * Self::REACH));
            let to = (from + 2 * Self::REACH).min(n);
            let part = &attacks[from..to];
            let repeats = repeats(part, longest.min(part.len() * 3 / 4));
            let at = |lag: f64| -> Option<f32> {
                let i = lag as usize;
                let f = (lag - i as f64) as f32;
                Some(repeats.get(i)? * (1.0 - f) + repeats.get(i + 1)? * f)
            };
            rows.push(
                bpms.iter()
                    .map(|bpm| {
                        let period = 60.0 / bpm * FPS;
                        let (mut sum, mut weight) = (0.0, 0.0);
                        for (k, w) in [(1.0, 1.0), (2.0, 0.8), (3.0, 0.5), (4.0, 0.5)] {
                            if let Some(v) = at(period * k) {
                                sum += v * w;
                                weight += w;
                            }
                        }
                        let mut likeness = if weight > 0.0 { sum / weight } else { 0.0 };
                        if search.thirds {
                            // Three to a beat, rather than two.
                            likeness += 0.35
                                * (at(period / 3.0).unwrap_or(0.0)
                                    - at(period / 2.0).unwrap_or(0.0));
                        }
                        likeness
                    })
                    .collect(),
            );
        }
        let usual = |bpm: f64| -> f32 {
            let (centre, width) = near_bpm.map_or(
                if search.thirds {
                    (66.0, 0.5)
                } else {
                    (100.0, 0.62)
                },
                |bpm| (bpm, 0.35),
            );
            let away = (bpm / centre).log2() / width;
            (0.16 * (-0.5 * away * away).exp()) as f32
        };
        let liked: Vec<f32> = bpms.iter().map(|&b| usual(b)).collect();
        // The best path through time. Tempo moves in small steps only.
        const REACH: usize = 4;
        let mut score: Vec<f32> = (0..count).map(|i| rows[0][i] + liked[i]).collect();
        let mut back: Vec<Vec<i8>> = Vec::with_capacity(steps);
        for row in rows.iter().skip(1) {
            let mut next = vec![0.0; count];
            let mut from = vec![0_i8; count];
            for i in 0..count {
                let mut best = f32::NEG_INFINITY;
                let near = score.iter().enumerate();
                for (j, s) in near.take(i + REACH + 1).skip(i.saturating_sub(REACH)) {
                    let d = i as f32 - j as f32;
                    let v = s - 0.012 * d * d;
                    if v > best {
                        best = v;
                        from[i] = (j as i64 - i as i64) as i8;
                    }
                }
                next[i] = best + row[i] + liked[i];
            }
            score = next;
            back.push(from);
        }
        let mut i = (0..count).max_by(|&a, &b| score[a].total_cmp(&score[b]))?;
        let mut path = vec![i];
        for from in back.iter().rev() {
            i = (i as i64 + i64::from(from[i])) as usize;
            path.push(i);
        }
        path.reverse();
        let strengths: Vec<f32> = path.iter().zip(&rows).map(|(&i, row)| row[i]).collect();
        let mut sorted = strengths.clone();
        sorted.sort_by(f32::total_cmp);
        if sorted[sorted.len() / 2] < 0.02 {
            return None;
        }
        Some(Self {
            periods: path.iter().map(|&i| 60.0 / bpms[i] * FPS).collect(),
            strengths,
        })
    }

    fn at(&self, frame: usize) -> f64 {
        let i = (frame / Self::STEP).min(self.periods.len() - 1);
        let f = (frame % Self::STEP) as f64 / Self::STEP as f64;
        let next = self.periods[(i + 1).min(self.periods.len() - 1)];
        self.periods[i] * (1.0 - f) + next * f
    }

    /// How clearly the music repeats at this speed: about 1 for a groove.
    fn strength(&self, frame: usize) -> f32 {
        let i = (frame / Self::STEP).min(self.strengths.len() - 1);
        (self.strengths[i] / 0.35).clamp(0.0, 1.0)
    }
}

/// How much a stretch resembles itself, moved by each number of frames.
fn repeats(part: &[f32], longest: usize) -> Vec<f32> {
    let n = part.len();
    let mut squares = Vec::with_capacity(n + 1);
    squares.push(0.0_f32);
    for v in part {
        squares.push(squares.last().copied().unwrap_or(0.0) + v * v);
    }
    let total = squares[n].max(1e-6);
    (0..=longest)
        .map(|lag| {
            let product: f32 = part[lag..].iter().zip(part).map(|(a, b)| a * b).sum();
            // Against the energy of the whole stretch, so that a chance
            // likeness between two short ends counts for little.
            let power = ((squares[n] - squares[lag]) * squares[n - lag]).sqrt();
            product / (0.7 * power + 0.3 * total)
        })
        .collect()
}

/// Puts beats on the strongest attacks that keep a believable pulse.
/// `fixed` frames always get one.
fn place_beats(attacks: &[f32], pulse: &Pulse, fixed: &[usize]) -> Vec<usize> {
    const SAME_AS_LAST: f64 = 26.0;
    const NEAR_PULSE: f64 = 8.0;
    const FIXED: f32 = 1_000.0;
    let n = attacks.len();
    if n == 0 {
        return Vec::new();
    }
    let widest = pulse.periods.iter().copied().fold(0.0, f64::max);
    let narrowest = pulse.periods.iter().copied().fold(f64::INFINITY, f64::min);
    let low = ((narrowest * 0.72) as usize).max(4);
    let high = (widest * 1.4).ceil() as usize;
    let width = high - low + 1;
    let logs: Vec<f64> = (0..=high).map(|i| (i.max(1) as f64).ln()).collect();
    // score[t][gap]: the best run of beats ending at `t`, `gap` after the last.
    let mut score = vec![f32::NEG_INFINITY; n * width];
    let mut back = vec![0_u16; n * width];
    let value = |t: usize| -> f32 {
        if fixed.contains(&t) {
            return FIXED;
        }
        let near = (pulse.at(t) * 0.45) as usize;
        if fixed.iter().any(|f| f.abs_diff(t) <= near) {
            return -FIXED;
        }
        attacks[t] - 0.04
    };
    let mut best_at: Vec<(f32, u16)> = vec![(f32::NEG_INFINITY, 0); n];
    for t in 0..n {
        let here = value(t);
        let period = pulse.at(t);
        let mut best = (here, 0_u16);
        let from = ((period * 0.72) as usize).max(low);
        let to = ((period * 1.4).ceil() as usize).min(high).min(t);
        for gap in from..=to {
            let earlier = t - gap;
            // Two beats: any gap near the pulse will do.
            let mut top = value_start(attacks, fixed, earlier, pulse);
            let mut came = 0_u16;
            let near = ((gap as f64 * 0.8) as usize).max(low)
                ..=((gap as f64 * 1.25).ceil() as usize).min(high);
            for last in near {
                let s = score[earlier * width + last - low];
                if s == f32::NEG_INFINITY {
                    continue;
                }
                let change = logs[gap] - logs[last];
                let v = s - (SAME_AS_LAST * change * change) as f32;
                if v > top {
                    top = v;
                    came = last as u16;
                }
            }
            let off = logs[gap] - period.ln();
            let v = top + here - (NEAR_PULSE * off * off) as f32;
            score[t * width + gap - low] = v;
            back[t * width + gap - low] = came;
            if v > best.0 {
                best = (v, gap as u16);
            }
        }
        best_at[t] = best;
    }
    let Some(end) = (0..n).max_by(|&a, &b| best_at[a].0.total_cmp(&best_at[b].0)) else {
        return Vec::new();
    };
    let mut beats = vec![end];
    let (mut t, mut gap) = (end, best_at[end].1);
    while gap > 0 {
        let came = back[t * width + usize::from(gap) - low];
        t -= usize::from(gap);
        beats.push(t);
        gap = came;
    }
    beats.reverse();
    beats
}

/// The worth of a run that starts at `t`.
fn value_start(attacks: &[f32], fixed: &[usize], t: usize, pulse: &Pulse) -> f32 {
    if fixed.contains(&t) {
        return 1_000.0;
    }
    let near = (pulse.at(t) * 0.45) as usize;
    if fixed.iter().any(|f| f.abs_diff(t) <= near) {
        return -1_000.0;
    }
    attacks[t] - 0.04
}

/// Counting through a long rest is a guess: a player may wait longer than
/// the bar. One silent beat is part of the music, more are not.
fn doubt_rests(beats: &mut [Beat]) {
    let mut from = 0;
    while from < beats.len() {
        let to = from + beats[from..].iter().take_while(|b| !b.played).count();
        if to - from >= 3 {
            for beat in &mut beats[from..to] {
                beat.sure = beat.sure.min(0.2);
            }
        }
        from = to + 1;
    }
}

/// Spaces the beats that nobody played evenly between those that were.
fn settle_rests(beats: &mut [Beat]) {
    let played: Vec<usize> = (0..beats.len()).filter(|&i| beats[i].played).collect();
    for pair in played.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let (from, to) = (beats[a].secs, beats[b].secs);
        for (i, beat) in beats.iter_mut().enumerate().take(b).skip(a + 1) {
            beat.secs = from + (to - from) * (i - a) as f64 / (b - a) as f64;
        }
    }
}
