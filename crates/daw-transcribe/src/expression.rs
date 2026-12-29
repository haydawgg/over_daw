//! Optional cross-check on the final, cleaned note timeline.
use super::{AudioBuffer, MelodicOutput, Result, StemKind, TranscribedNote, check_cancelled};
use daw_core::MidiControlKind::{ControlChange, PitchBend};
use std::sync::atomic::AtomicBool;

pub(super) fn pedal(out: &mut MelodicOutput, ends: &[f64]) {
    // Require two extended releases ringing through another attack.
    let mut spans: Vec<(f64, f64)> = vec![];
    for (i, n) in out.notes.iter().enumerate() {
        let start = ends[i];
        if n.end_secs - start < 0.15 {
            continue;
        }
        let j = out.notes.partition_point(|m| m.start_secs <= start);
        if !out
            .notes
            .get(j)
            .is_some_and(|m| m.start_secs + 0.05 < n.end_secs)
        {
            continue;
        }
        for (m, &end) in out.notes[..i].iter().zip(ends).rev().take(24) {
            let a = start.max(end);
            let b = n.end_secs.min(m.end_secs);
            if n.pitch != m.pitch && b - a >= 0.15 && out.notes[j].start_secs < b {
                spans.push((a, b));
                break;
            }
        }
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut up = -1.;
    for (a, b) in spans {
        if a > up {
            if up >= 0. {
                out.control_events.push((up, ControlChange(64), 0));
            }
            out.control_events.push((a, ControlChange(64), 127));
        }
        up = up.max(b);
    }
    if up >= 0. {
        out.control_events.push((up, ControlChange(64), 0));
    }
    out.control_events.sort_by(|a, b| a.0.total_cmp(&b.0));
}

fn guitar(notes: &mut [TranscribedNote], x: &[f32], rate: f64) {
    let mut last = [None::<usize>; 6];
    let mut hand = 5u8;
    for i in 0..notes.len() {
        let n = notes[i];
        let choice = [40, 45, 50, 55, 59, 64]
            .iter()
            .enumerate()
            .filter_map(|(s, &open)| {
                let fret = n.pitch.checked_sub(open)?;
                let prev = last[s].map(|k| notes[k]);
                if fret > 24
                    || prev.is_some_and(|m| {
                        m.end_secs > n.start_secs + 0.012 || n.start_secs - m.start_secs < 0.04
                    })
                {
                    return None;
                }
                let near = prev.is_some_and(|m| {
                    n.start_secs - m.end_secs <= 0.035
                        && (1..=5).contains(&m.pitch.abs_diff(n.pitch))
                });
                Some((
                    fret.abs_diff(hand) + if near { 0 } else { 5 },
                    s,
                    fret,
                    near,
                ))
            })
            .min();
        let Some((_, s, fret, near)) = choice else {
            notes[i].confidence = Some(n.confidence.unwrap_or(0.5) * 0.6);
            continue;
        };
        if near && let Some(k) = last[s] {
            let energy = |t: f64| {
                let a = (t * rate) as usize;
                x.get(a..a + (rate * 0.012) as usize)
                    .unwrap_or_default()
                    .iter()
                    .map(|v| v * v)
                    .sum::<f32>()
            };
            let before = energy(n.start_secs - 0.015);
            let after = energy(n.start_secs);
            // A connected change without a new pick transient suggests a hammer-on or pull-off.
            if before > 0.0001 && (0.3 * before..1.6 * before).contains(&after) {
                notes[k].end_secs = n.start_secs;
                notes[i].velocity = notes[i]
                    .velocity
                    .min((notes[k].velocity as f32 * 0.9).round() as u8)
                    .max(1);
            }
        }
        if fret != 0 {
            hand = fret
        }
        last[s] = Some(i);
    }
}

pub(crate) const CREPE_MODEL_FILE: &str = "crepe_onnx_tiny.onnx";
pub(crate) const CREPE_MODEL_SHA256: &str =
    "91fc2a0fd10f965dbf7775995daf50e99273caedd7efd00001f23be649da1bc3";

#[cfg(feature = "neural")]
fn crepe(audio: &AudioBuffer, cancel: &AtomicBool) -> Result<Vec<Option<f32>>> {
    use super::{msg, stems};
    let path = stems::ensure_model(
        CREPE_MODEL_FILE,
        "https://huggingface.co/UAI-Software/crepe-onnx/resolve/a2ccd23b44e63c48c645c4039c95210dd1dea4d6/crepe_onnx_tiny.onnx",
        None,
        Some(CREPE_MODEL_SHA256),
        cancel,
        &|_| {},
    )?;
    let mut session = stems::load_onnx_session(&path)?;
    let name = session.inputs()[0].name().to_owned();
    let mut result = vec![];
    // Resample bounded windows with context, keeping frame centers on a global 10 ms grid.
    let rate = audio.sample_rate as usize;
    let frames = (audio.frames() * 100).div_ceil(rate);
    for start in (0..frames).step_by(1000) {
        check_cancelled(cancel)?;
        let base = start.saturating_sub(10);
        let end = (start + 1000).min(frames);
        let window = AudioBuffer::new(
            audio.sample_rate,
            vec![
                audio.channels[0][base * rate / 100..((end + 10) * rate / 100).min(audio.frames())]
                    .to_vec(),
            ],
        );
        let res = super::ingest::resample_with_cancel(&window, 16000, 1, Some(cancel))?;
        let x = &res.channels[0];
        for first in (start..end).step_by(128) {
            check_cancelled(cancel)?;
            let count = (end - first).min(128);
            let mut data = vec![0f32; count * 1024];
            for (i, row) in data.as_chunks_mut::<1024>().0.iter_mut().enumerate() {
                let center = (first + i - base) * 160;
                for (j, v) in row.iter_mut().enumerate() {
                    *v = x
                        .get((center + j).wrapping_sub(512))
                        .copied()
                        .unwrap_or_default();
                }
                let mean = row.iter().sum::<f32>() / 1024.;
                let std = (row.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / 1024.)
                    .sqrt()
                    .max(1e-6);
                for v in row {
                    *v = (*v - mean) / std;
                }
            }
            let input =
                ort::value::TensorRef::from_array_view((vec![count as i64, 1024], data.as_slice()))
                    .map_err(|e| msg(e.to_string()))?;
            let y = session
                .run(ort::inputs![name.as_str()=>input])
                .map_err(|e| msg(e.to_string()))?;
            let (_, scores) = y[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| msg(e.to_string()))?;
            if scores.len() != count * 360 {
                return Err(msg("Unexpected CREPE shape"));
            }
            for row in scores.as_chunks::<360>().0 {
                let (k, &peak) = row
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.total_cmp(b.1))
                    .expect("a CREPE row has 360 bins");
                result.push((peak >= 0.35).then(|| {
                    let bins = k.saturating_sub(4)..(k + 5).min(360);
                    let bin = bins.clone().map(|j| j as f32 * row[j]).sum::<f32>()
                        / row[bins].iter().sum::<f32>();
                    69. + 12. * (10f32 / 440.).log2() + (1997.3794 + 20. * bin) / 100.
                }));
            }
        }
    }
    Ok(result)
}

