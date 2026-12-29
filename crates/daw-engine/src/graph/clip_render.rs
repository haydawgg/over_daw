//! Audio clip rendering: fades, windowed playback and sinc/Hermite interpolation.

use super::*;

/// Fade gain for position `x` in `0..=1` under `curve` (all curves pass through (0,0) and (1,1)).
pub(super) fn eval_fade_curve(x: f32, curve: daw_core::FadeCurve) -> f32 {
    curve.eval(x)
}

/// Mix a bounded arrangement window before track processing, using the
/// playback resampler, clip envelopes and scheduled tempo/loop cycles.
pub fn render_clip_window(
    schedule: AudioClipSchedule,
    track_id: u64,
    tempo_map: &daw_core::TempoMap,
    ticks: std::ops::Range<u64>,
    sample_rate: u32,
) -> Result<daw_core::DecodedAudio, &'static str> {
    let start_sample = tempo_map.tick_to_sample(ticks.start, sample_rate);
    let end_sample = tempo_map.tick_to_sample(ticks.end, sample_rate);
    let frames = end_sample.saturating_sub(start_sample);
    if sample_rate == 0 || frames == 0 || frames > crate::MAX_CLIP_FRAMES as u64 {
        return Err("The clip selection is empty or too long to consolidate");
    }
    let frames = frames as usize;
    let mut left = vec![0.0; frames];
    let mut right = vec![0.0; frames];
    render_track_audio_clips(
        &AudioClips::Legacy(Box::new(schedule)),
        track_id,
        &mut left,
        &mut right,
        frames,
        AudioRenderContext {
            loop_wrapped: false,
            start_sample,
            sample_rate,
            playing: true,
            tempo_map,
            loop_region: daw_core::LoopRegion {
                enabled: false,
                ..Default::default()
            },
        },
    );
    let peaks = crate::audio_file::compute_waveform_peaks(&left, &right);
    Ok(daw_core::DecodedAudio::from_channels(
        sample_rate,
        left,
        right,
        peaks,
    ))
}

