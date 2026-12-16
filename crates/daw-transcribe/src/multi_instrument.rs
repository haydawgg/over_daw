use std::collections::BTreeMap;
#[cfg(feature = "onnx")]
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use super::profile::InstrumentRole;
#[cfg(feature = "onnx")]
use super::profile::StemProfile;
use super::{AudioBuffer, Result, StemKind, StemTranscription, msg};
#[cfg(feature = "onnx")]
use super::{TranscribedNote, check_cancelled};

#[cfg(feature = "onnx")]
use super::ingest::resample_with_cancel;
#[cfg(feature = "onnx")]
use super::stems::{ensure_model, load_onnx_session};

pub const MUSCRIPTOR_COND_URL: &str =
    "https://huggingface.co/unifolia/muscriptor-small-onnx/resolve/main/muscriptor-small-cond.onnx";
pub const MUSCRIPTOR_COND_FILE: &str = "muscriptor-small-cond.onnx";
pub const MUSCRIPTOR_COND_SHA256: &str =
    "bfdd8edb30affe9f085cf145400cbd3b320822946468a42d88664d2cd1d91d6b";

pub const MUSCRIPTOR_LM_URL: &str =
    "https://huggingface.co/unifolia/muscriptor-small-onnx/resolve/main/muscriptor-small-lm.onnx";
pub const MUSCRIPTOR_LM_FILE: &str = "muscriptor-small-lm.onnx";
pub const MUSCRIPTOR_LM_SHA256: &str =
    "88231c3343ecb11f8e3cba4dbf22835e7398122425025a5c00c60e4dfd2e1c66";

// Exact MuScriptor MT3_FULL_PLUS 1393-token vocabulary layout:
//   0: PAD, 1: EOS, 2: UNK
//   3..=1003: SHIFT (0..=1000 in 10 ms steps)
//   1004..=1131: PITCH (0..=127)
//   1132: VELOCITY 0 (note-off), 1133: VELOCITY 1 (note-on)
//   1134: TIE (end of tie prologue)
//   1135..=1264: PROGRAM (0..=129; encoded key 128 = drums, 96 is a real melodic program)
//   1265..=1392: DRUM (0..=127, instantaneous GM percussion hit)
const TOK_EOS: i64 = 1;
const TOK_SHIFT_START: i64 = 3;
const TOK_SHIFT_END: i64 = 1_003;
const TOK_PITCH_START: i64 = 1_004;
const TOK_PITCH_END: i64 = 1_131;
const TOK_VEL_OFF: i64 = 1_132;
const TOK_VEL_ON: i64 = 1_133;
const TOK_TIE: i64 = 1_134;
const TOK_PROG_START: i64 = 1_135;
const TOK_PROG_END: i64 = 1_264;
const TOK_DRUM_START: i64 = 1_265;
const TOK_DRUM_END: i64 = 1_392;
#[cfg(feature = "onnx")]
const VOCAB_SIZE: usize = 1_393;

#[cfg(feature = "onnx")]
const MUSCRIPTOR_SAMPLE_RATE: u32 = 16_000;
const CHUNK_SECS: f64 = 5.0;
#[cfg(feature = "onnx")]
const CHUNK_SAMPLES: usize = 80_000;
#[cfg(feature = "onnx")]
const LEAD_IN_SECS: f64 = 0.2;
#[cfg(feature = "onnx")]
const LEAD_IN_SAMPLES: usize = 3_200;
#[cfg(feature = "onnx")]
const MAX_TOKENS_PER_CHUNK: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackKey {
    pub is_drum: bool,
    pub program: u8,
}

#[derive(Debug, Clone)]
pub struct DecodedNote {
    pub track: TrackKey,
    pub pitch: u8,
    pub start_secs: f64,
    pub end_secs: f64,
}

/// MuScriptor output: one track per detected instrument, plus the chunks
/// whose generation hit the token budget before end-of-sequence.
#[derive(Debug, Default)]
pub struct MultiInstrumentOutput {
    pub tracks: Vec<StemTranscription>,
    /// `(start_secs, end_secs)` of every chunk cut off by the token budget
    /// (song time, lead-in removed). Notes there are incomplete.
    pub truncated_chunks: Vec<(f64, f64)>,
}

