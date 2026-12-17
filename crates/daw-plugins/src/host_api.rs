//! Curated host-facing plug-in API.
//!
//! The UI and engine must not hand-parse built-in state blobs or rely on
//! positional parameter numbers. This module names the stable parameter ids
//! and exposes the read-only helpers both sides need.

/// Param values keyed by CLAP id, in any order.
pub type ParamValues<'a> = &'a [(u32, f64)];

/// One curated built-in plug-in preset: parameter overrides by CLAP id.
pub struct BuiltinPreset {
    pub name: &'static str,
    pub params: &'static [(u32, f64)],
}

/// Built-in presets for `plugin_id`, in display order (device-card pills).
#[must_use]
pub fn builtin_presets_for(plugin_id: &str) -> Vec<BuiltinPreset> {
    crate::presets::factory_presets_for(plugin_id)
        .into_iter()
        .map(|preset| BuiltinPreset {
            name: preset.name,
            params: preset.params,
        })
        .collect()
}

/// Stable Delay ids and the musical grid shared by the editor, CLAP text and DSP.
pub mod delay {
    pub const TIME: u32 = 0;
    pub const FEEDBACK: u32 = 1;
    pub const PING_PONG: u32 = 2;
    pub const TONE: u32 = 3;
    pub const MIX: u32 = 4;
    pub const SYNC: u32 = 5;
    pub const DUCK: u32 = 6;
    pub const DOTTED_EIGHTH: usize = 6;
    /// Stored indices are part of the project format. Append, never reorder.
    /// Lengths in quarter notes. T = triplet, D = dotted.
    pub const DIVISIONS: &[(&str, f64)] = &[
        ("Free", 0.),
        ("1/16T", 1. / 6.),
        ("1/16", 0.25),
        ("1/16D", 0.375),
        ("1/8T", 1. / 3.),
        ("1/8", 0.5),
        ("1/8D", 0.75),
        ("1/4T", 2. / 3.),
        ("1/4", 1.),
    ];

    /// A missing host tempo uses 120 BPM. Limit the longest tap to 3 s
    /// (a quarter note at the bottom of OverDAW's 20–300 BPM range).
    #[must_use]
    pub fn seconds(index: usize, bpm: f64) -> Option<f64> {
        let &(_, quarters) = DIVISIONS.get(index)?;
        let bpm = if bpm.is_finite() && bpm > 0. {
            bpm.clamp(20., 300.)
        } else {
            120.
        };
        (index != 0).then_some(quarters * 60. / bpm)
    }
}

/// Built-in EQ parameter ids (see `eq::PARAMS`).
pub mod eq {
    pub const HP_ON: u32 = 0;
    pub const HP_FREQ: u32 = 1;
    pub const LOW_FREQ: u32 = 2;
    pub const LOW_GAIN: u32 = 3;
    pub const LOW_MID_FREQ: u32 = 4;
    pub const LOW_MID_GAIN: u32 = 5;
    pub const LOW_MID_Q: u32 = 6;
    pub const HIGH_MID_FREQ: u32 = 7;
    pub const HIGH_MID_GAIN: u32 = 8;
    pub const HIGH_MID_Q: u32 = 9;
    pub const HIGH_FREQ: u32 = 10;
    pub const HIGH_GAIN: u32 = 11;
    pub const LP_ON: u32 = 12;
    pub const LP_FREQ: u32 = 13;
    pub const OUTPUT: u32 = 14;

