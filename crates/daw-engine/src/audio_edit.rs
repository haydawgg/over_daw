//! Offline processing for stereo audio clip windows.

use std::fmt;
use std::sync::Arc;

use audio_stretch::{AudioInput, AudioOutput, AudioStretch};
use daw_core::DecodedAudio;

use crate::audio_file::compute_waveform_peaks;
use crate::graph::{hermite_at, sinc_at_stereo};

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
        channels: [
            &source.left_slice()[range.clone()],
            &source.right_slice()[range],
        ],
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
    // Hot PCM can hold infinities; keep every peak finite for drawing.
    for (minimum, maximum) in &mut peaks {
        *minimum = minimum.clamp(f32::MIN, f32::MAX);
        *maximum = maximum.clamp(f32::MIN, f32::MAX);
    }
    Ok(Arc::new(DecodedAudio::from_channels(
        source.sample_rate,
        left,
        right,
        peaks,
    )))
}

/// Repitch render: resamples `[source_start, start + frames)` onto
/// `target_frames` with windowed-sinc filtering when speeding up and cubic
/// Hermite interpolation when slowing down. Pitch and duration move
/// together, like varispeed.
pub fn process_audio_window_repitch(
    source: &DecodedAudio,
    source_start_frame: usize,
    source_frames: usize,
    target_frames: usize,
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
    let step = source_frames as f64 / target_frames as f64;
    if !step.is_finite() || step <= 0.0 {
        return Err(AudioEditError::InvalidPitch);
    }
    let mut output = StereoOutput::zeroed(target_frames)?;
    let available = source.frame_count();
    for frame in 0..target_frames {
        let position = source_start_frame as f64 + frame as f64 * step;
        let index = position.floor() as usize;
        // Match direct clip playback: an exhausted recording is silent;
        // do not extrapolate the final sample via a partially in-bounds
        // sinc kernel after the physical source cursor has passed EOF.
        if index >= available {
            continue;
        }
        let frac = (position - index as f64) as f32;
        let (left, right) = if step > 1.0 {
            sinc_at_stereo(source.left_slice(), source.right_slice(), position, step)
        } else {
            (
                hermite_at(source.left_slice(), index, frac),
                hermite_at(source.right_slice(), index, frac),
            )
        };
        output.set_sample(0, frame, f64::from(left));
        output.set_sample(1, frame, f64::from(right));
    }
    let [left, right] = output.channels;
    let peaks = compute_waveform_peaks(&left, &right);
    Ok(Arc::new(DecodedAudio::from_channels(
        source.sample_rate,
        left,
        right,
        peaks,
    )))
}

