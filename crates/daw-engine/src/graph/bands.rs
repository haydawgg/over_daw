//! Per-track band levels for Sound Field. The filters run only while that
//! view is on screen, and never touch the audio they listen to.
use daw_core::{FIELD_BAND_EDGES, FIELD_BANDS, MAX_TRACKS, SharedTelemetry};

#[derive(Clone, Copy, Default)]
struct Coeffs {
    a1: f32,
    a2: f32,
    a3: f32,
    k: f32,
}

/// Three state-variable band-passes in a row, stable at 40 Hz in `f32`. Two
/// let a bass note read as sub, and so clash with a kick it isn't near.
type Memory = [[f32; 2]; 3];

#[derive(Clone, Copy, Default)]
struct Channel {
    track_id: u64,
    memory: [Memory; FIELD_BANDS],
}

pub(super) struct BandMeters {
    coeffs: [Coeffs; FIELD_BANDS],
    channels: Box<[Channel]>,
}

impl BandMeters {
    pub(super) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8_000) as f32;
        Self {
            coeffs: std::array::from_fn(|band| {
                let (low, high) = (FIELD_BAND_EDGES[band], FIELD_BAND_EDGES[band + 1]);
                let centre = (low * high).sqrt().min(rate * 0.45);
                // In a row they narrow each other, so each one starts wider.
                let k = (high - low) / centre / 0.7;
                let g = (std::f32::consts::PI * centre / rate).tan();
                let a1 = 1.0 / (1.0 + g * (g + k));
                Coeffs {
                    a1,
                    a2: g * a1,
                    a3: g * g * a1,
                    k,
                }
            }),
            channels: vec![Channel::default(); MAX_TRACKS].into_boxed_slice(),
        }
    }

    /// Measures one track's stretch of output (audio thread: no allocation).
    pub(super) fn measure(
        &mut self,
        slot: usize,
        track_id: u64,
        left: &[f32],
        right: &[f32],
        telemetry: &SharedTelemetry,
    ) {
        let Some(channel) = self.channels.get_mut(slot) else {
            return;
        };
        if channel.track_id != track_id {
            *channel = Channel {
                track_id,
                ..Channel::default()
            };
        }
        if left.is_empty() {
            return;
        }
        let mut power = [0.0; FIELD_BANDS];
        for ((c, memory), power) in self.coeffs.iter().zip(&mut channel.memory).zip(&mut power) {
            let mut sum = 0.0;
            for (l, r) in left.iter().zip(right) {
                let mut x = 0.5 * (l + r);
                for [one, two] in memory.iter_mut() {
                    let v3 = x - *two;
                    let v1 = c.a1 * *one + c.a2 * v3;
                    let v2 = *two + c.a2 * *one + c.a3 * v3;
                    *one = 2.0 * v1 - *one;
                    *two = 2.0 * v2 - *two;
                    x = c.k * v1;
                }
                sum += x * x;
            }
            *power = sum / left.len() as f32;
            // A plug-in's NaN must not stick, nor a tail decay into denormals.
            if !sum.is_finite() || sum < 1e-20 {
                *memory = Memory::default();
                *power = 0.0;
            }
        }
        telemetry.publish_field_bands(slot, track_id, &power);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bands(hz: f32, rate: u32) -> [f32; FIELD_BANDS] {
        let telemetry = SharedTelemetry::new(rate, 120.0, false);
        let mut meters = BandMeters::new(rate);
        let tone: Vec<f32> = (0..rate as usize)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin())
            .collect();
        // Let the filters settle, then read the last tenth of a second.
        let (settle, rest) = tone.split_at(tone.len() * 9 / 10);
        for block in settle.chunks(64) {
            meters.measure(0, 7, block, block, &telemetry);
        }
        let _settling = telemetry.take_field_bands(7);
        meters.measure(0, 7, rest, rest, &telemetry);
        telemetry.take_field_bands(7).unwrap()
    }

    #[test]
    fn a_tone_reads_its_level_in_its_own_band() {
        for rate in [44_100, 48_000, 192_000] {
            for (band, hz) in [52.0, 134.0, 316.0, 1_000.0, 4_000.0]
                .into_iter()
                .enumerate()
            {
                let power = bands(hz, rate);
                let db = |b: usize| 10.0 * (power[b] / 0.5).max(1e-12).log10();
                assert!(db(band).abs() < 1.0, "{hz} Hz at {rate}: {power:?}");
                for other in (0..FIELD_BANDS).filter(|&b| b != band) {
                    assert!(db(other) < -12.0, "{hz} Hz leaks into {other}: {power:?}");
                }
            }
        }
    }

    #[test]
    fn a_broken_sample_does_not_stick() {
        let telemetry = SharedTelemetry::new(48_000, 120.0, false);
        let mut meters = BandMeters::new(48_000);
        meters.measure(0, 1, &[f32::NAN; 32], &[0.0; 32], &telemetry);
        meters.measure(0, 1, &[0.5; 32], &[0.5; 32], &telemetry);
        assert!(
            telemetry
                .take_field_bands(1)
                .unwrap()
                .iter()
                .all(|p| p.is_finite())
        );
    }
}
