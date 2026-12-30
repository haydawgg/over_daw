//! Spectrum analyzer drawn behind the built-in EQ's response curve.
//!
//! The engine streams the selected track's post-fader mono signal into a
//! lock-free ring ([`daw_core::SharedTelemetry::push_analyzer`]); this
//! module FFTs the newest [`FFT_SIZE`] samples on the UI thread and keeps a
//! smoothed level per display point (fast attack, steady release).

use daw_core::SharedTelemetry;
use eframe::egui;

/// Samples analyzed per frame (≈43 ms at 48 kHz, ≈23 Hz bins).
pub(crate) const FFT_SIZE: usize = 2_048;
/// Display points across 20 Hz–20 kHz (log spaced), matching the EQ curve.
pub(crate) const POINTS: usize = 64;
/// Bottom of the display range.
pub(crate) const FLOOR_DB: f32 = -90.0;
/// How fast a level falls back once the signal drops.
const RELEASE_DB_PER_SEC: f32 = 48.0;

/// Frequency of display point `index` (`0..=POINTS`).
pub(crate) fn point_freq(index: usize) -> f32 {
    20.0 * 1000.0_f32.powf(index as f32 / POINTS as f32)
}

pub(crate) struct SpectrumAnalyzer {
    track_id: u64,
    last_written: u64,
    last_time: f64,
    levels_db: [f32; POINTS + 1],
    /// Peak-hold line: level each point peaked at, held then decaying.
    peak_hold_db: [f32; POINTS + 1],
    peak_hold_age: [f32; POINTS + 1],
    window: Vec<f32>,
    window_gain: f32,
    samples: Vec<f32>,
    magnitudes: Vec<f32>,
}

impl Default for SpectrumAnalyzer {
    fn default() -> Self {
        let window: Vec<f32> = (0..FFT_SIZE)
            .map(|i| {
                let phase = 2.0 * std::f32::consts::PI * i as f32 / (FFT_SIZE - 1) as f32;
                0.5 - 0.5 * phase.cos()
            })
            .collect();
        let window_gain = window.iter().sum::<f32>();
        Self {
            track_id: 0,
            last_written: 0,
            last_time: 0.0,
            levels_db: [FLOOR_DB; POINTS + 1],
            peak_hold_db: [FLOOR_DB; POINTS + 1],
            peak_hold_age: [0.0; POINTS + 1],
            window,
            window_gain,
            samples: vec![0.0; FFT_SIZE],
            magnitudes: vec![0.0; FFT_SIZE / 2],
        }
    }
}

impl SpectrumAnalyzer {
    /// Pulls the newest audio for the selected track and updates the
    /// smoothed levels. Cheap when nothing new arrived (levels just decay).
    pub(crate) fn update(&mut self, telemetry: &SharedTelemetry, sample_rate: u32, now: f64) {
        let dt = if self.last_time > 0.0 {
            ((now - self.last_time) as f32).clamp(0.0, 0.5)
        } else {
            0.0
        };
        self.last_time = now;
        let fresh = match telemetry.read_analyzer(&mut self.samples) {
            Some((track, written)) if track != self.track_id || written != self.last_written => {
                if track != self.track_id {
                    self.levels_db = [FLOOR_DB; POINTS + 1];
                    self.peak_hold_db = [FLOOR_DB; POINTS + 1];
                    self.peak_hold_age = [0.0; POINTS + 1];
                }
                self.track_id = track;
                self.last_written = written;
                true
            }
            _ => false,
        };
        if !fresh {
            self.release(dt);
            return;
        }
        for (sample, weight) in self.samples.iter_mut().zip(&self.window) {
            *sample *= weight;
        }
        daw_engine::fft::fft_magnitudes(&self.samples, &mut self.magnitudes);
        let measured = levels_from_magnitudes(&self.magnitudes, self.window_gain, sample_rate);
        for (level, new) in self.levels_db.iter_mut().zip(measured) {
            *level = if new >= *level {
                new
            } else {
                (*level - RELEASE_DB_PER_SEC * dt).max(new)
            };
        }
        self.update_peak_hold(dt);
    }

    fn release(&mut self, dt: f32) {
        for level in &mut self.levels_db {
            *level = (*level - RELEASE_DB_PER_SEC * dt).max(FLOOR_DB);
        }
        self.update_peak_hold(dt);
    }

    /// Advances the peak-hold line: latch new peaks, hold 0.65 s, then
    /// decay toward the current level at 14 dB/s.
    fn update_peak_hold(&mut self, dt: f32) {
        const PEAK_HOLD_SECS: f32 = 0.65;
        const PEAK_DECAY_DB_PER_SEC: f32 = 14.0;
        for i in 0..=POINTS {
            let cur = self.levels_db[i];
            if cur >= self.peak_hold_db[i] {
                self.peak_hold_db[i] = cur;
                self.peak_hold_age[i] = 0.0;
            } else {
                self.peak_hold_age[i] += dt;
                if self.peak_hold_age[i] >= PEAK_HOLD_SECS {
                    self.peak_hold_db[i] =
                        (self.peak_hold_db[i] - PEAK_DECAY_DB_PER_SEC * dt).max(cur);
                }
            }
        }
    }