pub(super) fn render_track_audio_clips(
    schedule: &AudioClips,
    track_id: u64,
    out_l: &mut [f32],
    out_r: &mut [f32],
    frames: usize,
    ctx: AudioRenderContext<'_>,
) {
    let eng_sr = ctx.sample_rate.max(1);
    let sub_start = ctx.start_sample;
    let sub_end = sub_start.saturating_add(frames as u64);
    let fade_len = ((0.002_f64 * f64::from(eng_sr)).round() as u64).max(1);
    let loop_samples = ctx.loop_samples();

    let mut mix_clip = |clip: &daw_core::ScheduledAudioClip| {
        if clip.gain <= 0.0 {
            return;
        }
        let buf_frames = clip.buffer.frame_count();
        if buf_frames == 0 || clip.buffer.sample_rate == 0 {
            return;
        }

        let clip_start_sample = ctx.tick_to_sample(clip.start_tick);
        let clip_end_sample = ctx.tick_to_sample(clip.end_tick);
        if clip_end_sample <= clip_start_sample {
            return;
        }

        let overlap_start = sub_start.max(clip_start_sample);
        let overlap_end = sub_end.min(clip_end_sample);
        if overlap_end <= overlap_start {
            return;
        }

        let clip_len = clip_end_sample - clip_start_sample;
        let eff_fade = fade_len.min((clip_len / 2).max(1));
        // Playing into the loop start is continuous audio; only a wrap
        // jumps there.
        let loop_start_fade = loop_samples
            .map(|(start, _)| start)
            .filter(|&ls| ctx.loop_wrapped && ls > clip_start_sample && ls < clip_end_sample);
        let loop_end_fade = loop_samples
            .map(|(_, end)| end)
            .filter(|&le| le > clip_start_sample && le <= clip_end_sample);

        let buf_sr_f = f64::from(clip.buffer.sample_rate);
        let playback_rate = if clip.playback_rate.is_finite() && clip.playback_rate > 0.0 {
            clip.playback_rate.clamp(0.125, 8.0)
        } else {
            1.0
        };
        let ratio = (buf_sr_f / f64::from(eng_sr)) * playback_rate;
        let offset_samples = clip.offset_secs.max(0.0) * buf_sr_f;
        let gain = clip.gain;
        // The source/de-click restarts at the slice edge; the user envelope
        // is measured from the original arrangement edges across every repeat.
        let before_zero = |missing: u64| {
            (missing as f64 * 60. * f64::from(eng_sr)
                / (ctx.tempo_map.bpm_at_tick(0) * f64::from(daw_core::PPQ)))
            .round() as u64
        };
        let (in_origin, fade_in, preroll) = if clip.fade_in_ticks > 0 {
            let anchor = clip.start_tick.saturating_sub(clip.fade_in_offset_ticks);
            let start = ctx.tick_to_sample(anchor);
            let missing = clip.fade_in_offset_ticks.saturating_sub(clip.start_tick);
            let preroll = before_zero(missing);
            (
                start,
                ctx.tick_to_sample(
                    anchor.saturating_add(clip.fade_in_ticks.saturating_sub(missing)),
                )
                .saturating_sub(start)
                .saturating_add(preroll),
                preroll,
            )
        } else {
            (0, 0, 0)
        };
        let (out_end, fade_out) = if clip.fade_out_ticks > 0 {
            let anchor = clip.end_tick.saturating_add(clip.fade_out_offset_ticks);
            let end = ctx.tick_to_sample(anchor);
            (
                end,
                end.saturating_sub(ctx.tick_to_sample(anchor.saturating_sub(clip.fade_out_ticks)))
                    .saturating_add(before_zero(clip.fade_out_ticks.saturating_sub(anchor))),
            )
        } else {
            (0, 0)
        };

        let start_idx = (overlap_start - sub_start) as usize;
        let count = (overlap_end - overlap_start) as usize;
        // Resolve the channel slices once per clip: for mapped audio each
        // lookup is a dynamic call, which adds up at every sample.
        let (left, right) = (clip.buffer.left_slice(), clip.buffer.right_slice());

        let clip_start_sample_f =
            ctx.tempo_map.tick_to_seconds(clip.start_tick) * f64::from(eng_sr);
        for k in 0..count {
            let i = start_idx + k;
            let s = overlap_start + (k as u64);
            let src_pos = offset_samples + (s as f64 - clip_start_sample_f) * ratio;
            if !src_pos.is_finite() || src_pos < 0.0 {
                continue;
            }
            let idx0 = src_pos.floor() as usize;
            if idx0 >= buf_frames {
                continue;
            }
            let frac = (src_pos - (idx0 as f64)) as f32;
            // Downsampling decimates without filtering in the Hermite
            // path, folding ultrasonic energy into the audible band;
            // use a windowed sinc there (Hermite stays for step <= 1).
            let (interp_l, interp_r) = if ratio > 1.0 {
                sinc_at_stereo(left, right, src_pos, ratio)
            } else {
                (hermite_at(left, idx0, frac), hermite_at(right, idx0, frac))
            };

            // ~2 ms de-click envelope at clip boundaries and active loop edges.
            let mut env = 1.0_f32;
            let from_start = s - clip_start_sample;
            if from_start < eff_fade && !clip.joins_previous {
                env = env.min((from_start as f32) / (eff_fade as f32));
            }
            let before_end = clip_end_sample - s;
            if before_end <= eff_fade && !clip.joins_next {
                env = env.min(((before_end - 1) as f32) / (eff_fade as f32));
            }
            if let Some(ls) = loop_start_fade
                && s >= ls
            {
                let from_loop = s - ls;
                if from_loop < eff_fade {
                    env = env.min((from_loop as f32) / (eff_fade as f32));
                }
            }
            if let Some(le) = loop_end_fade
                && s < le
            {
                let to_loop = le - s;
                if to_loop <= eff_fade {
                    env = env.min(((to_loop - 1) as f32) / (eff_fade as f32));
                }
            }

            // User fades: shaped curves from the clip edges.
            if fade_in > 0 && (s - in_origin).saturating_add(preroll) < fade_in {
                env *= eval_fade_curve(
                    ((s - in_origin).saturating_add(preroll)) as f32 / fade_in as f32,
                    clip.fade_in_curve,
                );
            }
            if fade_out > 0 && out_end - s <= fade_out {
                env *= eval_fade_curve(
                    (out_end - s).saturating_sub(1) as f32 / fade_out as f32,
                    clip.fade_out_curve,
                );
            }
            let amp = gain * env.clamp(0.0, 1.0);
            out_l[i] += interp_l * amp;
            out_r[i] += interp_r * amp;
        }
    };
    match schedule {
        AudioClips::Legacy(schedule) => {
            schedule
                .clips
                .iter()
                .filter(|clip| clip.track_id == track_id)
                .for_each(mix_clip);
        }
        AudioClips::Prepared(schedule) => {
            // Include the neighboring tick on each side to account for sample rounding.
            let first_tick = ctx
                .tempo_map
                .sample_to_tick_floor(sub_start, eng_sr)
                .saturating_sub(1);
            let last_tick = ctx
                .tempo_map
                .sample_to_tick_floor(sub_end, eng_sr)
                .saturating_add(2);
            schedule.visit(track_id, first_tick, last_tick, &mut mix_clip);
        }
    }
}