/// Transient-sliced stretch: detects onsets in the source window, maps each
/// grain to its proportional output position, and plays it at natural speed
/// (or resampled by the pitch factor) with a short fade on the outgoing
/// grain only. Falls back to the spectral path without two transients.
pub fn process_audio_window_beats(
    source: &DecodedAudio,
    source_start_frame: usize,
    source_frames: usize,
    target_frames: usize,
    pitch_semitones: f32,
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
    let available = source.frame_count();
    let start = source_start_frame.min(available);
    let end = source_start_frame
        .checked_add(source_frames)
        .ok_or(AudioEditError::TooManyFrames)?
        .min(available);
    let window = DecodedAudio::from_channels(
        source.sample_rate,
        source.left_slice()[start..end].to_vec(),
        source.right_slice()[start..end].to_vec(),
        Vec::new(),
    );
    let mut onsets = detect_transients(&window, 0.6);
    onsets.retain(|&onset| onset < source_frames);
    onsets.sort_unstable();
    onsets.dedup();
    if onsets.len() < 2 {
        return process_audio_window(
            source,
            source_start_frame,
            source_frames,
            target_frames,
            AudioEdit {
                pitch_semitones,
                ..Default::default()
            },
        );
    }
    if onsets.first().copied() != Some(0) {
        onsets.insert(0, 0);
    }
    if onsets.last().copied() != Some(source_frames) {
        onsets.push(source_frames);
    }

    let pitch = if pitch_semitones.is_finite() {
        pitch_semitones.clamp(-24.0, 24.0)
    } else {
        0.0
    };
    let step = (f64::from(pitch) / 12.0).exp2();
    let tail_fade = ((f64::from(source.sample_rate) * 0.004).round() as usize).max(1);
    let mut output = StereoOutput::zeroed(target_frames)?;
    let scale = target_frames as f64 / source_frames as f64;
    for pair in onsets.windows(2) {
        let (grain_start, grain_end) = (pair[0], pair[1]);
        if grain_end <= grain_start {
            continue;
        }
        let out_start = (grain_start as f64 * scale).round() as usize;
        let out_end = ((grain_end as f64 * scale).round() as usize).min(target_frames);
        let dst_len = out_end.saturating_sub(out_start);
        if dst_len == 0 {
            continue;
        }
        let natural_len = ((grain_end - grain_start) as f64 / step).ceil() as usize;
        // A grain may ring only its natural length: reading past the next
        // transient would pre-echo it, and reading less than the destination
        // span leaves the intended silence instead of smearing grains together.
        // End the outgoing grain before the next attack. Fading the
        // incoming grain would erase impulses on detector block boundaries.
        let copy_len = natural_len.min(dst_len);
        if copy_len == 0 {
            continue;
        }
        let fade = tail_fade.min(copy_len / 2);
        for offset in 0..copy_len {
            let position = grain_start as f64 + offset as f64 * step;
            // `natural_len` bounds the last read strictly before `grain_end`.
            let index = position.floor() as usize;
            if index >= grain_end {
                break;
            }
            let frac = (position - index as f64) as f32;
            let sample_l = hermite_at(window.left_slice(), index, frac);
            let sample_r = hermite_at(window.right_slice(), index, frac);
            let envelope = if copy_len - offset <= fade {
                equal_power_fade((copy_len - offset) as f32 / fade as f32)
            } else {
                1.0
            };
            output.add_sample(0, out_start + offset, f64::from(sample_l * envelope));
            output.add_sample(1, out_start + offset, f64::from(sample_r * envelope));
        }
    }
    let [left, right] = output.channels;
    let peaks = compute_waveform_peaks(&left, &right);
    Ok(Arc::new(DecodedAudio::from_channels(
        source.sample_rate,
        left,
        right,
        peaks,
    )))
}

