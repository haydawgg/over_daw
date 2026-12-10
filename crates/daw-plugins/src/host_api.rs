//! Curated host-facing plug-in API.
//!
//! The UI and engine must not hand-parse built-in state blobs or rely on
//! positional parameter numbers. This module names the stable parameter ids
//! and exposes the read-only helpers both sides need.

/// Param values keyed by CLAP id, in any order.
pub type ParamValues<'a> = &'a [(u32, f64)];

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

/// Drum-rack state codec, re-exported under the curated name.
pub mod drum_rack {
    pub use crate::drum_rack::{
        DrumPadMeta, clear_pad_in_state, decode_pad_peaks, parse_pad_metas, update_pad_in_state,
    };
}
