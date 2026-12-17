//! Offline audio rendering, BS.1770-4 loudness measurement, FFT spectral
//! balance, and per-track sanity diagnostics for `bounce_and_analyze`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use daw_core::{DecodedAudio, Project};
use daw_engine::fft::fft_magnitudes;
use daw_engine::loudness::LoudnessMeter;
use daw_engine::{
    ExportConfig, ExportOptions, ExportRange, WavFormat, decode_audio_file,
    export_project_to_wav_with_options, export_tracks_to_wav,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

const FFT_SIZE: usize = 4096;
const FFT_HOP: usize = 2048;
const MAX_STEM_ANALYSIS_TRACKS: usize = 16;
const BOUNCE_TIMEOUT_SECS: u64 = 45;
const SILENCE_PEAK_THRESHOLD: f32 = 1e-5;

/// Six-band spectral energy breakdown over an offline bounce.
#[derive(Debug, Clone, Serialize)]
pub struct SpectralBalanceDto {
    pub sub_20_60_hz_pct: f32,
    pub bass_60_250_hz_pct: f32,
    pub low_mid_250_500_hz_pct: f32,
    pub mid_500_2k_hz_pct: f32,
    pub presence_2k_6k_hz_pct: f32,
    pub air_6k_20k_hz_pct: f32,
}

/// Loudness, peak headroom, clipping, and spectral metrics of a rendered mix.
#[derive(Debug, Clone, Serialize)]
pub struct MixAnalysisDto {
    pub sample_rate: u32,
    pub frames: usize,
    pub duration_secs: f64,
    pub peak_amplitude: f32,
    pub peak_dbfs: f32,
    pub rms_dbfs: f32,
    pub crest_factor_db: f32,
    pub clipped: bool,
    pub integrated_lufs: Option<f32>,
    pub short_term_max_lufs: Option<f32>,
    pub momentary_max_lufs: Option<f32>,
    pub spectral_balance: SpectralBalanceDto,
}

/// Per-track bounce analysis to catch silent, muted, or over-hot tracks.
#[derive(Debug, Clone, Serialize)]
pub struct TrackAnalysisDto {
    pub track_id: u64,
    pub name: String,
    pub muted: bool,
    pub has_content: bool,
    pub peak_dbfs: f32,
    pub rms_dbfs: f32,
    pub silent_warning: bool,
}

/// Renders `project` offline and returns loudness, headroom, spectral balance,
/// per-track diagnostics, and the rendered WAV path.
pub fn bounce_and_analyze_project(
    project: &Project,
    project_path: Option<&Path>,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    project
        .validate_loop_budgets()
        .map_err(|err| format!("project cannot be rendered: {err}"))?;

    let range = match args.get("range").and_then(Value::as_str) {
        Some(r) if r.eq_ignore_ascii_case("song") || r.eq_ignore_ascii_case("full") => {
            ExportRange::FullSong
        }
        Some(r) if r.eq_ignore_ascii_case("loop") => ExportRange::LoopRegion,
        Some(other) => {
            return Err(format!(
                "unknown bounce range {other:?}; use \"loop\" or \"song\""
            ));
        }
        None => {
            let lr = project.transport.loop_region;
            if lr.enabled && lr.end_tick > lr.start_tick {
                ExportRange::LoopRegion
            } else {
                ExportRange::FullSong
            }
        }
    };

    let sample_rate = args
        .get("sample_rate")
        .and_then(Value::as_u64)
        .and_then(|r| u32::try_from(r).ok())
        .filter(|r| daw_engine::STANDARD_SAMPLE_RATES.contains(r))
        .unwrap_or(48_000);
    let tail_secs = args
        .get("tail_secs")
        .and_then(Value::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.5)
        .min(30.0);
    let analyze_tracks = args
        .get("analyze_tracks")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let custom_output = args
        .get("output_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let overwrite = args
        .get("overwrite")
        .and_then(Value::as_bool)
        .unwrap_or(custom_output.is_none());
    let format = match args.get("format").and_then(Value::as_str) {
        Some(f) if f.eq_ignore_ascii_case("pcm16") => WavFormat::Pcm16,
        Some(f) if f.eq_ignore_ascii_case("pcm24") => WavFormat::Pcm24,
        Some(f) if f.eq_ignore_ascii_case("float32") => WavFormat::Float32,
        Some(other) => {
            return Err(format!(
                "unknown WAV format {other:?}; use \"float32\", \"pcm24\", or \"pcm16\""
            ));
        }
        None => {
            if custom_output.is_some() {
                WavFormat::Pcm24
            } else {
                WavFormat::Float32
            }
        }
    };

    let wav_path =
        custom_output.unwrap_or_else(|| std::env::temp_dir().join("overdaw-coproducer-bounce.wav"));
    let config = ExportConfig {
        sample_rate,
        format,
        range,
        tail_secs,
        dither: false,
        normalize_target_lufs: None,
        normalize_peak_ceiling_db: None,
        container: None,
        auto_plugin_tail: args
            .get("auto_plugin_tail")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_watchdog = Arc::clone(&cancel);
    let done = Arc::new(AtomicBool::new(false));
    let done_watchdog = Arc::clone(&done);
    std::thread::spawn(move || {
        let step = Duration::from_millis(100);
        let mut elapsed = Duration::ZERO;
        while elapsed < Duration::from_secs(BOUNCE_TIMEOUT_SECS) {
            if done_watchdog.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(step);
            elapsed += step;
        }
        cancel_watchdog.store(true, Ordering::Release);
    });

    let options = ExportOptions {
        overwrite,
        allow_missing_media: true,
        project_path,
        cancel: Some(&cancel),
        ..Default::default()
    };

    let render_res = export_project_to_wav_with_options(project, &wav_path, config, options);
    let summary = match render_res {
        Ok(s) => s,
        Err(err) => {
            done.store(true, Ordering::Release);
            return Err(format!("bounce failed: {err}"));
        }
    };

    let decoded = decode_audio_file(&wav_path).map_err(|err| {
        done.store(true, Ordering::Release);
        format!("failed to decode bounced WAV: {err}")
    })?;
    let mix = analyze_decoded_audio(&decoded, Some(summary.peak_amplitude));

    let mut track_reports = Vec::new();
    if analyze_tracks {
        let stem_dir = tempfile::tempdir().map_err(|err| {
            done.store(true, Ordering::Release);
            format!("failed to create stem analysis directory: {err}")
        })?;
        let stem_cfg = ExportConfig {
            format: WavFormat::Float32,
            ..config
        };
        let stem_opts = ExportOptions {
            overwrite: true,
            allow_missing_media: true,
            project_path,
            cancel: Some(&cancel),
            ..Default::default()
        };
        for track in project
            .tracks
            .iter()
            .filter(|t| !t.is_group() && !t.is_return())
            .take(MAX_STEM_ANALYSIS_TRACKS)
        {
            let has_content = !track.clips.is_empty() || !track.playback_audio_clips().is_empty();
            let stem_path = stem_dir.path().join(format!("track-{}.wav", track.id));
            match export_tracks_to_wav(project, &stem_path, stem_cfg, stem_opts, &[track.id]) {
                Ok(stem_summary) => {
                    if let Ok(stem_audio) = decode_audio_file(&stem_path) {
                        let (peak_amp, rms_amp) = peak_and_rms(&stem_audio);
                        let peak = stem_summary.peak_amplitude.max(peak_amp);
                        let silent_warning =
                            !track.muted && has_content && peak < SILENCE_PEAK_THRESHOLD;
                        track_reports.push(TrackAnalysisDto {
                            track_id: track.id,
                            name: track.name.clone(),
                            muted: track.muted,
                            has_content,
                            peak_dbfs: amp_to_db(peak),
                            rms_dbfs: amp_to_db(rms_amp),
                            silent_warning,
                        });
                    }
                }
                Err(_) => {
                    track_reports.push(TrackAnalysisDto {
                        track_id: track.id,
                        name: track.name.clone(),
                        muted: track.muted,
                        has_content,
                        peak_dbfs: -120.0,
                        rms_dbfs: -120.0,
                        silent_warning: !track.muted && has_content,
                    });
                }
            }
        }
    }
    done.store(true, Ordering::Release);

    let mut diagnostics = Vec::new();
    if mix.clipped {
        diagnostics.push(format!(
            "Master clipped (peak {:.2} dBFS). Lower track levels or mount a Limiter on master.",
            mix.peak_dbfs
        ));
    }
    if mix.peak_amplitude < SILENCE_PEAK_THRESHOLD {
        diagnostics.push(
            "Master output is silent. Verify clips fall inside the rendered range and instruments are producing audio."
                .to_owned(),
        );
    }
    for tr in &track_reports {
        if tr.silent_warning {
            diagnostics.push(format!(
                "Track {:?} (id {}) has clips and is unmuted, but rendered silent (check instrument/SoundFont/notes).",
                tr.name, tr.track_id
            ));
        }
    }

    Ok(json!({
        "wav_path": wav_path.display().to_string(),
        "range": range.label(),
        "latency_capped": summary.latency_capped,
        "mix": mix,
        "tracks": track_reports,
        "diagnostics": diagnostics,
    }))
}

/// Computes loudness, dynamics, and spectral balance from a stereo [`DecodedAudio`].
#[must_use]
pub fn analyze_decoded_audio(audio: &DecodedAudio, summary_peak: Option<f32>) -> MixAnalysisDto {
    let left = audio.left_slice();
    let right = audio.right_slice();
    let frames = left.len().min(right.len());

    let mut meter = LoudnessMeter::new(audio.sample_rate);
    let mut momentary_max = f32::NEG_INFINITY;
    let mut short_term_max = f32::NEG_INFINITY;
    let mut peak = summary_peak.unwrap_or(0.0_f32);
    let mut sum_sq = 0.0_f64;

    for i in 0..frames {
        let l = left[i];
        let r = right[i];
        peak = peak.max(l.abs()).max(r.abs());
        sum_sq += f64::from(l) * f64::from(l) + f64::from(r) * f64::from(r);
        meter.push_frame(l, r);
        let m = meter.momentary_lufs();
        if m.is_finite() {
            momentary_max = momentary_max.max(m);
        }
        let st = meter.short_term_lufs();
        if st.is_finite() {
            short_term_max = short_term_max.max(st);
        }
    }

    let rms = if frames > 0 {
        (sum_sq / (frames as f64 * 2.0)).sqrt() as f32
    } else {
        0.0
    };
    let peak_dbfs = amp_to_db(peak);
    let rms_dbfs = amp_to_db(rms);
    let crest_factor_db = (peak_dbfs - rms_dbfs).max(0.0);

    let to_opt = |v: f32| (v.is_finite() && v > -90.0).then_some((v * 10.0).round() / 10.0);

    MixAnalysisDto {
        sample_rate: audio.sample_rate,
        frames,
        duration_secs: audio.duration_secs(),
        peak_amplitude: peak,
        peak_dbfs: round1(peak_dbfs),
        rms_dbfs: round1(rms_dbfs),
        crest_factor_db: round1(crest_factor_db),
        clipped: peak >= 1.0,
        integrated_lufs: to_opt(meter.integrated_lufs()),
        short_term_max_lufs: to_opt(short_term_max),
        momentary_max_lufs: to_opt(momentary_max),
        spectral_balance: compute_spectral_balance(
            audio.sample_rate,
            &left[..frames],
            &right[..frames],
        ),
    }
}

fn compute_spectral_balance(sample_rate: u32, left: &[f32], right: &[f32]) -> SpectralBalanceDto {
    if left.is_empty() || sample_rate == 0 {
        return SpectralBalanceDto {
            sub_20_60_hz_pct: 0.0,
            bass_60_250_hz_pct: 0.0,
            low_mid_250_500_hz_pct: 0.0,
            mid_500_2k_hz_pct: 0.0,
            presence_2k_6k_hz_pct: 0.0,
            air_6k_20k_hz_pct: 0.0,
        };
    }

    let hann: Vec<f32> = (0..FFT_SIZE)
        .map(|i| {
            let phase = 2.0 * std::f32::consts::PI * i as f32 / FFT_SIZE as f32;
            0.5 * (1.0 - phase.cos())
        })
        .collect();
    let mut window = vec![0.0_f32; FFT_SIZE];
    let mut mags = vec![0.0_f32; FFT_SIZE / 2];
    let mut bands = [0.0_f64; 6];
    let bin_hz = f64::from(sample_rate) / FFT_SIZE as f64;

    let mut pos = 0_usize;
    loop {
        if pos >= left.len() && pos > 0 {
            break;
        }
        for i in 0..FFT_SIZE {
            let sample = left
                .get(pos + i)
                .zip(right.get(pos + i))
                .map_or(0.0, |(l, r)| 0.5 * (*l + *r));
            window[i] = sample * hann[i];
        }
        fft_magnitudes(&window, &mut mags);
        for (bin, &mag) in mags.iter().enumerate().skip(1) {
            let hz = bin as f64 * bin_hz;
            let energy = f64::from(mag) * f64::from(mag);
            let band_idx = if (20.0..60.0).contains(&hz) {
                Some(0)
            } else if (60.0..250.0).contains(&hz) {
                Some(1)
            } else if (250.0..500.0).contains(&hz) {
                Some(2)
            } else if (500.0..2000.0).contains(&hz) {
                Some(3)
            } else if (2000.0..6000.0).contains(&hz) {
                Some(4)
            } else if (6000.0..=20000.0).contains(&hz) {
                Some(5)
            } else {
                None
            };
            if let Some(idx) = band_idx {
                bands[idx] += energy;
            }
        }
        if pos + FFT_SIZE >= left.len() {
            break;
        }
        pos += FFT_HOP;
    }

    let total: f64 = bands.iter().sum();
    let pct = |energy: f64| -> f32 {
        if total > 0.0 {
            round1((energy / total * 100.0) as f32)
        } else {
            0.0
        }
    };

    SpectralBalanceDto {
        sub_20_60_hz_pct: pct(bands[0]),
        bass_60_250_hz_pct: pct(bands[1]),
        low_mid_250_500_hz_pct: pct(bands[2]),
        mid_500_2k_hz_pct: pct(bands[3]),
        presence_2k_6k_hz_pct: pct(bands[4]),
        air_6k_20k_hz_pct: pct(bands[5]),
    }
}

fn peak_and_rms(audio: &DecodedAudio) -> (f32, f32) {
    let left = audio.left_slice();
    let right = audio.right_slice();
    let frames = left.len().min(right.len());
    let mut peak = 0.0_f32;
    let mut sum_sq = 0.0_f64;
    for i in 0..frames {
        let l = left[i];
        let r = right[i];
        peak = peak.max(l.abs()).max(r.abs());
        sum_sq += f64::from(l) * f64::from(l) + f64::from(r) * f64::from(r);
    }
    let rms = if frames > 0 {
        (sum_sq / (frames as f64 * 2.0)).sqrt() as f32
    } else {
        0.0
    };
    (peak, rms)
}

fn amp_to_db(amp: f32) -> f32 {
    if amp <= 1e-6 {
        -120.0
    } else {
        round1(20.0 * amp.log10())
    }
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::call_tool_with_discovery;
    use crate::tools::tests::TestHost;

    #[test]
    fn bounce_and_analyze_renders_beat_and_reports_lufs_and_spectrum() {
        let mut host = TestHost::default();
        let batch = json!({
            "actions": [
                { "tool": "set_tempo_meter_loop", "args": { "bpm": 100.0, "loop_bars": 2, "loop_enabled": true } },
                { "tool": "create_track", "args": { "name": "Kick Kit", "plugin": "drums", "preset": "Punchy 808" } },
                { "tool": "upsert_drum_pattern", "args": { "track": "Kick Kit", "lanes": { "kick": "x...x...x...x...", "snare": "....x.......x..." } } }
            ]
        });
        call_tool_with_discovery(&mut host, "batch", &batch).unwrap();

        let out_dir = tempfile::tempdir().unwrap();
        let wav = out_dir.path().join("beat.wav");
        let args = json!({
            "range": "loop",
            "tail_secs": 0.2,
            "output_path": wav.display().to_string(),
            "analyze_tracks": true
        });
        let report =
            bounce_and_analyze_project(&host.project, None, args.as_object().unwrap()).unwrap();
        assert!(wav.exists());
        let peak = report["mix"]["peak_amplitude"].as_f64().unwrap();
        assert!(peak > 0.05, "expected audible drum bounce, got peak {peak}");

        let tracks = report["tracks"].as_array().unwrap();
        let kit = tracks.iter().find(|t| t["name"] == "Kick Kit").unwrap();
        assert_eq!(kit["silent_warning"], false);
        assert!(kit["peak_dbfs"].as_f64().unwrap() > -30.0);

        let sub = report["mix"]["spectral_balance"]["sub_20_60_hz_pct"]
            .as_f64()
            .unwrap();
        let bass = report["mix"]["spectral_balance"]["bass_60_250_hz_pct"]
            .as_f64()
            .unwrap();
        assert!(sub + bass > 10.0, "808 kick should register low-end energy");
    }
}