/// Equal-power fade weight for a position `0..=1`.
fn equal_power_fade(position: f32) -> f32 {
    (position.clamp(0.0, 1.0) * core::f32::consts::FRAC_PI_2).sin()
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

impl StereoOutput {
    /// Adds `value` to an output frame (overlapping crossfades).
    fn add_sample(&mut self, channel: usize, index: usize, value: f64) {
        if let Some(frame) = index.checked_sub(self.leading_padding)
            && let Some(sample) = self.channels[channel].get_mut(frame)
            && value.is_finite()
        {
            let limit = f64::from(f32::MAX);
            *sample = (f64::from(*sample) + value).clamp(-limit, limit) as f32;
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
    detect_transients_in_range(audio, 0..audio.frame_count(), sensitivity)
}

/// Same detector, restricted to a half-open source range. Returned indices are
/// absolute source frames (not offsets from the trim). Excluded audio affects
/// neither the sensitivity threshold nor the 100 ms refractory window.
#[must_use]
pub fn detect_transients_in_range(
    audio: &DecodedAudio,
    range: std::ops::Range<usize>,
    sensitivity: f32,
) -> Vec<usize> {
    let first = range.start;
    let end = range.end.min(audio.frame_count());
    if first >= end {
        return Vec::new();
    }
    let left = &audio.left_slice()[first..end];
    let right = &audio.right_slice()[first..end];
    let frames = left.len();
    let sr = audio.sample_rate.max(1) as usize;
    // Silence (or DC at/below the noise floor) has no transients; without
    // this guard the flux threshold collapses to 0 and every block matches.
    let peak_sample = left
        .iter()
        .chain(right.iter())
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    if peak_sample <= 1e-6 {
        return Vec::new();
    }
    let hop = 128_usize.min(frames.max(1));
    let n_blocks = frames.div_ceil(hop);
    // Compute first-difference energy per ear. A mono downmix would cancel
    // side-channel transients before they could contribute to the flux.
    let mut flux: Vec<f32> = Vec::with_capacity(n_blocks);
    let mut prev_energy = 0.0_f32;
    // Seed with the first sample so constant DC reads as zero flux rather
    // than an onset edge at frame 0.
    let mut previous = [left[0], right[0]];
    for block in 0..n_blocks {
        let start = block * hop;
        let end = ((block + 1) * hop).min(frames);
        let mut energy = 0.0_f32;
        for i in start..end {
            let current = [left[i], right[i]];
            let dl = current[0] - previous[0];
            let dr = current[1] - previous[1];
            previous = current;
            energy += 0.5 * (dl * dl + dr * dr);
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
            out.push(first + (i * hop).min(frames - 1));
            last_block = Some(i);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    fn sine_source(freq: f32, seconds: usize) -> DecodedAudio {
        let rate = 48_000;
        let left: Vec<f32> = (0..rate * seconds)
            .map(|i| (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin() * 0.4)
            .collect();
        DecodedAudio::from_channels(rate as u32, left.clone(), left, Vec::new())
    }

    fn zero_crossings_hz(samples: &[f32], rate: u32) -> f32 {
        let crossings = samples
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        crossings as f32 * rate as f32 / samples.len() as f32
    }

    #[test]
    fn repitch_doubles_frequency_at_plus_twelve_semitones() {
        let source = sine_source(220.0, 1);
        let output = process_audio_window_repitch(&source, 0, 48_000, 24_000).unwrap();
        assert_eq!(output.left_slice().len(), 24_000);
        let hz = zero_crossings_hz(&output.left_slice()[2_000..22_000], 48_000);
        assert!(
            (hz - 440.0).abs() < 20.0,
            "expected ~440 Hz after +12 st repitch, got {hz}"
        );
    }

    #[test]
    fn spectral_pitch_preserves_duration_and_shifts_the_fundamental() {
        let source = sine_source(220.0, 1);
        let output = process_audio_window(
            &source,
            0,
            48_000,
            48_000,
            AudioEdit {
                pitch_semitones: 12.0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(output.left_slice().len(), 48_000);
        let hz = zero_crossings_hz(&output.left_slice()[4_000..44_000], 48_000);
        assert!(
            (hz - 440.0).abs() < 40.0,
            "expected ~440 Hz after +12 st spectral shift, got {hz}"
        );
    }

    #[test]
    fn beats_mode_places_transient_grains_at_stretched_positions() {
        let rate = 48_000usize;
        let mut left = vec![0.0_f32; rate];
        let mut right = vec![0.0_f32; rate];
        for start in [12_000usize, 36_000] {
            for offset in 0..2_000 {
                let value = 0.9 * (1.0 - offset as f32 / 2_000.0);
                left[start + offset] = value;
                right[start + offset] = value;
            }
        }
        let source = DecodedAudio::from_channels(rate as u32, left, right, Vec::new());
        let output = process_audio_window_beats(&source, 0, rate, rate * 2, 0.0).unwrap();
        assert_eq!(output.left_slice().len(), rate * 2);
        let peak_near = |center: usize| {
            output.left_slice()
                [center.saturating_sub(1_000)..(center + 1_000).min(output.left_slice().len())]
                .iter()
                .fold(0.0_f32, |a, &v| a.max(v.abs()))
        };
        assert!(peak_near(24_000) > 0.5, "second onset lands at 2x");
        assert!(peak_near(72_000) > 0.5, "third onset lands at 2x");
        assert!(
            peak_near(50_000) < 0.1,
            "the stretched silence between grains stays silent"
        );
    }

    #[test]
    fn beats_preserves_short_attacks_at_detector_block_boundaries() {
        for offset in [0, 1, 64, 127] {
            let mut pcm = vec![0.; 48000];
            let hits = [8192, 16384, 24576];
            for at in hits {
                pcm[at + offset] = 0.8;
            }
            let source = DecodedAudio::from_channels(48000, pcm.clone(), pcm, vec![]);
            for target in [24000, 72000] {
                let out = process_audio_window_beats(&source, 0, 48000, target, 0.).unwrap();
                for at in hits {
                    assert_eq!(out.left_slice()[at * target / 48000 + offset], 0.8);
                }
            }
        }
    }

    #[test]
    fn beats_speedup_does_not_smear_grain_tails_into_the_next_grain() {
        // Audit #12: `copy_len` kept the full natural grain length on
        // speedup, painting grain 0's tone over grain 1's (silent) span.
        let rate = 48_000usize;
        let mut left = vec![0.0_f32; rate];
        let mut right = vec![0.0_f32; rate];
        for (i, sample) in left.iter_mut().enumerate().skip(12_000).take(24_000) {
            *sample = (TAU * 220.0 * i as f32 / rate as f32).sin() * 0.5;
        }
        // Crisp onsets at 12 000 and 36 000 make the detector pick Beats mode.
        for start in [12_000usize, 36_000] {
            for offset in 0..2_000 {
                left[start + offset] += 0.9 * (1.0 - offset as f32 / 2_000.0);
            }
        }
        right.copy_from_slice(&left);
        let source = DecodedAudio::from_channels(rate as u32, left, right, Vec::new());
        let output = process_audio_window_beats(&source, 0, rate, rate / 2, 0.0).unwrap();
        let smear = output.left_slice()[21_000..23_000]
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(
            smear < 1e-3,
            "grain 1 smeared past its 12 000-frame span: {smear}"
        );
    }

    #[test]
    fn beats_slowdown_does_not_pre_echo_the_next_transient() {
        // Audit #12: extending every grain by the crossfade read 4 ms of the
        // next (still silent) grain, so the following transient appeared early.
        let rate = 48_000usize;
        let mut left = vec![0.0_f32; rate];
        let mut right = vec![0.0_f32; rate];
        for (i, sample) in left.iter_mut().enumerate().skip(12_000).take(24_000) {
            *sample = (TAU * 440.0 * i as f32 / rate as f32).sin() * 0.5;
        }
        for start in [12_000usize, 36_000] {
            for offset in 0..2_000 {
                left[start + offset] += 0.9 * (1.0 - offset as f32 / 2_000.0);
            }
        }
        right.copy_from_slice(&left);
        let source = DecodedAudio::from_channels(rate as u32, left, right, Vec::new());
        let output = process_audio_window_beats(&source, 0, rate, rate * 2, 0.0).unwrap();
        let pre_echo = output.left_slice()[12_050..23_900]
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(
            pre_echo < 1e-3,
            "next transient echoed before its stretched position: {pre_echo}"
        );
    }

    #[test]
    fn detect_transients_returns_empty_on_silence_and_dc() {
        let silent =
            DecodedAudio::from_channels(48_000, vec![0.0; 48_000], vec![0.0; 48_000], Vec::new());
        assert!(detect_transients(&silent, 1.0).is_empty());
        let dc =
            DecodedAudio::from_channels(48_000, vec![0.5; 48_000], vec![0.5; 48_000], Vec::new());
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
        let audio = DecodedAudio::from_channels(sr as u32, left, right, Vec::new());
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

    #[test]
    fn stereo_transients_survive_polarity_and_hard_panning() {
        let rate = 48_000;
        let mut pulse = vec![0.0; rate];
        for start in [4_800, 17_280, 31_680] {
            for i in 0..1_200 {
                pulse[start + i] = (0.31 * i as f32).sin() * (1.0 - i as f32 / 1_200.0);
            }
        }
        let hits = |l: Vec<f32>, r: Vec<f32>| {
            detect_transients(
                &DecodedAudio::from_channels(rate as u32, l, r, vec![]),
                0.55,
            )
        };
        let center = hits(pulse.clone(), pulse.clone());
        assert_eq!(center.len(), 3);
        assert_eq!(
            hits(pulse.clone(), pulse.iter().map(|x| -x).collect()),
            center
        );
        let silent = vec![0.0; rate];
        assert_eq!(hits(silent.clone(), pulse.clone()), center);
        assert_eq!(hits(pulse.clone(), silent), center);

        // A changing stereo image must not hide the middle attack.
        let mut right = pulse.clone();
        for s in &mut right[16_000..20_000] {
            *s = -*s;
        }
        assert_eq!(hits(pulse, right), center);
    }

    use super::*;

    const SAMPLE_RATE: u32 = 48_000;

    fn tone(frames: usize, hz: f32) -> DecodedAudio {
        let left: Vec<_> = (0..frames)
            .map(|i| 0.5 * (TAU * hz * i as f32 / SAMPLE_RATE as f32).sin())
            .collect();
        DecodedAudio::from_channels(
            SAMPLE_RATE,
            left.clone(),
            left.iter().map(|sample| -0.4 * sample).collect(),
            Vec::new(),
        )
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
            for channel in [output.left_slice(), output.right_slice()] {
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
                    .left_slice()
                    .iter()
                    .zip(output.right_slice())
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
            for channel in [output.left_slice(), output.right_slice()] {
                assert_eq!(channel.len(), target, "exact output frame count");
                assert!(channel.iter().all(|sample| sample.is_finite()));
                let hz = frequency(channel);
                assert!(
                    (hz - 440.0).abs() < 8.0,
                    "target {target}: expected 440 Hz, got {hz} Hz"
                );
            }
        }

        let silence = DecodedAudio::from_channels(
            SAMPLE_RATE,
            vec![0.0; 48_000],
            vec![0.0; 48_000],
            Vec::new(),
        );
        for target in [24_000, 72_000] {
            let output =
                process_audio_window(&silence, 0, 48_000, target, AudioEdit::default()).unwrap();
            assert_eq!(output.left_slice().len(), target);
            assert_eq!(output.right_slice().len(), target);
            assert!(
                output
                    .left_slice()
                    .iter()
                    .chain(output.right_slice())
                    .all(|sample| sample.abs() < 1e-6),
                "silence must stay silence at target {target}"
            );
        }
    }

    #[test]
    fn reverses_the_padded_window_and_normalizes_both_channels_together() {
        let source = DecodedAudio::from_channels(
            SAMPLE_RATE,
            vec![0.9, 0.25, -0.5, f32::NAN, 0.99],
            vec![0.7, 0.375, -0.125, f32::INFINITY],
            vec![(-1.0, 1.0)],
        );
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

        assert_eq!(output.left_slice(), [0.0, 0.0, 0.0, -1.0, 0.5]);
        assert_eq!(output.right_slice(), [0.0, 0.0, 0.0, -0.25, 0.75]);
        assert_eq!(
            output.peaks,
            [
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (-1.0, -0.25),
                (0.5, 0.75)
            ]
        );
    }

    #[test]
    fn stretching_keeps_the_silence_in_the_requested_window() {
        let source = tone(8_192, 440.0);
        let output =
            process_audio_window(&source, 4_096, 16_384, 24_576, AudioEdit::default()).unwrap();

        assert_eq!(output.frame_count(), 24_576);
        assert!(
            output.left_slice()[..4_096]
                .iter()
                .any(|sample| sample.abs() > 0.1)
        );
        for channel in [output.left_slice(), output.right_slice()] {
            assert!(channel[20_000..].iter().all(|sample| sample.abs() < 1e-5));
        }
    }

    #[test]
    fn normalization_preserves_balance_for_hot_samples() {
        let source = DecodedAudio::from_channels(
            SAMPLE_RATE,
            vec![f32::MAX],
            vec![f32::MAX / 2.0],
            Vec::new(),
        );
        let edit = AudioEdit {
            normalize: true,
            ..AudioEdit::default()
        };
        let output = process_audio_window(&source, 0, 1, 1, edit).unwrap();
        assert_eq!(output.left_slice(), [1.0]);
        assert_eq!(output.right_slice(), [0.5]);

        let output = process_audio_window(&source, 0, 1, 1, AudioEdit::default()).unwrap();
        assert_eq!(output.left_slice(), source.left_slice());
        assert_eq!(output.right_slice(), source.right_slice());
        assert_eq!(output.peaks, [(f32::MAX / 2.0, f32::MAX)]);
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

            for channel in [output.left_slice(), output.right_slice()] {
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
