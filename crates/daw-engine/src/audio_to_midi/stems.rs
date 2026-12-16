//! Stem separation: a [`StemSeparator`] trait with three implementations.
//!
//! - [`LocalOnnxSeparator`] — HTDemucs ONNX via `ort` (feature `onnx`), with
//!   chunked overlap-add inference so long tracks never need the whole
//!   waveform in one model call. Model weights auto-download into the OS
//!   cache dir (see [`ensure_model_cached`]) on first use. When the `onnx`
//!   feature is off, the model cannot be fetched, or inference fails, it
//!   falls back to the built-in DSP separator so the feature always works.
//! - [`HeuristicSeparator`] — a pure-Rust filter-bank split (sustained low
//!   band → Bass, mid band → Vocals, transient residual → Drums, remainder
//!   → Other). Crude next to HTDemucs, but real and dependency-free.
//! - [`RemoteApiSeparator`] — a stub behind [`SeparatorBackend::Api`] so an
//!   external HTTP stem service can be swapped in without touching DAW code.
//!
//! Model download URLs can be overridden with the `OVERDAW_HTDEMUCS_URL`
//! environment variable (useful for mirrors / redistribution).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use sha2::Digest;

#[cfg(feature = "onnx")]
use super::ingest::SEPARATION_SAMPLE_RATE;
use super::{AudioBuffer, Result, StemKind, check_cancelled, model_cache_dir, msg};

/// Default HTDemucs ONNX export (StemSplitio's MIT-licensed single-file
/// 6-stem build on Hugging Face); override with `OVERDAW_HTDEMUCS_URL` if
/// it ever moves.
pub const HTDEMUCS_MODEL_URL: &str =
    "https://huggingface.co/StemSplitio/htdemucs-6s-onnx/resolve/main/htdemucs_6s.onnx";
/// File name the HTDemucs weights are cached under.
pub const HTDEMUCS_MODEL_FILE: &str = "htdemucs_6s.onnx";
/// SHA-256 of the pinned StemSplitio `htdemucs_6s.onnx`. Corrupt/partial
/// caches are replaced.
pub const HTDEMUCS_MODEL_SHA256: &str =
    "48f8e84945579f8ab340e083339e9221e03785dbe733a52c388200b6d3ca779a";
/// HTDemucs segment length in samples at 44.1 kHz (7.8 s).
pub const HTDEMUCS_SEGMENT_SAMPLES: usize = 343_980;

/// Which separation backend the pipeline should use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SeparatorBackend {
    /// On-device: HTDemucs ONNX when compiled in, built-in DSP otherwise.
    #[default]
    LocalOnnx,
    /// A remote HTTP stem-separation service at `endpoint` (stubbed).
    Api {
        /// POST endpoint of the external service.
        endpoint: String,
    },
}

/// One separated stem: stereo (or mono-duplicated) PCM at the input rate.
#[derive(Debug, Clone)]
pub struct Stem {
    pub kind: StemKind,
    pub audio: AudioBuffer,
}

/// HTDemucs leaves a faint copy of the backing during gaps in a part.
/// A single loud phrase can pass a whole-file silence check, after which
/// the pitch detector normalizes those gaps independently. Compare local
/// stereo energy with the source mix before audition or transcription.
#[cfg(any(feature = "onnx", test))]
fn suppress_gap_bleed(mix: &AudioBuffer, stem: &mut Stem, cancel: &AtomicBool) -> Result<()> {
    if !matches!(stem.kind, StemKind::Vocals | StemKind::Guitar) {
        return Ok(());
    }
    let block = (mix.sample_rate as usize / 25).max(1); // 40 ms
    let frames = mix.frames();
    let energy = |audio: &AudioBuffer, start: usize, end: usize| -> f64 {
        audio
            .channels
            .iter()
            .map(|c| {
                c[start..end]
                    .iter()
                    .map(|&x| f64::from(x).powi(2))
                    .sum::<f64>()
            })
            .sum()
    };
    let mut gains = Vec::with_capacity(frames.div_ceil(block));
    for start in (0..frames).step_by(block) {
        check_cancelled(cancel)?;
        let end = (start + block).min(frames);
        let source = energy(mix, start, end);
        let part = energy(&stem.audio, start, end);
        // Fully open above -36 dB, closed below -48 dB. Use a relative
        // floor so turning the whole recording down doesn't change the gate.
        let gain = if source == 0.0 {
            0.0
        } else {
            ((10.0 * (part / source).log10() + 48.0) / 12.0).clamp(0., 1.) as f32
        };
        gains.push(gain);
    }
    // Open ahead of an attack and hold through brief dips and release
    // tails. Ramp both channels together so stereo placement is unchanged.
    let mut previous = 0.;
    for (i, start) in (0..frames).step_by(block).enumerate() {
        check_cancelled(cancel)?;
        let target = gains[i.saturating_sub(3)..(i + 2).min(gains.len())]
            .iter()
            .copied()
            .fold(0., f32::max);
        if i == 0 {
            previous = target;
        }
        if previous != 1. || target != 1. {
            let end = (start + block).min(frames);
            for channel in &mut stem.audio.channels {
                for (j, x) in channel[start..end].iter_mut().enumerate() {
                    let t = (j + 1) as f32 / (end - start) as f32;
                    *x *= previous + t * (target - previous);
                }
            }
        }
        previous = target;
    }
    Ok(())
}

/// Re-estimate the guitar's share of each frequency from the original mix.
/// Blend a soft ratio mask with the model output so partially separated
/// harmonics can recover without wholly replacing the model's phase.
#[cfg(feature = "onnx")]
fn refine_guitar(mix: &AudioBuffer, guitar: &mut AudioBuffer, cancel: &AtomicBool) -> Result<()> {
    use rustfft::{FftPlanner, num_complex::Complex32};
    const N: usize = 4096;
    const HOP: usize = N / 2;
    let frames = mix.frames();
    let mut planner = FftPlanner::new();
    let forward = planner.plan_fft_forward(N);
    let inverse = planner.plan_fft_inverse(N);
    let mut scratch = vec![
        Complex32::default();
        forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len())
    ];
    let mut source = vec![Complex32::default(); N];
    let mut part = source.clone();
    let mut tail = vec![Complex32::default(); HOP];
    // Sine windows square to complementary Hann weights at 50% overlap.
    let window: Vec<_> = (0..N)
        .map(|j| (std::f32::consts::PI * j as f32 / N as f32).sin())
        .collect();
    for mid in (0..=frames.next_multiple_of(HOP)).step_by(HOP) {
        check_cancelled(cancel)?;
        // Pack left and right into one complex FFT. Read both halves before
        // overwriting the completed hop, including zero padding at both ends.
        for (audio, buf) in [(&*guitar, &mut part), (mix, &mut source)] {
            buf.fill(Complex32::default());
            for i in mid.saturating_sub(HOP)..(mid + HOP).min(frames) {
                let j = i + HOP - mid;
                buf[j] = Complex32::new(audio.channels[0][i], audio.channels[1][i]) * window[j];
            }
            forward.process_with_scratch(buf, &mut scratch);
        }
        for k in 0..=HOP {
            // Conjugate-bin pairs sum to twice the stereo power. Sharing a
            // real mask across the pair keeps the channels independent.
            let mirror = (N - k) % N;
            let power = |x: Complex32, y: Complex32| x.norm_sqr() + y.norm_sqr();
            let g = power(part[k], part[mirror]);
            let rest = power(source[k] - part[k], source[mirror] - part[mirror]);
            let total = power(source[k], source[mirror]);
            let weight = if g > 0. && total > 0. {
                let a = g.cbrt();
                // Compress the power ratio, but limit the mix contribution
                // to twice the estimated amplitude (1.5x after blending).
                (a / (a + rest.cbrt())).min(2. * (g / total).sqrt())
            } else {
                0.
            };
            part[k] = (part[k] + source[k] * weight) * 0.5;
            if mirror != k {
                part[mirror] = (part[mirror] + source[mirror] * weight) * 0.5;
            }
        }
        inverse.process_with_scratch(&mut part, &mut scratch);
        for j in 0..HOP {
            if mid >= HOP && mid - HOP + j < frames {
                let i = mid - HOP + j;
                let sample = (tail[j] + part[j] * window[j]) / N as f32;
                guitar.channels[0][i] = sample.re;
                guitar.channels[1][i] = sample.im;
            }
            tail[j] = part[HOP + j] * window[HOP + j];
        }
    }
    Ok(())
}

