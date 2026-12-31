//! Chromatic tuner for the selected track (inspector). Reads the same
//! selected-track ring as the spectrum analyzer and detects the
//! fundamental with YIN (de Cheveigné & Kawahara, 2002).

use daw_core::{ANALYZER_SAMPLES, SharedTelemetry};

/// Lowest / highest detectable fundamental.
const MIN_HZ: f32 = 30.0;
const MAX_HZ: f32 = 1_500.0;
/// Samples one detection looks at, at up to [`DETECT_RATE`].
const DETECT_SAMPLES: usize = 4_096;
/// Faster audio is thinned out to at most this rate first: the same number
/// of samples then spans the same time, so low notes stay in reach and the
/// work stays the same.
const DETECT_RATE: u32 = 48_000;
/// YIN absolute threshold on the cumulative-mean-normalized difference.
const YIN_THRESHOLD: f32 = 0.15;
/// Below this RMS the input is treated as silence.
const SILENCE_RMS: f32 = 1e-3;
/// Detections per second (YIN is O(N·τ); the readout needs no more).
const UPDATE_HZ: f64 = 15.0;
/// How long a reading stays after the signal stops.
const HOLD_SECS: f64 = 0.6;

const NOTE_NAMES: [&str; 12] = [
    "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
];

/// One tuner reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TunerReading {
    pub freq_hz: f32,
    /// Nearest MIDI note.
    pub midi_note: u8,
    /// Deviation from that note, `-50.0..=50.0`.
    pub cents: f32,
}

impl TunerReading {
    pub(crate) fn from_freq(freq_hz: f32) -> Option<Self> {
        if !freq_hz.is_finite() || freq_hz <= 0.0 {
            return None;
        }
        let midi = 69.0 + 12.0 * (freq_hz / 440.0).log2();
        let nearest = midi.round();
        if !(0.0..=127.0).contains(&nearest) {
            return None;
        }
        Some(Self {
            freq_hz,
            midi_note: nearest as u8,
            cents: (midi - nearest) * 100.0,
        })
    }

    /// Note name with octave, e.g. `A4`, `C♯3`.
    pub(crate) fn note_name(&self) -> String {
        let octave = i32::from(self.midi_note) / 12 - 1;
        format!("{}{octave}", NOTE_NAMES[usize::from(self.midi_note % 12)])
    }

    /// Within ±5 cents.
    pub(crate) fn in_tune(&self) -> bool {
        self.cents.abs() <= 5.0
    }
}

/// How many samples of `sample_rate` audio become one before detection.
fn thinning(sample_rate: u32) -> usize {
    (sample_rate.div_ceil(DETECT_RATE).max(1) as usize).min(ANALYZER_SAMPLES / DETECT_SAMPLES)
}

/// Replaces every `step` samples with their average. Averaging silences
/// exactly the frequencies that would otherwise fold down onto low notes.
fn thin(samples: &mut Vec<f32>, step: usize) {
    if step > 1 {
        let kept = samples.len() / step;
        for index in 0..kept {
            let group = &samples[index * step..(index + 1) * step];
            samples[index] = group.iter().sum::<f32>() / step as f32;
        }
        samples.truncate(kept);
    }
}