    /// Smoothed levels (dBFS per display point) when they belong to
    /// `track_id` and anything is above the floor.
    pub(crate) fn levels_for(&self, track_id: u64) -> Option<&[f32; POINTS + 1]> {
        (self.track_id == track_id && self.levels_db.iter().any(|db| *db > FLOOR_DB))
            .then_some(&self.levels_db)
    }

    /// Peak-hold levels for `track_id`, when any peak is above the floor.
    pub(crate) fn peak_hold_for(&self, track_id: u64) -> Option<&[f32; POINTS + 1]> {
        (self.track_id == track_id && self.peak_hold_db.iter().any(|db| *db > FLOOR_DB))
            .then_some(&self.peak_hold_db)
    }
}

/// dBFS per display point from FFT magnitudes. Points narrower than a bin
/// interpolate between bins; wider ones take the loudest bin they cover.
pub(crate) fn levels_from_magnitudes(
    magnitudes: &[f32],
    window_gain: f32,
    sample_rate: u32,
) -> [f32; POINTS + 1] {
    let bins = magnitudes.len();
    let bin_hz = sample_rate.max(1) as f32 / (2 * bins) as f32;
    let amplitude_at = |bin: f32| {
        let index = bin.floor() as usize;
        let frac = bin - bin.floor();
        let a = magnitudes.get(index).copied().unwrap_or(0.0);
        let b = magnitudes.get(index + 1).copied().unwrap_or(a);
        a + (b - a) * frac
    };
    let mut levels = [FLOOR_DB; POINTS + 1];
    for (index, level) in levels.iter_mut().enumerate() {
        let lo = point_freq(index) / bin_hz;
        let hi = point_freq(index + 1) / bin_hz;
        let magnitude = if hi - lo < 1.0 || lo as usize >= bins {
            amplitude_at(lo.min((bins - 1) as f32))
        } else {
            (lo.floor() as usize..=(hi.ceil() as usize).min(bins - 1))
                .map(|bin| magnitudes[bin])
                .fold(0.0, f32::max)
        };
        // A full-scale sine reads 0 dBFS: |X| = A * sum(window) / 2.
        let amplitude = 2.0 * magnitude / window_gain.max(f32::EPSILON);
        *level = (20.0 * amplitude.max(1e-9).log10()).max(FLOOR_DB);
    }
    levels
}

/// Paints `levels` as a soft filled area from the bottom of `rect`
/// (`FLOOR_DB` at the bottom, 0 dBFS at the top).
pub(crate) fn paint(painter: &egui::Painter, rect: egui::Rect, levels: &[f32; POINTS + 1]) {
    let fill = crate::theme::alpha(crate::theme::meter::SPECTRUM, 34);
    let edge = crate::theme::alpha(crate::theme::meter::SPECTRUM_EDGE, 90);
    let y_of = |db: f32| {
        let t = ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0);
        rect.bottom() - t * rect.height()
    };
    let x_of = |index: usize| rect.left() + rect.width() * index as f32 / POINTS as f32;
    let mut outline = Vec::with_capacity(POINTS + 1);
    for (index, db) in levels.iter().enumerate() {
        let top = egui::pos2(x_of(index), y_of(*db));
        outline.push(top);
        if index > 0 {
            let prev = outline[index - 1];
            // One convex quad per segment: egui fills convex polygons only.
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(prev.x, rect.bottom()),
                    prev,
                    top,
                    egui::pos2(top.x, rect.bottom()),
                ],
                fill,
                egui::Stroke::NONE,
            ));
        }
    }
    painter.add(egui::Shape::line(outline, egui::Stroke::new(1.0, edge)));
}

/// Paints the peak-hold line over spectrum `paint` output.
pub(crate) fn paint_peak_hold(
    painter: &egui::Painter,
    rect: egui::Rect,
    peaks: &[f32; POINTS + 1],
) {
    let y_of = |db: f32| {
        let t = ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0);
        rect.bottom() - t * rect.height()
    };
    let x_of = |index: usize| rect.left() + rect.width() * index as f32 / POINTS as f32;
    let pts: Vec<egui::Pos2> = peaks
        .iter()
        .enumerate()
        .map(|(i, &db)| egui::pos2(x_of(i), y_of(db)))
        .collect();
    painter.add(egui::Shape::line(
        pts,
        egui::Stroke::new(
            1.0,
            crate::theme::alpha(crate::theme::meter::SPECTRUM_PEAK, 85),
        ),
    ));
}

/// Nearest musical note label for a frequency (`440` → `A4`), or empty out of range.
#[must_use]
pub(crate) fn freq_to_note_label(freq_hz: f32) -> String {
    const NAMES: [&str; 12] = [
        "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
    ];
    if !freq_hz.is_finite() || freq_hz <= 0.0 {
        return String::new();
    }
    let midi = (69.0 + 12.0 * (freq_hz / 440.0).log2()).round();
    if !(0.0..=127.0).contains(&midi) {
        return String::new();
    }
    let m = midi as i32;
    format!("{}{}", NAMES[(m % 12) as usize], m / 12 - 1)
}