/// Separates a 44.1 kHz stereo mix into labeled stems.
///
/// Implementations must honor cooperative cancellation and report progress
/// in `0.0..=1.0` through the callback. They always run on a background
/// worker thread — never on the audio or UI thread.
pub trait StemSeparator: Send + Sync {
    /// Static label describing this separator.
    fn label(&self) -> &'static str;

    /// Label to report after a run (may reflect a fallback that occurred).
    fn effective_label(&self) -> String {
        self.label().to_owned()
    }

    /// Frequency bands overlap, so a single voice can appear on many tracks.
    fn uses_overlapping_bands(&self) -> bool {
        false
    }

    /// Apply playback-only processing after pitch detection. The softer
    /// guitar mask improves waveform fidelity but adds spurious MIDI attacks.
    fn prepare_playback(
        &self,
        _mix: &AudioBuffer,
        _kind: StemKind,
        _audio: &mut AudioBuffer,
        _cancel: &AtomicBool,
    ) -> Result<()> {
        Ok(())
    }

    /// Separates `audio` (44.1 kHz stereo) into the `enabled` stems.
    fn separate(
        &self,
        audio: &AudioBuffer,
        enabled: &[StemKind],
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<Stem>>;
}

/// The failure recorded by [`LocalOnnxSeparator`] when its ONNX attempt did
/// not produce stems, so the UI progress label can say why a fallback ran.
type FallbackNote = Arc<Mutex<Option<String>>>;

/// On-device separator: HTDemucs ONNX when available, DSP fallback always.
#[derive(Default)]
pub struct LocalOnnxSeparator {
    last_note: FallbackNote,
}

impl LocalOnnxSeparator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl StemSeparator for LocalOnnxSeparator {
    fn uses_overlapping_bands(&self) -> bool {
        self.last_note
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }
    fn label(&self) -> &'static str {
        #[cfg(feature = "onnx")]
        {
            "HTDemucs 6-Stem ONNX (local)"
        }
        #[cfg(not(feature = "onnx"))]
        {
            "Built-in DSP stem separation (build with --features onnx for HTDemucs)"
        }
    }

    fn effective_label(&self) -> String {
        let note = self
            .last_note
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match note {
            Some(note) => format!("{} — {}", self.label(), note),
            None => self.label().to_owned(),
        }
    }

    #[cfg(feature = "onnx")]
    fn prepare_playback(
        &self,
        mix: &AudioBuffer,
        kind: StemKind,
        audio: &mut AudioBuffer,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if self
            .last_note
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
        {
            return Ok(());
        }
        OnnxDemucsSeparator::new().prepare_playback(mix, kind, audio, cancel)
    }

    fn separate(
        &self,
        audio: &AudioBuffer,
        enabled: &[StemKind],
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<Stem>> {
        #[cfg(feature = "onnx")]
        {
            match OnnxDemucsSeparator::new().separate(audio, enabled, cancel, progress) {
                Ok(stems) => {
                    // Clear a note from an earlier fallback run.
                    *self
                        .last_note
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                    return Ok(stems);
                }
                Err(super::AudioToMidiError::Cancelled) => {
                    return Err(super::AudioToMidiError::Cancelled);
                }
                Err(err) => {
                    *self
                        .last_note
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(format!(
                        "ONNX unavailable ({err}); built-in DSP fallback used"
                    ));
                }
            }
        }
        #[cfg(not(feature = "onnx"))]
        {
            *self
                .last_note
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some("this build has no ONNX runtime; built-in DSP fallback used".to_owned());
        }
        HeuristicSeparator.separate(audio, enabled, cancel, progress)
    }
}

/// Stub of a remote stem-separation API. The endpoint/config plumbing is in
/// place; actual HTTP exchange awaits a concrete service contract, so runs
/// fail with an actionable message instead of silently producing nothing.
#[derive(Debug, Clone, Default)]
pub struct RemoteApiSeparator {
    /// POST endpoint of the external service.
    pub endpoint: String,
    /// Optional bearer token sent with requests.
    pub api_key: Option<String>,
}

impl RemoteApiSeparator {
    #[must_use]
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: None,
        }
    }
}

impl StemSeparator for RemoteApiSeparator {
    fn label(&self) -> &'static str {
        "Remote API stem separation"
    }

    fn separate(
        &self,
        _audio: &AudioBuffer,
        _enabled: &[StemKind],
        _cancel: &AtomicBool,
        _progress: &dyn Fn(f32),
    ) -> Result<Vec<Stem>> {
        if self.endpoint.trim().is_empty() {
            return Err(msg("remote API selected but no endpoint configured: \
                 enter the stem-separation service URL in the import panel"));
        }
        Err(msg(format!(
            "remote stem API at {} is not implemented yet: \
             use the Local backend, or implement the POST contract in \
             RemoteApiSeparator::separate (daw-engine audio_to_midi::stems)",
            self.endpoint
        )))
    }
}

/// One-pole low-pass filter state.
struct OnePole {
    state: f32,
    coeff: f32,
}

impl OnePole {
    fn new(sample_rate: u32, cutoff_hz: f32) -> Self {
        let coeff = (-2.0 * std::f32::consts::PI * cutoff_hz / sample_rate.max(1) as f32).exp();
        Self { state: 0.0, coeff }
    }

    fn step(&mut self, input: f32) -> f32 {
        self.state = self.coeff * self.state + (1.0 - self.coeff) * input;
        self.state
    }
}

