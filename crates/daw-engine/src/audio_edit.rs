//! Offline processing for stereo audio clip windows.

use std::fmt;
use std::sync::Arc;

use audio_stretch::{AudioInput, AudioOutput, AudioStretch};
use daw_core::DecodedAudio;

use crate::audio_file::compute_waveform_peaks;

// Match the decoder's 512 MiB stereo PCM limit.
pub const MAX_CLIP_FRAMES: usize = 64 * 1024 * 1024;
// The waveform helper multiplies frame counts by up to 1024 bins.
const MAX_WAVEFORM_FRAMES: usize = usize::MAX / 1024;
const MIN_ANALYSIS_BLOCK: usize = 16;
const MAX_ANALYSIS_BLOCK: usize = 46_080;

/// Edits applied to a decoded clip window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioEdit {
    pub reverse: bool,
    pub normalize: bool,
    pub pitch_semitones: f32,
}

/// Errors raised while preparing or processing an offline clip edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioEditError {
    InvalidSampleRate,
    ZeroFrameCount,
    TooManyFrames,
    InvalidPitch,
    AllocationFailed,
    StretchFailed,
}

impl fmt::Display for AudioEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSampleRate => "cannot edit audio with a zero sample rate",
            Self::ZeroFrameCount => "audio edits require nonempty input and output windows",
            Self::TooManyFrames => "audio edit exceeds the supported frame range",
            Self::InvalidPitch => "audio edit pitch shift is outside the supported range",
            Self::AllocationFailed => "could not allocate the edited audio buffer",
            Self::StretchFailed => "could not stretch the audio edit window",
        })
    }
}

impl std::error::Error for AudioEditError {}

/// Renders a source window into exactly `target_frames` at the source sample rate.
///
/// Frames beyond the source and non-finite samples are treated as silence. Reversal
/// happens before time stretching and pitch shifting. Peak normalization happens
/// afterwards and applies the same gain to both channels. Call this off the audio thread.
pub fn process_audio_window(
    source: &DecodedAudio,
    source_start_frame: usize,
    source_frames: usize,
    target_frames: usize,
    edit: AudioEdit,
) -> Result<Arc<DecodedAudio>, AudioEditError> {
    if source.sample_rate == 0 {
        return Err(AudioEditError::InvalidSampleRate);
    }
    if source_frames == 0 || target_frames == 0 {
        return Err(AudioEditError::ZeroFrameCount);
    }
    if source_frames.max(target_frames) > MAX_CLIP_FRAMES || target_frames > MAX_WAVEFORM_FRAMES {
        return Err(AudioEditError::TooManyFrames);
    }
    let source_end_frame = source_start_frame
        .checked_add(source_frames)
        .ok_or(AudioEditError::TooManyFrames)?;

    let pitch_factor = (f64::from(edit.pitch_semitones) / 12.0).exp2();
    // The stretcher represents spectral bin indices as i32.
    let max_pitch_factor = f64::from(i32::MAX) / (2 * MAX_ANALYSIS_BLOCK) as f64;
    if !pitch_factor.is_normal() || pitch_factor > max_pitch_factor {
        return Err(AudioEditError::InvalidPitch);
    }

    let available = source.frame_count();
    let range = source_start_frame.min(available)..source_end_frame.min(available);
    let input = StereoWindow {
        channels: [&source.left[range.clone()], &source.right[range]],
        frames: source_frames,
        reverse: edit.reverse,
        leading_padding: 0,
    };

    let output = if input.channels[0].is_empty() {
        StereoOutput::zeroed(target_frames)?
    } else if source_frames == target_frames && edit.pitch_semitones == 0.0 {
        let mut output = StereoOutput::zeroed(target_frames)?;
        for channel in 0..2 {
            for frame in 0..target_frames {
                output.set_sample(channel, frame, input.sample(channel, frame));
            }
        }
        output
    } else {
        stretch_window(input, target_frames, source.sample_rate, pitch_factor)?
    };

    let [mut left, mut right] = output.channels;
    if edit.normalize {
        let peak = left
            .iter()
            .chain(&right)
            .map(|v| v.abs())
            .fold(0.0, f32::max);
        if peak > 0.0 {
            for sample in left.iter_mut().chain(&mut right) {
                *sample /= peak;
            }
        }
    }

    let mut peaks = compute_waveform_peaks(&left, &right);
    // The waveform helper sums stereo samples in f32, which can overflow on hot PCM.
    for (minimum, maximum) in &mut peaks {
        *minimum = minimum.clamp(f32::MIN, f32::MAX);
        *maximum = maximum.clamp(f32::MIN, f32::MAX);
    }
    Ok(Arc::new(DecodedAudio {
        sample_rate: source.sample_rate,
        left,
        right,
        peaks,
    }))
}