/// Windowed-sinc interpolation at `src_pos` (source-sample units) for
/// downsampling by `step > 1.0`: the cutoff scales with the output Nyquist
/// (`0.45 / step` cycles per source sample) and weights are normalized by
/// their sum, so passband gain stays ~unity while energy above output
/// Nyquist is rejected instead of aliasing. Stack-only, allocation-free;
/// taps outside the buffer are skipped (the clip-edge de-click envelope
/// covers the boundary).
#[cfg(test)]
pub(crate) fn sinc_at(samples: &[f32], src_pos: f64, step: f64) -> f32 {
    sinc_at_stereo(samples, samples, src_pos, step).0
}

/// [`sinc_at`] for a stereo pair, sharing one set of filter weights.
///
/// The tap angles form arithmetic progressions, so the sinc numerator
/// `sin(omega*d)` and the Hann window `cos(pi*d/half)` are advanced by
/// complex rotation from one seed each: 6 trig calls per output frame
/// instead of `4 * half` for the naive per-tap `sin`/`cos` on both channels.
#[inline]
pub(super) fn sinc_half_width(step: f64) -> isize {
    (16.0 * (step / 4.0).max(1.0)).ceil().min(64.0) as isize
}

/// Hann-windowed sinc interpolation at `src_pos`; the tap count grows with
/// `step` (see [`sinc_half_width`]).
pub(crate) fn sinc_at_stereo(left: &[f32], right: &[f32], src_pos: f64, step: f64) -> (f32, f32) {
    let half = sinc_half_width(step);
    // Convert cycles/sample to radians/sample exactly once.
    let omega = core::f64::consts::TAU * (0.45 / step.max(1.0));
    let center = src_pos.floor() as isize;
    let first = center - half + 1;
    // Distance from the first tap; each later tap is one sample closer.
    let d_first = src_pos - first as f64;
    let pi = core::f64::consts::PI;
    // sin/cos of omega*d, rotated by -omega per tap.
    let (mut s, mut c) = (omega * d_first).sin_cos();
    let (rot_s, rot_c) = omega.sin_cos();
    // cos/sin of pi*d/half, rotated by -pi/half per tap.
    let (mut ws, mut wc) = (pi * d_first / half as f64).sin_cos();
    let (wrot_s, wrot_c) = (pi / half as f64).sin_cos();
    let len = left.len().min(right.len());
    let mut acc_l = 0.0_f64;
    let mut acc_r = 0.0_f64;
    let mut weight_sum = 0.0_f64;
    for k in 0..(2 * half) {
        let tap = first + k;
        let d = d_first - k as f64;
        if tap >= 0 && (tap as usize) < len && d.abs() < half as f64 {
            let window = 0.5 + 0.5 * wc;
            let x = omega * d;
            let sinc = if x.abs() < 1e-6 { 1.0 } else { s / x };
            let weight = sinc * window;
            acc_l += f64::from(left[tap as usize]) * weight;
            acc_r += f64::from(right[tap as usize]) * weight;
            weight_sum += weight;
        }
        (s, c) = (s * rot_c - c * rot_s, c * rot_c + s * rot_s);
        (ws, wc) = (ws * wrot_c - wc * wrot_s, wc * wrot_c + ws * wrot_s);
    }
    if weight_sum.abs() < 1e-12 {
        (0.0, 0.0)
    } else {
        ((acc_l / weight_sum) as f32, (acc_r / weight_sum) as f32)
    }
}

/// 4-point Catmull-Rom (cubic Hermite) interpolation of `samples` at `index + frac`,
/// treating samples outside the buffer as silence. Much less aliasing than linear
/// interpolation when a clip's sample rate differs from the engine's.
#[inline]
pub(crate) fn hermite_at(samples: &[f32], index: usize, frac: f32) -> f32 {
    let at = |i: Option<usize>| i.and_then(|i| samples.get(i)).copied().unwrap_or(0.0);
    let y1 = at(Some(index));
    if frac == 0.0 {
        return y1;
    }
    let y0 = at(index.checked_sub(1));
    let y2 = at(index.checked_add(1));
    let y3 = at(index.checked_add(2));
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * frac + c2) * frac + c1) * frac + y1
}