fn lowpass(samples: &[f32], sample_rate: u32, cutoff_hz: f32) -> Vec<f32> {
    let mut filter = OnePole::new(sample_rate, cutoff_hz);
    samples.iter().map(|&s| filter.step(s)).collect()
}

/// Pure-Rust stem separation by filter bank. Mono-oriented (channels are
/// processed independently with matched filters, so stereo stays stereo):
///
/// - `Bass` = twice-lowpassed 150 Hz (sustained sub content),
/// - `Drums` = transient residual: high-passed (above ~700 Hz) audio plus
///   the low band gated by an envelope-rise transient detector,
/// - `Vocals` = 300 Hz–3.4 kHz band,
/// - `Other` = whatever remains of the mix after subtracting the above.
pub struct HeuristicSeparator;

impl StemSeparator for HeuristicSeparator {
    fn uses_overlapping_bands(&self) -> bool {
        true
    }
    fn label(&self) -> &'static str {
        "Built-in DSP stem separation"
    }

    fn separate(
        &self,
        audio: &AudioBuffer,
        enabled: &[StemKind],
        cancel: &AtomicBool,
        progress: &dyn Fn(f32),
    ) -> Result<Vec<Stem>> {
        if audio.sample_rate == 0 || audio.channels.is_empty() {
            return Err(msg("cannot separate audio with no channels"));
        }
        let mut stems = Vec::with_capacity(enabled.len());
        for (index, &kind) in enabled.iter().enumerate() {
            check_cancelled(cancel)?;
            let mut channels = Vec::with_capacity(audio.channels.len());
            for channel in &audio.channels {
                channels.push(heuristic_channel(kind, channel, audio.sample_rate, cancel)?);
            }
            stems.push(Stem {
                kind,
                audio: AudioBuffer::new(audio.sample_rate, channels),
            });
            progress((index + 1) as f32 / enabled.len().max(1) as f32);
        }
        Ok(stems)
    }
}

/// Per-sample gate `0.0..=1.0` that opens while the signal's smoothed
/// envelope is rising fastest. Envelope-based (not hop-energy-based) so a
/// sustained low sine — whose per-hop energy oscillates at its own period —
/// reads as steady and keeps the gate closed.
fn transient_gate(signal: &[f32], sample_rate: u32) -> Vec<f32> {
    let mut envelope = OnePole::new(sample_rate, 30.0);
    let env: Vec<f32> = signal.iter().map(|&s| envelope.step(s.abs())).collect();
    let delay = (sample_rate / 100).max(1) as usize; // 10 ms look-back
    let mut flux = vec![0.0_f32; signal.len()];
    let mut peak = 0.0_f32;
    for (index, slot) in flux.iter_mut().enumerate() {
        let before = if index >= delay {
            env[index - delay]
        } else {
            0.0
        };
        *slot = (env[index] - before).max(0.0);
        peak = peak.max(*slot);
    }
    if peak <= 1e-12 {
        return vec![0.0; signal.len()];
    }
    let mut smoother = OnePole::new(sample_rate, 60.0);
    flux.iter()
        .map(|&value| smoother.step((value / peak).sqrt().min(1.0)))
        .collect()
}

fn heuristic_channel(
    kind: StemKind,
    channel: &[f32],
    sample_rate: u32,
    cancel: &AtomicBool,
) -> Result<Vec<f32>> {
    // Do not allocate unused full-length filter buffers for each stem.
    let filter = |cutoff| {
        check_cancelled(cancel)?;
        Ok::<_, super::AudioToMidiError>(lowpass(channel, sample_rate, cutoff))
    };
    let lp150_twice = if kind != StemKind::Vocals {
        lowpass(&filter(150.)?, sample_rate, 150.)
    } else {
        Vec::new()
    };
    let lp300 = || filter(300.);
    let lp3400 = || filter(3400.);
    let output: Vec<f32> = match kind {
        StemKind::Bass => lp150_twice,
        StemKind::Drums => {
            let gate = transient_gate(&lp150_twice, sample_rate);
            channel
                .iter()
                .zip(filter(700.)?)
                .zip(&lp150_twice)
                .zip(&gate)
                .map(|(((sample, lp700), low), gate)| (sample - lp700) * 0.9 + low * gate * 1.5)
                .collect()
        }
        StemKind::Vocals => lp3400()?
            .iter()
            .zip(lp300()?)
            .map(|(high, low)| high - low)
            .collect(),
        StemKind::Guitar => {
            let band: Vec<f32> = lp3400()?
                .iter()
                .zip(&lp150_twice)
                .map(|(hi, lo)| hi - lo)
                .collect();
            let gate = transient_gate(&band, sample_rate);
            band.iter()
                .zip(&gate)
                .map(|(s, g)| s * (0.45 + 0.55 * g))
                .collect()
        }
        StemKind::Piano => filter(5500.)?
            .iter()
            .zip(&lp150_twice)
            .map(|(hi, lo)| (hi - lo) * 0.85)
            .collect(),
        StemKind::Other => channel
            .iter()
            .zip(&lp150_twice)
            .zip(lp3400()?)
            .zip(lp300()?)
            .map(|(((sample, bass), mid_high), mid_low)| sample - bass - (mid_high - mid_low))
            .collect(),
    };
    Ok(output
        .into_iter()
        .map(|s| s.clamp(-1.5, 1.5) * 0.9)
        .collect())
}

/// Ensures the model at `url` exists in `dir` under `file_name`, downloading
/// it atomically (to a uniquely named `.part` sibling, verified, then
/// renamed) when needed. A partial/interrupted download never leaves a
/// corrupt cache entry, and concurrent downloads cannot delete each other's
/// in-progress file.
pub fn ensure_model_cached<F>(
    dir: &Path,
    file_name: &str,
    _url: &str,
    expected_sha256: Option<&str>,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
    fetch: F,
) -> Result<PathBuf>
where
    F: FnOnce(&Path, &AtomicBool, &dyn Fn(f32)) -> Result<()>,
{
    // file_name must be a single path component: never let a caller escape
    // the cache directory (public API).
    let name_path = Path::new(file_name);
    if name_path.is_absolute()
        || name_path.components().count() != 1
        || file_name.contains(['/', '\\'])
        || file_name == "."
        || file_name == ".."
    {
        return Err(msg(format!(
            "invalid model file name {file_name:?}: expected a plain file name"
        )));
    }
    let dest = dir.join(file_name);
    if model_is_valid(&dest, expected_sha256) {
        progress(1.0);
        return Ok(dest);
    }
    std::fs::create_dir_all(dir)?;
    // Unique partial name: two processes/threads downloading the same model
    // never share (or delete) each other's partial file.
    static PARTIAL_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = PARTIAL_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = dir.join(format!("{file_name}.{}.{nonce}.part", std::process::id()));
    // Guard: any early return removes this download's partial file.
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(partial.clone());

    fetch(&partial, cancel, progress)?;
    check_cancelled(cancel)?;
    let downloaded = std::fs::metadata(&partial).map_or(0, |meta| meta.len());
    if downloaded == 0 {
        return Err(msg(format!("downloaded model {file_name} is empty")));
    }

    if let Some(expected) = expected_sha256.map(normalize_sha256) {
        let actual = file_sha256(&partial)?;
        if actual != expected {
            return Err(msg(format!(
                "downloaded model {file_name} failed its SHA-256 check \
                 (expected {expected}, got {actual}); refusing to use it"
            )));
        }
    }
    // Another writer may have finished first: prefer a valid cache entry.
    if model_is_valid(&dest, expected_sha256) {
        return Ok(dest);
    }
    // Atomic on the same filesystem: readers never see a half-written model.
    // Windows refuses rename-over-existing; drop the (invalid) file first.
    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    std::fs::rename(&partial, &dest)?;
    progress(1.0);
    Ok(dest)
}