fn stretch_window(
    mut input: StereoWindow<'_>,
    target_frames: usize,
    sample_rate: u32,
    pitch_factor: f64,
) -> Result<StereoOutput, AudioEditError> {
    let shortest = input.frames.min(target_frames);
    // Signalsmith's default window is 120 ms. Short windows need room for pre-roll.
    let default_block = (f64::from(sample_rate) * 0.12) as usize;
    let block = default_block
        .min(shortest / 2)
        .clamp(MIN_ANALYSIS_BLOCK, MAX_ANALYSIS_BLOCK);

    // Extend both lengths at the same ratio when the minimum analysis block
    // needs more frames. The buffer adapters provide the padding and crop it away.
    let padding_factor = (2 * block).div_ceil(shortest);
    if input.frames.max(target_frames) > MAX_CLIP_FRAMES / padding_factor {
        return Err(AudioEditError::TooManyFrames);
    }
    let input_frames = input.frames * padding_factor;
    let output_frames = target_frames * padding_factor;

    // Center a padded window so the retained audio is away from the pre-roll.
    let leading_padding_factor = padding_factor / 2;
    input.leading_padding = input.frames * leading_padding_factor;
    let mut output = StereoOutput::zeroed(target_frames)?;
    output.leading_padding = target_frames * leading_padding_factor;

    // Use f64 inside the processor so its frame offsets stay precise on long clips.
    let mut stretch = AudioStretch::<f64>::with_seed(1);
    stretch.configure(2, block, block / 4, false);
    stretch.set_transpose_factor(pitch_factor, 0.0);
    if !stretch.exact(&input, input_frames, &mut output, output_frames) {
        return Err(AudioEditError::StretchFailed);
    }
    Ok(output)
}

struct StereoWindow<'a> {
    channels: [&'a [f32]; 2],
    frames: usize,
    reverse: bool,
    leading_padding: usize,
}

impl AudioInput<f64> for StereoWindow<'_> {
    fn channels(&self) -> usize {
        self.channels.len()
    }

    fn sample(&self, channel: usize, index: usize) -> f64 {
        let Some(index) = index.checked_sub(self.leading_padding) else {
            return 0.0;
        };
        if index >= self.frames {
            return 0.0;
        }
        let index = if self.reverse {
            self.frames - 1 - index
        } else {
            index
        };
        let sample = self.channels[channel].get(index).copied().unwrap_or(0.0);
        if sample.is_finite() {
            f64::from(sample)
        } else {
            0.0
        }
    }
}

struct StereoOutput {
    channels: [Vec<f32>; 2],
    leading_padding: usize,
}

impl StereoOutput {
    fn zeroed(frames: usize) -> Result<Self, AudioEditError> {
        let mut channels = [Vec::new(), Vec::new()];
        for samples in &mut channels {
            samples
                .try_reserve_exact(frames)
                .map_err(|_| AudioEditError::AllocationFailed)?;
            samples.resize(frames, 0.0);
        }
        Ok(Self {
            channels,
            leading_padding: 0,
        })
    }
}

impl AudioOutput<f64> for StereoOutput {
    fn channels(&self) -> usize {
        self.channels.len()
    }

    fn sample(&self, channel: usize, index: usize) -> f64 {
        let sample = index
            .checked_sub(self.leading_padding)
            .and_then(|frame| self.channels[channel].get(frame))
            .copied()
            .unwrap_or(0.0);
        f64::from(sample)
    }

    fn set_sample(&mut self, channel: usize, index: usize, value: f64) {
        if let Some(frame) = index.checked_sub(self.leading_padding)
            && let Some(sample) = self.channels[channel].get_mut(frame)
        {
            let limit = f64::from(f32::MAX);
            *sample = if value.is_finite() {
                value.clamp(-limit, limit) as f32
            } else {
                0.0
            };
        }
    }
}