/// Greedy autoregressive generation: feeds `first` to `next_token`, then
/// each produced token, until end-of-sequence or `max_tokens` body tokens.
/// Returns the body tokens and whether EOS was actually reached — `false`
/// means the budget ran out mid-sequence (a dense passage) and the chunk's
/// transcription is incomplete, which the caller must report rather than
/// pass off as a full result.
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
pub(crate) fn generate_until_eos(
    first: Vec<i64>,
    max_tokens: usize,
    mut next_token: impl FnMut(&[i64]) -> Result<i64>,
) -> Result<(Vec<i64>, bool)> {
    let mut body = Vec::new();
    let mut step = first;
    for _ in 0..max_tokens {
        let token = next_token(&step)?;
        if token == TOK_EOS {
            return Ok((body, true));
        }
        body.push(token);
        step = vec![token];
    }
    Ok((body, false))
}

/// User-facing warning for chunks cut off by the token budget, or `None`.
#[must_use]
pub fn token_budget_warning(truncated: &[(f64, f64)]) -> Option<String> {
    let (first, last) = (truncated.first()?, truncated.last()?);
    let fmt = |secs: f64| {
        let secs = secs.max(0.0);
        format!("{}:{:04.1}", (secs / 60.0).floor() as u64, secs % 60.0)
    };
    Some(format!(
        "MuScriptor hit its note budget in {} dense section(s) between {} and {}; notes \
         there may be missing. Try the 6-stem engine for very dense arrangements.",
        truncated.len(),
        fmt(first.0),
        fmt(last.1)
    ))
}

/// Maps a General MIDI program (0..=127) + drum flag to OverDAW's `StemKind` and best `InstrumentRole`.
#[must_use]
pub fn classify_gm_program(program: u8, is_drum: bool) -> (StemKind, InstrumentRole, String) {
    if is_drum {
        return (
            StemKind::Drums,
            InstrumentRole::AcousticKit,
            "Drums".to_owned(),
        );
    }
    let name = daw_plugins::GM_PROGRAM_NAMES
        .get(usize::from(program))
        .copied()
        .unwrap_or("Instrument")
        .to_owned();
    let (kind, role) = match program {
        0..=1 => (StemKind::Piano, InstrumentRole::AcousticPiano),
        2..=5 => (StemKind::Piano, InstrumentRole::ElectricPiano),
        6..=15 => (StemKind::Piano, InstrumentRole::BrightKeys),
        16..=23 => (StemKind::Other, InstrumentRole::OrganBrass),
        24..=25 => (StemKind::Guitar, InstrumentRole::AcousticGuitar),
        26..=28 => (StemKind::Guitar, InstrumentRole::CleanElectricGuitar),
        29..=31 => (StemKind::Guitar, InstrumentRole::DistortedGuitar),
        32..=37 => (StemKind::Bass, InstrumentRole::WarmElectricBass),
        38 => (StemKind::Bass, InstrumentRole::Sub808Bass),
        39 => (StemKind::Bass, InstrumentRole::SynthBass),
        // MT3 group representatives (violin/viola/cello/harp/ensemble...)
        40..=43 | 46..=50 => (StemKind::Other, InstrumentRole::StringsPad),
        44..=45 => (StemKind::Other, InstrumentRole::StringsPad),
        51 => (StemKind::Other, InstrumentRole::StringsPad),
        52..=54 => (StemKind::Vocals, InstrumentRole::LeadVocal),
        55..=79 => (StemKind::Other, InstrumentRole::OrganBrass),
        80..=87 => (StemKind::Other, InstrumentRole::SynthLead),
        88..=95 => (StemKind::Other, InstrumentRole::StringsPad),
        _ => (StemKind::Other, InstrumentRole::SynthPluck),
    };
    (kind, role, name)
}

/// Encodes still-sounding `(program, pitch)` notes as a MuScriptor tie prologue `[prog, pitch..., TIE]`.
#[must_use]
pub fn build_tie_prologue(active: &BTreeMap<(u8, u8), f64>) -> Vec<i64> {
    let mut tokens = Vec::with_capacity(active.len() * 2 + 1);
    let mut current_prog: Option<u8> = None;
    for &(program, pitch) in active.keys() {
        if current_prog != Some(program) {
            tokens.push(TOK_PROG_START + i64::from(program));
            current_prog = Some(program);
        }
        tokens.push(TOK_PITCH_START + i64::from(pitch));
    }
    tokens.push(TOK_TIE);
    tokens
}