/// Whether `path` is a usable cached model: present, non-empty, and (when a
/// digest is pinned) matching it. Case-insensitive with an optional
/// `sha256:` prefix, so published digests in either form work.
fn model_is_valid(path: &Path, expected_sha256: Option<&str>) -> bool {
    if !path.is_file() || std::fs::metadata(path).map_or(0, |meta| meta.len()) == 0 {
        return false;
    }
    let Some(expected) = expected_sha256 else {
        return true;
    };
    let expected = normalize_sha256(expected);
    file_sha256(path).is_ok_and(|actual| actual == expected)
}

/// A published digest in the form [`file_sha256`] returns: trimmed,
/// without a `sha256:` prefix, lowercase hex. The cache check and the
/// fresh-download check must agree, or a valid download is rejected.
fn normalize_sha256(digest: &str) -> String {
    let digest = digest.trim();
    digest
        .strip_prefix("sha256:")
        .unwrap_or(digest)
        .to_ascii_lowercase()
}

/// Downloads `url` to `dest` with `ureq`, streaming so cancellation stays
/// responsive and progress can report bytes received.
fn download_to(url: &str, dest: &Path, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<()> {
    // Bounded connect/read timeouts: a stalled server must not hang the
    // worker (cancellation cannot interrupt a blocked socket read).
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(30))
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|err| msg(format!("could not download {url}: {err}")))?;
    let total: u64 = response
        .header("Content-Length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut reader = response.into_reader();
    let mut file = std::fs::File::create(dest)?;
    let mut buffer = [0_u8; 64 * 1024];
    let mut received: u64 = 0;
    loop {
        check_cancelled(cancel)?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])?;
        received += read as u64;
        if total > 0 {
            progress(0.95 * received as f32 / total as f32);
        }
    }
    file.sync_all()?;
    if total > 0 && received != total {
        return Err(msg(format!(
            "download incomplete: received {received} of {total} bytes"
        )));
    }
    Ok(())
}

/// Downloads (or reuses) a model by name from its official URL into the
/// pipeline cache dir. See [`ensure_model_cached`] for the atomicity rules.
pub fn ensure_model(
    file_name: &str,
    default_url: &str,
    env_override: Option<&str>,
    expected_sha256: Option<&str>,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<PathBuf> {
    let url = env_override
        .and_then(|name| std::env::var(name).ok())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default_url.to_owned());
    let dir = model_cache_dir();
    ensure_model_cached(
        dir.as_path(),
        file_name,
        &url,
        expected_sha256,
        cancel,
        progress,
        |dest, cancel, progress| download_to(&url, dest, cancel, progress),
    )
}

/// SHA-256 hex digest of a file (used for model cache validation).
pub fn file_sha256(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(feature = "onnx")]
pub(super) mod onnx_impl {
    use super::*;
    use std::sync::OnceLock;

    /// HTDemucs ONNX separator with chunked overlap-add inference.
    ///
    /// The StemSplitio export takes a `[1, 2, T]` waveform segment and
    /// returns either one `[1, 4, 2, T]` tensor (Demucs order: drums, bass,
    /// other, vocals) or one tensor per stem; both shapes are handled, as
    /// are per-stem output names. Anything else is an error, and the caller
    /// (`LocalOnnxSeparator`) falls back to the DSP separator.
    #[derive(Default)]
    pub struct OnnxDemucsSeparator;

    impl OnnxDemucsSeparator {
        pub fn new() -> Self {
            Self
        }

        fn load_session(
            &self,
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<ort::session::Session> {
            let path = ensure_model(
                HTDEMUCS_MODEL_FILE,
                HTDEMUCS_MODEL_URL,
                Some("OVERDAW_HTDEMUCS_URL"),
                Some(HTDEMUCS_MODEL_SHA256),
                cancel,
                &|frac| progress(frac * 0.3),
            )?;
            load_onnx_session(&path)
        }
    }

    /// The process-wide ONNX Runtime environment. ONNX Runtime permits only
    /// one environment per process, so sessions for HTDemucs and Basic Pitch
    /// must share it; creating a second one makes every later session fail.
    pub(in crate::audio_to_midi) fn ort_environment()
    -> Result<&'static ort::environment::Environment> {
        static ENV: OnceLock<std::result::Result<ort::environment::Environment, String>> =
            OnceLock::new();
        ENV.get_or_init(|| {
            ort::init()
                .with_name("overdaw-audio-to-midi")
                .build()
                .map_err(|err| err.to_string())
        })
        .as_ref()
        .map_err(|err| msg(format!("ONNX Runtime init failed: {err}")))
    }