/// Detects transients by high-frequency energy flux: per-hop block energies
/// are differenced, and local flux peaks above a sensitivity-scaled
/// threshold (with a 100 ms refractory) are returned as frame indices.
///
/// `sensitivity` is `0.0..=1.0` (higher = more sensitive).
#[must_use]
pub fn detect_transients(audio: &DecodedAudio, sensitivity: f32) -> Vec<usize> {
    let frames = audio.left.len().min(audio.right.len());
    let sr = audio.sample_rate.max(1) as usize;
    if frames == 0 || sr == 0 {
        return Vec::new();
    }
    // Silence (or DC at/below the noise floor) has no transients; without
    // this guard the flux threshold collapses to 0 and every block matches.
    let peak_sample = audio.left[..frames]
        .iter()
        .chain(audio.right[..frames].iter())
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    if peak_sample <= 1e-6 {
        return Vec::new();
    }
    let hop = 128_usize.min(frames.max(1));
    let n_blocks = frames.div_ceil(hop);
    // Energy flux per block (mono mix, plus a simple first-difference HF emphasis).
    let mut flux: Vec<f32> = Vec::with_capacity(n_blocks);
    let mut prev_energy = 0.0_f32;
    // Seed with the first sample so constant DC reads as zero flux rather
    // than an onset edge at frame 0.
    let mut prev_sample = 0.5 * (audio.left[0] + audio.right[0]);
    for block in 0..n_blocks {
        let start = block * hop;
        let end = ((block + 1) * hop).min(frames);
        let mut energy = 0.0_f32;
        for i in start..end {
            let mono = 0.5 * (audio.left[i] + audio.right[i]);
            let hf = mono - prev_sample;
            prev_sample = mono;
            energy += hf * hf;
        }
        flux.push((energy - prev_energy).max(0.0));
        prev_energy = energy;
    }
    if flux.is_empty() {
        return Vec::new();
    }
    let mean = flux.iter().sum::<f32>() / flux.len() as f32;
    let peak = flux.iter().copied().fold(0.0_f32, f32::max);
    let sens = if sensitivity.is_finite() {
        sensitivity.clamp(0.0, 1.0)
    } else {
        0.5
    };
    // Threshold blends between a multiple of the mean flux and a fraction
    // of the loudest flux, so very sensitive settings still ignore noise.
    let threshold = (mean * (2.0 + 8.0 * (1.0 - sens))).max(peak * (0.5 - 0.4 * sens));
    let refractory_blocks = (sr / 10 / hop).max(1);
    let mut out: Vec<usize> = Vec::new();
    let mut last_block: Option<usize> = None;
    for (i, &f) in flux.iter().enumerate() {
        if f <= threshold {
            continue;
        }
        let is_local_max =
            (i == 0 || f >= flux[i - 1]) && (i + 1 >= flux.len() || f >= flux[i + 1]);
        if is_local_max && last_block.is_none_or(|l| i - l >= refractory_blocks) {
            out.push((i * hop).min(frames - 1));
            last_block = Some(i);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    #[test]
    fn detect_transients_returns_empty_on_silence_and_dc() {
        let silent = DecodedAudio {
            sample_rate: 48_000,
            left: vec![0.0; 48_000],
            right: vec![0.0; 48_000],
            peaks: Vec::new(),
        };
        assert!(detect_transients(&silent, 1.0).is_empty());
        let dc = DecodedAudio {
            sample_rate: 48_000,
            left: vec![0.5; 48_000],
            right: vec![0.5; 48_000],
            peaks: Vec::new(),
        };
        assert!(
            detect_transients(&dc, 1.0).is_empty(),
            "constant DC has no transients"
        );
    }

    #[test]
    fn detect_transients_finds_spaced_impulses() {
        let sr = 48_000usize;
        let mut left = vec![0.0_f32; sr * 3];
        let mut right = vec![0.0_f32; sr * 3];
        for at in [sr / 4, sr / 4 + sr / 2, sr / 4 + sr, sr / 4 + 3 * sr / 2] {
            for i in 0..2000 {
                let env = 0.9 * (1.0 - i as f32 / 2000.0);
                left[at + i] = env * ((i as f32) * 0.7).sin();
                right[at + i] = env * ((i as f32) * 0.7).sin();
            }
        }
        let audio = DecodedAudio {
            sample_rate: sr as u32,
            left,
            right,
            peaks: Vec::new(),
        };
        let hits = detect_transients(&audio, 0.5);
        assert_eq!(hits.len(), 4, "expected 4 transients, got {hits:?}");
        for (hit, expect) in
            hits.iter()
                .zip([sr / 4, sr / 4 + sr / 2, sr / 4 + sr, sr / 4 + 3 * sr / 2])
        {
            assert!(
                (*hit as i64 - expect as i64).abs() < sr as i64 / 20,
                "hit {hit} far from impulse {expect}"
            );
        }
    }

    use super::*;

    const SAMPLE_RATE: u32 = 48_000;

    fn tone(frames: usize, hz: f32) -> DecodedAudio {
        let left: Vec<_> = (0..frames)
            .map(|i| 0.5 * (TAU * hz * i as f32 / SAMPLE_RATE as f32).sin())
            .collect();
        DecodedAudio {
            sample_rate: SAMPLE_RATE,
            right: left.iter().map(|sample| -0.4 * sample).collect(),
            left,
            peaks: Vec::new(),
        }
    }

    fn frequency(samples: &[f32]) -> f32 {
        let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
        let crossings = middle.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0);
        crossings.count() as f32 * SAMPLE_RATE as f32 / middle.len() as f32
    }

    #[test]
    fn stretch_and_pitch_are_independent() {
        let source = tone(36_000, 440.0);
        for (target, pitch, expected_hz) in [
            (48_000, 0.0, 440.0),
            (36_000, 12.0, 880.0),
            (24_000, -12.0, 220.0),
        ] {
            let output = process_audio_window(
                &source,
                0,
                source.frame_count(),
                target,
                AudioEdit {
                    pitch_semitones: pitch,
                    ..AudioEdit::default()
                },
            )
            .unwrap();

            assert_eq!(output.sample_rate, SAMPLE_RATE);
            for channel in [&output.left, &output.right] {
                assert_eq!(channel.len(), target);
                assert!(channel.iter().all(|sample| sample.is_finite()));
                let hz = frequency(channel);
                assert!(
                    (hz - expected_hz).abs() < 8.0,
                    "expected {expected_hz} Hz, got {hz} Hz"
                );
            }
            assert!(
                output
                    .left
                    .iter()
                    .zip(&output.right)
                    .all(|(l, r)| (0.4 * l + r).abs() < 0.01)
            );
            assert!(!output.peaks.is_empty());
        }
    }

    #[test]
    fn time_stretch_at_zero_pitch_preserves_pitch_and_silence() {
        // Pitch-preserving time-stretch (the clip editor's Stretch): at zero
        // pitch shift, a different target length must change the duration
        // without changing frequency, and silence must stay silence.
        let source = tone(36_000, 440.0);
        for target in [18_000, 54_000] {
            let output = process_audio_window(
                &source,
                0,
                source.frame_count(),
                target,
                AudioEdit::default(),
            )
            .unwrap();
            assert_eq!(output.sample_rate, SAMPLE_RATE);
            for channel in [&output.left, &output.right] {
                assert_eq!(channel.len(), target, "exact output frame count");
                assert!(channel.iter().all(|sample| sample.is_finite()));
                let hz = frequency(channel);
                assert!(
                    (hz - 440.0).abs() < 8.0,
                    "target {target}: expected 440 Hz, got {hz} Hz"
                );
            }
        }

        let silence = DecodedAudio {
            sample_rate: SAMPLE_RATE,
            left: vec![0.0; 48_000],
            right: vec![0.0; 48_000],
            peaks: Vec::new(),
        };
        for target in [24_000, 72_000] {
            let output =
                process_audio_window(&silence, 0, 48_000, target, AudioEdit::default()).unwrap();
            assert_eq!(output.left.len(), target);
            assert_eq!(output.right.len(), target);
            assert!(
                output
                    .left
                    .iter()
                    .chain(&output.right)
                    .all(|sample| sample.abs() < 1e-6),
                "silence must stay silence at target {target}"
            );
        }
    }

    #[test]
    fn reverses_the_padded_window_and_normalizes_both_channels_together() {
        let source = DecodedAudio {
            sample_rate: SAMPLE_RATE,
            left: vec![0.9, 0.25, -0.5, f32::NAN, 0.99],
            right: vec![0.7, 0.375, -0.125, f32::INFINITY],
            peaks: vec![(-1.0, 1.0)],
        };
        let output = process_audio_window(
            &source,
            1,
            5,
            5,
            AudioEdit {
                reverse: true,
                normalize: true,
                ..AudioEdit::default()
            },
        )
        .unwrap();

        assert_eq!(output.left, [0.0, 0.0, 0.0, -1.0, 0.5]);
        assert_eq!(output.right, [0.0, 0.0, 0.0, -0.25, 0.75]);
        assert_eq!(
            output.peaks,
            [
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (-0.625, -0.625),
                (0.625, 0.625)
            ]
        );
    }

    #[test]
    fn stretching_keeps_the_silence_in_the_requested_window() {
        let source = tone(8_192, 440.0);
        let output =
            process_audio_window(&source, 4_096, 16_384, 24_576, AudioEdit::default()).unwrap();

        assert_eq!(output.frame_count(), 24_576);
        assert!(output.left[..4_096].iter().any(|sample| sample.abs() > 0.1));
        for channel in [&output.left, &output.right] {
            assert!(channel[20_000..].iter().all(|sample| sample.abs() < 1e-5));
        }
    }

    #[test]
    fn normalization_preserves_balance_for_hot_samples() {
        let source = DecodedAudio {
            sample_rate: SAMPLE_RATE,
            left: vec![f32::MAX],
            right: vec![f32::MAX / 2.0],
            peaks: Vec::new(),
        };
        let edit = AudioEdit {
            normalize: true,
            ..AudioEdit::default()
        };
        let output = process_audio_window(&source, 0, 1, 1, edit).unwrap();
        assert_eq!(output.left, [1.0]);
        assert_eq!(output.right, [0.5]);

        let output = process_audio_window(&source, 0, 1, 1, AudioEdit::default()).unwrap();
        assert_eq!(output.left, source.left);
        assert_eq!(output.right, source.right);
        assert_eq!(output.peaks, [(f32::MAX, f32::MAX)]);
    }

    #[test]
    fn short_clips_still_produce_audio() {
        let source = tone(180, 1_000.0);
        for (start, frames, target, pitch) in [
            (1, 1, 1, 7.0),
            (4, 4, 1, 0.0),
            (5, 7, 13, 7.0),
            (20, 128, 96, 7.0),
        ] {
            let output = process_audio_window(
                &source,
                start,
                frames,
                target,
                AudioEdit {
                    pitch_semitones: pitch,
                    ..AudioEdit::default()
                },
            )
            .unwrap();

            for channel in [&output.left, &output.right] {
                assert_eq!(channel.len(), target);
                assert!(channel.iter().all(|sample| sample.is_finite()));
                assert!(channel.iter().any(|sample| sample.abs() > 0.01));
            }
        }
    }

    #[test]
    fn invalid_requests_return_errors() {
        let mut source = tone(2, 440.0);
        for (start, frames, target, expected) in [
            (0, 0, 1, AudioEditError::ZeroFrameCount),
            (0, 1, 0, AudioEditError::ZeroFrameCount),
            (usize::MAX, 1, 1, AudioEditError::TooManyFrames),
            (0, 1, usize::MAX, AudioEditError::TooManyFrames),
        ] {
            let result = process_audio_window(&source, start, frames, target, AudioEdit::default());
            assert_eq!(result.unwrap_err(), expected);
        }
        let edit = AudioEdit {
            pitch_semitones: f32::NAN,
            ..AudioEdit::default()
        };
        assert_eq!(
            process_audio_window(&source, 0, 2, 2, edit).unwrap_err(),
            AudioEditError::InvalidPitch
        );
        source.sample_rate = 0;
        assert_eq!(
            process_audio_window(&source, 0, 2, 2, AudioEdit::default()).unwrap_err(),
            AudioEditError::InvalidSampleRate
        );
    }
}