/// Decodes one 5-second chunk's body token stream, maintaining active notes across chunk boundaries.
pub fn decode_chunk_body(
    body_tokens: &[i64],
    chunk_start_secs: f64,
    active: &mut BTreeMap<(u8, u8), f64>,
    finished: &mut Vec<DecodedNote>,
) {
    let mut local_secs = 0.0_f64;
    // Reference OpenNoteTracker semantics: registers start unset per chunk
    // and pitches are ignored unless both program and velocity are set.
    let mut program: Option<u8> = None;
    let mut vel_on: Option<bool> = None;

    for &tok in body_tokens {
        if tok == TOK_EOS {
            break;
        }
        match tok {
            TOK_SHIFT_START..=TOK_SHIFT_END => {
                let t = (tok - TOK_SHIFT_START) as f64 * 0.01;
                if t > 0.0 {
                    local_secs = t;
                }
            }
            TOK_PROG_START..=TOK_PROG_END => {
                let raw = (tok - TOK_PROG_START) as u32;
                // Keep the upstream encoding as the active key: 128 is
                // the DRUM_PROGRAM sentinel and must round-trip through
                // the tie prologue unchanged, while a real GM program 96
                // ("FX 1 (rain)") stays melodic. 129 clamps into 127 only
                // via the range cap below (masked upstream ideally).
                program = Some(if raw == 128 { 128 } else { raw.min(127) as u8 });
            }
            TOK_VEL_OFF => vel_on = Some(false),
            TOK_VEL_ON => vel_on = Some(true),
            TOK_TIE => {
                program = None;
                vel_on = None;
            }
            TOK_PITCH_START..=TOK_PITCH_END => {
                // Events at/after the chunk window belong to the next chunk
                // (reference drops t >= next_seek_time; clamping duplicated
                // them at the seam).
                if local_secs >= CHUNK_SECS {
                    continue;
                }
                let (Some(prog), Some(on)) = (program, vel_on) else {
                    continue;
                };
                let pitch = (tok - TOK_PITCH_START) as u8;
                let now = chunk_start_secs + local_secs;
                let is_drum = prog == 128;
                let track_program = if is_drum { 0 } else { prog };
                if on {
                    if let Some(prev_start) = active.insert((prog, pitch), now)
                        && now > prev_start + 0.01
                    {
                        finished.push(DecodedNote {
                            track: TrackKey {
                                is_drum,
                                program: track_program,
                            },
                            pitch,
                            start_secs: prev_start,
                            end_secs: now,
                        });
                    }
                } else if let Some(start) = active.remove(&(prog, pitch))
                    && now > start + 0.01
                {
                    finished.push(DecodedNote {
                        track: TrackKey {
                            is_drum,
                            program: track_program,
                        },
                        pitch,
                        start_secs: start,
                        end_secs: now,
                    });
                }
            }
            TOK_DRUM_START..=TOK_DRUM_END => {
                if local_secs >= CHUNK_SECS {
                    continue;
                }
                let pitch = (tok - TOK_DRUM_START) as u8;
                let now = chunk_start_secs + local_secs;
                finished.push(DecodedNote {
                    track: TrackKey {
                        is_drum: true,
                        program: 0,
                    },
                    pitch,
                    start_secs: now,
                    end_secs: now + 0.12,
                });
            }
            _ => {}
        }
    }
}

/// Estimates natural MIDI velocity (45..=118) for each decoded note from the full-mix RMS
/// energy in a 40 ms window around the note's onset (since MuScriptor outputs binary velocity).
#[cfg(feature = "onnx")]
fn note_window_rms(mono: &[f32], sr: f64, note: &TranscribedNote) -> f32 {
    if mono.is_empty() {
        return 0.0;
    }
    let win = (0.04 * sr).round() as usize;
    let start = ((note.start_secs * sr).round() as usize).min(mono.len() - 1);
    let end = (start + win).min(mono.len());
    let slice = &mono[start..end];
    (slice.iter().map(|s| s * s).sum::<f32>() / slice.len().max(1) as f32).sqrt()
}

/// Scales velocities against a GLOBAL peak (computed across all tracks),
/// so cross-track dynamics survive — per-track peaks made every
/// instrument's loudest note 118 regardless of its real level.
#[cfg(feature = "onnx")]
fn estimate_note_velocities(mono: &[f32], sr: f64, notes: &mut [TranscribedNote], peak_rms: f32) {
    if mono.is_empty() || notes.is_empty() {
        return;
    }
    let peak_rms = peak_rms.max(1e-6);
    for note in notes.iter_mut() {
        let rms = note_window_rms(mono, sr, note);
        let norm = (rms / peak_rms).sqrt().clamp(0.0, 1.0);
        note.velocity = (48.0 + 70.0 * norm).round().clamp(1.0, 127.0) as u8;
    }
}