    /// Builds a session on the best available execution provider.
    ///
    /// Provider probing happens ONCE per process (the winner — and failures
    /// before it — are cached), so a machine without the preferred EP does
    /// not pay a failed `commit_from_file` per model per stem.
    /// `OVERDAW_ONNX_PROVIDER=cpu|cuda|directml|coreml|rocm|migraphx`
    /// overrides the choice at runtime.
    #[allow(
        clippy::vec_init_then_push,
        reason = "provider trials are cfg-gated per platform/EP"
    )]
    pub fn load_onnx_session(path: &Path) -> Result<ort::session::Session> {
        use ort::ep::CPU;
        let env = ort_environment()?;
        let cpu = || CPU::default().with_arena_allocator(true).build();
        let build =
            |providers: Vec<ort::ep::ExecutionProviderDispatch>| -> Result<ort::session::Session> {
                let builder = ort::session::Session::builder(env)
                    .map_err(|err| msg(format!("ONNX session builder failed: {err}")))?;
                let mut builder = builder
                    .with_execution_providers(providers)
                    .map_err(|err| msg(format!("ONNX session options failed: {err}")))?;
                builder = builder
                    .with_intra_op_spinning(false)
                    .map_err(|err| msg(format!("ONNX session options failed: {err}")))?;
                builder.commit_from_file(path).map_err(|err| {
                    msg(format!(
                        "could not load ONNX model {}: {err}",
                        path.display()
                    ))
                })
            };

        // `mut` is only used when a GPU execution-provider feature pushes a
        // trial; the plain `onnx` build has none.
        #[allow(clippy::type_complexity, unused_mut)]
        let mut trials: Vec<(&str, Box<dyn Fn() -> ort::ep::ExecutionProviderDispatch>)> =
            Vec::new();
        #[cfg(feature = "cuda")]
        trials.push(("cuda", Box::new(|| ort::ep::CUDA::default().build())));
        #[cfg(all(feature = "directml", target_os = "windows"))]
        trials.push((
            "directml",
            Box::new(|| ort::ep::DirectML::default().build()),
        ));
        #[cfg(all(feature = "coreml", target_os = "macos"))]
        trials.push(("coreml", Box::new(|| ort::ep::CoreML::default().build())));
        #[cfg(all(feature = "rocm", target_os = "linux"))]
        trials.push(("rocm", Box::new(|| ort::ep::ROCm::default().build())));
        #[cfg(all(feature = "migraphx", target_os = "linux"))]
        trials.push((
            "migraphx",
            Box::new(|| ort::ep::MIGraphX::default().build()),
        ));

        let override_name = std::env::var("OVERDAW_ONNX_PROVIDER")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty());
        if override_name.as_deref() == Some("cpu") {
            return build(vec![cpu()]);
        }

        static PROVIDER_CACHE: OnceLock<std::sync::Mutex<Option<usize>>> = OnceLock::new();
        let cache = PROVIDER_CACHE.get_or_init(|| std::sync::Mutex::new(None));
        // An explicit override always scans from the first trial (the
        // cached winner may sit later in the list than the wanted EP).
        let start_idx = if override_name.is_some() {
            0
        } else {
            cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .unwrap_or(0)
                .min(trials.len().saturating_sub(1))
        };

        for (idx, (name, make)) in trials.iter().enumerate().skip(start_idx) {
            if let Some(want) = &override_name
                && want != name
            {
                continue;
            }
            match build(vec![make(), cpu()]) {
                Ok(session) => {
                    *cache.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(idx);
                    return Ok(session);
                }
                Err(err) => {
                    eprintln!("overdaw: {name} EP unavailable ({err}); trying next provider");
                }
            }
        }
        build(vec![cpu()])
    }

    fn demucs_slot(kind: StemKind) -> usize {
        match kind {
            StemKind::Drums => 0,
            StemKind::Bass => 1,
            StemKind::Other => 2,
            StemKind::Vocals => 3,
            StemKind::Guitar => 4,
            StemKind::Piano => 5,
        }
    }

    impl StemSeparator for OnnxDemucsSeparator {
        fn label(&self) -> &'static str {
            "HTDemucs 6-Stem ONNX (local)"
        }

        fn prepare_playback(
            &self,
            mix: &AudioBuffer,
            kind: StemKind,
            audio: &mut AudioBuffer,
            cancel: &AtomicBool,
        ) -> Result<()> {
            if kind == StemKind::Guitar {
                if mix.frames() != audio.frames()
                    || mix.channel_count() != 2
                    || audio.channel_count() != 2
                    || mix.sample_rate != audio.sample_rate
                {
                    return Err(msg("Guitar playback requires aligned stereo audio"));
                }
                refine_guitar(mix, audio, cancel)?;
            }
            Ok(())
        }

        fn separate(
            &self,
            audio: &AudioBuffer,
            enabled: &[StemKind],
            cancel: &AtomicBool,
            progress: &dyn Fn(f32),
        ) -> Result<Vec<Stem>> {
            if audio.sample_rate != SEPARATION_SAMPLE_RATE || audio.channels.len() != 2 {
                return Err(msg(format!(
                    "HTDemucs expects 44.1 kHz stereo, got {} Hz / {} channel(s)",
                    audio.sample_rate,
                    audio.channels.len()
                )));
            }
            let mut session = self.load_session(cancel, progress)?;
            let frames = audio.frames();
            let segment = HTDEMUCS_SEGMENT_SAMPLES;
            let fade = (segment / 4).max(1);
            let shift = segment.saturating_sub(fade).max(1);

            let slot_indices: Vec<usize> = enabled.iter().map(|&kind| demucs_slot(kind)).collect();
            let mut accum: Vec<(Vec<f32>, Vec<f32>)> = slot_indices
                .iter()
                .map(|_| (vec![0.0; frames], vec![0.0; frames]))
                .collect();
            let mut weights = vec![0.0_f32; frames];

            let mut start = 0_usize;
            let mut done_chunks = 0_usize;
            let total_chunks = frames.div_ceil(shift).max(1);
            let input_name = session
                .inputs()
                .first()
                .map_or_else(|| "mix".to_owned(), |input| input.name().to_owned());

            loop {
                check_cancelled(cancel)?;
                let end = (start + segment).min(frames);
                let take = end - start;
                if take == 0 {
                    break;
                }
                let mut input = vec![0.0_f32; segment * 2];
                for channel in 0..2 {
                    let source = &audio.channels[channel][start..end];
                    let target = &mut input[channel * segment..channel * segment + take];
                    for (slot, &sample) in target.iter_mut().zip(source) {
                        *slot = sample.clamp(-1.0, 1.0);
                    }
                }
                let tensor = ort::value::TensorRef::from_array_view((
                    vec![1_i64, 2, segment as i64],
                    input.as_slice(),
                ))
                .map_err(|err| msg(format!("HTDemucs input tensor failed: {err}")))?;

                let outputs = session
                    .run(ort::inputs![input_name.as_str() => tensor])
                    .map_err(|err| msg(format!("HTDemucs inference failed: {err}")))?;
                let stems = extract_demucs_outputs(&outputs, segment)?;

                let fade_in = start > 0;
                let fade_out = end < frames;
                for frame in 0..take {
                    let w_in = if fade_in && frame < fade {
                        (frame + 1) as f32 / (fade + 1) as f32
                    } else {
                        1.0
                    };
                    let w_out = if fade_out && frame >= segment.saturating_sub(fade) {
                        let rem = segment - frame;
                        rem as f32 / (fade + 1) as f32
                    } else {
                        1.0
                    };
                    let weight = w_in.min(w_out);
                    weights[start + frame] += weight;
                    for (enabled_index, &model_slot) in slot_indices.iter().enumerate() {
                        if let Some((left, right)) = stems.get(model_slot) {
                            let accumulator = &mut accum[enabled_index];
                            accumulator.0[start + frame] += left[frame] * weight;
                            accumulator.1[start + frame] += right[frame] * weight;
                        }
                    }
                }
                done_chunks += 1;
                progress(0.3 + 0.7 * done_chunks as f32 / total_chunks as f32);
                if end >= frames {
                    break;
                }
                start += shift;
            }

            let mut result = Vec::with_capacity(enabled.len());
            for (&kind, (mut left, mut right)) in enabled.iter().zip(accum) {
                for channel in [&mut left, &mut right] {
                    for (sample, &weight) in channel.iter_mut().zip(&weights) {
                        *sample = if weight > 1e-6 { *sample / weight } else { 0.0 };
                    }
                }
                let mut stem = Stem {
                    kind,
                    audio: AudioBuffer::new(audio.sample_rate, vec![left, right]),
                };
                suppress_gap_bleed(audio, &mut stem, cancel)?;
                result.push(stem);
            }
            Ok(result)
        }
    }
    /// Normalizes whatever the HTDemucs export returns into per-stem
    /// `[left, right]` segment buffers in slot order (see `demucs_slot`).
    fn extract_demucs_outputs(
        outputs: &ort::session::SessionOutputs<'_>,
        segment: usize,
    ) -> Result<Vec<(Vec<f32>, Vec<f32>)>> {
        let expected = segment * 2;
        if outputs.len() == 1 {
            let (shape, data) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|err| msg(format!("HTDemucs output is not a float tensor: {err}")))?;
            let dims: Vec<usize> = shape
                .iter()
                .map(|&dim| usize::try_from(dim).unwrap_or(0))
                .collect();
            let stem_count = match dims.as_slice() {
                [1, count, 2, frames] | [count, 2, frames]
                    if (*count == 4 || *count == 6) && *frames == segment =>
                {
                    *count
                }
                _ => {
                    return Err(msg(format!(
                        "unexpected HTDemucs output shape {dims:?} ({} values, want [1, 6, 2, {segment}])",
                        data.len(),
                    )));
                }
            };
            if data.len() == stem_count * expected {
                let mut stems = Vec::with_capacity(stem_count);
                for stem in 0..stem_count {
                    let base = stem * expected;
                    stems.push((
                        data[base..base + segment].to_vec(),
                        data[base + segment..base + 2 * segment].to_vec(),
                    ));
                }
                return Ok(stems);
            }
            return Err(msg(format!(
                "unexpected HTDemucs output size {} (expected {})",
                data.len(),
                stem_count * expected,
            )));
        }
        if outputs.len() >= 4 {
            let total = if outputs.len() >= 6 { 6 } else { 4 };
            let mut by_kind: Vec<Option<(Vec<f32>, Vec<f32>)>> = vec![None; total];
            for (index, (output_name, output)) in outputs.iter().enumerate() {
                let name = output_name.to_ascii_lowercase();
                let (shape, data) = output
                    .try_extract_tensor::<f32>()
                    .map_err(|err| msg(format!("HTDemucs stem output is not float: {err}")))?;
                let dims: Vec<usize> = shape
                    .iter()
                    .map(|&dim| usize::try_from(dim).unwrap_or(0))
                    .collect();
                let layout_ok = matches!(
                    dims.as_slice(),
                    [2, frames] | [1, 2, frames] if *frames == segment
                );
                if !layout_ok || data.len() != expected {
                    return Err(msg(format!(
                        "HTDemucs stem output {name} has shape {dims:?} / {} values, want [2, {segment}]",
                        data.len()
                    )));
                }
                let pair = (data[..segment].to_vec(), data[segment..].to_vec());
                let slot = if name.contains("drum") {
                    0
                } else if name.contains("bass") {
                    1
                } else if name.contains("other") {
                    2
                } else if name.contains("vocal") {
                    3
                } else if name.contains("guitar") && total >= 6 {
                    4
                } else if name.contains("piano") && total >= 6 {
                    5
                } else {
                    index.min(total - 1)
                };
                by_kind[slot] = Some(pair);
            }
            let mut stems = Vec::with_capacity(total);
            for slot in by_kind {
                stems.push(slot.ok_or_else(|| msg("HTDemucs outputs did not cover all stems"))?);
            }
            return Ok(stems);
        }
        Err(msg(format!(
            "HTDemucs returned {} outputs (expected 1, 4, or 6)",
            outputs.len()
        )))
    }
}

