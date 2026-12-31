//! Bounded, in-memory excerpts. Audio never enters an analysis report or a text block.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::Cursor;

pub struct Excerpt {
    stats: Value,
    wav: Vec<u8>,
}

impl Excerpt {
    pub fn capture(audio: &DecodedAudio) -> Result<Self, String> {
        let rate = audio.sample_rate;
        let n = audio.frame_count().min((rate as usize * 6).min(288_000));
        if n == 0 || rate == 0 {
            return Err("No rendered samples".into());
        }
        let mut wav = Cursor::new(Vec::with_capacity(44 + n * 4));
        let mut writer = hound::WavWriter::new(
            &mut wav,
            hound::WavSpec {
                channels: 2,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .map_err(|e| e.to_string())?;
        let hop = (rate as usize / 200).max(1);
        let mut envelope = Vec::new();
        let mut clipped = 0;
        let mut peak = 0f64;
        for start in (0..n).step_by(hop) {
            let end = (start + hop).min(n);
            let mut energy = 0.;
            for i in start..end {
                for x in [audio.left_slice()[i], audio.right_slice()[i]] {
                    if !x.is_finite() {
                        return Err("Non-finite render".into());
                    }
                    peak = peak.max(f64::from(x.abs()));
                    clipped += usize::from(x.abs() > 1.);
                    energy += f64::from(x).powi(2);
                    writer
                        .write_sample((x.clamp(-1., 1.) * 32767.).round() as i16)
                        .map_err(|e| e.to_string())?;
                }
            }
            envelope.push((energy / (2 * (end - start)) as f64).sqrt());
        }
        writer.finalize().map_err(|e| e.to_string())?;
        // Local rising edges at least 6 dB over a decaying envelope, with a
        // 30 ms refractory period. Measure stereo energy before PCM clamping.
        let mut edges = Vec::new();
        let mut attacks = Vec::new();
        let mut floor = 0.0f64;
        let threshold = (peak * 0.01).max(0.0001);
        let mut active = 0;
        for (i, &level) in envelope.iter().enumerate() {
            let ms = (i * hop * 1000) / rate as usize;
            if level >= threshold {
                active += 1;
                if level > floor * 2. && attacks.last().is_none_or(|last| ms >= last + 30) {
                    edges.push(i);
                    attacks.push(ms);
                }
            }
            floor = (floor * 0.9).max(level);
        }
        // Measure each attack only until the next detected edge. A decay
        // through -12 dB is useful on isolated parts, often absent in a mix.
        let mut levels = Vec::new();
        let mut decays = Vec::new();
        for (i, &start) in edges.iter().enumerate() {
            let end = edges.get(i + 1).copied().unwrap_or(envelope.len());
            let segment = &envelope[start..end];
            let (peak_index, &level) = segment
                .iter()
                .take(10)
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap();
            levels.push(20. * level.log10());
            if let Some(len) = segment[peak_index..]
                .iter()
                .position(|v| *v < level * 0.251189)
            {
                decays.push(len * hop * 1000 / rate as usize);
            }
        }
        levels.sort_unstable_by(f64::total_cmp);
        decays.sort_unstable();
        let spread =
            (levels.len() >= 2).then(|| levels[levels.len() * 9 / 10] - levels[levels.len() / 10]);
        let mut gaps: Vec<_> = attacks.windows(2).map(|x| x[1] - x[0]).collect();
        gaps.sort_unstable();
        let stats = json!({"frames":n,"sample_rate":rate,"truncated":n<audio.frame_count(),
            "peak":peak,"clamped_samples":clipped,"active_fraction":active as f64/envelope.len() as f64,
            "attack_level_p90_minus_p10_db":spread,"measured_decays":decays.len(),
            "median_decay_12db_ms":decays.get(decays.len()/2),
            "attack_candidates_ms":attacks,"median_gap_ms":gaps.get(gaps.len()/2),
            "interpretation":"Approximate stereo energy rises relative to excerpt start. Sustains, processing and layered sounds can obscure or add attacks. Activity is time above the energy threshold, not MIDI gate length."});
        Ok(Self {
            stats,
            wav: wav.into_inner(),
        })
    }

    pub fn measurements(&self) -> Value {
        self.stats.clone()
    }

    /// Only the desktop dispatch path with explicit sharing permission calls this.
    pub fn audio_block(&self) -> Value {
        json!({"type":"audio","mimeType":"audio/wav","data":STANDARD.encode(&self.wav)})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stereo_edges_silence_and_pcm_limit() {
        let mut signal = vec![0.; 48000 * 7];
        for start in [4800, 16800] {
            signal[start..start + 480].fill(0.8);
        }
        let audio = DecodedAudio::from_channels(
            48000,
            signal.clone(),
            signal.iter().map(|v| -v).collect(),
            vec![],
        );
        let clip = Excerpt::capture(&audio).unwrap();
        assert_eq!(clip.stats["attack_candidates_ms"], json!([100, 350]));
        assert_eq!(clip.stats["median_gap_ms"], 250);
        assert_eq!(clip.stats["measured_decays"], 2);
        assert_eq!(clip.stats["attack_level_p90_minus_p10_db"], 0.0);
        assert_eq!(clip.stats["truncated"], true);
        let data = STANDARD
            .decode(clip.audio_block()["data"].as_str().unwrap())
            .unwrap();
        let wav = hound::WavReader::new(Cursor::new(data)).unwrap();
        assert_eq!((wav.duration(), wav.spec().channels), (288000, 2));
        let quiet = DecodedAudio::from_channels(44100, vec![0.; 400], vec![0.; 400], vec![]);
        assert_eq!(
            Excerpt::capture(&quiet).unwrap().stats["attack_candidates_ms"],
            json!([])
        );
    }
}
