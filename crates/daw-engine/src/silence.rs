//! Finds the audible regions of a rendered clip for Strip Silence.
//!
//! The analysis runs off the audio thread on audio that was already rendered
//! the way the clip plays (gain, fades, warp and resampling included), so a
//! region's frame index maps straight back to the arrangement. Settings can
//! change freely after one pass: [`SilenceMap::regions`] only walks the
//! per-millisecond peak envelope and refines each edge inside one block.

use std::ops::Range;

/// What counts as silence, and how much audio to keep around each sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SilenceSettings {
    /// Peak level (dBFS) below which audio is silent.
    pub threshold_db: f32,
    /// A quiet stretch must last this long to be removed.
    pub min_silence_ms: f32,
    /// Audio kept before each sound starts, so soft attacks and breaths survive.
    pub keep_before_ms: f32,
    /// Audio kept after each sound ends, so decays and room tails survive.
    pub keep_after_ms: f32,
}

impl Default for SilenceSettings {
    fn default() -> Self {
        Self {
            threshold_db: -48.0,
            min_silence_ms: 250.0,
            keep_before_ms: 10.0,
            keep_after_ms: 80.0,
        }
    }
}

impl SilenceSettings {
    /// Lowest threshold offered; quieter than any 24-bit noise floor worth cutting.
    pub const THRESHOLD_MIN_DB: f32 = -80.0;
    /// Highest threshold offered; above this the cut starts eating quiet notes.
    pub const THRESHOLD_MAX_DB: f32 = -12.0;
    pub const MIN_SILENCE_RANGE_MS: (f32, f32) = (20.0, 2_000.0);
    pub const KEEP_RANGE_MS: (f32, f32) = (0.0, 500.0);

    /// Clamps every field into the offered range (non-finite values reset).
    #[must_use]
    pub fn sanitized(self) -> Self {
        let defaults = Self::default();
        let pick = |value: f32, fallback: f32, (lo, hi): (f32, f32)| {
            if value.is_finite() {
                value.clamp(lo, hi)
            } else {
                fallback
            }
        };
        Self {
            threshold_db: pick(
                self.threshold_db,
                defaults.threshold_db,
                (Self::THRESHOLD_MIN_DB, Self::THRESHOLD_MAX_DB),
            ),
            min_silence_ms: pick(
                self.min_silence_ms,
                defaults.min_silence_ms,
                Self::MIN_SILENCE_RANGE_MS,
            ),
            keep_before_ms: pick(
                self.keep_before_ms,
                defaults.keep_before_ms,
                Self::KEEP_RANGE_MS,
            ),
            keep_after_ms: pick(
                self.keep_after_ms,
                defaults.keep_after_ms,
                Self::KEEP_RANGE_MS,
            ),
        }
    }
}

/// A rendered clip and its per-block peak envelope.
#[derive(Debug, Clone)]
pub struct SilenceMap {
    rate: u32,
    hop: usize,
    left: Vec<f32>,
    right: Vec<f32>,
    /// Largest absolute sample in each `hop`-frame block, both channels.
    peaks: Vec<f32>,
}

impl SilenceMap {
    /// Analyses stereo audio at `rate`. The shorter channel sets the length.
    #[must_use]
    pub fn new(rate: u32, left: Vec<f32>, right: Vec<f32>) -> Self {
        let rate = rate.max(1);
        let frames = left.len().min(right.len());
        // One-millisecond blocks: fine enough for the shortest settings,
        // coarse enough that a slider drag never rescans the samples.
        let hop = (rate as usize / 1_000).max(1);
        let peaks = (0..frames.div_ceil(hop))
            .map(|block| {
                let range = block * hop..((block + 1) * hop).min(frames);
                left[range.clone()]
                    .iter()
                    .chain(&right[range])
                    .fold(0.0_f32, |peak, &s| {
                        // NaN never counts as sound.
                        if s.abs() > peak { s.abs() } else { peak }
                    })
            })
            .collect();
        Self {
            rate,
            hop,
            left,
            right,
            peaks,
        }
    }

    #[must_use]
    pub fn frames(&self) -> usize {
        self.left.len().min(self.right.len())
    }

    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// Per-block peaks for drawing, with the block length in frames.
    #[must_use]
    pub fn envelope(&self) -> (&[f32], usize) {
        (&self.peaks, self.hop)
    }