    /// Magnitude response of the built-in EQ at `freq_hz`, in dB.
    #[must_use]
    pub fn response_db(values: super::ParamValues<'_>, freq_hz: f32, sample_rate: f32) -> f64 {
        use crate::dsp;
        let by_id = |id: u32, fallback: f64| {
            values
                .iter()
                .find(|(param, _)| *param == id)
                .map_or(fallback, |(_, value)| *value) as f32
        };
        let mut bands: Vec<(f64, f64, f64, f64, f64)> = Vec::new();
        if by_id(HP_ON, 0.0) >= 0.5 {
            bands.push(dsp::highpass_coeffs(
                by_id(HP_FREQ, 80.0),
                core::f32::consts::FRAC_1_SQRT_2,
                sample_rate,
            ));
        }
        bands.push(dsp::low_shelf_coeffs(
            by_id(LOW_FREQ, 100.0),
            by_id(LOW_GAIN, 0.0),
            core::f32::consts::FRAC_1_SQRT_2,
            sample_rate,
        ));
        bands.push(dsp::peaking_coeffs(
            by_id(LOW_MID_FREQ, 400.0),
            by_id(LOW_MID_GAIN, 0.0),
            by_id(LOW_MID_Q, 1.0),
            sample_rate,
        ));
        bands.push(dsp::peaking_coeffs(
            by_id(HIGH_MID_FREQ, 2500.0),
            by_id(HIGH_MID_GAIN, 0.0),
            by_id(HIGH_MID_Q, 1.0),
            sample_rate,
        ));
        bands.push(dsp::high_shelf_coeffs(
            by_id(HIGH_FREQ, 8000.0),
            by_id(HIGH_GAIN, 0.0),
            core::f32::consts::FRAC_1_SQRT_2,
            sample_rate,
        ));
        if by_id(LP_ON, 0.0) >= 0.5 {
            bands.push(dsp::lowpass_coeffs(
                by_id(LP_FREQ, 16_000.0),
                core::f32::consts::FRAC_1_SQRT_2,
                sample_rate,
            ));
        }
        let w = 2.0 * core::f64::consts::PI * f64::from(freq_hz.max(1.0)) / f64::from(sample_rate);
        let (s1, c1) = (w.sin(), w.cos());
        let (s2, c2) = ((2.0 * w).sin(), (2.0 * w).cos());
        let mut total_db = f64::from(by_id(OUTPUT, 0.0));
        for (b0, b1, b2, a1, a2) in bands {
            let num_re = b0 + b1 * c1 + b2 * c2;
            let num_im = -(b1 * s1 + b2 * s2);
            let den_re = 1.0 + a1 * c1 + a2 * c2;
            let den_im = -(a1 * s1 + a2 * s2);
            let mag = (num_re * num_re + num_im * num_im).sqrt()
                / (den_re * den_re + den_im * den_im).sqrt().max(1e-12);
            total_db += 20.0 * mag.log10();
        }
        total_db
    }
}

/// Built-in dynamics parameter ids.
pub mod dynamics {
    pub const COMPRESSOR_THRESHOLD: u32 = 0;
    pub const COMPRESSOR_RATIO: u32 = 1;
    pub const COMPRESSOR_KNEE: u32 = 4;
    pub const COMPRESSOR_MAKEUP: u32 = 5;
    pub const LIMITER_DRIVE: u32 = 0;
    pub const LIMITER_CEILING: u32 = 1;
}

/// Sampler state helpers.
pub mod sampler {
    /// Min/max peaks per bucket from a sampler state blob (finds the `ODS1`
    /// payload): `sr u32, frames u32, interleaved f32 (L,R)`.
    #[must_use]
    pub fn peaks(blob: &[u8], buckets: usize) -> Vec<(f32, f32)> {
        let Some(pos) = blob.windows(4).position(|w| w == b"ODS1") else {
            return Vec::new();
        };
        let data = &blob[pos + 4..];
        if data.len() < 8 {
            return Vec::new();
        }
        let frames = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let pcm = &data[8..];
        let usable = frames.min(pcm.len() / 8);
        if usable == 0 {
            return Vec::new();
        }
        let read = |frame: usize| -> (f32, f32) {
            let off = frame * 8;
            (
                f32::from_le_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3]]),
                f32::from_le_bytes([pcm[off + 4], pcm[off + 5], pcm[off + 6], pcm[off + 7]]),
            )
        };
        let mut out = Vec::with_capacity(buckets);
        for i in 0..buckets {
            let from = usable * i / buckets;
            let to = (usable * (i + 1) / buckets).max(from + 1).min(usable);
            let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
            for frame in from..to {
                let (l, r) = read(frame);
                let mono = (l + r) * 0.5;
                lo = lo.min(mono);
                hi = hi.max(mono);
            }
            out.push((lo.clamp(-1.0, 1.0), hi.clamp(-1.0, 1.0)));
        }
        out
    }
}