/// Musical-note hover crosshair for the EQ graph: full-height/width guides
/// plus a pill readout (`1.00 kHz (C5)  +2.3 dB`) flipping sides near edges.
pub(crate) fn paint_eq_crosshair(
    painter: &egui::Painter,
    rect: egui::Rect,
    pos: egui::Pos2,
    freq_hz: f32,
    gain_db: f32,
) {
    if !rect.contains(pos) {
        return;
    }
    let guide = egui::Stroke::new(
        1.0,
        crate::theme::alpha(crate::theme::palette::HIGHLIGHT, 45),
    );
    painter.vline(pos.x, rect.y_range(), guide);
    painter.hline(rect.x_range(), pos.y, guide);
    let freq_text = if freq_hz >= 1_000.0 {
        format!("{:.2} kHz", freq_hz / 1_000.0)
    } else {
        format!("{freq_hz:.0} Hz")
    };
    let note = freq_to_note_label(freq_hz);
    let label = if note.is_empty() {
        format!("{freq_text}  {gain_db:+.1} dB")
    } else {
        format!("{freq_text} ({note})  {gain_db:+.1} dB")
    };
    let anchor_right = pos.x > rect.center().x;
    let text_pos = egui::pos2(
        if anchor_right {
            pos.x - 8.0
        } else {
            pos.x + 8.0
        },
        (pos.y - 10.0).clamp(rect.top() + 10.0, rect.bottom() - 10.0),
    );
    let align = if anchor_right {
        egui::Align2::RIGHT_CENTER
    } else {
        egui::Align2::LEFT_CENTER
    };
    let galley = painter.layout_no_wrap(
        label,
        egui::FontId::monospace(10.5),
        crate::theme::palette::text(),
    );
    let pill = align
        .anchor_size(text_pos, galley.size())
        .expand2(egui::vec2(5.0, 2.0));
    painter.rect_filled(
        pill,
        4.0,
        crate::theme::alpha(crate::theme::palette::bg0(), 215),
    );
    painter.rect_stroke(
        pill,
        4.0,
        egui::Stroke::new(1.0, crate::theme::palette::BORDER_STRONG),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        pill.min + egui::vec2(5.0, 2.0),
        galley,
        crate::theme::palette::text(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_levels(freq: f32, amplitude: f32, sample_rate: u32) -> [f32; POINTS + 1] {
        let analyzer = SpectrumAnalyzer::default();
        let mut samples: Vec<f32> = (0..FFT_SIZE)
            .map(|i| {
                amplitude
                    * (2.0 * std::f32::consts::PI * freq * i as f32 / sample_rate as f32).sin()
            })
            .collect();
        for (sample, weight) in samples.iter_mut().zip(&analyzer.window) {
            *sample *= weight;
        }
        let mut magnitudes = vec![0.0; FFT_SIZE / 2];
        daw_engine::fft::fft_magnitudes(&samples, &mut magnitudes);
        levels_from_magnitudes(&magnitudes, analyzer.window_gain, sample_rate)
    }

    #[test]
    fn full_scale_sine_peaks_near_zero_dbfs_at_its_frequency() {
        let levels = sine_levels(1_000.0, 1.0, 48_000);
        let (peak_index, peak_db) = levels
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        let freq = point_freq(peak_index);
        assert!(
            (700.0..=1_400.0).contains(&freq),
            "peak near 1 kHz, got {freq}"
        );
        assert!((-3.0..=0.5).contains(peak_db), "≈0 dBFS, got {peak_db}");
        assert!(levels[0] < peak_db - 40.0, "20 Hz far below the tone");
        // Half amplitude is ~6 dB lower.
        let half = sine_levels(1_000.0, 0.5, 48_000);
        let half_peak = half.iter().copied().fold(FLOOR_DB, f32::max);
        assert!((peak_db - half_peak - 6.02).abs() < 0.5);
    }

    #[test]
    fn analyzer_follows_the_ring_and_releases_when_audio_stops() {
        let telemetry = SharedTelemetry::default();
        let mut analyzer = SpectrumAnalyzer::default();
        analyzer.update(&telemetry, 48_000, 1.0);
        assert!(analyzer.levels_for(5).is_none(), "nothing yet");
        telemetry.push_analyzer(
            5,
            (0..FFT_SIZE).map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin()),
        );
        analyzer.update(&telemetry, 48_000, 1.016);
        let peak = analyzer
            .levels_for(5)
            .expect("levels for the analyzed track")
            .iter()
            .copied()
            .fold(FLOOR_DB, f32::max);
        assert!(peak > -6.0);
        assert!(
            analyzer.levels_for(6).is_none(),
            "other tracks show nothing"
        );
        // No new audio for 3 s: everything decays to the floor.
        analyzer.update(&telemetry, 48_000, 1.5);
        analyzer.update(&telemetry, 48_000, 2.0);
        for t in 0..6 {
            analyzer.update(&telemetry, 48_000, 2.5 + f64::from(t) * 0.5);
        }
        assert!(analyzer.levels_for(5).is_none(), "released to the floor");
    }
}