/// Fundamental frequency of `samples` via YIN, or `None` for silence or
/// an unpitched signal.
pub(crate) fn detect_pitch(samples: &[f32], sample_rate: u32) -> Option<f32> {
    let rate = sample_rate as f32;
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
    if rms < SILENCE_RMS {
        return None;
    }
    let window = samples.len() / 2;
    let tau_min = ((rate / MAX_HZ).floor() as usize).max(2);
    let tau_max = ((rate / MIN_HZ).ceil() as usize).min(window - 1);
    if tau_min + 2 >= tau_max {
        return None;
    }
    // Difference function d(τ) and its cumulative-mean normalization d'(τ).
    let mut normalized = vec![1.0_f32; tau_max + 1];
    let mut running = 0.0_f32;
    for tau in 1..=tau_max {
        let mut diff = 0.0_f32;
        for i in 0..window {
            let delta = samples[i] - samples[i + tau];
            diff += delta * delta;
        }
        running += diff;
        normalized[tau] = if running > 0.0 {
            diff * tau as f32 / running
        } else {
            1.0
        };
    }
    // First dip under the threshold, walked down to its local minimum.
    let mut tau = tau_min;
    let found = loop {
        if tau >= tau_max {
            break None;
        }
        if normalized[tau] < YIN_THRESHOLD {
            while tau + 1 < tau_max && normalized[tau + 1] < normalized[tau] {
                tau += 1;
            }
            break Some(tau);
        }
        tau += 1;
    }?;
    // Parabolic interpolation around the minimum for sub-sample accuracy.
    let (a, b, c) = (
        normalized[found - 1],
        normalized[found],
        normalized[found + 1],
    );
    let denom = a - 2.0 * b + c;
    let offset = if denom.abs() > f32::EPSILON {
        (0.5 * (a - c) / denom).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let period = found as f32 + offset;
    Some(rate / period)
}

/// Inspector tuner state.
pub(crate) struct Tuner {
    pub enabled: bool,
    samples: Vec<f32>,
    last_written: u64,
    last_detect: f64,
    last_heard: f64,
    reading: Option<(u64, TunerReading)>,
}

impl Default for Tuner {
    fn default() -> Self {
        Self {
            enabled: false,
            samples: Vec::with_capacity(ANALYZER_SAMPLES),
            last_written: 0,
            last_detect: f64::NEG_INFINITY,
            last_heard: f64::NEG_INFINITY,
            reading: None,
        }
    }
}

impl Tuner {
    /// Detects the selected track's pitch at most [`UPDATE_HZ`] times a
    /// second while enabled.
    pub(crate) fn update(&mut self, telemetry: &SharedTelemetry, sample_rate: u32, now: f64) {
        if !self.enabled || now - self.last_detect < 1.0 / UPDATE_HZ {
            return;
        }
        self.last_detect = now;
        let step = thinning(sample_rate);
        self.samples.resize(DETECT_SAMPLES * step, 0.0);
        if let Some((track, written)) = telemetry.read_analyzer(&mut self.samples)
            && written != self.last_written
        {
            self.last_written = written;
            thin(&mut self.samples, step);
            if let Some(reading) = detect_pitch(&self.samples, sample_rate / step as u32)
                .and_then(TunerReading::from_freq)
            {
                self.reading = Some((track, reading));
                self.last_heard = now;
                return;
            }
        }
        if now - self.last_heard > HOLD_SECS {
            self.reading = None;
        }
    }

    /// The current reading for `track_id`, if any.
    pub(crate) fn reading_for(&self, track_id: u64) -> Option<TunerReading> {
        self.reading
            .filter(|(track, _)| *track == track_id)
            .map(|(_, reading)| reading)
    }
}

/// Inspector readout: note name, a ±50-cent meter with a needle, and the
/// detected frequency. Green within ±5 cents.
pub(crate) fn readout(ui: &mut eframe::egui::Ui, reading: Option<TunerReading>) {
    use eframe::egui;

    use crate::theme;
    let in_tune = theme::meter::LOW;
    let off = theme::meter::MID;
    ui.horizontal(|ui| {
        let (name, color) = match reading {
            Some(reading) => (
                reading.note_name(),
                if reading.in_tune() { in_tune } else { off },
            ),
            None => ("—".to_owned(), theme::palette::text_muted()),
        };
        ui.add_sized(
            [44.0, 28.0],
            egui::Label::new(
                egui::RichText::new(name)
                    .size(20.0)
                    .color(color)
                    .font(egui::FontId::new(20.0, theme::semibold())),
            ),
        );
        // Leave room for the longest readout so the tuner never makes the
        // inspector wider than the user set it.
        let font = egui::FontId::monospace(12.0);
        let muted = theme::palette::text_muted();
        let readout_w = ui
            .painter()
            .layout_no_wrap("+50¢  8888.8 Hz".to_owned(), font, muted)
            .size()
            .x
            + ui.spacing().item_spacing.x;
        let meter_w = (ui.available_width() - readout_w).clamp(36.0, 150.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(meter_w, 28.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let mid = rect.center().x;
        let half = rect.width() / 2.0 - 4.0;
        painter.hline(
            rect.x_range(),
            rect.center().y,
            egui::Stroke::new(1.0, theme::palette::DIVIDER),
        );
        for cents in [-50.0_f32, -25.0, 0.0, 25.0, 50.0] {
            let x = mid + half * cents / 50.0;
            let tick = if cents == 0.0 { 9.0 } else { 5.0 };
            painter.vline(
                x,
                (rect.center().y - tick)..=(rect.center().y + tick),
                egui::Stroke::new(1.0, theme::palette::text_muted()),
            );
        }
        if let Some(reading) = reading {
            let x = mid + half * reading.cents.clamp(-50.0, 50.0) / 50.0;
            painter.vline(
                x,
                rect.y_range(),
                egui::Stroke::new(2.5, if reading.in_tune() { in_tune } else { off }),
            );
            ui.label(
                egui::RichText::new(format!("{:+.0}¢  {:.1} Hz", reading.cents, reading.freq_hz))
                    .monospace()
                    .size(12.0)
                    .color(theme::palette::text_muted()),
            );
        } else {
            ui.label(
                egui::RichText::new("Play a note")
                    .size(12.0)
                    .color(theme::palette::text_muted()),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f32, rate: u32, harmonics: usize) -> Vec<f32> {
        (0..DETECT_SAMPLES * thinning(rate))
            .map(|i| {
                let t = i as f32 / rate as f32;
                (1..=harmonics)
                    .map(|h| {
                        (2.0 * std::f32::consts::PI * freq * h as f32 * t).sin() * 0.5 / h as f32
                    })
                    .sum()
            })
            .collect()
    }

    fn cents_between(a: f32, b: f32) -> f32 {
        1200.0 * (a / b).log2()
    }

    #[test]
    fn detects_sines_and_harmonic_tones_within_a_cent() {
        for (freq, harmonics) in [
            (440.0, 1),
            (82.41, 1),
            (110.0, 8),
            (329.63, 6),
            (1_046.5, 3),
        ] {
            for rate in [44_100, 48_000] {
                let detected = detect_pitch(&tone(freq, rate, harmonics), rate)
                    .unwrap_or_else(|| panic!("{freq} Hz ({harmonics} harmonics) detected"));
                assert!(
                    cents_between(detected, freq).abs() < 1.0,
                    "{freq} Hz at {rate}: got {detected}"
                );
            }
        }
    }

    #[test]
    fn a_low_bass_reads_right_at_every_sample_rate() {
        // B0, E1 (the open low E of a bass) and A4.
        for freq in [30.87_f32, 41.2, 440.0] {
            for rate in [44_100, 48_000, 88_200, 96_000, 176_400, 192_000] {
                let telemetry = SharedTelemetry::default();
                let mut tuner = Tuner {
                    enabled: true,
                    ..Tuner::default()
                };
                for block in tone(freq, rate, 4).chunks(512) {
                    telemetry.push_analyzer(3, block.iter().copied());
                }
                tuner.update(&telemetry, rate, 1.0);
                let reading = tuner
                    .reading_for(3)
                    .unwrap_or_else(|| panic!("{freq} Hz heard at {rate}"));
                assert!(
                    cents_between(reading.freq_hz, freq).abs() < 3.0,
                    "{freq} Hz at {rate}: got {}",
                    reading.freq_hz
                );
            }
        }
    }

    #[test]
    fn silence_and_noise_floor_give_no_pitch() {
        assert_eq!(detect_pitch(&[0.0; DETECT_SAMPLES], 48_000), None);
        let quiet: Vec<f32> = tone(440.0, 48_000, 1).iter().map(|s| s * 1e-4).collect();
        assert_eq!(detect_pitch(&quiet, 48_000), None);
    }

    #[test]
    fn readings_name_notes_and_cents() {
        let a4 = TunerReading::from_freq(440.0).unwrap();
        assert_eq!((a4.note_name().as_str(), a4.midi_note), ("A4", 69));
        assert!(a4.cents.abs() < 1e-3 && a4.in_tune());
        let sharp = TunerReading::from_freq(445.0).unwrap();
        assert!((sharp.cents - 19.56).abs() < 0.1 && !sharp.in_tune());
        let low_e = TunerReading::from_freq(82.41).unwrap();
        assert_eq!(low_e.note_name(), "E2");
        assert_eq!(TunerReading::from_freq(277.18).unwrap().note_name(), "C♯4");
        assert!(TunerReading::from_freq(0.0).is_none());
    }

    #[test]
    fn the_readout_fits_the_narrowest_inspector() {
        use eframe::egui;
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        // The panel's smallest width without its margins.
        let room = 220.0;
        for freq in [41.2, 130.81, 1_318.5] {
            let mut used = 0.0;
            for _ in 0..2 {
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    ui.set_max_width(room);
                    let reading = TunerReading::from_freq(freq * 1.007);
                    used = ui.scope(|ui| readout(ui, reading)).response.rect.width();
                });
                output.textures_delta.clear();
            }
            assert!(used <= room, "{freq} Hz needs {used}");
        }
    }

    #[test]
    fn tuner_follows_the_selected_track_and_holds_briefly() {
        let telemetry = SharedTelemetry::default();
        let mut tuner = Tuner {
            enabled: true,
            ..Tuner::default()
        };
        telemetry.push_analyzer(3, tone(196.0, 48_000, 4));
        tuner.update(&telemetry, 48_000, 1.0);
        let reading = tuner.reading_for(3).expect("G3 read");
        assert_eq!(reading.note_name(), "G3");
        assert!(tuner.reading_for(4).is_none());
        // Nothing new: the reading holds, then clears.
        tuner.update(&telemetry, 48_000, 1.3);
        assert!(tuner.reading_for(3).is_some());
        tuner.update(&telemetry, 48_000, 2.0);
        assert!(tuner.reading_for(3).is_none());
        // Disabled: no work, no reading.
        let mut off = Tuner::default();
        off.update(&telemetry, 48_000, 5.0);
        assert!(off.reading_for(3).is_none());
    }
}
