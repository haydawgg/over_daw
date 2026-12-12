//! Measure the offset relative to the same callback and input-drain clocks
//! used by recording. This includes driver queues and input delivery latency.
use crate::{AudioInput, recording_to_decoded};
use daw_core::{DecodedAudio, monotonic_ns};
use std::sync::Arc;

// Unequal spacing prevents a late return from consistently matching the
// following burst and reporting a much shorter delay.
const STARTS_MS: [usize; 5] = [300, 580, 910, 1210, 1570];

fn pulse(rate: usize) -> Vec<f32> {
    // Short swept sine. Match either polarity, independently on each channel.
    (0..rate / 250)
        .map(|i| {
            let t = i as f32 / rate as f32;
            (std::f32::consts::TAU * (650. + 700000. * t) * t).sin()
                * (std::f32::consts::PI * 250. * t).sin()
        })
        .collect()
}

pub fn signal(rate: u32) -> Arc<DecodedAudio> {
    let rate = rate as usize;
    let mut samples = vec![0.; rate * 4];
    for start_ms in STARTS_MS {
        let start = start_ms * rate / 1000;
        for (j, v) in pulse(rate).into_iter().enumerate() {
            samples[2 * (start + j)..2 * (start + j) + 2].fill(v * 0.15);
        }
    }
    recording_to_decoded(rate as u32, &samples)
}

#[derive(Default)]
pub struct Measurement {
    samples: Vec<f32>,
    // Estimate the time of frame zero from multiple drains, reducing the
    // sensitivity to a single UI poll landing between input callbacks.
    origins: Vec<i64>,
}

impl Measurement {
    pub fn drain(&mut self, input: &mut AudioInput) {
        let now = monotonic_ns() as i64;
        let before = self.samples.len();
        input.drain_into(&mut self.samples);
        if self.samples.len() > before {
            self.origins.push(
                now - (self.samples.len() / 2) as i64 * 1_000_000_000 / input.sample_rate as i64,
            );
        }
    }
    pub fn offset_ms(mut self, rate: u32, started_ns: u64) -> Result<f32, &'static str> {
        if self.origins.len() < 5 || started_ns == 0 || rate < 8000 {
            return Err("Insufficient audio timing data. Retry calibration.");
        }
        self.origins.sort_unstable();
        let origin = self.origins[self.origins.len() / 2];
        let rate = rate as usize;
        let zero = ((started_ns as i64 - origin) as f64 * rate as f64 / 1e9).round() as isize;
        let template = pulse(rate);
        let energy = template.iter().map(|v| v * v).sum::<f32>();
        let mut delays = Vec::new();
        for start_ms in STARTS_MS {
            let expected = zero + (start_ms * rate / 1000) as isize;
            let mut best = (0f32, 0isize);
            for channel in 0..2 {
                let first = (expected - rate as isize / 100).max(0) as usize;
                let end = (expected + rate as isize / 4).max(0) as usize;
                let Some(window) = self.samples.get(first * 2..end * 2) else {
                    continue;
                };
                if window.len() / 2 < template.len() {
                    continue;
                }
                // Search only near the strongest transient to keep UI work bounded.
                let Some((peak, level)) = window
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .enumerate()
                    .map(|(j, v)| (j, v[channel].abs()))
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                else {
                    continue;
                };
                if !(0.001..0.999).contains(&level) {
                    continue;
                }
                for j in peak.saturating_sub(template.len())
                    ..=peak.min(window.len() / 2 - template.len())
                {
                    let mut dot = 0.;
                    let mut power = 0.;
                    for (pair, v) in window[j * 2..].as_chunks::<2>().0.iter().zip(&template) {
                        let x = pair[channel];
                        dot += x * v;
                        power += x * x;
                    }
                    let score = dot.abs() / (energy * power).sqrt();
                    if score > best.0 {
                        best = (score, (first + j) as isize - expected);
                    }
                }
            }
            if best.0 > 0.75 {
                delays.push(best.1);
            }
        }
        if delays.len() < 4 {
            return Err("No clear loopback. Check the cable, input channels and levels.");
        }
        delays.sort_unstable();
        let median = delays[delays.len() / 2];
        if delays
            .iter()
            .filter(|v| v.abs_diff(median) <= rate / 1000)
            .count()
            < 4
        {
            return Err("Unstable loopback timing. Check the audio buffer and retry.");
        }
        let ms = median as f32 * 1000. / rate as f32;
        if !(0.0..=200.).contains(&ms) {
            return Err("Delay outside the 0–200 ms calibration range.");
        }
        Ok(ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inverted_mono_return_and_bad_signals() {
        for rate in [44100, 48000, 96000] {
            let make = |delay: usize| {
                let mut samples = vec![0.; delay * 2];
                samples.extend(
                    signal(rate)
                        .left_slice()
                        .iter()
                        .flat_map(|x| [0., -0.5 * x]),
                );
                Measurement {
                    samples,
                    origins: vec![1_000_000_000; 10],
                }
            };
            let mut m = make(731);
            m.samples[..rate as usize].fill(0.);
            assert!(
                (m.offset_ms(rate, 1_000_000_000).unwrap() - 731000. / rate as f32).abs() < 0.01
            );
            let mut unstable = make(0);
            for (i, start) in STARTS_MS.iter().enumerate() {
                let first = start * rate as usize / 1000 * 2;
                unstable.samples[first..first + rate as usize / 5]
                    .rotate_right(i * rate as usize / 100);
            }
            assert!(unstable.offset_ms(rate, 1_000_000_000).is_err());
            assert!(
                make(rate as usize * 32 / 100)
                    .offset_ms(rate, 1_000_000_000)
                    .is_err()
            );
            let mut m = make(0);
            m.samples.fill(0.);
            assert!(m.offset_ms(rate, 1_000_000_000).is_err());
            assert!(
                make(rate as usize * 22 / 100)
                    .offset_ms(rate, 1_000_000_000)
                    .is_err()
            );
        }
    }
}