// Local normalized autocorrelation around the proposed note, with sub-sample interpolation.
fn local(x: &[f32], rate: f32, t: usize, pitch: u8) -> Option<f32> {
    let period = rate / (440. * 2f32.powf((pitch as f32 - 69.) / 12.));
    let len = (period * 3.).max(rate * 0.018) as usize;
    let from = (period * 0.88) as usize;
    let to = (period * 1.13).ceil() as usize;
    let a = (t as f32 * rate / 100.) as usize;
    let start = a.saturating_sub((len + to) / 2);
    let y = x.get(start..start + len + to + 1)?;
    let corr = |lag: usize| {
        let (mut dot, mut power) = (0., 0.);
        for j in (0..len).step_by(3) {
            let (v, w) = (y[j], y[j + lag]);
            dot += v * w;
            power += v * v + w * w;
        }
        2. * dot / (power + 1e-6)
    };
    let (k, peak) = (from..=to)
        .map(|k| (k, corr(k)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    if peak < 0.8 || k == from || k == to {
        return None;
    }
    let (l, r) = (corr(k - 1), corr(k + 1));
    let lag = k as f32 + 0.5 * (r - l) / (2. * peak - l - r).max(1e-8);
    Some(pitch as f32 + 12. * (period / lag).log2())
}

pub(super) fn refine(
    kind: StemKind,
    audio: &AudioBuffer,
    out: &mut MelodicOutput,
    cancel: &AtomicBool,
) -> Result<Option<String>> {
    if out.notes.is_empty() || !matches!(kind, StemKind::Guitar | StemKind::Vocals | StemKind::Bass)
    {
        return Ok(None);
    }
    check_cancelled(cancel)?;
    let x = &audio.channels[0];
    out.notes
        .sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    if kind == StemKind::Guitar {
        guitar(&mut out.notes, x, audio.sample_rate as f64);
    }
    #[cfg(feature = "neural")]
    let (model, warning) = match crepe(audio, cancel) {
        Ok(track) => (Some(track), None),
        Err(e) => {
            check_cancelled(cancel)?;
            (
                None,
                Some(format!(
                    "CREPE unavailable, using local pitch tracking ({e})"
                )),
            )
        }
    };
    #[cfg(not(feature = "neural"))]
    let (model, warning): (Option<Vec<Option<f32>>>, Option<String>) = (None, None);
    let mut events = vec![];
    let mut replaced = vec![];
    let mut previous_end = 0f64;
    for i in 0..out.notes.len() {
        let n = out.notes[i];
        let overlap = n.start_secs < previous_end
            || out
                .notes
                .get(i + 1)
                .is_some_and(|m| m.start_secs < n.end_secs);
        previous_end = previous_end.max(n.end_secs);
        if overlap {
            continue;
        }
        let frames = (n.start_secs * 100.).ceil() as usize..(n.end_secs * 100.).ceil() as usize;
        let mut curve = vec![];
        for j in frames.clone() {
            if j % 100 == 0 {
                check_cancelled(cancel)?;
            }
            let pitch = match &model {
                Some(v) => v.get(j).copied().flatten(),
                None => local(x, audio.sample_rate as f32, j, n.pitch),
            };
            if let Some(p) = pitch {
                curve.push((j, p));
            }
        }
        if curve.len() < 5 || curve.len() * 2 < frames.len() {
            continue;
        }
        let mut pitch = n.pitch;
        for delta in [-12i16, 0, 12] {
            let candidate = i16::from(n.pitch) + delta;
            if !(0..=127).contains(&candidate)
                || (delta != 0 && (kind == StemKind::Guitar || n.confidence.unwrap_or(0.) > 0.65))
            {
                continue;
            }
            if curve
                .iter()
                .filter(|(_, p)| (*p - candidate as f32).abs() < 0.55)
                .count()
                * 4
                >= frames.len() * 3
            {
                pitch = candidate as u8;
                out.notes[i].pitch = pitch;
                out.notes[i].confidence = Some(0.6 + 0.4 * n.confidence.unwrap_or(0.5));
                break;
            }
        }
        let before = events.len();
        let mut last = 0i16;
        for win in curve.windows(3) {
            let (j, p) = win[1];
            if win[2].0 - win[0].0 != 2 {
                if last != 0 {
                    events.push((j as f64 / 100., PitchBend, 0));
                    last = 0;
                }
                continue;
            }
            let d = (win[0].1 + 2. * p + win[2].1) / 4. - pitch as f32;
            let value = if (0.04..=2.).contains(&d.abs()) {
                (d * 4096.).clamp(-8192., 8191.) as i16
            } else {
                0
            };
            if value.abs_diff(last) >= 128 || (value == 0 && last != 0) {
                events.push((j as f64 / 100., PitchBend, value));
                last = value;
            }
        }
        if last != 0 {
            events.push((n.end_secs, PitchBend, 0));
        }
        if events.len() > before {
            replaced.push((n.start_secs, n.end_secs));
        }
    }
    if !events.is_empty() {
        out.control_events.retain(|&(at, kind, value)| {
            if kind != PitchBend {
                return true;
            }
            let i = replaced.partition_point(|&(a, _)| a < at || a == at && value != 0);
            i == 0 || replaced[i - 1].1 < at || (replaced[i - 1].1 == at && value != 0)
        });
        out.control_events.extend(events);
        out.control_events.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    Ok(warning)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn note(pitch: u8, start_secs: f64, end_secs: f64) -> TranscribedNote {
        TranscribedNote {
            pitch,
            start_secs,
            end_secs,
            velocity: 90,
            confidence: Some(0.5),
            pitch_bend: None,
        }
    }
    #[test]
    fn pedal_requires_multiple_tails_and_an_attack() {
        let mut out = MelodicOutput {
            notes: vec![note(60, 0., 0.9), note(67, 0., 0.8), note(64, 0.5, 1.)],
            ..Default::default()
        };
        pedal(&mut out, &[0.3, 0.8, 1.]);
        assert!(out.control_events.is_empty());
        pedal(&mut out, &[0.3, 0.32, 1.]);
        assert_eq!(
            out.control_events,
            vec![(0.32, ControlChange(64), 127), (0.8, ControlChange(64), 0)]
        );
    }
    #[test]
    fn hammer_on_and_pull_off_keep_pick_attacks() {
        let mut notes = [note(45, 0., 0.19), note(47, 0.2, 0.39), note(45, 0.4, 0.6)];
        let mut x = vec![0.1; 600];
        x[400..].fill(0.6);
        guitar(&mut notes, &x, 1000.);
        assert_eq!(notes[0].end_secs, 0.2);
        assert_eq!(notes[1].velocity, 81);
        assert_eq!(notes[2].velocity, 90);
    }
    #[test]
    fn quantization_maps_pitch_curve_and_leaves_cc_alone() {
        let mut controls = [
            (0.055, PitchBend, 180, 0),
            (0.12, ControlChange(64), 127, 42),
            (0.555, PitchBend, 0, 0),
        ];
        let notes = super::super::transcribe::align_with_curves(
            &[note(60, 0.055, 0.555)],
            &daw_core::TempoMap::constant(120.),
            0.,
            1.,
            false,
            &mut controls,
        );
        assert_eq!(controls[0].3, notes[0].2);
        assert_eq!(controls[1].3, 42);
        assert_eq!(controls[2].3, notes[0].2 + notes[0].3);
    }
    #[cfg(not(feature = "neural"))]
    #[test]
    fn continuous_slide_resets_and_skips_chords() {
        let rate = 22050.;
        let x = (0..22050)
            .map(|i| {
                let t = i as f32 / rate;
                (std::f32::consts::TAU * (440. * t + 12. * t * t)).sin()
            })
            .collect();
        let audio = AudioBuffer::new(22050, vec![x]);
        let mut out = MelodicOutput {
            notes: vec![note(69, 0., 1.)],
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        refine(StemKind::Vocals, &audio, &mut out, &cancel).unwrap();
        assert!(out.control_events.iter().any(|e| e.2 > 3000));
        assert_eq!(out.control_events.last(), Some(&(1., PitchBend, 0)));
        out.control_events.clear();
        out.notes.push(note(64, 0.2, 0.6));
        refine(StemKind::Guitar, &audio, &mut out, &cancel).unwrap();
        assert!(out.control_events.is_empty());
        assert_eq!(local(&vec![0.; 22050], rate, 50, 69), None);
    }
}
