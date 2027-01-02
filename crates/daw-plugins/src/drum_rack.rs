//! OverDAW Drum Rack: a 4×4 multi-sample drum instrument.
//!
//! Sixteen pads are triggered by MIDI keys 36..=51. Each pad carries its own
//! stereo PCM, gain, pan, pitch, trim, decay, reverse/one-shot flags and
//! choke group. The rack state travels inside the plug-in's `ODX1` extra
//! section so loading a project restores every sample without external files.

use clack_plugin::plugin::features::{DRUM, DRUM_MACHINE, INSTRUMENT, STEREO};

use crate::dsp::{Declick, Svf, db_to_gain, decay_coefficient};
use crate::framework::{Kernel, LIVE_EXTRA_BYTES, ParamSpec, PluginInfo, Unit};

pub const PAD_COUNT: usize = 16;
pub const RACK_BASE_KEY: u8 = 36;
pub const MAX_PAD_FRAMES: usize = 480_000;
pub const MAX_RACK_TOTAL_FRAMES: usize = 4_000_000;
pub const DRUM_RACK_MAGIC: &[u8; 4] = b"ODDR";
pub const DRUM_RACK_VERSION: u16 = 1;

const DRIVE: usize = 16;
const CUTOFF: usize = 17;
const RESONANCE: usize = 18;
const MASTER_LEVEL: usize = 19;
const MAX_VOICES: usize = 24;
const MAX_NAME_LEN: usize = 64;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Pad 1 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(1, "Pad 2 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(2, "Pad 3 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(3, "Pad 4 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(4, "Pad 5 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(5, "Pad 6 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(6, "Pad 7 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(7, "Pad 8 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(8, "Pad 9 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(9, "Pad 10 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(10, "Pad 11 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(11, "Pad 12 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(12, "Pad 13 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(13, "Pad 14 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(14, "Pad 15 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(15, "Pad 16 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(16, "Drive", 0.0, 1.0, 0.0, Unit::Percent),
    ParamSpec::new(17, "Filter Cutoff", 40.0, 20000.0, 20000.0, Unit::Hertz),
    ParamSpec::new(18, "Filter Res", 0.0, 0.9, 0.0, Unit::Plain),
    ParamSpec::new(19, "Master Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(20, "Variation pad", 1., 16., 1., Unit::Plain),
    ParamSpec::new(21, "Variation count", 1., 16., 1., Unit::Plain),
    ParamSpec::new(22, "Velocity selection", 0., 1., 0., Unit::Percent),
];

/// Pad configuration without PCM, for fast UI inspection.
#[derive(Debug, Clone, PartialEq)]
pub struct DrumPadMeta {
    pub name: String,
    pub gain_db: f32,
    pub pan: f32,
    pub pitch_semitones: f32,
    pub start_frac: f32,
    pub end_frac: f32,
    pub decay_secs: f32,
    pub one_shot: bool,
    pub reverse: bool,
    pub muted: bool,
    pub solo: bool,
    pub choke_group: u8,
    pub sample_rate: u32,
    pub frame_count: u32,
}

impl DrumPadMeta {
    /// The pad trim in the device editor, distinct from the track fader.
    pub const MIN_GAIN_DB: f32 = -24.0;
    pub const MAX_GAIN_DB: f32 = 6.0;
    /// Envelope decay; zero bypasses it and plays the selected source naturally.
    pub const MAX_DECAY_SECS: f32 = 10.0;

    fn effective_gain_db(value: f32) -> f32 {
        if value.is_finite() {
            value.clamp(Self::MIN_GAIN_DB, Self::MAX_GAIN_DB)
        } else {
            0.0
        }
    }

    fn effective_decay_secs(value: f32) -> f32 {
        if value.is_finite() {
            value.clamp(0.0, Self::MAX_DECAY_SECS)
        } else {
            0.0
        }
    }

    /// The selected half-open source-frame window, using exactly the rack's
    /// playback rounding/clamping. Empty PCM yields `(0, 0)`.
    #[must_use]
    pub fn playback_frame_range(&self, frames: usize) -> (usize, usize) {
        pad_frame_range(self.start_frac, self.end_frac, frames)
    }
}

/// Every nonempty pad keeps `start < end <= frames`, for both initial
/// state loading and live changes to the trim controls.
fn pad_frame_range(start_frac: f32, end_frac: f32, frames: usize) -> (usize, usize) {
    if frames == 0 {
        return (0, 0);
    }
    let start_frac = if start_frac.is_finite() {
        start_frac
    } else {
        0.0
    };
    let end_frac = if end_frac.is_finite() { end_frac } else { 1.0 };
    let start = ((start_frac.clamp(0.0, 1.0) * frames as f32) as usize).min(frames - 1);
    let end = ((end_frac.clamp(0.0, 1.0) * frames as f32) as usize)
        .max(start + 1)
        .min(frames);
    (start, end)
}

impl Default for DrumPadMeta {
    fn default() -> Self {
        Self {
            name: String::new(),
            gain_db: 0.0,
            pan: 0.0,
            pitch_semitones: 0.0,
            start_frac: 0.0,
            end_frac: 1.0,
            decay_secs: 0.0,
            one_shot: true,
            reverse: false,
            muted: false,
            solo: false,
            choke_group: 0,
            sample_rate: 0,
            frame_count: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct PadData {
    meta: DrumPadMeta,
    /// Interleaved stereo PCM.
    pcm: Vec<f32>,
}

/// The `ODX1` extra payload inside a full `ODP1` state blob.
fn extra_section(state: &[u8]) -> Option<&[u8]> {
    if state.starts_with(DRUM_RACK_MAGIC) {
        return Some(state);
    }
    if state.len() >= 8 && &state[..4] == b"ODP1" {
        let count = u32::from_le_bytes(state[4..8].try_into().ok()?) as usize;
        let params_end = 8usize.checked_add(count.checked_mul(12)?)?;
        if state.len() < params_end + 8 || &state[params_end..params_end + 4] != b"ODX1" {
            return None;
        }
        let len =
            u32::from_le_bytes(state[params_end + 4..params_end + 8].try_into().ok()?) as usize;
        let start = params_end + 8;
        return state.get(start..start.checked_add(len)?);
    }
    None
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}

fn parse_rack(extra: &[u8]) -> Option<[PadData; PAD_COUNT]> {
    let mut reader = Reader::new(extra);
    if reader.take(4)? != DRUM_RACK_MAGIC {
        return None;
    }
    let version = reader.u16()?;
    if version != DRUM_RACK_VERSION {
        return None;
    }
    let pad_count = usize::from(reader.u8()?);
    let _reserved = reader.u8()?;
    let mut pads: [PadData; PAD_COUNT] = std::array::from_fn(|_| PadData::default());
    let mut total_frames = 0usize;
    for pad in pads.iter_mut().take(pad_count.min(PAD_COUNT)) {
        let name_len = usize::from(reader.u8()?);
        if name_len > MAX_NAME_LEN {
            return None;
        }
        let name = String::from_utf8_lossy(reader.take(name_len)?).into_owned();
        let gain_db = reader.f32()?;
        let pan = reader.f32()?;
        let pitch_semitones = reader.f32()?;
        let start_frac = reader.f32()?;
        let end_frac = reader.f32()?;
        let decay_secs = reader.f32()?;
        let flags = reader.u8()?;
        let choke_group = reader.u8()?;
        let sample_rate = reader.u32()?;
        let frame_count = reader.u32()? as usize;
        if frame_count > MAX_PAD_FRAMES
            || total_frames.saturating_add(frame_count) > MAX_RACK_TOTAL_FRAMES
        {
            return None;
        }
        let mut pcm = Vec::with_capacity(frame_count * 2);
        for _ in 0..frame_count * 2 {
            let value = reader.f32()?;
            pcm.push(if value.is_finite() { value } else { 0.0 });
        }
        total_frames += frame_count;
        pad.meta = DrumPadMeta {
            name,
            gain_db: DrumPadMeta::effective_gain_db(gain_db),
            pan: if pan.is_finite() { pan } else { 0.0 },
            pitch_semitones: if pitch_semitones.is_finite() {
                pitch_semitones
            } else {
                0.0
            },
            start_frac: if start_frac.is_finite() {
                start_frac
            } else {
                0.0
            },
            end_frac: if end_frac.is_finite() { end_frac } else { 1.0 },
            decay_secs: DrumPadMeta::effective_decay_secs(decay_secs),
            one_shot: flags & 0x01 != 0,
            reverse: flags & 0x02 != 0,
            muted: flags & 0x04 != 0,
            solo: flags & 0x08 != 0,
            choke_group: choke_group.min(4),
            sample_rate,
            frame_count: frame_count as u32,
        };
        pad.pcm = pcm;
    }
    Some(pads)
}

/// Header-only parser: reads every pad's metadata and skips its PCM slice
/// without copying audio.
fn parse_pad_metas_extra(extra: &[u8]) -> Option<[DrumPadMeta; PAD_COUNT]> {
    parse_pad_layout(extra).map(|layout| layout.map(|(meta, _)| meta))
}

/// Header-only parser returning every pad's metadata plus the byte range of
/// its PCM inside `extra` (empty for pads past the stored count).
fn parse_pad_layout(extra: &[u8]) -> Option<[(DrumPadMeta, std::ops::Range<usize>); PAD_COUNT]> {
    let mut reader = Reader::new(extra);
    if reader.take(4)? != DRUM_RACK_MAGIC {
        return None;
    }
    if reader.u16()? != DRUM_RACK_VERSION {
        return None;
    }
    let pad_count = usize::from(reader.u8()?);
    let _reserved = reader.u8()?;
    let mut metas: [(DrumPadMeta, std::ops::Range<usize>); PAD_COUNT] =
        std::array::from_fn(|_| (DrumPadMeta::default(), 0..0));
    let mut total_frames = 0usize;
    for (meta, pcm_range) in metas.iter_mut().take(pad_count.min(PAD_COUNT)) {
        let name_len = usize::from(reader.u8()?);
        if name_len > MAX_NAME_LEN {
            return None;
        }
        let name = String::from_utf8_lossy(reader.take(name_len)?).into_owned();
        let gain_db = reader.f32()?;
        let pan = reader.f32()?;
        let pitch_semitones = reader.f32()?;
        let start_frac = reader.f32()?;
        let end_frac = reader.f32()?;
        let decay_secs = reader.f32()?;
        let flags = reader.u8()?;
        let choke_group = reader.u8()?;
        let sample_rate = reader.u32()?;
        let frame_count = reader.u32()? as usize;
        if frame_count > MAX_PAD_FRAMES
            || total_frames.saturating_add(frame_count) > MAX_RACK_TOTAL_FRAMES
        {
            return None;
        }
        let pcm_start = reader.pos;
        reader.take(frame_count.checked_mul(8)?)?;
        *pcm_range = pcm_start..reader.pos;
        total_frames += frame_count;
        *meta = DrumPadMeta {
            name,
            gain_db: DrumPadMeta::effective_gain_db(gain_db),
            pan: if pan.is_finite() { pan } else { 0.0 },
            pitch_semitones: if pitch_semitones.is_finite() {
                pitch_semitones
            } else {
                0.0
            },
            start_frac: if start_frac.is_finite() {
                start_frac
            } else {
                0.0
            },
            end_frac: if end_frac.is_finite() { end_frac } else { 1.0 },
            decay_secs: DrumPadMeta::effective_decay_secs(decay_secs),
            one_shot: flags & 0x01 != 0,
            reverse: flags & 0x02 != 0,
            muted: flags & 0x04 != 0,
            solo: flags & 0x08 != 0,
            choke_group: choke_group.min(4),
            sample_rate,
            frame_count: frame_count as u32,
        };
    }
    Some(metas)
}

/// Parses every pad's metadata, skipping PCM without copying it.
#[must_use]
pub fn parse_pad_metas(state_blob: &[u8]) -> [DrumPadMeta; PAD_COUNT] {
    let Some(extra) = extra_section(state_blob) else {
        return std::array::from_fn(|_| DrumPadMeta::default());
    };
    parse_pad_metas_extra(extra).unwrap_or_else(|| std::array::from_fn(|_| DrumPadMeta::default()))
}

fn default_param_state() -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + PARAMS.len() * 12);
    out.extend_from_slice(b"ODP1");
    out.extend_from_slice(&(PARAMS.len() as u32).to_le_bytes());
    for spec in PARAMS {
        out.extend_from_slice(&spec.id.to_le_bytes());
        out.extend_from_slice(&spec.default.to_le_bytes());
    }
    out
}

fn pack_rack(params: &[u8], pads: &[PadData; PAD_COUNT]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(DRUM_RACK_MAGIC);
    payload.extend_from_slice(&DRUM_RACK_VERSION.to_le_bytes());
    payload.push(PAD_COUNT as u8);
    payload.push(0);
    for pad in pads {
        let name = pad.meta.name.as_bytes();
        let name = &name[..name.len().min(MAX_NAME_LEN)];
        payload.push(name.len() as u8);
        payload.extend_from_slice(name);
        payload.extend_from_slice(&pad.meta.gain_db.to_le_bytes());
        payload.extend_from_slice(&pad.meta.pan.to_le_bytes());
        payload.extend_from_slice(&pad.meta.pitch_semitones.to_le_bytes());
        payload.extend_from_slice(&pad.meta.start_frac.to_le_bytes());
        payload.extend_from_slice(&pad.meta.end_frac.to_le_bytes());
        payload.extend_from_slice(&pad.meta.decay_secs.to_le_bytes());
        let mut flags = 0_u8;
        flags |= u8::from(pad.meta.one_shot);
        flags |= u8::from(pad.meta.reverse) << 1;
        flags |= u8::from(pad.meta.muted) << 2;
        flags |= u8::from(pad.meta.solo) << 3;
        payload.push(flags);
        payload.push(pad.meta.choke_group.min(4));
        payload.extend_from_slice(&pad.meta.sample_rate.to_le_bytes());
        let frames = pad.meta.frame_count as usize;
        payload.extend_from_slice(&(frames as u32).to_le_bytes());
        for index in 0..frames * 2 {
            payload.extend_from_slice(&pad.pcm.get(index).copied().unwrap_or(0.0).to_le_bytes());
        }
    }
    let mut out = if params.starts_with(b"ODP1") {
        params.to_vec()
    } else {
        default_param_state()
    };
    out.extend_from_slice(b"ODX1");
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

fn replace_pad(
    existing_state: &[u8],
    pad_index: usize,
    meta: DrumPadMeta,
    new_pcm: Option<Vec<f32>>,
) -> Vec<u8> {
    if pad_index >= PAD_COUNT || meta.frame_count as usize > MAX_PAD_FRAMES {
        return existing_state.to_vec();
    }
    let extra = extra_section(existing_state);
    let mut pads = extra
        .and_then(parse_rack)
        .unwrap_or_else(|| std::array::from_fn(|_| PadData::default()));
    let existing_frames: usize = pads
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != pad_index)
        .map(|(_, pad)| pad.meta.frame_count as usize)
        .sum();
    let frames = new_pcm
        .as_ref()
        .map_or(pads[pad_index].meta.frame_count as usize, |pcm| {
            pcm.len() / 2
        });
    if existing_frames.saturating_add(frames) > MAX_RACK_TOTAL_FRAMES {
        return existing_state.to_vec();
    }
    let mut meta = meta;
    meta.frame_count = u32::try_from(frames).unwrap_or(0);
    pads[pad_index].meta = meta;
    if let Some(pcm) = new_pcm {
        pads[pad_index].pcm = pcm;
    } else {
        pads[pad_index].pcm.resize(frames.saturating_mul(2), 0.0);
    }
    let params = if existing_state.starts_with(b"ODP1") {
        let count = existing_state
            .get(4..8)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_le_bytes)
            .unwrap_or(0) as usize;
        let end = 8 + count * 12;
        existing_state.get(..end).unwrap_or(existing_state)
    } else {
        &[]
    };
    pack_rack(params, &pads)
}

/// Updates one pad's metadata and optionally its PCM, preserving every other
/// pad and the `ODP1` parameter section.
#[must_use]
pub fn update_pad_in_state(
    existing_state: &[u8],
    pad_index: usize,
    meta: &DrumPadMeta,
    new_pcm: Option<(u32, &[f32], &[f32])>,
) -> Vec<u8> {
    let mut meta = meta.clone();
    let pcm = new_pcm.map(|(sample_rate, left, right)| {
        let frames = left.len().min(right.len()).min(MAX_PAD_FRAMES);
        meta.sample_rate = sample_rate;
        meta.frame_count = frames as u32;
        let mut pcm = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            pcm.push(if left[index].is_finite() {
                left[index]
            } else {
                0.0
            });
            pcm.push(if right[index].is_finite() {
                right[index]
            } else {
                0.0
            });
        }
        pcm
    });
    replace_pad(existing_state, pad_index, meta, pcm)
}

/// Removes one pad's sample.
#[must_use]
pub fn clear_pad_in_state(existing_state: &[u8], pad_index: usize) -> Vec<u8> {
    replace_pad(
        existing_state,
        pad_index,
        DrumPadMeta {
            one_shot: true,
            ..Default::default()
        },
        Some(Vec::new()),
    )
}

/// Min/max waveform envelope for one pad, `buckets` values across the sample.
///
/// Streams pad headers like [`parse_pad_metas_extra`]: other pads' PCM is
/// skipped by offset and only the target pad's bytes are scanned, so this
/// never materializes the rack's full stereo sample data.
#[must_use]
pub fn decode_pad_peaks(state_blob: &[u8], pad_index: usize, buckets: usize) -> Vec<(f32, f32)> {
    let buckets = buckets.clamp(1, 4096);
    let Some(extra) = extra_section(state_blob) else {
        return Vec::new();
    };
    let peaks = (|| {
        let mut reader = Reader::new(extra);
        if reader.take(4)? != DRUM_RACK_MAGIC {
            return None;
        }
        if reader.u16()? != DRUM_RACK_VERSION {
            return None;
        }
        let pad_count = usize::from(reader.u8()?);
        let _reserved = reader.u8()?;
        let mut total_frames = 0usize;
        for index in 0..pad_count.min(PAD_COUNT) {
            let name_len = usize::from(reader.u8()?);
            if name_len > MAX_NAME_LEN {
                return None;
            }
            reader.take(name_len)?;
            for _ in 0..6 {
                reader.f32()?;
            }
            let _flags = reader.u8()?;
            let _choke_group = reader.u8()?;
            let _sample_rate = reader.u32()?;
            let frame_count = reader.u32()? as usize;
            if frame_count > MAX_PAD_FRAMES
                || total_frames.saturating_add(frame_count) > MAX_RACK_TOTAL_FRAMES
            {
                return None;
            }
            let byte_len = frame_count.checked_mul(8)?;
            if index == pad_index {
                let pcm_bytes = reader.take(byte_len)?;
                if frame_count == 0 {
                    return Some(vec![(0.0, 0.0); buckets]);
                }
                let sample_at = |frame: usize, channel: usize| {
                    let offset = frame * 8 + channel * 4;
                    let bytes: [u8; 4] = pcm_bytes.get(offset..offset + 4)?.try_into().ok()?;
                    let value = f32::from_le_bytes(bytes);
                    Some(if value.is_finite() { value } else { 0.0 })
                };
                return Some(
                    (0..buckets)
                        .map(|bucket| {
                            let start = bucket * frame_count / buckets;
                            let end = ((bucket + 1) * frame_count / buckets)
                                .max(start + 1)
                                .min(frame_count);
                            let mut lo = 0.0_f32;
                            let mut hi = 0.0_f32;
                            for frame in start..end {
                                let left = sample_at(frame, 0).unwrap_or(0.0);
                                let right = sample_at(frame, 1).unwrap_or(0.0);
                                lo = lo.min(left.min(right));
                                hi = hi.max(left.max(right));
                            }
                            (lo, hi)
                        })
                        .collect(),
                );
            }
            reader.take(byte_len)?;
            total_frames += frame_count;
        }
        None
    })();
    peaks.unwrap_or_default()
}

/// Bytes per pad in the live snapshot: gain, pan, pitch, start, end, decay
/// (f32 each), flags, choke group.
const LIVE_PAD_BYTES: usize = 26;
const _: () = assert!(LIVE_PAD_BYTES * PAD_COUNT <= LIVE_EXTRA_BYTES);

/// Encodes every pad's mix/playback settings for a restart-free update.
fn encode_live(metas: &[DrumPadMeta; PAD_COUNT], live: &mut [u8; LIVE_EXTRA_BYTES]) {
    for (meta, out) in metas
        .iter()
        .zip(live.as_chunks_mut::<LIVE_PAD_BYTES>().0.iter_mut())
    {
        let floats = [
            meta.gain_db,
            meta.pan,
            meta.pitch_semitones,
            meta.start_frac,
            meta.end_frac,
            meta.decay_secs,
        ];
        for (value, bytes) in floats.iter().zip(out.as_chunks_mut::<4>().0.iter_mut()) {
            bytes.copy_from_slice(&value.to_le_bytes());
        }
        out[24] = u8::from(meta.one_shot)
            | u8::from(meta.reverse) << 1
            | u8::from(meta.muted) << 2
            | u8::from(meta.solo) << 3;
        out[25] = meta.choke_group.min(4);
    }
}

#[derive(Clone, Default)]
struct PadSlot {
    pcm: Vec<f32>,
    sample_rate: u32,
    gain: f32,
    pan: f32,
    pitch: f32,
    start_frame: usize,
    end_frame: usize,
    decay_secs: f32,
    one_shot: bool,
    reverse: bool,
    muted: bool,
    solo: bool,
    choke_group: u8,
}

impl PadSlot {
    fn from_data(pad: &PadData) -> Self {
        let frames = (pad.meta.frame_count as usize).min(pad.pcm.len() / 2);
        let (start, end) = pad.meta.playback_frame_range(frames);
        Self {
            pcm: pad.pcm.clone(),
            sample_rate: pad.meta.sample_rate.max(1),
            gain: db_to_gain(DrumPadMeta::effective_gain_db(pad.meta.gain_db)),
            pan: pad.meta.pan.clamp(-1.0, 1.0),
            pitch: pad.meta.pitch_semitones.clamp(-24.0, 24.0),
            start_frame: start,
            end_frame: end,
            decay_secs: DrumPadMeta::effective_decay_secs(pad.meta.decay_secs),
            one_shot: pad.meta.one_shot,
            reverse: pad.meta.reverse,
            muted: pad.meta.muted,
            solo: pad.meta.solo,
            choke_group: pad.meta.choke_group.min(4),
        }
    }

    fn frames(&self) -> usize {
        self.pcm.len() / 2
    }

    /// Applies one pad's live snapshot (no allocation; PCM untouched).
    fn apply_live(&mut self, bytes: &[u8; LIVE_PAD_BYTES]) {
        let f = |index: usize| {
            let value = f32::from_le_bytes([
                bytes[index * 4],
                bytes[index * 4 + 1],
                bytes[index * 4 + 2],
                bytes[index * 4 + 3],
            ]);
            if value.is_finite() { Some(value) } else { None }
        };
        let frames = self.frames();
        self.gain = db_to_gain(DrumPadMeta::effective_gain_db(f(0).unwrap_or(0.0)));
        self.pan = f(1).unwrap_or(0.0).clamp(-1.0, 1.0);
        self.pitch = f(2).unwrap_or(0.0).clamp(-24.0, 24.0);
        let (start, end) = pad_frame_range(f(3).unwrap_or(0.0), f(4).unwrap_or(1.0), frames);
        self.start_frame = start;
        self.end_frame = end;
        self.decay_secs = DrumPadMeta::effective_decay_secs(f(5).unwrap_or(0.0));
        let flags = bytes[24];
        self.one_shot = flags & 0x01 != 0;
        self.reverse = flags & 0x02 != 0;
        self.muted = flags & 0x04 != 0;
        self.solo = flags & 0x08 != 0;
        self.choke_group = bytes[25].min(4);
    }
}

#[derive(Clone, Copy)]
struct RackVoice {
    active: bool,
    pad: usize,
    trigger: usize,
    note_id: Option<u32>,
    pos: f64,
    vel: f32,
    env: f32,
    decay_coef: f32,
    release: bool,
    release_coef: f32,
    choking: bool,
    choke_gain: f32,
    choke_step: f32,
    fade_in: f32,
    fade_step: f32,
    /// What the voice last added to the mix, to round it off if it is stolen.
    last: [f32; 2],
}

impl RackVoice {
    const fn idle() -> Self {
        Self {
            active: false,
            pad: 0,
            trigger: 0,
            note_id: None,
            pos: 0.0,
            vel: 0.0,
            env: 0.0,
            decay_coef: 1.0,
            release: false,
            release_coef: 1.0,
            choking: false,
            choke_gain: 1.0,
            choke_step: 0.0,
            fade_in: 1.0,
            fade_step: 0.0,
            last: [0.0; 2],
        }
    }
}

fn hermite(pcm: &[f32], frame: f64, channel: usize, start: usize, end: usize) -> f32 {
    let get = |index: isize| -> f32 {
        if end <= start {
            return 0.0;
        }
        let clamped = index.clamp(start as isize, end as isize - 1);
        pcm.get(clamped as usize * 2 + channel)
            .copied()
            .unwrap_or(0.0)
    };
    let index = frame.floor() as isize;
    let frac = (frame - index as f64) as f32;
    let (y0, y1, y2, y3) = (get(index - 1), get(index), get(index + 1), get(index + 2));
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * frac + c2) * frac + c1) * frac + y1
}

/// Shared selection for playback and the score's Drum Rack analysis.
/// Select by loaded content first; the caller then gates the selected pad by its mute/solo state.
#[derive(Clone, Copy)]
pub struct RackVariations {
    base: usize,
    count: usize,
    by_velocity: bool,
}

impl RackVariations {
    pub fn new(pad: f32, count: f32, velocity: f32) -> Self {
        let base = (pad.round() as usize).clamp(1, PAD_COUNT) - 1;
        Self {
            base,
            count: (count.round() as usize).clamp(1, PAD_COUNT - base),
            by_velocity: velocity >= 0.5,
        }
    }

    pub fn round_robin_key(self) -> Option<u8> {
        (!self.by_velocity && self.count > 1).then_some(RACK_BASE_KEY + self.base as u8)
    }

    pub fn select(
        self,
        trigger: usize,
        velocity: f32,
        cycle: &mut usize,
        available: impl FnOnce(usize) -> bool,
    ) -> usize {
        if trigger != self.base || self.count == 1 {
            return trigger;
        }
        let offset = if self.by_velocity {
            (velocity.clamp(0., 1.) * self.count as f32) as usize
        } else {
            let offset = *cycle % self.count;
            *cycle = cycle.wrapping_add(1);
            offset
        };
        let candidate = self.base + offset.min(self.count - 1);
        if available(candidate) {
            candidate
        } else {
            trigger
        }
    }
}

pub struct DrumRack {
    variations: RackVariations,
    cycle: usize,
    sample_rate: f32,
    pads: [PadSlot; PAD_COUNT],
    voices: [RackVoice; MAX_VOICES],
    filter_l: Svf,
    filter_r: Svf,
    declick: Declick,
}

impl DrumRack {
    fn filter_settings(params: &[f32]) -> Option<(f32, f32)> {
        let cutoff = params.get(CUTOFF).copied().unwrap_or(20_000.0);
        let resonance = params
            .get(RESONANCE)
            .copied()
            .unwrap_or(0.0)
            .clamp(0.0, 0.9);
        (cutoff < 19_900.0 || resonance > 0.01).then_some((cutoff, 0.707 + resonance))
    }

    fn any_solo(&self) -> bool {
        self.pads.iter().any(|pad| pad.solo)
    }

    fn pad_audible(&self, pad: &PadSlot, any_solo: bool) -> bool {
        !pad.muted && (!any_solo || pad.solo)
    }

    /// Starts one voice, choking the pad's group and stealing the quietest
    /// voice when all are busy.
    fn start_voice(
        &mut self,
        trigger: usize,
        pad_index: usize,
        velocity: f32,
        note_id: Option<u32>,
    ) {
        let pad = &self.pads[pad_index];
        if pad.frames() == 0 {
            return;
        }
        if pad.choke_group > 0 {
            for voice in &mut self.voices {
                if voice.active
                    && voice.pad != pad_index
                    && self.pads[voice.pad].choke_group == pad.choke_group
                {
                    voice.choking = true;
                    voice.choke_gain = voice.choke_gain.min(1.0);
                }
            }
        }
        let target = self
            .voices
            .iter()
            .position(|voice| !voice.active)
            .or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| a.env.total_cmp(&b.env))
                    .map(|(index, _)| index)
            });
        let Some(index) = target else {
            return;
        };
        let stolen = self.voices[index].active;
        let choke_step = 1.0 / (0.005 * self.sample_rate.max(1.0));
        let mut voice = RackVoice::idle();
        voice.active = true;
        voice.pad = pad_index;
        voice.trigger = trigger;
        voice.note_id = note_id;
        voice.vel = velocity.clamp(0.0, 1.0);
        voice.env = 1.0;
        voice.pos = if pad.reverse {
            pad.end_frame.saturating_sub(1) as f64
        } else {
            pad.start_frame as f64
        };
        voice.decay_coef = if pad.decay_secs > 0.0 {
            decay_coefficient(pad.decay_secs, self.sample_rate)
        } else {
            1.0
        };
        voice.release_coef = decay_coefficient(0.03, self.sample_rate);
        voice.choke_step = choke_step;
        if stolen {
            self.declick.cut(self.voices[index].last, self.sample_rate);
            voice.fade_in = 0.0;
            voice.fade_step = 1.0 / (0.003 * self.sample_rate.max(1.0));
        }
        self.voices[index] = voice;
    }
}

impl Kernel for DrumRack {
    const LEGACY_PARAM_COUNT: Option<usize> = Some(20);
    fn before_attack(&mut self, p: &[f32]) {
        self.variations = RackVariations::new(p[20], p[21], p[22]);
    }
    const INFO: PluginInfo = PluginInfo {
        id: crate::DRUM_RACK_ID,
        name: "OverDAW Drum Rack",
        description: "16-pad multi-sample drum rack with per-pad pitch, trim, decay and choke groups",
        features: &[INSTRUMENT, DRUM, DRUM_MACHINE, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate,
            variations: RackVariations::new(1., 1., 0.),
            cycle: 0,
            pads: std::array::from_fn(|_| PadSlot::default()),
            voices: [RackVoice::idle(); MAX_VOICES],
            filter_l: Svf::default(),
            filter_r: Svf::default(),
            declick: Declick::default(),
        }
    }

    fn reset(&mut self) {
        self.cycle = 0;
        for voice in &mut self.voices {
            *voice = RackVoice::idle();
        }
        self.filter_l.reset();
        self.filter_r.reset();
        self.declick = Declick::default();
    }

    fn load_extra(&mut self, data: &[u8]) {
        let Some(extra) = extra_section(data) else {
            return;
        };
        let Some(pads) = parse_rack(extra) else {
            return;
        };
        self.pads = pads.each_ref().map(PadSlot::from_data);
        self.reset();
    }

    fn live_extra_delta(old: &[u8], new: &[u8], live: &mut [u8; LIVE_EXTRA_BYTES]) -> bool {
        // Pad mix/playback edits only touch headers: when every pad keeps
        // identical PCM, apply them live instead of re-activating (which
        // would reload all PCM and cut every sounding voice).
        let (Some(old_extra), Some(new_extra)) = (extra_section(old), extra_section(new)) else {
            return false;
        };
        let (Some(old_pads), Some(new_pads)) =
            (parse_pad_layout(old_extra), parse_pad_layout(new_extra))
        else {
            return false;
        };
        let same_pcm = old_pads.iter().zip(&new_pads).all(|((a, ar), (b, br))| {
            a.sample_rate == b.sample_rate
                && a.frame_count == b.frame_count
                && old_extra[ar.clone()] == new_extra[br.clone()]
        });
        if !same_pcm {
            return false;
        }
        encode_live(&new_pads.map(|(meta, _)| meta), live);
        true
    }

    fn apply_live(&mut self, live: &[u8; LIVE_EXTRA_BYTES]) {
        for (pad, bytes) in self
            .pads
            .iter_mut()
            .zip(live.as_chunks::<LIVE_PAD_BYTES>().0)
        {
            pad.apply_live(bytes);
        }
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        self.note_on_with_id(key, velocity, None);
    }

    fn note_on_with_id(&mut self, key: u8, velocity: f32, note_id: Option<u32>) {
        let Some(offset) = key.checked_sub(RACK_BASE_KEY) else {
            return;
        };
        let pad_index = usize::from(offset);
        if pad_index >= PAD_COUNT {
            return;
        }
        // A muted or un-soloed loaded variation is a rest, not a missing pad.
        // Advance the round-robin for every trigger, including silent ones.
        let chosen = self
            .variations
            .select(pad_index, velocity, &mut self.cycle, |i| {
                self.pads[i].frames() > 0
            });
        if self.pad_audible(&self.pads[chosen], self.any_solo()) {
            self.start_voice(pad_index, chosen, velocity, note_id);
        }
    }

    fn note_off(&mut self, key: u8) {
        self.note_off_with_id(key, None);
    }

    fn note_off_with_id(&mut self, key: u8, note_id: Option<u32>) {
        let Some(offset) = key.checked_sub(RACK_BASE_KEY) else {
            return;
        };
        let pad_index = usize::from(offset);
        if pad_index >= PAD_COUNT {
            return;
        }
        for voice in &mut self.voices {
            if voice.active
                && voice.trigger == pad_index
                && !self.pads[voice.pad].one_shot
                && note_id.is_none_or(|id| voice.note_id == Some(id))
            {
                voice.release = true;
            }
        }
    }

    fn tail_frames(&self, params: &[f32]) -> u32 {
        // Longest voice a pad can still be ringing at song end: its
        // sample region (rate/pitch-adjusted) or its exponential decay
        // to −80 dB (decay_coefficient is calibrated to −60 dB over
        // decay_secs, and voices idle at env < 1e-4), whichever the
        // voice would actually reach first is bounded by the larger —
        // reporting the max only ever extends the tail with silence.
        let mut tail = 0.0_f32;
        for pad in &self.pads {
            if pad.muted || pad.frames() == 0 {
                continue;
            }
            let step =
                (pad.pitch / 12.0).exp2() * (pad.sample_rate as f32 / self.sample_rate.max(1.0));
            let sample_frames =
                (pad.end_frame.saturating_sub(pad.start_frame)) as f32 / step.max(1e-6);
            let decay_frames = if pad.decay_secs > 0.0 {
                pad.decay_secs * self.sample_rate * 1.34
            } else {
                0.0
            };
            tail = tail.max(sample_frames.max(decay_frames));
        }
        let voice_budget = tail.ceil() as u32;
        // The summed rack filter is downstream of the voices: a short
        // one-shot can excite an audible resonance long after its PCM ends.
        let filter_budget = Self::filter_settings(params).map_or(0, |(cutoff, q)| {
            Svf::ringout_frames(self.sample_rate, (cutoff, cutoff), (q, q))
        });
        voice_budget.saturating_add(filter_budget)
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        if frames == 0 {
            return;
        }
        let drive = params.get(DRIVE).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let filter = Self::filter_settings(params);
        let master = db_to_gain(
            params
                .get(MASTER_LEVEL)
                .copied()
                .unwrap_or(0.0)
                .clamp(-24.0, 6.0),
        );
        if let Some((cutoff, q)) = filter {
            self.filter_l.set(cutoff, q, self.sample_rate);
            self.filter_r.set(cutoff, q, self.sample_rate);
        } else {
            // Bypassed filter must not keep stale state for re-enable.
            self.filter_l.reset();
            self.filter_r.reset();
        }
        // Before the filter and drive, like the hits these were cut from.
        let declick_decay = Declick::decay(self.sample_rate);
        for (l, r) in left[..frames].iter_mut().zip(&mut right[..frames]) {
            let [cut_l, cut_r] = self.declick.next(declick_decay);
            *l += cut_l;
            *r += cut_r;
        }
        let any_solo = self.any_solo();
        for voice in &mut self.voices {
            if !voice.active {
                continue;
            }
            let pad = &self.pads[voice.pad];
            if pad.muted || (any_solo && !pad.solo) {
                // Terminate the voice: skipping here would freeze it active
                // forever (pool slot + pad LED stuck on).
                *voice = RackVoice::idle();
                continue;
            }
            let pad_level = params
                .get(voice.pad)
                .copied()
                .unwrap_or(0.0)
                .clamp(-24.0, 6.0);
            let gain = pad.gain * db_to_gain(pad_level);
            let pan_norm = (pad.pan + 1.0) * 0.5;
            let angle = pan_norm * std::f32::consts::FRAC_PI_2;
            let pan_l = angle.cos();
            let pan_r = angle.sin();
            let step = (pad.pitch / 12.0).exp2() * (pad.sample_rate as f32 / self.sample_rate);
            let step = if pad.reverse {
                -step as f64
            } else {
                step as f64
            };
            let start = pad.start_frame;
            let end = pad.end_frame.min(pad.frames());
            if end <= start {
                voice.active = false;
                continue;
            }
            let mut local = 0usize;
            // Render into the shared bus sample by sample so the global
            // filter and drive see the summed rack.
            while local < frames {
                if voice.choking {
                    voice.choke_gain -= voice.choke_step;
                    if voice.choke_gain <= 0.0 {
                        *voice = RackVoice::idle();
                        break;
                    }
                }
                let frame = voice.pos;
                if frame < start as f64 || frame >= end as f64 {
                    *voice = RackVoice::idle();
                    break;
                }
                let sample_l = hermite(&pad.pcm, frame, 0, start, end);
                let sample_r = hermite(&pad.pcm, frame, 1, start, end);
                let envelope = voice.env * voice.choke_gain * voice.fade_in * voice.vel;
                voice.last = [
                    sample_l * envelope * gain * pan_l,
                    sample_r * envelope * gain * pan_r,
                ];
                left[local] += voice.last[0];
                right[local] += voice.last[1];
                voice.pos += step;
                if voice.decay_coef < 1.0 {
                    voice.env *= voice.decay_coef;
                    if voice.env < 1e-4 {
                        *voice = RackVoice::idle();
                        break;
                    }
                }
                if voice.release {
                    voice.env *= voice.release_coef;
                    if voice.env < 1e-4 {
                        *voice = RackVoice::idle();
                        break;
                    }
                }
                if voice.fade_in < 1.0 {
                    voice.fade_in = (voice.fade_in + voice.fade_step).min(1.0);
                }
                local += 1;
            }
        }
        for index in 0..frames {
            let (mut l, mut r) = (left[index], right[index]);
            if filter.is_some() {
                l = self.filter_l.process(l).low;
                r = self.filter_r.process(r).low;
            }
            if drive > 0.0 {
                // Gain-compensated saturation, matching drums.rs: pre-gain
                // into tanh, then normalize so unity stays roughly unity.
                let drive_gain = 1.0 + drive * 5.0;
                let norm = drive_gain.sqrt();
                l = (l * drive_gain).tanh() / norm;
                r = (r * drive_gain).tanh() / norm;
            }
            left[index] = l * master;
            right[index] = r * master;
        }
    }

    fn publish_meter(&self) -> u32 {
        let mut mask = 0_u32;
        for voice in &self.voices {
            if voice.active {
                mask |= 1 << voice.pad;
            }
        }
        (mask as f32).to_bits()
    }
}

#[cfg(test)]
mod tests {
    use assert_no_alloc::assert_no_alloc;

    use super::*;
    use crate::framework::Kernel;

    fn pad_meta(frames: u32, rate: u32) -> DrumPadMeta {
        DrumPadMeta {
            name: "Kick".to_owned(),
            sample_rate: rate,
            frame_count: frames,
            one_shot: true,
            ..Default::default()
        }
    }

    fn state_with_pad(frames: usize) -> Vec<u8> {
        let left = vec![0.5_f32; frames];
        let right = vec![0.25_f32; frames];
        update_pad_in_state(
            &[],
            0,
            &pad_meta(frames as u32, 48_000),
            Some((48_000, &left, &right)),
        )
    }

    #[test]
    fn rack_tail_includes_the_filter_after_a_short_one_shot() {
        for sr in [44_100, 48_000, 96_000] {
            let hit = vec![0.5; 96];
            let state =
                update_pad_in_state(&[], 0, &pad_meta(96, 48_000), Some((48_000, &hit, &hit)));
            let mut rack = DrumRack::new(sr as f32, 256);
            rack.load_extra(&state);
            let mut params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
            let dry_budget = rack.tail_frames(&params) as usize;
            assert!((dry_budget as f32 - 0.002 * sr as f32).abs() <= 1.);
            params[CUTOFF] = 42.;
            params[RESONANCE] = 0.89;
            let automatic = rack.tail_frames(&params) as usize;
            rack.note_on(RACK_BASE_KEY, 1.);
            let mut left = vec![0.; sr as usize / 2];
            let mut right = vec![0.; left.len()];
            rack.render(&params, &mut left, &mut right);
            assert!(left[dry_budget..].iter().any(|v| v.abs() > 0.01));
            assert!(automatic < left.len());
            assert!(
                left[automatic..]
                    .iter()
                    .chain(&right[automatic..])
                    .all(|v| v.abs() < 1e-6),
                "the padded independent render still rings beyond the reported tail at {sr} Hz"
            );
        }
    }

    #[test]
    fn pad_frame_range_never_exceeds_the_sample() {
        let empty = PadSlot::from_data(&PadData::default());
        assert_eq!((empty.start_frame, empty.end_frame), (0, 0));

        let data = PadData {
            meta: DrumPadMeta {
                frame_count: 64,
                start_frac: 1.0,
                end_frac: 1.0,
                ..Default::default()
            },
            pcm: vec![0.0; 128],
        };
        let slot = PadSlot::from_data(&data);
        assert_eq!(slot.frames(), 64);
        assert!(slot.start_frame < slot.frames());
        assert!(slot.end_frame <= slot.frames());

        let mut slot = PadSlot::from_data(&PadData {
            meta: DrumPadMeta {
                frame_count: 64,
                ..Default::default()
            },
            pcm: vec![0.0; 128],
        });
        let mut live = [0u8; LIVE_PAD_BYTES];
        live[12..16].copy_from_slice(&1.0_f32.to_le_bytes());
        live[16..20].copy_from_slice(&1.0_f32.to_le_bytes());
        slot.apply_live(&live);
        assert!(slot.start_frame < slot.frames());
        assert!(slot.end_frame <= slot.frames());
    }

    #[test]
    fn legacy_pad_readback_reports_the_values_the_rack_actually_plays() {
        // Old Co-Producer versions could store "24 dB / 30 s" or "-60 dB"
        // although both the live and cold DSP paths always clipped these.
        for (old_gain, gain, old_decay, decay) in
            [(24.0, 6.0, 30.0, 10.0), (-60.0, -24.0, 0.0, 0.0)]
        {
            let original = state_with_pad(64);
            let legacy = DrumPadMeta {
                gain_db: old_gain,
                decay_secs: old_decay,
                ..parse_pad_metas(&original)[0].clone()
            };
            let state = update_pad_in_state(&original, 0, &legacy, None);
            let metadata = parse_pad_metas(&state);
            let cold = parse_rack(extra_section(&state).unwrap()).unwrap();
            assert_eq!((metadata[0].gain_db, metadata[0].decay_secs), (gain, decay));
            assert_eq!(
                (cold[0].meta.gain_db, cold[0].meta.decay_secs),
                (gain, decay)
            );
            assert_eq!(metadata[0].frame_count, 64);
            let mut slot = PadSlot::from_data(&cold[0]);
            assert_eq!((slot.gain, slot.decay_secs), (db_to_gain(gain), decay));
            let mut live = [0; LIVE_EXTRA_BYTES];
            let mut old = metadata;
            old[0] = legacy;
            encode_live(&old, &mut live);
            slot.apply_live((&live[..LIVE_PAD_BYTES]).try_into().unwrap());
            assert_eq!((slot.gain, slot.decay_secs), (db_to_gain(gain), decay));
        }
    }

    #[test]
    fn state_round_trip_preserves_all_pads_and_metadata() {
        let mut state = state_with_pad(128);
        let mut meta = parse_pad_metas(&state)[0].clone();
        meta.gain_db = -3.0;
        meta.pan = 0.4;
        meta.choke_group = 2;
        meta.name = "Snare".to_owned();
        state = update_pad_in_state(&state, 0, &meta, None);
        let metas = parse_pad_metas(&state);
        assert_eq!(metas[0].name, "Snare");
        assert_eq!(metas[0].choke_group, 2);
        assert!((metas[0].gain_db + 3.0).abs() < 1e-6);
        assert_eq!(metas[0].frame_count, 128);
        assert_eq!(metas[1], DrumPadMeta::default());
        let peaks = decode_pad_peaks(&state, 0, 8);
        assert_eq!(peaks.len(), 8);
        assert!(peaks.iter().any(|&(_, hi)| hi > 0.1));
    }

    #[test]
    fn clear_pad_removes_only_that_sample() {
        let state = state_with_pad(64);
        let cleared = clear_pad_in_state(&state, 0);
        assert_eq!(parse_pad_metas(&cleared)[0].frame_count, 0);
        assert!(
            decode_pad_peaks(&cleared, 0, 4)
                .iter()
                .all(|&(l, h)| l == 0.0 && h == 0.0)
        );
    }

    #[test]
    fn variation_selection_restarts_and_follows_velocity() {
        let state = update_pad_in_state(
            &state_with_pad(100),
            1,
            &pad_meta(100, 48000),
            Some((48000, &[0.1; 100], &[0.1; 100])),
        );
        let mut rack = DrumRack::new(48000., 512);
        rack.load_extra(&state);
        let mut p = [0.; 24];
        p[20] = 1.;
        p[21] = 2.;
        rack.before_attack(&p);
        assert_no_alloc(|| {
            for vel in [0.5, 0.5, 0.5] {
                rack.note_on(RACK_BASE_KEY, vel);
            }
            assert_eq!(
                [rack.voices[0].pad, rack.voices[1].pad, rack.voices[2].pad],
                [0, 1, 0]
            );
            rack.reset();
            p[22] = 1.;
            rack.before_attack(&p);
            rack.note_on(RACK_BASE_KEY, 1.);
            rack.note_on(RACK_BASE_KEY, 0.1);
            assert_eq!([rack.voices[0].pad, rack.voices[1].pad], [1, 0]);
        });
    }
    #[test]
    fn variation_mute_and_solo_follow_the_sounding_pad_and_preserve_cycle_position() {
        // Low key drives both a soft and a hard take; key + 1 plays the hard take directly.
        let state = update_pad_in_state(
            &state_with_pad(100),
            1,
            &pad_meta(100, 48000),
            Some((48000, &[0.1; 100], &[0.1; 100])),
        );
        let mut rack = DrumRack::new(48_000., 128);
        rack.load_extra(&state);
        let mut p = [0.; 24];
        p[20] = 1.;
        p[21] = 2.;
        rack.before_attack(&p);
        rack.pads[1].solo = true;
        assert_no_alloc(|| {
            for _ in 0..4 {
                rack.note_on(RACK_BASE_KEY, 0.75);
            }
        });
        let mut voices = rack.voices.iter().filter(|voice| voice.active);
        assert_eq!(voices.next().map(|v| v.pad), Some(1));
        assert_eq!(voices.next().map(|v| v.pad), Some(1));
        assert!(voices.next().is_none());
        rack.pads[1].solo = false;
        rack.pads[1].muted = true;
        rack.reset();
        for _ in 0..3 {
            rack.note_on(RACK_BASE_KEY, 0.75);
        }
        assert_eq!(rack.voices.iter().filter(|voice| voice.active).count(), 2);
        assert!(rack.voices.iter().filter(|v| v.active).all(|v| v.pad == 0));
        // An unmute on the fourth hit must play the second take, not restart the cycle.
        rack.pads[1].muted = false;
        rack.note_on(RACK_BASE_KEY, 0.75);
        assert_eq!(rack.voices[2].pad, 1);
        // Velocity selection and direct pad triggers obey the same pad mixer.
        rack.reset();
        p[22] = 1.;
        rack.before_attack(&p);
        rack.pads[1].solo = true;
        rack.note_on(RACK_BASE_KEY, 0.25);
        rack.note_on(RACK_BASE_KEY, 0.9);
        rack.note_on(RACK_BASE_KEY + 1, 0.25);
        assert_eq!(
            rack.voices
                .iter()
                .filter(|v| v.active && v.pad == 1)
                .count(),
            2
        );
        assert_eq!(rack.voices.iter().filter(|v| v.active).count(), 2);
    }

    #[test]
    fn drum_rack_render_is_allocation_free_and_audible() {
        let state = state_with_pad(4_800);
        let mut rack = DrumRack::new(48_000.0, 512);
        rack.load_extra(&state);
        rack.note_on(RACK_BASE_KEY, 1.0);
        let params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        assert_no_alloc(|| {
            for _ in 0..8 {
                left.fill(0.0);
                right.fill(0.0);
                rack.render(&params, &mut left, &mut right);
            }
        });
        assert!(left.iter().any(|sample| sample.abs() > 0.01));
        assert!(rack.publish_meter() != 0);
    }

    #[test]
    fn choke_group_cuts_a_ringing_pad() {
        let frames = 48_000;
        let mut state = update_pad_in_state(
            &[],
            0,
            &DrumPadMeta {
                one_shot: true,
                decay_secs: 0.0,
                ..pad_meta(frames as u32, 48_000)
            },
            Some((48_000, &vec![0.5; frames], &vec![0.5; frames])),
        );
        state = update_pad_in_state(
            &state,
            1,
            &DrumPadMeta {
                one_shot: true,
                choke_group: 1,
                ..pad_meta(64, 48_000)
            },
            Some((48_000, &vec![0.5; 64], &vec![0.5; 64])),
        );
        // Give pad 0 the same group so it is the ringing voice.
        let mut meta0 = parse_pad_metas(&state)[0].clone();
        meta0.choke_group = 1;
        state = update_pad_in_state(&state, 0, &meta0, None);
        let mut rack = DrumRack::new(48_000.0, 512);
        rack.load_extra(&state);
        rack.note_on(RACK_BASE_KEY, 1.0);
        let params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        let mut left = vec![0.0_f32; 2_048];
        let mut right = vec![0.0_f32; 2_048];
        rack.render(&params, &mut left, &mut right);
        rack.note_on(RACK_BASE_KEY + 1, 1.0);
        // Choke ramps over ~5 ms. Render ~21 ms (2 blocks), by which time
        // the 64-frame pad 1 has ended and pad 0's choke ramp must be done.
        for _ in 0..2 {
            left.fill(0.0);
            right.fill(0.0);
            rack.render(&params, &mut left, &mut right);
        }
        // One more block: the choked pad must be genuinely silent (an
        // unchoked 0.5-amplitude pad 0 would peak near 0.5 here) and its
        // meter bit must be clear, proving the voice actually stopped.
        left.fill(0.0);
        right.fill(0.0);
        rack.render(&params, &mut left, &mut right);
        let peak_after = left
            .iter()
            .chain(&right)
            .fold(0.0_f32, |peak, &s| peak.max(s.abs()));
        assert!(peak_after < 1e-4, "choked pad still audible: {peak_after}");
        assert_eq!(
            (f32::from_bits(rack.publish_meter()) as u32) & 1,
            0,
            "pad 0 voice still active after choke"
        );
    }

    #[test]
    fn overlapping_same_pad_ids_release_independently() {
        let state = state_with_pad(4_800);
        let mut rack = DrumRack::new(48_000.0, 512);
        rack.load_extra(&state);
        rack.pads[0].one_shot = false;
        rack.note_on_with_id(RACK_BASE_KEY, 1.0, Some(21));
        rack.note_on_with_id(RACK_BASE_KEY, 1.0, Some(22));
        assert_eq!(
            rack.voices
                .iter()
                .filter(|voice| voice.active && voice.pad == 0)
                .count(),
            2
        );
        rack.note_off_with_id(RACK_BASE_KEY, Some(21));
        assert!(
            rack.voices.iter().any(|voice| {
                voice.pad == 0 && voice.note_id == Some(22) && voice.active && !voice.release
            }),
            "the second ID must keep its voice"
        );
        rack.note_off_with_id(RACK_BASE_KEY, Some(22));
        assert!(
            rack.voices
                .iter()
                .filter(|voice| voice.note_id == Some(22))
                .all(|voice| voice.release)
        );
    }

    #[test]
    fn stealing_a_ringing_hit_does_not_click() {
        let mut rack = DrumRack::new(48_000., 512);
        rack.load_extra(&state_with_pad(48_000));
        let params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        // Every hit is as far along as the others, so the first one is
        // stolen. It is also the only one heard.
        rack.note_on_with_id(RACK_BASE_KEY, 1., Some(0));
        for id in 1..MAX_VOICES as u32 {
            rack.note_on_with_id(RACK_BASE_KEY, 0., Some(id));
        }
        let (mut l, mut r) = (vec![0.; 1_920], vec![0.; 1_920]);
        assert_no_alloc(|| {
            rack.render(&params, &mut l[..960], &mut r[..960]);
            rack.note_on_with_id(RACK_BASE_KEY, 0., Some(MAX_VOICES as u32));
            rack.render(&params, &mut l[960..], &mut r[960..]);
        });
        assert!(l[959] > 0.2, "it was ringing");
        for out in [&l, &r] {
            let step = out[959..]
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0., f32::max);
            assert!(step < 0.02, "{step}");
            assert!(out[1_680..].iter().all(|&s| s == 0.), "then silent");
        }
    }
}