/// Runs MuScriptor Small ONNX multi-instrument transcription on the full mix, returning one
/// `StemTranscription` per detected GM instrument program + drums.
pub fn transcribe_multi_instrument(
    audio: &AudioBuffer,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<MultiInstrumentOutput> {
    #[cfg(not(feature = "onnx"))]
    {
        let _ = (audio, cancel, progress);
        Err(msg(
            "MuScriptor multi-instrument mode requires an ONNX build \
             (cargo run -p daw-ui --release --features onnx)",
        ))
    }
    #[cfg(feature = "onnx")]
    {
        transcribe_muscriptor_onnx(audio, cancel, progress)
    }
}

#[cfg(feature = "onnx")]
fn transcribe_muscriptor_onnx(
    audio: &AudioBuffer,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<MultiInstrumentOutput> {
    check_cancelled(cancel)?;
    let cond_path = ensure_model(
        MUSCRIPTOR_COND_FILE,
        MUSCRIPTOR_COND_URL,
        Some("OVERDAW_MUSCRIPTOR_COND_URL"),
        if std::env::var("OVERDAW_MUSCRIPTOR_COND_URL")
            .ok()
            .is_none_or(|value| value.trim().is_empty())
        {
            Some(MUSCRIPTOR_COND_SHA256)
        } else {
            None
        },
        cancel,
        &|f| progress(f * 0.05),
    )?;
    let lm_path = ensure_model(
        MUSCRIPTOR_LM_FILE,
        MUSCRIPTOR_LM_URL,
        Some("OVERDAW_MUSCRIPTOR_LM_URL"),
        if std::env::var("OVERDAW_MUSCRIPTOR_LM_URL")
            .ok()
            .is_none_or(|value| value.trim().is_empty())
        {
            Some(MUSCRIPTOR_LM_SHA256)
        } else {
            None
        },
        cancel,
        &|f| progress(0.05 + f * 0.25),
    )?;

    let mut cond_session = load_onnx_session(&cond_path)?;
    let mut lm_session = load_onnx_session(&lm_path)?;

    // Resample to 16 kHz mono + prepend 0.2 s lead-in silence so beat-1 notes aren't lost.
    let resampled = resample_with_cancel(audio, MUSCRIPTOR_SAMPLE_RATE, 1, Some(cancel))?;
    let raw_mono = &resampled.channels[0];
    let mut signal = vec![0.0_f32; LEAD_IN_SAMPLES + raw_mono.len()];
    signal[LEAD_IN_SAMPLES..].copy_from_slice(raw_mono);

    let total_chunks = signal.len().div_ceil(CHUNK_SAMPLES).max(1);
    let mut active: BTreeMap<(u8, u8), f64> = BTreeMap::new();
    let mut decoded: Vec<DecodedNote> = Vec::new();
    let mut truncated_chunks: Vec<(f64, f64)> = Vec::new();

    for chunk_idx in 0..total_chunks {
        check_cancelled(cancel)?;
        let start_sample = chunk_idx * CHUNK_SAMPLES;
        let end_sample = (start_sample + CHUNK_SAMPLES).min(signal.len());
        let chunk_start_secs = start_sample as f64 / f64::from(MUSCRIPTOR_SAMPLE_RATE);

        let mut chunk_audio = vec![0.0_f32; CHUNK_SAMPLES];
        let copy_len = end_sample - start_sample;
        chunk_audio[..copy_len].copy_from_slice(&signal[start_sample..end_sample]);

        // Skip silent chunks cleanly (closing any lingering tied notes).
        let rms = (chunk_audio[..copy_len].iter().map(|s| s * s).sum::<f32>()
            / copy_len.max(1) as f32)
            .sqrt();
        if rms < 1e-3 {
            for ((program, pitch), start) in std::mem::take(&mut active) {
                if chunk_start_secs > start + 0.01 {
                    decoded.push(DecodedNote {
                        track: TrackKey {
                            is_drum: program == 128,
                            program: if program == 128 { 0 } else { program },
                        },
                        pitch,
                        start_secs: start,
                        end_secs: chunk_start_secs,
                    });
                }
            }
            progress(0.30 + 0.70 * (chunk_idx + 1) as f32 / total_chunks as f32);
            continue;
        }

        // 1. Conditioner: audio [1, 80000] + instrument [1, 1] + dataset [1, 1] -> prefix [1, P, 768]
        let audio_t = ort::value::TensorRef::from_array_view((
            vec![1_i64, CHUNK_SAMPLES as i64],
            chunk_audio.as_slice(),
        ))
        .map_err(|e| msg(format!("MuScriptor audio tensor failed: {e}")))?;
        let inst_arr = [1_i64]; // 1 = unconditional (all 35 instrument groups + drums)
        let inst_t = ort::value::TensorRef::from_array_view((vec![1_i64, 1], inst_arr.as_slice()))
            .map_err(|e| msg(format!("MuScriptor instrument tensor failed: {e}")))?;
        let ds_arr = [1_i64];
        let ds_t = ort::value::TensorRef::from_array_view((vec![1_i64, 1], ds_arr.as_slice()))
            .map_err(|e| msg(format!("MuScriptor dataset tensor failed: {e}")))?;

        let cond_out = cond_session
            .run(ort::inputs![
                "audio" => audio_t,
                "instrument" => inst_t,
                "dataset" => ds_t,
            ])
            .map_err(|e| msg(format!("MuScriptor conditioner failed: {e}")))?;
        let (prefix_shape, prefix_data) = cond_out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| msg(format!("MuScriptor prefix extract failed: {e}")))?;
        let prefix_dims: Vec<i64> = prefix_shape.iter().copied().collect();
        // Borrowed straight into the first LM step below (no copy): the
        // conditioner outputs live until the decode loop finishes.

        // 2. LM Prefill with tie prologue + greedy KV-cache decode loop.
        let prologue = build_tie_prologue(&active);
        let mut past_k_dims = vec![14_i64, 1, 0, 12, 64];
        let mut past_v_dims = vec![14_i64, 1, 0, 12, 64];
        let mut past_k: Vec<f32> = Vec::new();
        let mut past_v: Vec<f32> = Vec::new();

        // The reference generator always seeds position 0 with BOS (1393).
        let first_tokens: Vec<i64> = std::iter::once(1393).chain(prologue).collect();
        let mut first_step = true;

        let (body_tokens, reached_eos) =
            generate_until_eos(first_tokens, MAX_TOKENS_PER_CHUNK, |step_tokens| {
                check_cancelled(cancel)?;
                let tok_t = ort::value::TensorRef::from_array_view((
                    vec![1_i64, step_tokens.len() as i64],
                    step_tokens,
                ))
                .map_err(|e| msg(format!("MuScriptor token tensor failed: {e}")))?;

                let empty_prefix: [f32; 0] = [];
                let (p_shape, p_slice): (Vec<i64>, &[f32]) = if first_step {
                    (prefix_dims.clone(), prefix_data)
                } else {
                    (vec![1, 0, 768], &empty_prefix)
                };
                let prefix_t = ort::value::TensorRef::from_array_view((p_shape, p_slice))
                    .map_err(|e| msg(format!("MuScriptor prefix tensor failed: {e}")))?;
                let pk_t = ort::value::TensorRef::from_array_view((
                    past_k_dims.clone(),
                    past_k.as_slice(),
                ))
                .map_err(|e| msg(format!("MuScriptor past_k tensor failed: {e}")))?;
                let pv_t = ort::value::TensorRef::from_array_view((
                    past_v_dims.clone(),
                    past_v.as_slice(),
                ))
                .map_err(|e| msg(format!("MuScriptor past_v tensor failed: {e}")))?;

                let lm_out = lm_session
                    .run(ort::inputs![
                        "tokens" => tok_t,
                        "prefix" => prefix_t,
                        "past_k" => pk_t,
                        "past_v" => pv_t,
                    ])
                    .map_err(|e| msg(format!("MuScriptor LM step failed: {e}")))?;

                let (_, logits) = lm_out[0]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| msg(format!("MuScriptor logits extract failed: {e}")))?;
                // Take the last row of logits (handles both [1, 1393] and [1, S, 1393]).
                let tail_start = logits.len().saturating_sub(VOCAB_SIZE);
                let next_tok = logits[tail_start..]
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
                    .map_or(TOK_EOS, |(idx, _)| idx as i64);
                if next_tok == TOK_EOS {
                    return Ok(next_tok);
                }

                let (nk_shape, nk_data) = lm_out[1]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| msg(format!("MuScriptor present_k failed: {e}")))?;
                let (nv_shape, nv_data) = lm_out[2]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| msg(format!("MuScriptor present_v failed: {e}")))?;
                past_k_dims.clear();
                past_k_dims.extend(nk_shape.iter().copied());
                past_v_dims.clear();
                past_v_dims.extend(nv_shape.iter().copied());
                // Reuse the pre-allocated KV buffers across tokens: the
                // previous step's SessionOutputs borrow the session, so
                // they cannot be held and fed back directly, but
                // clear+extend keeps the capacity and avoids a fresh
                // whole-cache allocation (and copy) every token.
                past_k.clear();
                past_k.extend_from_slice(nk_data);
                past_v.clear();
                past_v.extend_from_slice(nv_data);
                first_step = false;
                Ok(next_tok)
            })?;
        if !reached_eos {
            let end_secs = end_sample as f64 / f64::from(MUSCRIPTOR_SAMPLE_RATE);
            truncated_chunks.push((
                (chunk_start_secs - LEAD_IN_SECS).max(0.0),
                (end_secs - LEAD_IN_SECS).max(0.0),
            ));
        }

        decode_chunk_body(&body_tokens, chunk_start_secs, &mut active, &mut decoded);
        progress(0.30 + 0.70 * (chunk_idx + 1) as f32 / total_chunks as f32);
    }

    // Flush any notes still active at song end.
    let end_secs = signal.len() as f64 / f64::from(MUSCRIPTOR_SAMPLE_RATE);
    for ((program, pitch), start) in active {
        if end_secs > start + 0.01 {
            decoded.push(DecodedNote {
                track: TrackKey {
                    is_drum: program == 128,
                    program: if program == 128 { 0 } else { program },
                },
                pitch,
                start_secs: start,
                end_secs,
            });
        }
    }

    // Remove the 0.2 s lead-in offset and group notes by `(is_drum, gm_program)`.
    let mut by_track: HashMap<TrackKey, Vec<TranscribedNote>> = HashMap::new();
    for note in decoded {
        let start = (note.start_secs - LEAD_IN_SECS).max(0.0);
        let end = (note.end_secs - LEAD_IN_SECS).max(start + 0.03);
        by_track
            .entry(note.track)
            .or_default()
            .push(TranscribedNote {
                pitch: note.pitch.min(127),
                velocity: 96,
                start_secs: start,
                end_secs: end,
                confidence: None,
                pitch_bend: None,
            });
    }

    let mono = audio.mono();
    let sr = f64::from(audio.sample_rate.max(1));
    let global_peak_rms = by_track
        .values()
        .flat_map(|ns| ns.iter())
        .map(|n| note_window_rms(&mono, sr, n))
        .fold(0.0_f32, f32::max);
    let mut keys: Vec<TrackKey> = by_track.keys().copied().collect();
    keys.sort_by_key(|k| (!k.is_drum, k.program));

    let mut tracks = Vec::with_capacity(keys.len());
    for key in keys {
        let Some(mut notes) = by_track.remove(&key) else {
            continue;
        };
        if notes.is_empty() {
            continue;
        }
        estimate_note_velocities(&mono, sr, &mut notes, global_peak_rms);
        let (kind, role, name) = classify_gm_program(key.program, key.is_drum);
        let profile = StemProfile::from_notes(&notes);
        tracks.push(StemTranscription {
            kind,
            name,
            role,
            gm_program: key.program,
            is_drum: key.is_drum,
            profile,
            notes,
            control_events: Vec::new(),
            audio_stem_path: None,
            extracted_drum_kit: None,
        });
    }
    Ok(MultiInstrumentOutput {
        tracks,
        truncated_chunks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_chunk_body_tracks_program_pitch_and_velocity_tokens() {
        let mut active = BTreeMap::new();
        let mut finished = Vec::new();
        // Program 0, velocity-on, pitch 60 at t=0, shift +1.00 s, velocity-off, pitch 60.
        let body = [
            TOK_PROG_START,
            TOK_VEL_ON,
            TOK_PITCH_START + 60,
            TOK_SHIFT_START + 100,
            TOK_VEL_OFF,
            TOK_PITCH_START + 60,
        ];
        decode_chunk_body(&body, 5.0, &mut active, &mut finished);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].pitch, 60);
        assert_eq!(finished[0].start_secs, 5.0);
        assert!((finished[0].end_secs - 6.0).abs() < 1e-9);
        assert!(!finished[0].track.is_drum);
        assert!(active.is_empty());
    }

    #[test]
    fn tie_prologue_groups_pitches_by_program() {
        let mut active = BTreeMap::new();
        active.insert((0_u8, 60_u8), 0.0);
        active.insert((0_u8, 64_u8), 0.1);
        active.insert((38_u8, 36_u8), 0.2);
        let prologue = build_tie_prologue(&active);
        assert_eq!(
            prologue,
            vec![
                TOK_PROG_START,
                TOK_PITCH_START + 60,
                TOK_PITCH_START + 64,
                TOK_PROG_START + 38,
                TOK_PITCH_START + 36,
                TOK_TIE,
            ]
        );
    }

    #[test]
    fn classify_gm_program_maps_common_programs() {
        let (kind, role, _) = classify_gm_program(0, false);
        assert_eq!(kind, StemKind::Piano);
        assert_eq!(role, InstrumentRole::AcousticPiano);
        let (kind, role, _) = classify_gm_program(38, false);
        assert_eq!(kind, StemKind::Bass);
        assert_eq!(role, InstrumentRole::Sub808Bass);
        let (kind, _, _) = classify_gm_program(0, true);
        assert_eq!(kind, StemKind::Drums);
        let (kind, _, name) = classify_gm_program(96, true);
        assert_eq!(kind, StemKind::Drums);
        assert_eq!(name, "Drums");
        // Program 96 without the drum flag is GM "FX 1 (rain)", melodic.
        let (kind, _, _) = classify_gm_program(96, false);
        assert_ne!(kind, StemKind::Drums);
    }

    #[test]
    fn drum_program_token_decodes_as_drums_and_ties_as_128() {
        // Encoded drum key 128 must round-trip through the tie prologue
        // as token 1263, and decode to a drum track at program 0.
        let mut active = BTreeMap::new();
        active.insert((128_u8, 36_u8), 0.0);
        let prologue = build_tie_prologue(&active);
        assert_eq!(prologue[0], TOK_PROG_START + 128);
        assert_eq!(prologue[0], 1263);

        let mut active = BTreeMap::new();
        let mut finished = Vec::new();
        let body = [
            TOK_PROG_START + 128,
            TOK_VEL_ON,
            TOK_PITCH_START + 36,
            TOK_SHIFT_START + 50,
            TOK_VEL_OFF,
            TOK_PITCH_START + 36,
        ];
        decode_chunk_body(&body, 0.0, &mut active, &mut finished);
        assert_eq!(finished.len(), 1);
        assert!(finished[0].track.is_drum);
        assert_eq!(finished[0].track.program, 0);
    }

    #[test]
    fn generation_reports_whether_eos_was_reached() {
        // Model emits 3 body tokens then EOS: complete.
        let mut script = vec![10_i64, 11, 12, TOK_EOS].into_iter();
        let (body, eos) =
            generate_until_eos(vec![1393], 100, |_| Ok(script.next().unwrap())).unwrap();
        assert_eq!(body, vec![10, 11, 12]);
        assert!(eos);
        // A dense chunk that never emits EOS exhausts the budget: flagged.
        let mut fed = Vec::new();
        let (body, eos) = generate_until_eos(vec![1393, 7], 5, |step| {
            fed.push(step.to_vec());
            Ok(42)
        })
        .unwrap();
        assert_eq!(body.len(), 5);
        assert!(
            !eos,
            "budget exhaustion must not look like a finished chunk"
        );
        assert_eq!(fed[0], vec![1393, 7], "prologue fed first");
        assert_eq!(fed[1], vec![42], "then one token at a time");
        // Errors (e.g. cancellation) propagate.
        assert!(generate_until_eos(vec![1], 5, |_| Err(msg("stop"))).is_err());
    }

    #[test]
    fn budget_warning_names_the_affected_span() {
        assert_eq!(token_budget_warning(&[]), None);
        let warning = token_budget_warning(&[(64.8, 69.8), (125.0, 130.0)]).unwrap();
        assert!(warning.contains("2 dense section(s)"), "{warning}");
        assert!(
            warning.contains("1:04.8") && warning.contains("2:10.0"),
            "{warning}"
        );
    }
}