/// Track-filter response helper (the audible filter is the engine's SVF
/// low-pass; `resonance` `0..=0.95` maps to Q exactly as the engine does).
pub mod filter {
    /// Filter mode for [`response_db`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FilterMode {
        LowPass,
        HighPass,
        BandPass,
    }

    /// Magnitude response (dB) of a one-pole-pair filter at `freq_hz`,
    /// computed from RBJ biquad coefficients like [`super::eq::response_db`].
    #[must_use]
    pub fn response_db(
        mode: FilterMode,
        cutoff_hz: f32,
        resonance: f32,
        freq_hz: f32,
        sample_rate: f32,
    ) -> f64 {
        use crate::dsp;
        let q = 0.707 + f64::from(resonance.clamp(0.0, 0.95)) * 9.3;
        let (b0, b1, b2, a1, a2) = match mode {
            FilterMode::LowPass => dsp::lowpass_coeffs(cutoff_hz, q as f32, sample_rate),
            FilterMode::HighPass => dsp::highpass_coeffs(cutoff_hz, q as f32, sample_rate),
            FilterMode::BandPass => {
                // RBJ constant-skirt-gain bandpass, a0-normalized.
                let w0 = 2.0 * core::f64::consts::PI * f64::from(cutoff_hz.max(1.0))
                    / f64::from(sample_rate.max(1.0));
                let alpha = w0.sin() / (2.0 * q);
                let a0 = 1.0 + alpha;
                (
                    alpha / a0,
                    0.0,
                    -alpha / a0,
                    -2.0 * w0.cos() / a0,
                    (1.0 - alpha) / a0,
                )
            }
        };
        let w = 2.0 * core::f64::consts::PI * f64::from(freq_hz.max(1.0))
            / f64::from(sample_rate.max(1.0));
        let (s1, c1) = (w.sin(), w.cos());
        let (s2, c2) = ((2.0 * w).sin(), (2.0 * w).cos());
        let num_re = b0 + b1 * c1 + b2 * c2;
        let num_im = -(b1 * s1 + b2 * s2);
        let den_re = 1.0 + a1 * c1 + a2 * c2;
        let den_im = -(a1 * s1 + a2 * s2);
        let mag = (num_re * num_re + num_im * num_im).sqrt()
            / (den_re * den_re + den_im * den_im).sqrt().max(1e-12);
        20.0 * mag.max(1e-12).log10()
    }
}

/// Envelope curve helper for device-card graphs.
pub mod envelope {
    /// Normalized ADSR points `(x, y)` in `[0, 1]²`: attack→peak, decay→
    /// sustain, a sustain plateau holding 25% of the visual width, then
    /// release→0. Attack/decay/release share the remaining width in
    /// proportion to their seconds.
    #[must_use]
    pub fn adsr_curve_points(
        attack_secs: f32,
        decay_secs: f32,
        sustain_level: f32,
        release_secs: f32,
    ) -> [(f32, f32); 5] {
        let clamp_time = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
        let attack = clamp_time(attack_secs);
        let decay = clamp_time(decay_secs);
        let release = clamp_time(release_secs);
        let sustain = if sustain_level.is_finite() {
            sustain_level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let total = attack + decay + release;
        let (xa, xd) = if total > 0.0 {
            let scale = 0.75 / total;
            (attack * scale, (attack + decay) * scale)
        } else {
            (0.25, 0.5)
        };
        [
            (0.0, 0.0),
            (xa, 1.0),
            (xd, sustain),
            (xd + 0.25, sustain),
            (1.0, 0.0),
        ]
    }
}

/// Drum-rack state codec, re-exported under the curated name.
pub mod drum_rack {
    pub use crate::drum_rack::{
        DrumPadMeta, clear_pad_in_state, decode_pad_peaks, parse_pad_metas, update_pad_in_state,
    };
}

#[cfg(test)]
mod tests {
    use super::{envelope, filter::FilterMode};
    use crate::framework::Kernel;
    use crate::{Compressor, Drums, Eq};