#[cfg(feature = "onnx")]
pub use onnx_impl::OnnxDemucsSeparator;
#[cfg(feature = "onnx")]
pub use onnx_impl::load_onnx_session;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "onnx")]
    #[test]
    fn guitar_mask_preserves_stereo_edges_and_silence() {
        let cancel = AtomicBool::new(false);
        for frames in [1, 2048, 4096, 5231] {
            let left = (0..frames).map(|i| (i as f32 * 0.07).sin()).collect();
            let right = (0..frames).map(|i| (i as f32 * 0.13).cos()).collect();
            let mix = AudioBuffer::new(44100, vec![left, right]);
            let mut part = mix.clone();
            refine_guitar(&mix, &mut part, &cancel).unwrap();
            for (x, y) in mix
                .channels
                .iter()
                .flatten()
                .zip(part.channels.iter().flatten())
            {
                assert!((x - y).abs() < 1e-5);
            }
            let mut silent = AudioBuffer::new(44100, vec![vec![0.; frames]; 2]);
            refine_guitar(&mix, &mut silent, &cancel).unwrap();
            assert!(silent.channels.iter().flatten().all(|&x| x == 0.));
        }
    }

    #[cfg(feature = "onnx")]
    #[test]
    fn guitar_mask_recovers_partial_tone_without_copying_backing() {
        let tone = |bin: f32, i: usize| (std::f32::consts::TAU * bin * i as f32 / 4096.).sin();
        let guitar: Vec<_> = (0..12288).map(|i| tone(20., i)).collect();
        let mix: Vec<_> = guitar
            .iter()
            .enumerate()
            .map(|(i, x)| 0.5 * x + 0.4 * tone(90., i))
            .collect();
        let mix = AudioBuffer::new(44100, vec![mix; 2]);
        let mut part = AudioBuffer::new(44100, vec![guitar.iter().map(|x| 0.1 * x).collect(); 2]);
        let cancel = AtomicBool::new(false);
        let separator = LocalOnnxSeparator::new();
        let original = part.clone();
        separator
            .prepare_playback(&mix, StemKind::Piano, &mut part, &cancel)
            .unwrap();
        assert_eq!(part.channels, original.channels);
        *separator.last_note.lock().unwrap() = Some("DSP fallback".into());
        separator
            .prepare_playback(&mix, StemKind::Guitar, &mut part, &cancel)
            .unwrap();
        assert_eq!(part.channels, original.channels);
        *separator.last_note.lock().unwrap() = None;
        separator
            .prepare_playback(&mix, StemKind::Guitar, &mut part, &cancel)
            .unwrap();
        let amplitude = |bin| {
            (4096..8192)
                .map(|i| part.channels[0][i] * tone(bin, i))
                .sum::<f32>()
                / 2048.
        };
        assert!((0.12..0.151).contains(&amplitude(20.)));
        assert!(amplitude(90.).abs() < 0.001);
        assert!(refine_guitar(&mix, &mut part, &AtomicBool::new(true)).is_err());
    }

    use std::f32::consts::TAU;

    fn mix_with_kick_bass_and_tone() -> AudioBuffer {
        let rate = 44_100_u32;
        let frames = rate as usize; // 1 s
        let mut mono = vec![0.0_f32; frames];
        for (i, sample) in mono.iter_mut().enumerate() {
            let t = i as f32 / rate as f32;
            // Sustained 55 Hz bass.
            *sample += 0.5 * (TAU * 55.0 * t).sin();
            // 660 Hz tone in the second half.
            if t >= 0.5 {
                *sample += 0.3 * (TAU * 660.0 * t).sin();
            }
            // Kick-like thump at 0.1 s: fast-decaying 60 Hz burst.
            let kick_t = t - 0.1;
            if kick_t >= 0.0 {
                *sample += 0.9 * (TAU * 60.0 * t).sin() * (-kick_t * 30.0).exp();
            }
        }
        AudioBuffer::new(rate, vec![mono.clone(), mono])
    }

    fn energy(samples: &[f32]) -> f32 {
        samples.iter().map(|s| s * s).sum()
    }

    #[test]
    fn gap_filter_suppresses_leakage_but_preserves_attacks_and_tails() {
        // At 1 kHz each level block is 40 frames. Include a partial final block.
        let frames = 1007;
        for kind in [StemKind::Guitar, StemKind::Vocals] {
            for scale in [1.0, 0.001] {
                let mix = AudioBuffer::new(1000, vec![vec![scale; frames]; 2]);
                let leak = scale * 0.001;
                let mut left = vec![leak; frames];
                left[400..520].fill(scale * 0.04);
                let right = left.iter().map(|&v| -v * 0.5).collect();
                let mut stem = Stem {
                    kind,
                    audio: AudioBuffer::new(1000, vec![left.clone(), right]),
                };
                suppress_gap_bleed(&mix, &mut stem, &AtomicBool::new(false)).unwrap();
                let l = &stem.audio.channels[0];
                assert_eq!(l.len(), frames);
                assert!(l[..320].iter().chain(&l[720..]).all(|&v| v == 0.));
                assert_eq!(&l[400..640], &left[400..640]);
                // Smooth entry and exit, with a single gain for both channels.
                assert!(l[360..400].windows(2).all(|w| w[1] > w[0]));
                assert!(l[640..680].windows(2).all(|w| w[1] < w[0]));
                assert!(
                    l.iter()
                        .zip(&stem.audio.channels[1])
                        .all(|(&l, &r)| r == -0.5 * l)
                );
            }
        }
    }

    #[test]
    fn gap_filter_tracks_the_local_mix_and_leaves_other_stems_alone() {
        let mut source = vec![1.; 1000];
        source[500..].fill(0.01);
        let mix = AudioBuffer::new(1000, vec![source; 2]);
        let quiet = AudioBuffer::new(1000, vec![vec![0.001; 1000]; 2]);
        for kind in StemKind::ALL {
            let mut stem = Stem {
                kind,
                audio: quiet.clone(),
            };
            suppress_gap_bleed(&mix, &mut stem, &AtomicBool::new(false)).unwrap();
            if matches!(kind, StemKind::Vocals | StemKind::Guitar) {
                assert_eq!(stem.audio.channels[0][0], 0.);
                assert_eq!(stem.audio.channels[0][750], 0.001);
                assert!(matches!(
                    suppress_gap_bleed(&mix, &mut stem, &AtomicBool::new(true)),
                    Err(super::super::AudioToMidiError::Cancelled)
                ));
            } else {
                assert_eq!(stem.audio.channels, quiet.channels);
            }
        }
    }

    #[test]
    fn heuristic_separator_keeps_bass_in_bass_and_produces_all_stems() {
        let audio = mix_with_kick_bass_and_tone();
        let cancel = AtomicBool::new(false);
        let last_progress = std::cell::Cell::new(0.0_f32);
        let stems = HeuristicSeparator
            .separate(&audio, &StemKind::ALL, &cancel, &|p| last_progress.set(p))
            .unwrap();
        assert_eq!(stems.len(), StemKind::ALL.len());
        assert!((last_progress.get() - 1.0).abs() < 1e-6);
        for stem in &stems {
            assert_eq!(stem.audio.frames(), audio.frames());
            assert_eq!(stem.audio.sample_rate, 44_100);
        }
        let by_kind = |kind: StemKind| {
            stems
                .iter()
                .find(|stem| stem.kind == kind)
                .map(|stem| energy(&stem.audio.channels[0]))
                .unwrap_or(0.0)
        };
        // Sustained 55 Hz lives mostly in Bass; the 660 Hz tone (second
        // half) must show up in Other/Vocals, not Bass.
        assert!(
            by_kind(StemKind::Bass) > by_kind(StemKind::Vocals),
            "bass stem dominates vocals on a bass-heavy mix"
        );
        assert!(by_kind(StemKind::Other) > 0.0);
        assert!(by_kind(StemKind::Piano) > 0.0);
        assert!(by_kind(StemKind::Guitar) > 0.0);
        // Drums stem carries the kick attack: energy concentrated near 0.1 s.
        let drums = &stems
            .iter()
            .find(|s| s.kind == StemKind::Drums)
            .unwrap()
            .audio
            .channels[0];
        let attack_region = energy(&drums[3_000..8_000]);
        // After the kick decayed but before the 660 Hz tone starts (0.5 s):
        // the residual there is just sustained bass, which the drum stem
        // should mostly reject.
        let quiet_region = energy(&drums[15_000..20_000]);
        assert!(
            attack_region > quiet_region * 2.0,
            "drum transient energy should peak at the kick ({attack_region} vs {quiet_region})"
        );
    }

    /// Live-inference smoke test against the real HTDemucs model
    /// (258 MB, downloaded into the cache dir on first run). Ignored by
    /// default; run with `--ignored --features onnx`.
    #[cfg(feature = "onnx")]
    #[test]
    #[ignore = "requires the HTDemucs ONNX model (258 MB download on first use)"]
    fn htdemucs_onnx_smoke_separates_a_tone() {
        let audio = mix_with_kick_bass_and_tone();
        let cancel = AtomicBool::new(false);
        let separator = LocalOnnxSeparator::new();
        let stems = separator
            .separate(
                &audio,
                &[StemKind::Bass, StemKind::Drums],
                &cancel,
                &|frac| {
                    eprintln!("separation progress: {frac:.2}");
                },
            )
            .expect("htdemucs separation");
        eprintln!("separator label: {}", separator.effective_label());
        assert_eq!(stems.len(), 2);
        for stem in &stems {
            assert_eq!(stem.audio.frames(), audio.frames());
            assert!(
                stem.audio.channels[0].iter().any(|s| s.abs() > 1e-4),
                "{} stem is silent",
                stem.kind.label()
            );
        }
        assert!(
            separator
                .effective_label()
                .starts_with("HTDemucs 6-Stem ONNX")
                && !separator.effective_label().contains("unavailable"),
            "expected the ONNX path without fallback, got: {}",
            separator.effective_label()
        );
    }

    #[test]
    fn separator_honors_cancellation() {
        let audio = mix_with_kick_bass_and_tone();
        let cancel = AtomicBool::new(true);
        let err = HeuristicSeparator
            .separate(&audio, &StemKind::ALL, &cancel, &|_| {})
            .unwrap_err();
        assert!(matches!(err, super::super::AudioToMidiError::Cancelled));
    }

    #[test]
    fn remote_api_separator_is_an_honest_stub() {
        let audio = mix_with_kick_bass_and_tone();
        let cancel = AtomicBool::new(false);
        let missing = RemoteApiSeparator::default()
            .separate(&audio, &StemKind::ALL, &cancel, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(missing.contains("no endpoint"), "{missing}");
        let stub = RemoteApiSeparator::new("https://stems.example.test/v1/separate")
            .separate(&audio, &StemKind::ALL, &cancel, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(stub.contains("not implemented"), "{stub}");
    }

    #[test]
    fn a_prefixed_uppercase_digest_accepts_a_matching_download() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let payload = b"fake-model-bytes".to_vec();
        let mut hasher = sha2::Sha256::new();
        hasher.update(&payload);
        let digest = format!(" sha256:{} ", hex(&hasher.finalize()).to_ascii_uppercase());

        let dest = ensure_model_cached(
            dir.path(),
            "model.onnx",
            "https://example.test/model.onnx",
            Some(&digest),
            &cancel,
            &|_| {},
            |dest, _cancel, _progress| Ok(std::fs::write(dest, &payload)?),
        )
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
    }

    #[test]
    fn model_cache_download_is_atomic_and_checksum_verified() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let payload = b"fake-model-bytes".to_vec();
        let mut hasher = sha2::Sha256::new();
        hasher.update(&payload);
        let digest = hex(&hasher.finalize());

        let dest = ensure_model_cached(
            dir.path(),
            "model.onnx",
            "https://example.test/model.onnx",
            Some(&digest),
            &cancel,
            &|_| {},
            |dest, _cancel, progress| {
                std::fs::write(dest, &payload)?;
                progress(0.5);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
        assert!(!has_partial(dir.path()), "no partial left behind");

        // Second call reuses the cache without fetching.
        let mut fetched = false;
        let again = ensure_model_cached(
            dir.path(),
            "model.onnx",
            "https://example.test/model.onnx",
            Some(&digest),
            &cancel,
            &|_| {},
            |_dest, _cancel, _progress| {
                fetched = true;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(again, dest);
        assert!(!fetched);
    }

    #[test]
    fn model_cache_rejects_checksum_mismatch_and_cancellation_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        // Wrong expected digest: nothing is left in the cache.
        let err = ensure_model_cached(
            dir.path(),
            "bad.onnx",
            "https://example.test/bad.onnx",
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            &cancel,
            &|_| {},
            |dest, _cancel, _progress| {
                std::fs::write(dest, b"not the right model")?;
                Ok(())
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("SHA-256"), "{err}");
        assert!(!dir.path().join("bad.onnx").exists());
        assert!(!has_partial(dir.path()));

        // Cancellation mid-download removes the partial file.
        let cancelling = AtomicBool::new(true);
        let err = ensure_model_cached(
            dir.path(),
            "slow.onnx",
            "https://example.test/slow.onnx",
            None,
            &cancelling,
            &|_| {},
            |dest, _cancel, _progress| {
                std::fs::write(dest, b"partial")?;
                Err(super::super::AudioToMidiError::Cancelled)
            },
        )
        .unwrap_err();
        assert!(matches!(err, super::super::AudioToMidiError::Cancelled));
        assert!(!dir.path().join("slow.onnx").exists());
        assert!(!has_partial(dir.path()));
    }

    fn has_partial(dir: &Path) -> bool {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(std::result::Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
    }

    #[test]
    fn model_cache_rejects_path_escape_and_recovers_a_stale_entry() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        for bad in ["../escape.onnx", "nested/model.onnx", "/abs/model.onnx"] {
            let err =
                ensure_model_cached(dir.path(), bad, "u", None, &cancel, &|_| {}, |_, _, _| {
                    Ok(())
                })
                .unwrap_err()
                .to_string();
            assert!(err.contains("invalid model file name"), "{bad}: {err}");
        }

        // A zero-byte cache entry is not treated as valid.
        let stale = dir.path().join("stale.onnx");
        std::fs::write(&stale, b"").unwrap();
        let dest = ensure_model_cached(
            dir.path(),
            "stale.onnx",
            "u",
            None,
            &cancel,
            &|_| {},
            |dest, _, _| {
                std::fs::write(dest, b"fresh bytes")?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(std::fs::read(dest).unwrap(), b"fresh bytes");
    }

    #[test]
    fn concurrent_model_downloads_do_not_share_or_delete_partials() {
        let dir = std::sync::Arc::new(tempfile::tempdir().unwrap());
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let payload = b"concurrent-model".to_vec();
        let mut hasher = sha2::Sha256::new();
        hasher.update(&payload);
        let digest = hex(&hasher.finalize());
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let dir = std::sync::Arc::clone(&dir);
            let cancel = std::sync::Arc::clone(&cancel);
            let digest = digest.clone();
            let payload = payload.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                ensure_model_cached(
                    dir.path(),
                    "shared.onnx",
                    "u",
                    Some(&digest),
                    &cancel,
                    &|_| {},
                    |dest, _, _| {
                        barrier.wait();
                        // Stagger the writes so their lifetimes overlap.
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        std::fs::write(dest, &payload)?;
                        Ok(())
                    },
                )
            }));
        }
        for handle in handles {
            let path = handle.join().unwrap().expect("both downloads succeed");
            assert_eq!(std::fs::read(path).unwrap(), payload);
        }
        assert!(!has_partial(dir.path()));
    }

    #[test]
    fn all_pinned_model_hashes_reject_tampered_payloads() {
        // Audit #8: these three downloads were unverified.
        let cases = [
            (
                crate::audio_to_midi::transcribe::OAF_DRUMS_MODEL_FILE,
                crate::audio_to_midi::transcribe::OAF_DRUMS_MODEL_SHA256,
            ),
            (
                crate::audio_to_midi::multi_instrument::MUSCRIPTOR_COND_FILE,
                crate::audio_to_midi::multi_instrument::MUSCRIPTOR_COND_SHA256,
            ),
            (
                crate::audio_to_midi::multi_instrument::MUSCRIPTOR_LM_FILE,
                crate::audio_to_midi::multi_instrument::MUSCRIPTOR_LM_SHA256,
            ),
        ];
        for (file, sha) in cases {
            let dir = tempfile::tempdir().unwrap();
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let result = ensure_model_cached(
                dir.path(),
                file,
                "u",
                Some(sha),
                &cancel,
                &|_| {},
                |dest, _, _| {
                    std::fs::write(dest, b"tampered payload")?;
                    Ok(())
                },
            );
            assert!(result.is_err(), "{file} accepted a tampered download");
            assert!(!dir.path().join(file).exists(), "{file} was published");
        }
    }
}