    /// Loudest sample in the analysed audio, in dBFS (`-inf` when silent).
    #[must_use]
    pub fn peak_db(&self) -> f32 {
        let peak = self.peaks.iter().copied().fold(0.0_f32, f32::max);
        20.0 * peak.log10()
    }

    fn ms_to_frames(&self, ms: f32) -> usize {
        (f64::from(ms.max(0.0)) * f64::from(self.rate) / 1_000.0).round() as usize
    }

    fn loud(&self, frame: usize, threshold: f32) -> bool {
        self.left[frame].abs() >= threshold || self.right[frame].abs() >= threshold
    }

    /// The frame ranges to keep, in order, non-overlapping and padded.
    ///
    /// A gap is removed only when every sample in it stays below the
    /// threshold for at least `min_silence_ms`. Region edges are exact to the
    /// sample: a region starts at the first sample at or above the threshold
    /// (minus `keep_before_ms`) and ends after the last one (plus
    /// `keep_after_ms`). Padding never crosses the clip edges, and regions
    /// that touch after padding merge.
    #[must_use]
    pub fn regions(&self, settings: SilenceSettings) -> Vec<Range<usize>> {
        let settings = settings.sanitized();
        let frames = self.frames();
        let threshold = 10.0_f32.powf(settings.threshold_db / 20.0);
        let min_gap = self.ms_to_frames(settings.min_silence_ms).max(1);
        let before = self.ms_to_frames(settings.keep_before_ms);
        let after = self.ms_to_frames(settings.keep_after_ms);

        // Sounding spans from the envelope, refined to the exact first and
        // last loud sample inside their edge blocks.
        let mut sounds: Vec<Range<usize>> = Vec::new();
        let mut block = 0;
        while block < self.peaks.len() {
            if self.peaks[block] < threshold {
                block += 1;
                continue;
            }
            let first = block;
            while block < self.peaks.len() && self.peaks[block] >= threshold {
                block += 1;
            }
            let start_block = first * self.hop..((first + 1) * self.hop).min(frames);
            let end_block = (block - 1) * self.hop..(block * self.hop).min(frames);
            let start = start_block
                .clone()
                .find(|&i| self.loud(i, threshold))
                .unwrap_or(start_block.start);
            let end = end_block
                .clone()
                .rev()
                .find(|&i| self.loud(i, threshold))
                .map_or(end_block.end, |i| i + 1);
            // Quiet gaps shorter than the minimum stay inside the sound.
            match sounds.last_mut() {
                Some(last) if start - last.end < min_gap => last.end = end,
                _ => sounds.push(start..end),
            }
        }

        let mut regions: Vec<Range<usize>> = Vec::with_capacity(sounds.len());
        for sound in sounds {
            let padded = sound.start.saturating_sub(before)..(sound.end + after).min(frames);
            match regions.last_mut() {
                Some(last) if padded.start <= last.end => last.end = last.end.max(padded.end),
                _ => regions.push(padded),
            }
        }
        regions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// Silence with tone bursts at `bursts` (start, length) in milliseconds.
    fn bursts(total_ms: usize, bursts: &[(usize, usize)], level: f32) -> SilenceMap {
        let frames = total_ms * RATE as usize / 1_000;
        let mut left = vec![0.0_f32; frames];
        for &(start, len) in bursts {
            let start = start * RATE as usize / 1_000;
            let end = (start + len * RATE as usize / 1_000).min(frames);
            for (i, sample) in left[start..end].iter_mut().enumerate() {
                *sample = level * (i as f32 * 0.05).sin().signum();
            }
        }
        let right = left.clone();
        SilenceMap::new(RATE, left, right)
    }

    fn ms(frames: usize) -> f64 {
        frames as f64 * 1_000.0 / f64::from(RATE)
    }

    #[test]
    fn keeps_each_burst_with_its_padding() {
        let map = bursts(3_000, &[(500, 300), (1_500, 400)], 0.5);
        let regions = map.regions(SilenceSettings {
            threshold_db: -40.0,
            min_silence_ms: 200.0,
            keep_before_ms: 10.0,
            keep_after_ms: 50.0,
        });
        let as_ms: Vec<(f64, f64)> = regions.iter().map(|r| (ms(r.start), ms(r.end))).collect();
        assert_eq!(as_ms, vec![(490.0, 850.0), (1_490.0, 1_950.0)]);
    }

    #[test]
    fn edges_are_exact_to_the_sample() {
        let frames = RATE as usize;
        let mut left = vec![0.0_f32; frames];
        // One loud sample in the middle of a block, then another later.
        left[10_007] = 0.5;
        left[30_013] = 0.5;
        let map = SilenceMap::new(RATE, left.clone(), left);
        let regions = map.regions(SilenceSettings {
            threshold_db: -20.0,
            min_silence_ms: 100.0,
            keep_before_ms: 0.0,
            keep_after_ms: 0.0,
        });
        assert_eq!(regions, vec![10_007..10_008, 30_013..30_014]);
    }

    #[test]
    fn short_pauses_stay_inside_one_region() {
        let map = bursts(2_000, &[(100, 300), (500, 300)], 0.5);
        let regions = map.regions(SilenceSettings {
            min_silence_ms: 150.0,
            keep_before_ms: 0.0,
            keep_after_ms: 0.0,
            ..SilenceSettings::default()
        });
        assert_eq!(regions.len(), 1, "a 100 ms pause is shorter than 150 ms");
        assert_eq!(ms(regions[0].start), 100.0);
    }

    #[test]
    fn padding_merges_neighbours_and_stops_at_the_clip_edges() {
        let map = bursts(1_000, &[(5, 100), (400, 100), (900, 100)], 0.5);
        let regions = map.regions(SilenceSettings {
            min_silence_ms: 100.0,
            keep_before_ms: 200.0,
            keep_after_ms: 200.0,
            ..SilenceSettings::default()
        });
        assert_eq!(regions, vec![0..RATE as usize]);
    }

    #[test]
    fn threshold_decides_what_is_quiet() {
        let map = bursts(2_000, &[(200, 200), (1_000, 200)], 0.01); // -40 dBFS
        let loud_only = map.regions(SilenceSettings {
            threshold_db: -30.0,
            ..SilenceSettings::default()
        });
        assert!(loud_only.is_empty(), "everything is below -30 dBFS");
        let quiet_too = map.regions(SilenceSettings {
            threshold_db: -50.0,
            ..SilenceSettings::default()
        });
        assert_eq!(quiet_too.len(), 2);
    }

    #[test]
    fn silent_and_empty_audio_have_no_regions() {
        assert!(
            SilenceMap::new(RATE, vec![0.0; 4_800], vec![0.0; 4_800])
                .regions(SilenceSettings::default())
                .is_empty()
        );
        assert!(
            SilenceMap::new(RATE, Vec::new(), Vec::new())
                .regions(SilenceSettings::default())
                .is_empty()
        );
        let nan = SilenceMap::new(RATE, vec![f32::NAN; 480], vec![f32::NAN; 480]);
        assert!(nan.regions(SilenceSettings::default()).is_empty());
    }

    #[test]
    fn either_channel_counts_as_sound() {
        let mut right = vec![0.0_f32; RATE as usize];
        right[24_000..24_480].fill(0.25);
        let map = SilenceMap::new(RATE, vec![0.0; RATE as usize], right);
        let regions = map.regions(SilenceSettings {
            keep_before_ms: 0.0,
            keep_after_ms: 0.0,
            ..SilenceSettings::default()
        });
        assert_eq!(regions, vec![24_000..24_480]);
    }

    #[test]
    fn settings_out_of_range_are_clamped() {
        let wild = SilenceSettings {
            threshold_db: f32::NAN,
            min_silence_ms: 1.0e9,
            keep_before_ms: -5.0,
            keep_after_ms: f32::INFINITY,
        }
        .sanitized();
        assert_eq!(wild.threshold_db, SilenceSettings::default().threshold_db);
        assert_eq!(wild.min_silence_ms, 2_000.0);
        assert_eq!(wild.keep_before_ms, 0.0);
        assert_eq!(wild.keep_after_ms, SilenceSettings::default().keep_after_ms);
    }
}
