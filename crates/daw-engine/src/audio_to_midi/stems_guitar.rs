//! Optional, user-installed becruily Mel-Band RoFormer guitar checkpoint.
//! See scripts/prepare-guitar.py for provenance, terms and shape conversion.
use super::stems::{file_sha256, onnx_impl::ort_environment};
use super::{AudioBuffer, Result, check_cancelled, model_cache_dir, msg};
use rustfft::{FftPlanner, num_complex::Complex32};
use std::sync::atomic::AtomicBool;

const SIZE: usize = 2048;
const BINS: usize = SIZE / 2 + 1;
const HOP: usize = 441;
const FRAMES: usize = 201;
const SEGMENT: usize = HOP * (FRAMES - 1);
const OVERLAP: usize = SEGMENT / 4;
const HASH: &str = "ebcfc331ccef6550ab31032dc484bec76441477e26d16d28ce84ff14546ddcec";

/// Extract a single guitar track without starting HTDemucs. The model is
/// licensed for noncommercial use unless separately licensed by the author.
pub fn extract_guitar(mix: &AudioBuffer, cancel: &AtomicBool) -> Result<AudioBuffer> {
    check_cancelled(cancel)?;
    if mix.sample_rate != 44100 || mix.channel_count() != 2 || mix.frames() == 0 {
        return Err(msg(
            "Guitar extraction needs nonempty 44.1 kHz stereo audio",
        ));
    }
    let path = model_cache_dir().join("becruily_guitar_2s.onnx");
    if !path.is_file() || file_sha256(&path)? != HASH {
        return Err(msg(format!(
            "Install the noncommercial guitar model with scripts/prepare-guitar.py at {}",
            path.display()
        )));
    }
    // Never load the original 8 s graph. Its attention buffers alone can
    // exhaust memory on a 16 GB computer. Keep CPU allocations per run.
    let error = |e: ort::Error| msg(format!("Guitar model failed: {e}"));
    let options = |e: ort::Error<ort::session::builder::SessionBuilder>| {
        msg(format!("Guitar session options failed: {e}"))
    };
    let mut session = ort::session::Session::builder(ort_environment()?)
        .map_err(error)?
        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
        .map_err(options)?
        .with_memory_pattern(false)
        .map_err(options)?
        .with_intra_threads(4)
        .map_err(options)?
        .with_config_entry("session.disable_prepacking", "1")
        .map_err(options)?
        .commit_from_file(path)
        .map_err(error)?;
    let mut planner = FftPlanner::new();
    let forward = planner.plan_fft_forward(SIZE);
    let inverse = planner.plan_fft_inverse(SIZE);
    let window: Vec<f32> = (0..SIZE)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / SIZE as f32).cos())
        .collect();
    let mut buffer = vec![Complex32::default(); SIZE];
    let mut scratch = vec![
        Complex32::default();
        forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len())
    ];
    let mut input = vec![0.; 4 * BINS * FRAMES];
    let mut output = vec![vec![0.; mix.frames()]; 2];
    let mut norm = vec![0.; SEGMENT + SIZE];
    for frame in 0..FRAMES {
        for (v, w) in norm[frame * HOP..].iter_mut().zip(&window) {
            *v += w * w;
        }
    }
    for start in (0..mix.frames()).step_by(SEGMENT - OVERLAP) {
        check_cancelled(cancel)?;
        let take = SEGMENT.min(mix.frames() - start);
        for (ch, audio) in mix.channels.iter().enumerate() {
            for frame in 0..FRAMES {
                // Centered periodic Hann with reflection at the fixed segment edges.
                for (j, s) in buffer.iter_mut().enumerate() {
                    let i = (frame * HOP + j).abs_diff(SIZE / 2);
                    let i = if i >= SEGMENT { 2 * SEGMENT - 2 - i } else { i };
                    *s = Complex32::new(
                        if i < take {
                            audio[start + i] * window[j]
                        } else {
                            0.
                        },
                        0.,
                    );
                }
                forward.process_with_scratch(&mut buffer, &mut scratch);
                for (k, b) in buffer[..BINS].iter().enumerate() {
                    let idx = (2 * ch * BINS + k) * FRAMES + frame;
                    input[idx] = b.re;
                    input[idx + BINS * FRAMES] = b.im;
                }
            }
        }
        let tensor =
            ort::value::TensorRef::from_array_view(([1, 4, BINS, FRAMES], input.as_slice()))
                .map_err(error)?;
        let result = session
            .run(ort::inputs!["mix_spec"=>tensor])
            .map_err(error)?;
        check_cancelled(cancel)?;
        let (shape, data) = result[0].try_extract_tensor::<f32>().map_err(error)?;
        if shape[..] != [1, 4, BINS as i64, FRAMES as i64] || !data.iter().all(|v| v.is_finite()) {
            return Err(msg("Invalid guitar model output"));
        }
        for (ch, out) in output.iter_mut().enumerate() {
            let mut samples = vec![0.; SEGMENT + SIZE];
            for frame in 0..FRAMES {
                for k in 0..BINS {
                    let idx = (2 * ch * BINS + k) * FRAMES + frame;
                    buffer[k] = Complex32::new(data[idx], data[idx + BINS * FRAMES]);
                    if k > 0 && k < SIZE / 2 {
                        buffer[SIZE - k] = buffer[k].conj();
                    }
                }
                inverse.process_with_scratch(&mut buffer, &mut scratch);
                for (j, b) in buffer.iter().enumerate() {
                    samples[frame * HOP + j] += b.re * window[j];
                }
            }
            for i in 0..take {
                let j = i + SIZE / 2;
                let sample = samples[j] / (SIZE as f32 * norm[j]);
                let fade = if start > 0 && i < OVERLAP {
                    i as f32 / OVERLAP as f32
                } else {
                    1.
                };
                out[start + i] += fade * (sample - out[start + i]);
            }
        }
        if start + take == mix.frames() {
            break;
        }
    }
    Ok(AudioBuffer::new(mix.sample_rate, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_audio_and_cancellation_before_loading_weights() {
        let empty = AudioBuffer::new(44100, vec![vec![]; 2]);
        assert!(extract_guitar(&empty, &AtomicBool::new(false)).is_err());
        assert!(matches!(
            extract_guitar(&empty, &AtomicBool::new(true)),
            Err(crate::audio_to_midi::AudioToMidiError::Cancelled)
        ));
    }

    #[test]
    #[ignore = "requires the separately installed noncommercial guitar model"]
    fn local_guitar_model_preserves_partial_chunk_length() {
        let input: Vec<_> = (0..SEGMENT + 1711)
            .map(|i| (i as f32 * 0.05).sin() * 0.2)
            .collect();
        let mix = AudioBuffer::new(44100, vec![input; 2]);
        let output = extract_guitar(&mix, &AtomicBool::new(false)).unwrap();
        assert_eq!(output.frames(), mix.frames());
        assert_eq!(output.channel_count(), 2);
        assert!(output.channels.iter().flatten().all(|s| s.is_finite()));
    }
}