    #[test]
    fn builtin_presets_validate_against_live_param_specs() {
        // Every curated preset param must exist on the live plug-in and sit
        // inside its declared range (the same specs `list_params` serves).
        for (plugin_id, specs) in [
            (Drums::INFO.id, Drums::INFO.params),
            (Compressor::INFO.id, Compressor::INFO.params),
            (Eq::INFO.id, Eq::INFO.params),
        ] {
            let presets = super::builtin_presets_for(plugin_id);
            assert!(!presets.is_empty(), "{plugin_id} needs presets");
            for preset in &presets {
                assert!(!preset.params.is_empty(), "{} empty", preset.name);
                for (id, value) in preset.params {
                    let spec = specs
                        .iter()
                        .find(|spec| spec.id == *id)
                        .unwrap_or_else(|| panic!("{}: param {id} missing", preset.name));
                    assert!(
                        *value >= spec.min && *value <= spec.max,
                        "{} param {}={value} outside {}..={}",
                        preset.name,
                        spec.name,
                        spec.min,
                        spec.max
                    );
                }
            }
        }
        // Drum kits include the Studio starter kit.
        let drums = super::builtin_presets_for(Drums::INFO.id);
        assert!(
            drums.iter().any(|preset| preset.name == "Studio Kit"),
            "drums presets: {:?}",
            drums.iter().map(|p| p.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn filter_response_passband_flat_stopband_rolloff_and_peak() {
        let sr = 48_000.0;
        // Low-pass: flat in the passband, rolled off well above cutoff.
        let pass = super::filter::response_db(FilterMode::LowPass, 1_000.0, 0.0, 100.0, sr);
        assert!(pass.abs() < 0.5, "passband {pass} dB");
        let stop = super::filter::response_db(FilterMode::LowPass, 1_000.0, 0.0, 16_000.0, sr);
        assert!(stop < -24.0, "stopband {stop} dB");
        // High-pass mirrors it.
        let hp_pass = super::filter::response_db(FilterMode::HighPass, 1_000.0, 0.0, 16_000.0, sr);
        assert!(hp_pass.abs() < 0.5, "hp passband {hp_pass} dB");
        let hp_stop = super::filter::response_db(FilterMode::HighPass, 1_000.0, 0.0, 60.0, sr);
        assert!(hp_stop < -24.0, "hp stopband {hp_stop} dB");
        // Higher resonance raises the peak near cutoff.
        let calm = super::filter::response_db(FilterMode::LowPass, 1_000.0, 0.0, 1_000.0, sr);
        let hot = super::filter::response_db(FilterMode::LowPass, 1_000.0, 0.9, 1_000.0, sr);
        assert!(hot > calm + 6.0, "resonant peak {hot} vs {calm} dB");
        // Bandpass peaks at the center frequency.
        let center = super::filter::response_db(FilterMode::BandPass, 1_000.0, 0.2, 1_000.0, sr);
        let off = super::filter::response_db(FilterMode::BandPass, 1_000.0, 0.2, 100.0, sr);
        assert!(center > off + 10.0, "bandpass center {center} vs {off} dB");
    }

    #[test]
    fn adsr_curve_points_are_normalized_and_end_at_zero() {
        let points = envelope::adsr_curve_points(0.01, 0.2, 0.6, 0.3);
        assert_eq!(points[0], (0.0, 0.0));
        assert_eq!(points[4].1, 0.0, "release ends at silence");
        assert_eq!(points[1].1, 1.0);
        assert_eq!(points[2].1, 0.6);
        assert_eq!(points[3].1, 0.6);
        for window in points.windows(2) {
            assert!(window[1].0 >= window[0].0, "x monotonic: {points:?}");
        }
        for (x, y) in points {
            assert!(
                (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y),
                "{x},{y}"
            );
            assert!(x.is_finite() && y.is_finite());
        }
        // Degenerate times still produce a valid curve.
        let flat = envelope::adsr_curve_points(0.0, 0.0, 2.0, 0.0);
        assert_eq!(flat[4], (1.0, 0.0));
        assert!(flat.iter().all(|(x, y)| x.is_finite() && y.is_finite()));
    }
}
