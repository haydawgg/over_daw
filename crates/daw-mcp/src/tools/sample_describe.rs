//! What a sample sounds like, for a model that cannot listen: length, shape,
//! tone, detected pitch, and the BPM/key its filename claims.
use super::*;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime};

/// About 40 s at 48 kHz: one-shots and short loops decode, long stems don't.
const MAX_DESCRIBE_FRAMES: usize = 2_000_000;
const CACHE_LIMIT: usize = 4096;
pub(super) const DEFAULT_DESCRIBE: usize = 12;
pub(super) const MAX_DESCRIBE: usize = 24;

type CacheKey = (PathBuf, Option<SystemTime>, u64);

fn cache() -> &'static Mutex<HashMap<CacheKey, Value>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, Value>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Adds `audio` descriptors to at most `limit` samples, stopping early on
/// cancellation or after a two-second budget. Returns how many were described.
pub(super) fn describe_samples(
    samples: &mut [Value],
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> usize {
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    let mut described = 0;
    for sample in samples.iter_mut().take(limit) {
        if cancelled() || Instant::now() >= deadline {
            break;
        }
        let Some(path) = sample["path"].as_str().map(PathBuf::from) else {
            continue;
        };
        sample["audio"] = describe_path(&path);
        described += 1;
    }
    described
}

fn describe_path(path: &Path) -> Value {
    let meta = std::fs::metadata(path).ok();
    let key = (
        path.to_path_buf(),
        meta.as_ref().and_then(|m| m.modified().ok()),
        meta.as_ref().map_or(0, std::fs::Metadata::len),
    );
    if let Some(hit) = cache().lock().ok().and_then(|c| c.get(&key).cloned()) {
        return hit;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let value = match daw_engine::audio_file::decode_audio_file_limited(path, MAX_DESCRIBE_FRAMES) {
        Ok(audio) => analyze(&audio, name),
        Err(err) if err.to_string().contains("frame limit") => {
            json!({"kind":"long","note":"Longer than about 40 seconds; not analyzed."})
        }
        Err(err) => json!({"error":format!("Could not decode: {err}")}),
    };
    if let Ok(mut c) = cache().lock() {
        if c.len() >= CACHE_LIMIT {
            c.clear();
        }
        c.insert(key, value.clone());
    }
    value
}

fn db(amp: f32) -> f64 {
    if amp <= 1e-9 {
        -120.0
    } else {
        (20.0 * f64::from(amp).log10() * 10.0).round() / 10.0
    }
}

/// Keep stereo energy separate from the mono fold-down used for normal
/// pitch analysis. Opposite-phase channels are not silent stereo audio.
struct StereoProbe {
    mid: Vec<f32>,
    rms: f32,
    mid_rms: f32,
}

impl StereoProbe {
    fn new(left: &[f32], right: &[f32]) -> Self {
        let frames = left.len().min(right.len());
        let mut mid = Vec::with_capacity(frames);
        let (mut energy, mut mid_energy) = (0., 0.);
        for (&l, &r) in left.iter().zip(right) {
            let m = 0.5 * (l + r);
            mid.push(m);
            energy += 0.5 * (f64::from(l).powi(2) + f64::from(r).powi(2));
            mid_energy += f64::from(m).powi(2);
        }
        let n = frames.max(1) as f64;
        Self {
            mid,
            rms: (energy / n).sqrt() as f32,
            mid_rms: (mid_energy / n).sqrt() as f32,
        }
    }

    fn mono_cancellation(&self) -> bool {
        self.rms > 1e-6 && self.mid_rms < self.rms * 0.1
    }

    fn pitch(&self, left: &[f32], right: &[f32], sr: u32, near_peak: bool) -> Option<f64> {
        if self.mono_cancellation() {
            // A near-vanishing fold-down can contain an unrelated residual.
            // Require independent tonal evidence on both channels instead
            // of guessing a pitch from whichever channel is louder.
            let a = pitch_after_peak(left, sr, near_peak)?;
            let b = pitch_after_peak(right, sr, near_peak)?;
            ((a - b).abs() <= 0.25).then_some((a + b) * 0.5)
        } else {
            pitch_after_peak(&self.mid, sr, near_peak)
        }
    }
}

/// Descriptors of decoded audio. `name` supplies filename BPM/key hints.
pub(super) fn analyze(audio: &DecodedAudio, name: &str) -> Value {
    let sr = audio.sample_rate.max(1);
    let (left, right) = (audio.left_slice(), audio.right_slice());
    let frames = left.len().min(right.len());
    let (left, right) = (&left[..frames], &right[..frames]);
    let probe = StereoProbe::new(left, right);
    let duration = frames as f64 / f64::from(sr);
    let (bpm, key) = name_hints(name);
    let lower = name.to_ascii_lowercase();
    let kind = if lower.contains("loop") || bpm.is_some() {
        "loop"
    } else if duration <= 4.0 {
        "one_shot"
    } else {
        "long"
    };
    let mut v = json!({"kind":kind,"duration_secs":(duration * 1000.0).round() / 1000.0});
    if let Some(bpm) = bpm {
        v["name_bpm"] = json!(bpm);
        v["bars_at_name_bpm"] = json!((duration * bpm / 240.0 * 100.0).round() / 100.0);
    }
    if let Some(key) = key {
        v["name_key"] = json!(key);
    }
    if frames == 0 {
        return v;
    }
    // One-millisecond peak envelope.
    let hop = (sr as usize / 1000).max(1);
    let env = left
        .chunks(hop)
        .zip(right.chunks(hop))
        .map(|(l, r)| l.iter().chain(r).fold(0f32, |m, s| m.max(s.abs())))
        .collect::<Vec<_>>();
    let has_non_finite = left.iter().chain(right).any(|s| !s.is_finite());
    if has_non_finite {
        v["non_finite"] = json!(true);
        v["silent"] = json!(false);
        return v;
    }
    let peak = env.iter().copied().fold(0f32, f32::max);
    v["peak_dbfs"] = json!(db(peak));
    v["rms_dbfs"] = json!(db(probe.rms));
    v["mono_fold_down_rms_dbfs"] = json!(db(probe.mid_rms));
    v["mono_cancellation"] = json!(probe.mono_cancellation());
    if peak <= 1e-6 {
        v["silent"] = json!(true);
        return v;
    }
    let onset = env.iter().position(|&e| e >= peak * 0.1).unwrap_or(0);
    let top = env
        .iter()
        .enumerate()
        .skip(onset)
        .find(|(_, e)| **e >= peak * 0.99)
        .map_or(onset, |(i, _)| i);
    let body_end = env.iter().rposition(|&e| e >= peak * 0.1).unwrap_or(top);
    v["attack_ms"] = json!(top - onset);
    v["body_ms"] = json!(body_end.saturating_sub(onset));
    let bands = crate::analysis::compute_spectral_balance(
        sr,
        audio.left_slice(),
        audio.right_slice(),
        Some(24),
    );
    let low = bands.sub_20_60_hz_pct + bands.bass_60_250_hz_pct;
    let high = bands.presence_2k_6k_hz_pct + bands.air_6k_20k_hz_pct;
    v["tone"] = json!(if low >= 70.0 {
        "sub-heavy"
    } else if high >= 40.0 {
        "bright"
    } else if high < 8.0 {
        "dark"
    } else {
        "balanced"
    });
    v["bands_pct"] = json!({"sub":bands.sub_20_60_hz_pct,"bass":bands.bass_60_250_hz_pct,"low_mid":bands.low_mid_250_500_hz_pct,
        "mid":bands.mid_500_2k_hz_pct,"presence":bands.presence_2k_6k_hz_pct,"air":bands.air_6k_20k_hz_pct});
    if let Some(midi) = probe.pitch(left, right, sr, true) {
        v["pitch"] = pitch_json(midi);
    }
    v
}

fn pitch_json(midi: f64) -> Value {
    let nearest = midi.round().clamp(0.0, 127.0);
    let cents = ((midi - nearest) * 100.0).round();
    json!({"note":format_pitch(nearest as u8),"midi":nearest as u8,"cents":cents})
}

/// Fractional MIDI pitch of the selected source interval's sustained part,
/// if tonal. The caller supplies the same frame bounds as pad playback.
pub(super) fn detect_audio_pitch(audio: &DecodedAudio, start: usize, end: usize) -> Option<f64> {
    let sr = audio.sample_rate.max(1);
    let left = audio.left_slice().get(start..end)?;
    let right = audio.right_slice().get(start..end)?;
    StereoProbe::new(left, right).pitch(left, right, sr, false)
}

fn pitch_after_peak(x: &[f32], sr: u32, near_peak: bool) -> Option<f64> {
    let hop = (sr as usize / 1000).max(1);
    let (peak_at, peak) =
        x.iter().enumerate().fold(
            (0, 0f32),
            |(i, m), (j, s)| if s.abs() > m { (j, s.abs()) } else { (i, m) },
        );
    if peak <= 1e-6 {
        return None;
    }
    let peak_at = if near_peak {
        x.iter()
            .position(|s| s.abs() >= peak * 0.99)
            .unwrap_or(peak_at)
    } else {
        peak_at
    };
    let crest = peak_at - peak_at % hop;
    if let Some(after) = x.get(crest + sr as usize / 20..)
        && let Some(midi) = pitch_window(after, sr, peak)
    {
        return Some(midi);
    }
    // A bowed swell or reversed one-shot can peak at its release instead
    // of its attack. Trust the portion before that crest only when two
    // adjacent, non-overlapping windows independently agree. Both are
    // inside the selected pad range; neither can borrow an earlier sample.
    let span = (sr as usize / 9).max(1);
    let start = crest.checked_sub(2 * span)?;
    let a = pitch_window(&x[start..start + span], sr, peak)?;
    let b = pitch_window(&x[start + span..crest], sr, peak)?;
    ((a - b).abs() <= 0.20).then_some((a + b) * 0.5)
}

/// YIN on a bounded analysis window, downsampled to about 12 kHz.
/// Covers roughly 30 Hz to 1 kHz: kicks, 808s, bass and most keys.
fn pitch_window(x: &[f32], sr: u32, peak: f32) -> Option<f64> {
    let factor = (sr / 12_000).max(1) as usize;
    let rate = f64::from(sr) / factor as f64;
    let min_lag = (rate / 1000.0).floor().max(2.0) as usize;
    let max_lag = (rate / 30.0).ceil() as usize;
    let y = x
        .chunks(factor)
        .take(3 * max_lag + 1)
        .map(|c| c.iter().sum::<f32>() / c.len() as f32)
        .collect::<Vec<_>>();
    let window = (max_lag * 2).min(y.len().saturating_sub(max_lag + 1));
    if window < max_lag {
        return None;
    }
    let energy = y[..window].iter().map(|s| s * s).sum::<f32>() / window as f32;
    if energy.sqrt() < peak * 0.02 {
        return None;
    }
    let mut d = vec![0f32; max_lag + 1];
    for (lag, slot) in d.iter_mut().enumerate().skip(1) {
        *slot = (0..window).map(|i| (y[i] - y[i + lag]).powi(2)).sum();
    }
    let mut cmnd = vec![1f32; max_lag + 1];
    let mut running = 0f32;
    for lag in 1..=max_lag {
        running += d[lag];
        cmnd[lag] = if running > 0.0 {
            d[lag] * lag as f32 / running
        } else {
            1.0
        };
    }
    let mut best = (min_lag..=max_lag).find(|&l| cmnd[l] < 0.15);
    if let Some(mut l) = best {
        while l < max_lag && cmnd[l + 1] < cmnd[l] {
            l += 1;
        }
        best = Some(l);
    }
    let lag = best.or_else(|| (min_lag..=max_lag).min_by(|&a, &b| cmnd[a].total_cmp(&cmnd[b])))?;
    if cmnd[lag] > 0.25 {
        return None;
    }
    let refined = if lag > min_lag && lag < max_lag {
        let (a, b, c) = (cmnd[lag - 1], cmnd[lag], cmnd[lag + 1]);
        let denom = a - 2.0 * b + c;
        if denom.abs() > 1e-9 {
            lag as f64 + f64::from(0.5 * (a - c) / denom)
        } else {
            lag as f64
        }
    } else {
        lag as f64
    };
    let hz = rate / refined;
    (20.0..=1200.0)
        .contains(&hz)
        .then(|| 69.0 + 12.0 * (hz / 440.0).log2())
}

/// BPM and key written in a filename, e.g. `dusty_loop_90bpm_Fmin.wav`.
pub(super) fn name_hints(name: &str) -> (Option<f64>, Option<String>) {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let tokens = stem
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '#'))
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>();
    let mut bpm = None;
    for (i, t) in tokens.iter().enumerate() {
        let lower = t.to_ascii_lowercase();
        let number = lower
            .strip_suffix("bpm")
            .or_else(|| lower.strip_prefix("bpm"))
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                (lower == "bpm")
                    .then(|| i.checked_sub(1).map(|j| tokens[j].to_owned()))
                    .flatten()
            });
        if let Some(n) = number.and_then(|n| n.parse::<f64>().ok())
            && (50.0..=220.0).contains(&n)
        {
            bpm = Some(n);
            break;
        }
    }
    let key = tokens.iter().find_map(|t| parse_key_token(t));
    (bpm, key)
}

fn parse_key_token(t: &str) -> Option<String> {
    let mut chars = t.chars();
    let letter = chars.next().filter(|c| matches!(c, 'A'..='G'))?;
    let rest = chars.as_str();
    let (accidental, rest) = match rest.chars().next() {
        Some('#') if !matches!(letter, 'E' | 'B') => ("#", &rest[1..]),
        Some('b') if !matches!(letter, 'C' | 'F') => ("b", &rest[1..]),
        _ => ("", rest),
    };
    let mode = match rest.to_ascii_lowercase().as_str() {
        "m" | "min" | "minor" => " minor",
        "maj" | "major" => " major",
        // A bare letter is too often a variant label ("kick_A").
        "" if !accidental.is_empty() => "",
        _ => return None,
    };
    Some(format!("{letter}{accidental}{mode}"))
}

/// Semitone shift that moves `detected` (fractional MIDI) onto `target`:
/// a note with octave (`F1`) is exact, a bare pitch class (`F`) takes the
/// nearest shift within a tritone.
pub(super) fn tuning_shift(detected: f64, target: &str) -> Result<f64, String> {
    let target = target.trim();
    let has_octave = target.chars().last().is_some_and(|c| c.is_ascii_digit());
    if has_octave {
        let midi = f64::from(parse_pitch(&json!(target))?);
        return Ok(midi - detected);
    }
    let midi = f64::from(parse_pitch(&json!(format!("{target}4")))?);
    let mut shift = (midi - detected).rem_euclid(12.0);
    if shift > 6.0 {
        shift -= 12.0;
    }
    Ok(shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, secs: f32, sr: u32) -> Arc<DecodedAudio> {
        let n = (secs * sr as f32) as usize;
        let samples = (0..n)
            .map(|i| {
                let t = i as f32 / sr as f32;
                (2.0 * std::f32::consts::PI * hz * t).sin() * 0.8 * (-t * 2.0).exp()
            })
            .collect::<Vec<_>>();
        Arc::new(DecodedAudio::from_channels(
            sr,
            samples.clone(),
            samples,
            Vec::new(),
        ))
    }

    #[test]
    fn detects_808_and_key_pitches_and_describes_shape() {
        for (hz, note) in [(43.65, "F1"), (55.0, "A1"), (110.0, "A2"), (261.63, "C4")] {
            let audio = tone(hz, 1.5, 48_000);
            let v = analyze(&audio, "808.wav");
            assert_eq!(v["pitch"]["note"], note, "{hz} Hz: {v}");
            assert!(v["pitch"]["cents"].as_f64().unwrap().abs() <= 10.0, "{v}");
            assert_eq!(v["kind"], "one_shot");
            assert!(v["body_ms"].as_u64().unwrap() > 800, "{v}");
        }
        let low = analyze(&tone(50.0, 1.0, 44_100), "sub.wav");
        assert_eq!(low["tone"], "sub-heavy", "{low}");
        let detected = detect_audio_pitch(&tone(49.0, 1.0, 48_000), 0, 48_000).unwrap();
        // 49 Hz is G1 (MIDI 31): F is two semitones down, F2 ten up.
        assert!((tuning_shift(detected, "F").unwrap() - (-2.0)).abs() < 0.2);
        assert!((tuning_shift(detected, "F2").unwrap() - 10.0).abs() < 0.2);
    }

    #[test]
    fn late_peaking_one_shot_keeps_its_tonic_in_search_and_pad_tuning() {
        let sr = 22_050;
        let n = sr as usize;
        let swell: Vec<_> = (0..n)
            .map(|i| {
                let t = i as f32 / sr as f32;
                t.powi(2) * (t * 146.83238 * std::f32::consts::TAU).sin() * 0.5
            })
            .collect();
        let control: Vec<_> = swell.iter().rev().copied().collect();
        for samples in [&swell, &control] {
            let audio = DecodedAudio::from_channels(sr, samples.clone(), samples.clone(), vec![]);
            let v = analyze(&audio, "reed.wav");
            assert_eq!(v["pitch"]["note"], "D3", "{v}");
            let pitch = detect_audio_pitch(&audio, 0, n).expect("sustained D3 in the chosen pad");
            assert!((pitch - 50.0).abs() < 0.1, "{pitch}");
        }
        let mut impulse = vec![0.; n];
        impulse[n - 1] = 0.8;
        let click = DecodedAudio::from_channels(sr, impulse.clone(), impulse, vec![]);
        assert!(
            detect_audio_pitch(&click, 0, n).is_none(),
            "a final click is not a note"
        );
        // The trim cannot borrow tonal material from an excluded region.
        let pad = DecodedAudio::from_channels(sr, swell.clone(), swell, vec![]);
        assert!(detect_audio_pitch(&pad, n - 1400, n).is_none());
        // A changing release gives two different pitches across the
        // pre-crest windows. Don't choose an arbitrary earlier pitch.
        let mut unsettled = (0..n)
            .map(|i| {
                let hz = if i < n - n / 9 { 110.0 } else { 165.0 };
                (i as f32 * hz * std::f32::consts::TAU / sr as f32).sin() * 0.5
            })
            .collect::<Vec<_>>();
        unsettled[n - 1] = 1.0;
        let changing = DecodedAudio::from_channels(sr, unsettled.clone(), unsettled, vec![]);
        assert!(detect_audio_pitch(&changing, 0, n).is_none());
    }

    #[test]
    fn noise_has_no_pitch_and_silence_is_reported() {
        let mut seed = 1u32;
        let noise = (0..24_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect::<Vec<_>>();
        let audio = DecodedAudio::from_channels(48_000, noise.clone(), noise.clone(), Vec::new());
        let v = analyze(&audio, "hat.wav");
        assert!(v.get("pitch").is_none(), "{v}");
        assert_eq!(v["tone"], "bright", "{v}");
        let side = noise.iter().map(|&v| -v).collect();
        let audio = DecodedAudio::from_channels(48_000, noise, side, Vec::new());
        let v = analyze(&audio, "side noise.wav");
        assert_eq!(v["mono_cancellation"], true);
        assert_ne!(v["silent"], true);
        assert!(v.get("pitch").is_none(), "{v}");
        assert!(detect_audio_pitch(&audio, 0, 24_000).is_none());
        let silent =
            DecodedAudio::from_channels(48_000, vec![0.0; 4800], vec![0.0; 4800], Vec::new());
        assert_eq!(analyze(&silent, "x.wav")["silent"], true);
        let nan = DecodedAudio::from_channels(
            48_000,
            vec![f32::NAN; 480],
            vec![f32::NAN; 480],
            Vec::new(),
        );
        let nan_report = analyze(&nan, "nan.wav");
        assert_eq!(nan_report["non_finite"], true, "{nan_report}");
        assert_eq!(nan_report["silent"], false, "{nan_report}");
    }

    #[test]
    fn filename_hints() {
        assert_eq!(
            name_hints("dusty_loop_90bpm_Fmin.wav"),
            (Some(90.0), Some("F minor".into()))
        );
        assert_eq!(
            name_hints("Keys 120 BPM C#m.flac"),
            (Some(120.0), Some("C# minor".into()))
        );
        assert_eq!(name_hints("808_F#.wav"), (None, Some("F#".into())));
        assert_eq!(
            name_hints("pad-Ebmaj-bpm85.wav"),
            (Some(85.0), Some("Eb major".into()))
        );
        assert_eq!(name_hints("Bass_Am.wav"), (None, Some("A minor".into())));
        assert_eq!(name_hints("kick_A.wav"), (None, None));
        assert_eq!(name_hints("Bass_hit.wav"), (None, None));
        assert_eq!(name_hints("snare 300bpm.wav"), (None, None));
    }
}
